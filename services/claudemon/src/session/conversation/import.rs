//! Putting what only a provider's file has into the saved chat, for a session
//! nobody runs: one from before chats were saved, or one that went on outside
//! of Workspacer. (Of a terminal session that runs, [`super::tail`] does it.)
//!
//! An import adds to the chat's log like anybody else, so what it and a session
//! starting meanwhile say cannot get mixed up. It holds little of a file at a
//! time, waits for each part to be on disk, and saves with it how far it got:
//! one that was stopped anywhere goes on from there.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use dashmap::{DashMap, Entry};

use super::decisions::time_of;
use super::doubles::{self, Replayed};
use super::file::{for_each_line, record_id, FileReader, Gain, Held, Joining, Place};
use super::source::Cursor;
use super::stored::source_of;
use super::turns::Settled;
use super::{
    reactions, ConversationDelta, ConversationItem, ConversationStore, Decision, Preambles,
};

use crate::store::chats::{owner, ImportNote, LEFT_OUT_AFTER};

#[cfg(test)]
pub(super) mod tests;

/// An import writes what it has once it is this many items, or was read from
/// this many bytes.
pub(super) const PART_ITEMS: usize = 500;
pub(super) const PART_BYTES: u64 = 4 * 1024 * 1024;
/// An older engine's items are at the end of a chat until this one adds to it.
const LATEST: usize = 20;
/// How long a search leaves a file alone that could not be read.
const TRIED_AGAIN_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long one part may take to get to disk.
pub(super) const WRITE_WAIT: Duration = Duration::from_secs(60);

pub(super) type Holds = Arc<DashMap<String, Arc<Mutex<()>>>>;

/// What Workspacer knows of a session's messages that its file does not say.
#[derive(Default)]
pub struct History {
    pub preambles: Preambles,
    /// Where the session ran.
    pub cwd: Option<String>,
    pub decisions: Vec<Decision>,
    /// Another file of the same conversation is read after this one.
    pub more: bool,
    /// Nobody waits: rest as long as it works.
    pub slowly: bool,
    /// Somebody needs all of it: what cannot be written stays in memory.
    pub hold: bool,
    /// Its session goes on: what it lacks now would come behind that. One that
    /// was left out is read once more.
    pub goes_on: bool,
}

/// A file's length and when it was last written.
pub(crate) type FileStamp = (u64, std::time::SystemTime);

/// How chats were brought up for a search last.
#[derive(Default)]
pub(crate) struct Looked {
    pub began: Option<Instant>,
    /// When it was done with all of those used last, not only with those that
    /// run.
    pub at_latest: Option<Instant>,
}

/// The import of all earlier sessions (`daemon::chat_import`): what it is at,
/// and what it could not do.
#[derive(Default)]
pub(super) struct All {
    running: AtomicBool,
    /// When it last came to its end.
    ended: Mutex<Option<Instant>>,
    asked: tokio::sync::Notify,
    /// Held while chats are brought up for a search.
    looked: Arc<tokio::sync::Mutex<Looked>>,
    /// Sessions whose import left no chat; also in the store.
    notes: DashMap<String, ImportNote>,
    /// When a search last had a file read that could not be before, and that
    /// file's length and time then.
    tried_again: DashMap<String, (Instant, Option<FileStamp>)>,
    /// Sessions deleted since the engine started and not used again: their
    /// files may still be there, and are not to bring the chat back, for
    /// whoever looked the session up before that too. A delete that a crash cut
    /// off is finished by `Db::finish_deletes`, before anything is imported.
    pub(super) deleting: DashMap<String, ()>,
    /// Held while a chat is opened by who runs its session or begins to be
    /// deleted, and by an import for each step it takes only if neither was. So
    /// what an import added is there to be seen by who opens the chat, or to be
    /// deleted, and nothing comes after.
    pub(super) step: Mutex<()>,
}

impl All {
    pub(super) fn step(&self) -> MutexGuard<'_, ()> {
        self.step.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl All {
    pub(super) fn known(&self, notes: impl IntoIterator<Item = (String, ImportNote)>) {
        for (session, note) in notes {
            self.notes.insert(session, note);
        }
    }
}

/// For as long as the file of a chat is being read.
struct BeingRead<'a> {
    conv: &'a ConversationStore,
    key: &'a str,
}

impl Drop for BeingRead<'_> {
    fn drop(&mut self) {
        self.conv.end_reading(Some(self.key));
    }
}

impl ConversationStore {
    /// Whether chats are saved in a file.
    pub fn saves_chats(&self) -> bool {
        self.saver().is_some()
    }

    pub fn import_note(&self, session_id: &str) -> Option<ImportNote> {
        self.all_imports
            .notes
            .get(session_id)
            .map(|note| note.clone())
    }

    /// Whether `session_id` is being deleted, or was, and nobody used it since.
    pub fn is_deleting(&self, session_id: &str) -> bool {
        self.all_imports.deleting.contains_key(session_id)
    }

    /// Whether to read a file again that could not be read: when it is not as
    /// it was the last time, or that is a while ago.
    pub(crate) fn tries_again(&self, session_id: &str, file: Option<FileStamp>) -> bool {
        let tried = self.all_imports.tried_again.entry(session_id.to_owned());
        if let Entry::Occupied(tried) = &tried {
            let (at, before) = tried.get();
            if *before == file && at.elapsed() < TRIED_AGAIN_AFTER {
                return false;
            }
        }
        tried.insert((Instant::now(), file));
        true
    }

    /// Keep why `session_id`'s import left no chat, or that it left one
    /// (blocking).
    pub fn note_import(&self, session_id: &str, note: Option<ImportNote>) {
        let _step = self.all_imports.step();
        if !matches!(note, Some(ImportNote::Failed(_))) {
            self.all_imports.tried_again.remove(session_id);
        }
        if note.is_some() && self.is_deleting(session_id) {
            return;
        }
        let notes = &self.all_imports.notes;
        match notes.entry(session_id.to_owned()) {
            Entry::Occupied(noted) if note.is_none() => drop(noted.remove()),
            Entry::Vacant(_) if note.is_none() => {}
            noted => drop(noted.insert(note.clone().expect("the other arms had none"))),
        }
        self.write_note(session_id, note.as_ref());
    }

    /// The deleted session's id is used again (blocking).
    pub fn used_again(&self, session_id: &str) {
        if self.all_imports.deleting.remove(session_id).is_some() {
            self.forget_import(session_id);
        }
    }

    /// The session is gone: whatever its import came to is of no matter
    /// (blocking).
    pub fn forget_import(&self, session_id: &str) {
        self.all_imports.tried_again.remove(session_id);
        if self.all_imports.notes.remove(session_id).is_some() {
            self.write_note(session_id, None);
        }
    }

    fn write_note(&self, session_id: &str, note: Option<&ImportNote>) {
        if let Some(saver) = self.saver() {
            let mut writer = saver.db.writer();
            if let Err(err) = writer.note_import(session_id, note) {
                tracing::warn!(session = %session_id, ?err, "what came of an import was not kept");
            }
        }
    }

    /// Everything that could not be imported is to be tried anew (blocking).
    pub fn clear_import_notes(&self) {
        let notes = self.all_imports.notes.iter();
        let sessions: Vec<String> = notes.map(|note| note.key().clone()).collect();
        for session in sessions {
            self.note_import(&session, None);
        }
        self.end_reading(None);
    }

    pub fn importing_all(&self) -> bool {
        self.all_imports.running.load(Ordering::Relaxed)
    }

    pub fn set_importing_all(&self, is: bool) {
        self.all_imports.running.store(is, Ordering::Relaxed);
        if !is {
            let ended = self.all_imports.ended.lock();
            *ended.unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        }
    }

    /// How long ago the chats of all earlier sessions were up to their files;
    /// `None` when that is still to come.
    pub fn all_imported(&self) -> Option<Duration> {
        let ended = self.all_imports.ended.lock();
        let ended = *ended.unwrap_or_else(PoisonError::into_inner);
        ended.map(|at| at.elapsed())
    }

    pub fn ask_for_import(&self) {
        self.all_imports.asked.notify_one();
    }

    pub(crate) fn looked_for_search(&self) -> Arc<tokio::sync::Mutex<Looked>> {
        self.all_imports.looked.clone()
    }

    /// Until somebody asks for an import of all.
    pub async fn import_asked(&self) {
        self.all_imports.asked.notified().await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imported {
    /// The chat has all there is in the file.
    Whole,
    /// The session runs, and whoever drives it adds to the chat; or it was
    /// deleted.
    Not,
}

impl ConversationStore {
    /// Bring the saved chat `key` (a session's id, or
    /// [`super::child_chat`]) up to the file at `path`, and start it if there
    /// is none (blocking, for as long as the file is long). `reader` is made
    /// only when there is something to read.
    ///
    /// Any number of callers may ask at once: they wait for the same import.
    pub fn import_chat(
        &self,
        key: &str,
        provider: &str,
        path: &Path,
        reader: impl Fn() -> Box<dyn FileReader>,
        history: &History,
    ) -> Result<Imported> {
        if self.is_driven(key) {
            return Ok(Imported::Not);
        }
        let hold = self.imports.entry(key.to_owned()).or_default().clone();
        let result = {
            let _one = hold.lock().unwrap_or_else(PoisonError::into_inner);
            // The others that hold it: the map, and who waits.
            let wanted = || Arc::strong_count(&hold) > 2;
            self.import(key, provider, path, reader, history, &wanted)
        };
        drop(hold);
        self.imports
            .remove_if(key, |_, hold| Arc::strong_count(hold) == 1);
        result
    }

    /// Whether somebody runs `key`'s session and adds to its log.
    pub fn is_driven(&self, key: &str) -> bool {
        self.logs.get(key).is_some_and(|log| {
            let saved = log.saved.as_ref();
            log.opened && saved.is_none_or(|saved| !saved.ended && !saved.importing)
        })
    }

    /// Whether the saved chat `key` has everything the file at `path` has, as
    /// far as its length says (blocking, one small read). An error is a file
    /// that cannot be read.
    pub fn is_up_to(&self, key: &str, path: &Path) -> std::io::Result<bool> {
        let place = self.saved_place(key).unwrap_or_default();
        Ok(place.has_all_of(path)? && self.replayed(key, LATEST).is_empty())
    }

    /// The same of a session's transcripts, the one it is in last. None of the
    /// others need to be there.
    pub fn is_up_to_all(&self, key: &str, paths: &[std::path::PathBuf]) -> bool {
        let (last, others) = match paths {
            [others @ .., last] => (last, others),
            [] => return false,
        };
        let has = |path: &std::path::PathBuf| self.is_up_to(key, path);
        others.iter().all(|path| has(path).unwrap_or(true)) && has(last).unwrap_or(false)
    }

    /// What an older engine added to the chat `key` as it resumed the session,
    /// if any of that is among its `last` items.
    fn replayed(&self, key: &str, last: usize) -> Vec<Replayed> {
        let (session_id, agent_id) = owner(key);
        let rows = (self.saver()).map(|saver| saver.db.unnamed(session_id, agent_id, last));
        doubles::replayed(rows.and_then(Result::ok).unwrap_or_default())
    }

    /// Take those of them out of a chat nobody runs that are `there` anyway
    /// (blocking). How many that were.
    pub(crate) fn drop_replayed(
        &self,
        key: &str,
        there: impl Fn(&Replayed) -> bool,
    ) -> Result<usize> {
        let replayed = self.replayed(key, usize::MAX);
        let (out, kept): (Vec<_>, Vec<_>) = replayed.iter().partition(|one| there(one));
        let _step = self.all_imports.step();
        let Some(saver) = self.saver().filter(|_| !self.logs.contains_key(key)) else {
            return Ok(0);
        };
        if replayed.is_empty() {
            return Ok(0);
        }
        let out: Vec<u64> = out.iter().map(|one| one.id).collect();
        let kept = kept.iter();
        let kept: Vec<_> = kept
            .filter_map(|one| Some((one.id, source_of(&one.item)?)))
            .collect();
        tracing::info!(session = %key, out = out.len(), kept = kept.len(), "an older engine had added to a chat again what it has");
        saver.db.writer().name(key, &out, &kept)?;
        saver.index.written();
        Ok(out.len())
    }

    /// Whether an import of the chat `key` had to stop halfway (blocking).
    pub fn is_part(&self, key: &str) -> bool {
        let place = self.saved_place(key).unwrap_or_default();
        let is_part = place.files().any(|file| file.part);
        is_part
    }

    /// How much of its files the chat `key` holds.
    pub(super) fn saved_place(&self, key: &str) -> Option<Place> {
        let held = self.logs.get(key).and_then(|log| {
            let cursor = log.saved.as_ref()?.cursor.as_ref()?;
            Some(cursor.files.clone())
        });
        held.or_else(|| {
            let (session_id, agent_id) = owner(key);
            let cursor = self.saver()?.db.cursor(session_id, agent_id).ok()??;
            Some(Cursor::from_json(&cursor)?.files)
        })
    }

    fn import(
        &self,
        key: &str,
        provider: &str,
        path: &Path,
        reader: impl Fn() -> Box<dyn FileReader>,
        history: &History,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Imported> {
        let Some(saver) = self.saver() else {
            bail!(self.chats_problem().unwrap_or_default());
        };
        if self
            .is_up_to(key, path)
            .context("its file cannot be read")?
        {
            return Ok(Imported::Whole);
        }
        // What a life that just ended has left to write.
        if self.logs.contains_key(key) && !self.flush_chats(WRITE_WAIT) && !history.hold {
            bail!(self.not_written());
        }
        let _reading = self.begin_reading(key, history.goes_on)?;
        let there = doubles::in_file(&self.replayed(key, usize::MAX), path, reader())?;
        self.drop_replayed(key, |one| there.contains(&one.id))?;
        let step = self.all_imports.step();
        let fresh = saver.head(key).is_none_or(|head| head.first_seq.is_none());
        let end = self.load_end(key, super::file::LAST_WORDS);
        if self.is_driven(key) || self.is_deleting(owner(key).0) {
            return Ok(Imported::Not);
        }
        self.open_log(key, provider, history.cwd.as_deref(), end, true);
        drop(step);
        let result = match self.settle_turns(key, path, &*reader(), history) {
            Ok(Settled::Whole) => Ok(Imported::Whole),
            Ok(Settled::Not) => Ok(Imported::Not),
            Ok(Settled::Part) => {
                let place = self.saved_place(key).unwrap_or_default();
                Joining::begin(path, reader(), &place, self.held(key))
                    .map_err(Into::into)
                    .and_then(|joining| self.read_into(key, path, joining, history, fresh, wanted))
            }
            Err(err) => Err(err.into()),
        };
        // Whatever came of it: the log is not to stay.
        let step = self.all_imports.step();
        if self.is_importing(key) {
            self.end_saved(key);
        }
        drop(step);
        let result = result?;
        if !self.flush_chats(WRITE_WAIT) && !history.hold {
            bail!(self.not_written());
        }
        Ok(result)
    }

    /// The file of `key` is going to be read, unless that stopped the engine
    /// again and again (out of memory, say).
    fn begin_reading<'a>(&'a self, key: &'a str, once_more: bool) -> Result<BeingRead<'a>> {
        let being_read = BeingRead { conv: self, key };
        let Some(saver) = self.saver() else {
            return Ok(being_read);
        };
        let place = self.saved_place(key).unwrap_or_default();
        // The chat grows too where a line stands for a whole other file.
        let far = place.files().map(|file| file.end).sum::<u64>()
            + saver.head(key).map_or(0, |head| head.seq);
        let most = LEFT_OUT_AFTER + u32::from(once_more);
        match saver.db.writer().begin_reading(key, far, most) {
            Ok(false) => {
                // So that it stays noted.
                std::mem::forget(being_read);
                bail!("Workspacer stopped {most} times while it read this; `workspacer import-chats` tries it again");
            }
            Ok(true) => {}
            Err(err) => {
                tracing::warn!(session = %owner(key).0, ?err, "that a chat is being imported was not noted");
            }
        }
        Ok(being_read)
    }

    fn end_reading(&self, key: Option<&str>) {
        let ended = self.saver().map(|saver| saver.db.writer().end_reading(key));
        if let Some(Err(err)) = ended {
            tracing::warn!(?err, "that a chat was imported was not noted");
        }
    }

    /// The engine ends in order: no import that is going on was the end of it.
    pub(super) fn imports_stop(&self) {
        let keys: Vec<String> = self.imports.iter().map(|one| one.key().clone()).collect();
        keys.iter().for_each(|key| self.end_reading(Some(key)));
    }

    pub(super) fn not_written(&self) -> String {
        self.chats_problem()
            .unwrap_or_else(|| "the disk is too slow".into())
    }

    pub(super) fn is_importing(&self, key: &str) -> bool {
        let log = self.logs.get(key);
        log.is_some_and(|log| log.saved.as_ref().is_some_and(|saved| saved.importing))
    }

    fn read_into(
        &self,
        key: &str,
        path: &Path,
        mut joining: Joining,
        history: &History,
        fresh: bool,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Imported> {
        let len = std::fs::metadata(path)?.len();
        let (mut from, mut last) = (joining.start(), joining.end);
        let mut gains = Vec::new();
        let mut items = 0;
        let (mut runs, mut writes) = (false, true);
        let mut error = None;
        // Lines are read on while a part is written, never more than one ahead.
        loop {
            let started = Instant::now();
            while joining.has_more() && items < PART_ITEMS {
                let more = joining.more()?;
                items += more.iter().map(|gain| gain.items.len()).sum::<usize>();
                gains.extend(more);
            }
            let mut end = from;
            if !joining.has_more() {
                end = for_each_line(path, from, len, |line, end| {
                    let gain = joining.read(line, end);
                    items += gain.items.len();
                    if !gain.is_nothing() {
                        gains.push(gain);
                    }
                    items < PART_ITEMS && end < last + PART_BYTES && !joining.has_more()
                })?;
            }
            let done = !joining.has_more() && (end == from || end >= len);
            if done {
                gains.push(joining.finish());
            }
            from = end;
            last = last.max(end);
            items = 0;
            let mut place = joining.place(path, if done { len } else { 0 })?;
            if let Some(file) = &mut place.file {
                file.part = !done;
            }
            let step = self.all_imports.step();
            if !self.is_importing(key) {
                runs = true;
                break;
            }
            let gains = std::mem::take(&mut gains);
            let all = done && !history.more;
            self.take_in(key, gains, Some((place, all)), history, fresh);
            drop(step);
            if self.lost_any(key) {
                error = Some("it says more at once than can be held".into());
                break;
            }
            if done {
                break;
            }
            // Asked once: each time waits for the disk.
            writes = writes && self.flush_chats(WRITE_WAIT);
            let holds = || {
                let held = self.logs.get(key).map_or(0, |log| log.items.len());
                history.hold && held + 2 * PART_ITEMS < super::saving::MAX_UNSAVED_ITEMS
            };
            if !writes && !holds() {
                error = Some(self.not_written());
                break;
            }
            if history.slowly && !wanted() {
                std::thread::sleep(started.elapsed());
            }
        }
        match error {
            Some(error) => bail!(error),
            None if runs => Ok(Imported::Not),
            None => Ok(Imported::Whole),
        }
    }

    /// Whether the user's message `uuid` is in `session_id`'s chat (blocking).
    pub fn has_message(&self, session_id: &str, uuid: &str) -> bool {
        self.message_at(session_id, uuid).is_some()
    }

    fn message_at(&self, session_id: &str, uuid: &str) -> Option<u64> {
        let held = self.logs.get(session_id).and_then(|log| {
            let is_it = |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { uuid: Some(id), .. } if id == uuid);
            let at = log.items.iter().position(is_it)?;
            Some(log.item_ids[at])
        });
        held.or_else(|| {
            let db = &self.saver()?.db;
            let source = format!("u:{uuid}");
            db.find(session_id, "", &source, ("user_message", None))
                .ok()?
        })
    }

    /// Start the chat of `to`, a fork of `from`, with all of its chat, or what
    /// is before the user's message `before` (blocking). `resume_at`: the last
    /// record of `from`'s file that the fork's own begins with; `None` for as
    /// far as the chat goes.
    pub fn copy_chat(
        &self,
        from: &str,
        to: &str,
        before: Option<&str>,
        resume_at: Option<&str>,
    ) -> Result<()> {
        let Some(saver) = self.saver() else {
            // Only what is in memory is there to copy.
            let mut items = self.snapshot(from).map(|(_, items)| items);
            if let Some(before) = before {
                items = items.and_then(|items| super::items_before_user(&items, before));
            }
            self.push(to, items.unwrap_or_default());
            return Ok(());
        };
        if self.logs.contains_key(from) && !self.flush_chats(WRITE_WAIT) {
            bail!(self.not_written());
        }
        let below = match before {
            Some(uuid) => Some(self.message_at(from, uuid).context("the message is gone")?),
            None => None,
        };
        let tip = resume_at.map(record_id);
        let tip = tip.or_else(|| self.saved_place(from)?.tip);
        let cursor = Cursor::of_files(Place {
            tip,
            ..Place::default()
        });
        let mut writer = saver.db.writer();
        writer.copy(from, to, below, Some(&cursor.to_json()))?;
        saver.index.written();
        Ok(())
    }

    /// What the chat `key` holds, in its log and in the store (blocking).
    pub(super) fn held(&self, key: &str) -> Held {
        let mut held = Held::default();
        let (session_id, agent_id) = owner(key);
        let looked_for = self.saved_place(key).and_then(|place| place.sent);
        let looked_for = looked_for.unwrap_or(0);
        // Asked before the store is, so none is missed.
        let saved = |log: &super::TailLog| Some(log.saved.as_ref()?.written());
        let in_store = self.logs.get(key).and_then(|log| saved(&log)).unwrap_or(0);
        if let Some(saver) = self.saver() {
            let known = saver.db.sources(session_id, agent_id).unwrap_or_default();
            held.know(known);
            let sent = saver.db.sent_messages(session_id, agent_id, looked_for);
            for body in sent.unwrap_or_default() {
                if let Ok(item) = super::stored::decode("user_message", &body) {
                    held.sent(&item);
                }
            }
        }
        if let Some(log) = self.logs.get(key) {
            let after = in_store.max(looked_for);
            let unwritten = log.item_ids.partition_point(|id| *id <= after);
            log.items[unwritten..]
                .iter()
                .for_each(|item| held.sent(item));
            let there = log.item_ids.partition_point(|id| *id <= in_store);
            held.know(log.items[there..].iter().filter_map(source_of));
            let recent = log.items.len().saturating_sub(super::file::LAST_WORDS);
            held.hear(&log.items[recent..]);
        }
        held
    }

    /// Add what was read in a file to the chat, all of it or none, and that it
    /// holds its files up to `place`, and whether that is all of them. `fresh`:
    /// it began with this file.
    pub(super) fn take_in(
        &self,
        key: &str,
        gains: Vec<Gain>,
        place: Option<(Place, bool)>,
        history: &History,
        fresh: bool,
    ) {
        self.set_mid_record(key, true);
        let mut new = Vec::new();
        // The last turn that is over, and the chat's last item of it.
        let ends = |gain: &Gain| {
            place
                .as_ref()
                .is_some_and(|(place, _)| gain.ends.is_some() && gain.ends == place.tip)
        };
        let (over, mut at) = (gains.iter().rposition(ends), None);
        for (nth, gain) in gains.into_iter().enumerate() {
            if !gain.took_back.is_empty() {
                self.add(key, std::mem::take(&mut new), history, fresh);
            }
            // One that shows nothing itself is not in the chat.
            gain.took_back.iter().any(|back| self.go_back(key, back));
            new.extend(gain.items);
            if over == Some(nth) {
                self.add(key, std::mem::take(&mut new), history, fresh);
                at = Some(self.seq(key));
            }
        }
        self.add(key, new, history, fresh);
        self.set_mid_record(key, false);
        let Some((mut place, all)) = place else {
            return;
        };
        if all {
            place.all_found(self.seq(key));
        }
        let known = self.saved_place(key).unwrap_or_default();
        place.at = match at {
            None if place.tip == known.tip => {
                known.at.or((fresh && place.tip.is_none()).then_some(0))
            }
            at => at,
        };
        if !self.is_importing(key) {
            place.at.get_or_insert(self.seq(key));
            // Before the log is locked: its driver locks in this order too.
            self.reads_files(key, &place);
        }
        let Some(mut log) = self.logs.get_mut(key) else {
            return;
        };
        if let Some(saved) = &mut log.saved {
            // What did not get into the chat is to be read again.
            if saved.importing && saved.lost {
                return;
            }
            let cursor = saved.cursor.get_or_insert_default();
            if cursor.files != place {
                cursor.files = place;
                saved.cursor_saved = false;
            }
        }
        self.save_soon(key, &mut log, None);
    }

    fn set_mid_record(&self, key: &str, is: bool) {
        let mut log = self.logs.get_mut(key);
        if let Some(saved) = log.as_mut().and_then(|log| log.saved.as_mut()) {
            saved.mid_record = is;
        }
    }

    fn add(&self, key: &str, mut items: Vec<ConversationItem>, history: &History, fresh: bool) {
        if items.is_empty() {
            return;
        }
        history.preambles.strip_items(owner(key).0, &mut items);
        self.weave_decisions(key, &mut items, &history.decisions, fresh);
        reactions::name_replayed(&mut items);
        let delta = {
            let mut log = self
                .logs
                .entry(key.to_string())
                .or_insert_with(|| self.log_to_append_to(key));
            let reset = log.seq == 0;
            let first_of = log.seq + 1;
            log.seq += items.len() as u64;
            // The rest of a message that is here in part.
            let mut rest = &items[..];
            if log.try_coalesce(&items[0]) {
                if let Some(last) = log.item_seqs.last_mut() {
                    *last = first_of;
                }
                rest = &items[1..];
            }
            let skipped = (items.len() - rest.len()) as u64;
            log.extend_bounded(rest.iter().cloned(), first_of + skipped);
            log.sealed = true;
            self.save_soon(key, &mut log, Some(&items));
            ConversationDelta {
                session_id: key.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset,
                items,
                reactions: None,
            }
        };
        self.broadcast(delta);
    }

    /// Nobody follows a chat that is being imported.
    pub(super) fn broadcast(&self, delta: ConversationDelta) {
        if !self.is_importing(&delta.session_id) {
            let _ = self.tx.send(delta);
        }
    }

    /// The user went back to before the message `back`. Whether the chat
    /// had it.
    pub(super) fn go_back(&self, key: &str, back: &super::TakenBack) -> bool {
        let is_it = |item: &ConversationItem| match item {
            ConversationItem::UserMessage {
                uuid, receipt_uuid, ..
            } => uuid.as_ref().or(receipt_uuid.as_ref()) == Some(&back.uuid),
            ConversationItem::SlashCommand { timestamp, .. } => {
                timestamp.is_some() && *timestamp == back.at
            }
            _ => false,
        };
        let delta = {
            let Some(mut log) = self.logs.get_mut(key) else {
                return false;
            };
            let mut kept = log.items.iter().position(is_it);
            if kept.is_none() {
                let (session_id, agent_id) = owner(key);
                let id = self.saver().and_then(|saver| {
                    let source = format!("u:{}", back.uuid);
                    let command = ("slash_command", back.at.as_deref());
                    let found = saver.db.find(session_id, agent_id, &source, command);
                    found.ok().flatten()
                });
                let first = log.item_ids.first().copied();
                let (Some(id), Some(saved)) = (id, &mut log.saved) else {
                    return false;
                };
                // One the log would have is gone from it, and soon from the store.
                if first.map_or(saved.older.is_none(), |first| id >= first) {
                    return false;
                }
                saved.cut_from(id);
                saved.older = saved.older.filter(|older| *older < id);
                kept = Some(0);
            }
            self.keep_first(key, &mut log, kept.unwrap_or(0))
        };
        self.broadcast(delta);
        true
    }

    /// Those of the `known` decisions that the chat lacks. See
    /// [`Self::weave_decisions`].
    pub(super) fn missing_decisions(
        &self,
        key: &str,
        known: &[Decision],
        fresh: bool,
    ) -> Vec<Decision> {
        if known.is_empty() {
            return Vec::new();
        }
        let log = self.logs.get(key);
        let held = |decision: &Decision| {
            let is_it = |item: &ConversationItem| matches!(item, ConversationItem::Decision(held) if held.same_as(decision));
            log.as_ref().is_some_and(|log| log.items.iter().any(is_it))
        };
        let known = known.iter();
        let known = known.filter(|decision| fresh || decision.tool_use_id.is_some());
        known.filter(|decision| !held(decision)).cloned().collect()
    }

    /// Put `known` decisions back among `items`, which are about to enter the
    /// chat. `fresh`: they are its history, so also what names no call.
    fn weave_decisions(
        &self,
        key: &str,
        items: &mut Vec<ConversationItem>,
        known: &[Decision],
        fresh: bool,
    ) {
        let missing = self.missing_decisions(key, known, fresh);
        if missing.is_empty() {
            return;
        }
        let last = self.logs.get(key);
        let last = last.and_then(|log| log.items.iter().rev().find_map(time_of));
        super::decisions::place(items, &missing);
        // Between the last part and this one.
        let next = items.iter().find_map(time_of);
        let between = missing.into_iter().filter(|decision| {
            decision.tool_use_id.is_none()
                && last.is_some()
                && decision.at() >= last
                && decision.at() < next
        });
        let between: Vec<_> = between.map(ConversationItem::Decision).collect();
        items.splice(0..0, between);
    }
}
