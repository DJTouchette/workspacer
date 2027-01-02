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
//! Each thing is linked once in a chat (`links.rs`).
//!
//! An imported chat gains nothing here: it is as old as it is, and its files
//! are worked out when somebody asks.

use super::reactions::is_error;
use super::{
    changed_files, goes_on, links, ConversationDelta, ConversationItem, ConversationStore, TailLog,
};
use crate::session::{SessionMode, SessionStore};
use crate::store::chats::owner;
use serde::Deserialize;
use std::time::{Duration, Instant};

/// An agent that is said to rest may still be writing for this long after its
/// last word: some drivers say what it does only after that.
const QUIET: Duration = Duration::from_secs(3);

#[cfg(test)]
pub(super) mod tests;

/// What follows from an item that enters a chat, a session's or one of its
/// subagents'. Each gives the items complete with their time.
#[derive(Clone, Copy)]
pub(super) struct Derive {
    /// From a tool call and its result: once for each call, and of one that
    /// failed too. `cwd`: the session's folder, where it is known.
    pub(super) of_result: fn(
        cwd: Option<&str>,
        call: &ConversationItem,
        result: &ConversationItem,
    ) -> Vec<ConversationItem>,
    /// From a whole message, of the user's or the agent's, or a command typed. An error is none.
    pub(super) of_message: fn(key: &str, message: &ConversationItem) -> Vec<ConversationItem>,
}

impl Default for Derive {
    fn default() -> Self {
        Self {
            of_result: |cwd, call, result| {
                let mut all = changed_files::of_result(cwd, call, result);
                all.append(&mut links::of_result(call, result));
                all
            },
            of_message: links::of_message,
        }
    }
}

/// What a log knows of this.
#[derive(Default)]
pub(super) struct Beside {
    /// The log's last message or thought may go on.
    pub(super) writing: bool,
    /// A driver tells again what the chat has: whether it ends in the middle of
    /// a message is known only after that.
    replaying: bool,
    /// Up to where the log was when it was looked at last, and since when.
    quiet: Option<(u64, Instant)>,
    /// What goes behind it then.
    pub(super) waiting: Vec<ConversationItem>,
}

impl Beside {
    /// The end of the chat was taken back, and what waited was of it.
    pub(super) fn cut(&mut self) {
        self.writing = false;
        self.waiting.clear();
    }

    /// What waits, as it is saved.
    pub(super) fn to_save(&self) -> Vec<serde_json::Value> {
        let waiting = self.waiting.iter();
        waiting
            .filter_map(|item| serde_json::to_value(item).ok())
            .collect()
    }

    /// The engine before had `saved` wait, and was killed.
    pub(super) fn waits_again(&mut self, saved: &[serde_json::Value]) {
        let items = saved
            .iter()
            .filter_map(|item| ConversationItem::deserialize(item).ok());
        self.waiting.splice(0..0, items);
    }

    /// An agent begins, or goes on, to say what the chat has.
    pub(super) fn replays(&mut self, chat: &[ConversationItem]) {
        self.replaying = true;
        // One that says nothing twice may have ended its message unheard.
        self.writing = last_said(chat).is_some_and(is_streamed);
    }
}

/// The last item that is no linked one.
pub(super) fn last_said(items: &[ConversationItem]) -> Option<&ConversationItem> {
    items.iter().rev().find(|item| item.linked().is_none())
}

/// Whether more of `item` may come. An error is whole.
pub(super) fn is_streamed(item: &ConversationItem) -> bool {
    match item {
        ConversationItem::AssistantText { text, error, .. } => error.is_none() && !is_error(text),
        ConversationItem::Reasoning { .. } => true,
        _ => false,
    }
}

/// Whether the agent says or does something else with `item` than the message
/// or thought `last`. Others can put something in the middle of one: a note, a
/// decision, the result of a call that ran beside it.
pub(super) fn is_next(last: Option<&ConversationItem>, item: &ConversationItem) -> bool {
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

/// Whether `item` was said, by whomever.
fn is_spoken(item: &ConversationItem) -> bool {
    is_streamed(item) || matches!(item, ConversationItem::UserMessage { .. })
}

/// Whether what follows from a message is not among `items`, those around it:
/// a message may be looked at again.
fn no_link_in<'a>(
    items: impl Iterator<Item = &'a ConversationItem>,
) -> impl FnMut(&ConversationItem) -> bool {
    let links = items.filter_map(ConversationItem::linked);
    let links: Vec<_> = links
        .map(|linked| (linked.via, linked.id.clone()))
        .collect();
    move |new| {
        new.linked().is_none_or(|new| {
            !links
                .iter()
                .any(|(via, id)| (*via, id) == (new.via, &new.id))
        })
    }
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
            // Nobody ends a message of a session that is over.
            let ended = log.saved.as_ref().is_some_and(|saved| saved.ended);
            if !ended && (log.beside.writing || log.beside.replaying) {
                self.save_soon(session_id, log, None);
                None
            } else {
                self.let_in(session_id, log, Vec::new())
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

    /// The logs that are as `is` says.
    pub(super) fn unfinished(&self, is: impl Fn(&Beside) -> bool) -> Vec<String> {
        let logs = self.logs.iter().filter(|log| is(&log.beside));
        logs.map(|log| log.key().clone()).collect()
    }

    /// End the messages whose agent rests, though its driver did not say so.
    /// The state of a session says nothing of its subagents until it is over.
    pub(super) fn end_what_rests(&self, sessions: &SessionStore) {
        let may_rest =
            |beside: &Beside| !beside.replaying && (beside.writing || !beside.waiting.is_empty());
        for key in self.unfinished(may_rest) {
            let (session_id, subagent) = owner(&key);
            let rests = match sessions.get(session_id).map(|state| state.mode) {
                None | Some(SessionMode::Stopped) => true,
                Some(SessionMode::Input) => subagent.is_empty() && self.is_quiet(&key, QUIET),
                Some(_) => false,
            };
            if rests {
                self.end_message(&key, true);
            }
        }
    }

    /// Whether nothing came into the log `key` `during` the time up to now, as
    /// far as it was asked before.
    fn is_quiet(&self, key: &str, during: Duration) -> bool {
        self.logs.get_mut(key).is_some_and(|mut log| {
            let now = (log.seq, Instant::now());
            let quiet = log.beside.quiet.filter(|(seq, _)| *seq == log.seq);
            log.beside.quiet = quiet.or(Some(now));
            quiet.is_some_and(|(_, since)| since.elapsed() >= during)
        })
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
    pub(super) fn let_in(
        &self,
        session_id: &str,
        log: &mut TailLog,
        mut items: Vec<ConversationItem>,
    ) -> Option<ConversationDelta> {
        items.append(&mut log.beside.waiting);
        self.keep_news(session_id, log, &mut items);
        if items.is_empty() {
            return None;
        }
        let reset = log.seq == 0;
        let numbers = log.number(items.len());
        log.extend_bounded(items.iter().cloned(), &numbers);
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
        self.keep_news(session_id, log, &mut all);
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
        let Some(message) = message_in(before.clone()) else {
            return Vec::new();
        };
        let mut links = self.derived(session_id, &message, [].iter());
        let behind = before.take_while(|item| !is_streamed(item));
        links.retain(no_link_in(behind));
        links
    }

    /// The folder that the session of the chat `key` runs in.
    fn folder(&self, key: &str) -> Option<String> {
        self.folders.get(owner(key).0).map(|cwd| cwd.clone())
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
            ConversationItem::UserMessage { .. }
            | ConversationItem::SlashCommand { .. }
            | ConversationItem::AssistantText { .. } => (self.derive.of_message)(key, item),
            ConversationItem::ToolResult { tool_use_id, .. } => {
                for earlier in before {
                    match earlier {
                        ConversationItem::ToolUse { id, .. } if id == tool_use_id => {
                            let cwd = self.folder(key);
                            return (self.derive.of_result)(cwd.as_deref(), earlier, item);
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

    /// The same for `items` that are about to enter the live `log` from a file,
    /// and what the message before them lacks, which is over then.
    pub(super) fn add_whole(
        &self,
        key: &str,
        log: &mut TailLog,
        mut items: Vec<ConversationItem>,
    ) -> Vec<ConversationItem> {
        let mut first = Vec::new();
        let goes_on = match (log.items.last(), items.first()) {
            (Some(last), Some(item)) => goes_on(last, item),
            _ => false,
        };
        if goes_on {
            first.push(items.remove(0));
        }
        if goes_on || log.beside.writing {
            let mut links = self.of_last_message(key, log, &first);
            first.append(&mut links);
        }
        log.beside.writing = false;
        first.append(&mut log.beside.waiting);
        first.append(&mut self.with_derived(key, &log.items, items));
        self.keep_news(key, log, &mut first);
        first
    }

    /// The same where only some of `items` are new: `were` has 0 for those, and
    /// gets one for everything that is added. What of it the chat has already
    /// stays as it is: a result the file tells otherwise, or a message it has
    /// whole, is there instead of the one that was heard, whose links are kept.
    /// `from`: the chat's items from this id on are in `items` then, or gone.
    /// `writing`: the id of the message that was being written, whose links are
    /// owed if something comes behind it now.
    /// Gives the number of items that the first `ends` are then.
    pub(super) fn derive_new(
        &self,
        key: &str,
        before: &[ConversationItem],
        (items, were): (&mut Vec<ConversationItem>, &mut Vec<u64>),
        from: Option<u64>,
        mut ends: usize,
        writing: Option<u64>,
    ) -> usize {
        if self.is_importing(key) || items.is_empty() {
            return ends;
        }
        let (mut all, mut all_were) = (Vec::with_capacity(items.len()), Vec::new());
        // What is put behind the message that was being written says it is over.
        let is_before = writing.is_some_and(|id| !were.contains(&id));
        let mut messages = before.iter().rev().filter(|item| is_streamed(item));
        let last = messages.next().filter(|_| is_before);
        if last.is_some() && items.iter().any(|item| is_next(last, item)) {
            if let Some(message) = message_in(before.iter().rev()) {
                let mut links = self.derived(key, &message, [].iter());
                let behind = before.iter().rev().take_while(|item| !is_streamed(item));
                links.retain(no_link_in(behind));
                links.retain(no_link_in(items.iter().take_while(|item| !is_spoken(item))));
                all.append(&mut links);
            }
        }
        all_were.resize(all.len(), 0);
        let first_ends = ends;
        ends += all.len();
        for (at, was) in were.iter().enumerate() {
            let item = &items[at];
            let mut follows = Vec::new();
            let is_over = Some(*was) == writing
                && items[at + 1..].iter().any(|next| is_next(Some(item), next));
            if *was == 0 || is_over {
                let earlier = all.iter().rev().chain(before.iter().rev());
                let message =
                    is_over.then(|| message_in([item].into_iter().chain(earlier.clone())));
                let whole = message.flatten();
                follows = self.derived(key, whole.as_ref().unwrap_or(item), earlier.clone());
                if let ConversationItem::ToolResult { tool_use_id, .. } = item {
                    // Only of this call: another one may have the same id.
                    let is_other = |item: &&ConversationItem| !matches!(item, ConversationItem::ToolUse { id, .. } if id == tool_use_id);
                    let mut of_call = earlier
                        .take_while(is_other)
                        .chain(items[at..].iter().take_while(is_other))
                        .filter_map(ConversationItem::linked);
                    if of_call.any(|linked| linked.by.tool_use_id.as_ref() == Some(tool_use_id)) {
                        follows.clear();
                    }
                } else {
                    follows.retain(no_link_in(
                        earlier.take_while(|item| item.linked().is_some()),
                    ));
                    let behind = items[at + 1..].iter().take_while(|item| !is_spoken(item));
                    follows.retain(no_link_in(behind));
                }
            }
            if at < first_ends {
                ends += follows.len();
            }
            all.push(item.clone());
            all_were.push(*was);
            all_were.resize(all_were.len() + follows.len(), 0);
            all.append(&mut follows);
        }
        (*items, *were) = (all, all_were);
        self.keep_news_of(key, from, (items, were), ends)
    }
}
