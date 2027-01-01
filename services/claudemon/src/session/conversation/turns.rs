//! Turns of which a driver heard only a part, put in order.
//!
//! An agent that outlives the engine goes on with its turn. What it did
//! meanwhile, and what it never tells a driver, is only in the provider's file,
//! while the chat may have more of the answer that is being written than that.
//! So no item has a place by itself. Instead all that the chat has since the
//! last turn that was over (its [`super::file::Place`]) is laid beside all that
//! the file has since ([`Turns`]), and written again from where they differ:
//!
//! - The file says what there is, once, and in which order. An item both have
//!   stays as the chat has it, with its id there; a message or thought the chat
//!   has in pieces, or only the start of, becomes a whole one.
//! - An id says which item it is only within its turn: a model may count its
//!   calls from `call_0` in every one.
//! - What only the chat has stays behind what it followed. If that was the
//!   last of its turn, the file may not have got there yet (an answer that is
//!   being written): it is the last of that turn. A message that waits for its
//!   turn is the last of all.
//!
//! This is done as an engine joins a turn, when that turn is over, and when a
//! session that nobody runs is read.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::file::{hear_words, rest_of, words_of, FilePlace, FileReader, Place, TakenBack};
use super::import::{History, PART_ITEMS};
use super::stored::source_of;
use super::{ConversationDelta, ConversationItem, ConversationStore, LogEpoch, TailLog};
use crate::session::launch_preamble::SEPARATOR;
use crate::store::chats::{owner, Select};

#[cfg(test)]
mod tests;

/// The turns of a conversation, one after the other.
pub trait Turns {
    fn next(&mut self) -> std::io::Result<Option<Turn>>;
    /// How far the file was read.
    fn end(&self) -> u64;
}

/// What a file has of one turn.
#[derive(Default)]
pub struct Turn {
    /// With whether a driver would have heard it under another id
    /// ([`super::file::Record::unnamed`]).
    pub(super) items: Vec<(ConversationItem, bool)>,
    pub(super) took_back: Vec<TakenBack>,
    /// The id of its end, if that is there.
    pub(super) over: Option<u64>,
    /// Where it ends in the file, or `None` for one in an earlier file.
    pub(super) end: Option<u64>,
}

impl Turn {
    pub(super) fn is_nothing(&self) -> bool {
        self.items.is_empty() && self.took_back.is_empty() && self.over.is_none()
    }
}

/// How far [`ConversationStore::settle_turns`] got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settled {
    /// The chat has all there is in the file.
    Whole,
    /// The file has more, or it is not known what: it is to be read on.
    Part,
    /// The chat is not being imported any more.
    Not,
}

/// An item of the chat as it is to be.
#[derive(Debug, Clone)]
enum Entry {
    /// One it has, by its number.
    Held(usize),
    New(Box<ConversationItem>),
}

/// What the chat has since the last turn that was over, and how its log stood
/// when that was looked up.
pub(super) struct Since {
    pub(super) items: Vec<ConversationItem>,
    pub(super) ids: Vec<u64>,
    seq: u64,
    epoch: LogEpoch,
}

impl ConversationStore {
    /// Settle the turns that the chat `key` may have only a part of, by the
    /// file at `path` (blocking).
    pub(super) fn settle_turns(
        &self,
        key: &str,
        path: &Path,
        reader: &dyn FileReader,
        history: &History,
    ) -> std::io::Result<Settled> {
        let known = self.turns_over(key).filter(|_| reader.names_turns());
        let Some((mut place, from)) = known else {
            return Ok(Settled::Part);
        };
        let len = std::fs::metadata(path)?.len();
        let Some(mut file) = reader.turns_after(path, place.tip)? else {
            return Ok(Settled::Part);
        };
        let (mut turns, whole) = read(file.as_mut(), &self.since(key, from)?.items)?;
        for back in turns.iter().flat_map(|turn| &turn.took_back) {
            self.go_back(key, back, &HashSet::new());
        }
        let end = turns.last().and_then(|turn| turn.end);
        let Some(end) = end.or(whole.then(|| file.end())) else {
            return Ok(Settled::Part);
        };
        for (item, _) in turns.iter_mut().flat_map(|turn| &mut turn.items) {
            let item = std::slice::from_mut(item);
            history.preambles.strip_items(owner(key).0, item);
        }
        place.tip = turns.iter().rev().find_map(|turn| turn.over).or(place.tip);
        let importing = self.is_importing(key);
        let (end, seen) = if whole { (file.end(), len) } else { (end, end) };
        let mut until = FilePlace::at(path, end, seen)?;
        until.part = importing && !whole;
        place.file = Some(until);
        // Others add to the chat meanwhile: a decision, a notice.
        loop {
            let since = self.since(key, from)?;
            let changes = self.changes(key, &since, &turns, history);
            place.at = Some(changes.over.unwrap_or(from));
            let _step = importing.then(|| self.all_imports.step());
            if importing && !self.is_importing(key) {
                return Ok(Settled::Not);
            }
            if self.change(key, &since, changes, &place) {
                break;
            }
        }
        if !importing {
            self.reads_files(key, &place);
        }
        Ok(if whole { Settled::Whole } else { Settled::Part })
    }

    /// The chat's place, and its last item of the turns that were over there.
    /// `None` where that is not known.
    fn turns_over(&self, key: &str) -> Option<(Place, u64)> {
        let place = self.saved_place(key).unwrap_or_default();
        let log = self.logs.get(key).filter(|log| log.seq > 0)?;
        let from = match (place.tip, place.at) {
            (Some(_), at) => at.unwrap_or(log.seq),
            // It began with the conversation, which is in its first turn.
            (None, Some(0)) => 0,
            // One that is not saved is all there, and has no place.
            (None, _) if log.saved.is_none() && !log.history_truncated => 0,
            (None, _) => return None,
        };
        Some((place, from))
    }

    /// The items of the chat `key` behind `from` (blocking).
    pub(super) fn since(&self, key: &str, from: u64) -> std::io::Result<Since> {
        loop {
            let (mut since, first, older) = {
                let Some(log) = self.logs.get(key) else {
                    return Err(std::io::Error::other("the chat was closed"));
                };
                let held = log.item_ids.partition_point(|id| *id <= from);
                let since = Since {
                    items: log.items[held..].to_vec(),
                    ids: log.item_ids[held..].to_vec(),
                    seq: log.seq,
                    epoch: log.epoch,
                };
                let older = log
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.older.is_some());
                (since, log.held_from(), older && held == 0)
            };
            let Some(saver) = self.saver().filter(|_| older && first > from + 1) else {
                return Ok(since);
            };
            let select = Select {
                since: Some(from),
                before: None,
                below: Some(first),
                limit: usize::MAX,
            };
            let part = saver.part(key, select).map_err(std::io::Error::other)?;
            let mut part = part.map(|(_, part)| part).unwrap_or_default();
            let of_before = part.ids.partition_point(|id| *id <= from);
            part.items.drain(..of_before);
            part.ids.drain(..of_before);
            part.items.append(&mut since.items);
            part.ids.append(&mut since.ids);
            (since.items, since.ids) = (part.items, part.ids);
            // Else the log let go of more, or was cut, in between.
            if self.stands_at(key, &since) {
                return Ok(since);
            }
        }
    }

    fn stands_at(&self, key: &str, since: &Since) -> bool {
        let log = self.logs.get(key);
        log.is_some_and(|log| since.is_of(&log))
    }

    /// What is to change in the chat `key` for `turns` to be in order there.
    fn changes(&self, key: &str, since: &Since, turns: &[Turn], history: &History) -> Changes {
        let (entries, over) = in_order(&since.items, turns);
        let stays = |(nth, entry): &(usize, &Entry)| matches!(entry, Entry::Held(at) if at == nth);
        let same = entries.iter().enumerate().take_while(stays).count();
        let as_was = match entries.last() {
            Some(Entry::Held(at)) => at + 1 == since.items.len(),
            _ => entries.is_empty(),
        };
        let items = entries[same..].iter().map(|entry| match entry {
            Entry::Held(at) => since.items[*at].clone(),
            Entry::New(item) => (**item).clone(),
        });
        let mut items: Vec<_> = items.collect();
        let mut later = items.split_off(items.len().min(over.saturating_sub(same)));
        if entries[same..]
            .iter()
            .any(|entry| matches!(entry, Entry::New(_)))
        {
            let mut missing = self.missing_decisions(key, &history.decisions, false);
            super::decisions::place(&mut items, &missing);
            missing.retain(|decision| {
                let is_it = |item: &ConversationItem| matches!(item, ConversationItem::Decision(held) if held.same_as(decision));
                !items.iter().any(is_it)
            });
            super::decisions::place(&mut later, &missing);
        }
        let over = match over {
            0 => None,
            over if over <= same => Some(since.ids[over - 1]),
            _ => Some(since.seq + items.len() as u64),
        };
        items.append(&mut later);
        Changes {
            from: since.ids.get(same).copied(),
            items,
            were: Vec::new(),
            as_was,
            over,
        }
    }

    /// Make `changes` in the chat `key`, which then has its files up to
    /// `place`: all of it or none, and that if the log went on since.
    pub(super) fn change(&self, key: &str, since: &Since, changes: Changes, place: &Place) -> bool {
        let Changes {
            from,
            items,
            were,
            as_was,
            ..
        } = changes;
        let mut place = place.clone();
        let delta = {
            let Some(mut log) = self.logs.get_mut(key) else {
                return true;
            };
            if !since.is_of(&log) {
                return false;
            }
            let sealed = log.sealed;
            if let Some(from) = from {
                if let Some(saved) = log.saved.as_mut() {
                    // Up to where an earlier life got, and was looked at.
                    let now = |id: u64| match were.iter().rposition(|was| (1..=id).contains(was)) {
                        Some(at) => since.seq + 1 + at as u64,
                        None => id,
                    };
                    saved.life_from = now(saved.life_from);
                    if let Some(cursor) = &mut saved.cursor {
                        cursor.from = now(cursor.from);
                    }
                    place.sent = place.sent.map(now);
                    saved.cut_from(from);
                    saved.older = saved.older.filter(|older| *older < from);
                }
                let kept = log.item_ids.partition_point(|id| *id < from);
                self.keep_first(key, &mut log, kept);
            }
            if let Some(saved) = &mut log.saved {
                let cursor = saved.cursor.get_or_insert_default();
                if cursor.files != place {
                    cursor.files = place;
                    saved.cursor_saved = false;
                }
            }
            let (first_of, added) = (log.seq + 1, items.len() as u64);
            log.seq += added;
            log.extend_bounded(items.iter().cloned(), first_of);
            // What an agent writes goes on behind what was last before.
            log.sealed = sealed || !as_was;
            self.save_soon(key, &mut log, Some(&items));
            let changed = from.is_some();
            (changed || added > 0).then(|| ConversationDelta {
                session_id: key.to_owned(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset: changed,
                items: if changed { log.items.clone() } else { items },
                reactions: None,
            })
        };
        if let Some(delta) = delta {
            self.broadcast(delta);
        }
        true
    }
}

impl Since {
    /// Whether `log` stands as it did.
    fn is_of(&self, log: &TailLog) -> bool {
        self.seq == log.seq && self.epoch == log.epoch
    }
}

/// What to change in a chat.
pub(super) struct Changes {
    /// From this item of it on...
    pub(super) from: Option<u64>,
    /// ...these are there instead, or come behind all.
    pub(super) items: Vec<ConversationItem>,
    /// The ids these had so far, where others are to go on meaning them.
    pub(super) were: Vec<u64>,
    /// Its last item is the last one still.
    pub(super) as_was: bool,
    /// The last item then of the turns that are over, if it has a new one.
    pub(super) over: Option<u64>,
}

/// The `turns` up to the last one that `chat` has anything of, or all of them
/// where they are few after that one, and whether they are all.
fn read(turns: &mut dyn Turns, chat: &[ConversationItem]) -> std::io::Result<(Vec<Turn>, bool)> {
    let ids: HashSet<String> = chat.iter().filter_map(source_of).collect();
    let has = |(item, unnamed): &(ConversationItem, bool)| {
        source_of(item).is_some_and(|id| ids.contains(&id))
            || *unnamed && chat.iter().any(|held| is_sent_as(held, item))
    };
    let (mut all, mut there, mut after) = (Vec::<Turn>::new(), 0, 0);
    while let Some(turn) = turns.next()? {
        after += turn.items.len();
        let is_there = turn.items.iter().any(has);
        all.push(turn);
        if is_there {
            (there, after) = (all.len(), 0);
        }
        if after > PART_ITEMS {
            all.truncate(there);
            return Ok((all, false));
        }
    }
    Ok((all, true))
}

/// Whether the file's message `sent` is the chat's `held`, by what it says: it
/// may have been sent behind the instructions of its session.
fn is_sent_as(held: &ConversationItem, sent: &ConversationItem) -> bool {
    let text = |item: &ConversationItem| match item {
        ConversationItem::UserMessage { text, .. } => Some(text.trim().to_owned()),
        _ => None,
    };
    let (Some(held), Some(sent)) = (text(held), text(sent)) else {
        return false;
    };
    let before = sent.strip_suffix(held.as_str());
    before.is_some_and(|before| before.is_empty() || before.ends_with(SEPARATOR))
}

/// Whether the two are the same call, or the same result of one.
fn says_the_same(one: &ConversationItem, other: &ConversationItem) -> bool {
    use ConversationItem::{ToolResult, ToolUse};
    match (one, other) {
        (
            ToolUse { name, input, .. },
            ToolUse {
                name: n, input: i, ..
            },
        ) => (name, input) == (n, i),
        (ToolResult { content, .. }, ToolResult { content: c, .. }) => content == c,
        _ => false,
    }
}

/// Where something that only the chat has goes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Spot {
    First,
    /// Behind this one of the chat's.
    After(usize),
    /// At the end of this turn.
    LastOf(usize),
    Last,
}

/// Lays what a chat has beside what the file has.
struct Matching<'a> {
    chat: &'a [ConversationItem],
    ids: Vec<Option<String>>,
    /// The chat's items by their ids.
    by_id: HashMap<String, Vec<usize>>,
    /// Which one of the chat's each of them went into, and in which turn.
    taken: Vec<Option<(usize, usize)>>,
    /// In how many turns of the file an id is.
    turns_with: HashMap<String, usize>,
    /// Which turn has an id more than once: some models call every call `call_0`.
    /// There one is known by what it says, too.
    repeats: HashSet<(usize, String)>,
    /// Which turns are over in the file.
    over: Vec<bool>,
    /// For each turn, which part of the chat is of it, as far as that is known.
    windows: Vec<(usize, usize)>,
}

impl<'a> Matching<'a> {
    fn new(chat: &'a [ConversationItem], turns: &[Turn]) -> Self {
        let ids: Vec<_> = chat.iter().map(source_of).collect();
        let mut by_id = HashMap::<String, Vec<usize>>::new();
        for (at, id) in ids.iter().enumerate() {
            if let Some(id) = id {
                by_id.entry(id.clone()).or_default().push(at);
            }
        }
        let (mut turns_with, mut repeats) = (HashMap::new(), HashSet::new());
        for (nth, turn) in turns.iter().enumerate() {
            let mut ids = HashSet::new();
            for id in turn.items.iter().filter_map(|(item, _)| source_of(item)) {
                if ids.insert(id.clone()) {
                    *turns_with.entry(id).or_default() += 1;
                } else {
                    repeats.insert((nth, id));
                }
            }
        }
        let mut it = Self {
            chat,
            taken: vec![None; ids.len()],
            ids,
            by_id,
            turns_with,
            repeats,
            over: turns.iter().map(|turn| turn.over.is_some()).collect(),
            windows: Vec::new(),
        };
        it.windows = it.windows_of(turns);
        it
    }

    /// Each turn goes from its first message of the user's that the chat has up
    /// to the next one's. One without shares the part of the one before.
    fn windows_of(&self, turns: &[Turn]) -> Vec<(usize, usize)> {
        let mut from = 0;
        let begins: Vec<Option<usize>> = turns
            .iter()
            .map(|turn| {
                let mut sent = turn.items.iter();
                let sent =
                    sent.find(|(item, _)| matches!(item, ConversationItem::UserMessage { .. }));
                let begins = sent.and_then(|(item, unnamed)| self.sent(item, *unnamed, from));
                from = begins.map_or(from, |at| at + 1);
                begins
            })
            .collect();
        let mut from = 0;
        let windows = begins.iter().enumerate().map(|(nth, begins_at)| {
            from = begins_at.unwrap_or(from);
            let next = begins[nth + 1..].iter().flatten().next();
            (from, next.copied().unwrap_or(self.chat.len()).max(from))
        });
        windows.collect()
    }

    /// The chat's message, not before `from`, that the file's `item` is.
    fn sent(&self, item: &ConversationItem, unnamed: bool, from: usize) -> Option<usize> {
        let is_free = |at: &usize| self.taken[*at].is_none();
        let by_id = self.by_id.get(&source_of(item)?).into_iter().flatten();
        by_id.copied().find(is_free).or_else(|| {
            let mut free = (from..self.chat.len()).filter(is_free);
            free.find(|at| unnamed && is_sent_as(&self.chat[*at], item))
        })
    }

    /// The chat's items that the file's `item` of the turn `turn` is: several
    /// where it is a message in pieces.
    fn find(&self, turn: usize, item: &ConversationItem, unnamed: bool) -> Vec<usize> {
        let (from, to) = self.windows[turn];
        let is_free = |at: &usize| self.taken[*at].is_none();
        let Some(id) = source_of(item) else {
            let is_it = |at: &usize| {
                let held = &self.chat[*at];
                self.ids[*at].is_none()
                    && std::mem::discriminant(held) == std::mem::discriminant(item)
            };
            return (from..to).filter(is_free).find(is_it).into_iter().collect();
        };
        let in_pieces = words_of(item).is_some();
        if !in_pieces && self.repeats.contains(&(turn, id.clone())) {
            let of_id = self.by_id.get(&id).into_iter().flatten().copied();
            let mut of_turn = of_id.filter(|at| (from..to).contains(at) && is_free(at));
            let it = of_turn.find(|at| says_the_same(&self.chat[*at], item));
            return it.into_iter().collect();
        }
        let of_id = self.by_id.get(&id).into_iter().flatten().copied();
        let of_id: Vec<usize> = of_id.filter(is_free).collect();
        let mut found: Vec<usize> = of_id
            .iter()
            .copied()
            .filter(|at| (from..to).contains(at))
            .collect();
        // Where an id says it all, it does so wherever the item got to.
        if self.turns_with[&id] == 1 && (found.is_empty() || in_pieces) {
            found = of_id;
        }
        if !found.is_empty() || !unnamed {
            found.truncate(if in_pieces { usize::MAX } else { 1 });
            return found;
        }
        let Some(text) = words_of(item) else {
            return self
                .sent(item, unnamed, from)
                .filter(|at| *at < to)
                .into_iter()
                .collect();
        };
        let begun = (from..to).filter(is_free).find_map(|at| {
            let same_kind = std::mem::discriminant(&self.chat[at]) == std::mem::discriminant(item);
            let id = self.ids[at].as_ref().filter(|_| same_kind)?;
            let pieces: Vec<usize> = self.by_id[id].iter().copied().filter(is_free).collect();
            let mut held = self.words(&pieces);
            (!held.trim().is_empty() && rest_of(&mut held, text).is_some()).then_some(pieces)
        });
        begun.unwrap_or_default()
    }

    fn words(&self, pieces: &[usize]) -> String {
        let mut words = String::new();
        for at in pieces {
            hear_words(&mut words, words_of(&self.chat[*at]).unwrap_or_default());
        }
        words
    }

    /// The file's `item`, which is `found` in the chat.
    fn entry(&self, item: &ConversationItem, found: &[usize]) -> Entry {
        let Some(&first) = found.first() else {
            return Entry::New(Box::new(item.clone()));
        };
        let Some(whole) = words_of(item) else {
            return Entry::Held(first);
        };
        let mut words = self.words(found);
        let rest = rest_of(&mut words, whole);
        if found.len() == 1 && rest.as_ref().is_none_or(|rest| rest.trim().is_empty()) {
            return Entry::Held(first);
        }
        // Where the two differ, or the chat has more, its words stand.
        let whole = if rest.is_some() && words.trim().is_empty() {
            whole.to_owned()
        } else {
            let pieces = found.iter().map(|at| words_of(&self.chat[*at]));
            pieces.flatten().collect()
        };
        let mut item = self.chat[first].clone();
        if let ConversationItem::AssistantText { text, .. }
        | ConversationItem::Reasoning { text, .. } = &mut item
        {
            *text = whole;
        }
        Entry::New(Box::new(item))
    }

    /// Whether the chat has more than one of `at`, an item of a turn whose
    /// file has none left for it.
    fn is_double(&self, at: usize) -> bool {
        let Some(id) = &self.ids[at] else {
            return false;
        };
        let has = |turn: usize| {
            let may_come = !self.over[turn] && self.repeats.contains(&(turn, id.clone()));
            let mut twins = self.by_id[id].iter();
            twins.any(|twin| {
                self.taken[*twin].is_some_and(|(_, of)| of == turn)
                    && (!may_come || says_the_same(&self.chat[*twin], &self.chat[at]))
            })
        };
        let of = (0..self.windows.len()).filter(|turn| {
            let (from, to) = self.windows[*turn];
            (from..to).contains(&at)
        });
        // One that came after a message no turn has yet can be of that one.
        let (from, _) = self
            .windows
            .iter()
            .copied()
            .rfind(|(from, _)| *from <= at)
            .unwrap_or_default();
        let is_sent = |held: usize| matches!(self.chat[held], ConversationItem::UserMessage { .. });
        let waits = (from..at).any(|held| is_sent(held) && self.taken[held].is_none());
        !waits && of.into_iter().any(has)
    }

    /// Where the items go that only the chat has.
    fn spots(&self) -> HashMap<Spot, Vec<usize>> {
        let is_sent = |at: usize| matches!(self.chat[at], ConversationItem::UserMessage { .. });
        let mut spots = HashMap::<Spot, Vec<usize>>::new();
        // The turn of what both have next, and whether a message of the user's
        // is among that.
        let mut next = vec![(None, false); self.chat.len() + 1];
        for at in (0..self.chat.len()).rev() {
            next[at] = match self.taken[at] {
                Some((_, turn)) => (Some(turn), next[at + 1].1 || is_sent(at)),
                None => next[at + 1],
            };
        }
        let (mut before, mut turn) = (Spot::First, None);
        for at in 0..self.chat.len() {
            if let Some((into, of)) = self.taken[at] {
                (before, turn) = (Spot::After(into), Some(of));
                continue;
            }
            if self.is_double(at) {
                continue;
            }
            let (of_next, is_passed) = next[at];
            if is_sent(at) {
                if !is_passed {
                    before = Spot::Last;
                }
            } else if self.ids[at].is_some() && before != Spot::Last {
                let of = turn.or((!self.windows.is_empty()).then_some(0));
                if let Some(of) = of.filter(|of| of_next != Some(*of)) {
                    before = Spot::LastOf(of);
                }
            }
            spots.entry(before).or_default().push(at);
        }
        spots
    }
}

/// `chat`, all it has since the last turn that was over, as it is to be for
/// `turns`, all there is in the file since; and how many of it are of turns
/// that are over by now.
fn in_order(chat: &[ConversationItem], turns: &[Turn]) -> (Vec<Entry>, usize) {
    let mut matching = Matching::new(chat, turns);
    let mut of_turns = Vec::new();
    for (nth, turn) in turns.iter().enumerate() {
        let mut entries = Vec::new();
        for (item, unnamed) in &turn.items {
            let found = matching.find(nth, item, *unnamed);
            let entry = matching.entry(item, &found);
            let first = found.first().copied();
            for at in found {
                matching.taken[at] = Some((first.unwrap_or(at), nth));
            }
            entries.push((entry, first));
        }
        of_turns.push(entries);
    }
    let mut spots = matching.spots();
    let mut held = |spot| {
        spots
            .remove(&spot)
            .unwrap_or_default()
            .into_iter()
            .map(Entry::Held)
    };
    let (mut all, mut over) = (Vec::new(), 0);
    all.extend(held(Spot::First));
    for (nth, entries) in of_turns.into_iter().enumerate() {
        for (entry, first) in entries {
            all.push(entry);
            all.extend(first.into_iter().flat_map(|at| held(Spot::After(at))));
        }
        all.extend(held(Spot::LastOf(nth)));
        if turns[nth].over.is_some() {
            over = all.len();
        }
    }
    all.extend(held(Spot::Last));
    (all, over)
}
