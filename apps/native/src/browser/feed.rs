//! What passes between the controller and the browser panes outside the
//! published view: frames on their way in, input on its way out. The lock is
//! held to swap or queue, never to decode.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use super::{
    frame::RawFrame,
    input::{Input, Queue},
};

/// The hub takes input slower than it is made: this event was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Behind;

#[derive(Debug, Default)]
pub struct Feed {
    inner: Mutex<HashMap<String, Channel>>,
}

#[derive(Debug, Default)]
struct Channel {
    /// The newest frame nobody has taken. A frame that arrives before the
    /// last was taken replaces it: an old picture is never worth decoding.
    frame: Option<RawFrame>,
    arrived: Arc<tokio::sync::Notify>,
    input: Queue,
}

impl Feed {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Channel>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push_frame(&self, session: &str, frame: RawFrame) {
        let mut inner = self.lock();
        let channel = inner.entry(session.to_owned()).or_default();
        let old = channel.frame.replace(frame);
        channel.arrived.notify_one();
        drop(inner);
        drop(old);
    }

    /// The newest frame, once there is one that has not been taken. One pane
    /// at a time shows a browser, and it asks again only after drawing what
    /// it got, so a slow window gets fewer frames and never older ones.
    pub async fn next_frame(&self, session: &str) -> RawFrame {
        loop {
            let arrived = {
                let mut inner = self.lock();
                let channel = inner.entry(session.to_owned()).or_default();
                if let Some(frame) = channel.frame.take() {
                    return frame;
                }
                channel.arrived.clone()
            };
            // `notify_one` keeps its permit, so a frame that lands between
            // the look above and this wait is not missed.
            arrived.notified().await;
        }
    }

    /// Queue input. `Ok(true)` when the controller has to be told, because
    /// nothing was waiting before; [`Behind`] when the hub is.
    pub fn push_input(&self, session: &str, event: Input) -> Result<bool, Behind> {
        let mut inner = self.lock();
        let input = &mut inner.entry(session.to_owned()).or_default().input;
        let first = input.is_empty();
        if input.push(event) {
            Ok(first)
        } else {
            Err(Behind)
        }
    }

    pub fn take_input(&self, session: &str) -> Vec<Input> {
        self.lock()
            .get_mut(session)
            .map(|channel| channel.input.take())
            .unwrap_or_default()
    }

    /// Browsers with input nobody has sent yet.
    pub fn with_input(&self) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|(_, channel)| !channel.input.is_empty())
            .map(|(session, _)| session.clone())
            .collect()
    }

    /// The browser is no longer shown: its last frame is stale by the time
    /// it is again. A pane still waiting keeps its wake.
    pub fn forget(&self, session: &str) {
        if let Some(channel) = self.lock().get_mut(session) {
            channel.frame = None;
            channel.input = Queue::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn frame(seq: u64) -> RawFrame {
        RawFrame {
            seq,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn only_the_newest_frame_is_ever_taken() {
        let feed = Feed::default();
        for seq in 1..=30 {
            feed.push_frame("a", frame(seq));
        }
        feed.push_frame("b", frame(7));
        assert_eq!(feed.next_frame("a").await.seq, 30);
        assert_eq!(feed.next_frame("b").await.seq, 7);
        let wait = tokio::time::timeout(Duration::from_millis(20), feed.next_frame("a"));
        assert!(wait.await.is_err(), "each frame is taken once");
    }

    #[tokio::test]
    async fn a_waiting_pane_wakes_for_its_own_browser() {
        let feed = Arc::new(Feed::default());
        let waiting = tokio::spawn({
            let feed = feed.clone();
            async move { feed.next_frame("a").await.seq }
        });
        tokio::task::yield_now().await;
        feed.push_frame("b", frame(1));
        feed.push_frame("a", frame(2));
        assert_eq!(waiting.await.unwrap(), 2);
    }

    #[test]
    fn the_controller_is_told_once_per_batch() {
        let feed = Feed::default();
        let text = |t: &str| Input::Text { text: t.into() };
        assert_eq!(feed.push_input("a", text("x")), Ok(true));
        assert_eq!(feed.push_input("a", text("y")), Ok(false));
        assert_eq!(feed.with_input(), ["a"]);
        assert_eq!(feed.take_input("a"), [text("x"), text("y")]);
        assert_eq!(feed.push_input("a", text("z")), Ok(true));
    }
}
