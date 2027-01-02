//! What Codex says, taken from its socket as fast as it comes.
//!
//! An app-server drops a client that does not read along: a hundred messages
//! that it cannot send, and the connection is closed. A long answer comes in
//! more and smaller pieces than the chat takes them in, so they wait here,
//! those of one message as one. So do those of several that are written at a
//! time, whose pieces take turns.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::{Stream, StreamExt};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::{self, Message};

use super::client::DriverExit;

pub(super) struct Hearing {
    heard: Arc<Heard>,
    /// Aborted with it.
    _reader: JoinSet<()>,
}

#[derive(Default)]
struct Heard {
    said: Mutex<Said>,
    more: Notify,
}

#[derive(Default)]
struct Said {
    waiting: VecDeque<Value>,
    /// Why no more comes.
    end: Option<DriverExit>,
}

impl Hearing {
    pub(super) fn of<S>(mut ws: S) -> Self
    where
        S: Stream<Item = tungstenite::Result<Message>> + Send + Unpin + 'static,
    {
        let heard = Arc::new(Heard::default());
        let its = heard.clone();
        let mut reader = JoinSet::new();
        reader.spawn(async move {
            let end = loop {
                match ws.next().await {
                    Some(Ok(Message::Text(text))) => its.take_in(&text),
                    Some(Ok(Message::Close(_))) => break DriverExit::WebsocketClose,
                    Some(Ok(_)) => {} // ping/pong/binary — ignore
                    Some(Err(_)) => break DriverExit::WebsocketReadFailed,
                    None => break DriverExit::WebsocketEof,
                }
            };
            its.said.lock().unwrap().end = Some(end);
            its.more.notify_one();
        });
        Self {
            heard,
            _reader: reader,
        }
    }

    /// The next message, or why there is none any more.
    pub(super) async fn next(&mut self) -> Result<Value, DriverExit> {
        loop {
            {
                let mut said = self.heard.said.lock().unwrap();
                if let Some(value) = said.waiting.pop_front() {
                    return Ok(value);
                }
                if let Some(end) = said.end {
                    return Err(end);
                }
            }
            self.heard.more.notified().await;
        }
    }

    /// Whether the driver has had all that came.
    pub(super) fn is_empty(&self) -> bool {
        self.heard.said.lock().unwrap().waiting.is_empty()
    }
}

/// How many messages that are written at a time are looked through for the one
/// that a piece goes on with.
const AT_A_TIME: usize = 64;

fn is_piece(value: &Value) -> bool {
    value["params"]["delta"].is_string() && value.get("id").is_none()
}

impl Heard {
    /// One frame may carry one JSON-RPC object or several newline-delimited
    /// ones.
    fn take_in(&self, frame: &str) {
        let values = frame.lines().map(str::trim).filter(|line| !line.is_empty());
        for value in values.filter_map(|line| serde_json::from_str(line).ok()) {
            let mut said = self.said.lock().unwrap();
            // Never past anything else, which may end what it goes on with.
            let pieces = said.waiting.iter_mut().rev().take(AT_A_TIME);
            let mut pieces = pieces.take_while(|before| is_piece(before));
            if !is_piece(&value) || !pieces.any(|before| goes_on(before, &value)) {
                said.waiting.push_back(value);
            }
        }
        self.more.notify_one();
    }
}

/// Puts `next` behind `last` if both are pieces of the same text.
fn goes_on(last: &mut Value, next: &Value) -> bool {
    let is_same = |last: &Value, next: &Value| {
        let (last, next) = (last.as_object(), next.as_object());
        last.zip(next).is_some_and(|(last, next)| {
            let rest = |(key, value): &(&String, &Value)| *key != "delta" || !value.is_string();
            last.iter().filter(rest).eq(next.iter().filter(rest))
        })
    };
    let text = next["params"]["delta"].as_str();
    let Some(text) = text.filter(|_| last["params"]["delta"].is_string()) else {
        return false;
    };
    if next.get("id").is_some()
        || last["method"] != next["method"]
        || !is_same(&last["params"], &next["params"])
    {
        return false;
    }
    if let Some(Value::String(all)) = last.pointer_mut("/params/delta") {
        all.push_str(text);
    }
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn piece(method: &str, item: &str, text: &str) -> Value {
        json!({ "method": method, "params": { "threadId": "t", "itemId": item, "delta": text } })
    }

    #[tokio::test]
    async fn pieces_that_wait_are_one_and_the_end_comes_last() {
        let (answer, output) = (
            "item/agentMessage/delta",
            "item/commandExecution/outputDelta",
        );
        let usage = json!({ "method": "thread/tokenUsage/updated", "params": {} });
        let said = [
            piece(answer, "1", "a"),
            piece(answer, "1", "b "),
            piece(answer, "2", "c"),
            piece(output, "2", "d"),
            usage.clone(),
            piece(output, "2", "e"),
            piece(output, "2", "f"),
            piece(answer, "2", "g"),
            piece(output, "2", "h"),
            piece(answer, "2", "i"),
        ];
        // Two of them in one frame.
        let frame = format!("{}\n{}\n", said[0], said[1]);
        let rest = said[2..].iter().map(Value::to_string);
        let frames = std::iter::once(frame).chain(rest).map(Message::Text);
        let frames = frames.chain([Message::Close(None)]).map(Ok);
        let mut hearing = Hearing::of(futures_util::stream::iter(frames.collect::<Vec<_>>()));
        // The reader had it all before anybody asked.
        while hearing.heard.said.lock().unwrap().end.is_none() {
            tokio::task::yield_now().await;
        }
        let mut told = Vec::new();
        let end = loop {
            match hearing.next().await {
                Ok(value) => told.push(value),
                Err(end) => break end,
            }
        };
        assert_eq!(
            told,
            [
                piece(answer, "1", "ab "),
                piece(answer, "2", "c"),
                piece(output, "2", "d"),
                usage,
                piece(output, "2", "efh"),
                piece(answer, "2", "gi"),
            ]
        );
        assert_eq!(end, DriverExit::WebsocketClose);
        assert!(hearing.is_empty());
    }
}
