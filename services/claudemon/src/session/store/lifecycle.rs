//! Managed-session lifecycle and driver-owned row writes: registration and
//! teardown, compaction, background tasks, subagents, artifact enrichment,
//! provider status, and idle shutdown.

use super::*;
use crate::session::claude_subagents::{is_full, MAX_CHILDREN};
use crate::session::codex_controls::{CodexGoal, WindowsSandboxStatus};
use std::collections::HashSet;

/// A host's live idle-shutdown threshold; `None` = off.
pub type IdleShutdownSource = Arc<dyn Fn() -> Option<std::time::Duration> + Send + Sync + 'static>;

/// How long provider-status changes are gathered into one row publish.
pub const STATUS_PUBLISH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

/// Added to a one-shot wake: the turn it starts is not instant.
const WAKE_SLACK_MS: i64 = 2 * 60 * 1000;
/// The CLI drops a scheduled job after seven days.
const JOB_LIFE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// A Claude agent arranging its own next turn (`ScheduleWakeup`,
/// `CronCreate`, `CronDelete`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduledWake {
    /// One wake, this many seconds from now; `0` calls it off.
    Once(u64),
    JobAdded,
    JobRemoved,
}

/// The wakes one session still has to come, in epoch milliseconds.
#[derive(Debug, Default)]
pub(super) struct ScheduledWakes {
    once_until: i64,
    jobs: u32,
    jobs_until: i64,
}

impl SessionStore {
    /// Stop daemon-owned children and reap PTYs before an embedded host drops
    /// its runtime. Work happens on the blocking pool, never on the UI thread.
    ///
    /// When detaching (see [`crate::agent_shim::detaching`]), agents running
    /// under a shim are left alone: their drivers are dropped with the runtime
    /// and a later engine reattaches to them.
    pub(crate) async fn shutdown_children(&self) {
        // Pre-warms are killed outright, detaching or not: none was adopted,
        // and a later engine would only kill them (see `warm`).
        self.warm.discard(None, None);
        let detaching = crate::agent_shim::detaching();
        let managed: Vec<String> = self
            .channels
            .inputs
            .iter()
            .map(|entry| entry.key().clone())
            .filter(|id| !(detaching && crate::agent_shim::is_shimmed(id)))
            .collect();
        for id in &managed {
            self.note_cut(id);
            self.terminate_managed(id);
        }
        let terminals: Vec<_> = self
            .pty
            .ptys
            .iter()
            .filter(|entry| !(detaching && entry.value().is_shim()))
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        for (id, _) in &terminals {
            self.note_cut(id);
        }
        let handles: Vec<_> = terminals.into_iter().map(|(_, handle)| handle).collect();
        self.kill_all_ptys();
        let mut reapers = tokio::task::JoinSet::new();
        for handle in handles {
            reapers.spawn_blocking(move || handle.reap_blocking());
        }
        while let Some(result) = reapers.join_next().await {
            if let Err(error) = result {
                tracing::warn!(?error, "PTY shutdown reaper failed");
            }
        }
        self.wait_for_last_words(&managed).await;
    }

    /// The live driver of `session_id` puts nothing into its chat any more: it
    /// only sees its agent off, which can take seconds.
    pub(crate) fn said_last_words(&self, session_id: &str) {
        let generation = self.spawn_generation(session_id);
        self.last_words.insert(session_id.to_owned(), generation);
    }

    /// The live driver of `session_id` is at its end, and reads what its agent
    /// left before it says its last words.
    pub(crate) fn is_ending(&self, session_id: &str) {
        let generation = self.spawn_generation(session_id);
        self.ending.insert(session_id.to_owned(), generation);
    }

    /// Wait for a driver of `session_id` that is at its end, so that its next
    /// one does not take in the same again.
    pub(crate) async fn last_driver_over(&self, session_id: &str) {
        let Some(ending) = self.ending.get(session_id).map(|ending| *ending) else {
            return;
        };
        if ending == self.spawn_generation(session_id) {
            self.wait_for_last_words(&[session_id.to_owned()]).await;
        }
    }

    /// Wait for the drivers of `sessions`, all told to end: a message they
    /// were given last, and what became of it, goes into the chat first.
    async fn wait_for_last_words(&self, sessions: &[String]) {
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(3);
        let saves = |id: &&String| {
            let provider = self.get(id).map(|state| state.provider);
            { provider.and_then(|id| crate::providers::adapter::managed_adapter(&id)) }.is_some()
        };
        let mut waiting: Vec<&String> = sessions.iter().filter(saves).collect();
        let until = tokio::time::Instant::now() + LIMIT;
        loop {
            waiting.retain(|id| {
                let said = self.last_words.get(*id).map_or(0, |said| *said);
                said < self.spawn_generation(id)
            });
            if waiting.is_empty() {
                return;
            }
            if tokio::time::Instant::now() >= until {
                tracing::warn!(sessions = ?waiting, "drivers still at work when their chats close");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    //
    // A "managed" session is one whose telemetry comes from a provider adapter
    // (OpenCode `serve`, Codex `app-server`) rather than Claude's hooks +
    // transcript + statusLine. The adapter drives the state machine and
    // conversation directly via the methods below; there is no PTY wrapper or
    // byte buffer (observation is structured, not a terminal stream).

    /// Register a managed session and announce it like a spawn. Starts in
    /// `Input` (ready to accept a prompt). Idempotent on the id.
    ///
    /// A managed session emits no PTY bytes, but we still create an (empty)
    /// output buffer + byte channel so the renderer's viewer-attach path
    /// (`/sessions/:id/stream`) works uniformly — it simply never receives any
    /// bytes; the conversation/state/status streams carry the real telemetry.
    pub fn register_managed(
        &self,
        session_id: &str,
        cwd: &str,
        provider: impl Into<Provider>,
    ) -> SessionState {
        self.register_managed_as(session_id, cwd, provider, None, None)
    }

    /// [`Self::register_managed`], with the transport and the Claude config
    /// root the launch runs with stamped on the row before its `Spawn`
    /// update. The history recorder writes a row at that update; a session
    /// that is never used (started with no message) may get no other record
    /// before the app closes, and its row, all a restarted engine has of it,
    /// must say how it ran and where its CLI writes, or the engine can no
    /// longer vouch that it never wrote a transcript (`never_written`).
    pub fn register_managed_as(
        &self,
        session_id: &str,
        cwd: &str,
        provider: impl Into<Provider>,
        transport: Option<Transport>,
        config_root: Option<&str>,
    ) -> SessionState {
        let provider = provider.into();
        let fresh_epoch = self.fresh_context_telemetry_epoch();
        let state = {
            let mut entry = self
                .states
                .entry(session_id.to_string())
                .or_insert_with(|| {
                    SessionState::new(session_id.to_string(), Some(cwd.to_string()))
                });
            entry.mode = SessionMode::Input;
            entry.stop_reason = None;
            entry.turn = Default::default();
            entry.never_written = false;
            entry.looked_at = None;
            // With the row's first word of this life, not after it: a client
            // must not read the last life's refusal as this one's.
            entry.provider_status.resume_refused = false;
            entry.provider_status.start_failed = None;
            entry.provider_status.exit_reason = None;
            entry.provider = provider;
            if let Some(transport) = transport {
                entry.transport = transport;
                entry.transport_assumed = false;
            }
            if let Some(root) = config_root {
                entry.config_root = Some(crate::session::account_usage::normalize_root(root));
            }
            entry.execution_engine = self.engines.metadata(session_id);
            entry.context_telemetry_epoch = fresh_epoch;
            entry.status_line = None;
            entry.clone()
        };
        self.pty.ensure_output(session_id);
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Spawn".to_string(),
            state: state.clone(),
        });
        // Idle accounting starts with the life: a session nobody ever sends
        // anything to is still shut down once its threshold passes.
        self.managed_activity.insert(
            session_id.to_string(),
            (tokio::time::Instant::now(), self.next_activity_seq()),
        );
        state
    }

    /// Record the permission mode the provider reported for this session
    /// ([`SessionState::permission_mode`]), broadcasting only a change.
    pub fn set_observed_permission_mode(&self, session_id: &str, mode: &str) {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            if entry.permission_mode.as_deref() == Some(mode) {
                return;
            }
            entry.permission_mode = Some(mode.to_string());
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
    }

    /// Apply `f` to the session's [`crate::session::provider_status::ProviderStatus`]
    /// and publish the row when `f` reports a change.
    pub fn update_provider_status(
        &self,
        session_id: &str,
        f: impl FnOnce(&mut crate::session::provider_status::ProviderStatus) -> bool,
    ) -> bool {
        {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return false;
            };
            if !f(&mut entry.provider_status) {
                return false;
            }
            let entry = &mut *entry;
            if let Some(caps) = entry
                .status_line
                .as_mut()
                .and_then(|line| line.capabilities.as_mut())
            {
                entry.provider_status.sync_capabilities(caps);
            }
            entry.updated_at = OffsetDateTime::now_utc();
        }
        // A message's queued/started/completed and a hook's start/response
        // land milliseconds apart.
        self.publish_soon(session_id);
        true
    }

    /// Publish the row within [`STATUS_PUBLISH_DEBOUNCE`], coalesced per
    /// session. The row itself is current at once (any read sees it).
    pub(super) fn publish_soon(&self, session_id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            if let Some(state) = self.native_get(session_id) {
                let _ = self.update_tx.send(SessionUpdate {
                    session_id: session_id.to_string(),
                    event: "Managed".to_string(),
                    state,
                });
            }
            return;
        };
        if self.status_publishes.insert(session_id.to_string()) {
            let store = self.clone();
            let session_id = session_id.to_string();
            runtime.spawn(async move {
                tokio::time::sleep(STATUS_PUBLISH_DEBOUNCE).await;
                store.status_publishes.remove(&session_id);
                if let Some(state) = store.states.get(&session_id).map(|s| s.clone()) {
                    let _ = store.update_tx.send(SessionUpdate {
                        session_id,
                        event: "Managed".to_string(),
                        state,
                    });
                }
            });
        }
    }

    /// Fold one Claude stream frame into the session's subagent rows (see
    /// [`crate::session::claude_subagents::stream_frame`]); broadcast only on change.
    pub fn observe_claude_stream_subagents(&self, session_id: &str, frame: &Value) -> bool {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return false;
            };
            if !crate::session::claude_subagents::stream_frame(&mut entry, frame) {
                return false;
            }
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
        true
    }

    /// Mutate a session's background-task list in place. `f` reports whether
    /// it changed anything a client can see; only then is the row broadcast.
    /// Never touches the mode or the `background_tasks` count.
    pub fn update_background_task_list(
        &self,
        session_id: &str,
        f: impl FnOnce(&mut Vec<crate::session::background_tasks::BackgroundTask>) -> bool,
    ) -> bool {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return false;
            };
            if !f(&mut entry.background_task_list) {
                return false;
            }
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
        true
    }

    /// [`Self::update_background_task_list`] for a managed (non-Claude)
    /// provider whose task rows ARE its ambient work (Codex background
    /// terminals): the wire `background_tasks` count is re-derived from the
    /// rows and the subagents, the same derivation `apply_subagent_update`
    /// uses, so the two can never disagree.
    pub fn update_managed_background_tasks(
        &self,
        session_id: &str,
        f: impl FnOnce(&mut Vec<crate::session::background_tasks::BackgroundTask>) -> bool,
    ) -> bool {
        self.mutate_row(session_id, |entry| {
            if !f(&mut entry.background_task_list) {
                return false;
            }
            entry.background_tasks = entry.managed_background_count();
            true
        })
    }

    /// Whether this session is adapter-driven (OpenCode/Codex/Pi), i.e. it has a
    /// managed prompt channel rather than a Claude hook + PTY lifecycle.
    pub fn is_managed(&self, session_id: &str) -> bool {
        self.channels.inputs.contains_key(session_id)
    }

    /// Whether `session_id` was just started and its driver does not take
    /// messages yet: the row says `Input` from the spawn on, but the driver
    /// registers its prompt channel only once its CLI process is up.
    fn driver_starting(&self, session_id: &str) -> bool {
        self.managed_activity.contains_key(session_id)
            && !self.is_managed(session_id)
            // An outside engine takes its own messages; no channel comes here.
            && self.engines.pausable(session_id)
            && self.wrapper(session_id).is_none()
            && self
                .states
                .get(session_id)
                .is_some_and(|state| state.mode != SessionMode::Stopped)
    }

    /// Wait, up to `limit`, for a session that was just started to take
    /// messages. Returns at once for every other session. A message sent the
    /// moment a spawn answered would otherwise be refused. It is not queued:
    /// a sender is told "accepted" only once a driver has the message.
    pub async fn driver_started(&self, session_id: &str, limit: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        while self.driver_starting(session_id) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Externally terminate a managed session. Dropping its prompt channel makes
    /// the adapter's driver loop see `rx.recv() == None` and break, which runs its
    /// cleanup (kills the provider server + TUI child) and then calls
    /// `deregister_managed`. This is the only external kill path for managed
    /// sessions — without it, closing a pane leaves the `codex app-server` /
    /// `opencode serve` process and its driver task running forever.
    pub fn terminate_managed(&self, session_id: &str) -> bool {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.stop(self, session_id);
        }
        self.native_terminate_managed(session_id)
    }

    pub(crate) fn native_terminate_managed(&self, session_id: &str) -> bool {
        // Removing the sender drops it (submit_message only holds transient
        // clones), so the driver's `rx.recv()` resolves to None and the loop exits.
        self.channels.release(session_id)
    }

    /// Tear down a managed session: drop its prompt + decision channels
    /// (signalling the driver to stop), release its terminal resources (the
    /// attached TUI's byte buffer + broadcast + input wrapper), and mark it
    /// Stopped. Idempotent — safe whether reached via `terminate_managed` or the
    /// driver loop exiting on its own.
    /// `generation` is the token the caller claimed when it spawned. A driver
    /// whose process has finally wound down after a restart no longer owns the
    /// id, and must not wipe the successor's channels or tombstone its row —
    /// see [`SessionStore::generations`].
    /// Returns whether the teardown actually ran. A superseded caller gets
    /// `false` and must not proceed to drop anything else belonging to the id —
    /// the conversation in particular, which has no transcript to rebuild from
    /// for driver-fed providers.
    #[must_use]
    pub fn deregister_managed(&self, session_id: &str, generation: u64) -> bool {
        self.deregister_managed_with(session_id, generation, || {})
    }

    /// Include provider-owned shared state (e.g. conversation) in the teardown
    /// transaction, before a successor can publish its row or history.
    pub(crate) fn deregister_managed_with(
        &self,
        session_id: &str,
        generation: u64,
        after: impl FnOnce(),
    ) -> bool {
        if let Some(scope) = &self.execution_scope {
            scope.finish();
        }
        self.with_generation(session_id, generation, || {
            self.last_words.insert(session_id.to_owned(), generation);
            let ended = self.deregister_managed_current(session_id);
            if ended {
                after();
            }
            ended
        })
        .unwrap_or_else(|| {
            tracing::debug!(
                session = %session_id,
                generation,
                "skipping deregister from a superseded generation"
            );
            false
        })
    }

    pub(super) fn deregister_managed_current(&self, session_id: &str) -> bool {
        // Every stop from this side closes the input first and lets the
        // driver wind down. Still open, the provider ended by itself.
        let by_itself = self.channels.inputs.contains_key(session_id);
        self.scheduled_wakes.remove(session_id);
        self.channels.release(session_id);
        // Release the hybrid Term view's resources (attached by `attach_pty`).
        // The 256 KiB byte ring per session is the bulk of a managed session's
        // memory; leaving it (and the input wrapper + broadcast) around after the
        // session ends is a slow leak across spawn/stop churn.
        self.pty.release_io(session_id);
        // The rest of the per-id plumbing a PTY teardown clears too
        // (`release_spawn_plumbing`). A hybrid/fallback TUI populates these
        // for a managed id, and a resume of the same id must not inherit a
        // previous life's queued input or terminal geometry.
        self.pending_messages.remove(session_id);
        self.input_since.remove(session_id);
        self.flush_epochs.remove(session_id);
        self.client_input_at.remove(session_id);
        self.pty.paste_modes.remove(session_id);
        self.pty.term_sizes.remove(session_id);
        self.managed_activity.remove(session_id);
        if let Some(mut entry) = self.states.get_mut(session_id) {
            if entry.mode == SessionMode::Stopped {
                return false; // This generation already published its end.
            }
            let before = entry.mode;
            entry.mode = SessionMode::Stopped;
            // A stopped session runs nothing — a leftover live-task count would
            // badge a dead row as "working in background".
            entry.background_tasks = 0;
            // Nor is it compacting: a compaction cut short by the end of the
            // session must not leave the flag up (a queue waits on it).
            entry.compacting = false;
            // Nor resting between checks: nothing will wake it.
            entry.resting_until = None;
            entry.provider_status.end();
            if !by_itself || entry.provider_status.start_failed.is_some() {
                entry.provider_status.exit_reason = None;
            } else {
                entry
                    .provider_status
                    .exit_reason
                    .get_or_insert_with(|| "it exited by itself".into());
            }
            match entry.provider_status.exit_reason.clone() {
                Some(how) => entry.turn.exited(&how),
                None => entry.turn.stopped |= !entry.turn.cut,
            }
            if entry.turn.stopped {
                entry.settle_turn();
            }
            entry.note_rest(before);
            if entry.provider_status.start_failed.is_some() {
                entry.last_turn = None;
            }
            let completed_at = now_millis();
            crate::session::background_tasks::end_all(
                &mut entry.background_task_list,
                completed_at,
            );
            entry.close_subagents(completed_at);
            entry.updated_at = OffsetDateTime::now_utc();
            let state = entry.clone();
            drop(entry);
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "SessionEnd".to_string(),
                state,
            });
        }
        true
    }

    /// A managed driver's compaction bracket — the stream counterpart of the
    /// `PreCompact`/`PostCompact` hooks, which `ingest` keeps enrichment-only
    /// for managed sessions. Broadcast only on change.
    pub fn set_compacting(&self, session_id: &str, on: bool) {
        self.mutate_row(session_id, |entry| {
            if entry.compacting == on {
                return false;
            }
            entry.compacting = on;
            true
        });
    }

    /// The provider predicted the next prompt. Kept only while the session is
    /// at rest: one that comes after the next turn began is about the last.
    pub fn suggest_prompt(&self, session_id: &str, id: &str, text: &str) {
        self.mutate_row(session_id, |entry| {
            entry.mode == SessionMode::Input && entry.provider_status.suggest_prompt(id, text)
        });
    }

    /// A managed driver's timed wait inside a turn (Codex Persistent mode's
    /// `sleep`): `Some(unix_ms)` while resting until then, `None` when it
    /// woke. Broadcast only on change.
    pub fn set_resting_until(&self, session_id: &str, until: Option<i64>) {
        self.mutate_row(session_id, |entry| {
            if entry.resting_until == until {
                return false;
            }
            entry.resting_until = until;
            true
        });
    }

    /// A managed driver saw a compaction boundary: compaction is over, and it
    /// counts (same bookkeeping as the `PostCompact` hook).
    pub fn note_compaction(&self, session_id: &str) {
        self.mutate_row(session_id, |entry| {
            entry.compacting = false;
            entry.last_compact_at = Some(OffsetDateTime::now_utc().unix_timestamp());
            entry.compaction_count = entry.compaction_count.saturating_add(1);
            true
        });
    }

    // Driver-owned enrichment fields. Each writes exactly one field group and
    // publishes the row as a `Managed` update; none touches the mode or the
    // pending card.

    /// Record the thread's goal (Codex `thread/goal/*`); `None` clears it.
    /// Broadcasts only a change. Returns whether the row changed.
    pub fn set_goal(&self, session_id: &str, goal: Option<CodexGoal>) -> bool {
        self.mutate_row(session_id, |entry| {
            if entry.goal == goal {
                return false;
            }
            entry.goal = goal;
            true
        })
    }

    /// Record the provider's own name for the thread (Codex thread name,
    /// Antigravity session title). Broadcasts only a change. Returns whether
    /// the row changed.
    pub fn set_thread_name(&self, session_id: &str, name: Option<String>) -> bool {
        self.mutate_row(session_id, |entry| {
            if entry.thread_name == name {
                return false;
            }
            entry.thread_name = name;
            true
        })
    }

    /// Record the Codex collaboration mode (`"plan"` / `"default"`, `None`
    /// when the toggle is unavailable and the thread is not in plan mode).
    /// Broadcasts only a change. Returns whether the row changed.
    pub fn set_collaboration_mode(&self, session_id: &str, mode: Option<&str>) -> bool {
        self.mutate_row(session_id, |entry| {
            if entry.collaboration_mode.as_deref() == mode {
                return false;
            }
            entry.collaboration_mode = mode.map(str::to_owned);
            true
        })
    }

    /// Codex listed a plan collaboration preset, so the toggle is offered,
    /// currently at `mode`. Unlike [`Self::set_collaboration_mode`] this
    /// always republishes the row, even when the mode was already recorded.
    pub fn offer_collaboration_mode(&self, session_id: &str, mode: &str) -> bool {
        self.mutate_row(session_id, |entry| {
            entry.collaboration_mode = Some(mode.to_string());
            true
        })
    }

    /// Replace the Codex Windows-sandbox status (`None` forgets it). Always
    /// republishes the row.
    pub fn set_windows_sandbox(
        &self,
        session_id: &str,
        status: Option<WindowsSandboxStatus>,
    ) -> bool {
        self.mutate_row(session_id, |entry| {
            entry.windows_sandbox = status;
            true
        })
    }

    /// Record Codex's Windows-sandbox readiness verdict. A not-ready verdict
    /// keeps the warning detail already shown; a ready one clears it. Always
    /// republishes the row.
    pub fn record_windows_sandbox_readiness(
        &self,
        session_id: &str,
        ready: bool,
        status: String,
    ) -> bool {
        self.mutate_row(session_id, |entry| {
            let detail = entry
                .windows_sandbox
                .as_ref()
                .and_then(|w| w.detail.clone());
            entry.windows_sandbox = Some(WindowsSandboxStatus {
                ready,
                status,
                detail: if ready { None } else { detail },
            });
            true
        })
    }

    /// Attach a Windows-sandbox warning to the current status (a ready status
    /// when none was recorded yet). Always republishes the row.
    pub fn record_windows_sandbox_warning(&self, session_id: &str, detail: String) -> bool {
        self.mutate_row(session_id, |entry| {
            let mut status = entry
                .windows_sandbox
                .clone()
                .unwrap_or(WindowsSandboxStatus {
                    ready: true,
                    status: "ready".into(),
                    detail: None,
                });
            status.detail = Some(detail);
            entry.windows_sandbox = Some(status);
            true
        })
    }

    /// Replace a managed session's subagent and background-task rows with the
    /// provider's own artifact view of them (Antigravity's brain directory),
    /// re-deriving the `background_tasks` count. Broadcasts only a change.
    /// Returns whether the row changed.
    pub fn record_subagent_artifacts(
        &self,
        session_id: &str,
        subagents: Vec<SubagentInfo>,
        tasks: Vec<crate::session::background_tasks::BackgroundTask>,
    ) -> bool {
        self.mutate_row(session_id, |entry| {
            entry.replace_subagents_and_tasks(subagents, tasks)
        })
    }

    /// Record the live background-task count (any task type) from the stream
    /// driver's latest `background_tasks_changed` frame. Broadcasts only on
    /// change so idle churn doesn't spam subscribers. The MODE deliberately
    /// does not ride on this: only `local_agent` tasks hold a session busy
    /// (see the stream driver) — this count is how clients surface ambient
    /// work (a dev server, a poll loop) without the mode lying "responding".
    pub fn set_background_tasks(&self, session_id: &str, live: u32) {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            if entry.background_tasks == live {
                return;
            }
            entry.background_tasks = live;
            self.note_managed_activity(session_id);
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
    }

    /// Replace the commands the composer offers on `/`. Broadcasts only on
    /// change. No-op for unknown ids.
    pub fn set_slash_commands(
        &self,
        session_id: &str,
        commands: Vec<crate::session::slash_commands::SlashCommand>,
    ) {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            if entry.slash_commands == commands {
                return;
            }
            entry.slash_commands = commands;
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
    }

    /// Upsert one managed-provider subagent row and mirror its live count into
    /// `background_tasks`, the field existing clients already use for ambient
    /// work. Claude hook/artifact enrichment uses a separate path that preserves
    /// its hook/stream background counters.
    pub fn apply_subagent_update(
        &self,
        session_id: &str,
        update: SubagentUpdate,
    ) -> Option<SessionState> {
        if update.id.trim().is_empty() {
            return None;
        }
        let now = now_millis();
        let state = {
            let mut entry = self.states.get_mut(session_id)?;
            // An engine that did not know whom a call started listed the call.
            (entry.subagents)
                .retain(|s| s.id == update.id || Some(&s.id) != update.tool_use_id.as_ref());
            if let Some(sub) = entry.subagents.iter_mut().find(|s| s.id == update.id) {
                if let Some(agent_type) = update.agent_type {
                    sub.agent_type = agent_type;
                }
                if let Some(description) = update.description {
                    sub.description = Some(description);
                }
                if let Some(tool_use_id) = update.tool_use_id {
                    sub.tool_use_id = Some(tool_use_id);
                }
                if let Some(model) = update.model {
                    sub.model = Some(model);
                }
                if let Some(last_tool_name) = update.last_tool_name {
                    sub.last_tool_name = Some(last_tool_name);
                }
                if let Some(last_tool_summary) = update.last_tool_summary {
                    sub.last_tool_summary = Some(last_tool_summary);
                }
                sub.status = update.status;
                match update.status {
                    SubagentStatus::Running => sub.completed_at = None,
                    SubagentStatus::Complete => {
                        sub.completed_at.get_or_insert(now);
                    }
                }
            } else {
                let agent_type = update.agent_type.as_deref().unwrap_or("codex");
                entry.subagents.push(SubagentInfo {
                    status: update.status,
                    completed_at: (update.status == SubagentStatus::Complete).then_some(now),
                    description: update.description,
                    tool_use_id: update.tool_use_id,
                    model: update.model,
                    last_tool_name: update.last_tool_name,
                    last_tool_summary: update.last_tool_summary,
                    ..SubagentInfo::new(&update.id, agent_type, now)
                });
            }
            entry.background_tasks = entry.managed_background_count();
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state: state.clone(),
        });
        Some(state)
    }

    /// Artifact observation is enrichment, never an owner of mode/pending/counts.
    pub fn enrich_claude_artifacts(
        &self,
        observed: &SessionState,
        path: &str,
        subagents: Vec<crate::session::state::SubagentInfo>,
    ) {
        let session_id = &observed.session_id;
        let Some(mut state) = self.states.get_mut(session_id) else {
            return;
        };
        if !state.provider.is_claude()
            || state.context_telemetry_epoch != observed.context_telemetry_epoch
        {
            return;
        }
        let previous = state.subagents.clone();
        let found: HashSet<String> = subagents.iter().map(|s| s.id.clone()).collect();
        state.transcript_path.get_or_insert_with(|| path.to_owned());
        for mut subagent in subagents {
            if let Some(existing) = state.subagents.iter_mut().find(|s| s.id == subagent.id) {
                if observed.subagents.iter().find(|s| s.id == subagent.id) != Some(&*existing) {
                    // Direct metadata changed while IO was in flight. Retain
                    // that newer status/activity/identity, merging usage only.
                    existing.tokens = subagent.tokens.or(existing.tokens);
                    existing.cost_usd = subagent.cost_usd.or(existing.cost_usd);
                    existing.tool_calls = subagent.tool_calls.or(existing.tool_calls);
                    existing.workflow_run = subagent.workflow_run;
                    existing.workflow_phase = subagent.workflow_phase;
                    continue;
                }
                // A stop/anchor hook may have arrived while the artifact reader
                // awaited IO. Its direct evidence must survive this older scan.
                // An agent of a workflow run goes on when that is resumed.
                if existing.status == SubagentStatus::Complete && subagent.workflow_run.is_none() {
                    subagent.status = existing.status;
                    subagent.completed_at = existing.completed_at.or(subagent.completed_at);
                }
                subagent.tool_use_id = existing.tool_use_id.clone().or(subagent.tool_use_id);
                subagent.model = existing.model.clone().or(subagent.model);
                if existing.agent_type != "Agent" {
                    subagent.agent_type = existing.agent_type.clone();
                }
                *existing = subagent;
            } else if subagent.workflow_run.is_some() || !is_full(&state) {
                state.subagents.push(subagent);
            }
        }
        // The agents of runs: those this look found, which wrote last.
        let of_runs = |state: &SessionState| {
            let of_runs = state.subagents.iter().filter(|s| s.workflow_run.is_some());
            of_runs.count()
        };
        if of_runs(&state) > MAX_CHILDREN {
            (state.subagents).retain(|s| s.workflow_run.is_none() || found.contains(&s.id));
        }
        if previous != state.subagents {
            let snapshot = state.clone();
            drop(state);
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.clone(),
                event: "ClaudeSubagents".into(),
                state: snapshot,
            });
        }
    }

    /// The agent arranged to be woken later, or called it off (see
    /// [`ScheduledWake`]).
    pub(crate) fn note_scheduled_wake(&self, session_id: &str, wake: ScheduledWake, now_ms: i64) {
        let mut held = self
            .scheduled_wakes
            .entry(session_id.to_string())
            .or_default();
        match wake {
            ScheduledWake::Once(0) => held.once_until = 0,
            ScheduledWake::Once(secs) => {
                held.once_until = now_ms + (secs as i64 * 1000) + WAKE_SLACK_MS
            }
            ScheduledWake::JobAdded => {
                held.jobs += 1;
                held.jobs_until = now_ms + JOB_LIFE_MS;
            }
            ScheduledWake::JobRemoved => held.jobs = held.jobs.saturating_sub(1),
        }
    }

    /// Whether the agent still has a wake to come. Its timer lives in the
    /// provider's process, so an idle stop would silently cancel it.
    fn awaits_wake(&self, session_id: &str) -> bool {
        let now = now_millis();
        self.scheduled_wakes
            .get(session_id)
            .is_some_and(|held| held.once_until > now || (held.jobs > 0 && held.jobs_until > now))
    }

    pub(super) fn next_activity_seq(&self) -> u64 {
        self.activity_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Restart a managed session's idle clock. Only ids with a registered
    /// driver are tracked, so this never grows the map for PTY sessions.
    pub(super) fn note_managed_activity(&self, session_id: &str) {
        self.restart_silence(session_id);
        if let Some(mut entry) = self.managed_activity.get_mut(session_id) {
            *entry = (tokio::time::Instant::now(), self.next_activity_seq());
        }
    }

    /// Set (or, with `None`/zero, turn off) the idle shutdown threshold the
    /// daemon's idle sweep applies. Takes effect on the next sweep.
    pub fn set_idle_shutdown(&self, after: Option<std::time::Duration>) {
        let secs = after.map_or(0, |after| after.as_secs());
        self.idle_shutdown_secs.store(secs, Ordering::Relaxed);
    }

    /// Read the threshold from `source` on every sweep from now on, instead
    /// of a value set once. Replaces any earlier source.
    pub fn set_idle_shutdown_source(&self, source: IdleShutdownSource) {
        *self.idle_shutdown_source.write().unwrap() = Some(source);
    }

    pub fn idle_shutdown(&self) -> Option<std::time::Duration> {
        let source = self.idle_shutdown_source.read().unwrap().clone();
        if let Some(source) = source {
            return source().filter(|after| !after.is_zero());
        }
        match self.idle_shutdown_secs.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(std::time::Duration::from_secs(secs)),
        }
    }

    /// Whether a row is quiet enough to shut down: a native Claude stream or
    /// Codex session sitting at its prompt with nothing outstanding — no card,
    /// no turn, no compaction, no subagent and no background task (a dev
    /// server the agent started is work the user expects to keep running).
    pub(super) fn idle_stoppable(state: &SessionState) -> bool {
        state.mode == SessionMode::Input
            && state.pending().is_none()
            && state.background_tasks == 0
            && !state.compacting
            && !state
                .background_task_list
                .iter()
                .any(|task| task.is_running())
            && !state
                .subagents
                .iter()
                .any(|sub| sub.status == SubagentStatus::Running)
            && crate::providers::adapter::session_adapter(state).stops_when_idle()
    }

    /// Shut down managed sessions that have been idle for `max_idle`.
    ///
    /// The provider process (and everything it started) goes; the session
    /// does not. Its row is stopped with `stop_reason: "idle"`, which hubs
    /// read as Paused rather than Ended, and its next message resumes the
    /// same conversation. Returns the ids it stopped.
    ///
    /// The fence: the managed input channel is removed only if the activity
    /// sequence read before the row check is still current AND the row is
    /// still idle, both evaluated under the channel map's write lock. Every
    /// submit bumps the sequence before it looks the channel up, so a message
    /// racing the sweep either cancels the shutdown or finds no channel — it
    /// is never accepted into a driver that is then torn down.
    ///
    /// Sessions bound to an engine other than the built-in one (every spawned
    /// session is bound to some engine), or with a terminal attached (a
    /// hybrid or fallback TUI the user may be typing into, which bypasses the
    /// activity clock), are never stopped here.
    pub fn stop_idle_sessions(&self, max_idle: std::time::Duration) -> Vec<String> {
        self.stop_quiet_sessions(max_idle, false)
    }

    /// End a session its idle shutdown stopped, or one whose last turn failed
    /// or was cut off: nothing runs any more, but until now its next message
    /// would resume it, or it asked for somebody. Published, so every client reads it
    /// Ended. Whether there was such a session in memory.
    pub fn end_idle_stopped(&self, session_id: &str) -> bool {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return false;
            };
            if entry.mode != SessionMode::Stopped {
                return false;
            }
            let settled = entry.settle_turn();
            if entry.stop_reason.take().is_none() && !settled {
                return false;
            }
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_owned(),
            event: "Managed".to_string(),
            state,
        });
        true
    }

    /// A session parked on the user: a permission prompt or a question, with
    /// no background work or subagent still running behind it.
    fn waiting_stoppable(state: &SessionState) -> bool {
        state.pending().is_some()
            && state.background_tasks == 0
            && !state.compacting
            && !state
                .background_task_list
                .iter()
                .any(|task| task.is_running())
            && !state
                .subagents
                .iter()
                .any(|sub| sub.status == SubagentStatus::Running)
            && crate::providers::adapter::session_adapter(state).stops_when_idle()
    }

    /// Host quiesce (a sleeping cloud host): stop every managed session that
    /// [`Self::stop_idle_sessions`] would stop now, whatever its idle age,
    /// and, with `include_waiting`, those blocked on a permission prompt or a
    /// question too. Same fence and the same Paused (`stop_reason: "idle"`)
    /// outcome, so each resumes from its transcript on its next message. A
    /// pending decision is dropped with the process; the resumed turn asks
    /// again. Sessions mid-turn are never touched.
    pub fn quiesce_sessions(&self, include_waiting: bool) -> Vec<String> {
        self.stop_quiet_sessions(std::time::Duration::ZERO, include_waiting)
    }

    /// Sessions that still have a live provider or terminal after a
    /// [`Self::quiesce_sessions`]: the ones it could not pause (mid-turn,
    /// bound to an outside engine, or with a terminal attached). A host must not reap
    /// agent processes while any remain, or it ends them instead of pausing.
    pub fn held_sessions(&self) -> Vec<String> {
        let mut held: std::collections::BTreeSet<String> = self
            .channels
            .inputs
            .iter()
            .map(|e| e.key().clone())
            .collect();
        held.extend(self.pty.wrappers.iter().map(|e| e.key().clone()));
        held.into_iter().collect()
    }

    fn stop_quiet_sessions(
        &self,
        max_idle: std::time::Duration,
        include_waiting: bool,
    ) -> Vec<String> {
        let stoppable = |state: &SessionState| {
            Self::idle_stoppable(state) || (include_waiting && Self::waiting_stoppable(state))
        };
        let now = tokio::time::Instant::now();
        let due: Vec<(String, u64)> = self
            .managed_activity
            .iter()
            .filter(|entry| now.saturating_duration_since(entry.value().0) >= max_idle)
            .map(|entry| (entry.key().clone(), entry.value().1))
            .collect();
        let mut stopped = Vec::new();
        for (id, seq) in due {
            if !self.engines.pausable(&id)
                || self.pty.wrappers.contains_key(&id)
                || self.awaits_wake(&id)
            {
                continue;
            }
            // Lock order: managed_inputs, then managed_activity / states. No
            // path takes managed_inputs while holding either of those.
            let removed = self
                .channels
                .inputs
                .remove_if(&id, |_, _| {
                    // Separate statements: the activity guard must be released
                    // before the row is read. A mode write holds the row lock
                    // while it bumps the sequence; holding both here in the
                    // other order would deadlock against it.
                    let current =
                        self.managed_activity.get(&id).map(|entry| entry.value().1) == Some(seq);
                    let stop =
                        current && self.states.get(&id).is_some_and(|state| stoppable(&state));
                    // Untracked in the same step: nothing restarts the clock
                    // of a session that is already on its way down.
                    if stop {
                        self.managed_activity.remove(&id);
                    }
                    stop
                })
                .is_some();
            if !removed {
                continue;
            }
            // Before the driver's teardown publishes SessionEnd, so the end
            // every client sees already says why.
            if let Some(mut state) = self.states.get_mut(&id) {
                state.stop_reason = Some("idle".to_string());
                state.turn.cut = true;
            }
            // Drop the remaining channels; the driver sees its input closed,
            // winds the provider down and deregisters under its generation.
            self.engines.mark_draining(&id);
            self.native_terminate_managed(&id);
            tracing::info!(session = %id, idle_secs = max_idle.as_secs(), "idle shutdown: stopping quiet session (resumable)");
            stopped.push(id);
        }
        stopped
    }
}
