//! Manager-bound sends. A send to a manager still fenced by an unfinished
//! handoff is held in its journal; an accepted send records the worker
//! signatures it carried so the same completion is not woken twice.
use super::ReplacementState;
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;
pub struct MessageTracker {
    state: Arc<ReplacementState>,
}
#[derive(Clone, Debug)]
pub enum SendOutcome {
    Accepted,
    Rejected { status: u16, reason: String },
    Uncertain(String),
}
pub enum BeginDelivery {
    Held,
    Send(TrackedDelivery),
}
pub struct TrackedDelivery {
    state: Arc<ReplacementState>,
    signatures: Vec<(String, String)>,
}
impl MessageTracker {
    pub fn new(state: Arc<ReplacementState>) -> Arc<Self> {
        Arc::new(Self { state })
    }
    pub fn begin(
        self: &Arc<Self>,
        target: &str,
        message: &str,
        signatures: &[(String, String)],
        source: Option<Value>,
        outbox: bool,
    ) -> Result<BeginDelivery> {
        if !outbox && self.state.hold_message(target, message, signatures, source)? {
            return Ok(BeginDelivery::Held);
        }
        Ok(BeginDelivery::Send(TrackedDelivery {
            state: self.state.clone(),
            signatures: signatures.to_vec(),
        }))
    }
}
impl TrackedDelivery {
    pub fn finish(self, outcome: &SendOutcome) -> Result<()> {
        if matches!(outcome, SendOutcome::Accepted) {
            for (worker, signature) in &self.signatures {
                self.state.record_signature(worker, signature)?;
            }
        }
        Ok(())
    }
}

pub struct DeliveryResult {
    pub held: bool,
    pub outcome: SendOutcome,
    /// The uuid the provider driver stamped on the message (Claude stream),
    /// as the daemon reported it; `None` for every other driver and for a
    /// held message (replayed later under a fresh uuid).
    pub message_uuid: Option<String>,
    /// The message's images reached the agent only as `[Image: <path>]`
    /// markers (held for later, or a session without image input).
    pub images_as_markers: bool,
}
impl DeliveryResult {
    pub fn accepted(&self) -> bool {
        matches!(self.outcome, SendOutcome::Accepted)
    }
    pub fn wire(&self) -> Value {
        match &self.outcome {
            SendOutcome::Accepted => {
                let mut wire = json!({"ok":true,"held":self.held});
                if let Some(uuid) = &self.message_uuid {
                    wire["messageUuid"] = json!(uuid);
                }
                if self.images_as_markers {
                    wire["imagesAsMarkers"] = json!(true);
                }
                wire
            }
            SendOutcome::Rejected { status, reason } => {
                json!({"ok":false,"status":status,"delivery":"rejected","error":reason})
            }
            SendOutcome::Uncertain(reason) => {
                json!({"ok":false,"delivery":"unknown","error":reason})
            }
        }
    }
}
/// The common manager-bound transport. Normal sends may be held durably; only
/// the handoff coordinator uses outbox=true to drain those journaled messages.
#[allow(clippy::too_many_arguments)]
pub async fn send_engine(
    engine: &claudemon::daemon::embedded::EmbeddedClient,
    tracker: &Arc<MessageTracker>,
    target: &str,
    message: &str,
    signatures: &[(String, String)],
    source_request: Option<Value>,
    outbox: bool,
    inbox: Option<&crate::services::manager_requests::ManagerRequests>,
) -> Result<DeliveryResult> {
    send_engine_with(
        engine,
        tracker,
        target,
        message,
        signatures,
        source_request,
        outbox,
        inbox,
        claudemon::session::Delivery::Steer,
        claudemon::session::MessageSender::Agent,
        None,
        &[],
    )
    .await
}
/// [`send_engine`] with an explicit [`claudemon::session::Delivery`] and
/// [`claudemon::session::MessageSender`]. The delivery applies only to an
/// immediate send: a message the tracker HOLDS durably is replayed later as a
/// plain steer, because by then the turn it was meant to cut into is gone.
/// (`send_engine` itself names the sender `Agent`: its callers are fleet
/// wakes, progress and workflow deliveries — never a person typing.)
///
/// `images` are `files.upload` paths the caller already confined; the daemon
/// loads them for the immediate send. A HELD message has no image channel to
/// replay through, so it is journaled with `[Image: <path>]` markers ahead of
/// its text and reaches the agent that way.
#[allow(clippy::too_many_arguments)]
pub async fn send_engine_with(
    engine: &claudemon::daemon::embedded::EmbeddedClient,
    tracker: &Arc<MessageTracker>,
    target: &str,
    message: &str,
    signatures: &[(String, String)],
    source_request: Option<Value>,
    outbox: bool,
    inbox: Option<&crate::services::manager_requests::ManagerRequests>,
    delivery: claudemon::session::Delivery,
    sender: claudemon::session::MessageSender,
    message_uuid: Option<&str>,
    images: &[String],
) -> Result<DeliveryResult> {
    use anyhow::{Context, bail};
    use claudemon::daemon::embedded::{Command, CommandRejected};
    let resolved_target = if source_request.is_some() {
        inbox
            .context("Source request delivery requires manager inbox")?
            .host_target(target)?
    } else {
        target.to_string()
    };
    let target = resolved_target.as_str();
    let mut content = message.to_string();
    if let Some(source) = &source_request {
        let inbox = inbox.context("Source request delivery requires manager inbox")?;
        let request = inbox.request(target, source["requestId"].as_str().unwrap_or(""))?;
        let attempt = request["attempts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["deliveryId"] == source["deliveryId"])
            .context("Request delivery attempt unavailable")?;
        if attempt["status"] == "accepted" || request.get("intents").is_some() {
            return Ok(DeliveryResult {
                held: false,
                outcome: SendOutcome::Accepted,
                message_uuid: None,
                images_as_markers: false,
            });
        }
        if attempt["status"] != "pending" {
            bail!(
                "Only pending source delivery may send; unknown must not replay, rejected requires new attempt"
            );
        }
        content = request["userContent"]
            .as_str()
            .context("Unresolved request content unavailable")?
            .into();
        if request["bootstrap"] == true {
            content = format!(
                "{}\n\nThe user says:\n\n{}",
                crate::services::launch_instructions::manager_doctrine(),
                content.trim()
            );
        }
    }
    let journaled = if images.is_empty() {
        content.clone()
    } else {
        let mut marked: String = images
            .iter()
            .map(|path| format!("[Image: {path}]\n"))
            .collect();
        marked.push_str(&content);
        marked
    };
    let tracked = match tracker.begin(
        target,
        &journaled,
        signatures,
        source_request.clone(),
        outbox,
    )? {
        BeginDelivery::Held => {
            return Ok(DeliveryResult {
                held: true,
                outcome: SendOutcome::Accepted,
                message_uuid: None,
                images_as_markers: !images.is_empty(),
            });
        }
        BeginDelivery::Send(delivery) => delivery,
    };
    if let Some(source) = &source_request {
        inbox.unwrap().finish_delivery(
            source["requestId"].as_str().unwrap_or(""),
            source["deliveryId"].as_str().unwrap_or(""),
            "unknown",
        )?;
    }
    let command = match message_uuid {
        Some(uuid) => Command::IdentifiedMessage {
            id: target.into(),
            text: content,
            delivery,
            sender,
            uuid: uuid.into(),
            images: images.to_vec(),
        },
        None => Command::Message {
            id: target.into(),
            text: content,
            delivery,
            sender,
            images: images.to_vec(),
        },
    };
    let mut stamped = None;
    let mut images_as_markers = false;
    let outcome =
        match tokio::time::timeout(std::time::Duration::from_secs(15), engine.request(command))
            .await
        {
            Ok(Ok(reply)) => {
                stamped = reply["message_uuid"].as_str().map(str::to_owned);
                images_as_markers = reply["imagesAsMarkers"] == true;
                SendOutcome::Accepted
            }
            Ok(Err(error)) => {
                if let Some(rejected) = error.downcast_ref::<CommandRejected>() {
                    SendOutcome::Rejected {
                        status: rejected.status,
                        reason: rejected.message.clone(),
                    }
                } else {
                    SendOutcome::Uncertain(error.to_string())
                }
            }
            Err(_) => SendOutcome::Uncertain("Daemon message acknowledgement timed out".into()),
        };
    if let Some(source) = &source_request {
        inbox.unwrap().finish_delivery(
            source["requestId"].as_str().unwrap_or(""),
            source["deliveryId"].as_str().unwrap_or(""),
            match &outcome {
                SendOutcome::Accepted => "accepted",
                SendOutcome::Rejected { .. } => "rejected",
                SendOutcome::Uncertain(_) => "unknown",
            },
        )?;
    }
    tracked.finish(&outcome)?;
    Ok(DeliveryResult {
        held: false,
        outcome,
        message_uuid: stamped,
        images_as_markers,
    })
}
