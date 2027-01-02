//! How items nobody said get into a live chat beside what is said.
//!
//! Two kinds of them, and for both a place of their own here, so that whoever
//! writes them need not know the ways into a chat:
//!
//! - What follows from an item ([`Derive`]): the files a tool call changed,
//!   the links in a message. They are added with the item, in the same step, so
//!   the sequence stays right, both are saved or neither, and what is dropped
//!   of a replay takes them along.
//! - What the Hub knows ([`ConversationStore::put_beside`]): a board was
//!   published, a pull request attached.
//!
//! A message that is being streamed is one item only as long as nothing comes
//! between two pieces of it. So what the Hub puts there waits until it is
//! over, and its links are looked for then, as half an address is another one.
//! It is over with the next thing the agent says or does ([`is_next`]), or when
//! the agent rests ([`ConversationStore::message_over`]).
//!
//! An imported chat gains nothing here: it is as old as it is, and its files
//! are worked out when somebody asks.

use super::reactions::is_error;
use super::{goes_on, ConversationDelta, ConversationItem, ConversationStore, Linked, TailLog};

#[cfg(test)]
pub(super) mod tests;

/// What follows from an item that enters the chat `key` (a session's, or one
/// of its subagents'). Each gives the items complete with their time.
#[derive(Clone, Copy)]
pub(super) struct Derive {
    /// From a tool call and its result: once for each call, and of one that
    /// failed too.
    pub(super) of_result:
        fn(key: &str, call: &ConversationItem, result: &ConversationItem) -> Vec<ConversationItem>,
    /// From a whole message, of the user's or the agent's. An error is none.
    pub(super) of_message: fn(key: &str, message: &ConversationItem) -> Vec<ConversationItem>,
}

/// Nothing yet.
impl Default for Derive {
    fn default() -> Self {
        Self {
            of_result: |_, _, _| Vec::new(),
            of_message: |_, _| Vec::new(),
        }
    }
}

/// What a log knows of this.
#[derive(Default)]
pub(super) struct Beside {
    /// The log's last message or thought may go on.
    writing: bool,
    /// A driver tells again what the chat has: whether it ends in the middle of
    /// a message is known only after that.
    replaying: bool,
    /// What goes behind it then.
    waiting: Vec<ConversationItem>,
}

impl Beside {
    /// The end of the chat was taken back, and what waited was of it.
    pub(super) fn cut(&mut self) {
        self.writing = false;
        self.waiting.clear();
    }

    /// An agent begins, or goes on, to say what the chat has.
    pub(super) fn replays(&mut self) {
        self.replaying = true;
    }
}

/// The last item that is no linked one.
pub(super) fn last_said(items: &[ConversationItem]) -> Option<&ConversationItem> {
    items.iter().rev().find(|item| item.linked().is_none())
}

/// Whether more of `item` may come. An error is whole.
fn is_streamed(item: &ConversationItem) -> bool {
    match item {
        ConversationItem::AssistantText { text, error, .. } => error.is_none() && !is_error(text),
        ConversationItem::Reasoning { .. } => true,
        _ => false,
    }
}

/// Whether the agent says or does something else with `item` than the message
/// or thought `last`. Others can put something in the middle of one: a note, a
/// decision, the result of a call that ran beside it.
fn is_next(last: Option<&ConversationItem>, item: &ConversationItem) -> bool {
    match item {
        ConversationItem::ToolUse { .. } | ConversationItem::AssistantQuestions { .. } => true,
        _ => is_streamed(item) && !last.is_some_and(|last| goes_on(last, item)),
    }
}

/// The message or thought that `before` ends with, newest first, all of it.
fn message_in<'a>(before: impl Iterator<Item = &'a ConversationItem>) -> Option<ConversationItem> {
    let mut pieces: Vec<&ConversationItem> = Vec::new();
    for item in before {
        match pieces.last() {
            Some(piece) if goes_on(item, piece) => pieces.push(item),
            None if is_streamed(item) => pieces.push(item),
            _ if is_next(pieces.last().copied(), item) => break,
            _ => {}
        }
    }
    let mut pieces = pieces.into_iter().rev();
    let mut message = pieces.next()?.clone();
    pieces.for_each(|piece| {
        super::coalesce(&mut message, piece);
    });
    Some(message)
}

impl ConversationStore {
    /// Put `items` into the chat of `session_id`, where nobody said them: now,
    /// or once the message that is being written is over.
    pub fn put_beside(&self, session_id: &str, mut items: Vec<ConversationItem>) {
        for item in &mut items {
            let timestamp = item.linked_mut().map(|linked| &mut linked.timestamp);
            if let Some(timestamp @ None) = timestamp {
                *timestamp = super::decisions::now();
            }
        }
        let delta = {
            let mut log = self.logs.get_mut(session_id);
            let Some(log) = log.as_deref_mut().filter(|log| log.seq > 0) else {
                drop(log);
                return self.push(session_id, items);
            };
            log.beside.waiting.append(&mut items);
            match log.beside.writing || log.beside.replaying {
                true => None,
                false => self.let_in(session_id, log, Vec::new()),
            }
        };
        if let Some(delta) = delta {
            self.broadcast(delta);
        }
    }

    /// The agent of `session_id` rests: what it said last is a whole message.
    pub fn message_over(&self, session_id: &str) {
        if self.replays_what_is_saved(session_id) {
            if let Some(mut log) = self.logs.get_mut(session_id) {
                log.beside.writing = false;
            }
            return;
        }
        self.end_message(session_id, true);
    }

    /// The sessions with something that [waits](self).
    pub(super) fn waiting(&self) -> Vec<String> {
        let waits = |log: &TailLog| !log.beside.waiting.is_empty() && !log.beside.replaying;
        let logs = self.logs.iter().filter(|log| waits(log));
        logs.map(|log| log.key().clone()).collect()
    }

    /// Put in what waits, whatever is being written. `is_whole`: that is over.
    pub(super) fn end_message(&self, session_id: &str, is_whole: bool) {
        let delta = {
            let Some(mut log) = self.logs.get_mut(session_id) else {
                return;
            };
            let mut links = Vec::new();
            if log.beside.writing && is_whole {
                links = self.of_last_message(session_id, &log, &[]);
            }
            log.beside.writing = false;
            log.beside.replaying = false;
            self.let_in(session_id, &mut log, links)
        };
        if let Some(delta) = delta {
            self.broadcast(delta);
        }
    }

    /// Put `items` and what waits at the end of `log`.
    fn let_in(
        &self,
        session_id: &str,
        log: &mut TailLog,
        mut items: Vec<ConversationItem>,
    ) -> Option<ConversationDelta> {
        items.append(&mut log.beside.waiting);
        if items.is_empty() {
            return None;
        }
        let reset = log.seq == 0;
        let first_of = log.seq + 1;
        log.seq += items.len() as u64;
        log.extend_bounded(items.iter().cloned(), first_of);
        self.save_soon(session_id, log, Some(&items));
        Some(ConversationDelta {
            session_id: session_id.to_owned(),
            seq: log.seq,
            epoch: log.epoch.0,
            reset,
            items,
            reactions: None,
        })
    }

    /// A driver took in `items` again, which the chat has: they say whether it
    /// is in the middle of a message.
    pub(super) fn heard_again(&self, session_id: &str, items: &[ConversationItem]) {
        if let Some(mut log) = self.logs.get_mut(session_id) {
            for item in items {
                log.beside.writing =
                    is_streamed(item) || (log.beside.writing && !is_next(None, item));
            }
        }
    }

    /// The chat of `session_id` has all its driver told again.
    pub(super) fn all_heard_again(&self, session_id: &str) {
        let writing = self.logs.get_mut(session_id).is_none_or(|mut log| {
            log.beside.replaying = false;
            log.beside.writing
        });
        if !writing {
            self.end_message(session_id, false);
        }
    }

    /// `items` are about to enter the live `log`: add what follows from them,
    /// and what waited for the message that ends with them.
    pub(super) fn add_beside(
        &self,
        session_id: &str,
        log: &mut TailLog,
        items: &mut Vec<ConversationItem>,
    ) {
        // So it is for nearly every piece of a message.
        if let [item] = &items[..] {
            let more = log.items.last().is_some_and(|last| goes_on(last, item));
            if log.beside.writing && more {
                return;
            }
        }
        // Something new: the replay is over, whatever the driver says.
        log.beside.replaying = false;
        let mut all = Vec::with_capacity(items.len());
        for item in items.drain(..) {
            let last = {
                let before = all.iter().rev().chain(log.items.iter().rev());
                let mut before = before.take_while(|_| log.beside.writing);
                before.find(|item| is_streamed(item))
            };
            if log.beside.writing && is_next(last, &item) {
                let mut links = self.of_last_message(session_id, log, &all);
                all.append(&mut links);
                log.beside.writing = false;
            }
            if !log.beside.writing {
                all.append(&mut log.beside.waiting);
            }
            log.beside.writing |= is_streamed(&item);
            let mut follows = Vec::new();
            if !is_streamed(&item) {
                let before = all.iter().rev().chain(log.items.iter().rev());
                follows = self.derived(session_id, &item, before);
            }
            all.push(item);
            all.append(&mut follows);
        }
        *items = all;
    }

    /// What follows from the message that `log` and `new` behind it end with.
    fn of_last_message(
        &self,
        session_id: &str,
        log: &TailLog,
        new: &[ConversationItem],
    ) -> Vec<ConversationItem> {
        let before = new.iter().rev().chain(log.items.iter().rev());
        let message = message_in(before);
        message.map_or_else(Vec::new, |message| {
            self.derived(session_id, &message, [].iter())
        })
    }

    /// What follows from `item`, a whole one, with what is `before` it, newest
    /// first.
    fn derived<'a>(
        &self,
        key: &str,
        item: &ConversationItem,
        before: impl Iterator<Item = &'a ConversationItem>,
    ) -> Vec<ConversationItem> {
        match item {
            ConversationItem::AssistantText { .. } if !is_streamed(item) => Vec::new(),
            ConversationItem::UserMessage { .. } | ConversationItem::AssistantText { .. } => {
                (self.derive.of_message)(key, item)
            }
            ConversationItem::ToolResult { tool_use_id, .. } => {
                for earlier in before {
                    match earlier {
                        ConversationItem::ToolUse { id, .. } if id == tool_use_id => {
                            return (self.derive.of_result)(key, earlier, item);
                        }
                        // It was answered before.
                        ConversationItem::ToolResult {
                            tool_use_id: other, ..
                        } if other == tool_use_id => break,
                        _ => {}
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// `items` of the chat `key`, whole ones that go behind `before`, each with
    /// what follows from it.
    pub(super) fn with_derived(
        &self,
        key: &str,
        before: &[ConversationItem],
        items: Vec<ConversationItem>,
    ) -> Vec<ConversationItem> {
        let mut all: Vec<ConversationItem> = Vec::with_capacity(items.len());
        for item in items {
            let mut follows = self.derived(key, &item, all.iter().rev().chain(before.iter().rev()));
            all.push(item);
            all.append(&mut follows);
        }
        all
    }

    /// The same where only some are new: `were` has 0 for those, and gets one
    /// for everything that is added. They go behind both parts of `before`.
    /// `had`: all that the chat has there.
    pub(super) fn derive_new(
        &self,
        key: &str,
        before: [&[ConversationItem]; 2],
        (items, were): (&mut Vec<ConversationItem>, &mut Vec<u64>),
        had: &[ConversationItem],
    ) {
        if self.is_importing(key) || !were.contains(&0) {
            return;
        }
        // A result that the file tells otherwise, or a message it has whole,
        // is there instead of the one that was heard, whose links stay.
        let known: Vec<_> = had.iter().filter_map(ConversationItem::linked).collect();
        let is_known = |new: &ConversationItem| {
            let new = new.linked();
            new.is_some_and(|new| {
                let same = |had: &&Linked| match &new.by.tool_use_id {
                    Some(call) => had.by.tool_use_id.as_ref() == Some(call),
                    None => had.via == new.via && had.id == new.id,
                };
                known.iter().any(same)
            })
        };
        let (mut all, mut all_were) = (Vec::with_capacity(items.len()), Vec::new());
        for (item, was) in items.drain(..).zip(were.drain(..)) {
            let mut follows = Vec::new();
            if was == 0 {
                let before = before.iter().rev().flat_map(|part| part.iter().rev());
                follows = self.derived(key, &item, all.iter().rev().chain(before));
                follows.retain(|item| !is_known(item));
            }
            all.push(item);
            all_were.push(was);
            all_were.resize(all_were.len() + follows.len(), 0);
            all.append(&mut follows);
        }
        (*items, *were) = (all, all_were);
    }
}
