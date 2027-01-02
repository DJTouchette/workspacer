//! The user's messages on their way to the server.
//!
//! Each is sent once the server has the one before: it takes in messages that
//! reach it together in any order. Those that wait are kept in the server's
//! engine record ([`super::ServeRecord`]), for the next engine to send. One
//! leaves the record before it is sent, so nothing in it was ever sent.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Message {
    pub(super) id: String,
    pub(super) text: String,
}

#[derive(Debug, Default)]
pub(super) struct Outbox {
    waiting: VecDeque<Message>,
    /// The one that was sent, until the server says that it has it.
    on_its_way: Option<String>,
    /// Those the agent has not begun to answer. OpenCode's ids sort by age.
    unread: BTreeSet<String>,
    /// The number in the last id.
    last: u64,
}

impl Outbox {
    /// A new message of the user's, with the id it is to have.
    pub(super) fn take_in(&mut self, text: String) -> Message {
        self.last = message_id(self.last);
        let message = Message {
            id: message_name(self.last),
            text,
        };
        self.put(message.clone());
        message
    }

    /// One that waits already.
    pub(super) fn put(&mut self, message: Message) {
        self.unread.insert(message.id.clone());
        self.waiting.push_back(message);
    }

    pub(super) fn waiting(&self) -> &VecDeque<Message> {
        &self.waiting
    }

    /// The one to send now, if any.
    pub(super) fn next(&mut self) -> Option<Message> {
        if self.on_its_way.is_some() {
            return None;
        }
        let message = self.waiting.pop_front()?;
        self.on_its_way = Some(message.id.clone());
        Some(message)
    }

    /// Whether `id` was sent and the server has not said that it has it. It
    /// is not waited for any longer.
    pub(super) fn give_up(&mut self, id: &str) -> bool {
        let waited = self.on_its_way.as_deref() == Some(id);
        if waited {
            self.on_its_way = None;
        }
        waited
    }

    /// The server speaks of the message `info` in our session.
    pub(super) fn heard_of(&mut self, info: &Value) {
        let Some(id) = info["id"].as_str() else {
            return;
        };
        if info["role"] == "user" {
            self.give_up(id);
            self.waiting.retain(|message| message.id != id);
        } else if info["role"] == "assistant" {
            // It answers that message, and has seen the older ones.
            let read = info["parentID"].as_str().unwrap_or(id);
            self.unread.retain(|unread| unread.as_str() > read);
        }
    }

    /// The server has these messages of our session. `running`: it has been
    /// up since they were sent.
    pub(super) fn heard_all(&mut self, messages: &[Value], running: bool) {
        for message in messages {
            let info = &message["info"];
            if let Some(id) = info["id"].as_str().filter(|_| info["role"] == "user") {
                if running {
                    self.unread.insert(id.to_owned());
                }
            }
            self.heard_of(info);
        }
    }

    /// The agent will not get `id`, and the chat says so.
    pub(super) fn told(&mut self, id: &str) {
        self.unread.remove(id);
    }

    /// Do not send what waits. Returns how many that were.
    pub(super) fn drop_waiting(&mut self) -> usize {
        let waiting = std::mem::take(&mut self.waiting);
        waiting.iter().for_each(|message| self.told(&message.id));
        waiting.len()
    }

    /// How many messages the agent has not begun to answer.
    pub(super) fn unread(&self) -> usize {
        self.unread.len()
    }
}

/// The number after `last` of a message of the user's. OpenCode orders its
/// messages by their ids, which begin with the time they were made.
fn message_id(last: u64) -> u64 {
    let now = crate::session::prompt_cache::now_ms() as u64;
    (now << 12).max(last + 1)
}

/// The id of message `number`, as OpenCode's own clients spell it.
fn message_name(number: u64) -> String {
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!("msg_{:012x}{}", number & 0xffff_ffff_ffff, &random[..14])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(id: &str) -> Value {
        json!({ "id": id, "role": "user" })
    }

    #[test]
    fn a_message_is_sent_once_the_server_has_the_one_before() {
        let mut outbox = Outbox::default();
        let one = outbox.take_in("one".into());
        let two = outbox.take_in("two".into());
        assert!(one.id < two.id);
        assert_eq!(outbox.next(), Some(one.clone()));
        assert_eq!(outbox.next(), None);
        outbox.heard_of(&user("msg_other"));
        assert_eq!(outbox.next(), None);
        outbox.heard_of(&user(&one.id));
        assert_eq!(outbox.next(), Some(two.clone()));
        // It was refused.
        assert!(outbox.give_up(&two.id));
        assert!(!outbox.give_up(&two.id));
        assert!(outbox.waiting().is_empty());
    }

    #[test]
    fn a_message_is_unread_until_the_agent_answers_it_or_a_later_one() {
        let mut outbox = Outbox::default();
        let sent: Vec<_> = (0..3).map(|_| outbox.take_in("x".into()).id).collect();
        assert_eq!(outbox.unread(), 3);
        let answers = json!({ "id": "msg_zz", "role": "assistant", "parentID": sent[1] });
        outbox.heard_of(&answers);
        assert_eq!(outbox.unread(), 1);
        outbox.told(&sent[2]);
        assert_eq!(outbox.unread(), 0);
    }

    #[test]
    fn a_message_the_server_has_is_not_sent_again() {
        let mut outbox = Outbox::default();
        let (one, two) = (outbox.take_in("1".into()), outbox.take_in("2".into()));
        outbox.heard_all(&[json!({ "info": user(&one.id) })], true);
        assert_eq!(outbox.next(), Some(two));
        assert_eq!(outbox.unread(), 2);
    }
}
