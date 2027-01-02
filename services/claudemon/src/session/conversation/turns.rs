//! A chat brought in order with its provider's file, turn by turn.
//!
//! An agent that outlives the engine goes on with its turn. What it did
//! meanwhile, and what it never tells a driver, is only in the provider's file,
//! while the chat may have more of the answer that is being written than that.
//! So no item has a place by itself. Instead what the chat has is laid beside
//! what the file has ([`Conversation`]), and written again from where they
//! differ:
//!
//! - The file says what there is, once, and in which order. An item both have
//!   stays as the chat has it, with its id there; a message or thought the chat
//!   has in pieces, or only the start of, becomes a whole one.
//! - An id says which item it is where it is the only one: a model may count
//!   its calls from `call_0` in every turn. Else what comes before and after
//!   says so, as in a comparison of two texts.
//! - What only the chat has stays behind what it followed. If the file may not
//!   have got there yet (an answer that is being written), it is the last of
//!   its turn. A message that waits for its turn is the last of all.
//! - What was taken back in the file goes, and what an engine that stopped had
//!   added twice. Nothing else does.
//! - And that only where all the files of the thread were read whole
//!   ([`Conversation::is_whole`]). With one missing or cut, what the others say
//!   is added and put in order, and nothing goes: once the file is there again,
//!   all of the chat is settled again.
//!
//! All that is behind the chat's [`Place`] is settled so: behind the end of the
//! last turn that the chat and the file both have. Where the place is not good
//! any more (a fork, a chat that was cut, a turn that was taken back), that is
//! all of the chat and all of the file.
//!
//! This is done as an engine joins a turn, when a turn is over that it did not
//! hear all of, and when a session that nobody runs is read.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use time::OffsetDateTime;

use super::codex_file::{has_more, Conversation, Others, Told};
use super::decisions::time_of;
use super::file::{
    hear_words, is_counted, record_id, rest_of, words_of, FilePlace, FileReader, Gain, Place,
    ReadAs,
};
use super::import::{History, PART_BYTES};
use super::stored::{self, source_of};
use super::{
    beside, reactions, trim, ConversationDelta, ConversationItem, ConversationStore, LogEpoch,
    TailLog,
};
use crate::session::launch_preamble::SEPARATOR;
use crate::store::chats::{owner, Select};

#[cfg(test)]
mod tests;

/// How a chat says that it lacks what its files would have said.
pub const MISSING: &str = "Some of what was said before is missing here: ";

/// What a file has of one turn, or of what is said between two.
#[derive(Default)]
pub struct Turn {
    /// With whether a driver would have heard it under another id
    /// ([`super::file::Record::unnamed`]).
    pub(super) items: Vec<(ConversationItem, bool)>,
    /// The id of its end, if that is there.
    pub(super) over: Option<u64>,
    /// Its beginning is there, and when that was.
    pub(super) begun: bool,
    pub(super) at: Option<OffsetDateTime>,
    /// It was taken back, and when, if that is known.
    pub(super) gone: Option<Option<String>>,
}

impl Turn {
    pub(super) fn is_nothing(&self) -> bool {
        self.items.is_empty() && self.over.is_none() && !self.begun
    }

    fn began_at(&self) -> Option<OffsetDateTime> {
        self.at
            .or_else(|| self.items.iter().find_map(|(item, _)| time_of(item)))
    }
}

/// What came of a settling.
#[derive(Default)]
pub struct Settled {
    /// The chat has all there is in the file. Else its import was stopped.
    pub(super) is_whole: bool,
    /// How much of the file the chat had before.
    pub(super) had: u64,
    /// The end of the last turn that is over.
    tip: Option<u64>,
    /// Nothing was done: all there is would have to be read, which an import
    /// failed at. The next one is to do it.
    pub is_put_off: bool,
    /// The calls that the file tells of: a driver need not hear of them again.
    pub told: Told,
    /// Why the chat may lack something from before.
    pub problem: Option<String>,
}

impl Settled {
    /// Whether the chat has all up to `record`, the end of a turn.
    pub fn is_up_to(&self, record: &str) -> bool {
        self.tip == Some(record_id(record))
    }
}

/// An item of the chat as it is to be.
#[derive(Debug, Clone)]
enum Entry {
    /// One it has, by its number.
    Held(usize),
    New(Box<ConversationItem>),
}

/// What the chat has behind its place, and how its log stood when that was
/// looked up.
pub(super) struct Since {
    pub(super) items: Vec<ConversationItem>,
    pub(super) ids: Vec<u64>,
    seq: u64,
    epoch: LogEpoch,
}

impl ConversationStore {
    /// Bring the chat `key` in order with the file at `path` (blocking).
    /// `None` for a file that does not say what is a turn. `rests` is called
    /// between two parts of a long one.
    pub(super) fn settle(
        &self,
        key: &str,
        path: &Path,
        reader: &dyn FileReader,
        history: &History,
        mut rests: impl FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<Option<Settled>> {
        let known = self.saved_place(key).unwrap_or_default();
        let importing = self.is_importing(key);
        let from = self.proven(key, &known);
        if known.lacks && from.is_none() && !importing && reader.names_turns() {
            return Ok(Some(Settled {
                is_put_off: true,
                ..Settled::default()
            }));
        }
        let others = known.settled_with.as_ref();
        let may_be_more =
            || others.is_some_and(|others| !others.were_whole() || !others.are_as_they_were(path));
        // One that was read last may go back on what this one has.
        let others_files = known.files_but(path)?;
        let is_another = |last: &FilePlace| others_files.contains(last);
        let from = from
            .filter(|_| !importing || !known.lacks && !known.is_outdated() && !may_be_more())
            .filter(|_| !known.file.as_ref().is_some_and(is_another));
        let len = std::fs::metadata(path)?.len();
        let Some(mut file) = reader.conversation(path, from.and(known.tip))? else {
            return Ok(None);
        };
        let from = from.filter(|_| file.is_behind).unwrap_or(0);
        if from == 0 {
            file.is_to_have(known.files())?;
        }
        // What is before that was not proven whole then, and is not looked at.
        file.is_whole &= from == 0 || others.is_none_or(Others::were_whole);
        let tip = known.tip.and_then(|tip| file.own_end_of(tip));
        let had = known.in_file(path)?.map_or(0, |place| place.end);
        let mut settled = Settled {
            is_whole: true,
            had: had.max(tip.unwrap_or(0)),
            tip: None,
            is_put_off: false,
            told: file.told(),
            problem: file.problem.take(),
        };
        let others = file.others.take().filter(|_| from == 0);
        let mut settled_with = others.or(known.settled_with.clone());
        if !file.is_whole && settled_with.as_ref().is_none_or(Others::were_whole) {
            settled_with.get_or_insert_default().lack_more();
        }
        let mut place = Place {
            settled_with,
            read_as: if from == 0 {
                ReadAs::default()
            } else {
                known.read_as
            },
            tip: known.tip.filter(|_| from > 0),
            at: known.at.filter(|_| from > 0),
            lacks: known.lacks && from > 0 || settled.problem.is_some(),
            others: others_files,
            file: None,
            ..known
        };
        let until = |file: &Conversation, done: bool| {
            let end = file.end();
            let mut until = FilePlace::at(path, end, if done { len } else { end })?;
            until.part = importing && !done;
            std::io::Result::Ok(Some(until))
        };
        let since = self.since(key, from)?;
        let fresh = from == 0 && since.items.is_empty();
        if !since.items.is_empty() {
            let (begin, end) = (file.place(), last_of(&mut file, &since.items)?);
            // One that is cut may end before what the chat has last.
            let end = end.filter(|_| file.is_whole);
            file.go_to(begin);
            let mut turns = Vec::new();
            while end != Some(file.place()) {
                let Some(mut turn) = file.next(usize::MAX)? else {
                    break;
                };
                for (item, _) in &mut turn.items {
                    let item = std::slice::from_mut(item);
                    history.preambles.strip_items(owner(key).0, item);
                }
                turns.push(turn);
            }
            let kept = turns.iter().rev().filter(|turn| turn.gone.is_none());
            place.tip = kept.filter_map(|turn| turn.over).next().or(place.tip);
            place.file = until(&file, end.is_none())?;
            // Others add to the chat meanwhile: a decision, a notice.
            loop {
                let since = self.since(key, from)?;
                let changes =
                    self.changes(key, &since, &turns, history, (from == 0, file.is_whole));
                place.at = changes.over.or(place.at);
                settled.told.writing.clone_from(&changes.writing);
                let _step = importing.then(|| self.all_imports.step());
                if importing && !self.is_importing(key) {
                    settled.is_whole = false;
                    return Ok(Some(settled));
                }
                if self.change(key, &since, changes, &mut place) {
                    break;
                }
            }
            if !importing {
                self.reads_files(key, &place);
            }
            settled.tip = place.tip;
            if end.is_none() {
                return Ok(Some(settled));
            }
            rests()?;
        }
        // The chat has nothing of the rest: it goes to its end.
        loop {
            let (mut gains, mut items, mut done) = (Vec::new(), 0, false);
            let (begun_in, begun_at) = file.place();
            while items < self.most.part() {
                let Some(turn) = file.next(self.most.part())? else {
                    done = true;
                    break;
                };
                if turn.gone.is_none() {
                    items += turn.items.len();
                    place.tip = turn.over.or(place.tip);
                    gains.push(Gain {
                        items: turn.items.into_iter().map(|(item, _)| item).collect(),
                        ends: turn.over,
                        in_order: true,
                        ..Gain::default()
                    });
                }
                let (nth, at) = file.place();
                if nth != begun_in || at > begun_at + PART_BYTES {
                    break;
                }
            }
            place.file = until(&file, done)?;
            let _step = importing.then(|| self.all_imports.step());
            if importing && !self.is_importing(key) {
                settled.is_whole = false;
                return Ok(Some(settled));
            }
            self.take_in(key, gains, Some((place.clone(), false)), history, fresh);
            drop(_step);
            settled.tip = place.tip;
            if done {
                return Ok(Some(settled));
            }
            rests()?;
        }
    }

    /// The chat's last item of the turns that were over at its `place`, if it
    /// is as it was up to there. Nothing is ever taken out of the middle of a
    /// chat, so it is while it has that item.
    fn proven(&self, key: &str, place: &Place) -> Option<u64> {
        place.tip?;
        let at = place.at?;
        if let Some(log) = self.logs.get(key) {
            if at >= log.held_from() {
                return log.item_ids.binary_search(&at).ok().map(|_| at);
            }
        }
        let (session_id, agent_id) = owner(key);
        let has = self.saver()?.db.has_item(session_id, agent_id, at);
        has.unwrap_or(false).then_some(at)
    }

    /// Whether the chat `key` has something of the conversation behind its
    /// place, or none (blocking).
    pub fn is_unsettled(&self, key: &str) -> bool {
        let place = self.saved_place(key).unwrap_or_default();
        let from = self.proven(key, &place).unwrap_or(0);
        let since = self.since(key, from);
        since.is_ok_and(|since| since.items.iter().any(|item| source_of(item).is_some()))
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
                kinds: None,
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
    fn changes(
        &self,
        key: &str,
        since: &Since,
        turns: &[Turn],
        history: &History,
        (is_all, is_whole): (bool, bool),
    ) -> Changes {
        let (entries, over, writing) = in_order(&since.items, turns, (is_all, is_whole));
        let stays = |(nth, entry): &(usize, &Entry)| matches!(entry, Entry::Held(at) if at == nth);
        let same = entries.iter().enumerate().take_while(stays).count();
        let as_was = match entries.last() {
            Some(Entry::Held(at)) => at + 1 == since.items.len(),
            _ => entries.is_empty(),
        };
        let items = entries[same..].iter().map(|entry| match entry {
            Entry::Held(at) => since.items[*at].clone(),
            Entry::New(item) => {
                let mut item = (**item).clone();
                reactions::name_replayed(std::slice::from_mut(&mut item));
                item
            }
        });
        let mut items: Vec<_> = items.collect();
        let were = entries[same..].iter().map(|entry| match entry {
            Entry::Held(at) => since.ids[*at],
            Entry::New(_) => 0,
        });
        let mut were: Vec<_> = were.collect();
        let ends = items.len().min(over.saturating_sub(same));
        let (mut later, mut were_later) = (items.split_off(ends), were.split_off(ends));
        if entries[same..]
            .iter()
            .any(|entry| matches!(entry, Entry::New(_)))
        {
            let mut missing = self.missing_decisions(key, &history.decisions, false);
            for at in super::decisions::place(&mut items, &missing) {
                were.insert(at, 0);
            }
            missing.retain(|decision| {
                let is_it = |item: &ConversationItem| matches!(item, ConversationItem::Decision(held) if held.same_as(decision));
                !items.iter().any(is_it)
            });
            for at in super::decisions::place(&mut later, &missing) {
                were_later.insert(at, 0);
            }
        }
        let ends = items.len();
        items.append(&mut later);
        were.append(&mut were_later);
        let before = &since.items[..same];
        let from = since.ids.get(same).copied();
        let last = since.items.iter().rposition(beside::is_streamed);
        let is_writing = self.logs.get(key).is_some_and(|log| log.beside.writing);
        let writes = last.filter(|_| is_writing).map(|at| since.ids[at]);
        let new = (&mut items, &mut were);
        let ends = self.derive_new(key, before, new, from, ends, writes);
        let of_over = if over > same { ends } else { 0 };
        Changes {
            from,
            items,
            were,
            as_was,
            over: over.min(same).checked_sub(1).map(|last| since.ids[last]),
            of_over,
            writing,
        }
    }

    /// Make `changes` in the chat `key`, which then has its files up to
    /// `place`: all of it or none, and that if the log went on since.
    pub(super) fn change(
        &self,
        key: &str,
        since: &Since,
        changes: Changes,
        place: &mut Place,
    ) -> bool {
        let Changes {
            from,
            items,
            were,
            as_was,
            of_over,
            ..
        } = changes;
        let (delta, used) = {
            let Some(mut log) = self.logs.get_mut(key) else {
                return true;
            };
            if !since.is_of(&log) {
                return false;
            }
            let sealed = log.sealed;
            let before = log.used.clone();
            if let Some(from) = from {
                if let Some(saved) = log.saved.as_mut() {
                    saved.cut_from(from);
                    saved.older = saved.older.filter(|older| *older < from);
                }
                // `items` are there instead.
                let same = since.ids.partition_point(|id| *id < from);
                log.uncount(&since.items[same..]);
                let kept = log.item_ids.partition_point(|id| *id < from);
                self.keep_first(key, &mut log, kept);
            }
            let numbers = log.number(items.len());
            if let Some(last) = of_over.checked_sub(1) {
                place.at = Some(numbers[last]);
            }
            let seq = log.seq;
            if from.is_some() {
                if let Some(saved) = log.saved.as_mut() {
                    // Up to where an earlier life got, and was looked at.
                    let now = |id: u64| match were.iter().rposition(|was| (1..=id).contains(was)) {
                        Some(at) => numbers[at],
                        None => id,
                    };
                    saved.life_from = now(saved.life_from);
                    if let Some(cursor) = &mut saved.cursor {
                        cursor.from = now(cursor.from);
                    }
                    place.sent = place.sent.map(now);
                }
            }
            if let Some(saved) = &mut log.saved {
                let cursor = saved.cursor.get_or_insert_default();
                if cursor.files != *place {
                    cursor.files = place.clone();
                    saved.cursor_saved = false;
                }
            }
            if let Some(saved) = log.saved.as_mut().filter(|_| !items.is_empty()) {
                // They are nowhere else until they are written.
                saved.holds_until = seq;
            }
            log.extend_bounded(items.iter().cloned(), &numbers);
            // What an agent writes goes on behind what was last before.
            log.sealed = sealed || !as_was;
            // Nor is it written on if the file has it whole, or something behind.
            let (last, behind) = match items.iter().rposition(beside::is_streamed) {
                Some(at) => (Some(at), at + 1),
                None => (None, 0),
            };
            let message = last.map(|at| &items[at]);
            log.beside.writing &= last.is_none_or(|at| were[at] != 0)
                && !(items[behind..].iter()).any(|item| beside::is_next(message, item));
            self.save_soon(key, &mut log, Some(&items));
            log.used.at_least(before);
            let changed = from.is_some();
            let delta = (changed || !items.is_empty()).then(|| ConversationDelta {
                session_id: key.to_owned(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset: changed,
                items: if changed { log.items.clone() } else { items },
                reactions: None,
            });
            (delta, log.used.clone())
        };
        self.tell_use(key, &used);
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
    /// The ids these had so far, 0 for a new one: others go on meaning them.
    pub(super) were: Vec<u64>,
    /// Its last item is the last one still.
    pub(super) as_was: bool,
    /// The last item before those that is of a turn that is over.
    pub(super) over: Option<u64>,
    /// So many of the new ones are of such turns.
    pub(super) of_over: usize,
    /// See [`Told::writing`].
    pub(super) writing: Option<String>,
}

/// Where in `file` the last turn ends that `chat` has anything of. `None` where
/// that is not known, as something at the chat's end is not in the file: then
/// all of it is to be looked at.
fn last_of(
    file: &mut Conversation,
    chat: &[ConversationItem],
) -> std::io::Result<Option<(usize, u64)>> {
    let ids: HashSet<String> = chat.iter().filter_map(source_of).collect();
    let (mut found, mut last) = (HashSet::new(), file.place());
    while let Some(turn) = file.next(usize::MAX)? {
        let mut is_there = false;
        for (item, unnamed) in &turn.items {
            let Some(id) = source_of(item) else { continue };
            if ids.contains(&id) {
                found.insert(id);
                is_there = true;
            } else if *unnamed {
                is_there |= chat
                    .iter()
                    .any(|held| is_sent_as(held, item) || is_begun(held, item));
            }
        }
        if is_there {
            last = file.place();
        }
    }
    // A compaction has no id, so it may be one that only the chat has.
    let is_compaction =
        |item: &&ConversationItem| matches!(item, ConversationItem::Compaction { .. });
    let mut at_end = chat.iter().rev();
    let at_end = at_end.find(|item| is_compaction(item) || source_of(item).is_some());
    let is_found = at_end.is_none_or(|item| source_of(item).is_some_and(|id| found.contains(&id)));
    Ok(is_found.then_some(last))
}

/// Whether the file's message `sent` is the chat's `held`, by what it says: it
/// may have been sent behind the instructions of its session.
fn is_sent_as(held: &ConversationItem, sent: &ConversationItem) -> bool {
    let (
        ConversationItem::UserMessage { text: held, .. },
        ConversationItem::UserMessage { text: sent, .. },
    ) = (held, sent)
    else {
        return false;
    };
    let before = sent.trim().strip_suffix(held.trim());
    before.is_some_and(|before| before.is_empty() || before.ends_with(SEPARATOR))
}

/// Whether the chat's `held` is the start of the message or thought `whole`.
fn is_begun(held: &ConversationItem, whole: &ConversationItem) -> bool {
    let (Some(said), Some(whole_said)) = (words_of(held), words_of(whole)) else {
        return false;
    };
    let mut whole_said = whole_said.chars().filter(|c| !c.is_whitespace());
    let mut said = said.chars().filter(|c| !c.is_whitespace()).peekable();
    std::mem::discriminant(held) == std::mem::discriminant(whole)
        && said.peek().is_some()
        && said.all(|c| whole_said.next() == Some(c))
}

/// Where something that only the chat has goes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Spot {
    /// Before this turn of the file's.
    BeforeTurn(usize),
    /// Before, and behind, this item of the file's.
    Before(usize),
    After(usize),
    /// At the end of this turn.
    LastOf(usize),
    Last,
}

/// An item of the file.
struct Said<'a> {
    item: &'a ConversationItem,
    unnamed: bool,
    turn: usize,
    id: Option<String>,
}

/// What an item is known by: its id, and that with what it says.
#[derive(Clone, Copy)]
struct Key {
    id: u64,
    exact: u64,
}

/// As [`stored::capped`] leaves it, which is how a chat has it again. `words`
/// without an id are known by what they say alone.
fn key_of(item: &ConversationItem, id: Option<&str>, words: Option<&str>) -> Key {
    let kind = format!("{:?}", std::mem::discriminant(item));
    let is_named = id.is_some() || words.is_none();
    let id = id.unwrap_or(&kind);
    let says = match (words, stored::capped(item)) {
        (Some(words), _) => words.chars().filter(|c| !c.is_whitespace()).collect(),
        (_, ConversationItem::ToolUse { name, input, .. }) => format!("{name} {input}"),
        (_, ConversationItem::ToolResult { content, .. }) => content,
        _ => String::new(),
    };
    let exact = record_id(&format!("{id} {says}"));
    Key {
        id: if is_named { record_id(id) } else { exact },
        exact,
    }
}

/// Lays what a chat has beside what the file has.
struct Matching<'a> {
    chat: &'a [ConversationItem],
    turns: &'a [Turn],
    /// The ids of the chat's items, and which of them have each.
    ids: Vec<Option<String>>,
    file: Vec<Said<'a>>,
    /// Which one of the file's items each of the chat's is...
    taken: Vec<Option<usize>>,
    /// ...and the other way round: several where the chat has it in pieces.
    found: Vec<Vec<usize>>,
    /// For each of the chat's items the turn whose first message it is behind.
    windows: Vec<Option<usize>>,
    /// The ids that are there once in a turn, in the file and in the chat.
    once: HashSet<(usize, String)>,
    /// [`Conversation::is_whole`]: only then something may go.
    is_whole: bool,
}

impl<'a> Matching<'a> {
    fn new(chat: &'a [ConversationItem], turns: &'a [Turn], is_whole: bool) -> Self {
        let file = turns.iter().enumerate().flat_map(|(turn, all)| {
            all.items.iter().map(move |(item, unnamed)| Said {
                item,
                unnamed: *unnamed,
                turn,
                id: source_of(item),
            })
        });
        let file: Vec<_> = file.collect();
        let mut it = Self {
            chat,
            turns,
            ids: chat.iter().map(source_of).collect(),
            taken: vec![None; chat.len()],
            found: vec![Vec::new(); file.len()],
            windows: Vec::new(),
            once: HashSet::new(),
            is_whole,
            file,
        };
        it.find_messages();
        it.windows = it.windows();
        it.once = it.once();
        it.find_others();
        it
    }

    fn take(&mut self, held: usize, said: usize) {
        self.taken[held] = Some(said);
        self.found[said].push(held);
    }

    /// The user's messages: each has an id of its own. Only what says the same
    /// is left for one that the file has none of.
    fn find_messages(&mut self) {
        let sent = |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { .. });
        let mut by_id = HashMap::<String, Vec<usize>>::new();
        for (at, id) in self.ids.iter().enumerate().rev() {
            if let Some(id) = id.as_ref().filter(|_| sent(&self.chat[at])) {
                by_id.entry(id.clone()).or_default().push(at);
            }
        }
        let messages = self.file.iter().enumerate();
        let messages = messages.filter(|(_, said)| sent(said.item));
        let messages: Vec<usize> = messages.map(|(at, _)| at).collect();
        for &said in &messages {
            let id = self.file[said].id.as_ref();
            if let Some(held) = id.and_then(|id| by_id.get_mut(id)?.pop()) {
                self.take(held, said);
            }
        }
        let in_file: HashSet<&String> = self
            .file
            .iter()
            .filter_map(|said| said.id.as_ref())
            .collect();
        let is_other = |at: &usize| {
            let id = self.ids[*at].as_ref();
            sent(&self.chat[*at]) && id.is_none_or(|id| !in_file.contains(id))
        };
        let others: Vec<usize> = (0..self.chat.len()).filter(is_other).collect();
        let mut from = 0;
        for (nth, &said) in messages.iter().enumerate() {
            if let Some(held) = self.found[said].first() {
                from = held + 1;
                continue;
            }
            if !self.file[said].unnamed {
                continue;
            }
            let next = messages[nth..]
                .iter()
                .find_map(|next| self.found[*next].first());
            let to = next.copied().unwrap_or(self.chat.len());
            if let Some(held) = self.sent_as(said, &others, from..to) {
                self.take(held, said);
                from = held + 1;
            }
        }
        // One from elsewhere came into the chat as its driver heard of it: one
        // from here may have passed it.
        for said in messages {
            if self.found[said].is_empty() && self.file[said].unnamed {
                if let Some(held) = self.sent_as(said, &others, 0..self.chat.len()) {
                    self.take(held, said);
                }
            }
        }
    }

    /// The first of `others` in this part of the chat that is the file's message
    /// `said` by what it says.
    fn sent_as(&self, said: usize, others: &[usize], part: Range<usize>) -> Option<usize> {
        let mut others = others.iter().copied();
        others.find(|at| {
            part.contains(at)
                && self.taken[*at].is_none()
                && is_sent_as(&self.chat[*at], self.file[said].item)
        })
    }

    fn windows(&self) -> Vec<Option<usize>> {
        let mut begins = HashMap::new();
        for (at, said) in self.file.iter().enumerate() {
            if matches!(said.item, ConversationItem::UserMessage { .. }) {
                begins.entry(said.turn).or_insert(at);
            }
        }
        let mut window = None;
        let windows = self.taken.iter().zip(self.chat).map(|(taken, item)| {
            let begins = taken.filter(|at| begins.get(&self.file[*at].turn) == Some(at));
            // It may begin a turn that the file lacks.
            let is_other = taken.is_none() && !self.is_whole;
            if is_other && matches!(item, ConversationItem::UserMessage { .. }) {
                window = None;
            }
            window = begins.map(|at| self.file[at].turn).or(window);
            window
        });
        windows.collect()
    }

    fn once(&self) -> HashSet<(usize, String)> {
        let mut times = HashMap::<_, (usize, usize)>::new();
        for said in &self.file {
            let id = said.id.clone().map(|id| (said.turn, id));
            id.into_iter()
                .for_each(|id| times.entry(id).or_default().0 += 1);
        }
        for (window, id) in self.windows.iter().zip(&self.ids) {
            let id = window.zip(id.clone());
            id.into_iter()
                .for_each(|id| times.entry(id).or_default().1 += 1);
        }
        let once = times.into_iter().filter(|(_, times)| *times == (1, 1));
        once.map(|(id, _)| id).collect()
    }

    /// Whether an item of the chat and one of the file are one, if nothing but
    /// their id says so.
    fn may_be(&self, held: usize, said: usize) -> bool {
        if !is_counted(&self.chat[held]) {
            return true;
        }
        let said = &self.file[said];
        let id = said.id.clone().map(|id| (said.turn, id));
        self.windows[held] == Some(said.turn) && id.is_some_and(|id| self.once.contains(&id))
    }

    /// Whether an item of the chat is from before the turn of the file's item
    /// that it could be by its id. Its own turn may be in a file that is missing.
    fn is_elsewhere(&self, held: usize, said: usize) -> bool {
        let began = self.turns[self.file[said].turn].began_at();
        let times = began.zip(time_of(&self.chat[held]));
        !self.is_whole
            && is_counted(&self.chat[held])
            && times.is_some_and(|(began, at)| is_after(began, at))
    }

    /// What `item` is known by, if it has no id. Where something is missing not
    /// the one that comes next, but only the very same.
    fn key_without_id(&self, item: &ConversationItem) -> Key {
        match item {
            ConversationItem::Compaction { timestamp, .. } if !self.is_whole => {
                let key = record_id(&format!("compaction {timestamp:?}"));
                Key {
                    id: key,
                    exact: key,
                }
            }
            _ => key_of(item, None, None),
        }
    }

    /// Everything but the user's messages.
    fn find_others(&mut self) {
        let is_sent =
            |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { .. });
        let mut times = HashMap::<&str, usize>::new();
        for said in &self.file {
            if let Some(id) = &said.id {
                *times.entry(id).or_default() += 1;
            }
        }
        let others = self.file.iter().filter(|said| said.id.is_none());
        let others: HashSet<_> = others
            .map(|said| std::mem::discriminant(said.item))
            .collect();
        // A message in pieces is one.
        let mut pieces = HashMap::<(&str, Option<usize>), usize>::new();
        let mut held: Vec<(Vec<usize>, Key)> = Vec::new();
        for (at, item) in self.chat.iter().enumerate() {
            if is_sent(item) {
                continue;
            }
            let Some(id) = self.ids[at].as_deref() else {
                if others.contains(&std::mem::discriminant(item)) {
                    held.push((vec![at], self.key_without_id(item)));
                }
                continue;
            };
            if words_of(item).is_some() {
                let window = self.windows[at].filter(|_| times.get(id).is_some_and(|n| *n > 1));
                if let Some(nth) = pieces.get(&(id, window)) {
                    held[*nth].0.push(at);
                    continue;
                }
                pieces.insert((id, window), held.len());
            }
            held.push((vec![at], Key { id: 0, exact: 0 }));
        }
        for (at, key) in &mut held {
            let Some(id) = self.ids[at[0]].as_deref() else {
                continue;
            };
            let words = self.words(at);
            let id = Some(id).filter(|id| times.contains_key(id) || words.is_none());
            *key = key_of(&self.chat[at[0]], id, words.as_deref());
        }
        let said = self.file.iter().enumerate();
        let said = said.filter(|(_, said)| !is_sent(said.item));
        let in_chat: HashSet<&str> = self.ids.iter().flatten().map(String::as_str).collect();
        let said: Vec<(usize, Key)> = said
            .map(|(at, said)| {
                let words = words_of(said.item);
                // A driver heard it under another id, but for an import.
                let is_known = |id: &&str| !said.unnamed || in_chat.contains(id);
                let id = said
                    .id
                    .as_deref()
                    .filter(|id| words.is_none() || is_known(id));
                match said.id {
                    None => (at, self.key_without_id(said.item)),
                    Some(_) => (at, key_of(said.item, id, words)),
                }
            })
            .collect();
        // The same where the chat has only what is left of it after a while.
        let cut: Vec<Option<u64>> = said
            .iter()
            .map(|(at, _)| {
                let said = &self.file[*at];
                let cut = trim::cut(stored::capped(said.item))?;
                Some(key_of(&cut, said.id.as_deref(), None).exact)
            })
            .collect();
        let says_the_same =
            |h: usize, s: usize| [Some(said[s].1.exact), cut[s]].contains(&Some(held[h].1.exact));
        let mut pairs = Vec::new();
        let mut left = vec![(0..held.len(), 0..said.len())];
        while let Some((of_chat, of_file)) = left.pop() {
            if of_chat.is_empty() || of_file.is_empty() {
                continue;
            }
            let exact = |key: &Key| key.exact;
            let is_here = |h: usize, s: usize| !self.is_elsewhere(held[h].0[0], said[s].0);
            let mut same = only_ones(&held, &said, (&of_chat, &of_file), exact, is_here);
            if same.is_empty() {
                let by_id = |key: &Key| key.id;
                let may_be = |h: usize, s: usize| self.may_be(held[h].0[0], said[s].0);
                same = only_ones(&held, &said, (&of_chat, &of_file), by_id, may_be);
            }
            if same.is_empty() {
                let likeness = |h: usize, s: usize| {
                    let (at, one) = (held[h].0[0], &held[h].1);
                    let (of, other) = (said[s].0, &said[s].1);
                    let here = u32::from(self.windows[at] == Some(self.file[of].turn));
                    if self.is_elsewhere(at, of) {
                        0
                    } else if says_the_same(h, s) {
                        8 + here
                    } else if one.id == other.id && self.may_be(at, of) && self.ids[at].is_some()
                        || self.file[of].unnamed
                            && !times.contains_key(self.ids[at].as_deref().unwrap_or_default())
                            && is_begun(&self.chat[at], self.file[of].item)
                    {
                        4 + here
                    } else {
                        0
                    }
                };
                pairs.extend(most_alike(of_chat, of_file, likeness));
                continue;
            }
            let (mut h, mut s) = (of_chat.start, of_file.start);
            for (next_h, next_s) in same {
                left.push((h..next_h, s..next_s));
                pairs.push((next_h, next_s));
                (h, s) = (next_h + 1, next_s + 1);
            }
            left.push((h..of_chat.end, s..of_file.end));
        }
        // Those that are in another order here and there.
        let (mut has, mut is) = (vec![false; held.len()], vec![false; said.len()]);
        for (h, s) in &pairs {
            (has[*h], is[*s]) = (true, true);
        }
        let mut by_id = HashMap::<u64, Vec<usize>>::new();
        for (s, (_, key)) in said.iter().enumerate().rev().filter(|(s, _)| !is[*s]) {
            by_id.entry(key.id).or_default().push(s);
        }
        let times_of = |keys: &mut dyn Iterator<Item = u64>| {
            let mut times = HashMap::<u64, usize>::new();
            keys.for_each(|key| *times.entry(key).or_default() += 1);
            times
        };
        let times_held = times_of(&mut held.iter().map(|(_, key)| key.exact));
        let times_said = times_of(&mut said.iter().map(|(_, key)| key.exact));
        for (h, (at, key)) in held.iter().enumerate().filter(|(h, _)| !has[*h]) {
            // Only these two say that.
            let is_only =
                [&times_held, &times_said].map(|times| times.get(&key.exact)) == [Some(&1); 2];
            let Some(all) = by_id.get_mut(&key.id).filter(|_| self.ids[at[0]].is_some()) else {
                continue;
            };
            let is_it = |s: &usize| {
                let is_exact = says_the_same(h, *s);
                let is_here = self.windows[at[0]] == Some(self.file[said[*s].0].turn);
                self.may_be(at[0], said[*s].0) || is_exact && (is_here || is_only)
            };
            if let Some(nth) = all.iter().rposition(is_it) {
                pairs.push((h, all.remove(nth)));
            }
        }
        for (h, s) in pairs {
            for at in &held[h].0 {
                self.taken[*at] = Some(said[s].0);
            }
            self.found[said[s].0].clone_from(&held[h].0);
        }
    }

    fn words(&self, pieces: &[usize]) -> Option<String> {
        let mut words = String::new();
        for at in pieces {
            hear_words(&mut words, words_of(&self.chat[*at])?);
        }
        Some(words)
    }

    /// Whether the chat is to have the file's item `said`: of a turn that is
    /// gone only if something is missing, and the chat has it. What has no id and
    /// may be one that the chat has is added once nothing is missing.
    fn is_shown(&self, said: usize) -> bool {
        let one = &self.file[said];
        if self.turns[one.turn].gone.is_some() {
            return !self.is_whole && !self.found[said].is_empty();
        }
        let may_be = |(held, taken): (&ConversationItem, &Option<usize>)| {
            taken.is_none() && std::mem::discriminant(held) == std::mem::discriminant(one.item)
        };
        self.is_whole
            || one.id.is_some()
            || !self.found[said].is_empty()
            || !self.chat.iter().zip(&self.taken).any(may_be)
    }

    /// The chat's result `held`, if the file's `item` has more of what was said.
    fn more_said(&self, held: usize, item: &ConversationItem) -> Option<ConversationItem> {
        let (mut held, all) = (self.chat[held].clone(), item);
        let ConversationItem::ToolResult { content, .. } = &mut held else {
            return None;
        };
        let ConversationItem::ToolResult { content: all, .. } = all else {
            return None;
        };
        has_more(all, content).then(|| content.clone_from(all))?;
        Some(held)
    }

    /// The file's item `said` as the chat is to have it.
    fn entry(&self, said: usize) -> Entry {
        let (item, found) = (self.file[said].item, &self.found[said]);
        let Some(&first) = found.first() else {
            return Entry::New(Box::new(item.clone()));
        };
        if let Some(all) = self.more_said(first, item) {
            return Entry::New(Box::new(all));
        }
        let Some((whole, mut words)) = words_of(item).zip(self.words(found)) else {
            return Entry::Held(first);
        };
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

    /// Where the items go that only the chat has. `is_all`: what it says it lacks
    /// is there, if the file is whole.
    fn spots(&self, is_all: bool) -> HashMap<Spot, Vec<usize>> {
        let is_sent = |at: usize| matches!(self.chat[at], ConversationItem::UserMessage { .. });
        let mut spots = HashMap::<Spot, Vec<usize>>::new();
        // What both have next, and whether a message of the user's is among
        // what they both have after it.
        let mut next = vec![(None, false); self.chat.len() + 1];
        for at in (0..self.chat.len()).rev() {
            next[at] = match self.taken[at] {
                Some(said) => (Some(said), next[at + 1].1 || is_sent(at)),
                None => next[at + 1],
            };
        }
        let (mut spot, mut before) = (None, None);
        // Those with nothing before them go with the next one that says where it
        // belongs.
        let mut first_ones = Vec::new();
        let taken = self.taken.iter().zip(self.chat).zip(&self.ids);
        let taken = taken.filter(|((taken, _), id)| taken.is_some() && id.is_some());
        let taken = taken.map(|((_, item), id)| key_of(item, id.as_deref(), None).exact);
        let taken: HashSet<u64> = taken.collect();
        // What an engine that stopped added again. The file has it once.
        let is_twice = |at: usize| {
            let item = &self.chat[at];
            let id = self.ids[at].as_deref();
            let is_it = || taken.contains(&key_of(item, id, None).exact);
            id.is_some() && words_of(item).is_none() && !is_counted(item) && is_it()
        };
        // The same of an answer that the file has without an id: the chat has it
        // from there, and then its driver was told of it.
        let is_told_again = |at: usize| {
            let Some(words) = words_of(&self.chat[at]).map(str::trim) else {
                return false;
            };
            let is_from_file = |(said, found): (&Said<'_>, &Vec<usize>)| {
                said.unnamed
                    && Some(said.turn) == self.windows[at]
                    && words_of(said.item).is_some_and(|said| said.trim() == words)
                    && matches!(found[..], [held] if held < at && self.ids[held] == said.id)
            };
            self.ids[at].is_some() && self.file.iter().zip(&self.found).any(is_from_file)
        };
        for (at, item) in self.chat.iter().enumerate() {
            if let Some(said) = self.taken[at] {
                if !first_ones.is_empty() {
                    let first = Spot::BeforeTurn(self.file[said].turn);
                    spots.entry(first).or_default().append(&mut first_ones);
                }
                (spot, before) = (Some(Spot::After(said)), Some(said));
                continue;
            }
            let says_it_lacks = |item: &ConversationItem| matches!(item, ConversationItem::AssistantNotice { text, .. } if text.contains(MISSING));
            let goes = || is_all && says_it_lacks(item) || is_twice(at) || is_told_again(at);
            if self.is_whole && goes() {
                continue;
            }
            let (next, is_passed) = next[at];
            let here = (is_sent(at) && !is_passed).then(|| self.spot(at, before, None));
            if here.is_some_and(|here| self.is_last(here)) {
                // It waits for its turn.
                spot = Some(Spot::Last);
            } else if here.is_some() {
                spot = here;
            } else if is_sent(at) || self.ids[at].is_some() && spot != Some(Spot::Last) {
                spot = Some(self.spot(at, before, next));
            }
            first_ones.push(at);
            if let Some(spot) = spot {
                spots.entry(spot).or_default().append(&mut first_ones);
            }
        }
        spots.entry(Spot::Last).or_default().append(&mut first_ones);
        spots
    }

    /// Whether nothing is said behind this spot.
    fn is_last(&self, spot: Spot) -> bool {
        let turn = match spot {
            Spot::LastOf(turn) => turn + 1,
            Spot::BeforeTurn(turn) => turn,
            Spot::Last => self.turns.len(),
            Spot::Before(_) | Spot::After(_) => return false,
        };
        self.turns[turn..].iter().all(|turn| turn.items.is_empty())
    }

    /// Where the item `at` of the chat goes that the file does not have, between
    /// these two that it has.
    fn spot(&self, at: usize, before: Option<usize>, next: Option<usize>) -> Spot {
        let turn = |said: Option<usize>| said.map(|said| self.file[said].turn);
        let (first, last) = (turn(before), turn(next));
        let is_words = words_of(&self.chat[at]).is_some();
        if let Some(before) = before.filter(|_| first == last && !is_words) {
            return Spot::After(before);
        }
        let Some(end) = last.or(self.turns.len().checked_sub(1)) else {
            return Spot::Last;
        };
        let said_at = time_of(&self.chat[at]);
        let began = |turn: usize| self.turns[turn].began_at();
        let is_later = |of: Option<OffsetDateTime>| {
            let (of, at) = of.zip(said_at)?;
            Some(is_after(of, at))
        };
        let after = first.map_or(0, |turn| turn + 1);
        let in_turn = (after..=end)
            .rev()
            .find(|turn| is_later(began(*turn)) == Some(false));
        let in_turn = match in_turn.or(first) {
            Some(turn) if Some(turn) == last && first != last => {
                return Spot::Before(next.expect("of that turn"));
            }
            Some(turn) => turn,
            None if is_later(began(after)) == Some(true) => return Spot::BeforeTurn(after),
            None if last.is_some() || said_at.is_some() => {
                return Spot::BeforeTurn(last.unwrap_or(0));
            }
            None => end,
        };
        // An answer that Codex gave up, and then began again. The rows that a
        // fork copied from before have the time of that.
        let is_copied = is_later(began(in_turn)) == Some(true);
        let begun_again = |(_, said): &(usize, &Said<'_>)| {
            said.turn == in_turn
                && (words_of(said.item).is_some()
                    || matches!(said.item, ConversationItem::ToolUse { .. }))
                && is_later(time_of(said.item)) == Some(true)
        };
        let behind = before.map_or(0, |before| before + 1);
        let mut later = self.file.iter().enumerate().skip(behind);
        let again = later.find(begun_again).filter(|_| is_words && !is_copied);
        let again = again.map(|(said, _)| said);
        match next.filter(|_| first == last) {
            Some(next) => Spot::Before(again.map_or(next, |said| said.min(next))),
            None => again.map_or(Spot::LastOf(in_turn), Spot::Before),
        }
    }

    /// Whether the chat's item `at`, which is in a part that was taken back in
    /// `turn`, stays: it is from after that, or the file never had it.
    fn stays(&self, turn: usize, at: usize) -> bool {
        let Some(gone) = self.turns[turn].gone.as_ref().filter(|_| self.is_whole) else {
            return true;
        };
        let item = &self.chat[at];
        let gone = gone.as_deref().and_then(super::codex_file::time_in);
        matches!(item, ConversationItem::UserMessage { .. })
            || gone.is_some_and(|gone| time_of(item).is_some_and(|at| is_after(at, gone)))
    }
}

/// The file's times have no more than milliseconds.
fn is_after(one: OffsetDateTime, other: OffsetDateTime) -> bool {
    let millis = |at: OffsetDateTime| at.unix_timestamp_nanos() / 1_000_000;
    millis(one) > millis(other)
}

/// A part of what the chat has, and of what the file has.
type Parts<'a> = (&'a Range<usize>, &'a Range<usize>);

/// Of what both have once by `key` in these parts, the most that is in the same
/// order in both.
fn only_ones(
    held: &[(Vec<usize>, Key)],
    said: &[(usize, Key)],
    (of_chat, of_file): Parts<'_>,
    key: impl Fn(&Key) -> u64,
    may_be: impl Fn(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut there = HashMap::<u64, [(usize, usize); 2]>::new();
    for h in of_chat.clone() {
        let [one, _] = there.entry(key(&held[h].1)).or_default();
        *one = (one.0 + 1, h);
    }
    for s in of_file.clone() {
        if let Some([_, one]) = there.get_mut(&key(&said[s].1)) {
            *one = (one.0 + 1, s);
        }
    }
    let mut pairs: Vec<_> = there
        .into_values()
        .filter(|[h, s]| (h.0, s.0) == (1, 1) && may_be(h.1, s.1))
        .map(|[h, s]| (h.1, s.1))
        .collect();
    pairs.sort_unstable();
    // For each length of a row that goes up, the one that ends first.
    let (mut ends, mut before): (Vec<usize>, Vec<Option<usize>>) = Default::default();
    for (nth, (_, s)) in pairs.iter().enumerate() {
        let at = ends.partition_point(|end| pairs[*end].1 < *s);
        before.push(at.checked_sub(1).map(|at| ends[at]));
        ends.truncate(ends.len().max(at));
        match ends.get_mut(at) {
            Some(end) => *end = nth,
            None => ends.push(nth),
        }
    }
    let mut next = ends.last().copied();
    let mut all = Vec::new();
    while let Some(nth) = next {
        all.push(pairs[nth]);
        next = before[nth];
    }
    all.reverse();
    all
}

/// Two parts with more pairs than this are not compared one with all.
const MANY: usize = 4_000_000;

/// The pairs of the two parts, in the same order in both, that are the most
/// alike.
fn most_alike(
    of_chat: Range<usize>,
    of_file: Range<usize>,
    likeness: impl Fn(usize, usize) -> u32,
) -> Vec<(usize, usize)> {
    let (rows, columns) = (of_chat.len(), of_file.len());
    let mut pairs = Vec::new();
    if rows.saturating_mul(columns) > MANY {
        let mut from = of_file.start;
        for h in of_chat {
            if let Some(s) = (from..of_file.end).find(|s| likeness(h, *s) > 0) {
                pairs.push((h, s));
                from = s + 1;
            }
        }
        return pairs;
    }
    let width = columns + 1;
    let mut best = vec![0; (rows + 1) * width];
    for h in (0..rows).rev() {
        for s in (0..columns).rev() {
            let alike = likeness(of_chat.start + h, of_file.start + s);
            let both = best[(h + 1) * width + s + 1] + alike;
            let one = best[(h + 1) * width + s].max(best[h * width + s + 1]);
            best[h * width + s] = one.max(if alike > 0 { both } else { 0 });
        }
    }
    let (mut h, mut s) = (0, 0);
    while h < rows && s < columns {
        let here = best[h * width + s];
        let alike = likeness(of_chat.start + h, of_file.start + s);
        if alike > 0 && here == best[(h + 1) * width + s + 1] + alike {
            pairs.push((of_chat.start + h, of_file.start + s));
            (h, s) = (h + 1, s + 1);
        } else if here == best[(h + 1) * width + s] {
            h += 1;
        } else {
            s += 1;
        }
    }
    pairs
}

/// `chat`, all it has behind its place, as it is to be for `turns`; and how
/// many of it are of turns that are over by now; and the message it ends with if
/// the file does not have that. `is_all`: nothing is before its place.
fn in_order(
    chat: &[ConversationItem],
    turns: &[Turn],
    (is_all, is_whole): (bool, bool),
) -> (Vec<Entry>, usize, Option<String>) {
    let matching = Matching::new(chat, turns, is_whole);
    let mut spots = matching.spots(is_all);
    let (mut all, mut over) = (Vec::new(), 0);
    // Behind the last one that the file has. What only the chat has may be of a
    // later turn, which the file will have.
    let mut proven = 0;
    let mut held = |all: &mut Vec<Entry>, turn: Option<usize>, spot: Spot| {
        let there = spots.remove(&spot).unwrap_or_default().into_iter();
        let there = there.filter(|at| turn.is_none_or(|turn| matching.stays(turn, *at)));
        all.extend(there.map(Entry::Held));
    };
    let mut said = 0;
    for (nth, turn) in turns.iter().enumerate() {
        held(&mut all, None, Spot::BeforeTurn(nth));
        for _ in &turn.items {
            held(&mut all, Some(nth), Spot::Before(said));
            if matching.is_shown(said) {
                all.push(matching.entry(said));
                proven = all.len();
            }
            held(&mut all, Some(nth), Spot::After(said));
            said += 1;
        }
        held(&mut all, Some(nth), Spot::LastOf(nth));
        if turn.over.is_some() && turn.gone.is_none() {
            over = proven;
        }
    }
    held(&mut all, None, Spot::Last);
    let writing = all.iter().rev().find_map(|entry| match entry {
        Entry::Held(at) if matches!(chat[*at], ConversationItem::UserMessage { .. }) => None,
        Entry::Held(at) if chat[*at].linked().is_some() => None,
        Entry::Held(at) => Some(*at),
        Entry::New(_) => Some(usize::MAX),
    });
    let writing = writing.filter(|at| matching.taken.get(*at) == Some(&None));
    let writing = writing.filter(|at| words_of(&chat[*at]).is_some());
    (all, over, writing.and_then(|at| matching.ids[at].clone()))
}
