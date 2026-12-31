//! `chats.db`: every saved chat, one row per item, for good.
//!
//! Beside `state.db`, and a file of its own so an older engine (after a
//! rollback) never opens it and leaves it alone. It is the user's data, not a
//! cache: nothing here deletes, renames or recreates the file, and a file this
//! engine cannot read (written by a later one, damaged) is refused as it is.
//!
//! This module knows rows, not what is in them: the item format is
//! `session::conversation::stored`, who writes when is
//! `session::conversation::saving`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use dashmap::DashMap;
use rusqlite::{params, Connection, OptionalExtension};

/// The version this engine writes. Later ones may only add to it.
const VERSION: i64 = 1;
/// How long a statement waits for another process holding the file.
const BUSY: Duration = Duration::from_secs(2);
/// The write-ahead log is cut back to this after a checkpoint.
const LOG_BYTES: i64 = 8 * 1024 * 1024;
/// Pages given back to the disk with each delete (16 MB of 4 KB pages).
const RECLAIM_PAGES: i64 = 4096;
/// How often a delete tries to empty the write-ahead log.
const TRUNCATE_TRIES: usize = 5;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chats (
    rowid      INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    -- '' is the session's own chat, anything else one of its subagents'.
    agent_id   TEXT NOT NULL DEFAULT '',
    provider   TEXT,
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
    -- The provider's own id for it, for a driver that finds items by one.
    source TEXT,
    UNIQUE (chat, id)
);";

/// One item as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub seq: u64,
    pub kind: String,
    pub at: Option<String>,
    pub body: String,
}

/// What one chat gained since it was last written.
#[derive(Debug, Default)]
pub struct Batch {
    pub session_id: String,
    pub provider: Option<String>,
    /// The chat's highest sequence.
    pub seq: u64,
    /// Everything from this id on was taken back.
    pub cut: Option<u64>,
    pub cursor: Option<String>,
    pub rows: Vec<Row>,
}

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
#[derive(Debug, Clone, Copy)]
pub struct Select {
    pub since: Option<u64>,
    pub before: Option<u64>,
    pub below: Option<u64>,
    pub limit: usize,
}

pub struct ChatDb {
    /// Writes and reads have a connection each, so neither waits for the other.
    write: Mutex<Connection>,
    read: Mutex<Connection>,
    heads: DashMap<String, Head>,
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
        only_the_owner_reads(path)?;
        let write = connect(path)?;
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
        let heads = heads(&write)?;
        Ok(Self {
            read: Mutex::new(connect(path)?),
            write: Mutex::new(write),
            heads,
        })
    }

    /// The saved chat of `session_id`, if it has one. Never touches the disk.
    pub fn head(&self, session_id: &str) -> Option<Head> {
        self.heads.get(session_id).map(|head| *head)
    }

    /// The chat as it stands and the selected items, oldest first; `None`
    /// when there is no such chat.
    pub fn read(&self, session_id: &str, select: Select) -> Result<Option<(Head, Vec<Row>)>> {
        let mut conn = lock(&self.read);
        // One transaction: the head describes exactly what is served.
        let tx = conn.transaction()?;
        let Some(head) = head_of(&tx, session_id)? else {
            return Ok(None);
        };
        let since = select.since.map_or(0, number);
        let mut rows = {
            let mut found = tx.prepare_cached(
                // The item holding `since` may have grown past it: it is the
                // last one that began by then.
                "SELECT id, seq, kind, at, body FROM items
                  WHERE chat = ?1
                    AND id >= COALESCE((SELECT MAX(id) FROM items WHERE chat = ?1 AND id <= ?2), 0)
                    AND id < ?3 AND seq > ?2 AND seq < ?4
                  ORDER BY id DESC LIMIT ?5",
            )?;
            let before = select.before.map_or(i64::MAX, number);
            // An item began no later than its last update.
            let below = select.below.map_or(i64::MAX, number).min(before);
            let rows = found.query_map(
                params![head.chat, since, below, before, number(select.limit as u64)],
                |r| {
                    Ok(Row {
                        id: r.get::<_, i64>(0)? as u64,
                        seq: r.get::<_, i64>(1)? as u64,
                        kind: r.get(2)?,
                        at: r.get(3)?,
                        body: r.get(4)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.reverse();
        Ok(Some((head, rows)))
    }

    /// The cursor saved with the chat.
    pub fn cursor(&self, session_id: &str) -> Result<Option<String>> {
        let found = lock(&self.read)
            .prepare_cached("SELECT cursor FROM chats WHERE session_id = ?1 AND agent_id = ''")?
            .query_row([session_id], |r| r.get(0))
            .optional()?;
        Ok(found.flatten())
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
    /// Write every batch, or none.
    pub fn save(&mut self, batches: &[Batch]) -> Result<()> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let mut heads = Vec::with_capacity(batches.len());
        for batch in batches {
            let changed = !batch.rows.is_empty() || batch.cut.is_some();
            let chat: i64 = tx
                .prepare_cached(
                    "INSERT INTO chats (session_id, provider, seq, revision, cursor, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5)
                     ON CONFLICT (session_id, agent_id) DO UPDATE SET
                        provider = COALESCE(?2, provider), seq = ?3, revision = revision + ?6,
                        cursor = COALESCE(?4, cursor),
                        updated_at = CASE WHEN ?6 THEN ?5 ELSE updated_at END
                     RETURNING rowid",
                )?
                .query_row(
                    params![
                        batch.session_id,
                        batch.provider,
                        number(batch.seq),
                        batch.cursor,
                        now,
                        i64::from(changed),
                    ],
                    |r| r.get(0),
                )?;
            if let Some(cut) = batch.cut {
                tx.prepare_cached("DELETE FROM items WHERE chat = ?1 AND id >= ?2")?
                    .execute(params![chat, number(cut)])?;
            }
            let mut put = tx.prepare_cached(
                "INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (chat, id) DO UPDATE SET
                    seq = excluded.seq, kind = excluded.kind, at = excluded.at, body = excluded.body",
            )?;
            for row in &batch.rows {
                put.execute(params![
                    chat,
                    number(row.id),
                    number(row.seq),
                    row.kind,
                    row.at,
                    row.body
                ])?;
            }
            heads.extend(head_of(&tx, &batch.session_id)?);
        }
        tx.commit()?;
        for (batch, head) in batches.iter().zip(heads) {
            self.db.heads.insert(batch.session_id.clone(), head);
        }
        Ok(())
    }

    /// Delete the chats of `sessions` and their subagents', so that their text
    /// is no longer in the file or its log.
    pub fn delete(&mut self, sessions: &[String]) -> Result<()> {
        // Gone for every reader at once, also when the disk refuses.
        for session in sessions {
            self.db.heads.remove(session);
        }
        let tx = self.conn.transaction()?;
        for session in sessions {
            tx.prepare_cached(
                "DELETE FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id = ?1)",
            )?
            .execute([session])?;
            tx.prepare_cached("DELETE FROM chats WHERE session_id = ?1")?
                .execute([session])?;
        }
        tx.commit()?;
        // Also when nothing was left to delete: an engine that crashed right
        // after the rows went left them in the log.
        // It frees a page a step.
        self.conn
            .pragma(None, "incremental_vacuum", RECLAIM_PAGES, |_| Ok(()))?;
        // `secure_delete` blanked the pages; the log still holds how they were.
        let _reads_done = lock(&self.db.read);
        for _ in 0..TRUNCATE_TRIES {
            let busy: i64 = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            if busy == 0 {
                return Ok(());
            }
        }
        bail!("another process is reading the chats, so their log could not be emptied")
    }

    #[cfg(test)]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.pragma_update(None, "journal_size_limit", LOG_BYTES)?;
    Ok(conn)
}

fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, name, |r| r.get(0))
}

const HEAD: &str = "SELECT c.session_id, c.rowid, c.created_at, c.revision, c.seq,
        (SELECT i.seq FROM items i WHERE i.chat = c.rowid ORDER BY i.id LIMIT 1)
   FROM chats c WHERE c.agent_id = ''";

fn head_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Head)> {
    let head = Head {
        chat: r.get(1)?,
        created_at: r.get(2)?,
        revision: r.get(3)?,
        seq: r.get::<_, i64>(4)? as u64,
        first_seq: r.get::<_, Option<i64>>(5)?.map(|first| first as u64),
    };
    Ok((r.get(0)?, head))
}

fn head_of(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<Head>> {
    let found = conn
        .prepare_cached(&format!("{HEAD} AND c.session_id = ?1"))?
        .query_row([session_id], head_row)
        .optional()?;
    Ok(found.map(|(_, head)| head))
}

fn heads(conn: &Connection) -> rusqlite::Result<DashMap<String, Head>> {
    let all = DashMap::new();
    let mut stmt = conn.prepare(HEAD)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (session, head) = head_row(row)?;
        all.insert(session, head);
    }
    Ok(all)
}

/// SQLite gives its log and index files the same mode as the database.
#[cfg(unix)]
fn only_the_owner_reads(path: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match made {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let mode = std::fs::metadata(path)?.permissions().mode();
            if mode & 0o077 != 0 {
                // One that cannot be changed is still the user's chats.
                let _ = std::fs::set_permissions(path, PermissionsExt::from_mode(0o600));
            }
            Ok(())
        }
        Err(err) => Err(err).with_context(|| format!("creating {}", path.display())),
    }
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
        assert_eq!(db.read("a", ALL).unwrap().unwrap().1.len(), 2);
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
        assert_eq!(db.cursor("a").unwrap().as_deref(), Some("{}"));
        db.writer().save(&[batch("a", 3..=3, "a")]).unwrap();
        assert_ne!(db.head("a"), before);
        assert!(last_said(None) > 1);
        assert_eq!(db.cursor("a").unwrap().as_deref(), Some("{}"), "kept");
    }

    #[test]
    fn a_large_delete_gives_its_space_back() {
        let path = crate::testtmp::db_path("chats");
        let db = ChatDb::open(&path).unwrap();
        let long = "x".repeat(2_000);
        db.writer().save(&[batch("a", 1..=2_000, &long)]).unwrap();
        db.writer().delete(&[]).unwrap();
        let size = || std::fs::metadata(&path).unwrap().len();
        let full = size();
        assert!(full > 4_000_000);
        db.writer().delete(&["a".into()]).unwrap();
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
        }
    }
}
