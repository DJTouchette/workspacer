//! The Sessions context's part of the controller loop: the roster read and
//! the snapshots folded into it, and live controls (sends, decisions,
//! settings) with the receipts and notices they settle into.
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;
use tokio::time::Instant;

use crate::controller::*;
use crate::kernel::{Provider, SessionId};
use crate::launch::Permission;
use crate::sessions::display_state::DisplayState;
use crate::sessions::session::Session;
use crate::sessions::state::{ActionReceipt, PendingMessage};
use crate::wire::dto::decode::Ack;
use crate::wire::dto::session::{ActionReply, SessionPatch};

/// How long after the hub took a launch its session, at its prompt, still
/// reads Starting while its message waits on a first turn. A provider
/// reports a turn within seconds of its message; one loading slowly (MCP
/// servers, a cold model) is still well inside this.
pub(crate) const FIRST_TURN_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

/// The hub reports `session` at work: a turn under way, a card, or
/// background work.
pub(crate) fn at_work(session: &Session) -> bool {
    matches!(
        session.display_state(Default::default()),
        DisplayState::Responding
            | DisplayState::Approval
            | DisplayState::Question
            | DisplayState::Site
            | DisplayState::Background
    )
}

/// What a launch had to go on when the hub took it (see
/// [`ControllerLoop::note_first_turns`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchTaken {
    /// The hub's finished-turn mark for its session then (`sessionSeen`).
    pub unseen: Option<i64>,
    /// Whether the hub's marks had been read then: `unseen` is `None` for
    /// "no mark" and for "not read yet" alike (after a reconnect the marks
    /// are read again), and a mark read later may be older than the launch.
    pub unseen_loaded: bool,
    /// Wall-clock ms when the hub took it.
    pub at_ms: i64,
}

impl LaunchTaken {
    /// What the hub's marks said of the launch's session when it took the
    /// launch, and when that was.
    pub(crate) fn now(unseen: Option<&crate::sessions::sets::UnseenSet>, id: &str) -> Self {
        Self {
            unseen: unseen.and_then(|set| set.since(id)),
            unseen_loaded: unseen.is_some(),
            at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// Whether the hub's finished-turn mark `at` for the session is a turn
    /// that ended since the launch was taken: a mark other than the one it
    /// had then, or (the marks were not read then) one set no earlier than
    /// the launch, give or take the two clocks' difference.
    pub(crate) fn marks_a_turn(&self, at: i64) -> bool {
        if self.unseen_loaded {
            Some(at) != self.unseen
        } else {
            at >= self.at_ms - MARK_SLACK_MS
        }
    }
}

/// How much earlier than a launch's own clock a turn mark set by the hub
/// for it may read (the hub's clock against this one's).
const MARK_SLACK_MS: i64 = 2_000;

/// What an action refused here says: its session or the connection cannot
/// take it now.
pub(crate) const ACTION_UNAVAILABLE: &str =
    "Action unavailable for this session or connection; nothing was sent";

/// What a control asked of a chat that is not open says while another one is
/// still unanswered.
const ANOTHER_UNANSWERED: &str = "Another change is still being sent. Try again in a moment.";

/// What a send refused here says while too many earlier ones are unanswered.
const TOO_MANY_WAITING: &str =
    "Too many unacknowledged messages; wait for delivery before sending more";

/// Bound on launches remembered as echoed but not yet seen at a turn.
const MAX_ECHOED_LAUNCHES: usize = 32;

/// Transcript roles the agent writes: a reply, a tool call, its thinking.
const AGENT_ROLES: [&str; 3] = ["Assistant", "Tool", "Thinking"];

/// A transcript row that reports a failure: a tool's or a command's error,
/// or a provider error the engine writes as the agent's text
/// (`⚠️ Error: …`). Never a driver notice: the engine writes those for
/// what does not stop a session too (a hook that failed, a launch setting
/// it could not apply, a declined MCP request), and a launch is no less
/// under way for one.
fn failure_row(row: &crate::conversation::transcript::Row) -> bool {
    matches!(row.role.as_str(), "Tool error" | "Command error")
        || (row.role == "Assistant" && row.text.trim_start().starts_with("⚠️ Error:"))
}

impl ControllerLoop {
    /// A launch's first turn ran even where its session was never seen at
    /// work and its usage says nothing (first seen up only once the turn
    /// was over, with no comparable usage): the hub marked a turn finished
    /// since it took the launch, or the transcript shows the agent writing
    /// after it. Either ends the Starting overlay at once instead of at
    /// [`FIRST_TURN_WITHIN`]. Neither can come before the turn has begun,
    /// so the session's first "at its prompt" reading still reads Starting.
    pub(crate) fn note_first_turns(&mut self) {
        let pending = &self.view.sessions.pending_messages;
        let echoed = &self.echoed_launches;
        let launches = || pending.iter().filter(|p| p.launch).chain(echoed);
        self.launch_taken
            .retain(|number, _| launches().any(|p| p.number == *number));
        let shown = (!self.view.conversation.loading && self.view.sessions.child.is_none())
            .then_some(self.view.sessions.selected.as_ref())
            .flatten();
        let rows = &self.view.conversation.transcript.rows;
        for p in launches() {
            let Some(taken) = self.launch_taken.get(&p.number) else {
                continue;
            };
            if self.launch_turned.contains(&p.number) {
                continue;
            }
            let marked = self
                .view
                .sessions
                .unseen_since(p.session.as_str())
                .is_some_and(|at| taken.marks_a_turn(at));
            // A linked machine's transcript is stamped by its own clock.
            let written = shown == Some(&p.session)
                && crate::topology::federation::host_of(p.session.as_str()).is_none()
                && rows.iter().rev().any(|row| {
                    AGENT_ROLES.contains(&row.role.as_str())
                        && row.timestamp_ms.is_some_and(|at| at >= taken.at_ms)
                });
            if marked || written {
                self.launch_turned.insert(p.number);
            }
        }
        // A provider that fails before any turn (an API or launch error)
        // writes its error under the echo of the message
        // with no timestamp, and may never report itself at work or end a
        // turn: an echoed launch of the conversation shown ends its
        // Starting there, not at [`FIRST_TURN_WITHIN`]. Only after the echo:
        // what came before it may be an earlier life's.
        let failed_since_echo = rows
            .iter()
            .rposition(|row| row.role == "You")
            .is_some_and(|echo| rows.iter().skip(echo + 1).any(|row| failure_row(row)));
        if let Some(shown) = shown.filter(|_| failed_since_echo) {
            for p in self.echoed_launches.iter().filter(|p| &p.session == shown) {
                self.launch_turned.insert(p.number);
            }
        }
    }

    pub(crate) fn reconcile_messages(&mut self) {
        // An echoed launch holds its session at Starting only until its
        // first turn, for as long as a bubble would, and until its session
        // stops by the bubble's own rule below (it carries the bubble's
        // attribution): the hub's roster can still say "stopped" after it
        // took a resume, and the echo can land before that row comes up,
        // or (a new thread) before any row at all, which only the time
        // bound ends.
        let (sessions, turned) = (&self.sessions, &self.launch_turned);
        let landed = self.fleet_landed;
        self.echoed_launches.retain_mut(|p| {
            if turned.contains(&p.number)
                || p.taken_at.unwrap_or(p.shown_at).elapsed() >= FIRST_TURN_WITHIN
            {
                return false;
            }
            let current = p.after_roster.is_none_or(|begun| landed > begun);
            match sessions.get(&p.session) {
                None => true,
                Some(row) if row.stopped() => !(p.up || (current && !p.resumed)),
                Some(row) => {
                    p.up |= !row.starting();
                    true
                }
            }
        });
        // A launch's message that the hub took is echoed by the agent it
        // started. Once that session has stopped no echo is coming (the
        // agent died first, or the row was closed): the bubble goes rather
        // than read "Starting…" for good, or wait there for the echo of the
        // next resume's message. (One whose session has left the roster
        // goes in `fleet_read`, which alone knows what the roster listed.)
        // A stop counts only when it is of the session this launch started:
        // after the hub described that session (seen running, or announced
        // stopped by a snapshot since), or from a roster read begun after
        // the hub took a launch of a new session. A snapshot or a read
        // already on its way then still describes the session as it was
        // before; and the roster can say "stopped" for a while after the
        // hub took a resume (it refreshes the row behind its answer).
        let sessions = &self.sessions;
        let landed = self.fleet_landed;
        let whole = self.fleet_whole;
        self.view.sessions.pending_messages.retain_mut(|pending| {
            if !(pending.launch && pending.accepted) {
                return true;
            }
            let current = pending.after_roster.is_none_or(|begun| landed > begun);
            match sessions.get(&pending.session) {
                None => !(whole && current && pending.listed),
                Some(row) if row.stopped() => !(pending.up || (current && !pending.resumed)),
                Some(row) => {
                    pending.up |= !row.starting();
                    true
                }
            }
        });
        if self.view.conversation.loading {
            return;
        }
        let rows = &self.view.conversation.transcript.rows;
        let selected = self.view.sessions.selected.clone();
        // What the user sent after a launch: a row echoing one of these is
        // that send's, never the launch's, whatever the launch's text became.
        let sent: Vec<String> = self
            .view
            .sessions
            .pending_messages
            .iter()
            .filter(|p| !p.launch && selected.as_ref() == Some(&p.session))
            .map(|p| p.text.clone())
            .collect();
        let mut consumed_through: Option<usize> = None;
        let mut send_echoed = false;
        let mut echoed_launches = Vec::new();
        self.view.sessions.pending_messages.retain_mut(|pending| {
            if selected.as_ref() != Some(&pending.session) {
                return true;
            }
            let start = match &pending.before {
                Some(anchor) => match anchor.locate(rows) {
                    Some(ix) => ix + 1,
                    None => return true,
                },
                None => 0,
            };
            let start = start.max(consumed_through.map_or(0, |ix| ix + 1));
            if let Some((ix, _)) = rows.iter().enumerate().skip(start).find(|(_, r)| {
                r.role == "You"
                    && (r.text == pending.text || (pending.launch && !sent.contains(&r.text)))
            }) {
                consumed_through = Some(ix);
                send_echoed |= !pending.launch;
                if pending.launch && !pending.unconfirmed {
                    echoed_launches.push(pending.clone());
                }
                false
            } else {
                // Retain the consumed boundary across frames. Otherwise a second
                // identical queued send could reuse the first send's echo later.
                if let Some(ix) = consumed_through {
                    pending.before = crate::conversation::reading::Anchor::at(rows, ix);
                }
                true
            }
        });
        // The bubble is gone; its session still waits on its first turn.
        for echoed in echoed_launches {
            if !self.launch_turned.contains(&echoed.number)
                && self.echoed_launches.len() < MAX_ECHOED_LAUNCHES
            {
                self.echoed_launches.push(echoed);
            }
        }
        // Messages are echoed in the order they were sent: once a later
        // send's echo is here, a launch message still waiting was never
        // recorded and will not be.
        if send_echoed {
            self.view.sessions.pending_messages.retain(|pending| {
                !(pending.launch && pending.accepted && selected.as_ref() == Some(&pending.session))
            });
        }
    }

    pub(crate) fn fetch_fleet(&mut self) {
        if !self.view.shell.connected || self.fleet_pending {
            return;
        }
        self.fleet_pending = true;
        self.fleet_reads += 1;
        self.view.sessions.loading = true;
        self.dirty = true;
        self.fleet_overlay.clear();
        self.last_fleet = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        // The hub's roster is the whole list: it keeps open (Paused) and
        // recently ended sessions itself, so nothing is read back by id here.
        self.push_in_flight(Box::pin(async move {
            Completion::Fleet(epoch, backend.snapshots().await)
        }));
        // Linked machines' rosters on the same slow reconciliation.
        self.fetch_peers();
    }

    /// Keep a session just made through roster reads that do not list it
    /// yet: its row replaces an earlier one for the same id, beside the
    /// rows of other sessions just made.
    pub(crate) fn keep_created_row(&mut self, row: SessionPatch) {
        self.created_rows.retain(|kept| kept.id() != row.id());
        self.created_rows.push(row);
        if self.created_rows.len() > MAX_CREATED_ROWS {
            self.created_rows.remove(0);
        }
    }

    /// Read the roster as it is from now: at once, or (a read is already on
    /// its way, asked before whatever just changed) once that one lands.
    pub(crate) fn fetch_fleet_fresh(&mut self) {
        if self.fleet_pending {
            self.fleet_again = true;
        } else {
            self.fetch_fleet();
        }
    }

    pub(crate) fn upsert(&mut self, data: &Value) {
        let Some(id) = crate::wire::dto::session_id(data) else {
            return;
        };
        if self.is_shell(id) {
            return;
        }
        if !self.sessions.contains_key(id) && self.sessions.len() >= MAX_SESSIONS {
            return;
        }
        let session = self.sessions.entry(id.into()).or_default();
        let before = session.clone();
        crate::wire::dto::merge_session_row(session, data);
        let at_work = at_work(session);
        let up = !session.stopped();
        let mark = session.turn_mark();
        if *session != before {
            self.fleet_dirty = true;
        }
        if at_work && self.launch_shown.is_some() && self.seen_at_work.len() < MAX_SESSIONS {
            self.seen_at_work.insert(id.into());
        }
        if !up {
            return;
        }
        let pending = &self.view.sessions.pending_messages;
        let echoed = &self.echoed_launches;
        let launches = || pending.iter().filter(|p| p.launch).chain(echoed);
        // What it had spent while still stopped, read just before this row
        // brought it up: the resume's baseline (see below).
        let stopped_mark = before.stopped().then(|| before.turn_mark());
        for message in launches().filter(|p| p.session == id) {
            // At work, or (read after the turn was done) spent more than it
            // had: a new session nothing, a resumed one what it had before
            // the resume (its last row while stopped), or failing that what
            // it had when first seen up again. Taken from the stopped row,
            // growth is seen even when the first row up already shows the
            // turn done, or shows no spend at all; and the row up carrying
            // only what it had spent before reads no turn (learned, below),
            // so it still reads Starting, never Idle.
            let fresh = !message.resumed;
            let baseline = self
                .launch_baseline
                .entry(message.number)
                .or_insert(if fresh {
                    Default::default()
                } else {
                    stopped_mark.unwrap_or(mark)
                });
            let turned = at_work || baseline.turned(mark, fresh);
            if turned {
                self.launch_turned.insert(message.number);
            }
        }
        // Only launches still waiting on their echo are remembered.
        let waiting = |number: &u64| launches().any(|p| p.number == *number);
        self.launch_turned.retain(waiting);
        self.launch_baseline.retain(|number, _| waiting(number));
    }

    /// Whether `session` is a launch's (or a resume's) that this client
    /// sent with a first message, still waiting on its first turn: its
    /// bubble is not echoed yet, and the hub has not reported the session
    /// at work since. The hub's first reading of it is usually "at its
    /// prompt", before the message it was launched with has started a
    /// turn; that reads Starting here, never Idle.
    /// Held only [`FIRST_TURN_WITHIN`] after the hub took the launch, or,
    /// for a bubble the hub never took (a receipt that never came), after
    /// it was shown: a provider that never reports itself at work, or a
    /// turn this client never heard of, must not read Starting (and sort
    /// under Working) for good.
    pub(crate) fn awaiting_first_turn(&self, session: &Session) -> bool {
        session.display_state(Default::default()) == DisplayState::Input
            && self.launches().any(|p| {
                !p.unconfirmed
                    && p.session == session.id
                    && p.taken_at.unwrap_or(p.shown_at).elapsed() < FIRST_TURN_WITHIN
                    && !self.launch_turned.contains(&p.number)
            })
    }

    /// Fold a launch receipt's projection in as a row.
    pub(crate) fn upsert_patch(&mut self, patch: &SessionPatch) {
        self.upsert(&patch.row());
    }

    /// Folds a snapshot event into the roster read in flight for its
    /// session's machine, so its reply cannot roll this newer state back.
    pub(crate) fn overlay_snapshot(&mut self, data: &Value) {
        let host = crate::wire::dto::session_id(data)
            .and_then(crate::topology::federation::host_of)
            .map(str::to_owned);
        let overlay = match host {
            None => self.fleet_pending.then_some(&mut self.fleet_overlay),
            Some(host) => self.peer_seeds.get_mut(&host).map(|seed| &mut seed.overlay),
        };
        let Some(overlay) = overlay.filter(|overlay| overlay.len() < MAX_SESSIONS) else {
            return;
        };
        // Store the projection rather than retaining rich transcripts.
        let mut newer = SessionPatch::project(data);
        let Some(id) = newer.id().cloned() else {
            return;
        };
        // Child membership and status too, or a fleet read
        // served before this event rolls finished children
        // back to running (or drops new ones) until the next
        // event. Kept as the bounded projection.
        if let Some(session) = self.sessions.get(&id) {
            // Clear uses completed tool calls as work evidence.
            // Carry the parsed scalar, not an arbitrary payload.
            if SessionPatch::counts_tool_calls(data) {
                newer.tool_calls = Some(session.telemetry.tool_calls);
            }
            if SessionPatch::carries(data, "subagents") {
                newer.subagents =
                    Some(crate::wire::dto::session::inventory_row(&session.subagents));
            }
            if SessionPatch::carries(data, "workflowAgents") {
                let agents = crate::wire::dto::session::inventory_row(&session.workflow_agents);
                newer.workflow_agents = Some(agents);
            }
            if SessionPatch::carries(data, "workflows") {
                newer.workflows =
                    Some(crate::wire::dto::session::workflow_rows(&session.workflows));
            }
            if SessionPatch::carries(data, "mode") {
                newer.resume_refused = Some(session.status.resume_refused);
                newer.start_failed = Some(session.status.start_failed.clone().unwrap_or_default());
            }
        }
        overlay.entry(id).or_default().absorb(newer);
    }

    pub(crate) fn act(&mut self, session: SessionId, action: Action) {
        let beside = self.beside_the_open_chat(&session, &action);
        // A row does not show that one is out for its chat, so say it.
        if action.without_opening() && self.beside_out.iter().any(|(_, id)| *id == session) {
            self.action_number += 1;
            let number = self.action_number;
            self.refuse_locally(number, session, action, ANOTHER_UNANSWERED.into());
            return;
        }
        if self.view.shell.busy && !beside {
            return;
        }
        // One send per session at a time: its draft stays in the composer
        // until the hub answers, so a second submit would send it twice.
        if action.sent_text().is_some() && self.view.sessions.sending_to(&session) {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        // A launch shown ahead of its receipt: the hub may not know the
        // session yet, so nothing about it is sent, and the caller is told.
        if self.launching(&session) {
            self.refuse_locally(number, session, action, STILL_STARTING.into());
            return;
        }
        // A linked machine's Lookout refuses every control from here:
        // say why rather than send what its hub will refuse.
        if !matches!(action, Action::McpStatus)
            && let Some(notice) = self
                .sessions
                .get(&session)
                .and_then(Session::read_only_notice)
        {
            self.refuse_locally(number, session, action, notice);
            return;
        }
        let valid = self.view.shell.connected
            && (self.view.sessions.selected.as_ref() == Some(&session) || action.without_opening())
            && self.view.may_call(action.method())
            && self.sessions.get(&session).is_some_and(|s| {
                // A message to a stopped session goes to the hub, which
                // decides: it routes a Lookout's or a replaced manager's,
                // resumes one it stopped for idleness, or refuses it as
                // ended (then a plain session resumes from here).
                (!s.stopped()
                    || action.sent_text().is_some()
                    || matches!(&action, Action::Queue(op) if !op.needs_live_session())
                    || matches!(
                        &action,
                        Action::Rename(_)
                            | Action::React { .. }
                            | Action::Continue
                            | Action::ContinueOnAccount { .. }
                            | Action::CompactByMessage
                    )
                    // A paused session keeps the pick for its next start.
                    || matches!(&action, Action::SetModel { .. } | Action::SetEffort(_))
                        && s.provider.resumable())
                    && match &action {
                        Action::Approve(..) => s.approval.is_some(),
                        Action::ApproveSame(cards) => s.approval.is_some() && !cards.is_empty(),
                        Action::Continue => !s.working(),
                        Action::CompactByMessage => s.provider == Provider::Claude && !s.working(),
                        Action::EndAndResume => s.provider.resumable(),
                        Action::ContinueOnAccount { .. } => {
                            s.provider == Provider::Claude && !s.working()
                        }
                        Action::DenyWithNote(note, _) => {
                            s.approval.is_some()
                                && !note.trim().is_empty()
                                && note.chars().count() <= crate::sessions::controls::MAX_NOTE
                        }
                        // Only an option the card on screen offered, on that card.
                        Action::AlwaysAllow { option, .. } => s
                            .approval
                            .as_ref()
                            .is_some_and(|a| a.always.iter().any(|o| &o.id == option)),
                        Action::Compact(instructions) => instructions.len() <= 4000,
                        Action::Revert(uuid) => {
                            s.provider == Provider::Codex
                                && crate::sessions::session_controls::usable_uuid(uuid)
                        }
                        Action::SetPlanMode { posture, .. } => {
                            s.plan_mode_available() && offers(&s.provider, posture)
                        }
                        Action::Review(target) => {
                            s.provider == Provider::Codex && target.wire().is_ok()
                        }
                        Action::Goal(change) => s.provider == Provider::Codex && change.valid(),
                        Action::SandboxSetup => s.windows_sandbox.is_some(),
                        Action::Rename(name) => {
                            !name.trim().is_empty()
                                && name.trim().len() <= 200
                                && !name.chars().any(char::is_control)
                        }
                        Action::McpStatus => true,
                        Action::McpReconnect(server) => {
                            !server.is_empty()
                                && s.status
                                    .mcp_servers
                                    .iter()
                                    .flatten()
                                    .any(|m| &m.name == server)
                        }
                        Action::SetFastMode(_) => s.status.fast_mode.is_some(),
                        Action::Answer(text, _) => {
                            s.questions.is_some() && !text.trim().is_empty() && text.len() <= 65536
                        }
                        Action::Send(text) | Action::SendNow(text) => {
                            !self.view.conversation.loading
                                && !text.trim().is_empty()
                                && text.len() <= 65536
                        }
                        Action::SendImages { text, images, .. } => {
                            !self.view.conversation.loading
                                && !text.trim().is_empty()
                                && text.len() <= 65536
                                && !images.is_empty()
                                && images.len() <= crate::sessions::attachments::MAX_IMAGES
                                && s.takes_images()
                                // Uploaded files are on this machine, not the session's.
                                && crate::topology::federation::host_of(session.as_str()).is_none()
                        }
                        Action::Queue(op) => op.text().is_none_or(|text| {
                            !text.trim().is_empty()
                                && text.len() <= crate::sessions::message_queue::MAX_TEXT_BYTES
                        }),
                        Action::React { message, .. } => s.lookout && !message.is_empty(),
                        Action::Stop | Action::Terminate => true,
                        Action::Answers(answers, _) => {
                            // An MCP form's optional fields may be blank; its
                            // consent (the last answer) never is.
                            let blank_ok = s.elicitation_server.is_some();
                            s.questions.is_some()
                                && !answers.is_empty()
                                && answers.len() <= 20
                                && answers.last().is_some_and(|a| !a.trim().is_empty())
                                && answers
                                    .iter()
                                    .all(|a| (blank_ok || !a.trim().is_empty()) && a.len() <= 65536)
                        }
                        Action::SetModel { model, effort, .. } => {
                            !model.trim().is_empty()
                                && model.len() < 256
                                && effort.as_deref().is_none_or(crate::launch::valid_effort)
                        }
                        Action::SetEffort(effort) => crate::launch::valid_effort(effort),
                        Action::SetPermission { mode, .. } => offers(&s.provider, mode),
                    }
            });
        if !valid {
            self.refuse_locally(number, session, action, ACTION_UNAVAILABLE.into());
            return;
        } else {
            if let Some(text) = action.sent_text() {
                if self.view.sessions.waiting_messages() >= 32 {
                    self.refuse_locally(number, session, action, TOO_MANY_WAITING.into());
                    return;
                }
                let rows = &self.view.conversation.transcript.rows;
                let before = rows
                    .iter()
                    .rposition(|r| r.role == "You")
                    .and_then(|ix| crate::conversation::reading::Anchor::at(rows, ix));
                let steered = self.sessions.get(&session).is_some_and(Session::busy)
                    || self
                        .view
                        .sessions
                        .pending_messages
                        .iter()
                        .any(|p| p.session == session && !p.unconfirmed);
                self.view.sessions.pending_messages.push(PendingMessage {
                    number,
                    session: session.clone(),
                    text: text.to_owned(),
                    steered,
                    now: matches!(
                        action,
                        Action::SendNow(_) | Action::SendImages { now: true, .. }
                    ),
                    queued: false,
                    accepted: false,
                    uuid: None,
                    before,
                    launch: false,
                    up: false,
                    after_roster: None,
                    listed: false,
                    resumed: false,
                    doubt: None,
                    unconfirmed: false,
                    taken_at: None,
                    shown_at: std::time::Instant::now(),
                });
            }
            // A send holds only its own session (`sending`): it may wait as
            // long as a launch, and the rest of the app stays usable. So does
            // what a row asks of its chat, for another machine may be slow.
            if action.sent_text().is_some() {
                self.view.sessions.sending.push((number, session.clone()));
            } else if beside {
                self.beside_out.push((number, session.clone()));
            } else {
                self.view.shell.busy = true;
            }
            // A message to a stopped session may resume it.
            let resumes = self.sessions.get(&session).is_some_and(Session::stopped);
            let uuid = match action.sent_text().filter(|_| resumes) {
                Some(text) => {
                    self.resume_out(number, &session, text);
                    crate::launch::launch_controller::mint_uuid()
                }
                None => None,
            };
            let backend = self.backend.clone();
            self.push_in_flight(Box::pin(async move {
                let result = backend
                    .action(session.as_str(), &action, uuid.as_deref())
                    .await;
                Completion::Action(number, session, action, result)
            }));
        }
        self.dirty = true;
    }

    /// Asked of a row whose chat is not the open one. The notice is the open
    /// chat's, so what came of it is only on the receipt.
    fn beside_the_open_chat(&self, session: &SessionId, action: &Action) -> bool {
        action.without_opening() && self.view.sessions.selected.as_ref() != Some(session)
    }

    /// An action refused here, before anything was sent: its receipt says
    /// why, and so does the notice, so a refusal is never silent (the
    /// draft of a refused send stays in the composer). A failed send's
    /// warning is cleared by the next send to the session that goes
    /// through, as a refusal from the hub is.
    fn refuse_locally(&mut self, number: u64, session: SessionId, action: Action, error: String) {
        if !self.beside_the_open_chat(&session, &action) {
            self.view.shell.notice = error.clone();
            self.send_notice = action.sent_text().is_some().then(|| session.clone());
        }
        self.view.sessions.push_receipt(ActionReceipt {
            number,
            session,
            action,
            error: Some(error),
            refusal: None,
            delivered: Default::default(),
        });
        self.dirty = true;
    }

    /// Launch messages still waiting on their session's first turn: the
    /// bubbles shown, and those the transcript has echoed already.
    fn launches(&self) -> impl Iterator<Item = &PendingMessage> {
        self.view
            .sessions
            .pending_messages
            .iter()
            .filter(|p| p.launch)
            .chain(&self.echoed_launches)
    }

    /// The sessions [`Self::awaiting_first_turn`] holds at Starting now.
    pub(crate) fn awaiting_sessions(&self) -> std::collections::BTreeSet<SessionId> {
        self.launches()
            .filter_map(|p| self.sessions.get(&p.session))
            .filter(|s| self.awaiting_first_turn(s))
            .map(|s| s.id.clone())
            .collect()
    }

    pub(crate) fn session_list(&self) -> Arc<Vec<Session>> {
        Arc::new(
            self.sessions
                .values()
                .filter(|s| !self.is_shell(s.id.as_str()))
                .map(|s| {
                    let mut s = s.clone();
                    // Shown as the hub's own starting mark would be.
                    s.starting_flag |= self.awaiting_first_turn(&s);
                    s
                })
                .collect(),
        )
    }

    pub(crate) fn is_shell(&self, id: &str) -> bool {
        self.view.sessions.ended_shells.contains(id)
            || self.shells.values().any(|s| s.id.as_deref() == Some(id))
    }

    /// The hub said something of `id` in a snapshot: a launch's bubble for
    /// it knows the hub lists the session. (Not that a stop it reports is
    /// this launch's: events and replies reach the loop on separate queues,
    /// so a snapshot the hub sent before it took a resume can be read after
    /// the receipt.)
    /// One that says it runs or is starting is this launch's session there
    /// (before the launch, a resumed session was stopped): no longer in
    /// doubt, as a roster read listing it so would say.
    pub(crate) fn launch_session_described(&mut self, id: &str) {
        let running = self.sessions.get(id).is_some_and(|row| !row.stopped());
        for pending in &mut self.view.sessions.pending_messages {
            if pending.launch && pending.accepted && pending.session.as_str() == id {
                pending.listed = true;
                if running {
                    pending.doubt = None;
                    pending.unconfirmed = false;
                }
            }
        }
    }

    pub(crate) async fn fleet_read(&mut self, result: Result<Value>) -> bool {
        self.fleet_pending = false;
        let again = std::mem::take(&mut self.fleet_again);
        self.log_first_reply("fleet", self.last_fleet);
        self.view.sessions.loading = false;
        // A reply of more rows than are held is cut: it lists only some.
        let whole = result
            .as_ref()
            .ok()
            .and_then(Value::as_array)
            .is_none_or(|rows| rows.len() <= MAX_SESSIONS);
        match result.map(|reply| crate::wire::dto::session::roster_rows(reply, MAX_SESSIONS)) {
            Ok(Some(rows)) => {
                if self.view.shell.notice.starts_with("Sessions unavailable:") {
                    self.view.shell.notice.clear();
                }
                // The open session stays whatever its state: a read
                // that omits it (a launch the hub has not listed yet,
                // a history row, a session aged out while watched)
                // must not pull the conversation out from under you.
                let retained = self
                    .view
                    .sessions
                    .selected
                    .as_ref()
                    .and_then(|id| self.sessions.get(id))
                    .cloned();
                // So does a launch shown ahead of its receipt, open or not:
                // the hub cannot list it yet.
                let launching: Vec<Session> = self
                    .launches_shown()
                    .filter_map(|shown| self.sessions.get(&shown.session))
                    .cloned()
                    .collect();
                self.fleet_landed = self.fleet_reads;
                // What the hub listed (or said of since the read was asked),
                // for a launch bubble whose session has left the roster:
                // read from the reply, not the rows kept here regardless.
                let listed: std::collections::BTreeSet<SessionId> = rows
                    .iter()
                    .filter_map(|row| crate::wire::dto::session_id(row).map(SessionId::from))
                    .chain(self.fleet_overlay.keys().cloned())
                    .collect();
                let landed = self.fleet_landed;
                self.fleet_whole = whole;
                self.view.sessions.pending_messages.retain_mut(|pending| {
                    if !(pending.launch && pending.accepted) {
                        return true;
                    }
                    if listed.contains(&pending.session) {
                        pending.listed = true;
                        return true;
                    }
                    let current = pending.after_roster.is_none_or(|begun| landed > begun);
                    !(whole && current && pending.listed)
                });
                // Linked machines' rows come from their own reads.
                self.sessions
                    .retain(|id, _| crate::topology::federation::host_of(id.as_str()).is_some());
                for s in retained.into_iter().chain(launching) {
                    self.sessions.insert(s.id.clone(), s);
                }
                for row in rows {
                    self.upsert(&crate::wire::dto::session::whole_row(row));
                }
                for (_, patch) in std::mem::take(&mut self.fleet_overlay) {
                    self.upsert_patch(&patch);
                }
                self.resumed_sessions_listed(None, self.last_fleet.into_std(), |id| {
                    whole && !listed.contains(id)
                });
                // A launch's bubble that this read and a later one both say
                // is stopped (or, read whole, left out), well after the hub
                // took it (`UNCONFIRMED_AFTER`), and that nothing retired (a
                // resume whose agent was never seen up): it says it is not
                // confirmed, and stays for its echo. A cut reply that leaves
                // it out says nothing either way.
                let sessions = &self.sessions;
                for pending in &mut self.view.sessions.pending_messages {
                    if !(pending.launch && pending.accepted)
                        || pending.after_roster.is_some_and(|begun| landed <= begun)
                    {
                        continue;
                    }
                    let row = listed
                        .contains(&pending.session)
                        .then(|| sessions.get(&pending.session))
                        .flatten();
                    let there = row.is_some_and(|row| !row.stopped());
                    let doubted = row.is_some_and(Session::stopped) || (row.is_none() && whole);
                    let late = pending
                        .taken_at
                        .is_none_or(|at| at.elapsed() >= crate::sessions::state::UNCONFIRMED_AFTER);
                    match pending.doubt {
                        _ if there => {
                            pending.doubt = None;
                            pending.unconfirmed = false;
                        }
                        _ if !doubted => {}
                        None => pending.doubt = Some(landed),
                        Some(first) => pending.unconfirmed |= landed > first && late,
                    }
                }
                // Only the newest few "not confirmed" stay.
                let mut unconfirmed: Vec<u64> = self
                    .view
                    .sessions
                    .pending_messages
                    .iter()
                    .filter(|pending| pending.unconfirmed)
                    .map(|pending| pending.number)
                    .collect();
                unconfirmed.sort_unstable();
                let excess = unconfirmed
                    .len()
                    .saturating_sub(crate::sessions::state::MAX_UNCONFIRMED);
                let dropped = &unconfirmed[..excess];
                self.view
                    .sessions
                    .pending_messages
                    .retain(|pending| !(pending.unconfirmed && dropped.contains(&pending.number)));
                for patch in std::mem::take(&mut self.created_rows) {
                    if patch.id().is_some_and(|id| !self.sessions.contains_key(id)) {
                        self.upsert_patch(&patch);
                        self.created_rows.push(patch);
                    }
                }
                self.fleet_dirty = true;
                // Which chat is open is the user's to say (or the window's,
                // going back to the last one): one on screen counts as read.
                // Only a selection that never had a row here is let go; a
                // held one was retained above. A chat beside the window's was
                // opened on one session, and stays on it when it is gone.
                let selected = self.view.sessions.selected.as_ref();
                if self.beside.is_none()
                    && selected.is_some_and(|id| !self.sessions.contains_key(id))
                {
                    self.select(None).await;
                }
            }
            Ok(_) => {
                self.view.shell.notice =
                    "Sessions unavailable: hub returned an invalid session list".into()
            }
            Err(e) => self.view.shell.notice = format!("Sessions unavailable: {e}"),
        }
        if again {
            self.fetch_fleet();
        }
        true
    }

    pub(crate) fn action_settled(
        &mut self,
        number: u64,
        session: SessionId,
        action: Action,
        result: Result<Value>,
    ) -> bool {
        if action.sent_text().is_some() {
            self.view.sessions.sending.retain(|(n, _)| *n != number);
        } else if let Some(at) = self.beside_out.iter().position(|(n, _)| *n == number) {
            // By its number: its chat may have been opened since.
            self.beside_out.remove(at);
        } else {
            self.view.shell.busy = false;
        }
        let reply = result.as_ref().ok().map(ActionReply::parse);
        let queued = reply.as_ref().is_some_and(ActionReply::queued);
        // A paused session's pick: it runs from the message that resumes it.
        let from_when = match reply.as_ref().is_some_and(ActionReply::next_start) {
            true => ", from your next message",
            false => "",
        };
        // After Stop: which of the user's messages still run.
        let interrupt = match (&action, &result) {
            (Action::Stop, Ok(reply)) => crate::sessions::provider_status::Interrupt::parse(reply)
                .map(|interrupt| {
                    interrupt.notice(|uuid| {
                        self.view
                            .conversation
                            .transcript
                            .rows
                            .iter()
                            .rev()
                            .find(|r| r.role == "You" && r.receipt_uuid() == uuid)
                            .map(|r| r.text.clone())
                            .or_else(|| {
                                self.view
                                    .sessions
                                    .pending_messages
                                    .iter()
                                    .find(|p| p.uuid.as_deref() == Some(uuid))
                                    .map(|p| p.text.clone())
                            })
                    })
                })
                .or_else(|| {
                    ActionReply::parse(reply).interrupt_error.map(|e| {
                        format!(
                            "Stopped. The agent did not say which of your messages still run: {}",
                            crate::conversation::presentation::head(&e, 300)
                        )
                    })
                }),
            _ => None,
        };
        // The uuid stamped on a delivered send, so its receipts and an
        // interrupt's report can name it.
        let message_uuid = reply
            .as_ref()
            .and_then(|r| r.message_uuid.clone())
            .filter(|u| crate::sessions::session_controls::usable_uuid(u));
        // The hub could only hand the images over as file paths
        // (held for later, or a session without image input).
        let as_markers = reply.as_ref().is_some_and(|r| r.images_as_markers);
        let error = result
            .and_then(|v| Ack::parse(&v).check("Request refused"))
            .err();
        let typed = error
            .as_ref()
            .and_then(|e| crate::kernel::Refusal::of(e.as_ref()));
        let refusal = typed.map(|r| r.code.clone());
        // The session that refused it, when that is not the one written to
        // (a linked machine's hub names its own by its bare id).
        let refused_by = typed
            .and_then(|r| r.session.as_deref())
            .map(
                |id| match crate::topology::federation::host_of(session.as_str()) {
                    Some(host) => crate::topology::federation::qualify(
                        host,
                        crate::topology::federation::bare(id),
                    ),
                    None => SessionId::from(id),
                },
            )
            .filter(|id| *id != session);
        let error = error.map(|e| e.to_string());
        if error.is_some() {
            self.view
                .sessions
                .pending_messages
                .retain(|p| p.number != number);
        } else if let Some(pending) = self
            .view
            .sessions
            .pending_messages
            .iter_mut()
            .find(|p| p.number == number)
        {
            pending.accepted = true;
            pending.queued |= queued && !pending.now;
            pending.uuid = message_uuid.clone();
        }
        let delivered = reply
            .as_ref()
            .filter(|_| error.is_none() && action.sent_text().is_some())
            .map(|reply| crate::sessions::state::Delivered {
                resumed: reply.resumed,
                went_to: reply.went_to().map(SessionId::from),
            })
            .unwrap_or(crate::sessions::state::Delivered {
                resumed: false,
                went_to: refused_by,
            });
        // The hub knew it had stopped before this client did.
        if delivered.resumed
            && !self.resumes.iter().any(|r| r.number == number)
            && let Some(text) = action.sent_text()
        {
            self.resume_out(number, &session, text);
        }
        let resumed = delivered.went_to.as_ref().unwrap_or(&session);
        self.resume_answered(
            number,
            (error.is_none() && delivered.resumed).then_some((resumed, message_uuid)),
        );
        if delivered.went_to.is_some() {
            // It is echoed there, never here.
            self.view
                .sessions
                .pending_messages
                .retain(|p| p.number != number);
        } else if delivered.resumed
            && let Some(text) = action.sent_text()
        {
            self.send_resumed(number, &session, text);
        }
        // A refused live switch says what was refused: the title chip
        // keeps the hub's recorded value, so the notice is the only
        // sign the pick did not take.
        let error = error.map(|error| match &action {
            _ if error.starts_with("The model change was accepted") => error,
            // The card moved on: never retried; the refreshed row
            // below shows the current one.
            _ if action.card().is_some()
                && crate::sessions::session_controls::stale_card(&error) =>
            {
                crate::sessions::session_controls::STALE_NOTICE.into()
            }
            Action::SetPlanMode { .. } => format!("Plan mode change refused: {error}"),
            Action::Compact(_) | Action::CompactByMessage => {
                format!("Compaction refused: {error}")
            }
            Action::Revert(_) => format!("Undo refused: {error}"),
            Action::Review(_) => format!("Review not started: {error}"),
            Action::Goal(_) => format!("Goal change refused: {error}"),
            Action::SandboxSetup => format!("Sandbox setup refused: {error}"),
            Action::React { .. } => format!("Reaction not saved: {error}"),
            Action::Rename(_) => {
                format!("Name saved on this device only; the hub could not rename it: {error}")
            }
            Action::McpReconnect(server) => {
                format!("Reconnecting {server} failed: {error}")
            }
            Action::SetFastMode(_) => format!("Fast mode change refused: {error}"),
            Action::SetModel { .. } => format!("Model change refused: {error}"),
            Action::SetEffort(_) => format!("Effort change refused: {error}"),
            Action::SetPermission { .. } => format!("Access change refused: {error}"),
            Action::Queue(op) => op.failure(&error),
            // The hub stopped waiting for the delivery, which runs on: the
            // message may well arrive.
            Action::Send(_) | Action::SendNow(_) | Action::SendImages { .. }
                if outcome_unknown(&error) =>
            {
                send_outcome_unknown(&error)
            }
            _ => error,
        });
        // A send that went through has nothing to say of its own: it leaves
        // the notice to the action that set it (sends settle in any order
        // with other actions, so a late one would wipe theirs).
        let quiet_send = error.is_none()
            && action.sent_text().is_some()
            && !(as_markers && matches!(action, Action::SendImages { .. }));
        let notice = error.clone().unwrap_or_else(|| {
            if queued && action.sent_text().is_none() {
                "Change queued; the provider will apply it when ready".into()
            } else {
                match &action {
                    Action::SetModel { model, effort, .. } => {
                        let model = crate::launch::model_catalog::model_display_name(model);
                        match effort {
                            Some(effort) => format!(
                                "Model change accepted: {model} · {} effort{from_when}",
                                crate::launch::effort_label(effort)
                            ),
                            None => format!("Model change accepted: {model}{from_when}"),
                        }
                    }
                    Action::SetEffort(effort) => format!(
                        "Effort change accepted: {}{from_when}",
                        crate::launch::effort_label(effort)
                    ),
                    Action::SetPermission { label, .. } => {
                        format!("Access change accepted: {label}")
                    }
                    Action::Queue(op) => op.success().into(),
                    Action::Stop => interrupt.clone().unwrap_or_default(),
                    Action::AlwaysAllow { label, .. } => format!("Allowed · {label}"),
                    Action::ApproveSame(cards) => format!("Allowed for {}", cards.len()),
                    Action::EndAndResume => "The agent was ended and started again".into(),
                    Action::ContinueOnAccount { name, .. } => format!("Continuing on {name}"),
                    Action::Compact(_) | Action::CompactByMessage => "Compacting context…".into(),
                    Action::Revert(_) => {
                        "Undone: the conversation now ends before that message".into()
                    }
                    Action::SetPlanMode { plan: true, .. } => "Plan mode on".into(),
                    Action::SetPlanMode { plan: false, .. } => "Plan mode off".into(),
                    Action::Review(target) => {
                        format!("Review started: {}", target.label())
                    }
                    Action::Goal(crate::sessions::codex_extras::GoalChange::Clear) => {
                        "Goal cleared".into()
                    }
                    Action::Goal(_) => "Goal saved".into(),
                    Action::SandboxSetup => "Setting up the Windows sandbox…".into(),
                    Action::McpReconnect(server) => format!("Reconnecting {server}…"),
                    Action::SendImages { .. } if as_markers => IMAGES_AS_MARKERS.into(),
                    _ => String::new(),
                }
            }
        });
        // A rename's answer is the renaming window's to say, in place of
        // its "Name saved" (see the window's rename receipts): never a
        // notice that outlives the session it was about.
        if self.beside_the_open_chat(&session, &action) {
            // Its chat is not the one the notice is shown in.
        } else if !quiet_send && !matches!(action, Action::Rename(_)) {
            self.view.shell.notice = notice;
            // A failed send's warning is cleared by the next send to the
            // same session that goes through; any other notice is not.
            self.send_notice =
                (error.is_some() && action.sent_text().is_some()).then(|| session.clone());
        } else if self.send_notice.as_ref() == Some(&session) {
            self.view.shell.notice.clear();
            self.send_notice = None;
        }
        self.view.sessions.push_receipt(ActionReceipt {
            number,
            session,
            action,
            error,
            refusal,
            delivered,
        });
        self.fetch_fleet();
        self.fetch_conversation();
        true
    }
}

/// A call whose outcome is unknown: the hub's timeout ("call timed out;
/// outcome is unknown, …") or this app's own wait running out.
/// Whether `mode` is the exact wire id of a mode this client switches
/// `provider` to; an unknown one is never sent.
fn offers(provider: &Provider, mode: &str) -> bool {
    Permission::choices(provider)
        .iter()
        .any(|choice| choice.wire(provider).is_ok_and(|wire| wire == mode))
}

fn outcome_unknown(error: &str) -> bool {
    error.contains("outcome is unknown") || error.contains("outcome unknown")
}

/// What a send whose outcome is unknown says: it may have been sent (the
/// hub's delivery runs on after the wait), so the draft stays but the
/// conversation is the one to check, and the assistant's fresh
/// conversation when the hub routed it there.
fn send_outcome_unknown(error: &str) -> String {
    if error.contains("fresh conversation") {
        "The message may have been sent to the assistant's fresh conversation; check it before sending again".into()
    } else {
        "The message may have been sent; check the conversation before sending again".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_send_whose_outcome_is_unknown_says_it_may_have_been_sent() {
        let hub = "call timed out; outcome is unknown, do not automatically retry";
        assert!(outcome_unknown(hub));
        assert!(outcome_unknown(
            "Request timed out; outcome unknown. Check the session before retrying"
        ));
        assert!(!outcome_unknown("session not found"));
        assert_eq!(
            send_outcome_unknown(hub),
            "The message may have been sent; check the conversation before sending again"
        );
        let routed = format!("{hub}; it went to the assistant's fresh conversation lookout-2");
        assert!(
            send_outcome_unknown(&routed).contains("fresh conversation; check it"),
            "{routed}"
        );
    }
}
