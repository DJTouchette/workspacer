//! `chats.db`: every saved chat, one row per item, for good.
//!
//! Beside `state.db`, and a file of its own so an older engine (after a
//! rollback) never opens it and leaves it alone. It is the user's data, not a
//! cache: nothing here deletes, renames or recreates the file, and a file this
//! engine cannot read (written by a later one, damaged) is refused as it is.
//!
//! This module knows rows, not what is in them: the item format is
//! `session::conversation::stored`, who writes when is
//! `session::conversation::saving`. [`index`] finds what was said, [`aging`]
//! takes out what got old, and [`backup`] writes chats to a file of their own
//! and reads them back.

pub mod aging;
pub mod backup;
pub mod index;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use dashmap::DashMap;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, TransactionBehavior};

/// The version this engine writes. Later ones may only add to it.
const VERSION: i64 = 1;
/// How long a statement waits for another process holding the file.
const BUSY: Duration = Duration::from_secs(2);
/// The write-ahead log is cut back to this after a checkpoint.
const LOG_BYTES: i64 = 8 * 1024 * 1024;
/// Pages given back to the disk with each delete (16 MB of 4 KB pages).
const RECLAIM_PAGES: i64 = 4096;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chats (
    rowid      INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    -- '' is the session's own chat, anything else one of its subagents'.
    agent_id   TEXT NOT NULL DEFAULT '',
    provider   TEXT,
    -- Where it ran: with the provider, what History needs of a chat whose row
    -- in state.db is lost.
    cwd        TEXT,
    -- The highest sequence ever given out: a resumed chat counts on from it.
    seq        INTEGER NOT NULL,
    -- Counts the writes that changed what a read serves.
    revision   INTEGER NOT NULL,
    -- How much of its source is in here (JSON, `conversation::source`).
    cursor     TEXT,
    created_at INTEGER NOT NULL,
    -- When something was last said in it: its last activity.
    updated_at INTEGER NOT NULL,
    UNIQUE (session_id, agent_id)
);
CREATE TABLE IF NOT EXISTS items (
    rowid  INTEGER PRIMARY KEY,
    chat   INTEGER NOT NULL,
    -- The sequence it was first pushed at, and that of its last update.
    id     INTEGER NOT NULL,
    seq    INTEGER NOT NULL,
    kind   TEXT NOT NULL,
    at     TEXT,
    body   TEXT NOT NULL,
    -- The provider's own id for it (`conversation::stored::source_of`), which
    -- tells an item read from the provider's file from one that is here.
    source TEXT,
    UNIQUE (chat, id)
);";

/// Added to version 1 later, so made in a file that lacks it. An engine from
/// before leaves it alone.
const ADDED: &str = "
CREATE INDEX IF NOT EXISTS items_by_source ON items (chat, source) WHERE source IS NOT NULL;
-- Sessions whose chat could not be imported, and why.
CREATE TABLE IF NOT EXISTS imports (
    session_id TEXT PRIMARY KEY,
    -- 'gone': there is no file to import. 'empty': nothing is said in it.
    -- 'failed': `why`, to be tried again.
    state      TEXT NOT NULL,
    why        TEXT,
    at         INTEGER NOT NULL
);
-- Imports that an engine did not come back from: how often in a row, without
-- getting further than `far`.
CREATE TABLE IF NOT EXISTS reading (
    chat  TEXT PRIMARY KEY,
    times INTEGER NOT NULL,
    far   INTEGER NOT NULL
);";

/// Columns of `chats` added to version 1 later. An engine from before leaves
/// them as they are, so a chat can hold more than they say.
const ADDED_COLUMNS: [&str; 2] = [
    // All ever said to the agent and all its tool calls, also those a cut took
    // out of the chat.
    "prompts INTEGER",
    "tool_calls INTEGER",
];

/// An item stored without an id of the provider's.
pub struct Unnamed {
    pub id: u64,
    pub kind: String,
    pub body: String,
    /// The last one before it that has an id, or 0 if that was not looked at.
    pub after: u64,
}

/// One item as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub seq: u64,
    pub kind: String,
    pub at: Option<String>,
    pub body: String,
    pub source: Option<String>,
}

/// What one chat gained since it was last written.
#[derive(Debug, Default)]
pub struct Batch {
    pub session_id: String,
    /// `""` for the session's own chat, else one of its subagents'.
    pub agent_id: String,
    pub provider: Option<String>,
    pub cwd: Option<String>,
    /// It begins a new chat: one of the same id that was deleted and is still
    /// in the file goes first.
    pub anew: bool,
    /// When the last of `rows` was said (Unix ms), if that was not just now.
    pub said_at: Option<i64>,
    /// The chat's highest sequence.
    pub seq: u64,
    /// Everything from this id on was taken back.
    pub cut: Option<u64>,
    pub cursor: Option<String>,
    /// How many prompts and tool calls it ever had, if that changed.
    pub used: Option<(u64, u64)>,
    pub rows: Vec<Row>,
}

/// The key of a chat: its session's id, or for the chat of one of its
/// subagents both ids.
pub fn child_chat(session_id: &str, agent_id: &str) -> String {
    format!("{session_id}\0{agent_id}")
}

/// The session and the agent of a chat's key.
pub fn owner(key: &str) -> (&str, &str) {
    key.split_once('\0').unwrap_or((key, ""))
}

impl Batch {
    fn key(&self) -> String {
        match self.agent_id.as_str() {
            "" => self.session_id.clone(),
            agent_id => child_chat(&self.session_id, agent_id),
        }
    }
}

/// What came of a session's import, where it left no chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportNote {
    /// There is no file to import from.
    Gone,
    /// There is one, in which nobody says anything.
    Empty,
    Failed(String),
    /// Its own is read, that of a subagent is not.
    ChildFailed(String),
}

/// A file that was the end of this many engines in a row is not read again by
/// itself.
pub const LEFT_OUT_AFTER: u32 = 2;

/// What is known of a saved chat without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Head {
    chat: i64,
    created_at: i64,
    revision: i64,
    pub seq: u64,
    /// The sequence of its oldest item, if it has any.
    pub first_seq: Option<u64>,
}

/// Which items to read: updated after `since`, ending short of the sequence
/// `before` and of the id `below`, the newest `limit` of them.
#[derive(Debug, Clone)]
pub struct Select {
    pub since: Option<u64>,
    pub before: Option<u64>,
    pub below: Option<u64>,
    pub limit: usize,
    /// Only these, and `limit` of them.
    pub kinds: Option<Kinds>,
}

/// Kinds of item by the names they are stored under. One that nothing is
/// stored under is of no item.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Kinds(Vec<String>);

impl Kinds {
    /// The names in a list with commas; `None` when there are none in it.
    pub fn parse(list: &str) -> Option<Self> {
        let names = list.split(',').map(str::trim);
        let names: Vec<String> = names
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        (!names.is_empty()).then_some(Self(names))
    }

    pub fn has(&self, kind: &str) -> bool {
        self.0.iter().any(|name| name == kind)
    }
}

/// What the chat itself says of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    pub session_id: String,
    pub provider: Option<String>,
    pub cwd: Option<String>,
    /// Unix milliseconds.
    pub created_at: i64,
    pub updated_at: i64,
    pub prompts: u64,
    pub tool_calls: u64,
    /// The stored body of the first prompt.
    pub first_prompt: Option<String>,
}

/// One of [`ChatDb::turns`]: a message's id, or a body.
type Turn = (Option<String>, Option<String>);

/// What [`Writer::save`] did beside writing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// Not written: these chats (by their keys) are not as this engine left
    /// them, so another one writes them.
    pub refused: Vec<String>,
    /// The chat of these sessions took the place of a deleted one, which is
    /// gone.
    pub replaced: Vec<String>,
}

pub struct ChatDb {
    /// Writes and reads have a connection each, so neither waits for the other.
    write: Mutex<Connection>,
    read: Mutex<Connection>,
    /// By key. Of the subagents' chats, only those that were written or
    /// [refreshed](Writer::refresh).
    heads: DashMap<String, Head>,
    /// Chats this version does not save ([`Self::leave_alone`]): no reader
    /// finds them, and nothing but a delete touches them.
    left_alone: DashMap<String, ()>,
    /// Deleted chats that are still in the file: no reader finds them.
    /// `true`: the one who deletes it left that to [`Self::due`]'s reader.
    hidden: DashMap<String, bool>,
    /// Chats that were given what was said earlier: their `updated_at` does not
    /// tell. Each time it is when that was (Unix ms) and the first item that
    /// came, [`u64::MAX`] where that cannot be said. Of this run of the engine.
    brought_up: DashMap<i64, Vec<(i64, u64)>>,
    /// The write-ahead log may still hold text that was deleted or taken back.
    log_holds_deleted: AtomicBool,
    /// It is later than this, Unix ms, also when the clock is behind
    /// ([`aging::known_time`]).
    at_least: i64,
    has_index: AtomicBool,
    /// The file is being written anew, which holds the writer.
    rewriting: AtomicBool,
    /// Nobody begins that any more, or goes on with it.
    stops: Arc<AtomicBool>,
    path: PathBuf,
}

/// Whether `err` says that the file is damaged, which no later try mends.
pub fn is_damage(err: &anyhow::Error) -> bool {
    use rusqlite::Error::{
        FromSqlConversionFailure, IntegralValueOutOfRange, InvalidColumnType, Utf8Error,
    };
    match err.downcast_ref::<rusqlite::Error>() {
        Some(
            FromSqlConversionFailure(..)
            | IntegralValueOutOfRange(..)
            | InvalidColumnType(..)
            | Utf8Error(..),
        ) => true,
        Some(err) => matches!(
            err.sqlite_error_code(),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        ),
        None => false,
    }
}

fn lock(conn: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    // A panic between statements leaves the connection usable: a transaction
    // rolls back as it is dropped.
    conn.lock().unwrap_or_else(PoisonError::into_inner)
}

fn number(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

impl ChatDb {
    /// Open the file, or start it if there is none. An error leaves it as it
    /// is, whatever is wrong with it.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        refuse_a_log_without_its_database(path)?;
        only_the_owner_reads(path)?;
        let mut write = connect(path)?;
        if pragma(&write, "page_count")? == 0 {
            write.pragma_update(None, "auto_vacuum", 2)?;
        }
        let version = pragma(&write, "user_version")?;
        if version > VERSION {
            bail!("it was written by a newer version of Workspacer (format {version}, this one knows {VERSION})");
        }
        write.pragma_update(None, "journal_mode", "WAL")?;
        if version < VERSION {
            write.execute_batch(&format!(
                "BEGIN IMMEDIATE; {SCHEMA} PRAGMA user_version = {VERSION}; COMMIT;"
            ))?;
        }
        write.execute_batch(ADDED)?;
        add_columns(&mut write)?;
        write.execute_batch(aging::SCHEMA)?;
        // The chats are there without it, as on a full disk.
        let index = index::open(&write)
            .inspect_err(|err| tracing::warn!(?err, "there is no search index of the saved chats"));
        let heads = heads(&write)?;
        Ok(Self {
            at_least: aging::known_time(&write)?,
            read: Mutex::new(connect(path)?),
            write: Mutex::new(write),
            heads,
            left_alone: DashMap::new(),
            hidden: DashMap::new(),
            brought_up: DashMap::new(),
            has_index: AtomicBool::new(index.is_ok()),
            rewriting: AtomicBool::new(false),
            stops: Arc::default(),
            // A crash may have come between a delete and its end.
            log_holds_deleted: AtomicBool::new(true),
            path: path.to_owned(),
        })
    }

    /// Leave the chats of every provider that `saved` denies as they are. A
    /// later version saved them, and this one reads them elsewhere: going on
    /// with one would add what it holds already.
    pub fn leave_alone(&self, saved: impl Fn(&str) -> bool) -> Result<()> {
        let conn = lock(&self.write);
        let mut chats =
            conn.prepare("SELECT session_id, provider FROM chats WHERE agent_id = ''")?;
        let mut chats = chats.query([])?;
        while let Some(row) = chats.next()? {
            let provider: Option<String> = row.get(1)?;
            // An empty one is not known.
            if provider.is_some_and(|provider| !provider.is_empty() && !saved(&provider)) {
                let session: String = row.get(0)?;
                self.heads.remove(&session);
                self.left_alone.insert(session, ());
            }
        }
        Ok(())
    }

    pub fn is_left_alone(&self, session_id: &str) -> bool {
        self.left_alone.contains_key(session_id)
    }

    /// The saved chat of `session_id`, if it has one. Never touches the disk.
    pub fn head(&self, session_id: &str) -> Option<Head> {
        if self.hidden.contains_key(session_id) {
            return None;
        }
        self.heads.get(session_id).map(|head| *head)
    }

    /// Every session with a saved chat.
    pub fn sessions(&self) -> Vec<String> {
        let heads = self.heads.iter().map(|head| head.key().clone());
        heads.filter(|key| owner(key).1.is_empty()).collect()
    }

    /// The chat of `session_id` is deleted as far as readers can see. `due`:
    /// [`Self::due`] names it until the file agrees.
    pub fn hide(&self, session_id: &str, due: bool) {
        self.hidden.insert(session_id.to_owned(), due);
    }

    /// The delete was called off.
    pub fn show(&self, session_id: &str) {
        self.hidden.remove(session_id);
    }

    pub fn is_hidden(&self, session_id: &str) -> bool {
        self.hidden.contains_key(session_id)
    }

    /// What was in the way of deleting the hidden chats is gone: all are due.
    pub fn all_due(&self) {
        self.hidden.iter_mut().for_each(|mut due| *due = true);
    }

    /// The hidden chats somebody has yet to delete.
    pub fn due(&self) -> Vec<String> {
        let due = self.hidden.iter().filter(|hidden| *hidden.value());
        due.map(|hidden| hidden.key().clone()).collect()
    }

    /// Whether `session_id` has a chat here, or only a subagent of it (blocking).
    pub fn has_any(&self, session_id: &str) -> Result<bool> {
        if self.is_hidden(session_id) || self.is_left_alone(session_id) {
            return Ok(false);
        }
        Ok(lock(&self.read)
            .prepare_cached("SELECT 1 FROM chats WHERE session_id = ?1")?
            .exists([session_id])?)
    }

    /// The engine stops: give up a rewrite of the file, which the next start
    /// does again. Whether there is one, which may have come too far for that.
    pub fn stop_rewriting(&self) -> bool {
        self.stops.store(true, Ordering::Relaxed);
        self.rewriting.load(Ordering::Relaxed)
    }

    /// How the chat of `session_id`'s subagent `agent_id` stands.
    pub fn child_head(&self, session_id: &str, agent_id: &str) -> Result<Option<Head>> {
        if self.is_hidden(session_id) || self.is_left_alone(session_id) {
            return Ok(None);
        }
        Ok(head_of(&lock(&self.read), session_id, agent_id)?)
    }

    /// The chat as it stands and the selected items, oldest first; `None`
    /// when there is no such chat.
    pub fn read(
        &self,
        session_id: &str,
        agent_id: &str,
        select: Select,
    ) -> Result<Option<(Head, Vec<Row>)>> {
        if self.is_hidden(session_id) || self.is_left_alone(session_id) {
            return Ok(None);
        }
        let mut conn = lock(&self.read);
        // One transaction: the head describes exactly what is served.
        let tx = conn.transaction()?;
        let Some(head) = head_of(&tx, session_id, agent_id)? else {
            return Ok(None);
        };
        let since = select.since.map_or(0, number);
        let mut rows = {
            let mut found = tx.prepare_cached(
                // The item holding `since` may have grown past it: it is the
                // last one that began by then.
                "SELECT id, seq, kind, at, body, source FROM items
                  WHERE chat = ?1
                    AND id >= COALESCE((SELECT MAX(id) FROM items WHERE chat = ?1 AND id <= ?2), 0)
                    AND id < ?3 AND seq > ?2 AND seq < ?4
                    AND (?6 IS NULL OR kind IN (SELECT value FROM json_each(?6)))
                  ORDER BY id DESC LIMIT ?5",
            )?;
            let before = select.before.map_or(i64::MAX, number);
            // An item began no later than its last update.
            let below = select.below.map_or(i64::MAX, number).min(before);
            let kinds = select.kinds.as_ref().map(serde_json::to_string);
            let kinds = kinds.transpose()?;
            let rows = found.query_map(
                params![
                    head.chat,
                    since,
                    below,
                    before,
                    number(select.limit as u64),
                    kinds
                ],
                |r| {
                    Ok(Row {
                        id: r.get::<_, i64>(0)? as u64,
                        seq: r.get::<_, i64>(1)? as u64,
                        kind: r.get(2)?,
                        at: r.get(3)?,
                        body: r.get(4)?,
                        source: r.get(5)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.reverse();
        Ok(Some((head, rows)))
    }

    /// The cursor saved with the chat.
    pub fn cursor(&self, session_id: &str, agent_id: &str) -> Result<Option<String>> {
        let found = lock(&self.read)
            .prepare_cached("SELECT cursor FROM chats WHERE session_id = ?1 AND agent_id = ?2")?
            .query_row([session_id, agent_id], |r| r.get(0))
            .optional()?;
        Ok(found.flatten())
    }

    /// The provider's ids of everything in the chat.
    pub fn sources(&self, session_id: &str, agent_id: &str) -> Result<Vec<String>> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT i.source FROM items i JOIN chats c ON c.rowid = i.chat
              WHERE c.session_id = ?1 AND c.agent_id = ?2 AND i.source IS NOT NULL",
        )?;
        let sources = found.query_map([session_id, agent_id], |r| r.get(0))?;
        Ok(sources.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether the chat has the item `id`.
    pub fn has_item(&self, session_id: &str, agent_id: &str, id: u64) -> Result<bool> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT 1 FROM items i JOIN chats c ON c.rowid = i.chat
              WHERE c.session_id = ?1 AND c.agent_id = ?2 AND i.id = ?3",
        )?;
        Ok(found.exists(params![session_id, agent_id, number(id)])?)
    }

    /// The chat's messages, by their ids, and the bodies of what is said there
    /// without one, in order.
    pub fn turns(&self, session_id: &str, agent_id: &str) -> Result<Vec<Turn>> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT i.source, CASE WHEN i.kind = 'assistant_text' THEN i.body END
               FROM items i JOIN chats c ON c.rowid = i.chat
              WHERE c.session_id = ?1 AND c.agent_id = ?2
                AND (i.kind = 'user_message' OR i.kind = 'assistant_text' AND i.source IS NULL)
              ORDER BY i.id",
        )?;
        let turns = found.query_map([session_id, agent_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(turns.collect::<rusqlite::Result<_>>()?)
    }

    /// The bodies of the user's messages that have no id of the provider's own,
    /// only the one they were sent under, and came after the item `after`.
    pub fn sent_messages(
        &self,
        session_id: &str,
        agent_id: &str,
        after: u64,
    ) -> Result<Vec<String>> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT i.body FROM items i JOIN chats c ON c.rowid = i.chat
              WHERE c.session_id = ?1 AND c.agent_id = ?2 AND i.kind = 'user_message'
                AND i.id > ?3 AND instr(i.body, '\"receipt_uuid\"') > 0 ORDER BY i.id",
        )?;
        let bodies = found.query_map((session_id, agent_id, number(after)), |r| r.get(0))?;
        Ok(bodies.collect::<rusqlite::Result<_>>()?)
    }

    /// The items stored without an id of the provider's, or those of them among
    /// the `last` ones, oldest first.
    pub fn unnamed(&self, session_id: &str, agent_id: &str, last: usize) -> Result<Vec<Unnamed>> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT i.id, i.kind, CASE WHEN i.source IS NULL THEN i.body END
               FROM items i JOIN chats c ON c.rowid = i.chat
              WHERE c.session_id = ?1 AND c.agent_id = ?2 ORDER BY i.id DESC LIMIT ?3",
        )?;
        let last = i64::try_from(last).unwrap_or(i64::MAX);
        let rows = found.query_map(params![session_id, agent_id, last], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?))
        })?;
        let rows: Vec<(u64, String, Option<String>)> = rows.collect::<rusqlite::Result<_>>()?;
        let mut after = 0;
        let unnamed = rows.into_iter().rev().filter_map(|(id, kind, body)| {
            let Some(body) = body else {
                after = id;
                return None;
            };
            Some(Unnamed {
                id,
                kind,
                body,
                after,
            })
        });
        Ok(unnamed.collect())
    }

    /// The first item with the provider's id `source`, or else, of `kind`,
    /// from the time `at`.
    pub fn find(
        &self,
        session_id: &str,
        agent_id: &str,
        source: &str,
        (kind, at): (&str, Option<&str>),
    ) -> Result<Option<u64>> {
        let conn = lock(&self.read);
        let by = |rest: &str, a: &str, b: &str| -> Result<Option<i64>> {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT MIN(i.id) FROM items i JOIN chats c ON c.rowid = i.chat
                      WHERE c.session_id = ?1 AND c.agent_id = ?2 AND {rest}"
                ))?
                .query_row([session_id, agent_id, a, b], |r| r.get(0))?)
        };
        let mut found = by("i.source = ?3 AND ?4 = ''", source, "")?;
        if let (None, Some(at)) = (found, at) {
            found = by("i.kind = ?3 AND i.at = ?4", kind, at)?;
        }
        Ok(found.map(|id| id as u64))
    }

    /// The kind and the body of the items of these `kinds` with their ids in
    /// `ids`, in order.
    pub fn of_kinds(
        &self,
        session_id: &str,
        agent_id: &str,
        kinds: &[&str],
        ids: std::ops::Range<u64>,
    ) -> Result<Vec<(String, String)>> {
        if self.is_hidden(session_id) || self.is_left_alone(session_id) {
            return Ok(Vec::new());
        }
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached(
            "SELECT i.kind, i.body FROM chats c JOIN items i ON i.chat = c.rowid
              WHERE c.session_id = ?1 AND c.agent_id = ?2 AND i.id >= ?3 AND i.id < ?4
                AND instr(?5, ',' || i.kind || ',') > 0
              ORDER BY i.id",
        )?;
        let kinds = format!(",{},", kinds.join(","));
        let (from, below) = (number(ids.start), number(ids.end));
        let rows = found.query_map(params![session_id, agent_id, from, below, kinds], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The sessions whose import left no chat.
    pub fn import_notes(&self) -> Result<std::collections::HashMap<String, ImportNote>> {
        let conn = lock(&self.read);
        let mut found = conn.prepare_cached("SELECT session_id, state, why FROM imports")?;
        let notes = found.query_map([], |r| {
            let why = r.get::<_, Option<String>>(2)?.unwrap_or_default();
            let note = match r.get::<_, String>(1)?.as_str() {
                "gone" => ImportNote::Gone,
                "empty" => ImportNote::Empty,
                "child" => ImportNote::ChildFailed(why),
                _ => ImportNote::Failed(why),
            };
            Ok((r.get(0)?, note))
        })?;
        Ok(notes.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether anything was said, by the user or the agent, up to the item
    /// `through`. An error a driver put there carries no message id.
    pub fn has_messages(&self, session_id: &str, through: u64) -> Result<bool> {
        Ok(lock(&self.read)
            .prepare_cached(
                "SELECT 1 FROM items i JOIN chats c ON c.rowid = i.chat
                  WHERE c.session_id = ?1 AND c.agent_id = '' AND i.id <= ?2
                    AND (i.kind = 'user_message' OR (i.kind = 'assistant_text'
                         AND json_extract(i.body, '$.message_id') IS NOT NULL))
                  LIMIT 1",
            )?
            .exists(params![session_id, number(through)])?)
    }

    /// What the chat of `session_id` says of its session; `None` when nothing
    /// was said in it.
    pub fn about(&self, session_id: &str) -> Result<Option<About>> {
        if !self.has_messages(session_id, u64::MAX)? {
            return Ok(None);
        }
        let found = lock(&self.read)
            .prepare_cached(
                "SELECT provider, cwd, created_at, updated_at,
                        MAX(COALESCE(prompts, 0), (SELECT COUNT(*) FROM items
                          WHERE chat = c.rowid AND kind = 'user_message')),
                        MAX(COALESCE(tool_calls, 0), (SELECT COUNT(*) FROM items
                          WHERE chat = c.rowid AND kind = 'tool_use')),
                        (SELECT body FROM items
                          WHERE chat = c.rowid AND kind = 'user_message' ORDER BY id LIMIT 1)
                   FROM chats c WHERE session_id = ?1 AND agent_id = ''",
            )?
            .query_row([session_id], |r| {
                Ok(About {
                    session_id: session_id.to_owned(),
                    provider: r.get(0)?,
                    cwd: r.get(1)?,
                    created_at: r.get(2)?,
                    updated_at: r.get(3)?,
                    prompts: r.get::<_, i64>(4)? as u64,
                    tool_calls: r.get::<_, i64>(5)? as u64,
                    first_prompt: r.get(6)?,
                })
            })
            .optional()?;
        Ok(found)
    }

    /// The one connection that writes. Held from before the caller gathers
    /// what to write, so a delete waiting for it comes after all of that.
    pub fn writer(&self) -> Writer<'_> {
        Writer {
            conn: lock(&self.write),
            db: self,
        }
    }
}

pub struct Writer<'a> {
    conn: MutexGuard<'a, Connection>,
    db: &'a ChatDb,
}

impl Writer<'_> {
    /// Write every batch, or none. Left out is one whose chat is not as this
    /// engine last saw it: writing over it would mix two chats.
    pub fn save(&mut self, batches: &[Batch]) -> Result<Written> {
        let now = now_ms().max(self.db.at_least);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut written = Written::default();
        let mut heads = Vec::with_capacity(batches.len());
        let mut brought_up = Vec::new();
        let mut taken_back = false;
        for batch in batches {
            let (key, session) = (batch.key(), &batch.session_id);
            let hidden = self.db.is_hidden(session);
            if hidden && !batch.anew {
                // Said before it was deleted.
                continue;
            }
            if hidden && !written.replaced.contains(session) {
                delete_rows(&tx, session)?;
                written.replaced.push(session.clone());
            }
            let there = head_of(&tx, session, &batch.agent_id)?;
            let known = self.db.heads.get(&key).filter(|_| !hidden);
            if there.map(|head| head.state()) != known.map(|head| head.state()) {
                written.refused.push(key.clone());
                heads.push((key, there));
                continue;
            }
            let changed = !batch.rows.is_empty() || batch.cut.is_some();
            let chat: i64 = tx
                .prepare_cached(
                    "INSERT INTO chats (session_id, provider, seq, revision, cursor, created_at, updated_at, agent_id, cwd)
                     VALUES (?1, NULLIF(?2, ''), ?3, 1, ?4, ?5, COALESCE(?8, ?5), ?7, NULLIF(?9, ''))
                     ON CONFLICT (session_id, agent_id) DO UPDATE SET
                        provider = COALESCE(excluded.provider, provider),
                        cwd = COALESCE(excluded.cwd, cwd),
                        seq = ?3, revision = revision + ?6,
                        cursor = COALESCE(?4, cursor),
                        updated_at = CASE WHEN ?6 THEN MAX(updated_at, COALESCE(?8, ?5)) ELSE updated_at END
                     RETURNING rowid",
                )?
                .query_row(
                    params![
                        session,
                        batch.provider,
                        number(batch.seq),
                        batch.cursor,
                        now,
                        i64::from(changed),
                        batch.agent_id,
                        batch.said_at,
                        batch.cwd,
                    ],
                    |r| r.get(0),
                )?;
            if let Some((prompts, tool_calls)) = batch.used {
                tx.prepare_cached(
                    "UPDATE chats SET prompts = MAX(COALESCE(prompts, 0), ?2),
                        tool_calls = MAX(COALESCE(tool_calls, 0), ?3) WHERE rowid = ?1",
                )?
                .execute(params![chat, number(prompts), number(tool_calls)])?;
            }
            if there.is_some() && batch.said_at.is_some() {
                let last: Option<i64> = tx
                    .prepare_cached("SELECT MAX(id) FROM items WHERE chat = ?1")?
                    .query_row([chat], |r| r.get(0))?;
                // After a cut, what was there may come again under another id.
                let first = last.map_or(0, |last| last as u64 + 1);
                brought_up.push((chat, if batch.cut.is_some() { u64::MAX } else { first }));
            }
            if let Some(cut) = batch.cut {
                taken_back |= tx
                    .prepare_cached("DELETE FROM items WHERE chat = ?1 AND id >= ?2")?
                    .execute(params![chat, number(cut)])?
                    > 0;
            }
            let mut put = tx.prepare_cached(
                "INSERT INTO items (chat, id, seq, kind, at, body, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (chat, id) DO UPDATE SET
                    seq = excluded.seq, kind = excluded.kind, at = excluded.at,
                    body = excluded.body, source = excluded.source",
            )?;
            for row in &batch.rows {
                put.execute(params![
                    chat,
                    number(row.id),
                    number(row.seq),
                    row.kind,
                    row.at,
                    row.body,
                    row.source
                ])?;
            }
            heads.push((key, head_of(&tx, session, &batch.agent_id)?));
        }
        tx.commit()?;
        let now = now_ms();
        for (chat, first) in brought_up {
            self.db.note_brought_up(chat, now, first);
        }
        for (key, head) in heads {
            self.know(&key, head);
        }
        if taken_back {
            self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        }
        for session in &written.replaced {
            self.db.left_alone.remove(session);
            self.db.hidden.remove(session);
            self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        }
        Ok(written)
    }

    fn know(&self, key: &str, head: Option<Head>) {
        match head {
            Some(head) => self.db.heads.insert(key.to_owned(), head),
            None => self.db.heads.remove(key).map(|(_, head)| head),
        };
    }

    /// Look at the chat `key` as it is in the file now, whoever wrote it last:
    /// this engine is about to go on with it.
    pub fn refresh(&mut self, key: &str) -> Result<()> {
        let (session, agent) = owner(key);
        if !self.db.is_left_alone(session) {
            self.know(key, head_of(&self.conn, session, agent)?);
        }
        Ok(())
    }

    /// Take the items `out` out of the chat `key`, and give others the ids of
    /// their provider's.
    pub fn name(&mut self, key: &str, out: &[u64], ids: &[(u64, String)]) -> Result<()> {
        let (session, agent) = owner(key);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(head) = head_of(&tx, session, agent)? else {
            return Ok(());
        };
        for id in out {
            tx.prepare_cached("DELETE FROM items WHERE chat = ?1 AND id = ?2")?
                .execute([head.chat, number(*id)])?;
        }
        for (id, source) in ids {
            tx.prepare_cached("UPDATE items SET source = ?3 WHERE chat = ?1 AND id = ?2")?
                .execute(params![head.chat, number(*id), source])?;
        }
        tx.execute(
            "UPDATE chats SET revision = revision + 1 WHERE rowid = ?1",
            [head.chat],
        )?;
        let head = head_of(&tx, session, agent)?;
        tx.commit()?;
        self.know(key, head);
        Ok(())
    }

    /// Start the chat of `to` as a copy of `from`'s, up to the item `below`.
    /// `to` must have none.
    pub fn copy(
        &mut self,
        from: &str,
        to: &str,
        below: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(source) = head_of(&tx, from, "")? else {
            return Ok(());
        };
        let below = below.map_or(i64::MAX, number);
        let last: Option<i64> = tx.query_row(
            "SELECT MAX(seq) FROM items WHERE chat = ?1 AND id < ?2",
            params![source.chat, below],
            |r| r.get(0),
        )?;
        let Some(last) = last else { return Ok(()) };
        let chat: i64 = tx.query_row(
            "INSERT INTO chats (session_id, provider, cwd, seq, revision, cursor, created_at, updated_at)
             SELECT ?2, provider, cwd, ?3, 1, ?4, ?5, ?5 FROM chats WHERE rowid = ?1 RETURNING rowid",
            params![
 source.chat, to, last, cursor, now_ms().max(self.db.at_least)],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO items (chat, id, seq, kind, at, body, source)
             SELECT ?2, id, seq, kind, at, body, source FROM items
              WHERE chat = ?1 AND id < ?3 ORDER BY id",
            params![source.chat, chat, below],
        )?;
        let head = head_of(&tx, to, "")?;
        tx.commit()?;
        self.know(to, head);
        Ok(())
    }

    /// Keep what came of `session_id`'s import; `None` once it has a chat.
    pub fn note_import(&mut self, session_id: &str, note: Option<&ImportNote>) -> Result<()> {
        note_import(&self.conn, session_id, note)?;
        Ok(())
    }

    /// The import of the chat `key` begins, which got as `far` as this before.
    /// `false`: it was the end of `most` engines, not counting any that got
    /// further, or that ended in order ([`Self::end_reading`]). One that was
    /// left out stays so, as its chat also gets longer by being used.
    pub fn begin_reading(&mut self, key: &str, far: u64, most: u32) -> Result<bool> {
        let (before, got) = self
            .conn
            .prepare_cached("SELECT times, far FROM reading WHERE chat = ?1 AND far >= ?2")?
            .query_row(params![key, number(far)], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?
            .unwrap_or((0, number(far)));
        let is_left_out = before >= most;
        let (times, far) = match is_left_out {
            true => (before, i64::MAX),
            false => (before + 1, got),
        };
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO reading (chat, times, far) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![key, times, far])?;
        Ok(!is_left_out)
    }

    /// That import is over, or its engine stops in order; `None` for all.
    pub fn end_reading(&mut self, key: Option<&str>) -> Result<()> {
        self.conn
            .prepare_cached("DELETE FROM reading WHERE ?1 IS NULL OR chat = ?1")?
            .execute([key])?;
        Ok(())
    }

    /// Delete the chat of `session` and its subagents'. Its text is out of the
    /// file once [`Self::empty_log`] worked as well. With
    /// [`index::PiecesLeft`] only an old index still has some of it; the chat's
    /// row stays, without anything in it, for the next try.
    pub fn delete(&mut self, session: &str) -> Result<()> {
        let left = match clear_old_indexes(&self.conn, session) {
            Err(err) if is_damage(&err) => Some(err.context(index::PiecesLeft)),
            cleared => cleared.map(|()| None)?,
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let gone = match &left {
            None => delete_rows(&tx, session)?,
            Some(_) => empty_rows(&tx, session)?,
        };
        note_import(&tx, session, None)?;
        // Those of its subagents are found by how they begin.
        tx.execute(
            "DELETE FROM reading WHERE chat = ?1 OR (chat > ?2 AND chat < ?3)",
            [
                session,
                &child_chat(session, ""),
                &format!("{session}\u{1}"),
            ],
        )?;
        tx.commit()?;
        if gone {
            self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        }
        if let Some(left) = left {
            return Err(left);
        }
        self.db.heads.retain(|key, _| owner(key).0 != session);
        self.db.left_alone.remove(session);
        self.db.hidden.remove(session);
        // It frees a page a step.
        let freed = (self.conn).pragma(None, "incremental_vacuum", RECLAIM_PAGES, |_| Ok(()));
        if let Err(err) = freed {
            tracing::warn!(?err, "the space of a deleted chat was not given back");
        }
        Ok(())
    }

    /// `secure_delete` blanked the pages of what was deleted; the write-ahead
    /// log still holds how they were. Empty it.
    /// `false` when somebody is reading: this never waits, ask again later.
    pub fn empty_log(&mut self) -> bool {
        if !self.db.log_holds_deleted.load(Ordering::Relaxed) {
            return true;
        }
        let Ok(_no_reader) = self.db.read.try_lock() else {
            return false;
        };
        let emptied = self.conn.busy_timeout(Duration::ZERO).and_then(|()| {
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    r.get::<_, i64>(0)
                })
        });
        if let Err(err) = self.conn.busy_timeout(BUSY) {
            tracing::warn!(?err, "chats: the busy timeout was not set again");
        }
        let emptied = matches!(emptied, Ok(0));
        if emptied {
            self.db.log_holds_deleted.store(false, Ordering::Relaxed);
        }
        emptied
    }

    #[cfg(test)]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn note_import(
    conn: &Connection,
    session_id: &str,
    note: Option<&ImportNote>,
) -> rusqlite::Result<()> {
    let (state, why) = match note {
        None => {
            conn.prepare_cached("DELETE FROM imports WHERE session_id = ?1")?
                .execute([session_id])?;
            return Ok(());
        }
        Some(ImportNote::Gone) => ("gone", None),
        Some(ImportNote::Empty) => ("empty", None),
        Some(ImportNote::Failed(why)) => ("failed", Some(why)),
        Some(ImportNote::ChildFailed(why)) => ("child", Some(why)),
    };
    conn.prepare_cached(
        "INSERT OR REPLACE INTO imports (session_id, state, why, at) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![session_id, state, why, now_ms()])?;
    Ok(())
}

fn clear_old_indexes(conn: &Connection, session: &str) -> Result<()> {
    let mut found = conn.prepare_cached("SELECT rowid FROM chats WHERE session_id = ?1")?;
    let chats = found.query_map([session], |r| r.get(0))?;
    let mut all = Ok(());
    for chat in chats.collect::<rusqlite::Result<Vec<i64>>>()? {
        all = all.and(index::clear_old(conn, chat));
    }
    all
}

/// Delete all of the chats of `session` but their rows. Whether there was
/// anything.
fn empty_rows(conn: &Connection, session: &str) -> rusqlite::Result<bool> {
    let items = conn
        .prepare_cached(
            "DELETE FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id = ?1)",
        )?
        .execute([session])?;
    conn.prepare_cached(
        "UPDATE chats SET cwd = NULL, cursor = NULL, revision = revision + 1 WHERE session_id = ?1",
    )?
    .execute([session])?;
    Ok(items > 0)
}

/// Whether there was anything.
fn delete_rows(conn: &Connection, session: &str) -> rusqlite::Result<bool> {
    let items = conn
        .prepare_cached(
            "DELETE FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id = ?1)",
        )?
        .execute([session])?;
    let chats = conn
        .prepare_cached("DELETE FROM chats WHERE session_id = ?1")?
        .execute([session])?;
    Ok(items + chats > 0)
}

fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.pragma_update(None, "journal_size_limit", LOG_BYTES)?;
    Ok(conn)
}

fn add_columns(conn: &mut Connection) -> Result<()> {
    fn missing(conn: &Connection) -> Result<Vec<&'static str>> {
        let mut there = conn.prepare("SELECT name FROM pragma_table_info('chats')")?;
        let there = there.query_map([], |r| r.get::<_, String>(0))?;
        let there = there.collect::<rusqlite::Result<Vec<_>>>()?;
        let name = |column: &str| column.split(' ').next().map(str::to_owned);
        let missing = ADDED_COLUMNS.into_iter();
        Ok(missing
            .filter(|column| !there.iter().any(|held| Some(held) == name(column).as_ref()))
            .collect())
    }
    if missing(conn)?.is_empty() {
        return Ok(());
    }
    // Another engine may be at it too.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for column in missing(&tx)? {
        tx.execute_batch(&format!("ALTER TABLE chats ADD COLUMN {column}"))?;
    }
    tx.commit()?;
    Ok(())
}

fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, name, |r| r.get(0))
}

impl Head {
    /// Which write of which chat this is.
    fn state(&self) -> (i64, i64, i64) {
        (self.chat, self.created_at, self.revision)
    }
}

const HEAD: &str = "SELECT c.rowid, c.created_at, c.revision, c.seq,
        (SELECT i.seq FROM items i WHERE i.chat = c.rowid ORDER BY i.id LIMIT 1)
   FROM chats c WHERE c.session_id = ?1 AND c.agent_id = ?2";

fn head_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Head> {
    Ok(Head {
        chat: r.get(0)?,
        created_at: r.get(1)?,
        revision: r.get(2)?,
        seq: r.get::<_, i64>(3)? as u64,
        first_seq: r.get::<_, Option<i64>>(4)?.map(|first| first as u64),
    })
}

fn head_of(conn: &Connection, session_id: &str, agent_id: &str) -> rusqlite::Result<Option<Head>> {
    conn.prepare_cached(HEAD)?
        .query_row([session_id, agent_id], head_row)
        .optional()
}

fn heads(conn: &Connection) -> Result<DashMap<String, Head>> {
    let all = DashMap::new();
    let mut chats = conn.prepare(
        "SELECT session_id, rowid, created_at, revision, seq FROM chats WHERE agent_id = ''",
    )?;
    let mut chats = chats.query([])?;
    while let Some(row) = chats.next()? {
        let session: String = row.get(0)?;
        let head = match head_of(conn, &session, "").map_err(anyhow::Error::from) {
            Ok(Some(head)) => head,
            Ok(None) => continue,
            // The others can be read. This one is there, and a read says what
            // is wrong with it.
            Err(err) if is_damage(&err) => Head {
                chat: row.get(1)?,
                created_at: row.get(2)?,
                revision: row.get(3)?,
                seq: row.get::<_, i64>(4)? as u64,
                first_seq: Some(1),
            },
            Err(err) => return Err(err),
        };
        all.insert(session, head);
    }
    Ok(all)
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// SQLite throws away a log whose database is missing or empty. It holds the
/// last chats of a file that was moved or lost, so that is for the user to
/// decide.
fn refuse_a_log_without_its_database(path: &Path) -> Result<()> {
    let empty = |path: &Path| std::fs::metadata(path).map_or(0, |file| file.len()) == 0;
    let log = with_end(path, "-wal");
    if empty(path) && !empty(&log) {
        bail!(
            "the file is missing or empty, but its log {} is there: put the file back, or move the log away",
            log.display()
        );
    }
    Ok(())
}

/// SQLite makes its log and index files with the mode of the database; one
/// that is there already keeps its own.
#[cfg(unix)]
fn only_the_owner_reads(path: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match made {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err).with_context(|| format!("creating {}", path.display())),
    }
    for file in ["", "-wal", "-shm"].map(|end| with_end(path, end)) {
        let mode = std::fs::metadata(&file).map(|file| file.permissions().mode());
        if mode.is_ok_and(|mode| mode & 0o077 != 0) {
            // One that cannot be changed is still the user's chats.
            let _ = std::fs::set_permissions(&file, PermissionsExt::from_mode(0o600));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn only_the_owner_reads(_path: &Path) -> Result<()> {
    Ok(())
}

/// Where the chats of the engine whose database is `db_path` are: `chats.db`
/// beside `state.db`. A database of another name (a second engine in the same
/// folder) has chats of its own.
pub fn beside(db_path: &Path) -> PathBuf {
    match db_path.file_stem().and_then(|name| name.to_str()) {
        None | Some("state") => db_path.with_file_name("chats.db"),
        Some(name) => db_path.with_file_name(format!("{name}-chats.db")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten chats grow in turn, as streamed replies do, and half are deleted:
    /// SQLite before 3.55 left some of their text in pages it had rebuilt.
    #[test]
    fn sqlite_leaves_no_text_of_a_deleted_row() {
        let dir = tempfile::tempdir().unwrap();
        for seed in 1..=5u64 {
            let path = dir.path().join(format!("{seed}.db"));
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA secure_delete=ON; PRAGMA synchronous=OFF;
                 CREATE TABLE items(rowid INTEGER PRIMARY KEY, chat INT, id INT, body TEXT,
                     UNIQUE(chat, id));",
            )
            .unwrap();
            let mut state = seed;
            let mut random = |below: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 33) % below
            };
            let mut replies = [(0i64, usize::MAX); 10];
            for _ in 0..1_500 {
                let chat = random(10) as usize;
                let (id, len) = &mut replies[chat];
                if *len >= 900 || random(10) == 0 {
                    (*id, *len) = (*id + 1, 0);
                }
                *len = 900.min(*len + 1 + random(300) as usize);
                let body = format!("z{chat}z{id:05} ").repeat(*len / 9 + 1);
                conn.execute(
                    "INSERT INTO items(chat, id, body) VALUES (?1, ?2, ?3)
                     ON CONFLICT(chat, id) DO UPDATE SET body = excluded.body",
                    params![chat as i64, *id, body],
                )
                .unwrap();
            }
            conn.execute("DELETE FROM items WHERE chat % 2 = 0", [])
                .unwrap();
            conn.close().unwrap();
            let file = std::fs::read(&path).unwrap();
            let left = |chat: usize| {
                let words = format!("z{chat}z0");
                memchr::memmem::find_iter(&file, words.as_bytes()).count()
            };
            assert!(left(1) > 0);
            let left: usize = (0..10).step_by(2).map(left).sum();
            assert_eq!(left, 0, "seed {seed}");
        }
    }

    fn batch(session: &str, ids: std::ops::RangeInclusive<u64>, text: &str) -> Batch {
        Batch {
            session_id: session.into(),
            provider: Some("acp".into()),
            seq: *ids.end(),
            rows: ids
                .map(|id| Row {
                    id,
                    seq: id,
                    kind: "assistant_text".into(),
                    at: None,
                    body: format!("{{\"text\":\"{text} {id}\"}}"),
                    source: None,
                })
                .collect(),
            ..Batch::default()
        }
    }

    const ALL: Select = Select {
        since: None,
        before: None,
        below: None,
        limit: usize::MAX,
        kinds: None,
    };

    #[test]
    fn a_write_of_several_chats_is_made_whole_or_not_at_all() {
        let db = ChatDb::open(&crate::testtmp::db_path("chats")).unwrap();
        db.writer().save(&[batch("a", 1..=2, "a")]).unwrap();
        let before = db.head("a").unwrap();
        // The second chat breaks a rule of the table.
        db.writer()
            .connection()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON items WHEN NEW.body LIKE '%bad%'
                 BEGIN SELECT RAISE(ABORT, 'no'); END",
            )
            .unwrap();
        let both = [batch("a", 3..=4, "a"), batch("b", 1..=1, "bad")];
        assert!(db.writer().save(&both).is_err());
        assert_eq!(db.head("a"), Some(before));
        assert_eq!(db.head("b"), None);
        assert_eq!(db.read("a", "", ALL).unwrap().unwrap().1.len(), 2);
    }

    #[test]
    fn a_chat_of_an_earlier_engine_is_counted_by_what_it_holds() {
        let path = crate::testtmp::db_path("chats");
        let mut said = batch("a", 1..=3, "a");
        said.rows[0].kind = "user_message".into();
        said.rows[1].kind = "tool_use".into();
        {
            let db = ChatDb::open(&path).unwrap();
            db.writer().save(&[said]).unwrap();
            let before = "ALTER TABLE chats DROP COLUMN prompts;
                          ALTER TABLE chats DROP COLUMN tool_calls;";
            db.writer().connection().execute_batch(before).unwrap();
        }
        // Opened twice: the columns are added once.
        drop(ChatDb::open(&path).unwrap());
        let db = ChatDb::open(&path).unwrap();
        let counts = |db: &ChatDb| {
            let about = db.about("a").unwrap().unwrap();
            (about.prompts, about.tool_calls)
        };
        assert_eq!(counts(&db), (1, 1));
        // What was cut is counted still, and a total never falls.
        for used in [(4, 7), (2, 8)] {
            let more = Batch {
                session_id: "a".into(),
                seq: 3,
                cut: Some(2),
                used: Some(used),
                ..Batch::default()
            };
            db.writer().save(&[more]).unwrap();
        }
        assert_eq!(counts(&db), (4, 8));
        // An engine from before went on with it, and left the totals alone.
        let mut more = batch("a", 4..=9, "a");
        more.rows
            .iter_mut()
            .for_each(|row| row.kind = "user_message".into());
        db.writer().save(&[more]).unwrap();
        assert_eq!(counts(&db), (7, 8));
    }

    #[test]
    fn a_write_that_adds_only_the_cursor_does_not_change_what_the_chat_is() {
        let db = ChatDb::open(&crate::testtmp::db_path("chats")).unwrap();
        db.writer().save(&[batch("a", 1..=2, "a")]).unwrap();
        let before = db.head("a");
        let place = Batch {
            session_id: "a".into(),
            seq: 2,
            cursor: Some("{}".into()),
            ..Batch::default()
        };
        let last_said = |set: Option<i64>| -> i64 {
            let writer = db.writer();
            let conn = writer.connection();
            if let Some(at) = set {
                conn.execute("UPDATE chats SET updated_at = ?1", [at])
                    .unwrap();
            }
            conn.query_row("SELECT updated_at FROM chats", [], |r| r.get(0))
                .unwrap()
        };
        last_said(Some(1));
        db.writer().save(&[place]).unwrap();
        assert_eq!(db.head("a"), before);
        assert_eq!(last_said(None), 1, "an agent picked up again said nothing");
        assert_eq!(db.cursor("a", "").unwrap().as_deref(), Some("{}"));
        db.writer().save(&[batch("a", 3..=3, "a")]).unwrap();
        assert_ne!(db.head("a"), before);
        assert!(last_said(None) > 1);
        assert_eq!(db.cursor("a", "").unwrap().as_deref(), Some("{}"), "kept");
    }

    #[test]
    fn a_large_delete_gives_its_space_back() {
        let path = crate::testtmp::db_path("chats");
        let db = ChatDb::open(&path).unwrap();
        let long = "x".repeat(2_000);
        db.writer().save(&[batch("a", 1..=2_000, &long)]).unwrap();
        assert!(db.writer().empty_log());
        let size = || std::fs::metadata(&path).unwrap().len();
        let full = size();
        assert!(full > 4_000_000);
        let mut writer = db.writer();
        writer.delete("a").unwrap();
        assert!(writer.empty_log());
        assert!(size() < full / 10, "{} of {full}", size());
    }

    #[test]
    fn every_database_has_chats_of_its_own() {
        let name = |db: &str| beside(Path::new(db)).to_string_lossy().into_owned();
        assert_eq!(name("/data/state.db"), "/data/chats.db");
        assert_eq!(name("/data/other.db"), "/data/other-chats.db");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_chats() {
        use std::os::unix::fs::PermissionsExt;
        let path = crate::testtmp::db_path("chats");
        let db = ChatDb::open(&path).unwrap();
        db.writer().save(&[batch("a", 1..=2, "a")]).unwrap();
        for end in ["", "-wal", "-shm"] {
            let file = format!("{}{end}", path.display());
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{file}");
            // As something else may have made it.
            std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).unwrap();
        }
        let _again = ChatDb::open(&path).unwrap();
        for end in ["", "-wal", "-shm"] {
            let file = format!("{}{end}", path.display());
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{file}");
        }
    }

    #[test]
    fn a_log_without_its_database_is_left_for_its_owner() {
        for empty in [false, true] {
            let path = crate::testtmp::db_path("chats");
            let log = with_end(&path, "-wal");
            std::fs::write(&log, "the last chats").unwrap();
            if empty {
                std::fs::write(&path, "").unwrap();
            }
            let err = ChatDb::open(&path).err().unwrap().to_string();
            assert!(err.contains("missing or empty"), "{err}");
            assert_eq!(std::fs::read(&log).unwrap(), b"the last chats");
            assert_eq!(path.exists(), empty);
        }
    }

    #[test]
    fn a_new_file_is_not_taken_for_a_lost_one() {
        let path = crate::testtmp::db_path("chats");
        let db = ChatDb::open(&path).unwrap();
        db.writer().save(&[batch("a", 1..=2, "a")]).unwrap();
        // Killed now: nothing but its beginning has left the log.
        let copy = crate::testtmp::db_path("chats");
        for end in ["", "-wal"] {
            std::fs::copy(with_end(&path, end), with_end(&copy, end)).unwrap();
        }
        assert!(std::fs::metadata(with_end(&copy, "-wal")).unwrap().len() > 0);
        assert!(ChatDb::open(&copy).unwrap().head("a").is_some());
    }
}
