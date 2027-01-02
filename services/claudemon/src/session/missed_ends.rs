//! Ends of a Claude terminal's turns that no hook told of: an interrupt and a
//! `/compact` that fails fire none, and none is heard while no engine runs.
//! Without this its row would say that it works for good, and what is sent to
//! it would wait.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use super::checkpoints::is_working;
use super::conversation::{items_from_row, ApiErrorMarking, ConversationItem};
use super::prompt_cache::{now_ms, row_timestamp_ms};
use super::state::{HookEvent, SessionMode, SessionState, Transport};
use super::store::SessionStore;
use crate::agent_shim::shim::process_alive;

/// How long Claude is at rest when a turn is over. Its hook may take that long
/// to arrive, and between a subagent's end and what follows it rests too.
const SETTLES_MS: i64 = 1_000;
/// How much of a transcript's end is read.
const TAIL: u64 = 256 * 1024;

/// On a `Stop` that is not a hook's but from here: whether it was an interrupt.
pub(super) const MISSED: &str = "missed_interrupt";

/// How a turn ended.
#[derive(Debug, PartialEq)]
enum End {
    Said(String),
    Failed(String),
    Interrupted,
    /// Interrupted with nothing said: its prompt is in the composer again.
    TakenBack,
    Compacted,
}

pub(crate) async fn watch(store: SessionStore) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let working = |state: &SessionState| {
            state.provider.is_claude()
                && state.transport == Transport::Pty
                && is_working(state.mode)
        };
        let at_work = store.list_where(working);
        if at_work.is_empty() {
            continue;
        }
        let read = tokio::task::spawn_blocking(move || {
            let mut said = Said::default();
            let missed = |state: SessionState| {
                let end = missed(&state, &mut said, now_ms())?;
                Some((state, end))
            };
            at_work.into_iter().filter_map(missed).collect::<Vec<_>>()
        });
        for (state, end) in read.await.unwrap_or_default() {
            store.end_missed(&state.session_id, state.heard_at, end);
        }
    }
}

/// How the turn ended that `state` says still runs, if it did. Only Claude
/// itself knows that it did: what it said last can be the end of an answer
/// whose subagents are still at work.
fn missed(state: &SessionState, said: &mut Said, now: i64) -> Option<End> {
    let transcript = Path::new(state.transcript_path.as_deref()?);
    let heard = match state.parent_turn_ended {
        // The end of another turn than the one that left subagents at work.
        // A hook from before a restart is known to the second.
        true => state.heard_at + 1_000,
        false => state.heard_at,
    };
    let rests = said.at_rest_since(transcript)?;
    if rests <= heard || now - rests < SETTLES_MS {
        return None;
    }
    let tail = crate::providers::codex_usage::read_tail(transcript, TAIL)?;
    let mut rows = tail
        .lines()
        .filter_map(|row| serde_json::from_str::<Value>(row).ok());
    let is_compact = state.compacting && state.compact_asked;
    let ended = match is_compact {
        true => end_of_compact(rows),
        false => rows.rfind(is_said).as_ref().and_then(end_of),
    };
    if let Some((_, end)) = ended.filter(|(at, _)| *at > heard) {
        return Some(end);
    }
    // Interrupted before it said a word, it writes nothing. A question of its
    // is not answered by the next message.
    let is_it = state.mode == SessionMode::Responding && !state.parent_turn_ended;
    is_it.then_some(End::TakenBack)
}

/// Whether this row is of the conversation itself.
fn is_said(row: &Value) -> bool {
    matches!(row["type"].as_str(), Some("user" | "assistant")) && row["isSidechain"] != true
}

/// When and how the last `/compact` ended. What it prints is written when it is
/// over; other commands can run and print meanwhile.
fn end_of_compact(rows: impl Iterator<Item = Value>) -> Option<(i64, End)> {
    let (mut is_compact, mut ended) = (false, None);
    for row in rows {
        for item in items_from_row(&row, ApiErrorMarking::Tailer) {
            match item {
                ConversationItem::SlashCommand { name, .. } => is_compact = name == "compact",
                ConversationItem::CommandOutput {
                    output, is_error, ..
                } if is_compact => {
                    let end = match is_error {
                        // Claude does not print it as an error.
                        _ if output.contains("Compaction canceled") => End::Interrupted,
                        true => End::Failed(output),
                        false => End::Compacted,
                    };
                    ended = Some((row_timestamp_ms(&row)?, end));
                }
                _ => {}
            }
        }
    }
    ended
}

/// When and how a turn ended with this row, if it did.
fn end_of(row: &Value) -> Option<(i64, End)> {
    let at = row_timestamp_ms(row)?;
    let message = &row["message"];
    let text = match &message["content"] {
        Value::String(text) => text.clone(),
        blocks => {
            let blocks = blocks.as_array()?.iter();
            let texts: Vec<_> = blocks.filter_map(|block| block["text"].as_str()).collect();
            texts.join("\n")
        }
    };
    let end = if row["type"] == "user" {
        text.starts_with("[Request interrupted by user")
            .then_some(End::Interrupted)?
    } else if row["isApiErrorMessage"] == true {
        End::Failed(text)
    } else {
        (message["stop_reason"] == "end_turn").then_some(End::Said(text))?
    };
    Some((at, end))
}

/// What Claude says of each of its processes, beside the transcripts of each of
/// its config folders, read once.
#[derive(Default)]
struct Said(HashMap<PathBuf, Vec<Process>>);

struct Process {
    conversation: String,
    status: String,
    since: i64,
    pid: Option<u32>,
}

impl Process {
    fn read(file: &Path) -> Option<Self> {
        let said: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        Some(Self {
            conversation: said["sessionId"].as_str()?.to_owned(),
            status: said["status"].as_str()?.to_owned(),
            since: said["statusUpdatedAt"].as_i64()?,
            pid: file.file_stem().and_then(|pid| pid.to_str()?.parse().ok()),
        })
    }

    /// With `shell` one of its shells goes on in the background. It is `busy`
    /// with its own work or a subagent's, and `waiting` for an answer; another
    /// word is not known here.
    fn rests(&self) -> bool {
        matches!(self.status.as_str(), "idle" | "shell")
    }
}

impl Said {
    /// Since when the Claude that writes `transcript` is at rest. Two can be in
    /// one conversation, and a file stays when its process was killed.
    fn at_rest_since(&mut self, transcript: &Path) -> Option<i64> {
        let conversation = transcript.file_stem()?.to_str()?;
        let folder = transcript.ancestors().nth(3)?.join("sessions");
        let processes = self.0.entry(folder).or_insert_with_key(|folder| {
            let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
            let files = files.map(|file| file.path());
            let files = files.filter(|file| file.extension().is_some_and(|end| end == "json"));
            files.filter_map(|file| Process::read(&file)).collect()
        });
        let of_it = processes.iter().filter(|p| p.conversation == conversation);
        let works = |p: &Process| !p.rests() && p.pid.is_some_and(process_alive);
        if of_it.clone().any(works) {
            return None;
        }
        let last = of_it.max_by_key(|process| process.since)?;
        last.rests().then_some(last.since)
    }
}

impl SessionStore {
    /// The turn that a session was in when `heard` was the last of it is over.
    fn end_missed(&self, session_id: &str, heard: i64, end: End) {
        let still_runs = |state: SessionState| is_working(state.mode) && state.heard_at == heard;
        if !self.get(session_id).is_some_and(still_runs) {
            return;
        }
        let (event, reply) = match &end {
            End::Said(reply) => ("Stop", Some(reply)),
            End::Failed(why) => ("StopFailure", Some(why)),
            End::Interrupted | End::TakenBack | End::Compacted => ("Stop", None),
        };
        if end == End::TakenBack {
            self.composer_put_back(session_id);
        }
        let mut payload = Map::new();
        let interrupt = matches!(end, End::Interrupted | End::TakenBack);
        payload.insert(MISSED.to_owned(), Value::from(interrupt));
        if let Some(reply) = reply {
            payload.insert("last_assistant_message".to_owned(), reply.as_str().into());
        }
        self.ingest(HookEvent {
            event: event.to_owned(),
            session_id: session_id.to_owned(),
            cwd: None,
            timestamp: None,
            payload,
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::state::TurnOutcome;
    use super::*;

    const HEARD: i64 = 1_767_225_600_000;

    fn at(after: i64) -> Value {
        crate::providers::rfc3339_of_ms(HEARD + after).into()
    }

    /// A terminal whose turn began at [`HEARD`], and its config folder with the
    /// transcript of `rows`, each written so long after that.
    fn at_work(rows: &[(i64, Value)]) -> (tempfile::TempDir, SessionState) {
        let config = tempfile::tempdir().unwrap();
        let folder = config.path().join("projects/-work");
        std::fs::create_dir_all(&folder).unwrap();
        let transcript = folder.join("c.jsonl");
        let rows = rows.iter().map(|(after, row)| {
            let mut row = row.clone();
            row["timestamp"] = at(*after);
            format!("{row}\n")
        });
        std::fs::write(&transcript, rows.collect::<String>()).unwrap();
        let mut state = SessionState::new("a".into(), None);
        state.mode = SessionMode::Responding;
        state.transcript_path = Some(transcript.to_str().unwrap().into());
        state.heard_at = HEARD;
        (config, state)
    }

    /// [`missed`] with the files as they are now.
    fn ended(state: &SessionState, now: i64) -> Option<End> {
        missed(state, &mut Said::default(), now)
    }

    /// What the process `pid` of Claude's says of itself.
    fn says(config: &tempfile::TempDir, pid: u32, of: &str, status: &str, after: i64) {
        let processes = config.path().join("sessions");
        std::fs::create_dir_all(&processes).unwrap();
        let said = json!({ "sessionId": of, "status": status, "statusUpdatedAt": HEARD + after });
        std::fs::write(processes.join(format!("{pid}.json")), said.to_string()).unwrap();
    }

    fn said(text: &str, stop: &str) -> Value {
        let content = json!([{ "type": "text", "text": text }]);
        json!({ "type": "assistant", "message": { "content": content, "stop_reason": stop } })
    }

    fn user(text: &str) -> Value {
        json!({ "type": "user", "message": { "content": [{ "type": "text", "text": text }] } })
    }

    #[test]
    fn the_last_row_of_a_transcript_tells_how_its_turn_ended() {
        let mut failed = said("API Error: overloaded", "stop_sequence");
        failed["isApiErrorMessage"] = json!(true);
        let mut child = said("a subagent's", "end_turn");
        child["isSidechain"] = json!(true);
        let other = json!({ "type": "system", "subtype": "turn_duration" });
        let cut = "[Request interrupted by user for tool use]";
        for (row, end) in [
            (said("done", "end_turn"), End::Said("done".into())),
            (user(cut), End::Interrupted),
            (failed, End::Failed("API Error: overloaded".into())),
            (user("go on"), End::TakenBack),
        ] {
            let rows = [(10, row), (20, child.clone()), (30, other.clone())];
            let (config, state) = at_work(&rows);
            says(&config, 1, "c", "idle", 30);
            assert_eq!(ended(&state, HEARD + 2_000), Some(end));
        }
    }

    #[test]
    fn an_end_is_missed_only_after_its_turn_began_and_the_hook_had_time() {
        let end = said("done", "end_turn");
        let (config, state) = at_work(&[(-10, end.clone())]);
        says(&config, 1, "c", "idle", -10);
        assert_eq!(ended(&state, HEARD + 60_000), None);
        let (config, mut state) = at_work(&[(10, end)]);
        says(&config, 1, "c", "idle", 10);
        assert_eq!(ended(&state, HEARD + 500), None);
        assert!(ended(&state, HEARD + 2_000).is_some());
        // It was heard, and waits for a subagent.
        state.parent_turn_ended = true;
        assert_eq!(ended(&state, HEARD + 60_000), None);
    }

    #[test]
    fn a_turn_goes_on_for_as_long_as_claude_does_not_say_that_it_rests() {
        // Its answer is over, and its subagents may be at work.
        let (config, mut state) = at_work(&[(10, said("done", "end_turn"))]);
        let now = HEARD + 5_000;
        assert_eq!(ended(&state, now), None);
        says(&config, 1, "another", "idle", 100);
        // One that is gone by now.
        says(&config, 2, "c", "idle", -100);
        assert_eq!(ended(&state, now), None);
        for status in ["busy", "waiting", "anything new"] {
            says(&config, 3, "c", status, 20);
            assert_eq!(ended(&state, now), None, "{status}");
        }
        for half in ["", "{\"sessionId\":\"c\",\"status\":\"idle\""] {
            std::fs::write(config.path().join("sessions/3.json"), half).unwrap();
            assert_eq!(ended(&state, now), None);
        }
        // A shell of its may go on.
        for status in ["idle", "shell"] {
            says(&config, 3, "c", status, 100);
            let end = Some(End::Said("done".into()));
            assert_eq!(ended(&state, now), end, "{status}");
        }
        // What it asks is not answered by the next message.
        let transcript = state.transcript_path.as_deref().unwrap();
        std::fs::write(transcript, "").unwrap();
        assert_eq!(ended(&state, now), Some(End::TakenBack));
        state.mode = SessionMode::Approval;
        assert_eq!(ended(&state, now), None);
    }

    #[test]
    fn a_second_claude_at_rest_does_not_end_the_turn_of_the_first() {
        let (config, state) = at_work(&[(10, said("done", "end_turn"))]);
        let lives = std::process::id();
        // Nothing has such a pid.
        let gone = u32::MAX >> 1;
        for (other, status, ends) in [
            (lives, "busy", false),
            (lives, "waiting", false),
            (lives, "anything new", false),
            (lives, "shell", true),
            (gone, "busy", true),
        ] {
            let _ = std::fs::remove_dir_all(config.path().join("sessions"));
            says(&config, other, "c", status, 20);
            says(&config, 1, "c", "idle", 100);
            let ended = ended(&state, HEARD + 5_000).is_some();
            assert_eq!(ended, ends, "{status}");
        }
    }

    #[test]
    fn what_claude_says_is_read_once_for_all_terminals() {
        let (config, state) = at_work(&[(10, said("done", "end_turn"))]);
        says(&config, 1, "c", "idle", 100);
        let mut once = Said::default();
        let now = HEARD + 5_000;
        assert!(missed(&state, &mut once, now).is_some());
        says(&config, 1, "c", "idle", 4_900);
        assert!(missed(&state, &mut once, now).is_some());
        assert!(ended(&state, now).is_none());
    }

    fn prints(tag: &str, text: &str) -> Value {
        let content = format!("<{tag}>{text}</{tag}>");
        json!({ "type": "system", "subtype": "local_command", "content": content })
    }

    #[test]
    fn what_a_compact_prints_tells_how_it_ended() {
        let asks = |name: &str| user(&format!("<command-name>/{name}</command-name>"));
        let fails = |why: &str| prints("local-command-stderr", why);
        let error = "Error: Error during compaction: API Error: 400";
        for (row, end) in [
            (fails(error), End::Failed(error.into())),
            (fails("Error: Compaction canceled."), End::Interrupted),
            (
                prints("local-command-stdout", "Compaction canceled."),
                End::Interrupted,
            ),
            (prints("local-command-stdout", "Compacted"), End::Compacted),
        ] {
            let (config, mut state) = at_work(&[(10, asks("compact")), (10, row)]);
            says(&config, 1, "c", "idle", 20);
            (state.compacting, state.compact_asked) = (true, true);
            assert_eq!(ended(&state, HEARD + 500), None);
            assert_eq!(ended(&state, HEARD + 2_000), Some(end));
            // It goes on for as long as Claude says so.
            says(&config, 1, "c", "busy", 20);
            assert_eq!(ended(&state, HEARD + 2_000), None);
        }
    }

    #[test]
    fn a_compact_at_work_is_not_ended_by_what_else_is_written() {
        let asks = |name: &str| user(&format!("<command-name>/{name}</command-name>"));
        let failed = || prints("local-command-stderr", "Error: no");
        let other = || prints("local-command-stdout", "Set model to Opus");
        let (config, mut state) = at_work(&[
            (-20, asks("compact")),
            (-20, failed()),
            (10, asks("model")),
            (10, other()),
            (20, said("done", "end_turn")),
        ]);
        (state.compacting, state.compact_asked) = (true, true);
        for (status, after) in [("idle", -10), ("busy", 5)] {
            says(&config, 1, "c", status, after);
            assert_eq!(ended(&state, HEARD + 60_000), None);
        }
        // Interrupted, it prints nothing.
        says(&config, 1, "c", "idle", 2_000);
        assert_eq!(ended(&state, HEARD + 2_500), None);
        assert_eq!(ended(&state, HEARD + 3_000), Some(End::TakenBack));
    }

    #[test]
    fn a_missed_end_lets_go_of_subagents_too_and_reads_so_after_a_restart() {
        let store = SessionStore::new();
        let mut hooks = store.subscribe_hooks();
        for event in ["SessionStart", "UserPromptSubmit", "SubagentStart"] {
            store.ingest(HookEvent {
                event: event.into(),
                session_id: "a".into(),
                cwd: None,
                timestamp: None,
                payload: Map::new(),
            });
        }
        let heard = store.get("a").unwrap().heard_at;
        store.end_missed("a", heard - 1, End::Interrupted);
        assert_eq!(store.get("a").unwrap().mode, SessionMode::Responding);
        store.end_missed("a", heard, End::Interrupted);

        let restarted = SessionStore::new();
        restarted.register_managed("a", "/work", "claude");
        let hooks: Vec<_> = std::iter::from_fn(|| hooks.try_recv().ok()).collect();
        restarted.restore_hook_state("a", &hooks);
        for store in [store, restarted] {
            let state = store.get("a").unwrap();
            assert_eq!(state.mode, SessionMode::Input);
            assert_eq!(state.background_tasks, 0);
            assert_eq!(state.last_turn.unwrap().outcome, TurnOutcome::Stopped);
        }
    }
}
