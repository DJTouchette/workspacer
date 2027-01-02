//! The sidebar: one set of rules for every client that lists sessions.
//!
//! The native app and the phone page show the same list: the same sections in
//! the same order, the same nesting, status words, counts and menu actions.
//! Native runs these rules itself, because it must draw while the hub is
//! unreachable; the hub runs them for the phone and serves the result
//! (`sidebar.get`). Neither holds a rule of its own, so a change here changes
//! both.
//!
//! Everything is pure: a client says what a session is through [`Row`], and
//! hands over the shared marks (archive, unseen, triage, cleared).
//!
//! - [`state`]: what a session is doing, from the facts its sources report;
//! - [`status`]: the word and colour a row shows;
//! - [`list`]: which sessions are listed, in which section, order and nesting;
//! - [`triage`]: the user's pins, Later and Done marks;
//! - [`menu`]: what a row's menu offers.
pub mod list;
pub mod mark;
pub mod menu;
pub mod state;
pub mod status;
pub mod triage;

use crate::turn::TurnEnd;
use crate::Provider;
use serde::{Deserialize, Serialize};
use state::Life;
use std::collections::BTreeMap;

/// Work done on a session's behalf besides its own turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// One of its own agents is running: a provider subagent, or an agent,
    /// teammate, cloud or workflow task.
    pub agents: bool,
    /// The engine counts background tasks for it.
    pub tasks: bool,
    /// A listed background task is running, whatever the count says.
    pub listed_tasks: bool,
    /// Every provider subagent it reports has ended.
    pub subagents_ended: bool,
}

/// One session, as the sidebar's rules read it.
pub trait Row {
    /// Its id.
    fn id(&self) -> &str;
    /// The session that started it; empty for none.
    fn parent(&self) -> &str;
    /// What it runs on.
    fn provider(&self) -> Provider;
    /// The session it carries on in another provider; empty for none.
    fn continues_from(&self) -> &str;
    /// What it is doing.
    fn life(&self) -> Life<'_>;
    /// What else runs for it.
    fn work(&self) -> Work;
    /// How many tools it has called.
    fn tool_calls(&self) -> Option<u64>;
    /// When it was made (ms); `None` when the hub never said.
    fn created(&self) -> Option<i64>;
    /// Its last activity (ms).
    fn last_activity(&self) -> Option<i64>;
    /// When it finished (ms).
    fn completed(&self) -> Option<i64>;
    /// When something last happened on it that somebody follows (ms);
    /// `None` from an engine that does not say.
    fn surfaced(&self) -> Option<i64>;
    /// How its last turn ended.
    fn last_turn(&self) -> Option<&TurnEnd>;
}

/// Most cleared children remembered per hub; the oldest marks go first.
pub const MAX_CLEARED: usize = 512;
/// Most provider subagents a session row carries.
pub const MAX_PROVIDER_CHILDREN: usize = 32;
/// What a session row says when its provider reports more subagents than it
/// carries.
pub const CHILDREN_CAPPED: &str = "Child list capped";
/// How deep a chain of waiting managers is followed.
pub const MAX_DELEGATION_DEPTH: usize = 8;

/// Only explicit terminal statuses are safe to clear or deprioritize.
pub fn provider_terminal(status: &str) -> bool {
    matches!(
        status,
        "complete" | "completed" | "done" | "stopped" | "ended" | "failed" | "error" | "lost"
    )
}

/// Positive evidence of live work or a pending decision, not an unknown replay.
pub fn provider_active(status: &str) -> bool {
    provider_running(status) || provider_waiting(status)
}

/// A provider subagent doing work.
pub fn provider_running(status: &str) -> bool {
    matches!(
        status,
        "running" | "responding" | "streaming" | "working" | "thinking" | "background"
    )
}

/// A provider subagent waiting on an approval or an answer.
pub fn provider_waiting(status: &str) -> bool {
    matches!(
        status,
        "approval" | "question" | "waiting_approval" | "waiting_input"
    )
}

/// The last part of a path, whichever separators it uses.
fn folder(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty())
}

/// A session's title: the name it was given, else its folder, else its id.
pub fn title<'a>(label: &'a str, cwd: &'a str, id: &'a str) -> &'a str {
    if !label.is_empty() {
        label
    } else if !cwd.is_empty() {
        folder(cwd).unwrap_or(cwd)
    } else {
        id
    }
}

/// What an unnamed project is called: its folder.
pub fn project_label(path: &str) -> &str {
    folder(path).unwrap_or("Workspace")
}

/// A provider subagent's title: its task, else its type.
pub fn subagent_title<'a>(description: &'a str, kind: &'a str) -> &'a str {
    [description, kind]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or("Subagent")
}

/// One reported provider subagent, for [`kept_subagents`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Reported<'a> {
    /// Its status; empty when it has none.
    pub status: &'a str,
    /// The client already held it, unfinished.
    pub was_live: bool,
}

/// Which of a session's reported subagents its row carries: at most
/// [`MAX_PROVIDER_CHILDREN`], unfinished ones first and then the newest, in
/// the order reported.
pub fn kept_subagents(reported: &[Reported]) -> Vec<usize> {
    let mut keep = std::collections::BTreeSet::new();
    for priority in 0..3 {
        for (ix, child) in reported.iter().enumerate() {
            if provider_terminal(child.status) {
                continue;
            }
            let rank = if child.was_live {
                0
            } else if !child.status.is_empty() && child.status != "unknown" {
                1
            } else {
                2
            };
            if rank == priority && keep.len() < MAX_PROVIDER_CHILDREN {
                keep.insert(ix);
            }
        }
    }
    for ix in (0..reported.len()).rev() {
        if keep.len() == MAX_PROVIDER_CHILDREN {
            break;
        }
        keep.insert(ix);
    }
    keep.into_iter().collect()
}

/// A finished child the user cleared from the sidebar. Only a visibility
/// mark: nothing is stopped, closed, archived or forgotten, and the session,
/// transcript and history stay where they were. The work evidence seen when
/// clearing separates a replay of that same finish (stays cleared) from the
/// child working again (shown again).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClearMark {
    /// When it was cleared (ms).
    pub cleared_at_ms: i64,
    /// A subagent's start then.
    pub started_at_ms: Option<i64>,
    /// A subagent's finish then.
    pub completed_at_ms: Option<i64>,
    /// A session's tool count then.
    pub tool_calls: Option<u64>,
}

impl ClearMark {
    /// A provider-native run is its start and finish. Tool counts are left
    /// out: artifact scans backfill them after the finish.
    pub fn of_subagent(started: Option<i64>, completed: Option<i64>, now_ms: i64) -> Self {
        Self {
            cleared_at_ms: now_ms,
            started_at_ms: started,
            completed_at_ms: completed,
            tool_calls: None,
        }
    }

    /// A session's timestamps move with non-work updates; its tool count only
    /// moves when it works.
    pub fn of_session(session: &impl Row, now_ms: i64) -> Self {
        Self {
            cleared_at_ms: now_ms,
            tool_calls: session.tool_calls(),
            ..Self::default()
        }
    }

    /// `current` still describes the work this mark was taken on. A value
    /// unknown on either side is not evidence of new work, so late telemetry
    /// for the same finish never brings a cleared child back.
    pub fn covers(&self, current: &Self) -> bool {
        fn newer<T: PartialOrd>(marked: Option<T>, now: Option<T>) -> bool {
            matches!((marked, now), (Some(marked), Some(now)) if now > marked)
        }
        !(newer(self.started_at_ms, current.started_at_ms)
            || newer(self.completed_at_ms, current.completed_at_ms)
            || newer(self.tool_calls, current.tool_calls))
    }

    /// The same of a `session` as it is now.
    pub fn covers_session(&self, session: &impl Row) -> bool {
        let provider = session.provider();
        let tool_calls = self.tool_calls.filter(|held| provider.counts_from(*held));
        let mark = Self {
            tool_calls,
            ..self.clone()
        };
        mark.covers(&Self::of_session(session, 0))
    }
}

/// The key a cleared provider subagent is remembered by. Ids are plain ASCII,
/// so this is the JSON pair earlier native settings already hold.
pub fn clear_key_provider(parent: &str, agent: &str) -> String {
    format!("agent:[\"{parent}\",\"{agent}\"]")
}

/// The key a cleared child session is remembered by.
pub fn clear_key_session(id: &str) -> String {
    format!("session:{id}")
}

/// Remember a clear, keeping the newest [`MAX_CLEARED`].
pub fn remember_clear(marks: &mut BTreeMap<String, ClearMark>, key: String, mark: ClearMark) {
    marks.insert(key, mark);
    while marks.len() > MAX_CLEARED {
        let Some(oldest) = marks
            .iter()
            .min_by_key(|(_, mark)| mark.cleared_at_ms)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        marks.remove(&oldest);
    }
}

/// A Workspacer child session that has finished its work: back at its prompt
/// or ended, nothing pending, and none of its own provider-native children
/// still running.
pub fn session_finished(session: &impl Row) -> bool {
    let life = session.life();
    (life.at_prompt() || life.stopped()) && !life.pending() && session.work().subagents_ended
}

/// A cleared child session is at work again, or has worked since `mark`: its
/// clear was for the work it had done, so it comes back and stays back.
pub fn clear_lifted(session: &impl Row, subagent_active: bool, mark: &ClearMark) -> bool {
    use state::{DisplayState, Overlays};
    let life = session.life();
    life.working()
        || subagent_active
        || life.pending()
        || matches!(
            life.display_state(Overlays::NONE),
            DisplayState::Approval
                | DisplayState::Question
                | DisplayState::Site
                | DisplayState::Background
        )
        || !mark.covers_session(session)
}

/// Work still running on a session's behalf after its own turn ended. The
/// daemon keeps such a session's mode at `input` (a mode held busy by a
/// background shell never clears), so the roll-up is derived here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delegated {
    /// Other agents are doing this session's work: Workspacer sessions it
    /// spawned, provider subagents, teammates, cloud agents or workflows.
    Agents,
    /// Only background tasks that are not agents (a shell, a watcher).
    Tasks,
}

impl Delegated {
    /// The word a row shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents working",
            Self::Tasks => "Background task",
        }
    }
}

/// What `session` is waiting on while it is not mid-turn itself. `None` for a
/// session that is working, starting, stopped or waiting on the user: those
/// states speak for themselves.
pub fn delegated<R: Row>(session: &R, fleet: &[R]) -> Option<Delegated> {
    delegated_within(session, fleet, MAX_DELEGATION_DEPTH)
}

fn delegated_within<R: Row>(session: &R, fleet: &[R], depth: usize) -> Option<Delegated> {
    let life = session.life();
    if life.stopped() || life.working() || life.starting() || life.pending() {
        return None;
    }
    // A child waiting on the user is not working; it shows that itself.
    let spawned = || {
        !session.id().is_empty()
            && fleet.iter().any(|child| {
                child.parent() == session.id()
                    && child.id() != session.id()
                    && (child.life().working()
                        || child.life().starting()
                        || depth > 0
                            && delegated_within(child, fleet, depth - 1) == Some(Delegated::Agents))
            })
    };
    let work = session.work();
    if work.agents || spawned() {
        Some(Delegated::Agents)
    } else if work.tasks || work.listed_tasks {
        Some(Delegated::Tasks)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
