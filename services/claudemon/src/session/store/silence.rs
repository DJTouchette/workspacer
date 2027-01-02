//! Agents that fell silent: a turn that shows no sign of life for minutes,
//! and an interrupt nobody answers.
//!
//! Both only say what was seen (`quiet_since`, `interrupt_unanswered` on the
//! row). Nothing is ended here: a long silence can be a slow model.
use super::{SessionStore, SessionUpdate};
use crate::session::conversation::ConversationStore;
use crate::session::state::{SessionMode, SessionState, SubagentStatus};
use std::{collections::HashSet, time::Duration};

/// Silence shorter than this is ordinary: a long think, a slow first token.
pub(super) const QUIET_AFTER_MS: i64 = 5 * 60_000;
/// How long an agent gets to answer an interrupt.
const INTERRUPT_ANSWER: Duration = Duration::from_secs(10);

fn now_ms() -> i64 {
    crate::session::prompt_cache::now_ms()
}

/// The running turn is the agent's to go on with: no card holds it, and it is
/// not waiting on something that is known to take its time.
fn on_its_own(state: &SessionState, now: i64) -> bool {
    state.mode == SessionMode::Responding
        && state.pending().is_none()
        && !state.compacting
        && state.live_subagents == 0
        && !state
            .subagents
            .iter()
            // A workflow run goes on behind the turn.
            .any(|child| child.status == SubagentStatus::Running && child.workflow_run.is_none())
        && state.provider_status.active_hooks.is_empty()
        && state.resting_until.is_none_or(|until| until <= now)
}

impl SessionStore {
    /// Count its silence from now. Touches no session, so one may be held.
    pub(super) fn restart_silence(&self, session_id: &str) {
        let now = now_ms();
        let known = self.signs.get_mut(session_id).map(|mut at| *at = now);
        if known.is_none() {
            self.signs.insert(session_id.to_owned(), now);
        }
    }

    /// The agent, or whoever drives it, was just heard from. Not to be called
    /// with a session held.
    pub(crate) fn note_sign(&self, session_id: &str) {
        self.restart_silence(session_id);
        // Read first: this runs for every line an agent writes.
        if self
            .states
            .get(session_id)
            .is_some_and(|state| state.quiet_since.is_some())
        {
            self.change_silence(session_id, |state| {
                std::mem::take(&mut state.quiet_since).is_some()
            });
        }
    }

    /// Mark the sessions whose turn has been silent for [`QUIET_AFTER_MS`]
    /// with no tool of theirs running.
    pub(crate) fn mark_quiet(&self, conv: &ConversationStore, now: i64) {
        // Never both maps at once: others look at one with the other held.
        let known: HashSet<String> = self.states.iter().map(|s| s.key().clone()).collect();
        self.signs.retain(|id, _| known.contains(id));
        let working: Vec<String> = self
            .states
            .iter()
            .filter(|state| state.quiet_since.is_none() && on_its_own(state, now))
            .map(|state| state.session_id.clone())
            .collect();
        for id in working {
            // Copied out: no other map is touched with this one held.
            let last = self.signs.get(&id).map(|at| *at);
            let Some(last) = last else {
                // Its turn was running before this engine looked.
                self.signs.insert(id, now);
                continue;
            };
            if now - last < QUIET_AFTER_MS || conv.tool_running(&id) {
                continue;
            }
            self.change_silence(&id, |state| {
                let quiet = on_its_own(state, now);
                if quiet {
                    state.quiet_since = Some(last);
                }
                quiet
            });
        }
    }

    /// An interrupt was sent to a running turn: say so on the row when the
    /// same turn still runs [`INTERRUPT_ANSWER`] later.
    pub(crate) fn watch_interrupt(&self, session_id: &str) {
        let running = |state: &SessionState| {
            crate::session::checkpoints::is_working(state.mode) && state.turn.stopped
        };
        if !self
            .states
            .get(session_id)
            .is_some_and(|state| running(&state))
        {
            return;
        }
        let asked = now_ms();
        let store = self.clone();
        let id = session_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(INTERRUPT_ANSWER).await;
            // `stopped` goes with the turn it was asked of, so one that is
            // still set was asked of the turn that still runs.
            store.change_silence(&id, |state| {
                let unanswered = running(state) && state.interrupt_unanswered.is_none();
                if unanswered {
                    state.interrupt_unanswered = Some(asked);
                }
                unanswered
            });
        });
    }

    /// Change what the row says of its silence; publish when `f` did.
    /// `updated_at` stays: silence is not activity.
    fn change_silence(&self, session_id: &str, f: impl FnOnce(&mut SessionState) -> bool) {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            if !f(&mut entry) {
                return;
            }
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_owned(),
            event: "Managed".to_owned(),
            state,
        });
    }
}
