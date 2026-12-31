//! Finding what was said, in every saved chat.
//!
//! Searched is what the user and the agent said to each other: messages, the
//! questions an agent asked and commands the user typed. Not what tools were
//! given or answered, notices, thinking, or what Workspacer put into a message.
//! [`said`] decides.
//!
//! The thread `chat-index` keeps the index (`store/chats/index.rs`) up to the
//! chats: all of a file that has none yet, the chats used last first, and what
//! was said since once a chat is quiet. It rests as long as it works, and holds
//! the writer only to put in what it made before. A search reads what is not in
//! the index yet from the chats themselves, as far as that is quick, and says
//! how many chats it left out.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::Serialize;
use workspacer_kernel::hub_blocks;
use workspacer_kernel::search_text::{fold, rank, Words, BEST_MATCH};

use super::decisions::time_of;
use super::saving::Saver;
use super::{stored, ConversationItem, ConversationStore, TailLog};
use crate::store::chats::index::{Pieces, Reader, SaidItem, Searched, Snapshot};
use crate::store::chats::{is_damage, owner, Writer};

#[cfg(test)]
pub(super) mod tests;

/// How long nothing is said in a chat before its last words are indexed.
const QUIET: Duration = Duration::from_secs(10);
/// The least the index thread rests between two parts.
const REST: Duration = Duration::from_millis(5);
/// The pause after the disk refused.
const RETRY: Duration = Duration::from_secs(30);
/// Messages that are not in the index one search looks through.
const UNINDEXED: usize = 3000;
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
            ("user", hub_blocks::user_words(text).to_owned())
        }
        ConversationItem::AssistantText { text, .. }
        | ConversationItem::AssistantQuestions { text, .. } => ("assistant", text.clone()),
        ConversationItem::SlashCommand { name, args, .. } => {
            let args = args.as_deref().unwrap_or_default();
            ("user", format!("/{name} {args}").trim_end().to_owned())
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
}

/// Where a search goes on: after the chat `(updated_at, chat)`, leaving out the
/// first `skip` of what it gathers from there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    after: Option<(i64, i64)>,
    skip: usize,
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (updated, chat) = self.after.unwrap_or((i64::MAX, i64::MAX));
        write!(f, "{updated}.{chat}.{}", self.skip)
    }
}

impl std::str::FromStr for Place {
    type Err = ();
    fn from_str(text: &str) -> Result<Self, ()> {
        let mut parts = text.split('.');
        let mut part = || parts.next().ok_or(());
        let after = (
            part()?.parse().map_err(|_| ())?,
            part()?.parse().map_err(|_| ())?,
        );
        let skip = part()?.parse().map_err(|_| ())?;
        (parts.next().is_none())
            .then_some(Place {
                after: Some(after),
                skip,
            })
            .ok_or(())
    }
}

#[derive(Debug, Default)]
pub struct Found {
    /// The best first.
    pub hits: Vec<Hit>,
    pub next: Option<Place>,
    /// Chats that were not looked through: not indexed yet, or damaged.
    pub left_out: usize,
    damaged: bool,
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
    id: u64,
    seq: u64,
    at: Option<String>,
    item: ConversationItem,
}

struct Looking<'a> {
    words: &'a Words,
    /// Unix ms.
    now: f64,
}

impl<'a> Looking<'a> {
    fn new(words: &'a Words) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_millis() as f64;
        Self { words, now }
    }

    /// `message` as a match, if it is one, and how good it is. `chat_at`: a time
    /// for one that has none.
    fn hit(&self, message: Message<'_>, chat_at: f64) -> Option<(Hit, f64)> {
        let (kind, text) = said(&message.item)?;
        let folded = fold(&text);
        if !self.words.all_in(&folded) {
            return None;
        }
        let at =
            time_of(&message.item).map_or(chat_at, |at| at.unix_timestamp_nanos() as f64 / 1e6);
        let quality = self.words.quality(&folded);
        let (session, agent) = owner(message.key);
        let hit = Hit {
            session_id: session.to_owned(),
            agent_id: (!agent.is_empty()).then(|| agent.to_owned()),
            kind,
            snippet: self.words.snippet(&text),
            timestamp: message.at,
            item: message.id,
            seq: message.seq,
            rank: rank(quality, (self.now - at) / DAY_MS),
        };
        Some((hit, quality))
    }
}

fn best_first(hits: &mut [Hit]) {
    // The first of equals stays the first.
    hits.sort_by(|a, b| b.rank.total_cmp(&a.rank));
}

/// The best matches of one chat, which is looked through from its end.
#[derive(Default)]
struct Best {
    hits: Vec<Hit>,
    looked_at: usize,
    /// Matches no older one can be better than.
    perfect: usize,
}

impl Best {
    fn add(&mut self, hit: Option<(Hit, f64)>) {
        let Some((hit, quality)) = hit else { return };
        self.looked_at += 1;
        self.perfect += usize::from(quality >= BEST_MATCH);
        self.hits.push(hit);
        best_first(&mut self.hits);
        self.hits.truncate(PER_CHAT);
    }

    fn is_enough(&self) -> bool {
        self.perfect >= PER_CHAT || self.looked_at >= LOOK_AT
    }
}

/// The best matches in one chat, and whether all of it was looked through. It
/// may read as many messages that are not indexed as `unindexed` says.
fn look_in(
    snapshot: &Snapshot<'_>,
    chat: &Searched,
    key: &str,
    looking: &Looking<'_>,
    pieces: &mut Pieces,
    unindexed: &mut usize,
) -> Result<(Best, bool)> {
    let hit = |found: SaidItem| {
        let message = Message {
            key,
            id: found.id,
            seq: found.seq,
            item: stored::decode(&found.kind, &found.body).ok()?,
            at: found.at,
        };
        looking.hit(message, chat.updated_at as f64)
    };
    let (mut best, mut whole) = (Best::default(), true);
    if chat.behind {
        let items = snapshot.after_index(chat, *unindexed)?;
        whole = items.len() < *unindexed;
        *unindexed -= items.len();
        for item in items {
            best.add(hit(item));
            if best.is_enough() {
                return Ok((best, whole));
            }
        }
    }
    let mut end = chat.upto;
    for first in snapshot.parts(chat)? {
        for id in snapshot.having(chat, (first, end), pieces)? {
            best.add(snapshot.item(chat, id)?.and_then(&hit));
            if best.is_enough() {
                return Ok((best, whole));
            }
        }
        end = first;
    }
    Ok((best, whole))
}

/// Look for `words` in the saved chats.
fn search(
    snapshot: &Snapshot<'_>,
    is_hidden: impl Fn(&str) -> bool,
    words: &Words,
    from: Place,
    limit: usize,
    stop: &Stop,
) -> Result<Found> {
    let looking = Looking::new(words);
    let mut pieces = Pieces::of(words);
    let mut found = Found::default();
    let mut unindexed = UNINDEXED;
    // The last chat looked at, once there is enough.
    let mut ended_at = None;
    let start = from.after.unwrap_or((i64::MAX, i64::MAX));
    snapshot.chats(start, |chat| {
        if stop.asked() {
            anyhow::bail!("nobody waits for this search any more");
        }
        let key = match chat.agent_id.as_str() {
            "" => chat.session_id.clone(),
            agent => super::child_chat(&chat.session_id, agent),
        };
        if is_hidden(&key) {
            return Ok(true);
        }
        match look_in(snapshot, &chat, &key, &looking, &mut pieces, &mut unindexed) {
            Ok((mut best, whole)) => {
                found.hits.append(&mut best.hits);
                found.left_out += usize::from(!whole);
            }
            // The others can be read.
            Err(err) if is_damage(&err) => {
                tracing::warn!(?err, "a saved chat could not be searched");
                found.left_out += 1;
                found.damaged = true;
            }
            Err(err) => return Err(err),
        }
        if found.hits.len() >= GATHERED.max(limit) {
            ended_at = Some((chat.updated_at, chat.chat));
        }
        Ok(ended_at.is_none())
    })?;
    best_first(&mut found.hits);
    let more_here = found.hits.len() > from.skip + limit;
    found.hits = std::mem::take(&mut found.hits)
        .into_iter()
        .skip(from.skip)
        .take(limit)
        .collect();
    found.next = if more_here {
        Some(Place {
            after: Some(start),
            skip: from.skip + limit,
        })
    } else {
        ended_at.map(|after| Place {
            after: Some(after),
            skip: 0,
        })
    };
    Ok(found)
}

impl ConversationStore {
    /// Messages that have all of `words`, the best of the chats used last
    /// first (blocking). Chats that are only in memory come with the first
    /// page.
    pub fn search(
        &self,
        words: &Words,
        from: Option<Place>,
        limit: usize,
        stop: &Stop,
    ) -> Result<Found> {
        let mut found = match self.saver() {
            Some(saver) => saver.search(words, from.unwrap_or_default(), limit, stop)?,
            None => Found::default(),
        };
        if from.is_none() {
            let mut hits = self.search_unwritten(words);
            hits.append(&mut found.hits);
            best_first(&mut hits);
            // Written meanwhile, or a reply of which the file has the beginning.
            let mut seen = HashSet::new();
            hits.retain(|hit| {
                seen.insert((hit.session_id.clone(), hit.agent_id.clone(), hit.item))
            });
            hits.truncate(limit.max(GATHERED));
            found.hits = hits;
        }
        // Deleted while this was looking.
        if let Some(saver) = self.saver() {
            found
                .hits
                .retain(|hit| !saver.db.is_hidden(&hit.session_id));
        }
        Ok(found)
    }

    /// The same in what is only in memory: the last moment, and all of a chat
    /// that is not saved or cannot be.
    fn search_unwritten(&self, words: &Words) -> Vec<Hit> {
        let looking = Looking::new(words);
        let mut hits = Vec::new();
        for log in self.logs.iter() {
            // Copied, so that nobody who has something to say waits.
            let (key, messages) = (log.key().clone(), log.said_unwritten());
            drop(log);
            let mut best = Best::default();
            for (id, seq, item) in messages.into_iter().rev() {
                let at = stored::encode(&item).ok().and_then(|(_, at, _)| at);
                let message = Message {
                    key: &key,
                    id,
                    seq,
                    at,
                    item,
                };
                best.add(looking.hit(message, looking.now));
                if best.is_enough() {
                    break;
                }
            }
            hits.append(&mut best.hits);
        }
        hits
    }
}

impl TailLog {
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
                )
            })
            .map(|((item, id), seq)| (*id, *seq, item.clone()))
            .collect()
    }
}

impl Saver {
    fn search(&self, words: &Words, from: Place, limit: usize, stop: &Stop) -> Result<Found> {
        let mut held = self
            .index
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let reader = match &mut *held {
            Some(reader) => reader,
            none => none.insert(self.db.reader()?),
        };
        let is_hidden = |key: &str| self.db.is_hidden_chat(key);
        let found = reader.at_once(|chats| search(chats, is_hidden, words, from, limit, stop));
        if found.as_ref().map_or_else(is_damage, |found| found.damaged) {
            // Opened again by the next search, on what is then there.
            *held = None;
            self.index.damaged.store(true, Ordering::Relaxed);
            self.index.written();
        }
        found.context("the saved chats could not be searched")
    }
}

// ── Keeping the index ────────────────────────────────────────────────────

#[derive(Default)]
struct IndexSignal {
    written: bool,
    closed: bool,
}

/// The index of the saved chats, and the thread that keeps it.
#[derive(Default)]
pub(super) struct Index {
    /// For searches, one at a time. Opened by the first.
    reader: Mutex<Option<Reader>>,
    signal: Arc<(Mutex<IndexSignal>, Condvar)>,
    /// A search found it damaged.
    damaged: AtomicBool,
    /// It was started anew. Once: damage that is still there is not its own.
    renewed: AtomicBool,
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
        std::thread::Builder::new()
            .name("chat-index".into())
            .spawn(move || Self::keep_index(&weak, &signal))?;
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
        if self.index.damaged.swap(false, Ordering::Relaxed) {
            self.renew_index(&mut self.db.writer());
        }
        let mut behind = reader.behind()?;
        behind.retain(|(chat, key, _)| !unreadable.contains(chat) && !self.db.is_hidden_chat(key));
        let (mut later, first) = (false, Instant::now());
        for (chat, _, updated_at) in behind {
            let part = match reader.next_part(chat, updated_at <= quiet_since, said_in) {
                Ok(Some(part)) => part,
                Ok(None) => {
                    later = true;
                    continue;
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
            if indexed.as_ref().is_err_and(is_damage) && self.renew_index(&mut writer) {
                return Ok(Next::More);
            }
            indexed?;
            drop(writer);
            // Asking for the list again costs less than many short chats do.
            if first.elapsed() > REST {
                return Ok(Next::More);
            }
        }
        Ok(if later { Next::Later } else { Next::Written })
    }

    /// Something in the file is damaged: if it may be the index, start that
    /// anew. Whether it did, so whoever failed can try again.
    pub(super) fn renew_index(&self, writer: &mut Writer<'_>) -> bool {
        if self.index.renewed.swap(true, Ordering::Relaxed) {
            return false;
        }
        tracing::warn!("the search index of the saved chats may be damaged: it is made anew");
        let renewed = writer.renew_index();
        if let Err(err) = &renewed {
            tracing::error!(
                ?err,
                "the search index of the saved chats is damaged and stays off"
            );
        }
        self.index.written();
        renewed.is_ok()
    }
}
