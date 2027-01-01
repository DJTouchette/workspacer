//! A provider's file of a chat: reading from it what the saved chat lacks.
//!
//! A provider keeps a file of its own of every conversation (Claude's
//! transcript, Codex's rollout), and the conversation can go on in there
//! without this engine: before it saved chats, in a terminal, in another
//! program, while the engine was off. This is the one way what is only in the
//! file gets into the chat, once and in order. The chat is never rebuilt from
//! it: what the chat has stays, also when the file is gone or cut.
//!
//! Two callers feed a [`Joining`] the file's lines and put what it gives
//! where it belongs: [`super::import`] into the store, for a session that is
//! not running, and [`super::tail`] into the live log of a terminal session.
//!
//! How an item is known to be there already, from the cheapest answer on:
//!
//! 1. The chat holds the file up to a [`FilePlace`]: reading goes on there.
//! 2. The chat holds everything up to a record it names ([`Place::tip`]): the
//!    last one a driver heard while the agent ran, or the one a fork was made
//!    at. Whatever is before it in any file was heard, or is not to be shown.
//! 3. The provider's own id of it ([`super::stored::source_of`]).
//!
//! What is new goes where the file has it: behind what was read before it
//! ([`Gained::after`]). Mostly that is the chat's end. But of a call that only
//! the file tells of, the chat may have the answer already.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::stored::source_of;
use super::{ConversationItem, ConversationStore};
use crate::session::launch_preamble::SEPARATOR;

/// A provider's way of reading its file, one line at a time. The whole file
/// is looked over first, so that `read` can know what comes after a line.
pub trait FileReader: Send + Sync {
    /// A line of what is there now, the line ending at the byte `end`. The
    /// [`record_id`] of its record, if it has one.
    fn look_over(&mut self, line: &[u8], end: u64) -> Option<u64>;
    /// That was all of it.
    fn looked_over(&mut self) {}
    /// Where the lines before `from` end that were taken back there, and are
    /// not any more: that branch went on later.
    fn came_back(&self, _from: u64) -> HashSet<u64> {
        HashSet::new()
    }
    /// What the line says. Lines the chat holds already are not read, unless
    /// [`Self::reads_all`]; lines written since are read without a look.
    fn read(&mut self, line: &[u8], end: u64) -> Record;
    /// Every line has to be read, for what later ones mean.
    fn reads_all(&self) -> bool {
        false
    }
}

/// One line of a provider's file.
#[derive(Default)]
pub struct Record {
    pub id: Option<u64>,
    pub items: Vec<ConversationItem>,
    /// With this record the user went back to before the first of these earlier
    /// messages that is in the chat. None is told of again with a later record.
    pub took_back: Vec<TakenBack>,
    /// What a driver hears of it has other ids: the provider keeps none and the
    /// reader made these up, or it is a message that was not sent under this.
    pub unnamed: bool,
    /// It follows what was taken back: that is in the chat again too.
    pub brings_back: bool,
    /// What the line says after `items`, where that can be a whole other file:
    /// read as it is asked for, a part at a time.
    pub rest: Option<Rest>,
}

pub type Rest = Box<dyn Iterator<Item = Vec<ConversationItem>> + Send + Sync>;

/// A message a rewind took back: everything from it on goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenBack {
    pub uuid: String,
    /// When it was sent, if it may be a command: that has no id in the chat.
    pub at: Option<String>,
}

/// A record's id as it is stored in a chat's cursor (FNV-1a: it must not
/// change between versions).
pub fn record_id(id: &str) -> u64 {
    hash(id.as_bytes())
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// How much of the provider's files a chat holds, saved with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Place {
    /// The last record the chat holds, whichever file it is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tip: Option<u64>,
    /// The same of other files, which the conversation left since.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) left: Vec<u64>,
    /// How many items it had when a driver heard that one: what came after may
    /// be in the file under other ids (see [`Record::unnamed`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) at: Option<u64>,
    /// Messages sent into a running turn were looked for in the files up to
    /// this item (see [`Held::steered`])...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sent: Option<u64>,
    /// ...and of those after it, these were found, or came from there.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) found: Vec<u64>,
    /// The file it was last read from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) file: Option<FilePlace>,
    /// The others it was read from: a session can have many, go back to one,
    /// and have more of each (see [`Self::in_file`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) others: Vec<FilePlace>,
}

impl Place {
    pub(super) fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// The file was read to its end, and the chat has what it said, up to its
    /// item `last`: a message the file does not have by now never got there.
    pub(super) fn all_found(&mut self, last: u64) {
        self.sent = Some(last);
        self.found.clear();
    }

    pub(super) fn files(&self) -> impl Iterator<Item = &FilePlace> {
        self.file.iter().chain(&self.others)
    }

    /// How far the chat holds the file at `path`, whatever that was called
    /// then. An error is one that cannot be opened.
    pub(super) fn in_file(&self, path: &Path) -> std::io::Result<Option<&FilePlace>> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let known = self.files().filter(|place| place.is_in(&mut file, len));
        Ok(known.max_by_key(|place| place.end))
    }

    /// Whether the file at `path` is as it was when it was last read. An
    /// error is one that cannot be opened.
    pub(super) fn has_all_of(&self, path: &Path) -> std::io::Result<bool> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        Ok(self
            .files()
            .any(|place| place.seen == len && place.is_in(&mut file, len)))
    }

    /// The driver's agent goes on in another file.
    pub(super) fn leaves_file(&mut self) {
        let left = self.tip.take();
        self.left.retain(|tip| Some(*tip) != left);
        self.left.extend(left);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct FilePlace {
    /// Everything up to this byte is in the chat, or was left out of it.
    pub(super) end: u64,
    /// What stands where the file begins, and just before `end`. The records
    /// there have ids and times, so this tells the same file, moved or copied,
    /// from any other.
    before: u64,
    /// How long the file was then, if it was read to its end: as long as it
    /// is now, nothing is new.
    pub(super) seen: u64,
    /// The message or thought it is in the middle of, by its id, and how much
    /// of it was before `end`, in characters that are no white space. The last
    /// one of each.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) within: Vec<(u64, usize)>,
    /// An import got as far as this, and has more to read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) part: bool,
}

/// This much of the beginning, and before a place, says whether the file is
/// still the same one.
const BEFORE: u64 = 512;

fn before(file: &mut std::fs::File, end: u64) -> std::io::Result<u64> {
    let mut bytes = Vec::with_capacity(2 * BEFORE as usize);
    for start in [0, end.saturating_sub(BEFORE)] {
        file.seek(SeekFrom::Start(start))?;
        file.take(BEFORE.min(end - start)).read_to_end(&mut bytes)?;
    }
    Ok(hash(&bytes))
}

impl FilePlace {
    /// The place `end` in the file at `path`, which is `seen` bytes long.
    pub(super) fn at(path: &Path, end: u64, seen: u64) -> std::io::Result<Self> {
        let mut file = std::fs::File::open(path)?;
        Ok(Self {
            end,
            before: before(&mut file, end)?,
            seen,
            within: Vec::new(),
            part: false,
        })
    }

    /// Whether `file`, `len` bytes long, goes on from here.
    fn is_in(&self, file: &mut std::fs::File, len: u64) -> bool {
        self.end > 0
            && self.end <= len
            && before(file, self.end).is_ok_and(|before| before == self.before)
    }
}

/// What a chat holds, for telling what of a file is new.
#[derive(Default)]
pub(super) struct Held {
    /// The ids of its items ([`source_of`]), as [`record_id`]s, and how many
    /// have each.
    known: HashMap<u64, u32>,
    /// What its last messages say, by the same ids, as [`hear_words`] keeps it.
    /// One of them may have been cut short, by the agent's end.
    pub(super) last_words: HashMap<u64, String>,
    /// Messages sent into a running turn that no file is known to have yet: a
    /// CLI may write them under a uuid of its own.
    steered: Vec<Steered>,
    /// What was said since its tip (see [`Place::at`]).
    since: Vec<Said>,
    /// Where its last items are, by their ids: those that are not known to be
    /// all there is of the files up to them.
    pub(super) order: HashMap<u64, usize>,
}

/// One message or thought: its first item without its text, and its text. An
/// agent's is as [`hear_words`] keeps it.
struct Said {
    item: ConversationItem,
    text: String,
}

/// The ids of a message sent into a running turn, and of its text.
struct Steered {
    source: u64,
    text: u64,
}

/// How many of a chat's last items [`Held::last_words`] are taken from.
pub(super) const LAST_WORDS: usize = 200;

impl Held {
    /// Take in the ids of the chat's items.
    pub(super) fn know(&mut self, ids: impl IntoIterator<Item = String>) {
        for id in ids {
            *self.known.entry(record_id(&id)).or_default() += 1;
        }
    }

    /// Take in what the chat's last items say.
    pub(super) fn hear(&mut self, items: &[ConversationItem]) {
        for item in items {
            let Some(id) = source_of(item).map(|id| record_id(&id)) else {
                continue;
            };
            if let Some(text) = words_of(item) {
                hear_words(self.last_words.entry(id).or_default(), text);
            }
        }
    }

    /// Take in what the chat has since its tip.
    pub(super) fn heard_since(&mut self, items: &[ConversationItem]) {
        for item in items {
            if let ConversationItem::UserMessage { text, .. } = item {
                let (item, text) = (item.clone(), text.clone());
                self.since.push(Said { item, text });
            } else if let (Some(words), Some(id)) = (words_of(item), source_of(item)) {
                let before = self.since.iter().position(|said| {
                    let known = source_of(&said.item);
                    known.as_ref() == Some(&id)
                });
                let at = before.unwrap_or_else(|| {
                    let (item, text) = (item.clone(), String::new());
                    self.since.push(Said { item, text });
                    self.since.len() - 1
                });
                hear_words(&mut self.since[at].text, words);
            }
        }
    }

    /// Whether `item`, which has no id of the provider's, was heard since the
    /// chat's tip. It is left with the id it has there, and what of it is not
    /// there. Of two that say the same, each is found once.
    fn said_since(&mut self, item: &mut ConversationItem) -> Option<Said> {
        let found = self.since.iter_mut().enumerate().find_map(|(ix, said)| {
            match (&mut *item, &said.item) {
                (
                    ConversationItem::UserMessage { text, .. },
                    ConversationItem::UserMessage { .. },
                ) => {
                    // Sent behind the instructions of its session.
                    let (sent, said) = (text.trim(), said.text.trim());
                    let before = sent.strip_suffix(said)?;
                    (before.is_empty() || before.ends_with(SEPARATOR)).then_some(ix)
                }
                (
                    ConversationItem::AssistantText {
                        text, message_id, ..
                    },
                    ConversationItem::AssistantText {
                        message_id: known, ..
                    },
                ) => {
                    *text = rest_of(&mut said.text.clone(), text)?;
                    message_id.clone_from(known);
                    Some(ix)
                }
                (
                    ConversationItem::Reasoning { text, item_id, .. },
                    ConversationItem::Reasoning { item_id: known, .. },
                ) => {
                    *text = rest_of(&mut said.text.clone(), text)?;
                    item_id.clone_from(known);
                    Some(ix)
                }
                _ => None,
            }
        });
        found.map(|ix| self.since.remove(ix))
    }

    /// Take in a message, if it was sent into a running turn.
    pub(super) fn sent(&mut self, item: &ConversationItem) {
        let ConversationItem::UserMessage {
            uuid: None,
            receipt_uuid: Some(receipt),
            text,
            ..
        } = item
        else {
            return;
        };
        self.steered.push(Steered {
            source: record_id(&format!("u:{receipt}")),
            text: record_id(text.trim()),
        });
    }
}

/// Whether the call that `item` is, or answers, has an id that a model counted
/// up itself (`call_0`, `functions.Bash:3`), and may use for the next one too.
fn is_counted(item: &ConversationItem) -> bool {
    let (ConversationItem::ToolUse { id, .. }
    | ConversationItem::ToolResult {
        tool_use_id: id, ..
    }) = item
    else {
        return false;
    };
    let name = id.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = id.len() - name.len();
    let apart = !name.ends_with(|c: char| c.is_ascii_alphanumeric());
    (1..=4).contains(&digits) && apart && !name.contains(|c: char| c.is_ascii_digit())
}

fn words_of(item: &ConversationItem) -> Option<&str> {
    match item {
        ConversationItem::AssistantText { text, .. } | ConversationItem::Reasoning { text, .. } => {
            Some(text)
        }
        _ => None,
    }
}

/// Add `text` to `held`, which has no white space but at its end.
fn hear_words(held: &mut String, text: &str) {
    held.truncate(held.trim_end().len());
    held.extend(text.chars().filter(|c| !c.is_whitespace()));
    held.push_str(&text[text.trim_end().len()..]);
}

/// `whole` without what `held` (see [`hear_words`]) has of it already; `held`
/// is left with what it says beyond `whole`. `None` where they do not say the
/// same: the chat's words stand.
pub(super) fn rest_of(held: &mut String, whole: &str) -> Option<String> {
    let mut had = held.trim_end().chars();
    let mut after = 0;
    for (at, c) in whole.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        match had.next() {
            Some(h) if h == c => after = at + c.len_utf8(),
            Some(_) => return None,
            None => {
                let mut rest = &whole[after..];
                if after > 0 {
                    for c in held[held.trim_end().len()..].chars() {
                        rest = rest.strip_prefix(c).unwrap_or(rest);
                    }
                }
                let rest = rest.to_owned();
                held.clear();
                return Some(rest);
            }
        }
    }
    let left = held.trim_end().len() - had.as_str().len();
    held.drain(..left);
    Some(String::new())
}

impl ConversationStore {
    /// The [`record_id`]s of what the chat of `session_id` has of the files it
    /// was last read from (blocking).
    pub fn records_held(
        &self,
        session_id: &str,
        reader: impl Fn() -> Box<dyn FileReader>,
    ) -> HashSet<u64> {
        let mut held = HashSet::new();
        let place = self.saved_place(session_id).unwrap_or_default();
        for path in self.idle.paths(session_id).unwrap_or_default() {
            let Ok(Some(known)) = place.in_file(&path) else {
                continue;
            };
            let mut reader = reader();
            let read = for_each_line(&path, 0, known.end, |line, end| {
                held.extend(reader.look_over(line, end));
                true
            });
            if let Err(err) = read {
                tracing::warn!(?err, session = %session_id, "what a chat has of its transcript could not be read");
            }
        }
        held
    }

    /// What the chat lacks of `whole`, a part of the message `id` it is still in:
    /// text, or thinking. `done`: how much of the message was before that part,
    /// in characters that are no white space. And whether the chat has any of
    /// this part.
    pub fn rest_of_message(
        &self,
        session_id: &str,
        id: &str,
        text: bool,
        done: usize,
        whole: &str,
    ) -> (String, bool) {
        let Some(log) = self.logs.get(session_id) else {
            return (whole.to_owned(), false);
        };
        let recent = log.items.len().saturating_sub(super::RECENT_SCAN);
        let of_it = log.items[recent..].iter().filter_map(|item| match item {
            ConversationItem::AssistantText {
                text: said,
                message_id: Some(message),
                ..
            } if text && message == id => Some(said),
            ConversationItem::Reasoning {
                item_id,
                text: said,
                ..
            } if !text && item_id.split(':').next() == Some(id) => Some(said),
            _ => None,
        });
        let mut held = String::new();
        of_it.for_each(|said| hear_words(&mut held, said));
        let mut held: String = held.chars().skip(done).collect();
        let begun = !held.trim().is_empty();
        (rest_of(&mut held, whole).unwrap_or_default(), begun)
    }
}

/// Where in a file the chat's [`Place`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tip {
    /// The chat holds everything before this byte.
    Before(u64),
    /// It is not in this file: only ids tell.
    Elsewhere,
}

/// A chat and a file of it, being brought together.
pub(super) struct Joining {
    reader: Box<dyn FileReader>,
    held: Held,
    tip: Tip,
    /// Everything before this byte was read before.
    from: u64,
    /// But the chat lacks these ([`FileReader::came_back`]).
    back: HashSet<u64>,
    /// The next reading is to start here for the sake of others like them.
    again: Option<u64>,
    /// The last record read, and where it ended.
    last: Option<u64>,
    pub(super) end: u64,
    /// [`FilePlace::within`], here and where it began.
    within: Vec<(u64, usize)>,
    began_within: Vec<(u64, usize)>,
    /// The last record of this file that the chat held.
    named: Option<u64>,
    /// [`Place::tip`], if it is of another file, and those of the others.
    ends_in: Option<u64>,
    left: Vec<u64>,
    /// The chat lacked something of this file.
    adds: bool,
    /// [`Place::others`], seen from here.
    others: Vec<FilePlace>,
    /// [`Place::at`] then.
    at: Option<u64>,
    /// [`Place::sent`] and [`Place::found`].
    sent: Option<u64>,
    found: Vec<u64>,
    /// The start of a file that is not known to be the chat's yet, up to its
    /// first item with an id: whether the chat has that one decides over those
    /// before it. With where they begin.
    undecided: Option<(u64, Vec<ConversationItem>)>,
    /// The last item with an id was one the chat has. One without an id goes
    /// the way of the item before it.
    with_known: bool,
    /// The last line read says more than was taken from it yet.
    rest: Option<Unsaid>,
    /// Of what was read, what stands last in the chat ([`Held::order`]), by
    /// its id. Nothing of the file stands behind [`END`].
    after: Option<(usize, u64)>,
}

/// The chat's end, in [`Joining::after`].
const END: usize = usize::MAX;

/// The [`Record::rest`] of a line, which the chat is not past before that is
/// in it too.
struct Unsaid {
    parts: Rest,
    heard: bool,
    /// Where the line begins, and [`Joining::last`] and [`Joining::within`]
    /// there.
    from: u64,
    last: Option<u64>,
    within: Vec<(u64, usize)>,
}

/// What a line adds to the chat.
#[derive(Default)]
pub(super) struct Gain {
    pub(super) items: Vec<Gained>,
    pub(super) took_back: Vec<TakenBack>,
}

/// An item the chat lacks.
#[derive(Debug)]
pub(super) struct Gained {
    pub(super) item: ConversationItem,
    /// The [`record_id`] of the item there that it stands behind, or else it
    /// is the last.
    pub(super) after: Option<u64>,
    /// It is the rest of that one.
    pub(super) in_part: bool,
}

impl From<ConversationItem> for Gained {
    fn from(item: ConversationItem) -> Self {
        Self {
            item,
            after: None,
            in_part: false,
        }
    }
}

impl Gain {
    pub(super) fn is_nothing(&self) -> bool {
        self.items.is_empty() && self.took_back.is_empty()
    }
}

impl Joining {
    /// Look over the file at `path` as it is now. Reading it is to start at
    /// the byte [`Self::start`].
    pub(super) fn begin(
        path: &Path,
        mut reader: Box<dyn FileReader>,
        place: &Place,
        mut held: Held,
    ) -> std::io::Result<Self> {
        held.steered
            .retain(|sent| !place.found.contains(&sent.source));
        let known = place.in_file(path)?;
        let len = std::fs::metadata(path)?.len();
        let mut file = std::fs::File::open(path)?;
        let others = place.files().filter(|other| other.end > 0);
        let others = others.filter(|other| !other.is_in(&mut file, len));
        let others = others.cloned().collect();
        let from = known.map_or(0, |place| place.end);
        let within = known.map_or(Vec::new(), |place| place.within.clone());
        for (id, before) in &within {
            if let Some(words) = held.last_words.get_mut(id) {
                *words = words.chars().skip(*before).collect();
            }
        }
        let (mut tip, mut named) = (None, None);
        let (mut ends_in, mut left) = (place.tip, place.left.clone());
        for_each_line(path, 0, len, |line, end| {
            if let Some(id) = reader.look_over(line, end) {
                let before = left.len();
                left.retain(|tip| *tip != id);
                let ends = ends_in.take_if(|tip| *tip == id).is_some();
                if ends || left.len() < before {
                    (tip, named) = (Some(end), Some(id));
                }
            }
            true
        })?;
        reader.looked_over();
        let tip = match tip {
            Some(tip) => Tip::Before(tip.max(from)),
            None if from > 0 && place.tip.is_none() => Tip::Before(from),
            None => Tip::Elsewhere,
        };
        let back = reader.came_back(from);
        let undecided = tip == Tip::Elsewhere && !held.known.is_empty();
        Ok(Self {
            reader,
            held,
            tip,
            from,
            back,
            again: None,
            last: None,
            end: from,
            within: within.clone(),
            began_within: within,
            named,
            ends_in,
            left,
            others,
            adds: false,
            at: place.at,
            sent: place.sent,
            found: place.found.clone(),
            undecided: undecided.then(|| (from, Vec::new())),
            with_known: matches!(tip, Tip::Before(tip) if tip > from),
            rest: None,
            after: None,
        })
    }

    pub(super) fn start(&self) -> u64 {
        if self.reader.reads_all() || !self.back.is_empty() {
            0
        } else {
            self.from
        }
    }

    /// The next line, ending at the byte `end`. While there
    /// [is more](Self::has_more) of it, that comes before the next one.
    pub(super) fn read(&mut self, line: &[u8], end: u64) -> Gain {
        let record = self.reader.read(line, end);
        if end <= self.from {
            let back = self.back.contains(&end).then_some(record.items);
            let items = back.into_iter().flatten();
            let items: Vec<Gained> = items
                .filter_map(|item| self.lacking(item, false, record.unnamed))
                .map(|(item, _)| item.into())
                .collect();
            self.adds |= !items.is_empty();
            return Gain {
                items,
                took_back: Vec::new(),
            };
        }
        if record.brings_back {
            self.again = self.again.or(Some(self.end));
        }
        let heard = matches!(self.tip, Tip::Before(tip) if end <= tip);
        if !heard && matches!(self.tip, Tip::Before(_)) {
            // The first line after what the chat holds.
            self.tip = Tip::Elsewhere;
            self.with_known = false;
        }
        self.rest = record.rest.map(|parts| Unsaid {
            parts,
            heard,
            from: self.end,
            last: self.last,
            within: self.within.clone(),
        });
        self.end = end;
        self.last = record.id.or(self.last);
        let (items, had) = self.say(record.items, heard, record.unnamed);
        let mut took_back = record.took_back;
        // Where the chat has the message that did it, it went back then.
        if heard || had && record.id.is_some() {
            took_back.clear();
        }
        self.adds |= !took_back.is_empty();
        Gain { items, took_back }
    }

    pub(super) fn has_more(&self) -> bool {
        self.rest.is_some()
    }

    /// The next part of the line last read.
    pub(super) fn more(&mut self) -> Gain {
        let mut gain = Gain::default();
        if let Some(mut rest) = self.rest.take() {
            if let Some(items) = rest.parts.next() {
                gain.items = self.say(items, rest.heard, false).0;
                self.rest = Some(rest);
            }
        }
        gain
    }

    /// What the chat lacks of `items`, and whether it has any of them.
    fn say(
        &mut self,
        said: Vec<ConversationItem>,
        heard: bool,
        unnamed: bool,
    ) -> (Vec<Gained>, bool) {
        let known = |item: &ConversationItem| {
            let id = source_of(item).filter(|_| !is_counted(item));
            id.is_some_and(|id| self.held.known.contains_key(&record_id(&id)))
        };
        // Up to the last one the chat has, nothing of a record is new.
        let had = said.iter().rposition(known).map_or(0, |ix| ix + 1);
        let mut items = Vec::new();
        for (ix, item) in said.into_iter().enumerate() {
            self.now_within(&item);
            if let Some((_, first)) = &mut self.undecided {
                if source_of(&item).is_none() {
                    first.push(item);
                    continue;
                }
            }
            let new = self.lacking(item, heard || ix + 1 < had, unnamed);
            if let Some((_, first)) = self.undecided.take() {
                if !self.with_known {
                    items.extend(first.into_iter().map(Gained::from));
                }
            }
            items.extend(new.map(|(item, in_part)| self.placed(item, in_part)));
        }
        self.adds |= !items.is_empty();
        (items, had > 0)
    }

    /// `item`, which the chat lacks, or lacks a part of (`in_part`), with its
    /// place there.
    fn placed(&mut self, item: ConversationItem, in_part: bool) -> Gained {
        let id = source_of(&item).map(|id| record_id(&id));
        if in_part {
            let after = id.filter(|id| self.held.order.contains_key(id));
            return Gained {
                item,
                after,
                in_part,
            };
        }
        let after = self.after.map(|(_, id)| id);
        match (&item, id) {
            // Somebody went on here: all the chat has is from before.
            (ConversationItem::UserMessage { .. }, id) => {
                self.after = Some((END, id.unwrap_or_default()));
                return item.into();
            }
            (_, Some(id)) => self.after = self.after.map(|(at, _)| (at, id)),
            // It will get an id, which nothing read after it can name.
            _ if words_of(&item).is_some() => {
                self.after = None;
                return item.into();
            }
            _ => {}
        }
        Gained {
            item,
            after,
            in_part,
        }
    }

    /// The chat has the item `id`, which was just read.
    fn is_there(&mut self, id: u64) {
        if let Some(&at) = self.held.order.get(&id) {
            if self.after.is_none_or(|(last, _)| at >= last) {
                self.after = Some((at, id));
            }
        }
    }

    fn now_within(&mut self, item: &ConversationItem) {
        let Some((id, words)) = source_of(item).zip(words_of(item)) else {
            return;
        };
        let id = record_id(&id);
        let before = self.within.iter().position(|(within, _)| *within == id);
        let before = before.map_or(0, |at| self.within.remove(at).1);
        let words = words.chars().filter(|c| !c.is_whitespace()).count();
        self.within.push((id, before + words));
        if self.within.len() > 2 {
            self.within.remove(0);
        }
    }

    /// The file is read to its end, and nobody adds to it.
    pub(super) fn finish(&mut self) -> Gain {
        let first = self.undecided.take();
        Gain {
            items: first
                .into_iter()
                .flat_map(|(_, items)| items)
                .map(Gained::from)
                .collect(),
            took_back: Vec::new(),
        }
    }

    /// [`Place::all_found`], for the rest of the file as it is written.
    pub(super) fn all_found(&mut self, last: u64) {
        self.sent = Some(last);
        self.found.clear();
        self.held.steered.clear();
    }

    /// Whether the chat held the line ending at `end` when this began.
    pub(super) fn held_line(&self, end: u64) -> bool {
        end <= self.from || matches!(self.tip, Tip::Before(tip) if end <= tip)
    }

    /// Where the chat is with everything read so far. `seen`: how long the
    /// file is, once all of it was read, or else 0.
    pub(super) fn place(&self, path: &Path, seen: u64) -> std::io::Result<Place> {
        let waiting = self.undecided.as_ref();
        let waiting = waiting.filter(|(_, items)| !items.is_empty());
        let end = waiting.map_or(self.end, |(from, _)| *from);
        // One further on is still the last the chat holds.
        let ahead = matches!(self.tip, Tip::Before(tip) if end < tip);
        let rest = self.rest.as_ref();
        let last = rest.map_or(self.last, |rest| rest.last);
        let last = last.filter(|_| !ahead && waiting.is_none());
        let again = [self.again, rest.map(|rest| rest.from)];
        let (end, seen) = match again.into_iter().flatten().min() {
            Some(again) => (end.min(again), 0),
            None => (end, seen),
        };
        let mut file = FilePlace::at(path, end, seen.max(end))?;
        file.within = match waiting {
            None if self.again.is_none() => rest.map_or(&self.within, |rest| &rest.within).clone(),
            _ => self.began_within.clone(),
        };
        // Of two files, the chat ends in the one that said something last.
        let (mut tip, mut left) = (last.or(self.named), self.left.clone());
        if let Some(ends_in) = self.ends_in {
            let other = match tip {
                Some(_) if self.adds => Some(ends_in),
                here => tip.replace(ends_in).and(here),
            };
            left.extend(other);
        }
        Ok(Place {
            tip,
            left,
            at: self.at.filter(|_| !self.held.since.is_empty()),
            sent: self.sent,
            found: self.found.clone(),
            file: Some(file),
            others: self.others.clone(),
        })
    }

    /// `item`, or what of it the chat lacks, and whether that is a part.
    /// `heard`: it is from before the chat's tip.
    fn lacking(
        &mut self,
        mut item: ConversationItem,
        heard: bool,
        unnamed: bool,
    ) -> Option<(ConversationItem, bool)> {
        let Some(id) = source_of(&item) else {
            return (!self.with_known).then_some((item, false));
        };
        let hashed = record_id(&id);
        let counted = is_counted(&item);
        let known = match self.held.known.get_mut(&hashed) {
            // Each stands for one, where the chat has what is around it.
            Some(times) if counted => {
                let is_it = *times > 0 && (heard || self.with_known || self.undecided.is_some());
                *times -= u32::from(is_it);
                is_it
            }
            Some(_) => true,
            None => false,
        };
        if known {
            self.with_known = true;
            self.is_there(hashed);
            if matches!(item, ConversationItem::UserMessage { .. }) {
                self.steered(|sent| sent.source == hashed);
                return None;
            }
            let held = self.held.last_words.get_mut(&hashed)?;
            let (ConversationItem::AssistantText { text, .. }
            | ConversationItem::Reasoning { text, .. }) = &mut item
            else {
                return None;
            };
            let Some(rest) = rest_of(held, text) else {
                self.held.last_words.remove(&hashed);
                return None;
            };
            *text = rest;
            // What the chat did not get of a message from before, its place is
            // not at the end.
            return (!heard && !text.trim().is_empty()).then_some((item, true));
        }
        if unnamed && heard {
            self.with_known = true;
            return None;
        }
        let said = unnamed.then(|| self.held.said_since(&mut item)).flatten();
        if let Some(said) = said {
            self.with_known = true;
            if let Some(id) = source_of(&said.item) {
                self.is_there(record_id(&id));
            }
            return words_of(&item)
                .is_some_and(|rest| !rest.trim().is_empty())
                .then_some((item, true));
        }
        let new = match &item {
            ConversationItem::UserMessage { text, .. } => {
                // The CLI's own words, which a driver tells in another way;
                // or else somebody else's, in between: the conversation was
                // open in another program too.
                let text_id = record_id(text.trim());
                !(self.steered(|sent| sent.text == text_id)
                    || heard && text.starts_with("[Request interrupted by user"))
            }
            // The answer to a call that is there: the agent that was to give
            // it had ended.
            ConversationItem::ToolResult { tool_use_id, .. } => {
                !self.with_known
                    || self
                        .held
                        .known
                        .contains_key(&record_id(&super::stored::call_source(tool_use_id)))
            }
            ConversationItem::ToolUse { id, .. } => {
                let answer = record_id(&super::stored::result_source(id));
                let answered = !counted && self.held.known.contains_key(&answer);
                !(heard && self.with_known) && !answered
            }
            _ => !(heard && self.with_known),
        };
        if new && !counted && matches!(item, ConversationItem::ToolUse { .. }) {
            // Its answer may stand behind a call that was there.
            self.held.known.insert(hashed, 1);
        }
        if let (true, ConversationItem::UserMessage { uuid: None, .. }) = (new, &item) {
            self.found.push(hashed);
        }
        self.with_known = !new;
        new.then_some((item, false))
    }

    /// Whether a message sent into a running turn is this one. It is told of
    /// once.
    fn steered(&mut self, is_it: impl Fn(&Steered) -> bool) -> bool {
        let Some(at) = self.held.steered.iter().position(is_it) else {
            return false;
        };
        let sent = self.held.steered.remove(at).source;
        self.found.push(sent);
        self.is_there(sent);
        true
    }
}

/// Give `each` every line of the file from the byte `from` on, up to `len`,
/// with the byte it ends at, until it says `false`. Returns where the last one
/// ended. The last of the file only when it is whole.
pub(super) fn for_each_line(
    path: &Path,
    from: u64,
    len: u64,
    mut each: impl FnMut(&[u8], u64) -> bool,
) -> std::io::Result<u64> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut reader = std::io::BufReader::with_capacity(1 << 18, file.take(len - from.min(len)));
    let (mut line, mut end) = (Vec::new(), from);
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // A row still being written, or cut off when its writer was killed.
        let whole = |row: &[u8]| serde_json::from_slice::<serde::de::IgnoredAny>(row).is_ok();
        if !line.ends_with(b"\n") && !whole(&line) {
            return Ok(end);
        }
        end += line.len() as u64;
        // A row with bytes that are no text is read as far as it is one.
        if !each(String::from_utf8_lossy(&line).as_bytes(), end) {
            return Ok(end);
        }
        // One huge line does not hold its memory for the rest.
        if line.capacity() > 1 << 20 {
            line = Vec::new();
        }
    }
}
