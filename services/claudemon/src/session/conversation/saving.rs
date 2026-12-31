//! Saving chats as they happen, and reading them back.
//!
//! The live log is what is written: each saved log knows up to which sequence
//! it is on disk ([`Saved::seq`]), and one background thread writes what every
//! log gained since, all of them in one transaction, a few times a second. So
//! a push only marks its log; a streamed reply costs one row a write, however
//! many fragments it came in; and a write that failed has lost nothing, the
//! next one takes it along.
//!
//! What this module promises its callers:
//!
//! - A session is saved from [`ConversationStore::open_chat`] on, until it is
//!   deleted. Its log continues the saved chat: same numbers, for good.
//! - [`ConversationStore::forget`] frees the log once it is on disk. Until
//!   then, and as long as the disk refuses, the chat is read from memory.
//! - A log lets go of its oldest items only when they are on disk, up to
//!   [`MAX_UNSAVED_ITEMS`].
//! - Reads ([`ConversationStore::snapshot_window`],
//!   [`ConversationStore::whole_chat`]) go on into the store where the log
//!   ends, and use only the store for a session with no log.
//! - Without a usable `chats.db` everything works as it did before there was
//!   one, and [`ConversationStore::chats_problem`] says why.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::source::Cursor;
use super::{
    stored, ConversationDelta, ConversationItem, ConversationStore, ConversationWindow, LogEpoch,
    TailLog, MAX_CONVERSATION_ITEMS,
};
use crate::session::summary_source::{project, SummarySource};
use crate::store::chats::{Batch, ChatDb, Head, Row, Select};

#[cfg(test)]
pub(super) mod tests;

/// How long what was said waits for more before it is written.
const WRITE_EVERY: Duration = Duration::from_millis(400);
/// The longest pause between tries while the disk refuses.
const RETRY_AT_MOST: Duration = Duration::from_secs(30);
/// This many unwritten items in one log are written at once.
const WRITE_NOW_ITEMS: usize = 1000;
/// What a log holds at most while nothing can be written: beyond it, the
/// oldest unsaved items are lost.
const MAX_UNSAVED_ITEMS: usize = 4 * MAX_CONVERSATION_ITEMS;
/// How often a [`ConversationStore::flush_chats`] asks again while a record
/// is being taken in.
const RECORD_WAIT: Duration = Duration::from_millis(5);

/// What a saved log knows of its copy in the store.
#[derive(Default)]
pub(super) struct Saved {
    provider: Option<String>,
    /// Everything up to this sequence is in the store.
    seq: u64,
    /// The store holds items older than the log's first: the sequence of the
    /// chat's oldest.
    pub(super) older: Option<u64>,
    /// Items from this id on are to be deleted from the store.
    cut: Option<u64>,
    /// Waiting for the writer already.
    queued: bool,
    /// The session ended: the log goes once it is written.
    ended: bool,
    /// Items were let go of unsaved, which was logged once.
    lost: bool,
    /// A record of the source is being taken in: the log is not written until
    /// it is complete, so a record and its place in the source go together.
    pub(super) mid_record: bool,
    /// How much of its source the log holds; `cursor_saved`: that is in the
    /// store as well.
    pub(super) cursor: Option<Cursor>,
    pub(super) cursor_saved: bool,
    /// The log's last sequence when the agent's present life began.
    pub(super) life_from: u64,
    /// The chat holds something the user or the agent said; and did before
    /// the agent's present life.
    pub(super) messages: bool,
    pub(super) messages_before_life: bool,
}

impl Saved {
    /// How many of the `overflow` oldest items may go, and whether that loses
    /// any.
    pub(super) fn evictable(&mut self, overflow: usize, seqs: &[u64]) -> (usize, bool) {
        if overflow == 0 {
            return (0, false);
        }
        let on_disk = seqs.partition_point(|seq| *seq <= self.seq);
        let must = seqs.len().saturating_sub(MAX_UNSAVED_ITEMS);
        let go = overflow.min(on_disk.max(must));
        if on_disk > 0 && go > 0 {
            self.older.get_or_insert(seqs[0]);
        }
        let loses = go > on_disk;
        if loses && !std::mem::replace(&mut self.lost, true) {
            tracing::error!(
                kept = MAX_UNSAVED_ITEMS,
                "a chat that cannot be saved has grown too long to hold: its oldest messages are lost"
            );
        }
        (go, loses)
    }

    pub(super) fn cut_from(&mut self, id: u64) {
        self.cut = Some(self.cut.map_or(id, |cut| cut.min(id)));
    }

    fn unwritten(&self, log_seq: u64) -> bool {
        log_seq > self.seq || self.cut.is_some() || !self.cursor_saved
    }
}

/// Whether the user or the agent said this. An error the driver put into the
/// chat has no message id.
fn is_message(item: &ConversationItem) -> bool {
    matches!(item, ConversationItem::UserMessage { .. }) || item.message_id().is_some()
}

/// The saved chats of this engine run, or why there are none.
pub(super) enum Chats {
    Open(Arc<Saver>),
    Unavailable(String),
}

#[derive(Default)]
struct Signal {
    /// Sessions whose log has something to write.
    waiting: HashSet<String>,
    /// Flushes asked for, and the last one that was answered.
    asked: u64,
    answered: u64,
    /// The last write failed, and why.
    failing: Option<String>,
    /// Sessions the last write left out, a record of theirs being taken in.
    left_out: bool,
    hurry: bool,
    closed: bool,
}

#[derive(Default)]
struct Bell(Mutex<Signal>, Condvar);

impl Bell {
    fn lock(&self) -> MutexGuard<'_, Signal> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, signal: MutexGuard<'a, Signal>, until: Instant) -> MutexGuard<'a, Signal> {
        let left = until.saturating_duration_since(Instant::now());
        self.1
            .wait_timeout(signal, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

/// Writes the saved logs, on a thread of its own.
pub(super) struct Saver {
    db: ChatDb,
    logs: Arc<DashMap<String, TailLog>>,
    bell: Arc<Bell>,
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.bell.lock().closed = true;
        self.bell.1.notify_all();
    }
}

enum Gain {
    Nothing,
    /// A record is being taken in: later.
    MidRecord,
    Items(Gathered),
}

/// What a log had to write, taken under its lock and written outside of it.
struct Gathered {
    session_id: String,
    provider: Option<String>,
    seq: u64,
    cut: Option<u64>,
    cursor: Option<Cursor>,
    items: Vec<(u64, u64, ConversationItem)>,
}

impl Gathered {
    fn batch(&self) -> Batch {
        let rows = self.items.iter().filter_map(|(id, seq, item)| {
            let (kind, at, body) = stored::encode(item)
                .inspect_err(|err| tracing::error!(?err, "an item could not be stored"))
                .ok()?;
            let (id, seq) = (*id, *seq);
            Some(Row {
                id,
                seq,
                kind,
                at,
                body,
            })
        });
        Batch {
            session_id: self.session_id.clone(),
            provider: self.provider.clone(),
            seq: self.seq,
            cut: self.cut,
            cursor: self.cursor.as_ref().map(Cursor::to_json),
            rows: rows.collect(),
        }
    }
}

impl Saver {
    fn start(db: ChatDb, logs: Arc<DashMap<String, TailLog>>) -> std::io::Result<Arc<Self>> {
        let bell = Arc::new(Bell::default());
        let saver = Arc::new(Self {
            db,
            logs,
            bell: bell.clone(),
        });
        let weak = Arc::downgrade(&saver);
        std::thread::Builder::new()
            .name("chat-writer".into())
            .spawn(move || Self::run(&weak, &bell))?;
        Ok(saver)
    }

    fn run(saver: &Weak<Self>, bell: &Bell) {
        let mut pause = WRITE_EVERY;
        loop {
            let mut signal = bell.lock();
            while signal.waiting.is_empty() && signal.asked == signal.answered && !signal.closed {
                signal = bell.1.wait(signal).unwrap_or_else(PoisonError::into_inner);
            }
            let until = Instant::now() + pause;
            while !signal.closed && signal.asked == signal.answered && Instant::now() < until {
                // A disk that refuses is not asked more often for being behind.
                if signal.hurry && signal.failing.is_none() {
                    break;
                }
                signal = bell.wait(signal, until);
            }
            if signal.closed {
                return;
            }
            drop(signal);
            let Some(saver) = saver.upgrade() else { return };
            pause = if saver.write() {
                WRITE_EVERY
            } else {
                (pause * 2).min(RETRY_AT_MOST)
            };
        }
    }

    /// One write of everything waiting. Whether it worked.
    fn write(&self) -> bool {
        // Held from before anything is gathered: a delete takes it after it
        // removed the log, so what was gathered before is written before.
        let mut writer = self.db.writer();
        let (asked, sessions) = {
            let mut signal = self.bell.lock();
            if signal.closed {
                return true;
            }
            signal.hurry = false;
            (signal.asked, std::mem::take(&mut signal.waiting))
        };
        let (mut gathered, mut left_out) = (Vec::new(), Vec::new());
        for session in sessions {
            match self.gather(&session) {
                Gain::Items(gain) => gathered.push(gain),
                Gain::MidRecord => left_out.push(session),
                Gain::Nothing => {}
            }
        }
        let batches: Vec<Batch> = gathered.iter().map(Gathered::batch).collect();
        let result = if batches.is_empty() {
            Ok(())
        } else {
            writer.save(&batches)
        };
        // Before a delete can go on and the session start anew.
        for gain in &gathered {
            self.settle(gain, result.is_ok());
        }
        drop(writer);
        let mut signal = self.bell.lock();
        signal.left_out = !left_out.is_empty();
        signal.waiting.extend(left_out);
        signal.answered = asked;
        match &result {
            Ok(()) => {
                if signal.failing.take().is_some() {
                    tracing::info!("chats are being saved again");
                }
            }
            Err(err) => {
                let problem = format!("chats cannot be saved: {err:#}");
                if signal.failing.as_ref() != Some(&problem) {
                    tracing::error!("{problem}; they are held in memory and tried again");
                }
                signal.failing = Some(problem);
                let sessions = gathered.into_iter().map(|gain| gain.session_id);
                signal.waiting.extend(sessions);
            }
        }
        drop(signal);
        self.bell.1.notify_all();
        result.is_ok()
    }

    fn gather(&self, session_id: &str) -> Gain {
        let Some(mut log) = self.logs.get_mut(session_id) else {
            return Gain::Nothing;
        };
        let log = &mut *log;
        let Some(saved) = &mut log.saved else {
            return Gain::Nothing;
        };
        if saved.mid_record {
            return Gain::MidRecord;
        }
        saved.queued = false;
        // A chat begins with its first item, not with the agent's handshake.
        if log.seq == 0 {
            return Gain::Nothing;
        }
        let from = log.item_seqs.partition_point(|seq| *seq <= saved.seq);
        let items = (from..log.items.len())
            .map(|ix| {
                (
                    log.item_ids[ix],
                    log.item_seqs[ix],
                    stored::capped(&log.items[ix]),
                )
            })
            .collect();
        Gain::Items(Gathered {
            session_id: session_id.to_owned(),
            provider: saved.provider.clone(),
            seq: log.seq,
            cut: saved.cut.take(),
            cursor: saved.cursor.clone().filter(|_| !saved.cursor_saved),
            items,
        })
    }

    /// `gain` was written, or not: say so to its log, and let the log go if
    /// that was the last it was kept for.
    fn settle(&self, gain: &Gathered, written: bool) {
        let gone = self.logs.remove_if_mut(&gain.session_id, |_, log| {
            let Some(saved) = &mut log.saved else {
                return false;
            };
            if !written {
                saved.queued = true;
                if let Some(cut) = gain.cut {
                    saved.cut_from(cut);
                }
                return false;
            }
            saved.seq = saved.seq.max(gain.seq);
            saved.cursor_saved |= saved.cursor == gain.cursor;
            let done = saved.ended && !saved.unwritten(log.seq);
            log.let_go_of_oldest();
            done
        });
        if gone.is_some() {
            crate::memory::release_soon();
        }
    }

    /// Have `session_id`'s log written, its lock held by the caller.
    fn queue(&self, session_id: &str, saved: &mut Saved, hurry: bool) {
        let queued = std::mem::replace(&mut saved.queued, true);
        if queued && !hurry {
            return;
        }
        let mut signal = self.bell.lock();
        let idle = signal.waiting.is_empty();
        if !queued {
            signal.waiting.insert(session_id.to_owned());
        }
        let hurry = hurry && !std::mem::replace(&mut signal.hurry, true);
        drop(signal);
        if idle || hurry {
            self.bell.1.notify_all();
        }
    }

    /// `whole`: also what is only complete with the record being taken in.
    fn flush(&self, timeout: Duration, whole: bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let mut signal = self.bell.lock();
            signal.asked += 1;
            let mine = signal.asked;
            self.bell.1.notify_all();
            while signal.answered < mine && !signal.closed {
                if Instant::now() >= deadline {
                    return false;
                }
                signal = self.bell.wait(signal, deadline);
            }
            if signal.closed || signal.failing.is_some() {
                return false;
            }
            if !signal.left_out || !whole {
                return true;
            }
            drop(signal);
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(RECORD_WAIT);
        }
    }

    /// The selected items of a saved chat, oldest first.
    fn part(&self, session_id: &str, select: Select) -> Option<(Head, Part)> {
        let read = self.db.read(session_id, select);
        let (head, rows) = read
            .inspect_err(|err| {
                tracing::error!(session = %session_id, ?err, "a saved chat could not be read");
            })
            .ok()??;
        let mut part = Part::default();
        let mut unknown = 0;
        for row in rows {
            match stored::decode(&row.kind, &row.body) {
                Ok(item) => {
                    part.items.push(item);
                    part.ids.push(row.id);
                    part.seqs.push(row.seq);
                }
                Err(_) => unknown += 1,
            }
        }
        if unknown > 0 {
            tracing::warn!(session = %session_id, unknown, "a saved chat holds items this version does not know; they are kept, not shown");
        }
        Some((head, part))
    }
}

/// Consecutive items of a chat.
#[derive(Debug, Clone, Default)]
struct Part {
    items: Vec<ConversationItem>,
    ids: Vec<u64>,
    seqs: Vec<u64>,
}

impl Part {
    /// The same with `earlier` in front.
    fn after(mut self, mut earlier: Part) -> Part {
        earlier.items.append(&mut self.items);
        earlier.ids.append(&mut self.ids);
        earlier.seqs.append(&mut self.seqs);
        earlier
    }
}

/// The end of a saved chat, read by [`ConversationStore::load_chat`] for a log
/// that is about to continue it.
#[derive(Debug, Clone)]
pub struct SavedChat {
    head: Head,
    end: Part,
    cursor: Option<Cursor>,
    messages: bool,
    messages_before_life: bool,
}

/// Everything there is of a chat; see [`ConversationStore::whole_chat`].
pub struct WholeChat {
    pub seq: u64,
    pub items: Vec<ConversationItem>,
    /// Its beginning is lost.
    pub truncated: bool,
}

fn name_of(session_id: &str, head: &Head) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "saved chat name v1".hash(&mut hasher);
    session_id.hash(&mut hasher);
    head.hash(&mut hasher);
    // As `idle_name`: a JavaScript reader compares it exactly.
    hasher.finish() & ((1u64 << 53) - 1)
}

impl ConversationStore {
    // ── The file ─────────────────────────────────────────────────────────

    /// Save chats in the file at `path` from here on (blocking). One that
    /// cannot be opened is left as it is and chats stay in memory: see
    /// [`Self::chats_problem`]. Before any session starts, and once.
    pub fn save_chats_in(&self, path: &Path) {
        let opened = ChatDb::open(path).and_then(|db| Ok(Saver::start(db, self.logs.clone())?));
        let chats = match opened {
            Ok(saver) => Chats::Open(saver),
            Err(err) => {
                tracing::error!(
                    path = %path.display(),
                    ?err,
                    "the saved chats could not be opened: chats are only kept in memory, and earlier ones cannot be read; the file was left as it is"
                );
                Chats::Unavailable(format!("saved chats could not be opened: {err:#}"))
            }
        };
        let _ = self.chats.set(chats);
    }

    fn saver(&self) -> Option<&Arc<Saver>> {
        match self.chats.get()? {
            Chats::Open(saver) => Some(saver),
            Chats::Unavailable(_) => None,
        }
    }

    /// Why chats are not being saved right now, for people; `None` when they
    /// are.
    pub fn chats_problem(&self) -> Option<String> {
        match self.chats.get()? {
            Chats::Open(saver) => saver.bell.lock().failing.clone(),
            Chats::Unavailable(why) => Some(why.clone()),
        }
    }

    /// Wait until everything pushed so far is on disk (blocking). `false` when
    /// it is not: the disk refused, or `timeout` passed first.
    pub fn flush_chats(&self, timeout: Duration) -> bool {
        self.saver().is_none_or(|saver| saver.flush(timeout, true))
    }

    /// The engine is stopping: write what is left and save nothing more
    /// (blocking). `agents_stay`: agents keep running for the next engine,
    /// which reads a record that was only half taken in again.
    pub fn close_chats(&self, agents_stay: bool, timeout: Duration) {
        let Some(saver) = self.saver() else { return };
        if !agents_stay {
            for mut log in self.logs.iter_mut() {
                if let Some(saved) = &mut log.saved {
                    saved.mid_record = false;
                }
            }
        }
        if !saver.flush(timeout, !agents_stay) {
            tracing::error!("the engine stops with something of its chats not saved");
        }
        saver.bell.lock().closed = true;
        saver.bell.1.notify_all();
    }

    // ── Opening and ending a session ─────────────────────────────────────

    /// Read the end of `session_id`'s saved chat for [`Self::open_chat`]
    /// (blocking). `None` when it has none.
    pub fn load_chat(&self, session_id: &str) -> Option<SavedChat> {
        let saver = self.saver()?;
        saver.db.head(session_id)?;
        let select = Select {
            since: None,
            before: None,
            below: None,
            limit: MAX_CONVERSATION_ITEMS,
        };
        let (head, end) = saver.part(session_id, select)?;
        let facts = || -> anyhow::Result<_> {
            let cursor = saver.db.cursor(session_id)?;
            let cursor = cursor.and_then(|json| Cursor::from_json(&json));
            let from = cursor.as_ref().map_or(0, |cursor| cursor.from);
            Ok((
                cursor,
                saver.db.has_messages(session_id, u64::MAX)?,
                saver.db.has_messages(session_id, from)?,
            ))
        };
        let (cursor, messages, messages_before_life) = facts()
            .inspect_err(|err| tracing::error!(session = %session_id, ?err, "a saved chat's place could not be read"))
            .unwrap_or((None, true, true));
        Some(SavedChat {
            head,
            end,
            cursor,
            messages,
            messages_before_life,
        })
    }

    /// `session_id` starts, resumes or is picked up again: save its log from
    /// here on, continuing `chat` when it has one ([`Self::load_chat`]). The
    /// log then holds the chat's end, sent out as one `reset` delta, before
    /// its driver says anything. Without a usable `chats.db` this does
    /// nothing, and the log starts empty.
    pub fn open_chat(&self, session_id: &str, provider: &str, chat: Option<SavedChat>) {
        self.deleted.remove(session_id);
        let Some(saver) = self.saver() else { return };
        let delta = {
            let mut entry = self.logs.entry(session_id.to_string()).or_default();
            let log = &mut *entry;
            // A log still here is of the life before. A saved one holds what
            // the store may not have yet; any other is not this chat's.
            let held = log.saved.is_some();
            if !held {
                *log = self.log_to_append_to(session_id);
            }
            log.opened = true;
            log.sealed = true;
            log.epoch = LogEpoch::default();
            let saved = log.saved.get_or_insert_with(|| Saved {
                cursor_saved: true,
                ..Saved::default()
            });
            saved.provider = Some(provider.to_owned());
            saved.ended = false;
            saved.mid_record = false;
            // Written to since it was loaded, by a life that had just ended.
            let chat = match chat {
                Some(chat) if !held && saver.db.head(session_id) != Some(chat.head) => {
                    self.load_chat(session_id)
                }
                chat => chat,
            };
            if let Some(chat) = chat {
                if !held {
                    saved.cursor = chat.cursor;
                    saved.messages = chat.messages;
                    saved.messages_before_life = chat.messages_before_life;
                }
                // What the log holds already is as new or newer.
                let below = log.item_ids.first().copied().unwrap_or(u64::MAX);
                let mut end = chat.end;
                let keep = end.ids.partition_point(|id| *id < below);
                end.items.truncate(keep);
                end.ids.truncate(keep);
                end.seqs.truncate(keep);
                let whole = Part {
                    items: std::mem::take(&mut log.items),
                    ids: std::mem::take(&mut log.item_ids),
                    seqs: std::mem::take(&mut log.item_seqs),
                }
                .after(end);
                (log.items, log.item_ids, log.item_seqs) = (whole.items, whole.ids, whole.seqs);
                saved.older = chat
                    .head
                    .first_seq
                    .filter(|first| log.item_seqs.first().is_none_or(|held| first < held));
                log.let_go_of_oldest();
            }
            let log_seq = log.seq;
            if let Some(saved) = &mut log.saved {
                saved.life_from = log_seq;
                if saved.unwritten(log_seq) {
                    saver.queue(session_id, saved, false);
                }
            }
            (!log.items.is_empty()).then(|| ConversationDelta {
                session_id: session_id.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset: true,
                items: log.items.clone(),
                reactions: None,
            })
        };
        if let Some(delta) = delta {
            let _ = self.tx.send(delta);
        }
    }

    /// `session_id` runs with a log that is not saved, though it may have a
    /// saved chat: that chat is served until the log has something, and is
    /// left as it is.
    pub fn open_unsaved(&self, session_id: &str) {
        if self.saver().is_none() {
            return;
        }
        self.deleted.remove(session_id);
        let mut log = self.logs.entry(session_id.to_string()).or_default();
        log.reset_log();
        log.saved = None;
        log.opened = true;
    }

    /// The log of a saved session ends: it goes once it is written. `false`
    /// when the session is not a saved one.
    pub(super) fn end_saved(&self, session_id: &str) -> bool {
        let Some(saver) = self.saver() else {
            return false;
        };
        let mut is_saved = false;
        let gone = self.logs.remove_if_mut(session_id, |_, log| {
            let seq = log.seq;
            let Some(saved) = &mut log.saved else {
                return false;
            };
            is_saved = true;
            saved.ended = true;
            saved.mid_record = false;
            // Nothing was ever said, or nothing since the last write.
            if seq == 0 || !saved.unwritten(seq) {
                return true;
            }
            saver.queue(session_id, saved, true);
            false
        });
        if gone.is_some() {
            crate::memory::release_soon();
        }
        is_saved
    }

    /// Whether `session_id`'s log is being saved.
    pub fn is_saved(&self, session_id: &str) -> bool {
        self.logs
            .get(session_id)
            .is_some_and(|log| log.saved.is_some())
    }

    /// The log a push starts for a session without one. A driver still winding
    /// down after its session ended goes on with the saved chat; only the store
    /// has the rest, and the log goes again once this is written.
    pub(super) fn log_to_append_to(&self, session_id: &str) -> TailLog {
        let head = self.saver().and_then(|saver| saver.db.head(session_id));
        let Some(head) = head else {
            return TailLog::default();
        };
        TailLog {
            seq: head.seq,
            opened: true,
            sealed: true,
            saved: Some(Saved {
                seq: head.seq,
                older: head.first_seq,
                ended: true,
                cursor_saved: true,
                life_from: head.seq,
                messages: true,
                messages_before_life: true,
                ..Saved::default()
            }),
            ..TailLog::default()
        }
    }

    /// `log` changed (it gained `pushed`), its lock held by the caller.
    pub(super) fn save_soon(
        &self,
        session_id: &str,
        log: &mut TailLog,
        pushed: Option<&[ConversationItem]>,
    ) {
        let (Some(saver), Some(saved)) = (self.saver(), &mut log.saved) else {
            return;
        };
        saved.messages = saved.messages || pushed.is_some_and(|items| items.iter().any(is_message));
        // The writer waits for the record's end, which asks again.
        if saved.mid_record {
            return;
        }
        let behind = log.items.len() >= WRITE_NOW_ITEMS
            && log.item_seqs[log.item_seqs.len() - WRITE_NOW_ITEMS] > saved.seq;
        saver.queue(session_id, saved, behind);
    }

    // ── Deleting ─────────────────────────────────────────────────────────

    /// Delete the saved chats of `sessions` for good, with their logs, so that
    /// their text is in the file no more (blocking). A driver that is still
    /// winding down cannot start one again. An error means text may be left on
    /// disk: ask again later. Either way no reader finds them.
    pub fn delete_chats(&self, sessions: &[String]) -> anyhow::Result<()> {
        let saver = match self.chats.get() {
            Some(Chats::Open(saver)) => saver,
            Some(Chats::Unavailable(why)) => anyhow::bail!("{why}"),
            None => return Ok(()),
        };
        for session in sessions {
            if saver.db.head(session).is_some() || self.is_saved(session) {
                self.deleted.insert(session.clone(), ());
                self.logs.remove(session);
            }
        }
        saver.db.writer().delete(sessions)
    }

    // ── Reading ──────────────────────────────────────────────────────────

    /// Whether a chat of `session_id` is saved, whether or not it has a log.
    pub fn has_saved(&self, session_id: &str) -> bool {
        self.saver()
            .and_then(|saver| saver.db.head(session_id))
            .is_some_and(|head| head.first_seq.is_some())
    }

    /// The name of what the store has of `session_id` now: the same as an
    /// earlier read's [`ConversationWindow::idle_epoch`] only when that read
    /// served what one now would.
    pub(crate) fn saved_name(&self, session_id: &str) -> Option<u64> {
        let head = self.saver()?.db.head(session_id)?;
        head.first_seq?;
        Some(name_of(session_id, &head))
    }

    /// The newest `limit` items (after `since`, when given), plus the sequence
    /// of the first returned item so a client can tell whether older items
    /// remain. Only the returned items are cloned. Without a `limit`, every
    /// matching item a log retains (at most [`MAX_CONVERSATION_ITEMS`]).
    /// `since` filters by each item's last update sequence: coalesced assistant
    /// text advances its sequence without adding an item, so array positions
    /// cannot be used as cursors.
    /// `before` ends the window just short of that sequence: a client pages
    /// back by passing the `window_first_seq` it holds, and gets the `limit`
    /// items that precede it, each exactly once. (Only the newest item is
    /// ever coalesced, so the sequence of a window's first item is stable.)
    ///
    /// Of a saved chat, items the log no longer retains (all of them, with no
    /// log) are read from the store: that blocks, see
    /// [`Self::window_in_memory`]. `None` when there is neither.
    pub fn snapshot_window(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> Option<ConversationWindow> {
        match self.window_in_memory(session_id, since, before, limit) {
            Memory::Whole(window) => Some(window),
            Memory::Ends(window, missing) => {
                let older = self.saver()?.part(session_id, missing);
                let Some((_, older)) = older else {
                    return Some(window);
                };
                let part = Part {
                    items: window.items,
                    ids: window.item_ids,
                    seqs: window.window_first_seq.into_iter().collect(),
                }
                .after(older);
                Some(ConversationWindow {
                    window_first_seq: part.seqs.first().copied(),
                    items: part.items,
                    item_ids: part.ids,
                    ..window
                })
            }
            Memory::None => {
                let select = Select {
                    since,
                    before,
                    below: None,
                    limit: limit.unwrap_or(MAX_CONVERSATION_ITEMS),
                };
                let (head, part) = self.saver()?.part(session_id, select)?;
                Some(ConversationWindow {
                    seq: head.seq,
                    epoch: None,
                    first_seq: head.first_seq?,
                    idle_epoch: Some(name_of(session_id, &head)),
                    window_first_seq: part.seqs.first().copied(),
                    items: part.items,
                    item_ids: part.ids,
                })
            }
        }
    }

    /// [`Self::snapshot_window`] as far as the log answers it, never waiting
    /// for the disk.
    pub(crate) fn window_in_memory(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> Memory {
        let Some(l) = self.logs.get(session_id).filter(|log| log.begun()) else {
            return Memory::None;
        };
        let end = before.map_or(l.items.len(), |before| {
            l.item_seqs.partition_point(|seq| *seq < before)
        });
        let start = since.map_or(0, |since| l.item_seqs.partition_point(|seq| *seq <= since));
        let start = match limit {
            Some(limit) => start.max(end.saturating_sub(limit)),
            None => start,
        }
        .min(end);
        let window = ConversationWindow {
            seq: l.seq,
            epoch: Some(l.epoch.0),
            idle_epoch: None,
            first_seq: l.first_seq(),
            window_first_seq: (start < end).then(|| l.item_seqs[start]),
            items: l.items[start..end].to_vec(),
            item_ids: l.item_ids[start..end].to_vec(),
        };
        let missing = limit
            .unwrap_or(MAX_CONVERSATION_ITEMS)
            .saturating_sub(end - start);
        let older = l.saved.as_ref().is_some_and(|saved| saved.older.is_some());
        // The sequence before the log's first item: `since` may lie past it.
        let ends_at = l.item_ids.first().map_or(l.seq, |id| id - 1);
        if !older || missing == 0 || start > 0 || since.is_some_and(|since| since >= ends_at) {
            return Memory::Whole(window);
        }
        Memory::Ends(
            window,
            Select {
                since,
                before,
                below: Some(ends_at + 1),
                limit: missing,
            },
        )
    }

    /// Every item there is of `session_id`'s chat, from the log and the store
    /// (blocking): for a reader of the whole conversation. `None` when there
    /// is neither.
    pub fn whole_chat(&self, session_id: &str) -> Option<WholeChat> {
        let held = self
            .logs
            .get(session_id)
            .filter(|log| log.begun())
            .map(|log| {
                let older = log
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.older.is_some());
                let below = log.item_ids.first().copied().unwrap_or(log.seq + 1);
                (
                    log.seq,
                    log.items.clone(),
                    log.history_truncated,
                    older.then_some(below),
                )
            });
        let (below, held) = match held {
            Some((seq, items, truncated, None)) => {
                return Some(WholeChat {
                    seq,
                    items,
                    truncated,
                })
            }
            Some((seq, items, truncated, below)) => (below, Some((seq, items, truncated))),
            None => (None, None),
        };
        let select = Select {
            since: None,
            before: None,
            below,
            limit: usize::MAX,
        };
        let read = self
            .saver()
            .and_then(|saver| saver.part(session_id, select));
        match (held, read) {
            (Some((seq, mut items, truncated)), read) => {
                let missing = read.is_none();
                let mut all = read.map(|(_, part)| part.items).unwrap_or_default();
                all.append(&mut items);
                Some(WholeChat {
                    seq,
                    items: all,
                    truncated: truncated || missing,
                })
            }
            (None, Some((head, part))) => Some(WholeChat {
                seq: head.seq,
                items: part.items,
                truncated: false,
            }),
            (None, None) => None,
        }
    }

    /// The status-summary projection of the chat: of the log, or with no log
    /// of the end of the saved chat, which is then read (blocking).
    pub fn summary_source(&self, session_id: &str) -> SummarySource {
        if let Some(l) = self.logs.get(session_id).filter(|log| log.begun()) {
            // Under the log's lock: never clone arbitrary tool inputs/results.
            let older = l.saved.as_ref().is_some_and(|saved| saved.older.is_some());
            return project(
                session_id,
                l.seq,
                l.first_seq(),
                l.history_truncated || older,
                l.items.iter().zip(l.item_seqs.iter().copied()),
            );
        }
        let select = Select {
            since: None,
            before: None,
            below: None,
            limit: MAX_CONVERSATION_ITEMS,
        };
        let read = self
            .saver()
            .and_then(|saver| saver.part(session_id, select));
        match read {
            Some((head, part)) => {
                let first = head.first_seq.unwrap_or(head.seq);
                let older = part.seqs.first().is_some_and(|held| *held > first);
                project(
                    session_id,
                    head.seq,
                    first,
                    older,
                    part.items.iter().zip(part.seqs.iter().copied()),
                )
            }
            None => project(session_id, 0, 0, false, std::iter::empty()),
        }
    }
}

/// How far a window is answered by the log.
pub(crate) enum Memory {
    Whole(ConversationWindow),
    /// The log's part of it, and what of the store comes before.
    Ends(ConversationWindow, Select),
    /// There is no log.
    None,
}

#[cfg(test)]
impl ConversationStore {
    /// As if the process had been killed: nothing more is written.
    pub(crate) fn close_chats_as_killed(&self) {
        let saver = self.saver().expect("chats are open");
        // A write that has begun ends first.
        let _writer = saver.db.writer();
        saver.bell.lock().closed = true;
    }

    /// The writing connection, held: nothing is saved meanwhile.
    pub(crate) fn hold_writer(&self) -> crate::store::chats::Writer<'_> {
        self.saver().expect("chats are open").db.writer()
    }
}
