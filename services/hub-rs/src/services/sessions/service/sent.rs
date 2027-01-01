//! Messages sent under their caller's own UUID (`messageUuid`), so that one
//! sent again after a lost connection is not said to the agent twice.
//!
//! A client that hears no answer cannot tell a lost message from a lost
//! reply. It sends again under the same UUID, and the hub answers from what
//! it wrote down (`sent-messages.json` in the hub data dir):
//! - delivered: the first send's own reply, with `duplicate: true`;
//! - still on its way: this call waits for that send;
//! - may have arrived (a timeout, or a hub that stopped mid-send): refused,
//!   "outcome is unknown";
//! - refused then, so never delivered: sent now.
//!
//! A send is written down before anything can reach the agent. A UUID names
//! one text: a client that changes the text takes a new one.
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{sync::watch, time::Instant};

/// How long a send is remembered; a client sends again well within it.
const KEPT_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How many are, the newest first.
const MAX_KEPT: usize = 5000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    /// When it was first sent (epoch ms).
    at: i64,
    /// The reply, once delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply: Option<Value>,
    /// Open while the send runs in this process.
    #[serde(skip)]
    running: Option<watch::Receiver<()>>,
}

impl Record {
    fn running(&self) -> Option<watch::Receiver<()>> {
        self.running.clone().filter(|run| run.has_changed().is_ok())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Document {
    #[serde(default)]
    sent: BTreeMap<String, Record>,
}

#[derive(Default)]
pub(super) struct Sent {
    path: Option<PathBuf>,
    /// By session and UUID.
    state: Mutex<BTreeMap<String, Record>>,
    writing: tokio::sync::Mutex<()>,
}

/// What to do with a send.
pub(super) enum Admission {
    /// Not sent before: send it, and settle the claim.
    Send(Claim),
    /// It was delivered: this is its reply.
    Delivered(Value),
}

/// A send this process is making. Dropped without a word before
/// [`Claim::sending`], nothing was sent; after it, that is not known.
pub(super) struct Claim {
    sent: Arc<Sent>,
    key: String,
    sending: bool,
    /// Closes when the claim is settled or dropped: those who wait look again.
    _running: watch::Sender<()>,
}

impl Sent {
    pub(super) fn open(path: Option<PathBuf>) -> Self {
        let read = path.as_ref().and_then(|path| match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<Document>(&bytes)
                .map_err(|error| tracing::warn!(%error, "sent messages are unreadable"))
                .ok(),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, "sent messages are unreadable");
                }
                None
            }
        });
        Self {
            path,
            state: Mutex::new(read.unwrap_or_default().sent),
            writing: Default::default(),
        }
    }

    /// The sessions with a message of which nobody knows that it arrived.
    pub(super) fn unanswered(&self) -> std::collections::BTreeSet<String> {
        let state = self.state.lock().unwrap();
        let open = state.iter().filter(|(_, record)| record.reply.is_none());
        open.filter_map(|(key, _)| Some(key.split_once(' ')?.0.to_owned()))
            .collect()
    }

    /// Take the message `uuid` to session `id`, waiting until `deadline` for
    /// a send of it already under way.
    pub(super) async fn admit(
        self: &Arc<Self>,
        id: &str,
        uuid: &str,
        deadline: Instant,
    ) -> Result<Admission> {
        let key = format!("{id} {}", uuid.to_ascii_lowercase());
        let claim = loop {
            let mut running = {
                let mut state = self.state.lock().unwrap();
                match state.get(&key) {
                    None => {
                        let (open, running) = watch::channel(());
                        let at = chrono::Utc::now().timestamp_millis();
                        let record = Record {
                            at,
                            reply: None,
                            running: Some(running),
                        };
                        state.insert(key.clone(), record);
                        prune(&mut state, at);
                        break Claim {
                            sent: self.clone(),
                            key,
                            sending: false,
                            _running: open,
                        };
                    }
                    Some(record) => {
                        if let Some(reply) = &record.reply {
                            let mut reply = reply.clone();
                            reply["duplicate"] = json!(true);
                            return Ok(Admission::Delivered(reply));
                        }
                        record.running().ok_or_else(|| {
                            anyhow!(
                                "sessions.sendMessage: this message was sent before and may have arrived; outcome is unknown, do not automatically retry"
                            )
                        })?
                    }
                }
            };
            if tokio::time::timeout_at(deadline, running.changed())
                .await
                .is_err()
            {
                return Err(anyhow!(crate::protocol::CALL_TIMED_OUT));
            }
        };
        // Unwritten, a restart would forget it was sent: better than sending
        // nothing at all from a full disk.
        if let Err(error) = self.write().await {
            tracing::warn!(%error, "a message being sent was not written down");
        }
        Ok(Admission::Send(claim))
    }

    /// The session was deleted for good: what was sent to it. Whether there
    /// was anything. One under way stays, as its outcome is written down.
    pub(super) async fn forget(&self, id: &str) -> Result<bool> {
        let of_session = format!("{id} ");
        let removed: Vec<(String, Record)> = {
            let mut state = self.state.lock().unwrap();
            let keys: Vec<String> = state
                .iter()
                .filter(|(key, record)| key.starts_with(&of_session) && record.running().is_none())
                .map(|(key, _)| key.clone())
                .collect();
            keys.into_iter()
                .filter_map(|key| state.remove(&key).map(|record| (key, record)))
                .collect()
        };
        if removed.is_empty() {
            return Ok(false);
        }
        if let Err(error) = self.write().await {
            // Still in the file: the next try has to find it.
            let mut state = self.state.lock().unwrap();
            for (key, record) in removed {
                state.entry(key).or_insert(record);
            }
            return Err(error);
        }
        Ok(true)
    }

    async fn write(&self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let _one = self.writing.lock().await;
        let document = Document {
            sent: self.state.lock().unwrap().clone(),
        };
        let document = serde_json::to_value(document)?;
        tokio::task::spawn_blocking(move || {
            crate::services::platform::atomic_json(&path, &document, true)
        })
        .await?
    }
}

/// Forget what is too old or too many. One under way stays.
fn prune(state: &mut BTreeMap<String, Record>, now: i64) {
    state.retain(|_, record| record.at > now - KEPT_MS || record.running().is_some());
    while state.len() > MAX_KEPT {
        let oldest = state
            .iter()
            .filter(|(_, record)| record.running().is_none())
            .min_by_key(|(_, record)| record.at)
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else { break };
        state.remove(&oldest);
    }
}

impl Claim {
    /// From here on the message may reach the agent.
    pub(super) fn sending(&mut self) {
        self.sending = true;
    }

    /// The send ended: delivered with `reply`, or (`None`) refused. One whose
    /// outcome is not known is dropped instead.
    pub(super) async fn settle(mut self, reply: Option<Value>) {
        {
            let mut state = self.sent.state.lock().unwrap();
            match (state.get_mut(&self.key), reply) {
                (Some(record), Some(reply)) => record.reply = Some(reply),
                (_, None) => {
                    state.remove(&self.key);
                }
                (None, Some(_)) => {}
            }
        }
        self.sending = true;
        // Unwritten, it reads as one that may have arrived: never sent twice.
        if let Err(error) = self.sent.write().await {
            tracing::warn!(%error, "a sent message's outcome was not written down");
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.sending {
            self.sent.state.lock().unwrap().remove(&self.key);
            // Left in the file, the next hub would take it for one that may
            // have arrived.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let sent = self.sent.clone();
                runtime.spawn(async move {
                    if let Err(error) = sent.write().await {
                        tracing::warn!(%error, "an unsent message was not forgotten");
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const UUID: &str = "0a1b2c3d-0000-4000-8000-00000000000f";

    async fn admit(sent: &Arc<Sent>) -> Result<Admission> {
        sent.admit("s1", UUID, Instant::now() + Duration::from_millis(200))
            .await
    }
    async fn claim(sent: &Arc<Sent>) -> Claim {
        match admit(sent).await.unwrap() {
            Admission::Send(claim) => claim,
            Admission::Delivered(reply) => panic!("was delivered: {reply}"),
        }
    }
    async fn refusal(sent: &Arc<Sent>) -> String {
        match admit(sent).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("admitted"),
        }
    }

    #[tokio::test]
    async fn a_delivered_message_is_answered_and_not_sent_again_even_by_the_next_hub() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("sent.json"));
        let sent = Arc::new(Sent::open(path.clone()));
        let mut first = claim(&sent).await;
        first.sending();
        assert_eq!(sent.unanswered(), ["s1".to_owned()].into());
        first.settle(Some(json!({"ok": true}))).await;
        assert!(sent.unanswered().is_empty());
        for sent in [sent, Arc::new(Sent::open(path))] {
            let Ok(Admission::Delivered(reply)) = admit(&sent).await else {
                panic!("sent twice");
            };
            assert_eq!(reply, json!({"ok": true, "duplicate": true}));
            // Another session's message is another message.
            let other = sent.admit("s2", UUID, Instant::now()).await.unwrap();
            assert!(matches!(other, Admission::Send(_)));
        }
    }

    #[tokio::test]
    async fn a_refused_message_may_be_sent_again() {
        let sent = Arc::new(Sent::default());
        let mut first = claim(&sent).await;
        first.sending();
        first.settle(None).await;
        // Given up on before anything was sent.
        drop(claim(&sent).await);
        claim(&sent).await;
    }

    #[tokio::test]
    async fn one_that_may_have_arrived_is_never_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("sent.json"));
        let sent = Arc::new(Sent::open(path.clone()));
        let mut first = claim(&sent).await;
        first.sending();
        // The hub stops here: the next one reads what was written before.
        let next = Arc::new(Sent::open(path));
        assert!(refusal(&next).await.contains("outcome is unknown"));
        drop(first);
        assert!(refusal(&sent).await.contains("outcome is unknown"));
    }

    #[tokio::test]
    async fn a_deleted_sessions_messages_are_forgotten_and_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("data");
        std::fs::create_dir(&folder).unwrap();
        let path = Some(folder.join("sent.json"));
        let sent = Arc::new(Sent::open(path.clone()));
        for id in ["s1", "s10"] {
            let deadline = Instant::now() + Duration::from_millis(200);
            let Admission::Send(mut claim) = sent.admit(id, UUID, deadline).await.unwrap() else {
                panic!("sent before");
            };
            claim.sending();
            claim.settle(Some(json!({"ok": true}))).await;
        }
        std::fs::rename(&folder, dir.path().join("away")).unwrap();
        std::fs::write(&folder, "").unwrap();
        assert!(sent.forget("s1").await.is_err());
        std::fs::remove_file(&folder).unwrap();
        std::fs::rename(dir.path().join("away"), &folder).unwrap();
        assert!(sent.forget("s1").await.unwrap());
        assert!(!sent.forget("s1").await.unwrap());
        let kept = Sent::open(path).state.lock().unwrap().clone();
        let kept: Vec<&str> = kept.keys().map(String::as_str).collect();
        assert_eq!(kept, [format!("s10 {UUID}")]);
    }

    #[tokio::test]
    async fn a_second_send_waits_for_the_first() {
        let sent = Arc::new(Sent::default());
        let mut first = claim(&sent).await;
        first.sending();
        assert_eq!(refusal(&sent).await, crate::protocol::CALL_TIMED_OUT);
        let second = tokio::spawn({
            let sent = sent.clone();
            async move { admit(&sent).await }
        });
        tokio::task::yield_now().await;
        first.settle(Some(json!({"ok": true}))).await;
        let second = second.await.unwrap().unwrap();
        assert!(matches!(second, Admission::Delivered(_)));
    }

    #[tokio::test]
    async fn what_cannot_be_written_down_is_still_sent_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "").unwrap();
        let sent = Arc::new(Sent::open(Some(dir.path().join("file/sent.json"))));
        let mut first = claim(&sent).await;
        first.sending();
        first.settle(Some(json!({"ok": true}))).await;
        assert!(matches!(admit(&sent).await, Ok(Admission::Delivered(_))));
    }

    #[tokio::test]
    async fn one_given_up_on_is_not_left_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("sent.json"));
        let sent = Arc::new(Sent::open(path.clone()));
        drop(claim(&sent).await);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !Sent::open(path.clone()).state.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn old_sends_are_forgotten_but_none_under_way() {
        let (_open, running) = watch::channel(());
        let record = |at, running| Record {
            at,
            reply: None,
            running,
        };
        let mut state = BTreeMap::from([
            ("old".to_owned(), record(1, None)),
            ("running".to_owned(), record(1, Some(running))),
        ]);
        for n in 0..MAX_KEPT as i64 + 3 {
            state.insert(format!("n{n}"), record(KEPT_MS + 10 + n, None));
        }
        prune(&mut state, KEPT_MS + 5);
        assert_eq!(state.len(), MAX_KEPT);
        assert!(state.contains_key("running") && !state.contains_key("old"));
        assert!(!state.contains_key("n0") && state.contains_key("n4"));
    }
}
