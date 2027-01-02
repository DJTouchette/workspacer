//! Reactions on chat messages, and the message ids they hang on.
//!
//! A reaction is a mark on one message: who left it (the user or the agent)
//! and which emoji. It is not an item of the log. It changes and goes away
//! again, it can land on a message far up the conversation, and it must not
//! split a reply that is still being written, so it travels beside the items:
//! the whole (bounded) list, named by a version, on a conversation read and on
//! a [`ConversationDelta`]. The store (`Db::set_reaction`) keeps each one.
//!
//! It names its message by `message_id`: the provider's own id where there is
//! one, so it means the same message in the live log and in a transcript read
//! later. Where there is none (an older Codex, a message steered into a running
//! Claude turn), or the reaction is from before chats were saved, the message
//! has another name; the reaction then finds it by its text and time, and is
//! kept under that ([`ConversationStore::settle_reactions`]).

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use workspacer_kernel::reactions::is_reaction;

use super::decisions::time_of;
use super::{ConversationDelta, ConversationItem, ConversationStore};

/// The most a session keeps; the oldest go first.
pub const MAX_REACTIONS: usize = 200;
/// How much of a message a reaction remembers it by.
const MAX_TEXT: usize = 400;
/// A shorter text only stands for a message that is exactly it.
const MIN_PREFIX: usize = 24;
/// How far a message's time may differ between the live log and the
/// transcript (a long reply is stamped at its start in one, its end in the
/// other).
const SAME_MESSAGE_SECS: i64 = 30 * 60;
const PART_STARTS_LATER: time::Duration = time::Duration::minutes(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reactor {
    User,
    Agent,
}

impl Reactor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }
}

/// One reaction as it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub message_id: String,
    pub by: Reactor,
    pub emoji: String,
    /// When it was left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The start of the message, and its time: how it is found again when a
    /// replay names it differently.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_at: Option<String>,
}

/// One reaction as clients read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WireReaction {
    pub message_id: String,
    pub by: Reactor,
    pub emoji: String,
}

/// Every reaction of a session. `version` names exactly this list, so a
/// client that holds it need not be sent it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReactionList {
    pub version: String,
    pub items: Vec<WireReaction>,
}

impl ReactionList {
    fn of(kept: &[Reaction]) -> Self {
        let items: Vec<_> = kept
            .iter()
            .map(|r| WireReaction {
                message_id: r.message_id.clone(),
                by: r.by,
                emoji: r.emoji.clone(),
            })
            .collect();
        let version = if items.is_empty() {
            String::new()
        } else {
            digest(
                items
                    .iter()
                    .map(|r| (&r.message_id, r.by.as_str(), &r.emoji))
                    .collect::<Vec<_>>(),
            )
        };
        Self { version, items }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// A short stable name for `what`. Not a secret and not a checksum.
fn digest(what: impl Hash) -> String {
    // `new` has fixed keys: the same name across restarts, unlike a
    // `RandomState`'s.
    let mut hasher = std::hash::DefaultHasher::new();
    what.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The start of `text` as a reaction remembers a message by.
fn opening(text: &str) -> String {
    text.trim().chars().take(MAX_TEXT).collect()
}

pub(super) const ERROR: &str = "⚠️ Error";
const ONE_MORE_ERROR: &str = "\n⚠️ Error";

/// Whether `text` was said by the driver, not the agent: an error it put in
/// the conversation. Nothing to react to.
pub(super) fn is_error(text: &str) -> bool {
    text.starts_with(ERROR)
}

/// What `item` says, if it is such an error. Of two in a row one item was made
/// before they had `error`: what each says.
pub(super) fn errors_in(item: &ConversationItem) -> impl Iterator<Item = &str> {
    let (text, at_most) = match item {
        ConversationItem::AssistantText { text, error, .. } => (
            text.strip_prefix(ERROR),
            if error.is_some() { 1 } else { usize::MAX },
        ),
        _ => (None, 0),
    };
    text.into_iter()
        .flat_map(move |text| text.splitn(at_most, ONE_MORE_ERROR))
}

/// A message something can react to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: String,
    /// Who wrote it.
    pub author: Reactor,
    pub text: String,
    pub at: Option<String>,
}

impl ConversationItem {
    /// The id reactions name this message by; `None` for anything that is
    /// not a plain message (a card, a question, a notice).
    pub fn message_id(&self) -> Option<&str> {
        match self {
            Self::UserMessage { message_id, .. } | Self::AssistantText { message_id, .. } => {
                message_id.as_deref()
            }
            _ => None,
        }
    }

    pub fn message(&self) -> Option<Message> {
        let (author, text, at) = match self {
            Self::UserMessage {
                text, timestamp, ..
            } => (Reactor::User, text, timestamp),
            Self::AssistantText {
                text, timestamp, ..
            } => (Reactor::Agent, text, timestamp),
            _ => return None,
        };
        Some(Message {
            id: self.message_id()?.to_owned(),
            author,
            text: text.clone(),
            at: at.clone(),
        })
    }

    /// Give a message without an id one: a user message its uuid or receipt
    /// uuid, anything else what `mint` makes of its text and time.
    pub(super) fn name_message(&mut self, mint: impl FnOnce(&str, Option<&str>) -> String) {
        match self {
            Self::UserMessage {
                text,
                uuid,
                receipt_uuid,
                message_id: id @ None,
                timestamp,
            } => {
                *id = Some(
                    uuid.clone()
                        .or_else(|| receipt_uuid.clone())
                        .unwrap_or_else(|| mint(text, timestamp.as_deref())),
                );
            }
            Self::AssistantText {
                text,
                message_id,
                timestamp,
                error,
            } => {
                if error.is_some() || is_error(text) {
                    *message_id = None;
                } else if message_id.is_none() {
                    *message_id = Some(mint(text, timestamp.as_deref()));
                }
            }
            _ => {}
        }
    }
}

/// Name every message of a replay, the same way each time it is read.
pub(super) fn name_replayed(items: &mut [ConversationItem]) {
    for item in items {
        item.name_message(|text, at| format!("r-{}", digest((text, at))));
    }
}

/// Name the messages entering a live log. `current`: the message the provider
/// says it is writing. `tail`: the log's last item, which text without an id
/// of its own continues.
pub(super) fn name_live(
    items: &mut [ConversationItem],
    current: Option<&str>,
    tail: Option<&ConversationItem>,
    log: (u64, u64),
) {
    let id_of = |item: &ConversationItem| match item {
        ConversationItem::AssistantText { message_id, .. } => message_id.clone(),
        _ => None,
    };
    let mut before = tail.and_then(id_of);
    for (ix, item) in items.iter_mut().enumerate() {
        if let ConversationItem::AssistantText {
            text,
            message_id: id @ None,
            error: None,
            ..
        } = item
        {
            if !is_error(text) {
                *id = current.map(str::to_owned).or(before);
            }
        }
        item.name_message(|_, _| format!("l-{}", digest((log, ix))));
        before = id_of(item);
    }
}

fn parse(at: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(at?, &time::format_description::well_known::Rfc3339).ok()
}

impl Reaction {
    /// When the message was written, as nearly as is known.
    fn about(&self) -> Option<OffsetDateTime> {
        parse(self.message_at.as_deref()).or_else(|| parse(self.timestamp.as_deref()))
    }

    /// Whether `text` is the message this was left on, under another id.
    fn same_text(&self, text: &str) -> bool {
        let there = opening(text);
        there == self.text
            || (there.len() >= MIN_PREFIX && self.text.starts_with(&there))
            || (self.text.len() >= MIN_PREFIX && there.starts_with(&self.text))
    }

    /// The message this belongs to among `items`, none of which has its id:
    /// the nearest in time that says the same.
    fn found_in(&self, items: &[ConversationItem]) -> Option<String> {
        if self.text.is_empty() {
            return None;
        }
        let about = self.about()?;
        // Only a part was read, and it starts later: the message is in what
        // was not, and one here that says the same is another.
        if items.iter().find_map(time_of)? > about + PART_STARTS_LATER {
            return None;
        }
        items
            .iter()
            .filter(|item| match item {
                ConversationItem::UserMessage { text, .. } => {
                    self.by == Reactor::Agent && self.same_text(text)
                }
                ConversationItem::AssistantText { text, .. } => {
                    self.by == Reactor::User && self.same_text(text)
                }
                _ => false,
            })
            .filter_map(|item| {
                let away = (time_of(item)? - about).whole_seconds().abs();
                (away <= SAME_MESSAGE_SECS).then_some((away, item.message_id()?))
            })
            .min_by_key(|(away, _)| *away)
            .map(|(_, id)| id.to_owned())
    }
}

/// Why a reaction was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not one of [`workspacer_kernel::reactions::REACTIONS`].
    Emoji,
    /// The reactor's own message.
    OwnMessage,
}

/// What a reaction changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reacted {
    /// `None` when there was nothing to change.
    pub changed: bool,
    pub previous: Option<String>,
    /// Reactions that went because the session keeps only the newest.
    pub dropped: Vec<Reaction>,
    pub now: Option<Reaction>,
}

impl ConversationStore {
    /// The provider began (or is writing) the message `id`: the text that
    /// follows belongs to it.
    pub fn begin_message(&self, session_id: &str, id: &str) {
        self.writing.insert(session_id.to_owned(), id.to_owned());
    }

    /// Everything kept, read from the store as the engine starts.
    pub fn restore_reactions(&self, kept: Vec<(String, Vec<Reaction>)>) {
        for (session, list) in kept {
            self.reactions.insert(session, list);
        }
    }

    /// The session's reactions, oldest first.
    pub fn reactions(&self, session_id: &str) -> ReactionList {
        match self.reactions.get(session_id) {
            Some(kept) => ReactionList::of(&kept),
            None => ReactionList::of(&[]),
        }
    }

    pub fn forget_reactions(&self, session_id: &str) {
        self.reactions.remove(session_id);
    }

    /// The reaction `by` left on `message_id`.
    pub fn reaction(&self, session_id: &str, message_id: &str, by: Reactor) -> Option<Reaction> {
        self.reactions
            .get(session_id)?
            .iter()
            .find(|r| r.by == by && r.message_id == message_id)
            .cloned()
    }

    /// Leave `emoji` on `message`, in place of the one `by` left there
    /// before; `None` takes it back. Told to every client when it changed
    /// anything.
    pub fn react(
        &self,
        session_id: &str,
        message: &Message,
        by: Reactor,
        emoji: Option<&str>,
    ) -> Result<Reacted, Refused> {
        if emoji.is_some_and(|emoji| !is_reaction(emoji)) {
            return Err(Refused::Emoji);
        }
        if message.author == by {
            return Err(Refused::OwnMessage);
        }
        let mut kept = self.reactions.entry(session_id.to_owned()).or_default();
        let at = kept
            .iter()
            .position(|r| r.by == by && r.message_id == message.id);
        let previous = at.map(|at| kept[at].emoji.clone());
        if previous.as_deref() == emoji {
            return Ok(Reacted {
                changed: false,
                previous,
                dropped: Vec::new(),
                now: at.map(|at| kept[at].clone()),
            });
        }
        if let Some(at) = at {
            kept.remove(at);
        }
        let now = emoji.map(|emoji| Reaction {
            message_id: message.id.clone(),
            by,
            emoji: emoji.to_owned(),
            timestamp: super::decisions::now(),
            text: opening(&message.text),
            message_at: message.at.clone(),
        });
        kept.extend(now.clone());
        let over = kept.len().saturating_sub(MAX_REACTIONS);
        let dropped = kept.drain(..over).collect();
        self.tell(session_id, &kept);
        Ok(Reacted {
            changed: true,
            previous,
            dropped,
            now,
        })
    }

    /// Broadcast the session's list. Called with it still locked, so two
    /// changes arrive in the order they were made.
    fn tell(&self, session_id: &str, kept: &[Reaction]) {
        let (seq, epoch) = self.position(session_id).unwrap_or_default();
        let _ = self.tx.send(ConversationDelta {
            session_id: session_id.to_owned(),
            seq,
            epoch,
            reset: false,
            items: Vec::new(),
            reactions: Some(ReactionList::of(kept)),
        });
    }

    /// Put reactions whose message `items` names differently on that message.
    /// Returns each one that moved, with the id it had.
    pub fn settle_reactions(
        &self,
        session_id: &str,
        items: &[ConversationItem],
    ) -> Vec<(String, Reaction)> {
        let Some(mut kept) = self.reactions.get_mut(session_id) else {
            return Vec::new();
        };
        let ids: std::collections::HashSet<_> = items
            .iter()
            .filter_map(ConversationItem::message_id)
            .collect();
        let mut moved = Vec::new();
        for at in 0..kept.len() {
            if ids.contains(kept[at].message_id.as_str()) {
                continue;
            }
            let Some(id) = kept[at].found_in(items) else {
                continue;
            };
            if kept
                .iter()
                .any(|r| r.by == kept[at].by && r.message_id == id)
            {
                continue;
            }
            let was = std::mem::replace(&mut kept[at].message_id, id);
            moved.push((was, kept[at].clone()));
        }
        if !moved.is_empty() {
            self.tell(session_id, &kept);
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str, id: Option<&str>, at: Option<&str>) -> ConversationItem {
        ConversationItem::AssistantText {
            text: text.into(),
            message_id: id.map(str::to_owned),
            timestamp: at.map(str::to_owned),
            error: None,
        }
    }

    fn user(text: &str, uuid: Option<&str>, receipt: Option<&str>) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: uuid.map(str::to_owned),
            receipt_uuid: receipt.map(str::to_owned),
            message_id: None,
            timestamp: Some("2026-12-24T10:00:00Z".into()),
        }
    }

    fn named(conv: &ConversationStore) -> Vec<(String, Option<String>)> {
        conv.snapshot("s")
            .unwrap()
            .1
            .iter()
            .filter_map(|item| match item {
                ConversationItem::UserMessage { text, .. }
                | ConversationItem::AssistantText { text, .. } => {
                    Some((text.clone(), item.message_id().map(str::to_owned)))
                }
                _ => None,
            })
            .collect()
    }

    fn message(conv: &ConversationStore, ix: usize) -> Message {
        conv.snapshot("s").unwrap().1[ix].message().unwrap()
    }

    #[test]
    fn a_reply_keeps_the_providers_id_and_each_message_its_own() {
        let conv = ConversationStore::new();
        conv.push("s", vec![user("hi", Some("u1"), None)]);
        conv.begin_message("s", "msg_1");
        conv.push("s", vec![text("Hel", None, None)]);
        conv.push("s", vec![text("lo", None, None)]);
        conv.begin_message("s", "msg_2");
        conv.push("s", vec![text("Next", None, None)]);
        conv.push("s", vec![text("⚠️ Error: gone\n", None, None)]);
        conv.push("s", vec![user("steered", None, Some("r1"))]);
        assert_eq!(
            named(&conv),
            [
                ("hi".into(), Some("u1".into())),
                ("Hello".into(), Some("msg_1".into())),
                ("Next".into(), Some("msg_2".into())),
                ("⚠️ Error: gone\n".into(), None),
                ("steered".into(), Some("r1".into())),
            ]
        );
    }

    #[test]
    fn a_provider_without_ids_gets_one_per_message() {
        let conv = ConversationStore::new();
        for part in ["One ", "reply"] {
            conv.push("s", vec![text(part, None, None)]);
        }
        conv.push("s", vec![user("and", None, None)]);
        conv.push("s", vec![text("Another", None, None)]);
        let got = named(&conv);
        let ids: std::collections::HashSet<_> =
            got.iter().map(|(_, id)| id.clone().unwrap()).collect();
        assert_eq!(got[0].0, "One reply");
        assert_eq!(ids.len(), 3);
        // A replay is named the same way each time it is read.
        let mut once = vec![text("Another", None, Some("2026-12-24T10:00:00Z"))];
        let mut twice = once.clone();
        name_replayed(&mut once);
        name_replayed(&mut twice);
        assert_eq!(once[0].message_id(), twice[0].message_id());
    }

    #[test]
    fn a_reaction_is_told_to_clients_without_moving_the_log() {
        let conv = ConversationStore::new();
        conv.push("s", vec![user("thanks", Some("u1"), None)]);
        conv.push("s", vec![text("Done", Some("m1"), None)]);
        let mut deltas = conv.subscribe();
        let reply = message(&conv, 1);
        let react = |emoji| conv.react("s", &reply, Reactor::User, emoji).unwrap();
        assert!(react(Some("👍")).changed);
        let first = deltas.try_recv().unwrap();
        assert_eq!(
            (first.seq, first.items.len(), first.reset),
            (2, 0, false),
            "no item, so no sequence"
        );
        assert_eq!(first.epoch, conv.position("s").unwrap().1);
        let told = first.reactions.unwrap();
        assert_eq!(told, conv.reactions("s"));
        // The same again changes nothing and says nothing.
        assert!(!react(Some("👍")).changed);
        assert!(deltas.try_recv().is_err());
        // Changed, not added.
        assert_eq!(react(Some("🎉")).previous.as_deref(), Some("👍"));
        let list = conv.reactions("s");
        assert_eq!(list.items.len(), 1);
        assert_ne!(list.version, told.version);
        // And taken back.
        assert_eq!(react(None).previous.as_deref(), Some("🎉"));
        assert_eq!(conv.reactions("s"), ReactionList::of(&[]));
        assert!(!react(None).changed);
        // Both sides of the same chat react, each on the other's message.
        let mine = message(&conv, 0);
        assert!(
            conv.react("s", &mine, Reactor::Agent, Some("👍"))
                .unwrap()
                .changed
        );
        assert_eq!(
            conv.react("s", &mine, Reactor::User, Some("👍")),
            Err(Refused::OwnMessage)
        );
        assert_eq!(
            conv.react("s", &reply, Reactor::User, Some("🚀")),
            Err(Refused::Emoji)
        );
    }

    #[test]
    fn only_messages_can_be_reacted_to() {
        let conv = ConversationStore::new();
        conv.push(
            "s",
            vec![
                ConversationItem::ToolUse {
                    id: "t1".into(),
                    name: "Bash".into(),
                    input: serde_json::json!({}),
                    timestamp: None,
                },
                ConversationItem::AssistantQuestions {
                    text: "Which?".into(),
                    questions: vec![],
                    is_async: true,
                    item_id: Some("q1".into()),
                    timestamp: None,
                },
                ConversationItem::AssistantNotice {
                    text: "Notice".into(),
                    notice: true,
                    timestamp: None,
                },
            ],
        );
        let items = conv.snapshot("s").unwrap().1;
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|item| item.message().is_none()));
    }

    #[test]
    fn a_replay_that_names_messages_otherwise_keeps_their_reactions() {
        let conv = ConversationStore::new();
        let at = |minute: u32| format!("2026-12-24T10:{minute:02}:00Z");
        let live = Message {
            id: "l-1".into(),
            author: Reactor::Agent,
            text: "Done.".into(),
            at: Some(at(10)),
        };
        conv.react("s", &live, Reactor::User, Some("👍")).unwrap();
        let steered = Message {
            id: "receipt".into(),
            author: Reactor::User,
            text: "thanks".into(),
            at: Some(at(12)),
        };
        conv.react("s", &steered, Reactor::Agent, Some("👍"))
            .unwrap();
        let said = |text_: &str, id: &str, minute| text(text_, Some(id), Some(&at(minute)));
        let mut thanks = user("thanks", Some("u9"), None);
        if let ConversationItem::UserMessage { timestamp, .. } = &mut thanks {
            *timestamp = Some(at(11));
        }
        thanks.name_message(|_, _| unreachable!());
        let items = [
            said("Done.", "r-early", 1),
            said("Done.", "r-right", 11),
            said("Done. More.", "r-other", 11),
            thanks,
        ];
        let moved = conv.settle_reactions("s", &items);
        assert_eq!(moved.len(), 2);
        let ids = conv.reactions("s").items.into_iter().map(|r| r.message_id);
        assert_eq!(ids.collect::<Vec<_>>(), ["r-right", "u9"]);
        assert!(conv.settle_reactions("s", &items).is_empty(), "settled");
        // A page that starts after the message holds another that says the
        // same: the reaction stays where it is.
        let later = [said("Done.", "r-later", 30)];
        assert!(conv.settle_reactions("s", &later).is_empty());
    }

    #[test]
    fn only_the_newest_are_kept() {
        let conv = ConversationStore::new();
        let react = |n: usize| {
            let message = Message {
                id: format!("m{n}"),
                author: Reactor::Agent,
                text: format!("reply {n}"),
                at: None,
            };
            conv.react("s", &message, Reactor::User, Some("👍"))
                .unwrap()
        };
        for n in 0..MAX_REACTIONS {
            assert!(react(n).dropped.is_empty());
        }
        assert_eq!(react(MAX_REACTIONS).dropped[0].message_id, "m0");
        assert_eq!(conv.reactions("s").items.len(), MAX_REACTIONS);
    }
}
