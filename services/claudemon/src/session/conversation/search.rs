//! Finding what was said, in every saved chat.
//!
//! Searched is what the user and the agents said to each other: messages, the
//! questions an agent asked with what was answered, the note to a refusal and
//! commands the user typed; and the boards, pull requests, tickets and agents a
//! chat links to, by their names. Not what tools were given or answered, notices,
//! thinking, or what Workspacer or a provider wrote as the user.
//! [`said`] decides.
//!
//! The thread `chat-index` keeps the index (`store/chats/index.rs`) up to the
//! chats: all of a file that has none yet, the chats used last first, and what
//! was said since once a chat is quiet. It rests as long as it works, and holds
//! the writer only to put in what it made before. A search reads what is not in
//! the index yet from the chats themselves, as far as that is quick, and says
//! how many chats it left out.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::Serialize;
use workspacer_kernel::agent_message::agent_message;
use workspacer_kernel::hub_blocks;
use workspacer_kernel::search_text::{fold, rank, Words, BEST_MATCH};
use workspacer_kernel::user_request::{beginning, is_generated};

use super::decisions;
use super::linked::Who;
use super::links;
use super::saving::{Saved, Saver};
use super::{stored, ConversationItem, ConversationStore, TailLog};
use crate::store::chats::index::{is_index_damage, Pieces, Reader, SaidItem, Searched, Snapshot};
use crate::store::chats::{is_damage, owner, ChatDb, Writer};

#[cfg(test)]
pub(crate) mod tests;

/// How long nothing is said in a chat before its last words are indexed.
const QUIET: Duration = Duration::from_secs(10);
/// The least the index thread rests between two parts.
const REST: Duration = Duration::from_millis(5);
/// The pause after the disk refused.
const RETRY: Duration = Duration::from_secs(30);
/// Messages that are not in the index one search looks through.
const UNINDEXED: usize = 5000;
/// Matches shown of one chat, so a long one cannot fill the list.
const PER_CHAT: usize = 3;
/// Messages of one chat looked at for its best matches.
const LOOK_AT: usize = 40;
/// Matches gathered, from the chats used last on, before the best of them come
/// first.
const GATHERED: usize = 200;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

// ── What is searched ─────────────────────────────────────────────────────

/// Who said `item`, and what: `None` for anything nobody said.
pub(crate) fn said(item: &ConversationItem) -> Option<(&'static str, String)> {
    let (who, text) = match item {
        ConversationItem::UserMessage { text, .. } => {
            let text = hub_blocks::strip_hub_blocks(text).unwrap_or(text);
            match agent_message(text) {
                Some(message) => ("assistant", message.text.to_owned()),
                // A command typed in Claude's terminal is theirs.
                None if is_generated(text) && !text.starts_with("<bash-input") => return None,
                None => ("user", text.to_owned()),
            }
        }
        ConversationItem::AssistantText { text, .. }
        | ConversationItem::AssistantQuestions { text, .. } => ("assistant", text.clone()),
        ConversationItem::SlashCommand { name, args, .. } => {
            let args = args.as_deref().unwrap_or_default();
            ("user", format!("/{name} {args}").trim_end().to_owned())
        }
        ConversationItem::Decision(decision) => ("user", decision.words()),
        ConversationItem::Board { linked, .. }
        | ConversationItem::PullRequest { linked, .. }
        | ConversationItem::Ticket { linked, .. }
        | ConversationItem::Agent { linked, .. } => {
            let who = match linked.by.who {
                Who::User => "user",
                Who::Agent | Who::Workspacer => "assistant",
            };
            (who, links::words(item)?)
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then_some((who, text))
}

fn said_in(kind: &str, body: &str) -> Option<String> {
    Some(said(&stored::decode(kind, body).ok()?)?.1)
}

// ── The answer ───────────────────────────────────────────────────────────

/// One message that says what was looked for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    pub session_id: String,
    /// It was said in the chat of this subagent of the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// `user` or `assistant`.
    pub kind: &'static str,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The message, as `/conversation` names it in `item_ids`, and its `seq`.
    pub item: u64,
    pub seq: u64,
    /// `search_text::rank`: what the list is in the order of.
    pub rank: f64,
    /// The last one shown of its chat, where more messages say it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    /// Where nothing was asked in the chat before it, how it begins. An agent may
    /// have started the session with it, which the Hub knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opening: Option<String>,
    /// Where the search goes on after it, for who does not show all of a page.
    pub cursor: String,
    #[serde(skip)]
    chat: i64,
}

impl Hit {
    fn shown(&self) -> Shown {
        (self.rank, self.chat, self.item)
    }
}

/// A chat in the order of a search: when something was last said in it, and it.
type At = (i64, i64);
/// A match in the order it is shown in: its rank, its chat and its item.
type Shown = (f64, i64, u64);

/// Where a search goes on. The chats are gone through in groups, the ones used
/// last first, and of a group the best matches come first. What is said while
/// somebody pages must neither hide a match nor move it, so all of this is
/// fixed: when the search began, which chats a group has, and what was shown of
/// it. A chat used since is not where it was: those are all in the last group,
/// without what was said since ([`Looking::hit`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// When the search began (Unix ms).
    began: i64,
    /// The group is of the chats after this one...
    after: At,
    /// ...up to this one ([`LAST`]: all there are), and this was shown of it.
    /// `None`: nothing yet.
    shown: Option<(At, Shown)>,
}

const START: At = (i64::MAX, i64::MAX);
const LAST: At = (i64::MIN, i64::MIN);

impl Place {
    fn start(began: i64) -> Self {
        Self {
            began,
            after: START,
            shown: None,
        }
    }

    /// What of the matches of its group, which ends with `end`, is the page of
    /// `limit` from here, and where the next one begins.
    fn page(self, end: At, mut hits: Vec<Hit>, limit: usize) -> (Vec<Hit>, Option<Self>) {
        let after = |hit: &Hit| Self {
            shown: Some((end, hit.shown())),
            ..self
        };
        // What is in memory comes first, and may be in the file as well.
        let mut seen = HashSet::new();
        hits.retain(|hit| seen.insert((hit.session_id.clone(), hit.agent_id.clone(), hit.item)));
        best_first(&mut hits);
        if let Some((_, shown)) = self.shown {
            hits.retain(|hit| in_order(&hit.shown(), &shown).is_gt());
        }
        let is_more = hits.len() > limit;
        hits.truncate(limit);
        for hit in &mut hits {
            hit.cursor = after(hit).to_string();
        }
        let next = match hits.last() {
            Some(last) if is_more => Some(after(last)),
            _ => (end != LAST).then_some(Self {
                after: end,
                shown: None,
                ..self
            }),
        };
        (hits, next)
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.began, self.after.0, self.after.1)?;
        if let Some((end, (rank, chat, item))) = self.shown {
            write!(f, ".{}.{}.{}.{chat}.{item}", end.0, end.1, rank.to_bits())?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Place {
    type Err = ();
    fn from_str(text: &str) -> Result<Self, ()> {
        let parts: Vec<&str> = text.split('.').collect();
        let number = |ix: usize| parts[ix].parse::<i64>().map_err(|_| ());
        let unsigned = |ix: usize| parts[ix].parse::<u64>().map_err(|_| ());
        let shown = match parts.len() {
            3 => None,
            8 => {
                let shown = (f64::from_bits(unsigned(5)?), number(6)?, unsigned(7)?);
                Some(((number(3)?, number(4)?), shown))
            }
            _ => return Err(()),
        };
        Ok(Place {
            began: number(0)?,
            after: (number(1)?, number(2)?),
            shown,
        })
    }
}

#[derive(Debug, Default)]
pub struct Found {
    /// The best first.
    pub hits: Vec<Hit>,
    /// Where this page began.
    pub from: Option<Place>,
    pub next: Option<Place>,
    /// Chats that were not looked through because they are not indexed yet...
    pub left_out: usize,
    /// ...and because the file is damaged where they are.
    pub damaged: usize,
    /// What the damage is, in the first of them.
    damage: Option<anyhow::Error>,
    /// The index is damaged, so some were read instead.
    index_damaged: bool,
}

/// Tells a search that nobody waits for it any more.
#[derive(Default, Clone)]
pub struct Stop(Arc<AtomicBool>);

/// Stops its search when dropped.
pub struct StopOnDrop(Stop);

impl Stop {
    pub fn on_drop(&self) -> StopOnDrop {
        StopOnDrop(self.clone())
    }
    fn asked(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0 .0.store(true, Ordering::Relaxed);
    }
}

/// A message to look at.
struct Message<'a> {
    key: &'a str,
    /// In the store; 0: not there.
    chat: i64,
    id: u64,
    seq: u64,
    at: Option<String>,
    item: ConversationItem,
}

struct Looking<'a> {
    words: &'a Words,
    /// When the search began, Unix ms...
    began: f64,
    /// ...and when this page was asked for: the same for the first.
    now: f64,
}

impl<'a> Looking<'a> {
    fn page_of(words: &'a Words, from: Option<Place>, now: i64) -> Self {
        Self {
            words,
            began: from.map_or(now, |from| from.began) as f64,
            now: now as f64,
        }
    }

    /// `message` as a match, if it is one, and how good it is. `chat_at`: a time
    /// for one that has none.
    fn hit(&self, message: Message<'_>, chat_at: f64) -> Option<(Hit, f64)> {
        let at = decisions::at(message.at.as_ref());
        let at = at.map(|at| at.unix_timestamp_nanos() as f64 / 1e6);
        // Said since the search began: it would take the place of an older one
        // of its chat that is still to come.
        if at.is_some_and(|at| at > self.began && at <= self.now) {
            return None;
        }
        let at = at.unwrap_or(chat_at);
        let (kind, text) = said(&message.item)?;
        let folded = fold(&text);
        if !self.words.all_in(&folded) || links::is_told_by_message(&message.item, self.words) {
            return None;
        }
        let quality = self.words.quality(&folded);
        let (session, agent) = owner(message.key);
        let hit = Hit {
            session_id: session.to_owned(),
            agent_id: (!agent.is_empty()).then(|| agent.to_owned()),
            // Only the agent that started a subagent asks it for anything.
            kind: if agent.is_empty() { kind } else { "assistant" },
            snippet: self.words.snippet(&text),
            timestamp: message.at,
            item: message.id,
            seq: message.seq,
            rank: rank(quality, (self.began - at) / DAY_MS),
            more: false,
            opening: (agent.is_empty() && kind == "user" && message.item.linked().is_none())
                .then(|| beginning(&text)),
            cursor: String::new(),
            chat: message.chat,
        };
        Some((hit, quality))
    }
}

fn now_ms() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_millis() as i64
}

/// Whether `a` comes before `b` in the list.
fn in_order(a: &Shown, b: &Shown) -> std::cmp::Ordering {
    (b.0.total_cmp(&a.0)).then_with(|| (b.1, b.2).cmp(&(a.1, a.2)))
}

fn best_first(hits: &mut [Hit]) {
    hits.sort_by(|a, b| in_order(&a.shown(), &b.shown()));
}

/// The best matches of one chat, which is looked through from its end.
#[derive(Default)]
struct Best {
    hits: Vec<Hit>,
    looked_at: usize,
    /// Matches no older one can be better than.
    perfect: usize,
    /// Only those that come after this one are looked for.
    after: Option<Shown>,
}

impl Best {
    fn add(&mut self, hit: Option<(Hit, f64)>) {
        let Some((hit, quality)) = hit else { return };
        if { self.after }.is_some_and(|after| in_order(&hit.shown(), &after).is_le()) {
            return;
        }
        self.looked_at += 1;
        self.perfect += usize::from(quality >= BEST_MATCH);
        self.hits.push(hit);
        best_first(&mut self.hits);
        self.hits.truncate(PER_CHAT);
    }

    fn is_enough(&self) -> bool {
        self.perfect > PER_CHAT || self.looked_at >= LOOK_AT
    }

    fn hits(mut self) -> Vec<Hit> {
        if let Some(last) = self.hits.last_mut() {
            last.more = self.looked_at > PER_CHAT;
        }
        self.hits
    }
}

/// What only the memory has to say about the saved chats.
#[derive(Default, Clone)]
struct Unwritten {
    hits: Vec<Hit>,
    /// The chats of which the store still has more than there is: everything
    /// from this item on was taken back, or is in `hits` if it says it.
    cuts: HashMap<String, u64>,
}

/// Look for the best matches in one chat. Whether all of it was looked through:
/// it may read as many messages that are not indexed as `unindexed` says.
fn look_in(
    snapshot: &Snapshot<'_>,
    chat: &Searched,
    (key, cut): (&str, u64),
    looking: &Looking<'_>,
    pieces: &mut Pieces,
    unindexed: &mut usize,
    best: &mut Best,
) -> Result<bool> {
    let hit = |found: SaidItem| {
        if found.id >= cut {
            return None;
        }
        let message = Message {
            key,
            chat: chat.chat,
            id: found.id,
            seq: found.seq,
            item: stored::decode(&found.kind, &found.body).ok()?,
            at: found.at,
        };
        looking.hit(message, chat.updated_at as f64)
    };
    let mut whole = true;
    if chat.behind {
        let items = snapshot.after_index(chat, *unindexed)?;
        whole = items.len() < *unindexed;
        *unindexed -= items.len();
        for item in items {
            best.add(hit(item));
            if best.is_enough() {
                return Ok(whole);
            }
        }
    }
    let mut end = chat.upto;
    for first in snapshot.parts(chat)? {
        for id in snapshot.having(chat, (first, end), pieces)? {
            best.add(snapshot.item(chat, id)?.and_then(hit));
            if best.is_enough() {
                return Ok(whole);
            }
        }
        end = first;
    }
    Ok(whole)
}

/// Look for `words` in the saved chats.
fn search(
    snapshot: &Snapshot<'_>,
    db: &ChatDb,
    words: &Words,
    from: Option<Place>,
    unwritten: Unwritten,
    limit: usize,
    stop: &Stop,
) -> Result<Found> {
    // What the snapshot has was said by then.
    let now = snapshot.now()?;
    let looking = Looking::page_of(words, from, now);
    let from = from.unwrap_or_else(|| Place::start(now));
    let mut pieces = Pieces::of(words);
    let mut found = Found::default();
    let mut unindexed = UNINDEXED;
    // The last chat of the group, once it is known.
    let mut end = from.shown.map(|(end, _)| end);
    // Used since the search began: for the last group.
    let mut used_since = Vec::new();
    // An import moves a chat up too, to a time before that.
    let brought_up = db.brought_up_since(from.began);
    let mut look = |mut chat: Searched, found: &mut Found| {
        if stop.asked() {
            anyhow::bail!("nobody waits for this search any more");
        }
        let key = match chat.agent_id.as_str() {
            "" => chat.session_id.clone(),
            agent => super::child_chat(&chat.session_id, agent),
        };
        if db.is_hidden_chat(&key) {
            return Ok(());
        }
        let chat_row = chat.chat;
        let cut = unwritten.cuts.get(&key).copied().unwrap_or(u64::MAX);
        // What an import added may be older than the search, so nothing tells it
        // from a match that is still to come. Rather more than three of these.
        let shown = from.shown.map(|(_, shown)| shown);
        let none = || Best {
            after: shown.filter(|_| brought_up.contains(&chat_row)),
            ..Best::default()
        };
        let mut best = none();
        let mut look = |chat: &Searched, best: &mut Best| {
            look_in(
                snapshot,
                chat,
                (&key, cut),
                &looking,
                &mut pieces,
                &mut unindexed,
                best,
            )
        };
        let mut whole = look(&chat, &mut best);
        if whole.as_ref().is_err_and(is_index_damage) {
            found.index_damaged = true;
            (chat.upto, chat.behind) = (0, true);
            best = none();
            whole = look(&chat, &mut best);
        }
        match whole {
            Ok(whole) => found.left_out += usize::from(!whole),
            // The others can be read, and so can some of this one.
            Err(err) if is_damage(&err) => {
                found.damaged += 1;
                found.damage.get_or_insert(err);
            }
            Err(err) => return Err(err),
        }
        found.hits.append(&mut best.hits());
        Ok(())
    };
    let mut left = brought_up.len();
    snapshot.chats(START, |chat| {
        let was_brought_up = brought_up.contains(&chat.chat);
        left -= usize::from(was_brought_up);
        let is_later = chat.updated_at > from.began;
        if is_later || was_brought_up {
            used_since.push(chat);
        }
        Ok(is_later || left > 0)
    })?;
    snapshot.chats(from.after.min((from.began, i64::MAX)), |chat| {
        let at = (chat.updated_at, chat.chat);
        if end.is_some_and(|end| at < end) {
            return Ok(false);
        }
        if brought_up.contains(&chat.chat) {
            return Ok(true);
        }
        look(chat, &mut found)?;
        if end.is_none() && found.hits.len() >= GATHERED.max(limit) {
            end = Some(at);
        }
        Ok(end != Some(at))
    })?;
    let end = end.unwrap_or(LAST);
    if end == LAST {
        for chat in used_since {
            look(chat, &mut found)?;
        }
    }
    let mut hits = unwritten.hits;
    hits.append(&mut found.hits);
    (found.hits, found.next) = from.page(end, hits, limit);
    for hit in &mut found.hits {
        if hit.opening.is_some() && hit.chat != 0 && !snapshot.is_first(hit.chat, hit.item)? {
            hit.opening = None;
        }
    }
    found.from = Some(from);
    Ok(found)
}

impl ConversationStore {
    /// Messages that have all of `words`, the best of the chats used last
    /// first (blocking).
    pub fn search(
        &self,
        words: &Words,
        from: Option<Place>,
        limit: usize,
        stop: &Stop,
    ) -> Result<Found> {
        // First, as what is written meanwhile is then found in the file. It is
        // of the first group.
        let now = now_ms();
        let place = from.unwrap_or_else(|| Place::start(now));
        let mut unwritten = self.search_unwritten(&Looking::page_of(words, from, now));
        if place.after != START {
            unwritten.hits.clear();
        }
        let Some(saver) = self.saver() else {
            let (hits, next) = place.page(LAST, unwritten.hits, limit);
            return Ok(Found {
                hits,
                from: Some(place),
                next,
                ..Found::default()
            });
        };
        let mut found = saver.search(words, from, unwritten, limit, stop)?;
        // Deleted while this was looking, or taken back.
        found.hits.retain(|hit| {
            let key = match &hit.agent_id {
                None => hit.session_id.clone(),
                Some(agent) => super::child_chat(&hit.session_id, agent),
            };
            let is_taken_back = self.logs.get(&key).is_some_and(|log| {
                let cut = log.saved.as_ref().and_then(Saved::cut);
                cut.is_some_and(|cut| hit.item >= cut && !log.item_ids.contains(&hit.item))
            });
            !is_taken_back && !saver.db.is_hidden(&hit.session_id)
        });
        Ok(found)
    }

    /// The same in what is only in memory: the last moment, and all of a chat
    /// that is not saved or cannot be.
    fn search_unwritten(&self, looking: &Looking<'_>) -> Unwritten {
        let mut all = Unwritten::default();
        for log in self.logs.iter() {
            // Copied, so that nobody who has something to say waits.
            let (key, messages) = (log.key().clone(), log.said_unwritten());
            let opening = log.first_asked();
            let cut = log.saved.as_ref().and_then(Saved::cut);
            drop(log);
            all.cuts.extend(cut.map(|cut| (key.clone(), cut)));
            let mut best = Best::default();
            for (id, seq, item) in messages.into_iter().rev() {
                let at = stored::encode(&item).ok().and_then(|(_, at, _)| at);
                let message = Message {
                    key: &key,
                    chat: 0,
                    id,
                    seq,
                    at,
                    item,
                };
                best.add(looking.hit(message, looking.began));
                if best.is_enough() {
                    break;
                }
            }
            let mut found = best.hits();
            for hit in &mut found {
                hit.opening.take_if(|_| Some(hit.item) != opening);
            }
            all.hits.append(&mut found);
        }
        all
    }
}

impl TailLog {
    /// The first message to the agent, if it is not only in the store.
    fn first_asked(&self) -> Option<u64> {
        let has_all = { self.saved.as_ref() }.is_none_or(|saved| saved.older.is_none());
        let asks = |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { .. });
        let first = has_all
            .then(|| self.items.iter().position(asks))
            .flatten()?;
        Some(self.item_ids[first])
    }

    /// What was said and is not in the store.
    fn said_unwritten(&self) -> Vec<(u64, u64, ConversationItem)> {
        let from = self
            .item_seqs
            .partition_point(|seq| *seq <= self.stored_to());
        let items = self.items.iter().zip(&self.item_ids).zip(&self.item_seqs);
        items
            .skip(from)
            .filter(|((item, _), _)| {
                use ConversationItem::*;
                matches!(
                    item,
                    UserMessage { .. }
                        | AssistantText { .. }
                        | AssistantQuestions { .. }
                        | SlashCommand { .. }
                        | Decision(_)
                        | Board { .. }
                        | PullRequest { .. }
                        | Ticket { .. }
                        | Agent { .. }
                )
            })
            .map(|((item, id), seq)| (*id, *seq, item.clone()))
            .collect()
    }
}

impl Saver {
    fn search(
        &self,
        words: &Words,
        from: Option<Place>,
        unwritten: Unwritten,
        limit: usize,
        stop: &Stop,
    ) -> Result<Found> {
        let mut held = self
            .index
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let look = |reader: &mut Reader| {
            let unwritten = unwritten.clone();
            reader.at_once(|chats| search(chats, &self.db, words, from, unwritten, limit, stop))
        };
        let made = self.index.made.load(Ordering::Relaxed);
        let found = if self.db.has_index() {
            let reader = match &mut *held {
                Some(reader) => reader,
                none => none.insert(self.db.reader()?),
            };
            let found = look(reader);
            if found.is_err() {
                *held = None;
            }
            let damaged =
                (found.as_ref()).map_or_else(is_index_damage, |found| found.index_damaged);
            // Unless there is a new one since this began.
            if damaged && self.index.made.load(Ordering::Relaxed) == made {
                self.index.damaged.store(true, Ordering::Relaxed);
                self.index.written();
            }
            found
        } else {
            look(&mut self.db.reader_without_index()?)
        };
        let found = match found {
            Err(err) if is_index_damage(&err) => look(&mut self.db.reader_without_index()?),
            found => found,
        };
        if let Some(damage) = found
            .as_ref()
            .map_or_else(Some, |found| found.damage.as_ref())
        {
            self.note_damage(damage);
        }
        found.context("the saved chats could not be searched")
    }
}

// ── Keeping the index ────────────────────────────────────────────────────

#[derive(Default)]
struct IndexSignal {
    written: bool,
    closed: bool,
    /// The thread has the file open, or may yet open it.
    works: bool,
}

/// The index of the saved chats, and the thread that keeps it.
#[derive(Default)]
pub(super) struct Index {
    /// For searches, one at a time. Opened by the first.
    reader: Mutex<Option<Reader>>,
    signal: Arc<(Mutex<IndexSignal>, Condvar)>,
    /// A search found it damaged.
    damaged: AtomicBool,
    /// Something in the file is damaged, and it is not the index.
    is_sound: AtomicBool,
    /// How many new ones were made since the start.
    made: AtomicU64,
    /// Nothing more can be done about old indexes.
    old_dropped: AtomicBool,
}

impl Drop for Index {
    fn drop(&mut self) {
        self.close();
    }
}

impl Index {
    /// Chats were written to.
    pub(super) fn written(&self) {
        let mut signal = self.signal.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::replace(&mut signal.written, true) {
            self.signal.1.notify_all();
        }
    }

    pub(super) fn close(&self) {
        let mut signal = self.signal.0.lock().unwrap_or_else(PoisonError::into_inner);
        signal.closed = true;
        self.signal.1.notify_all();
    }

    /// Wait until the thread let go of the file after [`Self::close`]. Two that
    /// let go of it at once both leave SQLite's log beside it.
    pub(super) fn wait_closed(&self, timeout: Duration) {
        let (lock, bell) = &*self.signal;
        let signal = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = bell.wait_timeout_while(signal, timeout, |signal| signal.works);
    }
}

/// What the index thread waits for next.
enum Next {
    /// More is to be done now.
    More,
    /// Chats somebody still writes to: look again when they may be quiet.
    Later,
    /// Nothing, until something is written.
    Written,
}

impl Saver {
    pub(super) fn start_index(self: &Arc<Self>) -> std::io::Result<()> {
        let (weak, signal) = (Arc::downgrade(self), self.index.signal.clone());
        let works = |signal: &(Mutex<IndexSignal>, Condvar), works| {
            let mut held = signal.0.lock().unwrap_or_else(PoisonError::into_inner);
            held.works = works;
            signal.1.notify_all();
        };
        works(&self.index.signal, true);
        std::thread::Builder::new()
            .name("chat-index".into())
            .spawn(move || {
                Self::keep_index(&weak, &signal);
                works(&signal, false);
            })?;
        Ok(())
    }

    fn keep_index(saver: &Weak<Self>, signal: &(Mutex<IndexSignal>, Condvar)) {
        // Chats that cannot be read are not tried again before the next start.
        let mut unreadable = Vec::new();
        let mut reader = None;
        loop {
            let started = Instant::now();
            let next = {
                let Some(saver) = saver.upgrade() else { return };
                saver.index_some(&mut reader, &mut unreadable)
            };
            let wait = match next {
                Ok(Next::More) => Some(started.elapsed().max(REST)),
                Ok(Next::Later) => Some(QUIET),
                Ok(Next::Written) => None,
                Err(err) => {
                    tracing::warn!(?err, "what was said could not be indexed for search");
                    Some(RETRY)
                }
            };
            if wait.is_none_or(|wait| wait >= QUIET) {
                // Its cache is of no use while nothing is read.
                reader = None;
            }
            let (lock, bell) = signal;
            let mut held = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let until = wait.map(|wait| Instant::now() + wait);
            loop {
                if held.closed {
                    return;
                }
                held = match until {
                    Some(until) => {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        let woken = bell.wait_timeout(held, left);
                        woken.unwrap_or_else(PoisonError::into_inner).0
                    }
                    None if held.written => break,
                    None => bell.wait(held).unwrap_or_else(PoisonError::into_inner),
                };
            }
            held.written = false;
        }
    }

    /// Index one part of the chat that needs it first.
    fn index_some(&self, reader: &mut Option<Reader>, unreadable: &mut Vec<i64>) -> Result<Next> {
        let reader = match reader {
            Some(reader) => reader,
            none => none.insert(self.db.reader()?),
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let quiet_since = (now.unwrap_or_default().saturating_sub(QUIET)).as_millis() as i64;
        if self.index.damaged.swap(false, Ordering::Relaxed) || !self.db.has_index() {
            self.renew_index(&mut self.db.writer())?;
        }
        let mut behind = match reader.behind() {
            Err(err) if is_index_damage(&err) => {
                self.index.damaged.store(true, Ordering::Relaxed);
                return Ok(Next::More);
            }
            behind => behind?,
        };
        behind.retain(|(chat, key, _)| !unreadable.contains(chat) && !self.db.is_hidden_chat(key));
        let (mut later, first) = (false, Instant::now());
        for (chat, _, updated_at) in behind {
            let part = match reader.next_part(chat, updated_at <= quiet_since, said_in) {
                Ok(Some(part)) => part,
                Ok(None) => {
                    later = true;
                    continue;
                }
                Err(err) if is_index_damage(&err) => {
                    self.index.damaged.store(true, Ordering::Relaxed);
                    return Ok(Next::More);
                }
                Err(err) if is_damage(&err) => {
                    tracing::warn!(?err, "a saved chat that cannot be read cannot be searched");
                    unreadable.push(chat);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let mut writer = self.db.writer();
            let indexed = writer.index(&part);
            drop(writer);
            if indexed.as_ref().is_err_and(is_index_damage) {
                self.index.damaged.store(true, Ordering::Relaxed);
                return Ok(Next::More);
            }
            indexed?;
            // Asking for the list again costs less than many short chats do.
            if first.elapsed() > REST {
                return Ok(Next::More);
            }
        }
        if !self.index.old_dropped.swap(true, Ordering::Relaxed) {
            let started = Instant::now();
            let dropped = self.db.writer().drop_old_indexes();
            if matches!(dropped, Ok(true)) {
                tracing::info!(elapsed = ?started.elapsed(), "wrote the saved chats anew without a damaged search index");
                self.db.all_due();
            }
            // Also what a failed one left in the log: it may have filled the disk.
            self.tidy_in(Duration::ZERO);
            dropped?;
        }
        Ok(if later { Next::Later } else { Next::Written })
    }

    /// Something in the file is damaged: if that is the index, make a new one.
    /// Whether it did, so whoever failed can try again.
    pub(super) fn renew_damaged_index(&self, writer: &mut Writer<'_>) -> bool {
        if self.index.is_sound.load(Ordering::Relaxed) {
            return false;
        }
        if !writer.index_is_damaged() {
            self.index.is_sound.store(true, Ordering::Relaxed);
            return false;
        }
        (self.renew_index(writer))
            .inspect_err(|err| tracing::error!(?err, "there is no search index any more"))
            .is_ok()
    }

    fn renew_index(&self, writer: &mut Writer<'_>) -> Result<()> {
        tracing::warn!(
            "the search index of the saved chats is damaged or missing: it is made anew"
        );
        writer.renew_index()?;
        self.index.made.fetch_add(1, Ordering::Relaxed);
        self.index.is_sound.store(false, Ordering::Relaxed);
        self.index.old_dropped.store(false, Ordering::Relaxed);
        self.index.written();
        Ok(())
    }
}
