//! `memory.db`: what Workspacer remembers, for good. The notes agents share
//! ([`super::memory`]), and the Lookout's own notes, its recaps and the
//! user's recent requests to it (`fleet::lookout::{notes, memory}`).
//!
//! A file of its own in the hub's data folder, apart from the chats: deleting
//! or expiring a chat never touches it. The hub is the only writer. Like
//! `chats.db` it is the user's data, not a cache: nothing here deletes,
//! renames or recreates it, and a file this hub cannot read (written by a later
//! one, damaged) is refused as it is.
//!
//! - **Who sees what.** Shared notes and the Lookout's have tables and search
//!   indexes of their own, so no query for one can answer with the other.
//! - **Gone is gone.** SQLite blanks what it deletes (`secure_delete`), but not
//!   every copy it made while moving rows between pages. So the file is written
//!   anew after a delete that has to be complete ([`gone_for_good`]). There is no
//!   write-ahead log that would keep the text.
//! - **The JSON files** hubs before this one wrote are taken in once, and again
//!   only where such a hub changed them since ([`files`]).
//!
//! This module knows the file, not what is in its tables.
use anyhow::{Context as _, Result, anyhow, bail};
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak, atomic::AtomicU64},
    time::{Duration, Instant},
};

pub mod backup;
pub mod files;

pub const FILE: &str = "memory.db";
/// The version this hub writes. Later ones may only add to it.
const VERSION: i64 = 1;
/// How long a statement waits for another process holding the file.
const BUSY: Duration = Duration::from_secs(5);
/// How long a file that could not be opened is left before the next try.
const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 10_000 });
/// The shortest word the indexes can find, in characters.
const INDEXED: usize = 3;
/// Words one index query takes; a longer one reads every note instead.
const QUERY_WORDS: usize = 64;
/// Trigrams of one word an index query asks for. The caller checks each answer.
const WORD_TRIGRAMS: usize = 24;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS shared_notes (
    n          INTEGER PRIMARY KEY,
    id         TEXT NOT NULL UNIQUE,
    key        TEXT NOT NULL,
    text       TEXT NOT NULL,
    -- NULL for a note about the user.
    project    TEXT,
    at         INTEGER NOT NULL,
    provider   TEXT NOT NULL,
    session_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS shared_notes_of ON shared_notes (project, at);
CREATE TABLE IF NOT EXISTS lookout_notes (
    n            INTEGER PRIMARY KEY,
    id           TEXT NOT NULL UNIQUE,
    kind         TEXT NOT NULL,
    key          TEXT,
    text         TEXT NOT NULL,
    at           INTEGER NOT NULL,
    session_id   TEXT NOT NULL,
    provider     TEXT NOT NULL,
    model        TEXT,
    supersedes   TEXT,
    project      TEXT,
    forgotten_at INTEGER,
    origin       TEXT
);
CREATE INDEX IF NOT EXISTS lookout_notes_at ON lookout_notes (at);
CREATE INDEX IF NOT EXISTS lookout_notes_superseded ON lookout_notes (supersedes);
CREATE TABLE IF NOT EXISTS lookout_recaps (
    n          INTEGER PRIMARY KEY,
    text       TEXT NOT NULL,
    at         INTEGER NOT NULL,
    session_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lookout_said (
    n          INTEGER PRIMARY KEY,
    text       TEXT NOT NULL,
    at         INTEGER NOT NULL,
    session_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lookout_heard (
    n          INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL UNIQUE,
    -- JSON: the digests of what the user wrote there.
    digests    TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lookout_cursor (
    only   INTEGER PRIMARY KEY CHECK (only = 1),
    cursor TEXT NOT NULL
);
-- There is a row while the file may hold a copy of what was deleted.
CREATE TABLE IF NOT EXISTS copies_left (
    only INTEGER PRIMARY KEY CHECK (only = 1)
);
-- The JSON files of earlier hubs: each as this hub last left it.
CREATE TABLE IF NOT EXISTS files (
    name    TEXT PRIMARY KEY,
    digest  TEXT NOT NULL,
    problem TEXT
);
-- Every id that was ever seen in one of them, and whether it still is.
CREATE TABLE IF NOT EXISTS file_ids (
    file  TEXT NOT NULL,
    id    TEXT NOT NULL,
    there INTEGER NOT NULL,
    PRIMARY KEY (file, id)
) WITHOUT ROWID;
";

/// A table of notes and what its search index holds of each.
struct Index {
    name: &'static str,
    /// `n` and the columns that are searched, of every note that can be found.
    rows: &'static str,
}

const INDEXES: [Index; 2] = [
    Index {
        name: "shared_index",
        rows: "SELECT n, key, text, NULL FROM shared_notes",
    },
    Index {
        name: "lookout_index",
        rows: "SELECT n, key, text, project FROM lookout_notes WHERE forgotten_at IS NULL",
    },
];

/// What a note is searched by: its parts in one line of lowercase text.
pub fn folded(parts: &[Option<&str>]) -> String {
    let parts: Vec<&str> = parts.iter().map(|part| part.unwrap_or("")).collect();
    // The tokenizer stops at a NUL.
    parts.join(" ").to_lowercase().replace('\0', " ")
}

/// The index query for the notes that may hold any of `words` (lowercase), as a
/// part of a word too; `None` when only reading them all can tell. An answer
/// can be one that holds none of them: the caller looks.
pub fn any_of<W: AsRef<str>>(words: &[W]) -> Option<String> {
    if words.is_empty() || words.len() > QUERY_WORDS {
        return None;
    }
    let mut any = Vec::with_capacity(words.len());
    for word in words {
        let word: Vec<char> = word.as_ref().chars().collect();
        if word.len() < INDEXED || !word.iter().all(|c| c.is_alphanumeric()) {
            return None;
        }
        let all: Vec<String> = word
            .windows(INDEXED)
            .take(WORD_TRIGRAMS)
            .map(|three| format!("\"{}\"", three.iter().collect::<String>()))
            .collect();
        any.push(format!("({})", all.join(" AND ")));
    }
    Some(any.join(" OR "))
}

enum State {
    Open(Connection),
    Closed {
        why: String,
        /// When to try once more; `None` if only the user can mend it.
        again: Option<Instant>,
    },
}

struct Held {
    state: State,
    /// The files this hub's owners take in, and how each stands.
    files: Vec<files::Source>,
    /// When to look for copies of deleted notes, and why it failed before.
    clean: Option<(Instant, Option<String>)>,
    /// Why the last look failed, and the last change.
    unread: Option<String>,
    unsaved: Option<String>,
}

impl Held {
    fn new(state: State) -> Self {
        Self {
            state,
            files: Vec::new(),
            // A crash may have come between a delete and this.
            clean: Some((Instant::now(), None)),
            unread: None,
            unsaved: None,
        }
    }

    fn clean(&mut self) {
        let State::Open(conn) = &mut self.state else {
            return;
        };
        self.clean = written_anew(conn).err().map(|error| {
            let why = format!("a copy of a deleted note may still be in {FILE}: {error:#}");
            tracing::warn!(%why, "trying again");
            (Instant::now() + AGAIN, Some(why))
        });
    }
}

/// Say in the change that deletes something that no copy of it may stay.
pub fn gone_for_good(conn: &Connection) -> Result<()> {
    conn.execute("INSERT OR IGNORE INTO copies_left VALUES (1)", [])?;
    Ok(())
}

fn written_anew(conn: &Connection) -> Result<()> {
    let due = conn
        .prepare_cached("SELECT 1 FROM copies_left")?
        .exists([])?;
    if due {
        conn.execute_batch("VACUUM; DELETE FROM copies_left;")?;
    }
    Ok(())
}

pub struct MemoryDb {
    /// `None`: in memory, for tests.
    dir: Option<PathBuf>,
    held: Mutex<Held>,
    /// See [`Self::restored`].
    restored: AtomicU64,
}

/// Why the file could not be opened, and whether that can pass by itself.
struct Refused {
    why: String,
    passes: bool,
}

impl From<anyhow::Error> for Refused {
    fn from(error: anyhow::Error) -> Self {
        let passes = !is_damage(&error);
        let why = if passes {
            format!("{error:#}")
        } else {
            format!("it is damaged ({error:#})")
        };
        Self { why, passes }
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Self {
        anyhow::Error::from(error).into()
    }
}

/// Whether `error` says that the file is damaged, which no later try mends.
fn is_damage(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            })
    })
}

/// Those in use, by data folder.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<MemoryDb>>>> = LazyLock::new(Default::default);

fn known_as(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_owned())
}

impl MemoryDb {
    /// The one of the data folder `dir`, the same for everyone in this process
    /// who asks. One that cannot be opened says why at every use, and is tried
    /// again when that can help.
    pub fn at(dir: &Path) -> Arc<Self> {
        let _ = std::fs::create_dir_all(dir);
        let key = known_as(dir);
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|_, db| db.strong_count() > 0);
        if let Some(db) = open.get(&key).and_then(Weak::upgrade) {
            return db;
        }
        let db = Self::open(dir);
        open.insert(key, Arc::downgrade(&db));
        db
    }

    /// The hub over `dir` has stopped. Something of it may live on and hold this,
    /// but not the file: Windows lets nobody move or delete one that is open.
    pub fn close(dir: &Path) {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(db) = open.remove(&known_as(dir)).and_then(|db| db.upgrade()) {
            let mut held = db.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.state = State::Closed {
                why: "the hub has stopped".into(),
                again: None,
            };
        }
    }

    /// One apart from any other in this process, as after a restart.
    pub(super) fn open(dir: &Path) -> Arc<Self> {
        let state = Self::state(dir);
        Arc::new(Self {
            dir: Some(dir.to_owned()),
            held: Mutex::new(Held::new(state)),
            restored: AtomicU64::new(0),
        })
    }

    pub fn in_memory() -> Arc<Self> {
        let state = match Connection::open_in_memory()
            .map_err(Refused::from)
            .and_then(ready)
        {
            Ok(conn) => State::Open(conn),
            Err(refused) => State::Closed {
                why: refused.why,
                again: None,
            },
        };
        Arc::new(Self {
            dir: None,
            held: Mutex::new(Held::new(state)),
            restored: AtomicU64::new(0),
        })
    }

    fn state(dir: &Path) -> State {
        let path = dir.join(FILE);
        match open_file(&path) {
            Ok(conn) => State::Open(conn),
            Err(refused) => {
                let why = format!("{}: {}", path.display(), refused.why);
                tracing::warn!(%why, "the saved notes are unavailable");
                State::Closed {
                    why,
                    again: refused.passes.then(|| Instant::now() + AGAIN),
                }
            }
        }
    }

    /// The database as it can be used now, its files taken in.
    fn held(&self) -> MutexGuard<'_, Held> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(dir) = &self.dir else { return held };
        if let State::Closed {
            again: Some(again), ..
        } = &held.state
            && *again <= Instant::now()
        {
            held.state = Self::state(dir);
        }
        let Held {
            state,
            files,
            clean,
            ..
        } = &mut *held;
        if let State::Open(conn) = state {
            for file in files {
                if file.take_in(conn, dir) {
                    // An earlier hub may have forgotten something.
                    *clean = Some((Instant::now(), None));
                }
            }
        }
        if (held.clean.as_ref()).is_some_and(|(at, _)| *at <= Instant::now()) {
            held.clean();
        }
        held
    }

    fn with_held<T>(
        held: &mut Held,
        changes: bool,
        work: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = match &mut held.state {
            State::Open(conn) => conn,
            State::Closed { why, .. } => bail!("the saved notes cannot be read: {why}"),
        };
        let done = work(conn);
        // One that the database did not refuse is the caller's own.
        let why = (done.as_ref().err())
            .filter(|error| error.chain().any(|cause| cause.is::<rusqlite::Error>()))
            .map(|error| format!("{error:#}"));
        if changes {
            held.unsaved = why.map(|why| format!("the last change was not saved: {why}"));
        } else {
            held.unread = why.map(|why| format!("the saved notes cannot be read: {why}"));
        }
        if let Err(error) = &done
            && is_damage(error)
        {
            // An index can be made again; what is wrong with the notes
            // themselves stays wrong.
            tracing::warn!(%error, "memory.db is damaged; making its search index again");
            if let Err(error) = rebuild(conn) {
                tracing::warn!(%error, "the search index of memory.db could not be made again");
            }
        }
        done
    }

    /// Look something up, all of it as it stood at one moment.
    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        Self::with_held(&mut self.held(), false, |conn| work(&*conn.transaction()?))
    }

    /// Make `change`, all of it or (on an error) nothing.
    pub fn write<T>(&self, change: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut held = self.held();
        let made = Self::with_held(&mut held, true, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let made = change(&tx)?;
            tx.commit()
                .context("the notes could not be saved to memory.db")?;
            Ok(made)
        })?;
        held.clean();
        Ok(made)
    }

    /// Take in the JSON file `source` describes: now, or as soon as both it and
    /// the database can be read.
    pub fn take_in(&self, source: files::Source) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.files.iter().any(|file| file.name == source.name) {
            held.files.push(source);
            held.clean = Some((Instant::now(), None));
        }
        drop(held);
        drop(self.held());
    }

    /// An error while what the JSON file `name` holds is out of reach, so that
    /// nobody takes its notes for gone.
    pub fn has_taken_in(&self, name: &str) -> Result<()> {
        match self
            .held()
            .files
            .iter()
            .find(|file| file.name == name)
            .and_then(files::Source::out_of_reach)
        {
            Some(why) => Err(anyhow!("the saved notes cannot be read: {why}")),
            None => Ok(()),
        }
    }

    /// Bring the JSON files in line with what was deleted here.
    pub fn settle_files(&self) {
        let mut held = self.held();
        let (Held { state, files, .. }, Some(dir)) = (&mut *held, &self.dir) else {
            return;
        };
        if let State::Open(conn) = state {
            for file in files {
                file.settle(conn, dir);
            }
        }
        drop(held);
        // One that was changed meanwhile.
        drop(self.held());
    }

    /// Before a shared note goes: take it out of what earlier hubs left of
    /// their file `name`.
    pub fn blank_leftovers(&self, name: &str, key: &str, text: &str) -> Result<()> {
        match &self.dir {
            Some(dir) => files::blank_leftovers(dir, name, key, text),
            None => Ok(()),
        }
    }

    /// What is wrong with the saved notes, for the user; `None` when nothing is.
    /// `names`: the JSON files it is asked about.
    pub fn problem(&self, names: &[&str]) -> Option<String> {
        let held = self.held();
        if let State::Closed { why, .. } = &held.state {
            return Some(why.clone());
        }
        let all: Vec<&str> = held
            .files
            .iter()
            .filter(|file| names.contains(&file.name.as_str()))
            .filter_map(files::Source::problem)
            .chain(held.clean.iter().filter_map(|(_, why)| why.as_deref()))
            .chain(held.unread.as_deref())
            .chain(held.unsaved.as_deref())
            .collect();
        (!all.is_empty()).then(|| all.join("; "))
    }
}

fn open_file(path: &Path) -> Result<Connection, Refused> {
    only_the_owner_reads(path)?;
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY)?;
    ready(conn)
}

/// Check `conn` and give it its tables.
fn ready(mut conn: Connection) -> Result<Connection, Refused> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > VERSION {
        return Err(Refused {
            why: format!(
                "it was written by a newer version of Workspacer (format {version}, this one knows {VERSION})"
            ),
            passes: false,
        });
    }
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // A change that was answered stays made over a power cut too.
    conn.pragma_update(None, "synchronous", "EXTRA")?;
    // Only macOS has this: a sync alone leaves it in the drive's cache there.
    conn.pragma_update(None, "fullfsync", "ON")?;
    conn.pragma_update(None, "journal_mode", "DELETE")?;
    if version < VERSION {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        make_indexes(&tx)?;
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.commit()?;
    } else if let Err(error) = sound(&conn) {
        tracing::warn!(%error, "memory.db is damaged; making its search index again");
        rebuild(&mut conn).map_err(|_| Refused::from(error))?;
    }
    Ok(conn)
}

/// An error when anything in the file is damaged.
fn sound(conn: &Connection) -> Result<()> {
    let found: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if found != "ok" {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some(found),
        )
        .into());
    }
    for Index { name, .. } in INDEXES {
        conn.execute(
            &format!("INSERT INTO {name}({name}) VALUES ('integrity-check')"),
            [],
        )?;
    }
    Ok(())
}

/// Make the search indexes again from the notes; nothing changes unless the
/// whole file is sound after it.
fn rebuild(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    make_indexes(&tx)?;
    sound(&tx)?;
    Ok(tx.commit()?)
}

fn make_indexes(conn: &Connection) -> Result<()> {
    for Index { name, rows } in INDEXES {
        // Trigrams find a part of a word, as the search always did. The text is
        // lowercase already ([`folded`]). Without positions the index is small
        // and says little of a note.
        conn.execute_batch(&format!(
            "DROP TABLE IF EXISTS {name};
             CREATE VIRTUAL TABLE {name} USING fts5(text, detail = none, tokenize = 'trigram case_sensitive 1');
             INSERT INTO {name}({name}, rank) VALUES ('secure-delete', 1);"
        ))?;
        let mut notes = conn.prepare(rows)?;
        let mut notes = notes.query([])?;
        while let Some(note) = notes.next()? {
            let (key, text, project): (Option<String>, String, Option<String>) =
                (note.get(1)?, note.get(2)?, note.get(3)?);
            let text = folded(&[key.as_deref(), Some(&text), project.as_deref()]);
            index(conn, name, note.get(0)?, &text)?;
        }
    }
    Ok(())
}

/// Let the note in row `n` be found by `text` ([`folded`]).
pub fn index(conn: &Connection, index: &str, n: i64, text: &str) -> Result<()> {
    conn.prepare_cached(&format!("INSERT INTO {index}(rowid, text) VALUES (?1, ?2)"))?
        .execute(rusqlite::params![n, text])?;
    Ok(())
}

pub fn unindex(conn: &Connection, index: &str, n: i64) -> Result<()> {
    conn.prepare_cached(&format!("DELETE FROM {index} WHERE rowid = ?1"))?
        .execute([n])?;
    Ok(())
}

/// SQLite gives its journal the mode of the database.
#[cfg(unix)]
fn only_the_owner_reads(path: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match made {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("it could not be created"),
    }
    let mode = std::fs::metadata(path).map(|file| file.permissions().mode());
    if mode.is_ok_and(|mode| mode & 0o077 != 0) {
        // One that cannot be changed still holds the user's notes.
        let _ = std::fs::set_permissions(path, PermissionsExt::from_mode(0o600));
    }
    Ok(())
}

#[cfg(not(unix))]
fn only_the_owner_reads(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
