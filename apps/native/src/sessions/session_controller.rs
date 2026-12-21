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
use crate::sessions::session::Session;
use crate::sessions::state::{ActionReceipt, PendingMessage};
use crate::wire::dto::decode::Ack;
use crate::wire::dto::session::{ActionReply, SessionPatch};

impl ControllerLoop {
    pub(crate) fn reconcile_messages(&mut self) {
        if self.view.conversation.loading {
            return;
        }
        let rows = &self.view.conversation.transcript.rows;
        let mut consumed_through: Option<usize> = None;
        self.view.sessions.pending_messages.retain_mut(|pending| {
            if self.view.sessions.selected.as_ref() != Some(&pending.session) {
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
            if let Some((ix, _)) = rows
                .iter()
                .enumerate()
                .skip(start)
                .find(|(_, r)| r.role == "You" && r.text == pending.text)
            {
                consumed_through = Some(ix);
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
    }

    pub(crate) fn fetch_fleet(&mut self) {
        if !self.view.shell.connected || self.fleet_pending {
            return;
        }
        self.fleet_pending = true;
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
        if *session != before {
            self.fleet_dirty = true;
        }
    }

    /// Fold a launch receipt's projection in as a row.
    pub(crate) fn upsert_patch(&mut self, patch: &SessionPatch) {
        self.upsert(&patch.row());
    }

    /// Folds a snapshot event into the fleet read in flight, so its reply
    /// cannot roll this newer state back.
    pub(crate) fn overlay_snapshot(&mut self, data: &Value) {
        if !self.fleet_pending || self.fleet_overlay.len() >= MAX_SESSIONS {
            return;
        }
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
            if SessionPatch::carries(data, "workflows") {
                newer.workflows =
                    Some(crate::wire::dto::session::workflow_rows(&session.workflows));
            }
        }
        self.fleet_overlay.entry(id).or_default().absorb(newer);
    }

    pub(crate) fn act(&mut self, session: SessionId, action: Action) {
        if self.view.shell.busy {
            return;
        }
        // One send per session at a time: its draft stays in the composer
        // until the hub answers, so a second submit would send it twice.
        if action.sent_text().is_some() && self.view.sessions.sending_to(&session) {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        // A linked machine's Lookout refuses every control from here:
        // say why rather than send what its hub will refuse.
        if !matches!(action, Action::McpStatus)
            && let Some(notice) = self
                .sessions
                .get(&session)
                .and_then(Session::read_only_notice)
        {
            self.view.sessions.push_receipt(ActionReceipt {
                number,
                session,
                action,
                error: Some(notice),
            });
            self.dirty = true;
            return;
        }
        let valid = self.view.shell.connected
            && self.view.sessions.selected.as_ref() == Some(&session)
            && self.view.may_call(action.method())
            && self.sessions.get(&session).is_some_and(|s| {
                (!s.stopped()
                    || matches!(&action, Action::Queue(op) if !op.needs_live_session())
                    || matches!(&action, Action::Rename(_)))
                    && match &action {
                        Action::Approve(..) => s.approval.is_some(),
                        Action::DenyWithNote(note, _) => {
                            s.approval.is_some() && !note.trim().is_empty() && note.len() <= 4000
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
                            s.plan_mode_available() && matches!(posture.as_str(), "ask" | "yolo")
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
                        Action::SetPermission { mode, .. } => {
                            Permission::from_wire(&s.provider, mode).is_some()
                        }
                    }
            });
        if !valid {
            self.view.sessions.push_receipt(ActionReceipt {
                number,
                session,
                action,
                error: Some(
                    "Action unavailable for this session or connection; nothing was sent".into(),
                ),
            });
        } else {
            if let Some(text) = action.sent_text() {
                if self.view.sessions.pending_messages.len() >= 32 {
                    self.view.sessions.push_receipt(ActionReceipt { number, session, action, error: Some("Too many unacknowledged messages; wait for delivery before sending more".into()) });
                    self.dirty = true;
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
                        .any(|p| p.session == session);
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
                });
            }
            // A send holds only its own session (`sending`): it may wait as
            // long as a launch, and the rest of the app stays usable.
            if action.sent_text().is_some() {
                self.view.sessions.sending.push((number, session.clone()));
            } else {
                self.view.shell.busy = true;
            }
            let backend = self.backend.clone();
            let stream = self
                .sessions
                .get(&session)
                .is_some_and(|s| s.transport.is_stream());
            self.push_in_flight(Box::pin(async move {
                let result = backend.action(session.as_str(), &action, stream).await;
                Completion::Action(number, session, action, result)
            }));
        }
        self.dirty = true;
    }

    pub(crate) fn session_list(&self) -> Arc<Vec<Session>> {
        Arc::new(
            self.sessions
                .values()
                .filter(|s| !self.is_shell(s.id.as_str()))
                .cloned()
                .collect(),
        )
    }

    pub(crate) fn is_shell(&self, id: &str) -> bool {
        self.retired_shells.contains(id)
            || self.shells.values().any(|s| s.id.as_deref() == Some(id))
    }

    pub(crate) async fn fleet_read(&mut self, result: Result<Value>) -> bool {
        self.fleet_pending = false;
        self.log_first_reply("fleet", self.last_fleet);
        self.view.sessions.loading = false;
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
                // Linked machines' rows come from their own reads.
                self.sessions
                    .retain(|id, _| crate::topology::federation::host_of(id.as_str()).is_some());
                if let Some(s) = retained {
                    self.sessions.insert(s.id.clone(), s);
                }
                for row in rows {
                    self.upsert(&row);
                }
                for (_, patch) in std::mem::take(&mut self.fleet_overlay) {
                    self.upsert_patch(&patch);
                }
                if let Some(patch) = self.created_row.take()
                    && let Some(id) = patch.id()
                    && !self.sessions.contains_key(id)
                {
                    self.upsert_patch(&patch);
                    self.created_row = Some(patch);
                }
                self.fleet_dirty = true;
                // Pick a first session only when none is open, or
                // the selected id never had a row here. A held one
                // was retained above, so this never moves away from it.
                if self
                    .view
                    .sessions
                    .selected
                    .as_ref()
                    .is_none_or(|id| !self.sessions.contains_key(id))
                {
                    // This machine's first, when it has any.
                    let first = self
                        .sessions
                        .keys()
                        .find(|id| crate::topology::federation::host_of(id.as_str()).is_none())
                        .or_else(|| self.sessions.keys().next())
                        .cloned();
                    self.select(first).await;
                }
            }
            Ok(_) => {
                self.view.shell.notice =
                    "Sessions unavailable: hub returned an invalid session list".into()
            }
            Err(e) => self.view.shell.notice = format!("Sessions unavailable: {e}"),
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
        } else {
            self.view.shell.busy = false;
        }
        let reply = result.as_ref().ok().map(ActionReply::parse);
        let queued = reply.as_ref().is_some_and(ActionReply::queued);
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
                            .find(|r| r.role == "You" && r.uuid == uuid)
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
            .err()
            .map(|e| e.to_string());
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
            pending.uuid = message_uuid;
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
            Action::Compact(_) => format!("Compaction refused: {error}"),
            Action::Revert(_) => format!("Undo refused: {error}"),
            Action::Review(_) => format!("Review not started: {error}"),
            Action::Goal(_) => format!("Goal change refused: {error}"),
            Action::SandboxSetup => format!("Sandbox setup refused: {error}"),
            Action::Rename(_) => {
                format!("Name saved on this device; the hub did not rename it: {error}")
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
                                "Model change accepted: {model} · {} effort",
                                crate::launch::effort_label(effort)
                            ),
                            None => format!("Model change accepted: {model}"),
                        }
                    }
                    Action::SetEffort(effort) => format!(
                        "Effort change accepted: {}",
                        crate::launch::effort_label(effort)
                    ),
                    Action::SetPermission { label, .. } => {
                        format!("Access change accepted: {label}")
                    }
                    Action::Queue(op) => op.success().into(),
                    Action::Stop => interrupt.clone().unwrap_or_default(),
                    Action::AlwaysAllow { label, .. } => format!("Allowed · {label}"),
                    Action::Compact(_) => "Compacting context…".into(),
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
        if !quiet_send {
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
        });
        self.fetch_fleet();
        self.fetch_conversation();
        true
    }
}

/// A call whose outcome is unknown: the hub's timeout ("call timed out;
/// outcome is unknown, …") or this app's own wait running out.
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
