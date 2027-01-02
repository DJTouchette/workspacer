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

/// How long the next message waits for Pi to take the one before. A Pi at
/// rest that gets two at once puts the second off until its turn is over, and
/// lets what is typed meanwhile go first. One at work takes them in order, but
/// only as it comes to them.
const TAKING: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub(super) struct Sent {
    messages: Vec<Typed>,
    /// When the last one was typed.
    typed_at: Option<Instant>,
}

impl Sent {
    pub(super) fn of(left: Vec<Typed>) -> Self {
        Self {
            messages: left,
            // As far as is known.
            typed_at: Some(Instant::now()),
        }
    }

    pub(super) fn add(&mut self, text: String) -> &Typed {
        self.messages.push(Typed {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            at: crate::session::prompt_cache::now_ms(),
            typed: false,
            taken: None,
        });
        self.messages.last().expect("just pushed")
    }

    /// The next one to type, if its time has come. Pi writes a command
    /// nowhere: it is not waited for.
    pub(super) fn next(&mut self) -> Option<String> {
        let is_taking = |message: &Typed| message.typed && message.taken.is_none();
        if self.typed_at.is_some_and(|at| at.elapsed() < TAKING)
            && self.messages.iter().any(is_taking)
        {
            return None;
        }
        let nth = self.messages.iter().position(|message| !message.typed)?;
        self.typed_at = Some(Instant::now());
        let message = &mut self.messages[nth];
        message.typed = true;
        let text = message.text.clone();
        if is_command(&text) {
            self.messages.remove(nth);
        }
        Some(text)
    }

    pub(super) fn is_waiting(&self) -> bool {
        self.messages.iter().any(|message| !message.typed)
    }

    /// Whether the agent is to get anything, not only the terminal.
    pub(super) fn is_for_agent(&self) -> bool {
        let mut texts = self.messages.iter().map(|message| &message.text);
        texts.any(|text| !is_command(text))
    }

    /// Those that were never typed are given up.
    pub(super) fn drop_untyped(&mut self) -> usize {
        let before = self.messages.len();
        self.messages.retain(|message| message.typed);
        before - self.messages.len()
    }

    /// Pi has written `text` down, at `at`. Whether it is one of these, and
    /// so in the chat.
    pub(super) fn took(&mut self, text: &str, at: Option<i64>) -> bool {
        let found = self.messages.iter().position(|message| {
            message.typed
                && message.taken.is_none()
                && at.is_none_or(|at| at >= message.at)
                && same(&message.text, text)
        });
        if let Some(found) = found {
            self.messages[found].taken = Some(Instant::now());
        }
        found.is_some()
    }

    /// The first that was sent after `at`.
    pub(super) fn after(&self, at: Option<i64>) -> Option<&str> {
        let is_later = |message: &&Typed| at.is_some_and(|at| message.at > at);
        Some(self.messages.iter().find(is_later)?.id.as_str())
    }

    /// What the record is to hold.
    pub(super) fn kept(&mut self) -> Vec<Typed> {
        let settled = |taken: Instant| taken.elapsed() > SETTLED;
        self.messages
            .retain(|message| !message.taken.is_some_and(settled));
        self.messages.clone()
    }

    /// How many Pi did not take.
    pub(super) fn unread(&self) -> usize {
        let unread = self
            .messages
            .iter()
            .filter(|message| message.taken.is_none());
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
    fn a_message_is_typed_once_pi_has_the_one_before() {
        let mut sent = Sent::default();
        for text in ["one", "/model", "two\tx\r\n", "three"] {
            sent.add(text.into());
        }
        assert!(!sent.took("one", None), "it was not typed yet");
        assert_eq!(sent.next().as_deref(), Some("one"));
        assert_eq!(sent.next(), None);
        assert!(sent.took("one", None));
        assert_eq!(sent.next().as_deref(), Some("/model"));
        assert_eq!(sent.next().as_deref(), Some("two\tx\r\n"));
        assert_eq!(sent.next(), None);
        assert_eq!(sent.unread(), 2);
        assert!(!sent.took("typed in the terminal", None));
        assert!(sent.took("two    x", None));
        assert_eq!(sent.next().as_deref(), Some("three"));
        assert!(!sent.is_waiting());
        assert_eq!(sent.unread(), 1);
        assert!(!sent.took("one", None));
        assert_eq!(sent.kept().len(), 3);
    }

    /// It is at work, and takes them after its next step.
    #[test]
    fn a_pi_that_takes_its_time_gets_the_next_message_all_the_same() {
        let mut sent = Sent::default();
        sent.add("one".into());
        sent.add("two".into());
        sent.next();
        assert_eq!(sent.next(), None);
        sent.typed_at = Instant::now().checked_sub(TAKING);
        assert_eq!(sent.next().as_deref(), Some("two"));
        assert!(sent.took("two", None));
        assert!(sent.took("one", None), "in whatever order");
    }

    #[test]
    fn an_older_message_with_the_same_words_is_another() {
        let mut sent = Sent::default();
        let at = sent.add("go on".into()).at;
        sent.next();
        assert!(!sent.took("go on", Some(at - 1)));
        assert!(sent.took("go on", Some(at)));
        assert!(!sent.took("go on", Some(at + 5)));
    }

    #[test]
    fn what_was_never_typed_can_be_given_up() {
        let mut sent = Sent::default();
        sent.add("typed".into());
        sent.next();
        sent.add("/compact".into());
        assert_eq!(sent.unread(), 2);
        assert_eq!(sent.drop_untyped(), 1);
        assert_eq!(sent.unread(), 1);
    }
}
