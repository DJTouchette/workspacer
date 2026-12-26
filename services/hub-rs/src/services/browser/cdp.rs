//! Chromium's DevTools protocol over its pipe: calls with their answers, and
//! events in the order they came.
//!
//! One reader and one writer thread own the two pipe ends (they are blocking
//! files on every platform). Targets attach with flattened sessions, so a
//! message is about a tab when it names that tab's session.
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

/// How long a call may take. Those that wait on a page (a navigation held for
/// the user, a script) name their own limit.
pub(super) const CALL: Duration = Duration::from_secs(15);

/// Chromium answered that it could not.
#[derive(Debug)]
pub(super) struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

/// The pipe closed: Chromium is gone.
#[derive(Debug)]
pub(super) struct Gone;
impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The browser stopped. Open the page again to start a new one.")
    }
}
impl std::error::Error for Gone {}

pub(super) struct Event {
    /// The tab's session; empty for the browser itself.
    pub session: String,
    pub method: String,
    pub params: Value,
}

type Answer = oneshot::Sender<Result<Value>>;

#[derive(Default)]
struct Waiting {
    calls: HashMap<u64, Answer>,
    closed: bool,
}

pub(super) struct Cdp {
    next: AtomicU64,
    writer: std::sync::mpsc::Sender<Vec<u8>>,
    waiting: Arc<Mutex<Waiting>>,
}

fn lock(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Forgets a call whose caller stopped waiting, so nothing piles up.
struct Forget<'a>(&'a Cdp, u64);
impl Drop for Forget<'_> {
    fn drop(&mut self) {
        lock(&self.0.waiting).calls.remove(&self.1);
    }
}

impl Cdp {
    /// Talk over `reader` and `writer`. The receiver ends when the pipe does.
    pub(super) fn start(
        reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<Event>)> {
        let (outgoing, messages) = std::sync::mpsc::channel::<Vec<u8>>();
        let (events, received) = mpsc::unbounded_channel();
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        std::thread::Builder::new()
            .name("browser-write".into())
            .spawn(move || {
                while let Ok(mut message) = messages.recv() {
                    message.push(0);
                    if writer.write_all(&message).is_err() {
                        break;
                    }
                }
            })?;
        let answers = waiting.clone();
        std::thread::Builder::new()
            .name("browser-read".into())
            .spawn(move || {
                read(reader, &answers, &events);
                let mut waiting = lock(&answers);
                waiting.closed = true;
                for (_, answer) in waiting.calls.drain() {
                    let _ = answer.send(Err(Gone.into()));
                }
            })?;
        Ok((
            Arc::new(Self {
                next: AtomicU64::new(1),
                writer: outgoing,
                waiting,
            }),
            received,
        ))
    }

    fn write(&self, id: u64, session: &str, method: &str, params: Value) {
        let mut message = json!({"id": id, "method": method, "params": params});
        if !session.is_empty() {
            message["sessionId"] = json!(session);
        }
        // A closed pipe is told by the reader, to every caller at once.
        let _ = self
            .writer
            .send(serde_json::to_vec(&message).unwrap_or_default());
    }

    /// Send without waiting for the answer. Messages go out in the order of
    /// the calls, so this keeps a run of input events in order.
    pub(super) fn notify(&self, session: &str, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.write(id, session, method, params);
    }

    pub(super) async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.call_within(session, method, params, CALL).await
    }

    pub(super) async fn call_within(
        &self,
        session: &str,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        {
            let mut waiting = lock(&self.waiting);
            if waiting.closed {
                return Err(Gone.into());
            }
            waiting.calls.insert(id, answer);
        }
        let _forget = Forget(self, id);
        self.write(id, session, method, params);
        match tokio::time::timeout(limit, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Gone.into()),
            Err(_) => Err(anyhow!(
                "The page did not answer in {} seconds; a script may be keeping it busy. Reload it, or close the browser and open the page again.",
                limit.as_secs()
            )),
        }
    }
}

fn read(reader: impl Read, waiting: &Mutex<Waiting>, events: &mpsc::UnboundedSender<Event>) {
    let mut reader = BufReader::with_capacity(256 * 1024, reader);
    let mut message = Vec::new();
    loop {
        message.clear();
        match reader.read_until(0, &mut message) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if message.last() == Some(&0) {
            message.pop();
        }
        let Ok(Value::Object(mut fields)) = serde_json::from_slice(&message) else {
            continue;
        };
        if let Some(id) = fields.get("id").and_then(Value::as_u64) {
            let Some(answer) = lock(waiting).calls.remove(&id) else {
                continue;
            };
            let _ = answer.send(match fields.remove("error") {
                Some(error) => {
                    let mut text = error["message"].as_str().unwrap_or("refused").to_owned();
                    if let Some(more) = error["data"].as_str() {
                        text = format!("{text}: {more}");
                    }
                    Err(Refused(text).into())
                }
                None => Ok(fields.remove("result").unwrap_or(Value::Null)),
            });
            continue;
        }
        let text = |value: Option<Value>| match value {
            Some(Value::String(text)) => text,
            _ => String::new(),
        };
        let event = Event {
            session: text(fields.remove("sessionId")),
            method: text(fields.remove("method")),
            params: fields.remove("params").unwrap_or(Value::Null),
        };
        if events.send(event).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answers_reach_their_callers_and_a_closed_pipe_fails_the_rest() {
        let (theirs_in, ours_out) = os_pipe::pipe().unwrap();
        let (ours_in, mut theirs_out) = os_pipe::pipe().unwrap();
        let (cdp, mut events) = Cdp::start(ours_in, ours_out).unwrap();
        let peer = std::thread::spawn(move || {
            let mut reader = BufReader::new(theirs_in);
            let mut seen = Vec::new();
            for _ in 0..3 {
                let mut message = Vec::new();
                reader.read_until(0, &mut message).unwrap();
                message.pop();
                seen.push(serde_json::from_slice::<Value>(&message).unwrap());
            }
            // Out of order, with an event between, then the pipe closes with
            // the third call unanswered.
            for text in [
                json!({"id": seen[1]["id"], "error": {"message": "no such node"}}),
                json!({"method": "Page.loadEventFired", "sessionId": "s", "params": {"a": 1}}),
                json!({"id": seen[0]["id"], "result": {"ok": true}}),
            ] {
                theirs_out.write_all(text.to_string().as_bytes()).unwrap();
                theirs_out.write_all(b"\0").unwrap();
            }
            seen
        });
        let (first, second, third) = tokio::join!(
            cdp.call("s", "A.a", json!({"x": 1})),
            cdp.call("", "B.b", json!({})),
            cdp.call("s", "C.c", json!({})),
        );
        assert_eq!(first.unwrap(), json!({"ok": true}));
        let second = second.unwrap_err();
        assert_eq!(second.downcast_ref::<Refused>().unwrap().0, "no such node");
        assert!(third.unwrap_err().is::<Gone>());
        let event = events.recv().await.unwrap();
        assert_eq!(
            (event.session.as_str(), event.method.as_str(), event.params),
            ("s", "Page.loadEventFired", json!({"a": 1}))
        );
        assert!(events.recv().await.is_none());
        let seen = peer.join().unwrap();
        assert_eq!(seen[0]["sessionId"], "s");
        assert!(seen[1].get("sessionId").is_none());
        assert!(
            cdp.call("s", "D.d", json!({}))
                .await
                .unwrap_err()
                .is::<Gone>()
        );
        assert!(lock(&cdp.waiting).calls.is_empty());
    }
}
