//! Conversations started outside Workspacer, with plain `claude` or `codex`
//! in a terminal, and continued here in a copy.
//!
//! Resuming one in place would have the CLI append to a transcript that is
//! not ours, so the only way in is a fork: Claude's `--fork-session` under
//! our own session id, Codex's `thread/fork`. Nothing here opens the
//! original for writing, and a fork that cannot be made is refused rather
//! than turned into a resume.
//!
//! Claude writes the copy with its first message. A session closed before
//! that has nothing of its own to resume, so its next launch copies again.
//!
//! Claude Code also deletes old transcripts whenever it starts, the original
//! among them. Every launch of a copy asks it not to ([`keep_originals`]).

use std::collections::HashSet;
use std::path::Path;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::spawn::{ForkPlan, ForkedChat, SpawnManagedPayload};
use crate::providers::codex_rollout;
use crate::session::conversation::{claude_says_anything, codex_says_anything};
use crate::session::state::{TurnEnd, TurnOutcome};
use crate::session::{ConversationStore, Provider, SessionState, SessionStore};
use crate::store::Db;

/// Where the original is. The hub finds the file itself; no client names one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Claude's session id, or Codex's thread id.
    pub session: String,
    pub transcript: String,
}

/// Why a copy that has gone on is not simply made again.
pub(super) const LOST: &str =
    "the transcript of this conversation is missing, so it cannot go on. \
     It is not started over from the original, which would leave out what was said here";

/// Turn the resume of a session whose copy was never written back into the
/// fork it began as. An error is why it can be neither resumed nor copied.
pub(super) async fn copy_again_if_unwritten(
    store: &SessionStore,
    db: &Db,
    payload: &mut SpawnManagedPayload,
    session_id: &str,
) -> Result<(), String> {
    if payload.fork || payload.resume.as_deref() != Some(session_id) {
        return Ok(());
    }
    let Some(source) = payload.outside.clone() else {
        return Ok(());
    };
    let (provider, cwd) = (&payload.provider, &payload.cwd);
    match copy_state(store, db, provider, cwd, &source, session_id).await {
        CopyState::Written => return Ok(()),
        CopyState::Lost => return Err(LOST.into()),
        CopyState::Unwritten => {}
    }
    tracing::info!(session = %session_id, "nothing was said in this copy yet; copying the original again");
    payload.resume = Some(source.session);
    payload.fork = true;
    // It still carries on that conversation, which is what this asks for.
    payload.require_resume = false;
    Ok(())
}

/// The sessions the Claude fork `id` was forked from, if nothing was said in it
/// yet: its CLI never wrote it either.
pub(super) async fn unwritten_fork_of(
    store: &SessionStore,
    db: &Db,
    cwd: &str,
    id: &str,
) -> Vec<String> {
    let (owner, fork) = (db.clone(), id.to_owned());
    let origins = tokio::task::spawn_blocking(move || owner.launch_preambles(&fork).origins);
    let origins = origins.await.unwrap_or_default();
    let from = Source {
        session: String::new(),
        transcript: String::new(),
    };
    if origins.is_empty()
        || copy_state(store, db, &Provider::Claude, cwd, &from, id).await != CopyState::Unwritten
    {
        return Vec::new();
    }
    origins
}

/// Turn the resume of such a fork back into the fork it began as, of as much
/// of its source as its chat has.
pub(super) async fn fork_again_if_unwritten(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    payload: &mut SpawnManagedPayload,
    session_id: &str,
) {
    if payload.fork
        || payload.outside.is_some()
        || payload.provider != Provider::Claude
        || payload.resume.as_deref() != Some(session_id)
    {
        return;
    }
    for origin in unwritten_fork_of(store, db, &payload.cwd, session_id).await {
        let mut files = super::spawn::claude_transcripts(store, db, &origin).await;
        if files.is_empty() {
            let state = store.get(&origin);
            let mut state = state
                .unwrap_or_else(|| SessionState::new(origin.clone(), Some(payload.cwd.clone())));
            state.provider = Provider::Claude;
            files.extend(crate::session::claude_subagents::discover_parent(&state).await);
        }
        for file in files {
            let (conv, id, path) = (conv.clone(), session_id.to_owned(), file.clone());
            let found =
                tokio::task::spawn_blocking(move || conv.last_message_in(&id, Path::new(&path)));
            let Ok(Some(resume_at)) = found.await else {
                continue;
            };
            tracing::info!(session = %session_id, source = %origin, "nothing was said in this fork yet; forking again");
            payload.fork_plan = Some(ForkPlan {
                resume_at: Some(resume_at),
                thread: crate::session::state::transcript_id(&file).map(str::to_owned),
                ..ForkPlan::default()
            });
            payload.resume = Some(origin);
            payload.fork = true;
            payload.require_resume = false;
            return;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyState {
    /// It has a conversation of its own to resume.
    Written,
    /// Nothing in it was ever answered.
    Unwritten,
    /// It went on, and what was said is gone.
    Lost,
}

/// Whether session `id` has a conversation of its own to resume. Only what
/// is on disk says so: a message the engine took, the CLI may have died
/// without writing. Waits for an agent of the last engine that may still be
/// writing it.
pub(super) async fn copy_state(
    store: &SessionStore,
    db: &Db,
    provider: &Provider,
    cwd: &str,
    source: &Source,
    id: &str,
) -> CopyState {
    crate::agent_shim::last_agent_gone(id).await;
    let known = store.get(id);
    let answered = known.as_ref().is_some_and(|state| {
        let finished = |turn: &TurnEnd| turn.outcome == TurnOutcome::Finished;
        // Those of any other agent's copy include the original's.
        let called = *provider == Provider::Claude && state.tool_calls > 0;
        called || state.last_turn.as_ref().is_some_and(finished)
    });
    let written = if *provider == Provider::Claude {
        let mut state =
            known.unwrap_or_else(|| SessionState::new(id.to_owned(), Some(cwd.to_owned())));
        state.provider = Provider::Claude;
        crate::session::claude_subagents::discover_parent(&state)
            .await
            .is_some()
    } else {
        // Codex names the thread once it has written it. Never the original.
        codex_rollout::thread_for(id).is_some_and(|thread| thread != source.session)
    };
    if written {
        return CopyState::Written;
    }
    let claude = *provider == Provider::Claude;
    let (db, id) = (db.clone(), id.to_owned());
    let recorded = tokio::task::spawn_blocking(move || {
        use crate::store::history::{can_restore, went_on};
        (claude && can_restore(&db, &id), went_on(&db, &id))
    });
    match recorded.await.unwrap_or_default() {
        (true, _) => CopyState::Written,
        (_, went_on) if answered || went_on => CopyState::Lost,
        _ => CopyState::Unwritten,
    }
}

/// Have a Claude launch of a copy delete no transcripts, or say why it must
/// not go ahead. `original` is the transcript a fork reads.
pub(super) fn keep_originals(
    args: &mut Vec<String>,
    cwd: &str,
    original: Option<&Path>,
) -> Result<(), String> {
    if let Some(original) = original {
        let managed = crate::providers::claude_stream::managed_settings_path();
        policy_spares(super::init::policy_cleanup_days(&managed), original)?;
    }
    super::init::keep_transcripts(args, cwd, settings_dir().as_deref(), false).map_err(unread)
}

/// [`keep_originals`] for a terminal's whole command line, which must resume
/// the copy `id` and hand its arguments on to Claude.
pub(super) fn keep_originals_in_terminal(
    argv: &mut Vec<String>,
    cwd: &str,
    id: &str,
    dir: Option<&Path>,
) -> Result<(), String> {
    if super::spawn::resume_from_argv(argv).as_deref() != Some(id) {
        return Err("a terminal can only resume this conversation's own copy".into());
    }
    let launcher = argv[0].rsplit(['/', '\\']).next().unwrap_or_default();
    let launcher = launcher.to_ascii_lowercase();
    let stem = launcher
        .split_once('.')
        .map_or(launcher.as_str(), |(stem, _)| stem);
    let refused = || {
        Err(format!(
            "Claude Code is started through {launcher} here, which cannot be asked to keep your \
             old conversations. Continue in the chat, or set the path of claude itself in Settings"
        ))
    };
    // These read a command of their own, or run it where our file is not.
    if matches!(
        stem,
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "powershell" | "pwsh" | "wsl" | "ssh"
    ) {
        return refused();
    }
    let mut kept = argv.clone();
    super::init::keep_transcripts(&mut kept, cwd, dir, true).map_err(unread)?;
    let batch = stem == "cmd" || launcher.ends_with(".cmd") || launcher.ends_with(".bat");
    let path = kept.last().map_or("", String::as_str);
    if batch && path.contains(['%', '^', '&', '|', '<', '>', '"']) {
        return refused();
    }
    *argv = kept;
    Ok(())
}

pub(super) fn settings_dir() -> Option<std::path::PathBuf> {
    let launch = super::HOOK_LAUNCH.read().unwrap();
    launch.as_ref().map(|(_, dir)| dir.clone())
}

fn unread(err: anyhow::Error) -> String {
    format!(
        "the Claude Code settings this launch uses could not be read, so the original \
         conversation could not be kept safe; it was not continued ({err:#})"
    )
}

/// Refuse a copy whose start would delete `original` by the machine's policy.
fn policy_spares(days: Option<f64>, original: &Path) -> Result<(), String> {
    let Some(days) = days else {
        return Ok(());
    };
    // One that is gone is refused when it is read.
    let Ok(modified) = std::fs::metadata(original).and_then(|file| file.modified()) else {
        return Ok(());
    };
    let age = modified.elapsed().unwrap_or_default().as_secs_f64() / 86_400.0;
    // A day of margin: the start may be tomorrow's, or the clock off.
    if age < days - 1.0 {
        return Ok(());
    }
    Err(format!(
        "this computer's managed Claude Code settings delete conversations after {days} days, \
         and this one is about that old, so continuing could delete the original; it was not \
         continued"
    ))
}

/// The fork of `source`, read from the file the hub found it in.
pub(super) async fn fork_plan(
    provider: &Provider,
    source: &str,
    outside: &Source,
) -> Result<ForkPlan, (StatusCode, String)> {
    let refuse = |problem: &str| (StatusCode::CONFLICT, problem.to_string());
    let path = Path::new(&outside.transcript);
    let name = path.file_stem().and_then(|stem| stem.to_str());
    let named = name.is_some_and(|name| match provider {
        Provider::Codex => codex_rollout::thread_in(path).as_deref() == Some(source),
        _ => name == source,
    });
    if outside.session != source || !named {
        return Err((
            StatusCode::BAD_REQUEST,
            "the transcript is not that conversation's".into(),
        ));
    }
    let says_anything = match provider {
        Provider::Claude => claude_says_anything,
        Provider::Codex => codex_says_anything,
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "only Claude and Codex conversations can be continued in a copy".into(),
            ))
        }
    };
    let file = path.to_path_buf();
    let says = tokio::task::spawn_blocking(move || says_anything(&file)).await;
    let says = says.unwrap_or_else(|err| Err(std::io::Error::other(err)));
    let says = says.map_err(|err| {
        tracing::warn!(?err, transcript = %outside.transcript, "an outside conversation could not be read");
        refuse("the original conversation could not be read; it may have been deleted")
    })?;
    if !says {
        return Err(refuse("the original conversation has nothing to continue"));
    }
    // Its chat is started from the file, once nothing refuses the start.
    Ok(ForkPlan {
        thread: (*provider == Provider::Codex).then(|| source.to_owned()),
        history: Some(ForkedChat::File(path.to_path_buf())),
        ..ForkPlan::default()
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct Asked {
    ids: Vec<String>,
}

/// `POST /history/known {ids}`: which of these provider conversation ids are
/// already sessions here, `{known: [id…]}`: a live or stopped session's own
/// id, the transcript a hook named for one, or a Codex session's thread. A
/// Claude session proven never used is left out: it has nothing to show.
pub(super) async fn post_known(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Json(asked): Json<Asked>,
) -> impl IntoResponse {
    let found = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
        let live = store.list();
        let unused: HashSet<&str> = live
            .iter()
            .filter(|state| state.is_empty_stopped())
            .map(|state| state.session_id.as_str())
            .collect();
        let mut known = db.history_ids()?;
        known.extend(
            codex_rollout::recorded_threads()
                .into_iter()
                .map(|(_, thread)| thread),
        );
        for state in &live {
            known.insert(state.session_id.clone());
            known.extend(
                state
                    .transcript_path
                    .as_deref()
                    .and_then(|path| Path::new(path).file_stem()?.to_str().map(str::to_owned)),
            );
        }
        Ok(asked
            .ids
            .into_iter()
            .filter(|id| known.contains(id) && !unused.contains(id.as_str()))
            .collect())
    })
    .await;
    match found {
        Ok(Ok(known)) => Json(json!({ "known": known })).into_response(),
        Ok(Err(err)) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stores() -> (SessionStore, Db) {
        let db = Db::open(crate::testtmp::db_path("outside")).unwrap();
        (SessionStore::new(), db)
    }

    fn payload(provider: &str, id: &str, source: &str, transcript: &Path) -> SpawnManagedPayload {
        serde_json::from_value(json!({
            "provider": provider, "cwd": "/work", "session_id": id, "resume": id,
            "outside": {"session": source, "transcript": transcript},
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_claude_conversation_is_read_from_the_file_it_was_found_in() {
        let (dir, path) = crate::session::conversation::tests::transcript_fixture(&[
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"hello"}}),
            json!({"type":"assistant","uuid":"a1","message":{"id":"m","role":"assistant","content":[{"type":"text","text":"hi"}]}}),
        ]);
        let id = "resumable".to_owned();
        let source = Source {
            session: id.clone(),
            transcript: path.clone(),
        };
        let plan = fork_plan(&Provider::Claude, &id, &source).await.unwrap();
        let Some(ForkedChat::File(history)) = plan.history else {
            panic!("its chat is read from the file");
        };
        assert_eq!(history, Path::new(&path));
        assert_eq!(plan.thread, None);
        // Another conversation's file, one that has gone, one with nothing in it.
        assert_eq!(
            fork_plan(&Provider::Claude, "other", &source)
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        std::fs::write(&path, "").unwrap();
        assert!(fork_plan(&Provider::Claude, &id, &source)
            .await
            .unwrap_err()
            .1
            .contains("nothing to continue"));
        drop(dir);
        assert!(fork_plan(&Provider::Claude, &id, &source)
            .await
            .unwrap_err()
            .1
            .contains("could not be read"));
    }

    #[tokio::test]
    async fn a_codex_thread_is_forked_by_its_own_id() {
        let dir = tempfile::tempdir().unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let path = dir
            .path()
            .join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(
            &path,
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}).to_string() + "\n",
        )
        .unwrap();
        let source = Source {
            session: thread.clone(),
            transcript: path.to_string_lossy().into(),
        };
        let plan = fork_plan(&Provider::Codex, &thread, &source).await.unwrap();
        assert_eq!(plan.thread.as_deref(), Some(thread.as_str()));
        assert!(matches!(plan.history, Some(ForkedChat::File(file)) if file == path));
    }

    /// A copy nothing was said in has no transcript: resuming it copies the
    /// original again instead of starting an empty conversation.
    #[tokio::test]
    async fn an_unwritten_copy_is_made_again_on_resume() {
        let (store, db) = stores();
        let id = uuid::Uuid::new_v4().to_string();
        for provider in ["claude", "codex"] {
            let mut launch = payload(provider, &id, "src", Path::new("/x/src.jsonl"));
            copy_again_if_unwritten(&store, &db, &mut launch, &id)
                .await
                .unwrap();
            assert!(launch.fork, "{provider}");
            assert_eq!(launch.resume.as_deref(), Some("src"));
            // An ordinary session's resume is left alone.
            let mut ordinary = payload(provider, &id, "src", Path::new("/x/src.jsonl"));
            ordinary.outside = None;
            copy_again_if_unwritten(&store, &db, &mut ordinary, &id)
                .await
                .unwrap();
            assert!(!ordinary.fork);
        }
    }

    /// The engine counts a message it took; only a transcript says the CLI
    /// wrote it.
    #[tokio::test]
    async fn a_message_nobody_wrote_down_is_no_conversation() {
        let (store, db) = stores();
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        store.register_managed_as(
            &id,
            "/work",
            Provider::Claude,
            None,
            Some(&root.path().to_string_lossy()),
        );
        store.raise_use(
            &id,
            &crate::session::evidence::SessionUse {
                prompts: 2,
                tool_calls: 0,
                first_prompt: Some("go on".into()),
            },
        );
        assert!(store.get(&id).unwrap().conversation_recorded());
        let mut launch = payload("claude", &id, "src", Path::new("/x/src.jsonl"));
        copy_again_if_unwritten(&store, &db, &mut launch, &id)
            .await
            .unwrap();
        assert!(launch.fork);
        let project = root.path().join("projects/-work");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
        let mut launch = payload("claude", &id, "src", Path::new("/x/src.jsonl"));
        copy_again_if_unwritten(&store, &db, &mut launch, &id)
            .await
            .unwrap();
        assert!(!launch.fork);
    }

    /// Resuming the original itself would write to it.
    #[tokio::test]
    async fn a_codex_copy_never_resumes_the_original() {
        if codex_rollout::threads_dir_for_test().is_none() {
            return;
        }
        let (store, db) = stores();
        let id = uuid::Uuid::new_v4().to_string();
        for (thread, fork) in [("src", true), ("copy", false)] {
            codex_rollout::record_thread(&id, thread);
            let mut launch = payload("codex", &id, "src", Path::new("/x/src.jsonl"));
            copy_again_if_unwritten(&store, &db, &mut launch, &id)
                .await
                .unwrap();
            assert_eq!(launch.fork, fork, "{thread}");
        }
        codex_rollout::forget_thread(&id);
    }

    /// What was said in it must not silently be lost to a fresh copy.
    #[tokio::test]
    async fn a_copy_that_went_on_is_not_started_over() {
        use crate::store::history::HistoryFacts;
        let finished = TurnEnd {
            outcome: TurnOutcome::Finished,
            reason: None,
            reply: None,
            at: 1,
        };
        for tools in [true, false] {
            let id = uuid::Uuid::new_v4().to_string();
            let mut state = SessionState::new(id.clone(), Some("/work".into()));
            state.mode = crate::session::SessionMode::Stopped;
            state.user_prompts = 1;
            if tools {
                state.tool_calls = 1;
            } else {
                state.last_turn = Some(finished.clone());
            }
            // Known only from its history, after a restart.
            let (store, db) = stores();
            db.record_history(&[(HistoryFacts::from_state(&state), true)])
                .unwrap();
            let mut launch = payload("claude", &id, "src", Path::new("/x/src.jsonl"));
            let said = copy_again_if_unwritten(&store, &db, &mut launch, &id).await;
            assert_eq!(said.unwrap_err(), LOST, "tools: {tools}");
            assert!(!launch.fork);
        }
    }

    /// The app reopened while the agent it closed is still writing.
    #[tokio::test]
    async fn an_agent_still_writing_is_waited_for() {
        let (store, db) = stores();
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/-work");
        std::fs::create_dir_all(&project).unwrap();
        crate::session::transcript::allow_root(root.path().join("projects"));
        let id = uuid::Uuid::new_v4().to_string();
        let gone = crate::agent_shim::leaving_for_test(&id);
        let mut launch = payload("claude", &id, "src", Path::new("/x/src.jsonl"));
        let resume = copy_again_if_unwritten(&store, &db, &mut launch, &id);
        let exits = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
            gone.send(true).unwrap();
        };
        tokio::join!(resume, exits).0.unwrap();
        assert!(!launch.fork, "a second copy beside the running agent");
    }

    #[test]
    fn a_policy_refuses_only_what_it_would_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("src.jsonl");
        let file = std::fs::File::create(&path).unwrap();
        let aged = |days: f64| {
            let age = std::time::Duration::from_secs_f64(days * 86_400.0);
            file.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
            policy_spares(Some(14.0), &path)
        };
        assert!(aged(0.0).is_ok());
        assert!(aged(12.5).is_ok());
        assert!(aged(13.5).unwrap_err().contains("after 14 days"));
        assert!(aged(60.0).is_err());
        assert!(policy_spares(None, &path).is_ok());
    }

    #[test]
    fn a_terminal_keeps_them_through_any_launcher_or_does_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let kept = |given: &[&str], dir: &Path| {
            let mut argv: Vec<String> = given.iter().map(|arg| arg.to_string()).collect();
            keep_originals_in_terminal(&mut argv, "/", "copy", Some(dir)).map(|()| argv)
        };
        for launcher in [
            &["claude", "--resume", "copy"][..],
            &["/opt/bin/cc-work", "--resume", "copy"],
            &["cmd.exe", "/c", "claude", "--resume", "copy"],
        ] {
            let argv = kept(launcher, dir.path()).unwrap();
            assert_eq!(argv[..launcher.len()], *launcher);
            assert_eq!(argv[launcher.len()], "--settings");
            let doc = std::fs::read(argv.last().unwrap()).unwrap();
            let doc: serde_json::Value = serde_json::from_slice(&doc).unwrap();
            assert_eq!(doc["cleanupPeriodDays"], 36_500);
        }
        // A shell, a path cmd.exe would read as a command, the original.
        for argv in [
            &["sh", "-c", "claude \"$@\"", "_", "--resume", "copy"][..],
            &["pwsh.exe", "-c", "claude", "--resume", "copy"],
        ] {
            assert!(kept(argv, dir.path()).unwrap_err().contains("through"));
        }
        let odd = dir.path().join("a&b");
        assert!(kept(&["cmd.exe", "/c", "claude", "--resume", "copy"], &odd).is_err());
        assert!(kept(&["claude", "--resume", "src"], dir.path()).is_err());
    }
}
