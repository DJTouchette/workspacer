//! `sessions.queue*` bus methods and the auto-flush worker over the hub-owned
//! message queue (`services::sessions::message_queue`). Delivery always goes through the
//! same internal send path as `sessions.sendMessage` (`send::send_message`),
//! as a human's message: the queue only ever holds what a person typed.
use super::handlers::{Target, session};
use super::{Sessions, send::MessageOutcome};
use crate::protocol::Event;
use crate::runtime::params::lenient;
use crate::services::sessions::message_queue::{Delivery, Entry, QueueConflict, valid_id};
use anyhow::{Result, anyhow, bail};
use claudemon::session::Delivery as SendDelivery;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use workspacer_kernel::SessionId;

/// How often queued sessions are re-evaluated without a new row (startup,
/// and the stale-turn fallback).
const TICK: Duration = Duration::from_secs(2);
/// How often queues are pruned against the daemon's FULL inventory.
const PRUNE_EVERY: Duration = Duration::from_secs(10 * 60);

/// A required text field: absent or `null` is missing, anything else but
/// text is refused.
fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    match value {
        Value::String(text) => Ok(text),
        Value::Null => bail!("{key} is required"),
        _ => bail!("{key} must be text"),
    }
}

/// The queued message a method names (`id`).
fn entry(id: &Value) -> Result<&str> {
    let id = required(id, "id")?;
    if !valid_id(id) {
        bail!("invalid queued message id");
    }
    Ok(id)
}

/// `sessions.queueAdd { sessionId, text }`. Images and attachments are
/// refused: a queued entry is replayed later as plain text.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct QueueAdd {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    text: Value,
    attachments: Value,
    images: Value,
}

/// `sessions.queueUpdate { sessionId, id, text, expectedText? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct QueueUpdate {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    id: Value,
    text: Value,
    expected_text: Value,
}

/// `sessions.queueRemove { sessionId, id }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct QueueEntry {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    id: Value,
}

/// `sessions.queueMove { sessionId, id, index }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct QueueMove {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    id: Value,
    #[serde(deserialize_with = "lenient")]
    index: Option<u64>,
}

/// `sessions.queueSendNow { sessionId, id, delivery? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct QueueSendNow {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    id: Value,
    delivery: Value,
}

/// Sort a send's typed outcome into the queue's vocabulary: a definite
/// rejection (safe to put back and retry on the user's say-so) or an
/// uncertain outcome (never retried). The send path decides which is which
/// structurally (see `send::MessageOutcome`), so no error wording is matched.
pub(super) fn classify(outcome: MessageOutcome) -> Delivery {
    match outcome {
        MessageOutcome::Delivered(_) => Delivery::Sent,
        MessageOutcome::Rejected(error) => Delivery::Rejected(error.to_string()),
        MessageOutcome::Uncertain(error) => Delivery::Uncertain(error.to_string()),
    }
}

impl Sessions {
    /// The local session a queue method names: a remote session queues on
    /// its owning hub.
    fn queue_session(&self, id: &Option<SessionId>) -> Result<String> {
        let id = session(id)?.to_owned();
        if self.is_remote(&id) {
            bail!("queue messages for a remote session on its owning hub");
        }
        Ok(id)
    }

    /// Run one queue mutation for `id` under that session's queue lock,
    /// which delivery also holds, then publish and answer with the queue.
    /// `change` is lazy: it runs only once the lock is held, and answers with
    /// the reply's fields besides `queue`.
    async fn queue_change(
        &self,
        id: &str,
        change: impl Future<Output = Result<Value>>,
    ) -> Result<Value> {
        let lock = self.queue.session_lock(id);
        let _serial = lock.lock().await;
        let outcome = change.await;
        // Publish whatever was committed, including a send-now's bookkeeping.
        self.queue_changed(id).await;
        let mut reply = match outcome {
            Ok(reply) => reply,
            Err(error) => {
                if let Some(conflict) = error.downcast_ref::<QueueConflict>() {
                    // A typed refusal: the caller keeps its edit and sees the
                    // newer text, then chooses to overwrite or discard.
                    // Nothing changed.
                    return Ok(json!({
                        "ok": false,
                        "error": conflict.to_string(),
                        "conflict": {"currentText": conflict.current},
                        "queue": self.queue.list(id),
                    }));
                }
                return Err(error);
            }
        };
        // A resume (or send-now) may have lifted a pause, and any change may
        // make the head sendable; let the worker look again.
        self.queue.kick(id);
        reply["queue"] = self.queue.list(id);
        Ok(reply)
    }

    /// `sessions.queueAdd`.
    pub(super) async fn queue_add(self: Arc<Self>, params: QueueAdd) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            // A queued entry is replayed later as plain text; images ride
            // only an immediate sessions.sendMessage.
            if !params.attachments.is_null() || !params.images.is_null() {
                bail!(
                    "queued messages cannot carry images or attachments; send them with sessions.sendMessage"
                );
            }
            if !self.known(&id).await? {
                bail!("unknown session");
            }
            let entry = self.queue.add(&id, required(&params.text, "text")?).await?;
            Ok(json!({"id": entry}))
        })
        .await
    }

    /// `sessions.queueUpdate`.
    pub(super) async fn queue_update(self: Arc<Self>, params: QueueUpdate) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            // The text the editor started from: a change made elsewhere
            // since then is refused rather than overwritten.
            let expected = match &params.expected_text {
                Value::Null => None,
                Value::String(text) => Some(text.as_str()),
                _ => bail!("expectedText must be text"),
            };
            self.queue
                .update(
                    &id,
                    entry(&params.id)?,
                    required(&params.text, "text")?,
                    expected,
                )
                .await?;
            Ok(json!({}))
        })
        .await
    }

    /// `sessions.queueResume`.
    pub(super) async fn queue_resume(self: Arc<Self>, params: Target) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            self.queue.resume_sending(&id).await?;
            Ok(json!({}))
        })
        .await
    }

    /// `sessions.queueRemove`.
    pub(super) async fn queue_remove(self: Arc<Self>, params: QueueEntry) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            self.queue.remove(&id, entry(&params.id)?).await?;
            Ok(json!({}))
        })
        .await
    }

    /// `sessions.queueMove`.
    pub(super) async fn queue_move(self: Arc<Self>, params: QueueMove) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            let index = params
                .index
                .ok_or_else(|| anyhow!("index must be a non-negative integer"))?;
            self.queue
                .move_to(&id, entry(&params.id)?, index as usize)
                .await?;
            Ok(json!({}))
        })
        .await
    }

    /// `sessions.queueClear`.
    pub(super) async fn queue_clear(self: Arc<Self>, params: Target) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            self.queue.clear(&id).await?;
            Ok(json!({}))
        })
        .await
    }

    /// `sessions.queueSendNow`.
    pub(super) async fn queue_send_now(self: Arc<Self>, params: QueueSendNow) -> Result<Value> {
        let id = self.queue_session(&params.session_id)?;
        self.queue_change(&id, async {
            let delivery = match &params.delivery {
                Value::Null => SendDelivery::default(),
                Value::String(mode) => match SendDelivery::from_wire(mode) {
                    Some(delivery) => delivery,
                    None => bail!("delivery must be 'steer' or 'now'"),
                },
                _ => bail!("delivery must be 'steer' or 'now'"),
            };
            let entry = entry(&params.id)?.to_owned();
            let row = self.rows.read().unwrap().get(id.as_str()).cloned();
            self.queue
                .send_now(&id, &entry, row.as_ref(), |entry| {
                    self.deliver(&id, entry, delivery)
                })
                .await?;
            Ok(json!({}))
        })
        .await
    }

    /// Deliver one entry through the `sessions.sendMessage` send path, as the
    /// human who queued it (no sending session), with `delivery` honoured.
    async fn deliver(&self, id: &str, entry: Entry, delivery: SendDelivery) -> Delivery {
        classify(
            // A queued entry never carries images (sessions.queueAdd refuses
            // them), only its own attempt uuid.
            self.send_message(
                id,
                Some(&entry.text),
                delivery,
                None,
                entry.message_uuid.as_deref(),
                &[],
                // It waited for a turn to end: that wakes nothing.
                false,
            )
            .await,
        )
    }

    /// Re-publish the session's snapshot after a queue change.
    async fn queue_changed(&self, id: &str) {
        let Some(row) = self.rows.read().unwrap().get(id).cloned() else {
            return;
        };
        let row = self.enrich(row);
        if self.listed(&row)
            && let Err(error) = self
                .hub
                .publish_wait(Event::new("sessions.snapshot", "brain", row))
                .await
        {
            eprintln!("queued-message snapshot was not published: {error}");
        }
    }

    /// Send the head entry if the session is ready and its last sent entry's
    /// turn has ended.
    async fn flush_queue(&self, id: &str) {
        let lock = self.queue.session_lock(id);
        let _serial = lock.lock().await;
        let Some(row) = self.rows.read().unwrap().get(id).cloned() else {
            return;
        };
        // A delivery receipt for the uncertain send's own uuid settles it
        // (never resends it, and never lifts a pause).
        if self.queue.confirm(id).await {
            self.queue_changed(id).await;
        }
        if self
            .queue
            .flush(id, &row, |entry| {
                self.deliver(id, entry, SendDelivery::Steer)
            })
            .await
            .is_some()
        {
            self.queue_changed(id).await;
        }
    }

    /// Drop queues of sessions neither the launch journal nor the daemon's
    /// FULL inventory (archived and empty rows included) still knows.
    async fn prune_queues(&self) {
        if self.queue.sessions().is_empty() {
            return;
        }
        let inventory = match self
            .request(
                "GET",
                "/sessions?include_archived=true&include_empty=true".into(),
                None,
            )
            .await
        {
            Ok(inventory) => inventory,
            Err(error) => {
                eprintln!("message queue pruning skipped: {error}");
                return;
            }
        };
        let Some(rows) = inventory.as_array() else {
            return;
        };
        let mut keep: BTreeSet<String> = rows
            .iter()
            .filter_map(|row| row["session_id"].as_str().map(str::to_owned))
            .collect();
        keep.extend(self.rows.read().unwrap().keys().map(ToString::to_string));
        if let Some(lifecycle) = &self.lifecycle {
            keep.extend(lifecycle.session_ids());
        }
        if let Err(error) = self.queue.prune(&keep).await {
            eprintln!("message queue was not persisted: {error}");
        }
    }

    /// Auto-flush worker: woken by observed rows and by a periodic tick.
    pub(super) async fn run_queue(
        self: Arc<Self>,
        mut kicks: tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut prune = tokio::time::interval(PRUNE_EVERY);
        prune.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut flushes = tokio::task::JoinSet::new();
        loop {
            let ids = tokio::select! {
                kick = kicks.recv() => match kick {
                    Some(id) => vec![id],
                    None => return,
                },
                _ = tick.tick() => {
                    // Re-observing the current row runs the stale-turn
                    // fallback and kicks any session that may now send.
                    for id in self.queue.pending_sessions() {
                        let row = self.rows.read().unwrap().get(id.as_str()).cloned();
                        if let Some(row) = row {
                            self.queue.observe(&row);
                        }
                    }
                    Vec::new()
                }
                _ = prune.tick() => {
                    self.prune_queues().await;
                    Vec::new()
                }
                Some(_) = flushes.join_next(), if !flushes.is_empty() => Vec::new(),
            };
            for id in ids {
                let service = self.clone();
                flushes.spawn(async move { service.flush_queue(&id).await });
            }
        }
    }

    /// The row about to be published feeds the queue's turn watch.
    pub(super) fn queue_observe(&self, row: &Value) {
        self.queue.observe(row);
    }

    pub(super) async fn queue_forget(&self, id: &str) {
        if let Err(error) = self.queue.forget(id).await {
            eprintln!("message queue was not persisted: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::sessions::service::pull_request_watch::watch_tests::Rig;

    /// The engine has a session before its update reaches the rows here;
    /// the snapshot already shows it, so it can be queued for.
    #[tokio::test]
    async fn a_session_whose_row_has_not_arrived_takes_a_queued_message() -> Result<()> {
        let mut rig = Rig::new(&[], "/nowhere").await?;
        for event in ["SessionStart", "UserPromptSubmit"] {
            rig.hook(event, "early").await?;
        }
        let add = |id: &str| {
            let params = serde_json::from_value(json!({"sessionId": id, "text": "next"}));
            rig.sessions.clone().queue_add(params.unwrap())
        };
        assert!(rig.sessions.rows.read().unwrap().is_empty());
        let added = add("early").await?;
        assert_eq!(added["queue"][0]["text"], "next");
        let error = add("never").await.unwrap_err();
        assert_eq!(error.to_string(), "unknown session");
        // Closed by the user while the engine is still ending it.
        let generation = rig.sessions.generation("early");
        let dismissals = &rig.sessions.dismissals;
        dismissals.dismiss("early", generation, json!({"sessionId": "early"}));
        assert!(add("early").await.is_err());
        rig.close().await
    }

    #[test]
    fn classification_follows_the_typed_outcome_not_the_wording() {
        assert_eq!(
            classify(MessageOutcome::Delivered(json!({"ok":true}))),
            Delivery::Sent
        );
        // Wording that once read as "uncertain" is a rejection when the send
        // path says so, and vice versa.
        assert!(matches!(
            classify(MessageOutcome::Rejected(anyhow!("connection reset"))),
            Delivery::Rejected(reason) if reason == "connection reset"
        ));
        assert!(matches!(
            classify(MessageOutcome::Uncertain(anyhow!(
                "message delivery rejected: looks definite"
            ))),
            Delivery::Uncertain(_)
        ));
    }
}
