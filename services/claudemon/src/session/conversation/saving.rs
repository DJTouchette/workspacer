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
//!   [`Most::unsaved`].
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

use anyhow::Context;
use dashmap::DashMap;
use time::OffsetDateTime;

use super::decisions::time_of;
use super::linked::Via;
use super::links::StoredNames;
use super::search::Index;
use super::source::Cursor;
use super::{
    counts, stored, ConversationDelta, ConversationItem, ConversationStore, ConversationWindow,
    LogEpoch, Most, TailLog, MAX_CONVERSATION_ITEMS,
};
use crate::providers::adapter::managed_adapter;
use crate::session::evidence::SessionUse;
use crate::session::{SessionMode, SessionState};
use crate::store::chats::index::{is_index_damage, PiecesLeft};
use crate::store::chats::{
    is_damage, owner, About, Batch, ChatDb, Head, Kinds, Select, Writer, Written,
};
use crate::store::{history::HistoryFacts, Db};

#[cfg(test)]
pub(super) mod tests;

/// How long what was said waits for more before it is written.
const WRITE_EVERY: Duration = Duration::from_millis(400);
/// The longest pause between tries while the disk refuses.
const RETRY_AT_MOST: Duration = Duration::from_secs(30);
/// This many unwritten items in one log are written at once.
const WRITE_NOW_ITEMS: usize = 1000;
/// How much of a deleted chat is taken out at a time, and the rest after it.
const DELETE_BYTES: usize = 8 << 20;
const DELETE_REST: Duration = Duration::from_millis(10);
/// The first pause before a delete that is not finished is tried again; it
/// doubles up to [`RETRY_AT_MOST`].
const TIDY_AGAIN: Duration = Duration::from_secs(1);
/// How long the engine's stop waits for the index thread to let go of the file.
const INDEX_STOPS: Duration = Duration::from_secs(2);
/// How much longer it waits for its chats while their file is written anew.
const REWRITE_ENDS: Duration = Duration::from_secs(20);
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
    /// The same of a write that is under way.
    cutting: Option<u64>,
    /// Items that changed where they stand, by id: they are written again.
    pub(super) changed: Vec<u64>,
    /// What the items name that are only in the store.
    pub(super) named: StoredNames,
    /// Waiting for the writer already.
    queued: bool,
    /// How often the writer took what is new, and which of these is in the store.
    taken: u64,
    stored: u64,
    /// The session ended: the log goes once it is written.
    pub(super) ended: bool,
    /// Until everything up to this sequence is in the store, nothing of the log
    /// goes unsaved: it has what the store had, which is written anew, or a long
    /// turn that came at once.
    pub(super) holds_until: u64,
    /// Items were let go of unsaved, which was logged once.
    pub(super) lost: bool,
    /// A record of the source is being taken in: the log is not written until
    /// it is complete, so a record and its place in the source go together.
    pub(super) mid_record: bool,
    /// How much of its source the log holds; `cursor_saved`: that is in the
    /// store as well.
    pub(super) cursor: Option<Cursor>,
    pub(super) cursor_saved: bool,
    /// The log's last sequence when the agent's present life began.
    pub(super) life_from: u64,
    /// Only here while [`super::import`] adds to a chat nobody runs: it holds
    /// no more than what is not written yet and the last few items.
    pub(super) importing: bool,
    /// The chat holds something the user or the agent said; and did before
    /// the agent's present life.
    pub(super) messages: bool,
    pub(super) messages_before_life: bool,
    /// How much of [`TailLog::used`] is in the store.
    used: (u64, u64),
    /// Where the session runs.
    cwd: Option<String>,
    /// The chat is a new one, whatever the store still holds under its id.
    anew: bool,
    /// Why this chat is not written any more; it stays in memory while the
    /// session runs.
    given_up: Option<&'static str>,
}

/// The sessions that were there before this engine. The engine before may have
/// been killed in the moment before what was said was written, and had shown
/// it: its numbers were given out, and are not in the store. A reader that
/// holds one of them goes on from there (`since`), often with nothing but the
/// number. So what this engine adds to such a chat is numbered from the time
/// it began, which is above all that any engine before it gave.
pub(super) struct Before {
    sessions: dashmap::DashSet<String>,
    numbers: u64,
}

impl Before {
    fn now(sessions: HashSet<String>) -> Self {
        // Microseconds, more than anything is pushed in one; since 2026, for
        // shorter numbers.
        let since = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600);
        let since = std::time::SystemTime::now().duration_since(since);
        Self {
            sessions: sessions.into_iter().collect(),
            numbers: since.map_or(0, |since| since.as_micros() as u64),
        }
    }
}

/// Why a chat is given up ([`Saved::given_up`]), as people read it.
const WRITTEN_ELSEWHERE: &str = "a chat is no longer saved here: another Workspacer engine on the same data folder writes it too";
const DAMAGED: &str = "a chat can no longer be saved: the file with the saved chats is damaged";

impl Saved {
    /// How many of the `overflow` oldest items may go, and whether that loses
    /// any.
    pub(super) fn evictable(&mut self, overflow: usize, seqs: &[u64], most: Most) -> (usize, bool) {
        if overflow == 0 {
            return (0, false);
        }
        let on_disk = seqs.partition_point(|seq| *seq <= self.seq);
        let must = match self.seq < self.holds_until {
            true => 0,
            false => seqs.len().saturating_sub(most.unsaved()),
        };
        let go = overflow.min(on_disk.max(must));
        if on_disk > 0 && go > 0 {
            self.older.get_or_insert(seqs[0]);
        }
        let loses = go > on_disk;
        if loses && !std::mem::replace(&mut self.lost, true) {
            tracing::error!(
                kept = most.unsaved(),
                "a chat that cannot be saved has grown too long to hold: its oldest messages are lost"
            );
        }
        (go, loses)
    }

    pub(super) fn cut_from(&mut self, id: u64) {
        self.cut = Some(self.cut.map_or(id, |cut| cut.min(id)));
        self.named = StoredNames::default();
    }

    /// What the store has from this id on is not to be read: it is deleted, or
    /// about to be.
    pub(super) fn cut(&self) -> Option<u64> {
        self.cut.into_iter().chain(self.cutting).min()
    }

    /// Everything up to this sequence is in the store.
    pub(super) fn written(&self) -> u64 {
        self.seq
    }

    /// This many of the newest items are held.
    pub(super) fn keeps(&self, most: Most) -> usize {
        if self.importing {
            most.0.min(super::file::LAST_WORDS)
        } else {
            most.0
        }
    }

    /// Everything up to this sequence can be read from the store by anybody.
    fn stored(&self) -> u64 {
        if self.given_up.is_some() {
            return 0;
        }
        self.seq
    }

    fn unwritten(&self, log_seq: u64) -> bool {
        self.given_up.is_none()
            && (log_seq > self.seq
                || self.cut.is_some()
                || !self.changed.is_empty()
                || !self.cursor_saved)
    }
}

impl TailLog {
    /// Everything up to this sequence is in the store as well.
    pub(super) fn stored_to(&self) -> u64 {
        self.saved.as_ref().map_or(0, Saved::stored)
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
    /// The file turned out to be damaged, and how. Stays until the next start.
    damaged: Option<String>,
    /// A delete left something to do, and when to try it next.
    tidy_at: Option<Instant>,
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
    pub(super) db: ChatDb,
    /// `state.db`: which sessions were deleted from History.
    pub(super) state: Db,
    logs: Arc<DashMap<String, TailLog>>,
    use_store: Arc<std::sync::OnceLock<counts::KeepUse>>,
    bell: Arc<Bell>,
    pub(super) index: Index,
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
    Items(Box<Gathered>),
}

/// What a log had to write, taken under its lock and written outside of it.
struct Gathered {
    key: String,
    provider: Option<String>,
    cwd: Option<String>,
    anew: bool,
    seq: u64,
    cut: Option<u64>,
    /// See [`Saved::changed`].
    changed: Vec<u64>,
    cursor: Option<Cursor>,
    /// See [`Saved::taken`].
    nth: u64,
    used: Option<SessionUse>,
    items: Vec<(u64, u64, ConversationItem)>,
    /// They are read from a file, and may be old.
    imported: bool,
}

impl Gathered {
    fn batch(&self) -> Batch {
        let rows = self.items.iter().filter_map(|(id, seq, item)| {
            stored::row(*id, *seq, item)
                .inspect_err(|err| tracing::error!(?err, "an item could not be stored"))
                .ok()
        });
        let said_at = || {
            let last = self.items.iter().rev();
            let at = last.filter_map(|(_, _, item)| time_of(item)).next()?;
            Some((at.unix_timestamp_nanos() / 1_000_000) as i64)
        };
        let (session_id, agent_id) = owner(&self.key);
        Batch {
            session_id: session_id.to_owned(),
            agent_id: agent_id.to_owned(),
            said_at: self.imported.then(said_at).flatten(),
            provider: self.provider.clone(),
            cwd: self.cwd.clone(),
            anew: self.anew,
            seq: self.seq,
            cut: self.cut,
            cursor: self.cursor.as_ref().map(Cursor::to_json),
            used: self.used.as_ref().map(counts::numbers),
            rows: rows.collect(),
        }
    }
}

impl Saver {
    fn start(
        db: ChatDb,
        state: Db,
        logs: Arc<DashMap<String, TailLog>>,
        use_store: Arc<std::sync::OnceLock<counts::KeepUse>>,
    ) -> std::io::Result<Arc<Self>> {
        let bell = Arc::new(Bell::default());
        // What the last engine left to do.
        bell.lock().tidy_at = Some(Instant::now());
        let saver = Arc::new(Self {
            db,
            state,
            logs,
            use_store,
            bell: bell.clone(),
            index: Index::default(),
        });
        let weak = Arc::downgrade(&saver);
        let uncounted = weak.clone();
        std::thread::Builder::new()
            .name("chat-writer".into())
            .spawn(move || Self::run(&weak, &bell))?;
        std::thread::Builder::new()
            .name("chat-counts".into())
            .spawn(move || Self::count_earlier(&uncounted))?;
        saver.start_index()?;
        Ok(saver)
    }

    fn run(saver: &Weak<Self>, bell: &Bell) {
        let (mut pause, mut tidy_pause) = (WRITE_EVERY, TIDY_AGAIN);
        loop {
            let mut signal = bell.lock();
            let due = |signal: &Signal| signal.tidy_at.is_some_and(|at| at <= Instant::now());
            while signal.waiting.is_empty()
                && signal.asked == signal.answered
                && !signal.closed
                && !due(&signal)
            {
                signal = match signal.tidy_at {
                    Some(at) => bell.wait(signal, at),
                    None => bell.1.wait(signal).unwrap_or_else(PoisonError::into_inner),
                };
            }
            if due(&signal) && !signal.closed {
                signal.tidy_at = None;
                drop(signal);
                let Some(saver) = saver.upgrade() else { return };
                if saver.tidy() {
                    tidy_pause = TIDY_AGAIN;
                } else {
                    saver.tidy_in(tidy_pause);
                    tidy_pause = (tidy_pause * 2).min(RETRY_AT_MOST);
                }
                continue;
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

    /// The engine is stopping.
    pub(super) fn is_closed(&self) -> bool {
        self.bell.lock().closed
    }

    pub(super) fn tidy_in(&self, pause: Duration) {
        let mut signal = self.bell.lock();
        let at = Instant::now() + pause;
        signal.tidy_at = Some(signal.tidy_at.map_or(at, |was| was.min(at)));
        drop(signal);
        self.bell.1.notify_all();
    }

    /// Delete what is due, and empty the store's log. Whether nothing is left
    /// that another try could do.
    fn tidy(&self) -> bool {
        for session in self.db.due() {
            // This thread is the one that saves messages.
            let save = || {
                self.write();
            };
            match self.delete_with(&session, save) {
                Ok(true) => self.is_deleted(&session),
                Ok(false) => return false,
                Err(err) if is_damage(&err) => {
                    self.note_damage(&err);
                    // The next start tries again.
                    self.db.hide(&session, false);
                }
                Err(err) => {
                    tracing::warn!(?err, "a deleted session's chat is not deleted yet");
                    return false;
                }
            }
        }
        self.db.writer().empty_log()
    }

    /// Take the chat of `session`, which is hidden, out of the store. An error
    /// means all of it is still there; `false` that the rest goes later, and
    /// nobody finds what is left.
    pub(super) fn delete(&self, session: &str) -> anyhow::Result<bool> {
        self.delete_with(session, || ())
    }

    /// Nobody finds it any more, so a long one can go little by little.
    /// `between`: what is done meanwhile.
    fn delete_with(&self, session: &str, between: impl Fn()) -> anyhow::Result<bool> {
        let mut began = false;
        loop {
            let mut writer = self.db.writer();
            if !self.db.is_hidden(session) {
                // It was replaced by a new one, or somebody was faster.
                return Ok(true);
            }
            let mut go_on =
                |writer: &mut Writer<'_>| match writer.delete_part(session, DELETE_BYTES) {
                    Ok(true) => None,
                    Ok(false) => {
                        began = true;
                        Some(writer.delete(session))
                    }
                    Err(err) => Some(Err(err)),
                };
            let done = match go_on(&mut writer) {
                Some(Err(err))
                    if is_damage(&err)
                        && !err.is::<PiecesLeft>()
                        && self.renew_damaged_index(&mut writer) =>
                {
                    go_on(&mut writer)
                }
                done => done,
            };
            match done {
                None => began = true,
                Some(Ok(())) => {
                    if !writer.empty_log() {
                        self.tidy_in(TIDY_AGAIN);
                    }
                    return Ok(true);
                }
                Some(Err(err)) if began && !is_damage(&err) => {
                    tracing::warn!(%session, ?err, "the rest of a deleted chat goes later");
                    // With the writer, or a new chat may have taken its place.
                    self.db.hide(session, true);
                    self.tidy_in(TIDY_AGAIN);
                    return Ok(false);
                }
                Some(Err(err)) => {
                    if !writer.empty_log() {
                        self.tidy_in(TIDY_AGAIN);
                    }
                    return Err(err);
                }
            }
            if self.is_closed() {
                self.db.hide(session, true);
                return Ok(false);
            }
            drop(writer);
            between();
            std::thread::sleep(DELETE_REST);
        }
    }

    /// The deleted chat of `session` is gone: it need not be remembered.
    fn is_deleted(&self, session: &str) {
        if let Err(err) = self.state.clear_deleted_sessions(&[session.to_owned()]) {
            tracing::warn!(%session, ?err, "a finished delete is still noted");
        }
    }

    /// Whatever failed, `err` may say that the chats are damaged. Where only
    /// their index is, all of them can be read.
    pub(super) fn note_damage(&self, err: &anyhow::Error) {
        if err.is::<PiecesLeft>() {
            tracing::warn!(?err, "a deleted chat is not all gone from the disk");
            return;
        }
        if !is_damage(err) || is_index_damage(err) {
            return;
        }
        let mut signal = self.bell.lock();
        if signal.damaged.is_none() {
            tracing::error!(?err, "the file with the saved chats is damaged");
            signal.damaged = Some(format!("the file with the saved chats is damaged, some of them cannot be read or deleted: {err:#}"));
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
                Gain::Items(gain) => gathered.push(*gain),
                Gain::MidRecord => left_out.push(session),
                Gain::Nothing => {}
            }
        }
        let batches: Vec<Batch> = gathered.iter().map(Gathered::batch).collect();
        let mut damaged = Vec::new();
        let saved = if batches.is_empty() {
            Ok(Written::default())
        } else {
            writer.save(&batches)
        };
        let saved = match saved {
            // A damaged index must not keep the chats from being saved.
            Err(err) if is_damage(&err) && self.renew_damaged_index(&mut writer) => {
                writer.save(&batches)
            }
            saved => saved,
        };
        let result = match saved {
            // Nor must one damaged chat keep the others.
            Err(err) if is_damage(&err) => {
                self.note_damage(&err);
                self.save_each(&mut writer, &gathered, &batches, &mut damaged)
            }
            result => result,
        };
        let refused = |gain: &Gathered| {
            let is = |keys: &[String]| keys.contains(&gain.key);
            if is(&damaged) {
                Some(DAMAGED)
            } else {
                let written = result.as_ref().ok()?;
                is(&written.refused).then_some(WRITTEN_ELSEWHERE)
            }
        };
        // Before a delete can go on and the session start anew.
        for gain in &gathered {
            self.settle(gain, result.is_ok(), refused(gain));
        }
        drop(writer);
        if result.is_ok() {
            // Sessions that run were told as it was said.
            for gain in &gathered {
                if let Some(used) = &gain.used {
                    self.tell_use(&gain.key, used);
                }
            }
        }
        let result = result.map(|written| {
            for session in &written.replaced {
                self.is_deleted(session);
                self.tidy_in(Duration::ZERO);
            }
            if gathered.iter().any(|gain| gain.cut.is_some()) {
                // What was taken back is still in the write-ahead log.
                self.tidy_in(Duration::ZERO);
            }
            if !gathered.is_empty() {
                self.index.written();
            }
        });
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
                let sessions = gathered.into_iter().map(|gain| gain.key);
                signal.waiting.extend(sessions);
            }
        }
        drop(signal);
        self.bell.1.notify_all();
        result.is_ok()
    }

    /// Write every batch by itself. `damaged` gets the keys of the chats that
    /// are in a damaged part of the file.
    fn save_each(
        &self,
        writer: &mut Writer<'_>,
        gathered: &[Gathered],
        batches: &[Batch],
        damaged: &mut Vec<String>,
    ) -> anyhow::Result<Written> {
        let mut all = Written::default();
        for (gain, batch) in gathered.iter().zip(batches) {
            match writer.save(std::slice::from_ref(batch)) {
                Ok(written) => {
                    all.refused.extend(written.refused);
                    all.replaced.extend(written.replaced);
                }
                Err(err) if is_damage(&err) => damaged.push(gain.key.clone()),
                Err(err) => return Err(err),
            }
        }
        Ok(all)
    }

    fn gather(&self, key: &str) -> Gain {
        let Some(mut log) = self.logs.get_mut(key) else {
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
        if saved.given_up.is_some() {
            return Gain::Nothing;
        }
        // A chat begins with its first item, not with the agent's handshake.
        if log.seq == 0 {
            return Gain::Nothing;
        }
        let from = log.item_seqs.partition_point(|seq| *seq <= saved.seq);
        let changed = std::mem::take(&mut saved.changed);
        let items = (0..log.items.len())
            .filter(|ix| *ix >= from || changed.contains(&log.item_ids[*ix]))
            .map(|ix| {
                (
                    log.item_ids[ix],
                    log.item_seqs[ix],
                    stored::capped(&log.items[ix]),
                )
            })
            .collect();
        saved.cutting = saved.cut.take();
        let waiting = log.beside.to_save();
        if saved.cursor.is_none() && !waiting.is_empty() && !saved.ended {
            // A log of an ended session may not know the cursor in the store.
            saved.cursor = Some(Cursor::default());
        }
        if let Some(cursor) = &mut saved.cursor {
            if cursor.waiting != waiting {
                cursor.waiting = waiting;
                saved.cursor_saved = false;
            }
        }
        saved.taken += 1;
        Gain::Items(Box::new(Gathered {
            key: key.to_owned(),
            provider: saved.provider.clone(),
            cwd: saved.cwd.clone(),
            anew: saved.anew,
            imported: saved.importing,
            seq: log.seq,
            cut: saved.cutting,
            changed,
            cursor: saved.cursor.clone().filter(|_| !saved.cursor_saved),
            nth: saved.taken,
            used: (counts::numbers(&log.used) != saved.used).then(|| log.used.clone()),
            items,
        }))
    }

    /// `gain` was written, or not: say so to its log, and let the log go if
    /// that was the last it was kept for. `refused`: it never will be.
    fn settle(&self, gain: &Gathered, written: bool, refused: Option<&'static str>) {
        let gone = self.logs.remove_if_mut(&gain.key, |_, log| {
            let Some(saved) = &mut log.saved else {
                return false;
            };
            saved.cutting = None;
            if let Some(why) = refused {
                tracing::error!(session = %owner(&gain.key).0, "{why}");
                saved.given_up = Some(why);
                return saved.ended;
            }
            if !written {
                saved.queued = true;
                if let Some(cut) = gain.cut {
                    saved.cut_from(cut);
                }
                saved.changed.extend(&gain.changed);
                return false;
            }
            saved.anew = false;
            saved.stored = gain.nth;
            saved.seq = saved.seq.max(gain.seq);
            if let Some(used) = &gain.used {
                saved.used = counts::numbers(used);
            }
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

    /// How the saved chat `key` stands, if there is one.
    pub(super) fn head(&self, key: &str) -> Option<Head> {
        match owner(key) {
            (session_id, "") => self.db.head(session_id),
            (session_id, agent_id) => self.db.child_head(session_id, agent_id).ok()?,
        }
    }

    /// The selected items of a saved chat, oldest first; `None` when there is
    /// no such chat. An error is a chat that is there and cannot be read.
    pub(super) fn part(&self, key: &str, select: Select) -> anyhow::Result<Option<(Head, Part)>> {
        let (session_id, agent_id) = owner(key);
        let read = self.db.read(session_id, agent_id, select);
        let read = read.inspect_err(|err| {
            tracing::error!(session = %session_id, ?err, "a saved chat could not be read");
            self.note_damage(err);
        });
        let Some((head, rows)) = read.context("this chat cannot be read")? else {
            return Ok(None);
        };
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
        Ok(Some((head, part)))
    }

    /// What the saved chat of `session_id` says it was used for (blocking).
    /// Not its row: after a kill that may count what was never written, and is
    /// heard again.
    fn used(&self, session_id: &str) -> Option<SessionUse> {
        let about = self.db.about(session_id).inspect_err(
            |err| tracing::error!(session = %session_id, ?err, "a saved chat could not be counted"),
        );
        Some(counts::of_chat(&about.ok()??))
    }

    /// Hand on the totals of the chat `key`: to the session's row here, or
    /// with none to its row in History.
    fn tell_use(&self, key: &str, used: &SessionUse) {
        let (session_id, child) = owner(key);
        // A subagent's are not its session's.
        if !child.is_empty() {
            return;
        }
        let here = (self.use_store.get()).is_none_or(|keep| keep(session_id, used));
        if !here {
            if let Err(err) = self.state.raise_use(session_id, used) {
                tracing::warn!(session = %session_id, ?err, "a session's prompts were not noted");
            }
        }
    }

    /// Sessions with a chat from before its prompts were counted: what the
    /// chat says goes into their rows.
    fn count_earlier(saver: &Weak<Self>) {
        let sessions = saver.upgrade().map(|saver| saver.state.never_prompted());
        let sessions = match sessions {
            Some(Ok(sessions)) => sessions,
            Some(Err(err)) => {
                tracing::warn!(?err, "sessions with no prompt were not looked for");
                return;
            }
            None => return,
        };
        for session in sessions {
            let Some(saver) = saver.upgrade() else { return };
            if saver.head(&session).is_some() {
                if let Some(used) = saver.used(&session) {
                    saver.tell_use(&session, &used);
                }
            }
        }
    }

    /// The items of these `kinds` with their ids in `ids`, of the chat `key`;
    /// `None` if it cannot be read.
    pub(super) fn of_kinds(
        &self,
        key: &str,
        kinds: &[&str],
        ids: std::ops::Range<u64>,
    ) -> Option<Vec<ConversationItem>> {
        let (session_id, agent_id) = owner(key);
        let found = self.db.of_kinds(session_id, agent_id, kinds, ids);
        let found = found.inspect_err(|err| {
            tracing::error!(session = %session_id, ?err, "a saved chat could not be read");
            self.note_damage(err);
        });
        let found = found.ok()?.into_iter();
        Some(
            found
                .filter_map(|(kind, body)| stored::decode(&kind, &body).ok())
                .collect(),
        )
    }

    /// Give every chat whose session is not in History a row there again. The
    /// row went with a `state.db` that was lost or put back from a copy: a
    /// delete notes the session, and `noted` ones are left out.
    pub(super) fn restore_history(&self, noted: &HashSet<String>) -> anyhow::Result<()> {
        let known = self.state.history_ids()?;
        let mut rows = Vec::new();
        for session in self.db.sessions() {
            if known.contains(&session) || noted.contains(&session) {
                continue;
            }
            match self.db.about(&session) {
                Ok(Some(about)) => rows.push((history_of(about), true)),
                Ok(None) => {}
                Err(err) => self.note_damage(&err),
            }
        }
        if !rows.is_empty() {
            self.state.record_history(&rows)?;
            let count = rows.len();
            tracing::warn!(
                count,
                "sessions with a saved chat were missing from History and are listed again"
            );
        }
        Ok(())
    }
}

/// The row of a stopped session, from what its chat says.
fn history_of(about: About) -> HistoryFacts {
    let used = counts::of_chat(&about);
    let at = |ms: i64| OffsetDateTime::from_unix_timestamp(ms / 1000);
    let mut state = SessionState::new(about.session_id, about.cwd);
    state.mode = SessionMode::Stopped;
    if let Some(provider) = &about.provider {
        state.provider = provider.as_str().into();
    }
    // The chat does not say what it ran on.
    state.transport_assumed = true;
    (state.user_prompts, state.tool_calls) = counts::numbers(&used);
    state.first_prompt = used.first_prompt;
    if let (Ok(started), Ok(updated)) = (at(about.created_at), at(about.updated_at)) {
        (state.started_at, state.updated_at) = (started, updated);
    }
    HistoryFacts::from_state(&state)
}

/// Consecutive items of a chat.
#[derive(Debug, Clone, Default)]
pub(super) struct Part {
    pub(super) items: Vec<ConversationItem>,
    pub(super) ids: Vec<u64>,
    pub(super) seqs: Vec<u64>,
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
    used: SessionUse,
}

impl SavedChat {
    /// Whether it holds what the agent of `life` said, as far as that was
    /// saved.
    pub fn heard(&self, life: &str) -> bool {
        self.cursor
            .as_ref()
            .is_some_and(|cursor| cursor.life == life)
    }

    pub fn last_seq(&self) -> u64 {
        self.head.seq
    }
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
    // 53 bits, so a JavaScript reader compares it exactly.
    hasher.finish() & ((1u64 << 53) - 1)
}

impl ConversationStore {
    // ── The file ─────────────────────────────────────────────────────────

    /// Save chats in the file at `path` from here on (blocking). One that
    /// cannot be opened is left as it is and chats stay in memory: see
    /// [`Self::chats_problem`]. Before any session starts, and once.
    ///
    /// `state` is the session database: chats whose sessions were deleted from
    /// it (by an engine that crashed, or an older one that knows of no chats)
    /// are gone for every reader at once and deleted by the writer, and ones
    /// it has no session for are listed in History again.
    pub fn save_chats_in(&self, path: &Path, state: &Db) {
        let mut before = state.history_ids().unwrap_or_else(|err| {
            tracing::error!(?err, "the sessions in History could not be listed");
            HashSet::new()
        });
        let opened = ChatDb::open(path).and_then(|db| {
            db.leave_alone(|provider| managed_adapter(&provider.into()).is_some())?;
            before.extend(db.sessions());
            let noted: HashSet<String> = state.deleted_sessions()?.into_iter().collect();
            for session in &noted {
                db.hide(session, true);
            }
            self.all_imports.known(db.import_notes()?);
            let (logs, use_store) = (self.logs.clone(), self.use_store.clone());
            let saver = Saver::start(db, state.clone(), logs, use_store)?;
            if let Err(err) = saver.restore_history(&noted) {
                tracing::warn!(
                    ?err,
                    "chats without a session in History were not looked for"
                );
            }
            Ok(saver)
        });
        let _ = self.before.set(Before::now(before));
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

    pub(super) fn saver(&self) -> Option<&Arc<Saver>> {
        match self.chats.get()? {
            Chats::Open(saver) => Some(saver),
            Chats::Unavailable(_) => None,
        }
    }

    /// Why no saved chat can be read at all, when that is so.
    pub fn chats_unavailable(&self) -> Option<&str> {
        match self.chats.get()? {
            Chats::Open(_) => None,
            Chats::Unavailable(why) => Some(why),
        }
    }

    /// What is wrong with the saved chats right now, for people: they are not
    /// being saved, or some cannot be read. `None` when all is well.
    pub fn chats_problem(&self) -> Option<String> {
        const UNSAVED: &str = "New messages are lost when Workspacer closes";
        let saver = match self.chats.get()? {
            Chats::Open(saver) => saver,
            Chats::Unavailable(why) => return Some(format!("{why}. {UNSAVED}")),
        };
        let mut unsaved = false;
        let mut problems: Vec<String> = {
            let signal = saver.bell.lock();
            unsaved |= signal.failing.is_some();
            let both = [&signal.failing, &signal.damaged];
            both.into_iter().flatten().cloned().collect()
        };
        let given_up: HashSet<&str> = (self.logs.iter())
            .filter_map(|log| log.saved.as_ref()?.given_up)
            .collect();
        unsaved |= !given_up.is_empty();
        problems.extend(given_up.into_iter().map(str::to_owned));
        let problems = problems.join("; ");
        match unsaved {
            true => Some(format!("{problems}. {UNSAVED}")),
            false => (!problems.is_empty()).then_some(problems),
        }
    }

    /// Wait until everything pushed so far is on disk (blocking). `false` when
    /// it is not: the disk refused, or `timeout` passed first.
    pub fn flush_chats(&self, timeout: Duration) -> bool {
        self.saver().is_none_or(|saver| saver.flush(timeout, true))
    }

    /// The same for the chat of `session_id` alone, as it is now: what others
    /// are in the middle of is not waited for.
    pub(crate) fn save_now(&self, session_id: &str, timeout: Duration) -> bool {
        let Some(saver) = self.saver() else {
            return true;
        };
        let deadline = Instant::now() + timeout;
        let mut taken = None;
        loop {
            {
                let mut log = self.logs.get_mut(session_id);
                let Some(log) = log.as_mut() else {
                    // It was let go of, which is once it is written.
                    return true;
                };
                let Some(saved) = &mut log.saved else {
                    return false;
                };
                if saved.given_up.is_some() {
                    return false;
                }
                if saved.stored > *taken.get_or_insert(saved.taken) {
                    return true;
                }
                saver.queue(session_id, saved, false);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !saver.flush(left, false) {
                return false;
            }
            if self.is_mid_record(session_id) {
                std::thread::sleep(RECORD_WAIT);
            }
        }
    }

    fn is_mid_record(&self, session_id: &str) -> bool {
        let log = self.logs.get(session_id);
        log.is_some_and(|log| log.saved.as_ref().is_some_and(|saved| saved.mid_record))
    }

    /// Whether the log of `key` can take in more of a file without losing what
    /// is not written yet. One that is never written has no such limit.
    pub(crate) fn has_room(&self, key: &str) -> bool {
        self.logs.get(key).is_none_or(|log| {
            let saved = log.saved.as_ref();
            let Some(saved) = saved.filter(|saved| saved.given_up.is_none()) else {
                return true;
            };
            let written = log.item_seqs.partition_point(|seq| *seq <= saved.seq);
            log.item_seqs.len() - written < log.most.unsaved() / 2
        })
    }

    pub(super) fn lost_any(&self, key: &str) -> bool {
        let log = self.logs.get(key);
        log.is_some_and(|log| log.saved.as_ref().is_some_and(|saved| saved.lost))
    }

    /// The engine is going to stop: nothing waits for a rewrite of the file any
    /// more, so what its agents say until they end is on disk at once.
    pub fn stop_rewriting(&self) {
        if let Some(saver) = self.saver() {
            saver.db.stop_rewriting();
        }
    }

    /// The engine is stopping: write what is left and save nothing more
    /// (blocking). `agents_stay`: agents keep running for the next engine,
    /// which reads a record that was only half taken in again.
    pub fn close_chats(&self, agents_stay: bool, timeout: Duration) {
        let Some(saver) = self.saver() else { return };
        self.imports_stop();
        for session in self.unfinished(|beside| !beside.waiting.is_empty()) {
            self.end_message(&session, false);
        }
        if !agents_stay {
            for mut log in self.logs.iter_mut() {
                if let Some(saved) = &mut log.saved {
                    saved.mid_record = false;
                }
            }
        }
        // Its second half cannot be given up.
        let more = match saver.db.stop_rewriting() {
            true => REWRITE_ENDS,
            false => Duration::ZERO,
        };
        if !saver.flush(timeout + more, !agents_stay) {
            tracing::error!("the engine stops with something of its chats not saved");
        }
        saver.bell.lock().closed = true;
        saver.bell.1.notify_all();
        saver.index.close();
        saver.index.wait_closed(INDEX_STOPS);
    }

    // ── Opening and ending a session ─────────────────────────────────────

    /// An engine before this one had `session_id`, though it may have been
    /// killed before it wrote so (see [`Before`]).
    pub fn was_here(&self, session_id: &str) {
        if let Some(before) = self.before.get() {
            before.sessions.insert(session_id.to_owned());
        }
    }

    /// Read the end of `session_id`'s saved chat for [`Self::open_chat`]
    /// (blocking). `None` when it has none.
    pub fn load_chat(&self, session_id: &str) -> Option<SavedChat> {
        self.load_end(session_id, self.most.0)
    }

    /// The same with only the last `limit` items.
    pub(super) fn load_end(&self, session_id: &str, limit: usize) -> Option<SavedChat> {
        let saver = self.saver()?;
        if let Err(err) = saver.db.writer().refresh(session_id) {
            tracing::error!(session = %session_id, ?err, "a saved chat could not be looked up");
            saver.note_damage(&err);
        }
        self.read_end(session_id, limit)
    }

    fn read_end(&self, session_id: &str, limit: usize) -> Option<SavedChat> {
        let saver = self.saver()?;
        saver.head(session_id)?;
        let select = Select {
            since: None,
            before: None,
            below: None,
            limit,
            kinds: None,
        };
        let (head, end) = saver.part(session_id, select).ok()??;
        let facts = || -> anyhow::Result<_> {
            let (session_id, agent_id) = owner(session_id);
            let cursor = saver.db.cursor(session_id, agent_id)?;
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
            used: saver.used(session_id).unwrap_or_default(),
        })
    }

    /// `session_id` starts, resumes or is picked up again: save its log from
    /// here on, continuing `chat` when it has one ([`Self::load_chat`]). It
    /// runs in `cwd`. The log then holds the chat's end, sent out as one
    /// `reset` delta, before its driver says anything. Its decisions are known
    /// by then ([`Self::set_decisions`]). Without a usable `chats.db` this
    /// does nothing, and the log starts empty.
    pub fn open_chat(
        &self,
        session_id: &str,
        provider: &str,
        cwd: Option<&str>,
        chat: Option<SavedChat>,
    ) {
        let _step = self.all_imports.step();
        self.deleted.remove(session_id);
        self.all_imports.deleting.remove(session_id);
        self.open_log(session_id, provider, cwd, chat, false);
        self.add_missing_decisions(session_id);
    }

    /// All after `from` in the chat just opened is of the agent's present life.
    pub fn life_goes_on(&self, session_id: &str, from: u64) {
        let mut log = self.logs.get_mut(session_id);
        if let Some(saved) = log.as_mut().and_then(|log| log.saved.as_mut()) {
            saved.life_from = from;
        }
    }

    /// `importing`: nobody runs it, and nobody is told.
    pub(super) fn open_log(
        &self,
        session_id: &str,
        provider: &str,
        cwd: Option<&str>,
        chat: Option<SavedChat>,
        importing: bool,
    ) {
        match cwd.filter(|cwd| !cwd.is_empty()) {
            // An import has no use for it, and nothing would drop it.
            _ if importing => None,
            Some(cwd) => self
                .folders
                .insert(owner(session_id).0.to_owned(), cwd.to_owned()),
            None => self.folders.remove(session_id).map(|(_, cwd)| cwd),
        };
        let Some(saver) = self.saver() else { return };
        // Of the life before.
        self.end_message(session_id, false);
        // One of the same id that was deleted and is still in the file goes
        // with this one's first write, and its note after that.
        let (owner, child) = owner(session_id);
        let is_own = child.is_empty();
        let anew = saver.db.is_hidden(owner);
        if !anew {
            saver.is_deleted(owner);
        }
        let used;
        let mut put = Vec::new();
        let delta = {
            let mut entry = self.logs.entry(session_id.to_string()).or_default();
            let log = &mut *entry;
            // A log still here is of the life before. A saved one holds what
            // the store may not have yet; any other is not this chat's.
            let held = (log.saved.as_ref()).is_some_and(|saved| saved.given_up.is_none());
            if !held {
                // But what the Hub put there: a terminal's chat is only opened
                // once its file is known.
                put = std::mem::take(&mut log.items);
                put.retain(|item| item.linked().is_some_and(|linked| linked.via == Via::Hub));
                put.append(&mut log.beside.waiting);
                *log = self.log_after(session_id, saver.head(session_id));
            }
            if importing {
                // For when the chat is there.
                log.beside.waiting.append(&mut put);
            }
            log.most = self.most;
            log.opened = true;
            log.sealed = true;
            log.epoch = LogEpoch::default();
            let saved = log.saved.get_or_insert_with(|| Saved {
                cursor_saved: true,
                ..Saved::default()
            });
            saved.provider = Some(provider.to_owned());
            saved.cwd = cwd.filter(|cwd| !cwd.is_empty()).map(str::to_owned);
            saved.anew |= anew;
            saved.ended = false;
            saved.importing = importing;
            saved.mid_record = false;
            // Written to since it was loaded, by a life that had just ended or
            // an import.
            let loaded = chat.as_ref().map(|chat| chat.head);
            let chat = if saver.head(session_id) != loaded {
                self.read_end(session_id, saved.keeps(log.most))
            } else {
                chat
            };
            if let Some(chat) = chat {
                let mut takes_waiting = !held;
                if !held {
                    saved.cursor = chat.cursor;
                    saved.messages = chat.messages;
                    saved.messages_before_life = chat.messages_before_life;
                } else if saved.cursor.is_none() {
                    // Something was added to the chat while nobody ran it.
                    saved.cursor = chat.cursor;
                    takes_waiting = true;
                }
                if let Some(cursor) = saved.cursor.as_ref().filter(|_| takes_waiting) {
                    log.beside.waits_again(&cursor.waiting);
                }
                counts::raise(&mut log.used, chat.used);
                // What the log holds already is as new or newer, and what it
                // took back may still be in the store.
                let held_from = log.item_ids.first().copied();
                let below = held_from.into_iter().chain(saved.cut()).min();
                let below = below.unwrap_or(u64::MAX);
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
                let first = chat.head.first_seq.filter(|first| *first < below);
                saved.older =
                    first.filter(|first| log.item_seqs.first().is_none_or(|held| first < held));
                log.let_go_of_oldest();
            }
            let log_seq = log.seq;
            used = log.used.clone();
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
        self.tell_use(session_id, &used);
        if importing {
            return;
        }
        if let Some(delta) = delta.filter(|_| is_own) {
            let _ = self.tx.send(delta);
        }
        self.know_names(session_id);
        if !put.is_empty() {
            self.put_beside(session_id, put);
        }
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

    /// Where the session of the log `session_id` runs.
    pub(super) fn cwd_of(&self, session_id: &str) -> Option<String> {
        self.logs.get(session_id)?.saved.as_ref()?.cwd.clone()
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
        let Some(saver) = self.saver() else {
            return self.log_after(session_id, None);
        };
        let mut log = self.log_after(session_id, saver.head(session_id));
        if log.opened {
            log.used = saver.used(session_id).unwrap_or_default();
        }
        log
    }

    /// An empty log that goes on after the saved chat `head`.
    fn log_after(&self, session_id: &str, head: Option<Head>) -> TailLog {
        let before = self.before.get();
        let before = before.filter(|before| before.sessions.contains(owner(session_id).0));
        let counts_from = before.map_or(0, |before| before.numbers);
        let Some(head) = head else {
            return TailLog {
                counts_from,
                most: self.most,
                ..TailLog::default()
            };
        };
        TailLog {
            most: self.most,
            seq: head.seq,
            counts_from,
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
        log.count(pushed.unwrap_or_default());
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

    /// Begin to delete the chat of `session_id`: from here on no reader finds
    /// it, a driver that is still winding down adds nothing to it, and its id
    /// can be started anew. [`Deletion::finish`] takes it out of the file;
    /// dropped without that, the chat is back.
    pub fn delete_chat(&self, session_id: &str) -> Deletion {
        let mut deletion = Deletion {
            conv: self.clone(),
            session: session_id.to_owned(),
            logs: Vec::new(),
            done: false,
            open: false,
        };
        let _step = self.all_imports.step();
        self.all_imports.deleting.insert(session_id.to_owned(), ());
        let Some(saver) = self.saver() else {
            return deletion;
        };
        // Its subagents' chats, which an import may be adding to.
        let children: Vec<String> = (self.logs.iter())
            .filter(|log| log.key() != session_id && owner(log.key()).0 == session_id)
            .map(|log| log.key().clone())
            .collect();
        let had_children = !children.is_empty();
        let children = children.iter().filter_map(|key| self.logs.remove(key));
        // One that is being imported is read again.
        deletion.logs.extend(children.filter(|(_, log)| {
            let saved = log.saved.as_ref();
            saved.is_some_and(|saved| !saved.importing)
        }));
        let is_there = had_children
            || self.is_saved(session_id)
            || saver.head(session_id).is_some()
            || saver.db.has_any(session_id).unwrap_or(true);
        if !is_there {
            return deletion;
        }
        deletion.open = true;
        self.deleted.insert(session_id.to_owned(), ());
        let saved = |_: &String, log: &TailLog| log.saved.is_some();
        deletion.logs.extend(self.logs.remove_if(session_id, saved));
        saver.db.hide(session_id, false);
        deletion
    }

    // ── Reading ──────────────────────────────────────────────────────────

    /// Whether a chat of `session_id` is saved, whether or not it has a log.
    pub fn has_saved(&self, session_id: &str) -> bool {
        self.saver()
            .and_then(|saver| saver.head(session_id))
            .is_some_and(|head| head.first_seq.is_some())
    }

    /// Whether anything of `session_id` can be read, live or saved.
    pub fn has_chat(&self, session_id: &str) -> bool {
        self.seq(session_id) > 0 || self.has_saved(session_id)
    }

    /// The name of what the store has of `session_id` now: the same as an
    /// earlier read's [`ConversationWindow::idle_epoch`] only when that read
    /// served what one now would.
    pub(crate) fn saved_name(&self, session_id: &str) -> Option<u64> {
        let head = self.saver()?.head(session_id)?;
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
    /// With `kinds`, as if the chat had no other items: `limit` counts these.
    /// `seq` and `first_seq` are the chat's own all the same.
    /// A saved chat that cannot be read is an error, unless the log has some
    /// of what was asked for: then that is all there is to see.
    pub fn read_window(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
        kinds: Option<&Kinds>,
    ) -> anyhow::Result<Option<ConversationWindow>> {
        let read = |select| match self.saver() {
            Some(saver) => saver.part(session_id, select),
            None => Ok(None),
        };
        Ok(
            match self.window_in_memory(session_id, since, before, limit, kinds) {
                Memory::Whole(window) => Some(window),
                Memory::Ends(window, missing) => {
                    let older = match read(missing) {
                        Err(err) if window.items.is_empty() => return Err(err),
                        older => older.ok().flatten(),
                    };
                    let Some((_, older)) = older else {
                        return Ok(Some(window));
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
                        kinds: kinds.cloned(),
                    };
                    let Some((head, part)) = read(select)? else {
                        return Ok(None);
                    };
                    head.first_seq.map(|first_seq| ConversationWindow {
                        seq: head.seq,
                        epoch: None,
                        first_seq,
                        idle_epoch: Some(name_of(session_id, &head)),
                        window_first_seq: part.seqs.first().copied(),
                        items: part.items,
                        item_ids: part.ids,
                    })
                }
            },
        )
    }

    /// [`Self::read_window`] of every kind, of a chat that cannot be read as of
    /// none.
    pub fn snapshot_window(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> Option<ConversationWindow> {
        self.read_window(session_id, since, before, limit, None)
            .ok()
            .flatten()
    }

    /// [`Self::read_window`] as far as the log answers it, never waiting
    /// for the disk.
    pub(crate) fn window_in_memory(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
        kinds: Option<&Kinds>,
    ) -> Memory {
        let Some(l) = self.logs.get(session_id).filter(|log| log.begun()) else {
            return Memory::None;
        };
        let end = before.map_or(l.items.len(), |before| {
            l.item_seqs.partition_point(|seq| *seq < before)
        });
        let start = since.map_or(0, |since| l.item_seqs.partition_point(|seq| *seq <= since));
        let start = start.min(end);
        let asked = |at: &usize| kinds.is_none_or(|k| k.has(stored::stored_name(&l.items[*at])));
        let mut found: Vec<usize> = (start..end)
            .rev()
            .filter(asked)
            .take(limit.unwrap_or(usize::MAX))
            .collect();
        found.reverse();
        let window = ConversationWindow {
            seq: l.seq,
            epoch: Some(l.epoch.0),
            idle_epoch: None,
            first_seq: l.first_seq(),
            window_first_seq: found.first().map(|at| l.item_seqs[*at]),
            items: found.iter().map(|at| l.items[*at].clone()).collect(),
            item_ids: found.iter().map(|at| l.item_ids[*at]).collect(),
        };
        let missing = limit
            .unwrap_or(MAX_CONVERSATION_ITEMS)
            .saturating_sub(found.len());
        let older = l.saved.as_ref().is_some_and(|saved| saved.older.is_some());
        // The sequence before the log's first item: `since` may lie past it.
        let ends_at = l.held_from() - 1;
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
                kinds: kinds.cloned(),
            },
        )
    }

    /// Every item there is of `session_id`'s chat, from the log and the store
    /// (blocking): for a reader of the whole conversation. `None` when there
    /// is neither, an error when all there is cannot be read.
    pub fn whole_chat(&self, session_id: &str) -> anyhow::Result<Option<WholeChat>> {
        let held = self
            .logs
            .get(session_id)
            .filter(|log| log.begun())
            .map(|log| {
                let older = log
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.older.is_some());
                let below = log.held_from();
                (
                    log.seq,
                    log.items.clone(),
                    log.history_truncated,
                    older.then_some(below),
                )
            });
        let (below, held) = match held {
            Some((seq, items, truncated, None)) => {
                return Ok(Some(WholeChat {
                    seq,
                    items,
                    truncated,
                }))
            }
            Some((seq, items, truncated, below)) => (below, Some((seq, items, truncated))),
            None => (None, None),
        };
        let select = Select {
            since: None,
            before: None,
            below,
            limit: usize::MAX,
            kinds: None,
        };
        let read = match self.saver() {
            Some(saver) => saver.part(session_id, select),
            None => Ok(None),
        };
        let read = match read {
            Err(err) if held.as_ref().is_none_or(|(_, items, _)| items.is_empty()) => {
                return Err(err)
            }
            read => read.ok().flatten(),
        };
        Ok(match (held, read) {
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
        })
    }
}

/// A delete of one chat that has begun ([`ConversationStore::delete_chat`]).
/// Blocking, both to finish and to drop.
pub struct Deletion {
    conv: ConversationStore,
    session: String,
    /// Its log and its subagents', with what may not be on disk yet.
    logs: Vec<(String, TailLog)>,
    done: bool,
    /// To be called off when dropped.
    open: bool,
}

/// What became of a chat that was to be deleted.
#[derive(Debug, PartialEq, Eq)]
pub enum Deleted {
    /// It is not in the store any more.
    Gone,
    /// The store cannot be opened, or is damaged where the chat is, so trying
    /// again is of no use now: nothing shows the chat, and the next engine
    /// that can deletes it. With what is wrong.
    Later(String),
}

impl Deletion {
    /// Take the chat out of the file. An error means it is still there, and
    /// back for every reader: try again later.
    pub fn finish(mut self) -> anyhow::Result<Deleted> {
        let saver = match self.conv.chats.get() {
            Some(Chats::Open(saver)) => saver,
            Some(Chats::Unavailable(why)) => return Ok(Deleted::Later(why.clone())),
            None => return Ok(Deleted::Gone),
        };
        let left_alone = saver.db.is_left_alone(&self.session);
        if left_alone {
            saver.db.hide(&self.session, false);
        }
        let deleted = match saver.delete(&self.session) {
            Ok(true) => Deleted::Gone,
            Ok(false) => Deleted::Later("the rest of it goes later".into()),
            Err(err) if is_damage(&err) => {
                saver.note_damage(&err);
                Deleted::Later(format!("{err:#}"))
            }
            Err(err) => {
                if left_alone {
                    saver.db.show(&self.session);
                }
                return Err(err);
            }
        };
        self.open = false;
        self.done = true;
        Ok(deleted)
    }
}

impl Drop for Deletion {
    fn drop(&mut self) {
        if !self.done {
            self.conv.all_imports.deleting.remove(&self.session);
        }
        if !self.open {
            return;
        }
        let Some(saver) = self.conv.saver() else {
            return;
        };
        // What was gathered before the delete began is not written by now.
        let _writer = saver.db.writer();
        let shown = |_: &String, (): &()| {
            saver.db.show(&self.session);
            true
        };
        let marked = self.conv.deleted.remove_if(&self.session, shown).is_some();
        if !marked {
            // The id is in use again, and its new chat may have taken the
            // place of this one. If not, this one still goes.
            if saver.db.is_hidden(&self.session) {
                saver.db.hide(&self.session, true);
                saver.tidy_in(Duration::ZERO);
            }
            return;
        }
        for (key, mut log) in self.logs.drain(..) {
            let seq = log.seq;
            let Some(saved) = &mut log.saved else {
                continue;
            };
            saved.ended = true;
            saved.mid_record = false;
            saved.queued = false;
            if seq == 0 || !saved.unwritten(seq) {
                continue;
            }
            if let dashmap::Entry::Vacant(place) = self.conv.logs.entry(key) {
                saver.queue(place.key(), saved, true);
                place.insert(log);
            }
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
        saver.index.close();
    }

    /// The writing connection, held: nothing is saved meanwhile.
    pub(crate) fn hold_writer(&self) -> crate::store::chats::Writer<'_> {
        self.saver().expect("chats are open").db.writer()
    }
}
