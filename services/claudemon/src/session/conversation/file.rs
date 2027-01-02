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
//! What is new goes to the chat's end. A chat whose file says when turns end is
//! brought in order with it instead ([`super::turns`]).

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::codex_file::{Conversation, Others};
use super::reactions::errors_in;
use super::stored::source_of;
use super::{ConversationItem, ConversationStore};
use crate::session::pasted::plain;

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
    /// The file says when turns end, and nothing else in it has an id.
    fn names_turns(&self) -> bool {
        false
    }
    /// The conversation in the file at `path`, turn by turn: what comes after the
    /// end `tip` of one, if it is there. `None` for a file that is read line by
    /// line.
    fn conversation(
        &self,
        _path: &Path,
        _tip: Option<u64>,
    ) -> std::io::Result<Option<Conversation>> {
        Ok(None)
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
    /// What a driver heard of it has other ids: the provider keeps none and the
    /// reader made these up, or it is a message that was not sent under this.
    pub unnamed: bool,
    /// It follows what was taken back: that is in the chat again too.
    pub brings_back: bool,
}

/// A message a rewind took back: everything from it on goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenBack {
    pub uuid: String,
    /// When it was sent, if it may be a command: that has no id in the chat.
    pub at: Option<String>,
    /// What goes with it: the [`record_id`]s of messages, and of the times of
    /// commands. `None` for all there is after it.
    pub with: Option<Arc<HashSet<u64>>>,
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

/// Counted up when more is read from a file than before: a chat of an earlier
/// count is settled whole once more.
const READ_AS: u32 = 1;

/// What [`READ_AS`] was when a chat was last settled whole. A new one has
/// nothing from before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Serialize, Deserialize)]
pub(super) struct ReadAs(u32);

impl ReadAs {
    /// Of a place that was saved without one.
    fn before() -> Self {
        Self(0)
    }
}

impl Default for ReadAs {
    fn default() -> Self {
        Self(READ_AS)
    }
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
    /// The chat's last item then, where records are the ends of turns: what
    /// comes after is of later ones. Good for as long as the chat has that item
    /// (see [`super::turns`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) at: Option<u64>,
    /// The chat may lack something from before `tip`: its files could not be
    /// read as its session went on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) lacks: bool,
    /// How the other files of its conversation stood when it was last settled
    /// with them. If they do not any more, or were not whole, all of it is to be
    /// settled again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) settled_with: Option<Others>,
    #[serde(default = "ReadAs::before")]
    pub(super) read_as: ReadAs,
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

    /// More would be read from its files now.
    pub(super) fn is_outdated(&self) -> bool {
        let was_settled = self.at.is_some() || self.settled_with.is_some();
        was_settled && self.read_as < ReadAs::default()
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

    /// The files but the one at `path`.
    pub(super) fn files_but(&self, path: &Path) -> std::io::Result<Vec<FilePlace>> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let others = self.files().filter(|other| other.end > 0);
        let others = others.filter(|other| !other.is_in(&mut file, len));
        Ok(others.cloned().collect())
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
    pub(super) fn is_in(&self, file: &mut std::fs::File, len: u64) -> bool {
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
    /// The errors in it, by the message they came after and what they say, and
    /// how many there are. The provider's own id of one is not known live.
    failed: HashMap<(u64, u64), u32>,
    /// Its last message.
    last: u64,
}

/// The ids of a message sent into a running turn, and of its text.
struct Steered {
    source: u64,
    text: u64,
    turn: u64,
}

/// What an error says, for telling whether it is this one. What the API said is
/// not always told in the same words live.
fn failure(text: &str) -> u64 {
    if text.contains("API Error") {
        return 0;
    }
    let said: Vec<&str> = text.split_whitespace().collect();
    record_id(&said.join(" "))
}

/// The id of a message that turns are told apart by, from its `source`.
fn turn(source: Option<&str>) -> u64 {
    source.map_or(0, |id| record_id(id.strip_prefix("u:").unwrap_or(id)))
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

    /// Take in the next of the chat's items, for the errors in it.
    pub(super) fn follow(&mut self, item: &ConversationItem) {
        if matches!(item, ConversationItem::UserMessage { .. }) {
            self.follow_message(source_of(item));
        }
        for text in errors_in(item) {
            let failed = (self.last, failure(text));
            *self.failed.entry(failed).or_default() += 1;
        }
    }

    pub(super) fn follow_message(&mut self, source: Option<String>) {
        self.last = turn(source.as_deref());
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
            text: record_id(&plain(text)),
            turn: turn(Some(receipt)),
        });
    }
}

/// Whether the call that `item` is, or answers, has an id that a model counted
/// up itself (`call_0`, `functions.Bash:3`), and may use for the next one too.
pub(super) fn is_counted(item: &ConversationItem) -> bool {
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

pub(super) fn words_of(item: &ConversationItem) -> Option<&str> {
    match item {
        ConversationItem::AssistantText { text, .. } | ConversationItem::Reasoning { text, .. } => {
            Some(text)
        }
        _ => None,
    }
}

/// Add `text` to `held`, which has no white space but at its end.
pub(super) fn hear_words(held: &mut String, text: &str) {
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
    /// The last message read, and the last command since.
    turn: Vec<u64>,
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
    /// Records are the ends of turns ([`FileReader::names_turns`]).
    names_turns: bool,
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
    lacks: bool,
    settled_with: Option<Others>,
    read_as: ReadAs,
}

/// What a line adds to the chat.
#[derive(Default)]
pub(super) struct Gain {
    pub(super) items: Vec<ConversationItem>,
    pub(super) took_back: Vec<TakenBack>,
    /// The end of a turn it was ([`Place::at`]).
    pub(super) ends: Option<u64>,
    /// Its items go where they come: the file's order is the chat's.
    pub(super) in_order: bool,
}

impl Gain {
    pub(super) fn is_nothing(&self) -> bool {
        self.items.is_empty() && self.took_back.is_empty() && self.ends.is_none()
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
        let others = place.files_but(path)?;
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
        let (back, names_turns) = (reader.came_back(from), reader.names_turns());
        let undecided = tip == Tip::Elsewhere && !held.known.is_empty();
        Ok(Self {
            reader,
            held,
            turn: vec![0],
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
            names_turns,
            sent: place.sent,
            found: place.found.clone(),
            undecided: undecided.then(|| (from, Vec::new())),
            with_known: matches!(tip, Tip::Before(tip) if tip > from),
            lacks: place.lacks,
            settled_with: place.settled_with.clone(),
            read_as: place.read_as,
        })
    }

    pub(super) fn start(&self) -> u64 {
        if self.reader.reads_all() || !self.back.is_empty() {
            0
        } else {
            self.from
        }
    }

    /// The next line, ending at the byte `end`.
    pub(super) fn read(&mut self, line: &[u8], end: u64) -> Gain {
        let record = self.reader.read(line, end);
        for item in &record.items {
            match item {
                ConversationItem::UserMessage { .. } => {
                    self.turn = vec![turn(source_of(item).as_deref())];
                }
                // The chat may have it as a message.
                ConversationItem::SlashCommand { .. } => {
                    self.turn.truncate(1);
                    self.turn.extend(record.id);
                }
                _ => {}
            }
        }
        if end <= self.from {
            let is_back = self.back.contains(&end);
            if !is_back && !self.names_turns {
                // What is in the chat for it is for no later one.
                for text in record.items.iter().flat_map(errors_in) {
                    self.has_error(text);
                }
            }
            let items = record.items.into_iter().filter(|_| is_back);
            let items: Vec<_> = items
                .filter_map(|item| self.lacking(item, false, record.unnamed))
                .collect();
            self.adds |= !items.is_empty();
            return Gain {
                items,
                ..Gain::default()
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
        self.end = end;
        self.last = record.id.or(self.last);
        let (items, had) = self.say(record.items, heard, record.unnamed);
        let mut took_back = record.took_back;
        // Where the chat has the message that did it, it went back then.
        if heard || had && record.id.is_some() {
            took_back.clear();
        }
        self.adds |= !took_back.is_empty();
        Gain {
            items,
            took_back,
            ends: record.id.filter(|_| self.names_turns && !heard),
            in_order: false,
        }
    }

    /// What the chat lacks of `items`, and whether it has any of them.
    fn say(
        &mut self,
        said: Vec<ConversationItem>,
        heard: bool,
        unnamed: bool,
    ) -> (Vec<ConversationItem>, bool) {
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
                    items.extend(first);
                }
            }
            items.extend(new);
        }
        self.adds |= !items.is_empty();
        (items, had > 0)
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
            items: first.map(|(_, items)| items).unwrap_or_default(),
            ..Gain::default()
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

    /// Where the chat is with everything read so far, without [`Place::at`].
    /// `seen`: how long the file is, once all of it was read, or else 0.
    pub(super) fn place(&self, path: &Path, seen: u64) -> std::io::Result<Place> {
        let waiting = self.undecided.as_ref();
        let waiting = waiting.filter(|(_, items)| !items.is_empty());
        let end = waiting.map_or(self.end, |(from, _)| *from);
        // One further on is still the last the chat holds.
        let ahead = matches!(self.tip, Tip::Before(tip) if end < tip);
        let last = self.last.filter(|_| !ahead && waiting.is_none());
        let (end, seen) = match self.again {
            Some(again) => (end.min(again), 0),
            None => (end, seen),
        };
        let mut file = FilePlace::at(path, end, seen.max(end))?;
        file.within = match waiting {
            None if self.again.is_none() => self.within.clone(),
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
            at: None,
            lacks: self.lacks,
            settled_with: self.settled_with.clone(),
            read_as: self.read_as,
            sent: self.sent,
            found: self.found.clone(),
            file: Some(file),
            others: self.others.clone(),
        })
    }

    /// `item`, or what of it the chat lacks. `heard`: it is from before the
    /// chat's tip.
    fn lacking(
        &mut self,
        mut item: ConversationItem,
        heard: bool,
        unnamed: bool,
    ) -> Option<ConversationItem> {
        let Some(id) = source_of(&item) else {
            let error = errors_in(&item).next();
            return match error.filter(|_| !unnamed && !self.names_turns) {
                Some(text) => self.lacks_error(text, heard).then_some(item),
                None => (!self.with_known).then_some(item),
            };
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
            return (!heard && !text.trim().is_empty()).then_some(item);
        }
        if unnamed && heard {
            self.with_known = true;
            return None;
        }
        let new = match &item {
            ConversationItem::UserMessage { text, .. } => {
                // The CLI's own words, which a driver tells in another way;
                // or else somebody else's, in between: the conversation was
                // open in another program too.
                let text_id = record_id(&plain(text));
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
        new.then_some(item)
    }

    /// Whether the chat has one more such error in the turn that the file is at.
    fn has_error(&mut self, text: &str) -> bool {
        let says = failure(text);
        let failed = &mut self.held.failed;
        self.turn.iter().any(|turn| {
            let times = failed.get_mut(&(*turn, says)).filter(|times| **times > 0);
            times.map(|times| *times -= 1).is_some()
        })
    }

    /// Whether the chat lacks an error, which the file has in the turn it is at.
    fn lacks_error(&mut self, text: &str, heard: bool) -> bool {
        let known = self.has_error(text);
        // An older one that its driver did not tell has no place at the end.
        let new = !known && (!heard || self.turn.contains(&self.held.last));
        self.with_known = !new;
        new
    }

    /// Whether a message sent into a running turn is this one. It is told of
    /// once.
    fn steered(&mut self, is_it: impl Fn(&Steered) -> bool) -> bool {
        let Some(at) = self.held.steered.iter().position(is_it) else {
            return false;
        };
        let sent = self.held.steered.remove(at);
        self.turn = vec![sent.turn];
        self.found.push(sent.source);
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
