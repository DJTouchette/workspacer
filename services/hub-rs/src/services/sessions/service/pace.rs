//! When each session was last told something by the hub. Whatever tells
//! sessions things on its own (the link watch, ticket decisions) shares one
//! [`Pace`]: a session's row says it is busy only some time after a message
//! reached it, so "idle" alone would let two of them send at one idle moment.
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::time::Instant;

/// Nobody waits longer than this between two messages to one session.
const KEPT: Duration = super::watch::NOTIFY_GAP;

#[derive(Default)]
pub(super) struct Pace(Mutex<HashMap<String, Last>>);

#[derive(Clone, Copy)]
struct Last {
    at: Instant,
    /// The message is still on its way, however long that takes.
    sending: bool,
}

impl Last {
    fn within(self, gap: Duration) -> bool {
        self.sending || self.at.elapsed() < gap
    }
}

impl Pace {
    /// Whether nothing was sent to `session` for `gap`.
    pub(super) fn free(&self, session: &str, gap: Duration) -> bool {
        let last = self.0.lock().unwrap();
        last.get(session).is_none_or(|last| !last.within(gap))
    }

    /// Take the turn to message `session`, if nothing was sent to it for
    /// `gap`. It is held until dropped, and `gap` counts from then.
    pub(super) fn turn(&self, session: &str, gap: Duration) -> Option<Turn<'_>> {
        let mut last = self.0.lock().unwrap();
        last.retain(|_, last| last.within(KEPT));
        let before = last.get(session).copied();
        if before.is_some_and(|last| last.within(gap)) {
            return None;
        }
        let now = Last {
            at: Instant::now(),
            sending: true,
        };
        last.insert(session.to_owned(), now);
        Some(Turn {
            pace: self,
            session: session.to_owned(),
            before,
            refused: false,
        })
    }
}

/// One session's turn. Dropped, also by a panic, the session counts as told:
/// the message may have arrived.
pub(super) struct Turn<'a> {
    pace: &'a Pace,
    session: String,
    before: Option<Last>,
    refused: bool,
}

impl Turn<'_> {
    /// The message certainly did not arrive: it is as if none was sent.
    pub(super) fn refused(mut self) {
        self.refused = true;
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut last = self.pace.0.lock().unwrap();
        let session = std::mem::take(&mut self.session);
        let sent = Last {
            at: Instant::now(),
            sending: false,
        };
        match (self.refused, self.before) {
            (false, _) => last.insert(session, sent),
            (true, Some(before)) => last.insert(session, before),
            (true, None) => last.remove(&session),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAP: Duration = Duration::from_secs(20);

    #[tokio::test(start_paused = true)]
    async fn a_session_is_taken_while_a_message_is_on_its_way_and_for_the_gap() {
        let pace = Pace::default();
        let turn = pace.turn("a", GAP).unwrap();
        assert!(pace.turn("b", GAP).is_some(), "another session's is free");
        // Slower than any gap, as when the message resumes the session.
        tokio::time::advance(KEPT * 2).await;
        assert!(!pace.free("a", GAP) && pace.turn("a", GAP).is_none());
        drop(turn);
        assert!(pace.turn("a", GAP).is_none(), "the gap starts now");
        tokio::time::advance(GAP).await;
        assert!(!pace.free("a", KEPT), "each waits its own gap");
        // Refused: the earlier message is still the last one.
        pace.turn("a", GAP).unwrap().refused();
        assert!(pace.free("a", GAP) && !pace.free("a", KEPT));
        tokio::time::advance(KEPT - GAP).await;
        assert!(pace.turn("a", KEPT).is_some());
    }
}
