//! The history recorder: writes every agent session into SQLite and keeps a
//! copy of its transcript (docs/session-roster.md §5).
//!
//! Hook persistence (`spawn_persistence_task`) only ever saw Claude hook
//! events, so stream and managed sessions had no row and vanished from History
//! once evicted from memory. This task follows the session-update stream
//! instead, which every provider drives:
//!
//! - A row is written on every mode change (or change of the transport or
//!   config root it runs with), and at most every
//!   [`RECORD_EVERY`] otherwise. A row is only *created* for a session seen in
//!   an agent mode, so terminal shells, which share the spawn path, never
//!   enter History.
//! - What a turn used often comes after the mode change that ends it, so a
//!   status line of a session at rest that says something new is written too.
//! - When a session stops, its transcript is copied. Every [`SWEEP_EVERY`],
//!   resident sessions are re-recorded and their transcripts re-copied when
//!   size or mtime changed. Copies run on their own worker so a large file
//!   never delays row writes.
//! - Broadcast lag is repaired by a sweep, not by replaying the missed updates.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast::error::RecvError, mpsc};

use crate::session::state::{SubagentStatus, Used};
use crate::session::{SessionMode, SessionState, SessionStore};
use crate::store::history::{self, HistoryFacts};
use crate::store::Db;

/// Longest gap between two row writes for a session whose mode is unchanged.
pub(crate) const RECORD_EVERY: Duration = Duration::from_secs(30);
/// Re-record and re-copy cadence for resident sessions.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(5 * 60);
/// Queued copies beyond this are dropped; the next sweep catches them up.
const COPY_QUEUE: usize = 256;

pub(crate) fn spawn(store: SessionStore, db: Db) {
    let (copy_tx, copy_rx) = mpsc::channel(COPY_QUEUE);
    tokio::spawn(copy_worker(store.clone(), db.clone(), copy_rx));
    tokio::spawn(async move {
        Recorder::new(store, db, copy_tx).run().await;
    });
}

struct Recorder {
    store: SessionStore,
    db: Db,
    copies: mpsc::Sender<SessionState>,
    seen_agent: HashSet<String>,
    last: HashMap<String, (Mark, Instant)>,
    /// The last sweep's look for transcripts.
    settling: Option<tokio::task::JoinHandle<()>>,
}

/// What a row write is due on whenever it changes: the session's mode, the
/// transport and config root it runs with (what a restarted engine needs to
/// read and resume it, stamped once at its launch), whether it was used, and
/// why it stopped and how and when its last turn ended (dropped when a paused or cut
/// off session is ended), when it last surfaced, which subagents it has,
/// which transcripts it left behind, and what it used, once it rests: while it
/// works that changes all the time.
type Mark = (
    SessionMode,
    crate::session::state::Transport,
    Option<String>,
    bool,
    Option<String>,
    Option<(crate::session::state::TurnOutcome, i64)>,
    Option<i64>,
    Vec<(String, SubagentStatus, bool)>,
    Vec<String>,
    Option<Used>,
);

fn mark(state: &SessionState) -> Mark {
    (
        state.mode,
        state.transport.clone(),
        state.config_root.clone(),
        state.conversation_recorded(),
        state.stop_reason.clone(),
        state.last_turn.as_ref().map(|turn| (turn.outcome, turn.at)),
        state.surfaced_at,
        { state.subagents.iter() }
            .map(|sub| (sub.id.clone(), sub.status, sub.workflow_run.is_some()))
            .collect(),
        state.earlier_transcripts.clone(),
        (state.status_line.as_ref())
            .filter(|_| state.mode != SessionMode::Responding)
            .map(Used::from),
    )
}

impl Recorder {
    fn new(store: SessionStore, db: Db, copies: mpsc::Sender<SessionState>) -> Self {
        Self {
            store,
            db,
            copies,
            seen_agent: HashSet::new(),
            last: HashMap::new(),
            settling: None,
        }
    }

    async fn run(mut self) {
        let mut updates = self.store.subscribe();
        let mut used = self.store.subscribe_status_lines();
        let mut sweep = tokio::time::interval(SWEEP_EVERY);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                update = updates.recv() => match update {
                    Ok(update) => {
                        if update.event == "SessionRemoved" {
                            // Failed spawns and deletes from History. A later
                            // life of the id starts from scratch.
                            self.seen_agent.remove(&update.session_id);
                            self.last.remove(&update.session_id);
                            continue;
                        }
                        // What it used comes on its own, and is newer than the
                        // events that are still in line here.
                        let mut state = update.state;
                        if let Some(now) = self.store.get(&state.session_id) {
                            state.status_line = now.status_line;
                        }
                        self.observe(state).await;
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "history recorder lagged; sweeping");
                        self.sweep().await;
                    }
                    Err(RecvError::Closed) => break,
                },
                // Not the update's own line: the session may be gone by now.
                line = used.recv() => match line {
                    Ok(line) => {
                        if let Some(state) = self.store.get(&line.session_id) {
                            self.observe(state).await;
                        }
                    }
                    Err(RecvError::Lagged(_)) => self.sweep().await,
                    Err(RecvError::Closed) => break,
                },
                _ = sweep.tick() => self.sweep().await,
            }
        }
    }

    async fn observe(&mut self, state: SessionState) {
        let id = state.session_id.clone();
        if history::agent_mode(state.mode) {
            self.seen_agent.insert(id.clone());
        }
        let now = mark(&state);
        let prior = self.last.get(&id);
        let stopping = prior.is_none_or(|(was, _)| was.0 != state.mode);
        let changed = prior.is_none_or(|(was, _)| *was != now);
        let due = prior.is_none_or(|(_, at)| at.elapsed() >= RECORD_EVERY);
        if !changed && !due {
            return;
        }
        self.last.insert(id, (now, Instant::now()));
        let stopped = state.mode == SessionMode::Stopped;
        self.write(vec![state.clone()]).await;
        if stopping && stopped {
            // Off this loop: a look at the disk must not hold up row writes.
            let (store, id) = (self.store.clone(), state.session_id.clone());
            tokio::spawn(async move { store.settle_stopped(&id).await });
            self.queue_copy(state);
        }
    }

    /// Re-record every resident session and queue a change-only copy for each.
    async fn sweep(&mut self) {
        let states = self.store.list();
        for state in &states {
            if history::agent_mode(state.mode) {
                self.seen_agent.insert(state.session_id.clone());
            }
            self.last
                .insert(state.session_id.clone(), (mark(state), Instant::now()));
        }
        self.write(states.clone()).await;
        // A stop missed in a lag, a look that boot did not wait for, or an
        // answer due another look. Off this loop, one at a time.
        if self.settling.as_ref().is_none_or(|task| task.is_finished()) {
            let store = self.store.clone();
            self.settling = Some(tokio::spawn(async move { store.settle_restored().await }));
        }
        for state in states {
            self.queue_copy(state);
        }
    }

    async fn write(&self, states: Vec<SessionState>) {
        if states.is_empty() {
            return;
        }
        let facts: Vec<_> = states
            .iter()
            .map(|s| {
                (
                    HistoryFacts::from_state(s),
                    // A terminal agent without hooks never leaves Unknown;
                    // its transcript, found as it closed, says it is one.
                    self.seen_agent.contains(&s.session_id)
                        || (s.provider.is_claude() && s.transcript_path.is_some()),
                )
            })
            .collect();
        let db = self.db.clone();
        match tokio::task::spawn_blocking(move || db.record_history(&facts)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(?err, "recording session history failed"),
            Err(err) => tracing::warn!(?err, "history write task panicked"),
        }
    }

    fn queue_copy(&self, state: SessionState) {
        // Full queue: dropped here, retried by the next sweep.
        let _ = self.copies.try_send(state);
    }
}

async fn copy_worker(store: SessionStore, db: Db, mut rx: mpsc::Receiver<SessionState>) {
    while let Some(state) = rx.recv().await {
        match copy_one(&db, &state).await {
            Ok(true) => store.note_conversation_on_record(&state.session_id),
            Ok(false) => {}
            Err(err) => {
                tracing::debug!(?err, session = %state.session_id, "transcript copy skipped");
            }
        }
    }
}

/// The provider's transcript for a session, confined to where that provider
/// writes. `None` for providers without a file transcript.
pub(crate) async fn source_transcript(state: &SessionState) -> Option<PathBuf> {
    crate::providers::adapter::session_adapter(state)
        .source_transcript(state)
        .await
}

/// Whether the session has a transcript to copy.
async fn copy_one(db: &Db, state: &SessionState) -> anyhow::Result<bool> {
    let Some(path) = source_transcript(state).await else {
        return Ok(false);
    };
    let db = db.clone();
    let id = state.session_id.clone();
    let provider = state.provider.clone();
    // Only a Claude transcript's path is a row field worth learning.
    let learned = state.transcript_path.is_none()
        && crate::providers::adapter::session_adapter(state).writes_claude_transcript();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if learned {
            db.note_transcript_path(&id, &path.to_string_lossy())?;
        }
        history::copy_transcript(&db, &id, provider.as_str(), &path)?;
        Ok(())
    })
    .await??;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::conversation::tests::{transcript_fixture, two_turn_rows};
    use crate::session::{HookEvent, PendingWrite};

    async fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
        for _ in 0..500 {
            if let Some(value) = probe() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition never held");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_sessions_are_recorded_shells_are_not_and_stops_copy_the_transcript() {
        let store = SessionStore::new();
        let db = Db::open(crate::testtmp::db_path("recorder")).unwrap();
        spawn(store.clone(), db.clone());
        // Let the recorder subscribe before the first update.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // A terminal shell: a PTY spawn that never leaves Unknown, then exits.
        // It must not enter History.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        store.register_spawn("sh", "/w", crate::session::store::WrapperHandle { tx });
        let generation = store.claim_generation("sh");
        store.release_spawn("sh", generation);
        assert_eq!(store.get("sh").unwrap().mode, SessionMode::Stopped);

        // A managed Codex session working, then stopping.
        store.register_managed("m1", "/w", "codex");
        store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
        let row = until(|| db.history_row("m1").unwrap()).await;
        assert_eq!(row.provider(), "codex");
        store.set_managed_mode("m1", SessionMode::Stopped, PendingWrite::Keep);
        until(|| db.history_row("m1").unwrap().and_then(|r| r.ended_at)).await;
        // Updates are processed in order, so "sh" was decided before "m1".
        assert!(db.history_row("sh").unwrap().is_none());

        // A Claude session with a transcript gets a copy when it stops.
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        store.register_managed("c1", "/work", "claude");
        let mut start = HookEvent {
            event: "SessionStart".into(),
            session_id: "c1".into(),
            cwd: Some("/work".into()),
            timestamp: None,
            payload: serde_json::Map::new(),
        };
        start
            .payload
            .insert("transcript_path".into(), transcript.clone().into());
        store.ingest(start);
        store.set_managed_mode("c1", SessionMode::Input, PendingWrite::Keep);
        until(|| db.history_row("c1").unwrap()).await;
        store.set_managed_mode("c1", SessionMode::Stopped, PendingWrite::Keep);
        let copy = until(|| db.history_row("c1").unwrap().and_then(|r| r.copy)).await;
        assert_eq!(copy.original, transcript);
        assert_eq!(
            std::fs::read(&copy.copy).unwrap(),
            std::fs::read(&transcript).unwrap()
        );
    }

    /// What a stream session was used for reaches its row as it happens, and
    /// a restarted engine still lists it. One stopped unused is found out
    /// when it stops, and its row says so to everyone watching.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_used_stream_session_is_recorded_as_used_and_an_unused_one_as_unused() {
        use crate::session::evidence::SessionUse;
        use crate::session::state::Transport;
        let store = SessionStore::new();
        let db = Db::open(crate::testtmp::db_path("recorder-use")).unwrap();
        spawn(store.clone(), db.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let root = crate::testtmp::dir().join(format!("use-root-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.to_string_lossy().into_owned();
        let mut updates = store.subscribe();
        for id in ["use-1", "idle-2"] {
            let stream = Some(Transport::Stream);
            store.register_managed_as(id, "/work/use", "claude", stream, Some(&root));
        }
        let mut used = SessionUse {
            prompts: 1,
            tool_calls: 0,
            first_prompt: Some("fix the login".into()),
        };
        store.raise_use("use-1", &used);
        // Written on the first sign of use, not at the turn's end.
        let row = until(|| {
            db.history_row("use-1")
                .unwrap()
                .filter(|row| row.user_prompts == 1)
        })
        .await;
        assert_eq!(row.first_prompt.as_deref(), Some("fix the login"));
        used.tool_calls = 3;
        store.raise_use("use-1", &used);
        for id in ["use-1", "idle-2"] {
            store.set_managed_mode(id, SessionMode::Stopped, PendingWrite::Keep);
        }
        until(|| {
            db.history_row("use-1")
                .unwrap()
                .filter(|r| r.tool_calls == 3)
        })
        .await;
        // The unused row is settled and published again, saying so.
        until(|| {
            updates
                .try_recv()
                .ok()
                .filter(|update| update.session_id == "idle-2" && update.state.is_empty_stopped())
        })
        .await;
        assert!(!store.get("use-1").unwrap().is_empty_stopped());

        let restarted = SessionStore::new();
        restarted.hydrate(db.load_recent_sessions(10).unwrap());
        restarted.settle_restored().await;
        let state = restarted.get("use-1").unwrap();
        assert_eq!((state.user_prompts, state.tool_calls), (1, 3));
        assert!(!state.is_empty_stopped());
        assert!(restarted.get("idle-2").unwrap().is_empty_stopped());

        // Evicted from memory and resumed: it counts on from its history.
        let resumed = SessionStore::new();
        resumed.register_managed("use-1", "/work/use", "claude");
        resumed.restore_use(&db, "use-1");
        assert_eq!(resumed.session_use("use-1").prompts, 1);
        assert_eq!(resumed.session_use("use-1").tool_calls, 3);
    }

    /// A Claude stream session started with no message and never used gets
    /// one record, at its registration, before the app may close: that row
    /// already says it ran on the stream transport and where its CLI writes
    /// (its config root), so a restarted engine rebuilds it as it was and
    /// can still vouch that it never wrote a transcript. Before, the row
    /// read `pty` with no config root, and the session read Paused after a
    /// restart, then failed to resume ("No conversation found").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unused_stream_session_is_recorded_with_its_transport_and_config_root() {
        use crate::session::state::Transport;
        let store = SessionStore::new();
        let db = Db::open(crate::testtmp::db_path("recorder-idle")).unwrap();
        spawn(store.clone(), db.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let root = crate::testtmp::dir().join(format!("idle-root-{}", std::process::id()));
        let root_text = root.to_string_lossy().into_owned();
        store.register_managed_as(
            "idle-1",
            "/work/idle",
            "claude",
            Some(Transport::Stream),
            Some(&root_text),
        );
        let row = until(|| db.history_row("idle-1").unwrap()).await;
        assert_eq!(row.transport(), "stream");
        assert_eq!(row.config_root.as_deref(), Some(root_text.as_str()));

        // A restarted engine: the row is all it has of it.
        let restarted = SessionStore::new();
        restarted.hydrate(
            db.load_recent_sessions(10)
                .unwrap()
                .into_iter()
                .filter(|s| s.id == "idle-1")
                .collect(),
        );
        let state = restarted.get("idle-1").expect("rebuilt");
        assert_eq!(state.transport, Transport::Stream);
        assert_eq!(state.config_root.as_deref(), Some(root_text.as_str()));

        // A row first written without them is written again once the row
        // has them: a change of transport or root is due a write too.
        store.register_managed("late-1", "/work/late", "claude");
        until(|| db.history_row("late-1").unwrap()).await;
        store.set_transport("late-1", Transport::Stream);
        store.set_config_root("late-1", &root_text);
        // Any update of it, its mode unchanged.
        store.set_observed_permission_mode("late-1", "plan");
        let row = until(|| {
            db.history_row("late-1")
                .unwrap()
                .filter(|r| r.config_root.is_some())
        })
        .await;
        assert_eq!(row.transport(), "stream");
    }

    /// An agent reports the last turn's usage after the turn has ended, and
    /// then the power goes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_last_turn_used_is_on_record_while_the_agent_rests() {
        use crate::session::evidence::SessionUse;
        use crate::session::state::StatusLine;
        let store = SessionStore::new();
        let db = Db::open(crate::testtmp::db_path("recorder-rests")).unwrap();
        spawn(store.clone(), db.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        store.register_managed("rests-1", "/work/rests", "acp");
        let mode = |mode| store.set_managed_mode("rests-1", mode, PendingWrite::Keep);
        let spent = |tokens| {
            let used = Used {
                input_tokens: Some(tokens),
                ..Default::default()
            };
            store.apply_status_line("rests-1", StatusLine::from(used));
        };
        let on_record = || db.shown("rests-1").unwrap().used?.input_tokens;
        mode(SessionMode::Input);
        spent(100);
        until(|| (on_record() == Some(100)).then_some(())).await;
        mode(SessionMode::Responding);
        // That it works is on record once this is, which comes after it.
        let said = SessionUse {
            prompts: 1,
            tool_calls: 0,
            first_prompt: Some("dig".into()),
        };
        store.raise_use("rests-1", &said);
        until(|| {
            let row = db.history_row("rests-1").unwrap();
            row.filter(|row| row.user_prompts == 1)
        })
        .await;
        // Not one write for each of these.
        for tokens in 101..200 {
            spent(tokens);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(on_record() < Some(199));
        mode(SessionMode::Input);
        until(|| (on_record() == Some(199)).then_some(())).await;
        spent(300);
        until(|| (on_record() == Some(300)).then_some(())).await;
        // Both are in line at once, in whatever order they are taken.
        for tokens in 301..340 {
            mode(SessionMode::Responding);
            tokio::time::sleep(Duration::from_millis(5)).await;
            mode(SessionMode::Input);
            spent(tokens);
            tokio::time::sleep(Duration::from_millis(30)).await;
            until(|| (on_record() == Some(tokens)).then_some(())).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_a_session_used_and_its_plan_are_on_its_row_after_a_restart() {
        use crate::session::state::{Plan, PlanStatus, PlanStep, StatusLine, Used};
        let store = SessionStore::new();
        let db = Db::open(crate::testtmp::db_path("recorder-used")).unwrap();
        spawn(store.clone(), db.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        store.register_managed("used-1", "/work/used", "acp");
        let conv = crate::session::ConversationStore::new();
        let plan = Plan {
            steps: vec![PlanStep {
                content: "dig".into(),
                status: PlanStatus::Pending,
                active_form: None,
            }],
            updated_at: None,
        };
        store.set_plan(&conv, "used-1", plan.clone());
        let used = Used {
            input_tokens: Some(300),
            cost_usd: Some(4.0),
            ..Default::default()
        };
        store.apply_status_line("used-1", StatusLine::from(used.clone()));
        store.set_managed_mode("used-1", SessionMode::Stopped, PendingWrite::Keep);
        until(|| db.shown("used-1").unwrap().used).await;

        let restarted = SessionStore::new();
        restarted.hydrate(db.load_recent_sessions(10).unwrap());
        restarted.restore_shown("used-1", db.shown("used-1").unwrap());
        let state = restarted.get("used-1").unwrap();
        assert_eq!(state.plan, Some(plan));
        assert_eq!(
            state.status_line.as_ref().map(Used::from),
            Some(used.clone())
        );
        // Resumed, also when it is no longer in memory.
        assert_eq!(restarted.used(&db, "used-1"), used);
        assert_eq!(SessionStore::new().used(&db, "used-1"), used);
    }
}
