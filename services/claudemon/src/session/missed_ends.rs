//! Ends of a Claude terminal's turns that no hook told of: an interrupt and a
//! `/compact` that fails fire none, and none is heard while no engine runs.
//! Without this its row would say that it works for good, and what is sent to
//! it would wait.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};

use super::checkpoints::is_working;
use super::conversation::{items_from_row, ApiErrorMarking, ConversationItem};
use super::prompt_cache::{now_ms, row_timestamp_ms};
use super::state::{HookEvent, SessionMode, SessionState, Transport};
use super::store::SessionStore;

/// How long a hook may take to arrive after what it tells of is on disk.
const HOOK_TAKES_MS: i64 = 1_000;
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
        for state in store.list_where(working) {
            let (id, heard) = (state.session_id.clone(), state.heard_at);
            let read = tokio::task::spawn_blocking(move || missed(&state, now_ms()));
            if let Ok(Some(end)) = read.await {
                store.end_missed(&id, heard, end);
            }
        }
    }
}

/// How the turn ended that `state` says still runs, if it did.
fn missed(state: &SessionState, now: i64) -> Option<End> {
    let transcript = Path::new(state.transcript_path.as_deref()?);
    let heard = match state.parent_turn_ended {
        // The end of another turn than the one that left subagents at work.
        // A hook from before a restart is known to the second.
        true => state.heard_at + 1_000,
        false => state.heard_at,
    };
    let is_news = |at: i64| at > heard && now - at >= HOOK_TAKES_MS;
    let tail = crate::providers::codex_usage::read_tail(transcript, TAIL)?;
    let mut rows = tail
        .lines()
        .filter_map(|row| serde_json::from_str::<Value>(row).ok());
    if state.compacting && state.compact_asked {
        let (at, end) = end_of_compact(rows)?;
        return is_news(at).then_some(end);
    }
    let last = rows.rfind(|row| {
        matches!(row["type"].as_str(), Some("user" | "assistant")) && row["isSidechain"] != true
    });
    if let Some((at, end)) = last.as_ref().and_then(end_of) {
        return is_news(at).then_some(end);
    }
    // It was interrupted before it said a word, or at work of its own: only
    // Claude itself knows.
    let rests = state.mode == SessionMode::Responding
        && !state.parent_turn_ended
        && at_prompt_since(transcript).is_some_and(is_news);
    rests.then_some(End::Interrupted)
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
                        true if output.contains("Compaction canceled") => End::Interrupted,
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

/// Since when the Claude that writes `transcript` is at its prompt, as it says
/// beside its transcripts for each of its processes.
fn at_prompt_since(transcript: &Path) -> Option<i64> {
    let conversation = transcript.file_stem()?.to_str()?;
    let processes = transcript.ancestors().nth(3)?.join("sessions");
    let said = std::fs::read_dir(processes).ok()?.flatten();
    let said = said.filter(|file| file.path().extension().is_some_and(|end| end == "json"));
    let said = said
        .filter_map(|file| serde_json::from_slice::<Value>(&std::fs::read(file.path()).ok()?).ok());
    let of_it = said.filter(|process| process["sessionId"] == conversation);
    let last = of_it.max_by_key(|process| process["statusUpdatedAt"].as_i64())?;
    (last["status"] == "idle").then(|| last["statusUpdatedAt"].as_i64())?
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
            End::Interrupted | End::Compacted => ("Stop", None),
        };
        let mut payload = Map::new();
        payload.insert(MISSED.to_owned(), Value::from(end == End::Interrupted));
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
            (said("done", "end_turn"), Some(End::Said("done".into()))),
            (user(cut), Some(End::Interrupted)),
            (failed, Some(End::Failed("API Error: overloaded".into()))),
            (said("I look", "tool_use"), None),
            (user("go on"), None),
        ] {
            let rows = [(10, row), (20, child.clone()), (30, other.clone())];
            let (_config, state) = at_work(&rows);
            assert_eq!(missed(&state, HEARD + 2_000), end);
        }
    }

    #[test]
    fn an_end_is_missed_only_after_its_turn_began_and_the_hook_had_time() {
        let end = said("done", "end_turn");
        let (_config, state) = at_work(&[(-10, end.clone())]);
        assert_eq!(missed(&state, HEARD + 60_000), None);
        let (_config, mut state) = at_work(&[(10, end)]);
        assert_eq!(missed(&state, HEARD + 500), None);
        assert!(missed(&state, HEARD + 2_000).is_some());
        // It was heard, and waits for a subagent.
        state.parent_turn_ended = true;
        assert_eq!(missed(&state, HEARD + 60_000), None);
    }

    #[test]
    fn claude_says_itself_that_it_was_interrupted_before_it_said_a_word() {
        let (config, mut state) = at_work(&[(10, user("go on"))]);
        let processes = config.path().join("sessions");
        std::fs::create_dir(&processes).unwrap();
        let says = |pid: u32, of: &str, status: &str, after: i64| {
            let said =
                json!({ "sessionId": of, "status": status, "statusUpdatedAt": HEARD + after });
            std::fs::write(processes.join(format!("{pid}.json")), said.to_string()).unwrap();
        };
        let now = HEARD + 5_000;
        says(1, "another", "idle", 100);
        // One that is gone by now.
        says(2, "c", "idle", -100);
        assert_eq!(missed(&state, now), None);
        says(3, "c", "busy", 20);
        assert_eq!(missed(&state, now), None);
        says(3, "c", "idle", 100);
        assert_eq!(missed(&state, now), Some(End::Interrupted));
        // What it asks is not answered by the next message.
        state.mode = SessionMode::Approval;
        assert_eq!(missed(&state, now), None);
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
            (prints("local-command-stdout", "Compacted"), End::Compacted),
        ] {
            let (_config, mut state) = at_work(&[(10, asks("compact")), (10, row)]);
            (state.compacting, state.compact_asked) = (true, true);
            assert_eq!(missed(&state, HEARD + 500), None);
            assert_eq!(missed(&state, HEARD + 2_000), Some(end));
            // A turn that compacts by itself goes on.
            state.compact_asked = false;
            assert_eq!(missed(&state, HEARD + 2_000), None);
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
        // Nobody has seen what Claude says of itself while it compacts.
        let processes = config.path().join("sessions");
        std::fs::create_dir(&processes).unwrap();
        let idle = json!({ "sessionId": "c", "status": "idle", "statusUpdatedAt": HEARD + 30 });
        std::fs::write(processes.join("1.json"), idle.to_string()).unwrap();
        assert_eq!(missed(&state, HEARD + 60_000), None);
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
