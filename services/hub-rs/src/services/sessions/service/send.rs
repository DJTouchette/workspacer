//! The one internal message-send path behind `sessions.sendMessage` and the
//! hub-owned message queue. It reports a typed [`MessageOutcome`] so callers
//! that must not replay an uncertain send (the queue) decide from structure,
//! never from error wording.
use super::Sessions;
use crate::services::launch::spawn_plan::can_start;
use crate::services::sessions::fleet_hooks::{HubSent, TrackedSend};
use anyhow::anyhow;
use claudemon::{
    daemon::embedded::{COMMAND_TIMEOUT, CommandRejected},
    session::{Delivery, MessageSender},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use workspacer_kernel::{Refusal, methods};

/// How long after resuming a stopped session a message that raced the
/// resume keeps retrying definite refusals while the new driver comes up.
const RESUME_SEND_WINDOW: Duration = Duration::from_secs(20);

/// What the broker allows the launch that resumes a stopped session.
pub(super) fn launch_budget() -> Duration {
    crate::protocol::provider_timeout(methods::LAUNCH_SPAWN, crate::protocol::CALL_BUDGET)
}

/// The longest one resume keeps its session's flight: the check that it
/// waits stopped, the launch, and the sends that follow the launch, the
/// last of which may start as the window closes.
fn resume_budget() -> Duration {
    COMMAND_TIMEOUT + launch_budget() + RESUME_SEND_WINDOW + COMMAND_TIMEOUT
}

/// The longest [`Sessions::send_message`] takes to learn its outcome: the
/// send itself, and when that is refused, one resume ahead of its own (it
/// waits no longer for one) and then its own.
pub(super) fn send_budget() -> Duration {
    COMMAND_TIMEOUT + resume_budget() + resume_budget()
}

/// Single-flight, per session, for resuming a stopped session on a message:
/// two messages racing to one must produce one resume, never two lives
/// fighting over its id, while another session's resume goes on beside it.
/// Each flight is held across its resume and keeps when that was done.
#[derive(Default)]
pub(super) struct Resumes(Mutex<BTreeMap<String, Flight>>);

pub(super) type Flight = Arc<tokio::sync::Mutex<Option<Instant>>>;

impl Resumes {
    pub(super) fn flight(&self, id: &str) -> Flight {
        let mut flights = self.0.lock().unwrap();
        // One nobody holds or waits for, and no message can still be behind.
        flights.retain(|_, flight| {
            Arc::strong_count(flight) > 1 || flight.try_lock().is_ok_and(|at| recent(*at))
        });
        flights.entry(id.to_owned()).or_default().clone()
    }

    /// The sessions being resumed, or resumed a moment ago.
    pub(super) fn under_way(&self) -> std::collections::BTreeSet<String> {
        let flights = self.0.lock().unwrap();
        let under_way = flights
            .iter()
            .filter(|(_, flight)| flight.try_lock().map_or(true, |at| recent(*at)));
        under_way.map(|(id, _)| id.clone()).collect()
    }
}

/// Resumed so recently that its driver may still be coming up.
fn recent(resumed: Option<Instant>) -> bool {
    resumed.is_some_and(|at| at.elapsed() < RESUME_SEND_WINDOW)
}

/// What became of one message send.
#[derive(Debug)]
pub(super) enum MessageOutcome {
    /// The engine acknowledged it (or the tracker durably held it).
    Delivered(Value),
    /// Definitely not delivered: refused before anything reached the engine,
    /// or explicitly refused by the daemon (`CommandRejected`).
    Rejected(anyhow::Error),
    /// May have been delivered (timeout, transport loss, bookkeeping failure
    /// around the send). Never safe to replay automatically.
    Uncertain(anyhow::Error),
}

impl MessageOutcome {
    /// The `sessions.sendMessage` wire result: the outcome's own error either way.
    pub(super) fn into_result(self) -> anyhow::Result<Value> {
        match self {
            Self::Delivered(value) => Ok(value),
            Self::Rejected(error) | Self::Uncertain(error) => Err(error),
        }
    }
}

/// The `images` of an `sessions.sendMessage`: `[{path}]` naming files this
/// host's `files.upload` wrote. Each path must be one of those uploads
/// (confined by [`claudemon::session::images::confine`]: directly inside the
/// private upload directory, under the hub-composed name, a regular file) —
/// a caller can never point the agent at any other file this way. The shape
/// was checked in `params`; the daemon re-checks, sniffs and size-caps the
/// bytes when it loads them.
pub(super) async fn confined_images_off_thread(images: &Value) -> anyhow::Result<Vec<String>> {
    if images.as_array().is_none_or(Vec::is_empty) {
        return Ok(Vec::new());
    }
    // Canonicalizing and stat-ing are file I/O: off the async workers.
    let images = images.clone();
    tokio::task::spawn_blocking(move || confined_images(&images)).await?
}

/// [`confined_images_off_thread`]'s blocking check.
pub(super) fn confined_images(images: &Value) -> anyhow::Result<Vec<String>> {
    let Some(images) = images.as_array() else {
        return Ok(Vec::new());
    };
    images
        .iter()
        .map(|image| {
            let path = image["path"].as_str().unwrap_or("");
            claudemon::session::images::confine(path)
                .map(|path| path.to_string_lossy().into_owned())
                .map_err(|error| anyhow!(error))
        })
        .collect()
}

impl Sessions {
    /// Send `text` to session `id`. `from` names a sending session: present,
    /// the message is agent-to-agent (sender `Agent`, attributed with a
    /// sender header); absent, it comes from a person (sender `Human`) — only
    /// a person's `now` may claim `origin: {kind: "human"}`.
    ///
    /// `images` are already-confined upload paths ([`confined_images`]).
    ///
    /// The caller has already validated `id` (`segment`) and the wire params.
    ///
    /// `uuid`, when given, is stamped on the message's provider frame (Claude
    /// stream), so its delivery receipts (`message_receipts`) can be matched
    /// even when this send's own outcome is lost. A delivered result reports
    /// the stamped uuid as `messageUuid` whenever the driver stamps one.
    ///
    /// `wake_paused`: the user's own message from a client that asked for it
    /// (`resumePaused`), which also resumes a session the closing app paused
    /// (see [`Self::resume_stopped`]). Nobody else's does.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_message(
        &self,
        id: &str,
        text: Option<&str>,
        delivery: Delivery,
        from: Option<&str>,
        uuid: Option<&str>,
        images: &[String],
        wake_paused: bool,
    ) -> MessageOutcome {
        let Some(text) = text.filter(|s| !s.is_empty()) else {
            return MessageOutcome::Rejected(anyhow!(
                "sessions.sendMessage requires {{ sessionId, text }}"
            ));
        };
        let from = from.filter(|s| !s.is_empty());
        let text = self.attributed(text, from);
        let sender = if from.is_some() {
            MessageSender::Agent
        } else {
            MessageSender::Human
        };
        self.send_or_resume(id, &text, delivery, sender, uuid, images, wake_paused)
            .await
    }

    /// The hub's own message to `id` (a child's wake, a watch, a progress
    /// note): sent as it is, never as the user's words, and it resumes a
    /// session paused for idleness as anyone's message does.
    pub(super) async fn send_from_hub(&self, id: &str, text: &str) -> HubSent {
        match self
            .send_or_resume(
                id,
                text,
                Delivery::Steer,
                MessageSender::Agent,
                None,
                &[],
                false,
            )
            .await
        {
            MessageOutcome::Delivered(_) => HubSent::Delivered,
            MessageOutcome::Rejected(error) => HubSent::Refused(error),
            // A resume that failed and left the session paused sent nothing. One
            // that timed out may still be under way.
            MessageOutcome::Uncertain(error)
                if !format!("{error:#}").contains(crate::protocol::CALL_TIMED_OUT)
                    && self.waiting_stopped(id, false).await.is_some() =>
            {
                HubSent::Refused(error)
            }
            MessageOutcome::Uncertain(error) => HubSent::Uncertain(error),
        }
    }

    /// Send, and resume the session first when it turns out to be paused.
    /// `text` is already attributed.
    #[allow(clippy::too_many_arguments)]
    async fn send_or_resume(
        &self,
        id: &str,
        text: &str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&str>,
        images: &[String],
        wake_paused: bool,
    ) -> MessageOutcome {
        // The session the message was last handed to. Routing again once it
        // went through could name a replacement that finished meanwhile.
        let mut reached = id.to_owned();
        let outcome = self
            .send_once(id, text, delivery, sender, uuid, images, &mut reached)
            .await;
        // Only a definite refusal can mean "this session was stopped": an
        // uncertain send may have been delivered and is never replayed.
        let outcome = if matches!(outcome, MessageOutcome::Rejected(_))
            && (images.is_empty() || wake_paused)
        {
            self.resume_stopped(
                id,
                text,
                delivery,
                sender,
                uuid,
                images,
                wake_paused,
                &mut reached,
            )
            .await
            .unwrap_or(outcome)
        } else {
            outcome
        };
        // A replaced manager's message went to its successor: say so to the
        // client that wrote it, as for a Lookout conversation's.
        match outcome {
            MessageOutcome::Delivered(mut wire) if wake_paused => {
                if reached != id {
                    wire["sessionId"] = json!(reached);
                    wire["redirected"] = json!(true);
                }
                MessageOutcome::Delivered(wire)
            }
            outcome => outcome,
        }
    }

    /// Where a message to `id` goes: a replaced manager's to its successor.
    /// `None` when that cannot be told.
    pub(super) fn routed(&self, id: &str) -> Option<String> {
        match &self.lineage {
            Some(lineage) => lineage.wake_target(id).ok(),
            None => Some(id.to_owned()),
        }
    }

    /// `text` as the target reads it: an agent's message carries a sender
    /// header naming who wrote it.
    fn attributed(&self, text: &str, from: Option<&str>) -> String {
        match from {
            Some(from) => {
                let label = self.sender_label(from);
                format!(
                    "{}{text}",
                    self.fleet
                        .sender_header(from, label.as_deref().unwrap_or(""))
                )
            }
            None => text.to_owned(),
        }
    }

    /// Whether claudemon (authoritative, not this hub's projection, which can
    /// lag a resume by a snapshot) holds `id` stopped by idle shutdown, or,
    /// with `wake_paused`, stopped by the closing app or host. One the user
    /// ended is neither.
    pub(super) async fn waiting_stopped(&self, id: &str, wake_paused: bool) -> Option<Value> {
        let row = self
            .request("GET", format!("/sessions/{id}"), None)
            .await
            .ok()?;
        (crate::services::sessions::roster::ended(&row)
            && (crate::services::sessions::session_open::idle_stopped(&row)
                && (wake_paused || !self.marked_ended(id))
                || wake_paused && self.closed_with_app(id)))
        .then_some(row)
    }

    /// The user ended `id` after it was paused.
    pub(super) fn marked_ended(&self, id: &str) -> bool {
        let open = self.roster.open.as_ref();
        open.is_some_and(|open| open.marked_ended(id))
    }

    /// End a paused session: nothing runs, so its mark is all there is to
    /// change; with `processes`, and what it left running. False when `id`
    /// is not one.
    pub(super) async fn end_paused(&self, id: &str, processes: bool) -> anyhow::Result<bool> {
        let Some(open) = self.roster.open.clone().filter(|open| open.paused(id)) else {
            return Ok(false);
        };
        // A message may be bringing it back this moment: then it is live.
        let flight = self.idle_resumes.flight(id);
        let _flight = flight.lock().await;
        let row = self.request("GET", format!("/sessions/{id}"), None).await?;
        if !crate::services::sessions::roster::ended(&row) {
            return Ok(false);
        }
        if processes {
            // Only those: the engine keeps the session as it does without
            // `processes`. Under the lock above no
            // message resumes it meanwhile, and the engine refuses when it
            // runs again some other way.
            let only = json!({"signal":"SIGTERM","processes":true,"only_processes":true});
            self.request("POST", format!("/sessions/{id}/signal"), Some(only))
                .await?;
        }
        open.end(id)?;
        // Nor is it started again once its usage limit resets.
        // (`carry_on` looks again, so this only keeps its row true.)
        if let Err(error) = self.queue.set_at_reset(id, None).await {
            tracing::warn!(session = %id, %error, "an ended session's reset was not cancelled");
        }
        // The row says Paused too; linked machines read only that.
        let row = self.rows.read().unwrap().get(id).cloned();
        if let Some(row) = row {
            self.publish(row).await?;
        }
        Ok(true)
    }

    /// The hub's open set has `id` paused since before this run.
    fn closed_with_app(&self, id: &str) -> bool {
        let open = self.roster.open.as_ref();
        open.is_some_and(|open| open.closed_with_app(id))
    }

    /// A message to a session the engine stopped for idleness resumes it —
    /// same id, same conversation, the launch's own settings — with the
    /// message as its first prompt, so idle shutdown is invisible to whoever
    /// sends: the native composer, the hub queue, a job, and Fleet's own
    /// messages ([`Self::send_from_hub`]). `None` when the session is not
    /// idle-stopped (the original refusal stands).
    ///
    /// With `wake_paused` (the user's own message) this holds for a session
    /// the closing app paused too, and for the current manager when `id` is
    /// a replaced one. Anyone else's message leaves those stopped: an app
    /// reopened after a night must not start everything the user closed.
    /// A replaced manager, or a former Lookout conversation, is never
    /// brought back itself. Images cannot ride a launch, so they are sent
    /// once the resumed session takes input, never left behind.
    ///
    /// Single-flight per session ([`Resumes`]): a message that waited behind
    /// another's resume finds the session already live and is sent normally,
    /// retrying only definite refusals while the resumed driver comes up
    /// (claudemon refuses input until then rather than queue it).
    ///
    /// `reached` is set to the session the message was handed to.
    #[allow(clippy::too_many_arguments)]
    async fn resume_stopped(
        &self,
        id: &str,
        text: &str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&str>,
        images: &[String],
        wake_paused: bool,
        reached: &mut String,
    ) -> Option<MessageOutcome> {
        // A replaced manager routes elsewhere; never revive its old life.
        let target = self.routed(id)?;
        if target != id && !wake_paused {
            return None;
        }
        let id = target.as_str();
        // The user's message to one was routed to the current conversation
        // already; with none (the Lookout is off) it stays refused, as does
        // anyone else's.
        if self.fleet.lookout().is_some_and(|l| l.is_former(id)) {
            return None;
        }
        let flight = self.idle_resumes.flight(id);
        let Ok(mut flight) = tokio::time::timeout(resume_budget(), flight.lock()).await else {
            return Some(MessageOutcome::Rejected(anyhow!(
                "the paused session is still being resumed for another message; this one was not sent, send it again"
            )));
        };
        let Some(row) = self.waiting_stopped(id, wake_paused).await else {
            // Resumed while this message waited (or never stopped so): send
            // into the new life once its driver takes input.
            if !recent(*flight) {
                return None;
            }
            return Some(
                self.send_into_resumed(id, text, delivery, sender, uuid, images, reached)
                    .await,
            );
        };
        if let Err(why) = can_start(row["provider"].as_str().unwrap_or("claude")) {
            return Some(MessageOutcome::Rejected(anyhow!(
                "the paused session cannot be resumed: {why}"
            )));
        }
        let mut params = resume_params(id, &row);
        if images.is_empty() {
            params["message"] = json!(text);
            params["messageUuid"] = json!(uuid);
        }
        // Waited for as long as the launch may take: given up on sooner, it
        // would still run and deliver the message, with nobody to know.
        *reached = id.to_owned();
        let launch = async {
            let client = crate::client::Client::connect_service(&self.hub).await?;
            client
                .call_with_timeout(methods::LAUNCH_SPAWN, params, launch_budget())
                .await
        };
        let resumed = tokio::time::timeout(launch_budget(), launch)
            .await
            .unwrap_or_else(|_| Err(anyhow!(crate::protocol::CALL_TIMED_OUT)));
        if resumed.is_ok() {
            self.catch_up(id).await;
        }
        Some(match resumed {
            Ok(reply) if reply["messageQueued"] == true => {
                *flight = Some(Instant::now());
                tracing::info!(session = %id, "stopped session resumed by a message");
                let mut wire = json!({"ok":true,"resumed":true});
                if reply["messageUuid"].is_string() {
                    wire["messageUuid"] = reply["messageUuid"].clone();
                }
                MessageOutcome::Delivered(wire)
            }
            Ok(_) if !images.is_empty() => {
                *flight = Some(Instant::now());
                let sent = self
                    .send_into_resumed(id, text, delivery, sender, uuid, images, reached)
                    .await;
                // Whoever waited behind this send is not late for it.
                *flight = Some(Instant::now());
                match sent {
                    MessageOutcome::Delivered(mut wire) => {
                        wire["resumed"] = json!(true);
                        MessageOutcome::Delivered(wire)
                    }
                    outcome => outcome,
                }
            }
            Ok(_) => {
                *flight = Some(Instant::now());
                MessageOutcome::Rejected(anyhow!(
                    "the paused session was resumed but did not accept the message; send it again"
                ))
            }
            // A spawn that errored may still have started (timeout): never
            // claim the message was refused outright.
            Err(error) => MessageOutcome::Uncertain(anyhow!(
                "resuming the paused session failed; outcome is unknown, check it before resending: {error:#}"
            )),
        })
    }

    /// Send into a session that was just resumed: definite refusals are
    /// retried while its driver comes up, unless it was ended since.
    #[allow(clippy::too_many_arguments)]
    async fn send_into_resumed(
        &self,
        id: &str,
        text: &str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&str>,
        images: &[String],
        reached: &mut String,
    ) -> MessageOutcome {
        let deadline = tokio::time::Instant::now() + RESUME_SEND_WINDOW;
        loop {
            let outcome = self
                .send_once(id, text, delivery, sender, uuid, images, reached)
                .await;
            let open = self.roster.open.as_ref();
            if !matches!(outcome, MessageOutcome::Rejected(_))
                || open.is_some_and(|open| open.marked_ended(id))
                || tokio::time::Instant::now() >= deadline
            {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// One send attempt, no resume. `text` is already attributed; `reached`
    /// is set to the session it went to.
    #[allow(clippy::too_many_arguments)]
    async fn send_once(
        &self,
        id: &str,
        text: &str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&str>,
        images: &[String],
        reached: &mut String,
    ) -> MessageOutcome {
        if let Some(lineage) = &self.lineage {
            // Pure routing lookup: a failure here sent nothing.
            let target = match lineage.wake_target(id) {
                Ok(target) => target,
                Err(error) => return MessageOutcome::Rejected(error),
            };
            reached.clone_from(&target);
            let result = match lineage
                .send(&self.engine, &target, text, delivery, sender, uuid, images)
                .await
            {
                Ok(result) => result,
                // The tracker's own bookkeeping failed somewhere around the
                // send (hold journal, finish record): it may have gone out.
                Err(error) => return MessageOutcome::Uncertain(error),
            };
            return match result {
                TrackedSend::Accepted(wire) => MessageOutcome::Delivered(wire),
                TrackedSend::Rejected(status, reason) => {
                    let error = anyhow!("message delivery rejected: {reason}");
                    MessageOutcome::Rejected(match refusal(status, &reason) {
                        Some(refusal) => anyhow::Error::new(Refusal {
                            code: refusal.into(),
                            message: error.to_string(),
                            // Where it was routed, which the caller may not
                            // have named.
                            session: Some(target),
                        }),
                        None => error,
                    })
                }
                TrackedSend::Uncertain(reason) => MessageOutcome::Uncertain(anyhow!(
                    "message delivery outcome is unknown; do not retry automatically: {reason}"
                )),
            };
        }
        let mut payload = json!({"text":text,"delivery":delivery,"sender":sender});
        if let Some(uuid) = uuid {
            payload["uuid"] = json!(uuid);
        }
        if !images.is_empty() {
            payload["images"] = images.iter().map(|path| json!({"path":path})).collect();
        }
        match self
            .request("POST", format!("/sessions/{id}/message"), Some(payload))
            .await
        {
            Ok(reply) => {
                let mut wire = json!({"ok":true});
                if let Some(uuid) = reply["message_uuid"].as_str() {
                    wire["messageUuid"] = json!(uuid);
                }
                if reply["imagesAsMarkers"] == true {
                    wire["imagesAsMarkers"] = json!(true);
                }
                MessageOutcome::Delivered(wire)
            }
            Err(error) => engine_failure(error, id),
        }
    }
}

/// What a failed `/message` request to the engine means: an explicit
/// refusal (`CommandRejected`) is definite, and typed for the caller when
/// its status names one, in the engine's own words; anything else may have
/// been delivered. The typed refusal is the error itself, as on the
/// lineage path, so its code and the session it is about (`id`) reach the
/// `error` frame and the client.
fn engine_failure(error: anyhow::Error, id: &str) -> MessageOutcome {
    let Some(rejected) = error.downcast_ref::<CommandRejected>() else {
        return MessageOutcome::Uncertain(error);
    };
    match refusal(rejected.status, &rejected.message) {
        Some(code) => MessageOutcome::Rejected(anyhow::Error::new(Refusal {
            code: code.into(),
            message: error.to_string(),
            session: Some(id.to_owned()),
        })),
        None => MessageOutcome::Rejected(error),
    }
}

/// The typed refusal ([`workspacer_kernel::refusal`]) of the engine's answer
/// to a message, by its HTTP status: `/message` refuses a stopped session,
/// and only that, with 409, and one whose driver has already gone (the
/// moments between a stop and its row reading stopped) with 410: both
/// `ended`. A session it no longer holds at all (a stopped one it let go
/// after a week) is a 404 "session not found" (`gone`), apart from a 404 for
/// a terminal session with no wrapper. A client resumes a plain stopped
/// session on either; it never reads the wording.
pub(super) fn refusal(status: u16, message: &str) -> Option<&'static str> {
    match status {
        409 | 410 => Some(workspacer_kernel::refusal::ENDED),
        404 if message.contains("session not found") => Some(workspacer_kernel::refusal::GONE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{MessageOutcome, confined_images, engine_failure, refusal};
    use claudemon::daemon::embedded::CommandRejected;
    use serde_json::json;
    use workspacer_kernel::refusal::{ENDED, GONE};

    /// The engine's refusal on the direct (no-lineage) path reaches the
    /// caller's `error` frame with its code, in the engine's words, as the
    /// lineage path's does; a refusal its status does not type carries no
    /// code, and a failure that is not a refusal stays uncertain.
    #[test]
    fn a_direct_refusal_carries_its_code_to_the_error_frame() {
        let rejected = |status: u16, message: &str| {
            anyhow::Error::new(CommandRejected {
                status,
                message: message.into(),
            })
        };
        let stopped = "daemon returned 409 Conflict: session has ended";
        let MessageOutcome::Rejected(error) = engine_failure(rejected(409, stopped), "s") else {
            panic!("a refusal is definite")
        };
        let frame = crate::protocol::Frame::failure("1", &error);
        assert_eq!(frame.code, ENDED);
        assert_eq!(frame.error, stopped);
        assert_eq!(frame.session_id, "s");
        assert_eq!(
            workspacer_kernel::Refusal::of(error.as_ref()).map(|r| r.code.as_str()),
            Some(ENDED)
        );

        let MessageOutcome::Rejected(error) = engine_failure(rejected(400, "bad text"), "s") else {
            panic!("a refusal is definite")
        };
        assert!(crate::protocol::Frame::failure("2", &error).code.is_empty());
        assert!(matches!(
            engine_failure(anyhow::anyhow!("timed out"), "s"),
            MessageOutcome::Uncertain(_)
        ));
    }

    /// The engine's refusals of a message, typed by status: 409 is its
    /// refusal of a stopped session, 404 "session not found" of one it no
    /// longer holds; any other answer stays untyped.
    #[test]
    fn engine_refusals_are_typed_by_status() {
        let stopped = r#"daemon returned 409 Conflict: {"error":"session has ended and cannot accept chat input","mode":"stopped"}"#;
        assert_eq!(refusal(409, stopped), Some(ENDED));
        assert_eq!(
            refusal(410, "daemon returned 410 Gone: wrapper disconnected"),
            Some(ENDED)
        );
        assert_eq!(
            refusal(404, "daemon returned 404 Not Found: session not found"),
            Some(GONE)
        );
        assert_eq!(
            refusal(
                404,
                "daemon returned 404 Not Found: no wrapper attached to that session"
            ),
            None
        );
        assert_eq!(refusal(503, "session input queue is full"), None);
        assert_eq!(refusal(422, "bad image"), None);
    }

    #[test]
    fn images_must_name_this_hosts_uploads() {
        assert!(confined_images(&json!(null)).unwrap().is_empty());
        assert!(confined_images(&json!([])).unwrap().is_empty());
        let dir = claudemon::session::images::upload_dir();
        for refused in [
            json!([{"path": "/etc/passwd"}]),
            json!([{"path": dir.join("m-1-abcdef01.txt")}]),
            json!([{"path": dir.join("m-1-ffffffff.png")}]),
            json!([{"path": "relative/m-1-abcdef01.png"}]),
        ] {
            let error = confined_images(&refused).unwrap_err().to_string();
            // (A missing upload directory is refused as such.)
            assert!(
                error.contains("not a file uploaded") || error.contains("upload directory"),
                "{refused}: {error}"
            );
        }
    }
}

/// What the engine's `row` says of the launch that resumes `id`. A launch
/// record (this hub launched it) supplies everything else; the row covers a
/// session it did not. A transport the engine only assumed is left out, for
/// the config to decide.
pub(crate) fn resume_params(id: &str, row: &Value) -> Value {
    let mut params = json!({"resumeSessionId": id});
    for key in ["provider", "cwd", "transport"] {
        if key == "transport" && row["transport_assumed"] == true {
            continue;
        }
        if let Some(value) = row[key].as_str().filter(|v| !v.is_empty()) {
            params[key] = json!(value);
        }
    }
    params
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    #[test]
    fn a_resume_names_only_a_transport_the_engine_recorded() {
        let mut row = json!({"provider":"claude","cwd":"/work","transport":"pty"});
        assert_eq!(resume_params("s-1", &row)["transport"], "pty");
        row["transport_assumed"] = json!(true);
        assert_eq!(
            resume_params("s-1", &row),
            json!({"resumeSessionId":"s-1","provider":"claude","cwd":"/work"})
        );
    }
}
