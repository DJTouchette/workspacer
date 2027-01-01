//! A backup of chats: a SQLite file with the `chats` and `items` of `chats.db`
//! and, in `history`, what the session list says of each. Any copy of a
//! `chats.db` can be read back as well.
//!
//! Rows are carried as they are stored, so an item of a kind that this version
//! does not know is in the backup and comes back.
//!
//! One is written under another name ([`partial`]), synced, read back from the
//! disk and compared with what went in ([`Backup::finish`]), and only then gets
//! its own. So a file of that name is whole.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior};

use super::aging::{Looker, UNFINISHED};
use super::{head_of, is_damage, now_ms, number, pragma, with_end, ChatDb, Head, Writer};
use super::{BUSY, SCHEMA, VERSION};

const ABOUT: &str = "
CREATE TABLE history (
    session_id TEXT PRIMARY KEY,
    -- JSON (`session::conversation::retention`).
    facts      TEXT NOT NULL
);
CREATE TABLE about (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);";

/// What one session's chats add up to, for comparing the backup with them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Sum {
    rows: u64,
    hash: u64,
}

/// What of the chats went into a backup: enough to know later that none of them
/// changed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied {
    /// Every chat of the session as it was, by `agent_id`.
    heads: Vec<(String, Head)>,
}

/// A backup that is being written.
pub struct Backup {
    conn: Connection,
    partial: PathBuf,
    to: PathBuf,
    sums: HashMap<String, Sum>,
}

/// The name of a backup until it is whole.
pub fn partial(to: &Path) -> PathBuf {
    with_end(to, ".partial")
}

struct ChatRow {
    rowid: i64,
    agent_id: String,
    provider: Option<String>,
    cwd: Option<String>,
    seq: i64,
    revision: i64,
    cursor: Option<String>,
    created_at: i64,
    updated_at: i64,
}

const CHAT: &str =
    "SELECT rowid, agent_id, provider, cwd, seq, revision, cursor, created_at, updated_at
   FROM chats WHERE session_id = ?1 AND agent_id NOT LIKE ?2 || '%' ORDER BY agent_id";

fn chat_rows(conn: &Connection, session: &str) -> rusqlite::Result<Vec<ChatRow>> {
    let mut found = conn.prepare_cached(CHAT)?;
    let rows = found.query_map([session, UNFINISHED], |r| {
        Ok(ChatRow {
            rowid: r.get(0)?,
            agent_id: r.get(1)?,
            provider: r.get(2)?,
            cwd: r.get(3)?,
            seq: r.get(4)?,
            revision: r.get(5)?,
            cursor: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
        })
    })?;
    rows.collect()
}

struct ItemRow {
    id: i64,
    seq: i64,
    kind: String,
    at: Option<String>,
    body: String,
    source: Option<String>,
}

const ITEMS: &str = "SELECT id, seq, kind, at, body, source FROM items
   WHERE chat = ?1 AND id > ?2 ORDER BY id";

fn item_row(r: &Row<'_>) -> rusqlite::Result<ItemRow> {
    Ok(ItemRow {
        id: r.get(0)?,
        seq: r.get(1)?,
        kind: r.get(2)?,
        at: r.get(3)?,
        body: r.get(4)?,
        source: r.get(5)?,
    })
}

const PUT_CHAT: &str = "INSERT INTO chats
   (session_id, agent_id, provider, cwd, seq, revision, cursor, created_at, updated_at)
   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING rowid";

fn put_chat(conn: &Connection, session: &str, agent: &str, row: &ChatRow) -> rusqlite::Result<i64> {
    conn.prepare_cached(PUT_CHAT)?.query_row(
        params![
            session,
            agent,
            row.provider,
            row.cwd,
            row.seq,
            row.revision,
            row.cursor,
            row.created_at,
            row.updated_at
        ],
        |r| r.get(0),
    )
}

fn put_item(conn: &Connection, chat: i64, row: &ItemRow) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO items (chat, id, seq, kind, at, body, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        chat, row.id, row.seq, row.kind, row.at, row.body, row.source
    ])?;
    Ok(())
}

/// Adds up everything that is kept of a session.
#[derive(Default)]
struct Adding {
    hasher: DefaultHasher,
    rows: u64,
}

impl Adding {
    fn chat(&mut self, row: &ChatRow) {
        self.rows += 1;
        (&row.agent_id, &row.provider, &row.cwd, &row.cursor).hash(&mut self.hasher);
        (row.seq, row.revision, row.created_at, row.updated_at).hash(&mut self.hasher);
    }

    fn item(&mut self, row: &ItemRow) {
        self.rows += 1;
        (row.id, row.seq, &row.kind, &row.at, &row.body, &row.source).hash(&mut self.hasher);
    }

    fn sum(mut self, facts: Option<&str>) -> Sum {
        facts.hash(&mut self.hasher);
        Sum {
            rows: self.rows,
            hash: self.hasher.finish(),
        }
    }
}

impl Backup {
    /// Begin one that will be at `to`, in a folder that is there. What an engine
    /// that was killed left of the same name is replaced.
    pub fn begin(to: &Path) -> Result<Self> {
        ensure!(
            !to.exists(),
            "there is a file named {} already",
            to.display()
        );
        let partial = partial(to);
        super::super::history::remove_if_there(&partial)?;
        let conn = Connection::open(&partial)
            .with_context(|| format!("{} cannot be written", to.display()))?;
        only_for_its_owner(&partial)?;
        // A kill leaves a file nobody reads, and the whole is synced at the end.
        conn.pragma_update(None, "journal_mode", "OFF")?;
        conn.pragma_update(None, "synchronous", "OFF")?;
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA} {ABOUT} PRAGMA user_version = {VERSION}; COMMIT;"
        ))?;
        Ok(Self {
            conn,
            partial,
            to: to.to_owned(),
            sums: HashMap::new(),
        })
    }

    /// Copy the chats of `session`, and `facts` about it, in one look at them.
    /// `None` when it has no chat (any more).
    pub fn add(
        &mut self,
        from: &Looker,
        session: &str,
        facts: Option<&str>,
    ) -> Result<Option<Copied>> {
        let read = from.0.unchecked_transaction()?;
        let chats = chat_rows(&read, session)?;
        if !chats.iter().any(|chat| chat.agent_id.is_empty()) {
            return Ok(None);
        }
        let out = self.conn.transaction()?;
        let (mut adding, mut heads) = (Adding::default(), Vec::new());
        for row in chats {
            let head = head_of(&read, session, &row.agent_id)?;
            heads.push((row.agent_id.clone(), head.context("a chat without a row")?));
            let chat = put_chat(&out, session, &row.agent_id, &row)?;
            adding.chat(&row);
            let mut found = read.prepare_cached(ITEMS)?;
            for item in found.query_map(params![row.rowid, -1], item_row)? {
                let item = item?;
                put_item(&out, chat, &item)?;
                adding.item(&item);
            }
        }
        if let Some(facts) = facts {
            out.execute(
                "INSERT INTO history (session_id, facts) VALUES (?1, ?2)",
                [session, facts],
            )?;
        }
        out.commit()?;
        self.sums.insert(session.to_owned(), adding.sum(facts));
        Ok(Some(Copied { heads }))
    }

    /// Sync the file, read all of it back and give it its name. An error is a
    /// backup that is not to be relied on; nothing of it is left. Returns
    /// how long the file is. `rest` is called now and then, and may stop it.
    pub fn finish(mut self, rest: &mut dyn FnMut() -> Result<()>) -> Result<u64> {
        let conn = std::mem::replace(&mut self.conn, Connection::open_in_memory()?);
        for (key, value) in [
            ("made_at", now_ms().to_string()),
            ("chats", self.sums.len().to_string()),
        ] {
            conn.execute(
                "INSERT INTO about (key, value) VALUES (?1, ?2)",
                [key, &value],
            )?;
        }
        conn.close().map_err(|(_, err)| err)?;
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&self.partial)?;
        file.sync_all()
            .context("the disk did not take the backup")?;
        // What is compared is what the disk has, not what is still in memory.
        forget_cached(&file);
        let len = file.metadata()?.len();
        drop(file);
        self.check(rest)
            .context("the backup does not read back as it was written")?;
        ensure!(
            !self.to.exists(),
            "there is a file named {} already",
            self.to.display()
        );
        std::fs::rename(&self.partial, &self.to)?;
        #[cfg(unix)]
        if let Some(folder) = self.to.parent() {
            std::fs::File::open(folder)?.sync_all()?;
        }
        Ok(len)
    }

    fn check(&self, rest: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        let back = Saved::open(&self.partial)?;
        let sessions = back.sessions()?;
        ensure!(
            sessions.len() == self.sums.len(),
            "{} chats are in it, not {}",
            sessions.len(),
            self.sums.len()
        );
        for session in sessions {
            let found = back.sum(&session)?;
            ensure!(
                self.sums.get(&session) == Some(&found),
                "a chat is not the same"
            );
            rest()?;
        }
        Ok(())
    }
}

impl Drop for Backup {
    fn drop(&mut self) {
        // Gone already when it was finished.
        if let Err(err) = super::super::history::remove_if_there(&self.partial) {
            tracing::warn!(?err, "an unfinished backup could not be removed");
        }
    }
}

fn only_for_its_owner(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A file system without permissions (a USB stick) refuses.
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::info!(?err, "a backup is as open as its folder");
        }
    }
    let _ = path;
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn forget_cached(file: &std::fs::File) {
    use std::os::fd::AsRawFd;
    // SAFETY: a hint about an open descriptor; it touches no memory of ours.
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn forget_cached(_: &std::fs::File) {}

/// A backup, or a copy of a `chats.db`, to read from. Never written to.
pub struct Saved {
    conn: Connection,
    has_history: bool,
}

/// One session's chats as they come back: to be written one part after the
/// other.
pub struct Coming {
    session: String,
    chats: Vec<ChatRow>,
    /// Which one is next, where it is in the store, and its last item there.
    at: usize,
    into: Option<(i64, i64)>,
}

impl Coming {
    /// Of the session's own chat.
    pub fn provider(&self) -> Option<&str> {
        let own = self.chats.iter().find(|chat| chat.agent_id.is_empty());
        own?.provider.as_deref()
    }
}

impl Saved {
    /// Open the file at `path` and look whether it is whole (blocking, for as
    /// long as it is big).
    pub fn open(path: &Path) -> Result<Self> {
        let not_one = "this is not a backup of chats";
        let mut first = [0; 16];
        let mut file = std::fs::File::open(path)
            .with_context(|| format!("{} cannot be read", path.display()))?;
        std::io::Read::read_exact(&mut file, &mut first).context(not_one)?;
        ensure!(&first == b"SQLite format 3\0", not_one);
        drop(file);
        let log = with_end(path, "-wal");
        let has_log = std::fs::metadata(log).is_ok_and(|meta| meta.len() > 0);
        // A file in write-ahead mode can otherwise only be read in a folder that
        // can be written to.
        let uri = format!(
            "file:{}{}",
            uri_path(path),
            if has_log { "" } else { "?immutable=1" }
        );
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(BUSY)?;
        // It may come from anywhere.
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        let version = pragma(&conn, "user_version").context(not_one)?;
        if version > VERSION {
            bail!("it was written by a newer version of Workspacer (format {version}, this one knows {VERSION})");
        }
        let is_table = |name: &str| -> Result<bool> {
            let of = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1";
            Ok(conn.prepare(of)?.exists([name])?)
        };
        ensure!(
            version == VERSION && is_table("chats")? && is_table("items")?,
            not_one
        );
        let has_history = is_table("history")?;
        let found: String = conn
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
            .context("it is damaged")?;
        ensure!(found == "ok", "it is damaged: {found}");
        Ok(Self { conn, has_history })
    }

    /// The sessions whose chats are in it.
    pub fn sessions(&self) -> Result<Vec<String>> {
        let mut found = (self.conn)
            .prepare("SELECT session_id FROM chats WHERE agent_id = '' ORDER BY rowid")?;
        let sessions = found.query_map([], |r| r.get(0))?;
        Ok(sessions.collect::<rusqlite::Result<_>>()?)
    }

    /// What it says about `session` beside its chats.
    pub fn facts(&self, session: &str) -> Result<Option<String>> {
        if !self.has_history {
            return Ok(None);
        }
        Ok(self
            .conn
            .prepare_cached("SELECT facts FROM history WHERE session_id = ?1")?
            .query_row([session], |r| r.get(0))
            .optional()?)
    }

    /// The highest sequence of the session's own chat.
    pub fn last_seq(&self, session: &str) -> Result<u64> {
        let of = "SELECT seq FROM chats WHERE session_id = ?1 AND agent_id = ''";
        let seq: i64 = (self.conn.prepare_cached(of)?).query_row([session], |r| r.get(0))?;
        Ok(seq.max(0) as u64)
    }

    fn sum(&self, session: &str) -> Result<Sum> {
        let mut adding = Adding::default();
        for row in chat_rows(&self.conn, session)? {
            adding.chat(&row);
            let mut found = self.conn.prepare_cached(ITEMS)?;
            for item in found.query_map(params![row.rowid, -1], item_row)? {
                adding.item(&item?);
            }
        }
        Ok(adding.sum(self.facts(session)?.as_deref()))
    }

    /// Begin to bring the chats of `session` back.
    pub fn bring(&self, session: &str) -> Result<Coming> {
        Ok(Coming {
            session: session.to_owned(),
            chats: chat_rows(&self.conn, session)?,
            at: 0,
            into: None,
        })
    }
}

/// `path` in a `file:` address, on any system.
fn uri_path(path: &Path) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let text = path.to_string_lossy().replace('\\', "/");
    if !text.starts_with('/') && cfg!(windows) {
        out.push('/');
    }
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b':' | b'.' | b'-' | b'_' => {
                out.push(byte as char);
            }
            other => write!(out, "%{other:02X}").expect("a String takes everything"),
        }
    }
    out
}

impl ChatDb {
    /// Whether the chats of `session` are as they were when they were `copied`.
    pub fn is_as_copied(&self, from: &Looker, session: &str, copied: &Copied) -> Result<bool> {
        let read = from.0.unchecked_transaction()?;
        let mut now = Vec::new();
        for row in chat_rows(&read, session)? {
            if let Some(head) = head_of(&read, session, &row.agent_id)? {
                now.push((row.agent_id, head));
            }
        }
        Ok(now == copied.heads)
    }
}

impl Writer<'_> {
    /// Whether the store has a chat of `session`, whoever may see it.
    pub fn has_chat(&self, session: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM chats WHERE session_id = ?1 AND agent_id NOT LIKE ?2 || '%'",
            )?
            .exists([session, UNFINISHED])?)
    }

    /// Write the next part of `coming`, about `bytes` of it. Whether it is all
    /// there now; nothing shows it before [`Self::bring_in`].
    pub fn bring_part(&mut self, from: &Saved, coming: &mut Coming, bytes: usize) -> Result<bool> {
        let Some(row) = coming.chats.get(coming.at) else {
            return Ok(true);
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (chat, last) = match coming.into {
            Some(into) => into,
            None => {
                let agent = format!("{UNFINISHED}{}", row.agent_id);
                (put_chat(&tx, &coming.session, &agent, row)?, -1)
            }
        };
        let (mut last, mut size, mut whole) = (last, 0, true);
        {
            let mut found = from.conn.prepare_cached(ITEMS)?;
            let mut rows = found.query(params![row.rowid, last])?;
            while let Some(item) = rows.next()? {
                if size >= bytes {
                    whole = false;
                    break;
                }
                let item = item_row(item)?;
                ensure!(
                    item.id >= 0 && item.seq >= item.id && item.seq <= row.seq,
                    "its numbers do not go together"
                );
                size += item.body.len() + 64;
                last = item.id;
                put_item(&tx, chat, &item)?;
            }
        }
        tx.commit()?;
        coming.into = Some((chat, last));
        if whole {
            coming.at += 1;
            coming.into = None;
        }
        Ok(coming.at == coming.chats.len())
    }

    /// Show the chats of `session` that [`Self::bring_part`] wrote, from now on.
    /// `false`, and they are gone: there is a chat of it.
    pub fn bring_in(&mut self, session: &str) -> Result<bool> {
        if self.has_chat(session)? {
            self.drop_unfinished()?;
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE chats SET agent_id = substr(agent_id, 2)
              WHERE session_id = ?1 AND agent_id LIKE ?2 || '%'",
            [session, UNFINISHED],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO restored (session_id, at) VALUES (?1, ?2)",
            params![session, now_ms()],
        )?;
        super::note_import(&tx, session, None)?;
        let head = head_of(&tx, session, "")?;
        tx.commit()?;
        self.know(session, head);
        Ok(true)
    }

    /// Take out what was not brought in whole: a part of it at a time. Whether
    /// that was all.
    pub fn drop_unfinished(&mut self) -> Result<bool> {
        const PART: u64 = 2000;
        let mut left = PART;
        let of = "SELECT rowid FROM chats WHERE agent_id LIKE ?1 || '%'";
        let chats: Vec<i64> = {
            let mut found = self.conn.prepare_cached(of)?;
            let chats = found.query_map([UNFINISHED], |r| r.get(0))?;
            chats.collect::<rusqlite::Result<_>>()?
        };
        for chat in chats {
            let gone = self
                .conn
                .prepare_cached(
                    "DELETE FROM items WHERE rowid IN (SELECT rowid FROM items WHERE chat = ?1 LIMIT ?2)",
                )?
                .execute(params![chat, number(left)])? as u64;
            left = left.saturating_sub(gone);
            if left == 0 {
                return Ok(false);
            }
            self.conn
                .prepare_cached("DELETE FROM chats WHERE rowid = ?1")?
                .execute([chat])?;
        }
        Ok(true)
    }

    /// Leave the chat of `session` that was just brought in alone, as one of a
    /// provider whose chats this version does not save.
    pub fn leave_alone(&self, session: &str) {
        self.db.heads.remove(session);
        self.db.left_alone.insert(session.to_owned(), ());
    }
}

/// Whether what stopped an import of one chat is that chat's own fault, and the
/// others can go on.
pub fn is_its_fault(err: &anyhow::Error) -> bool {
    !err.is::<rusqlite::Error>() || is_damage(err)
}
