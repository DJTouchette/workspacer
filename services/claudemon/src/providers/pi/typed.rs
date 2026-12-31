//! The user's messages for Pi's terminal, from being sent until Pi has each
//! in its session file.
//!
//! One is in the chat at once, typed when Pi can take it, and Pi writes it
//! down when it comes to it, which may be a turn later. The chat then has it
//! already. All of that outlives an engine: they are in the TUI's engine
//! record, and the next engine finds the ones Pi took by reading the file
//! again.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Typed {
    pub(super) id: String,
    pub(super) text: String,
    /// When it was sent, in milliseconds.
    pub(super) at: i64,
    /// It went to the terminal, or was about to.
    pub(super) typed: bool,
    /// Since when Pi has it, as far as this engine saw.
    #[serde(skip)]
    taken: Option<Instant>,
}

/// How long after Pi took it a message stays on the record: until the chat's
/// place in the file is surely saved.
const SETTLED: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(super) struct Sent(Vec<Typed>);

impl Sent {
    pub(super) fn of(left: Vec<Typed>) -> Self {
        Self(left)
    }

    pub(super) fn add(&mut self, text: String) -> &Typed {
        self.0.push(Typed {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            at: crate::session::prompt_cache::now_ms(),
            typed: false,
            taken: None,
        });
        self.0.last().expect("just pushed")
    }

    /// The messages to type now. Pi writes a command nowhere: it is not
    /// waited for.
    pub(super) fn take_untyped(&mut self) -> Vec<String> {
        let untyped = self.0.iter_mut().filter(|message| !message.typed);
        let texts = untyped.map(|message| {
            message.typed = true;
            message.text.clone()
        });
        let texts = texts.collect();
        self.0.retain(|message| !is_command(&message.text));
        texts
    }

    pub(super) fn is_waiting(&self) -> bool {
        self.0.iter().any(|message| !message.typed)
    }

    /// Those that were never typed are given up.
    pub(super) fn drop_untyped(&mut self) -> usize {
        let before = self.0.len();
        self.0.retain(|message| message.typed);
        before - self.0.len()
    }

    /// Pi has written `text` down, at `at`. Whether it is one of these, and
    /// so in the chat.
    pub(super) fn took(&mut self, text: &str, at: Option<i64>) -> bool {
        let found = self.0.iter().position(|message| {
            message.typed
                && message.taken.is_none()
                && at.is_none_or(|at| at >= message.at)
                && same(&message.text, text)
        });
        let Some(found) = found else { return false };
        // It takes them in order.
        for message in &mut self.0[..=found] {
            message.taken.get_or_insert_with(Instant::now);
        }
        true
    }

    /// What the record is to hold.
    pub(super) fn kept(&mut self) -> Vec<Typed> {
        let settled = |taken: Instant| taken.elapsed() > SETTLED;
        self.0.retain(|message| !message.taken.is_some_and(settled));
        self.0.clone()
    }

    /// How many Pi did not take.
    pub(super) fn unread(&self) -> usize {
        let unread = self.0.iter().filter(|message| message.taken.is_none());
        unread.count()
    }
}

/// `/model`, `!ls`: for Pi's terminal rather than for the agent.
fn is_command(text: &str) -> bool {
    text.trim_start().starts_with(['/', '!'])
}

/// Pi's editor changes tabs and line ends.
fn same(sent: &str, written: &str) -> bool {
    let plain = |text: &str| -> String {
        let kept = |c: &char| !c.is_whitespace() && !c.is_control();
        text.chars().filter(kept).collect()
    };
    plain(sent) == plain(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_waited_for_until_pi_has_it_or_a_later_one() {
        let mut sent = Sent::default();
        for text in ["one", "two\tx\r\n", "/model", "three"] {
            sent.add(text.into());
        }
        assert!(sent.is_waiting());
        assert!(!sent.took("one", None), "it was not typed yet");
        assert_eq!(
            sent.take_untyped(),
            ["one", "two\tx\r\n", "/model", "three"]
        );
        assert!(!sent.is_waiting());
        assert_eq!(sent.unread(), 3);
        assert!(sent.took("two    x", None));
        assert_eq!(sent.unread(), 1);
        assert!(!sent.took("one", None));
        assert!(!sent.took("typed in the terminal", None));
        assert_eq!(sent.kept().len(), 3);
    }

    #[test]
    fn an_older_message_with_the_same_words_is_another() {
        let mut sent = Sent::default();
        let at = sent.add("go on".into()).at;
        sent.take_untyped();
        assert!(!sent.took("go on", Some(at - 1)));
        assert!(sent.took("go on", Some(at)));
        assert!(!sent.took("go on", Some(at + 5)));
    }

    #[test]
    fn what_was_never_typed_can_be_given_up() {
        let mut sent = Sent::default();
        sent.add("typed".into());
        sent.take_untyped();
        sent.add("/compact".into());
        assert_eq!(sent.unread(), 2);
        assert_eq!(sent.drop_untyped(), 1);
        assert_eq!(sent.unread(), 1);
    }
}
