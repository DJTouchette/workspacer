//! What gets old in `chats.db`: how long ago each chat was used, tool output
//! taken out of old ones, and the space given back. A few rows at a time, so
//! whoever saves or reads a chat meanwhile never waits for long. What goes and
//! when is `session::conversation::retention`'s to say.

use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};

use super::{head_of, lock, number, owner, pragma, ChatDb, Head, Writer, BUSY};

/// Made in every file that lacks it. An engine from before leaves it alone, but
/// runs the trigger: a later chat can get the `rowid` of a deleted one.
pub(super) const SCHEMA: &str = "
-- What the user agreed to (`conversation::retention`).
CREATE TABLE IF NOT EXISTS retention (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Chats whose tool output was taken out, and up to which item.
CREATE TABLE IF NOT EXISTS trimmed (
    chat    INTEGER PRIMARY KEY,
    through INTEGER NOT NULL
);
-- Chats that came from a backup, and when (Unix ms): their age counts anew.
CREATE TABLE IF NOT EXISTS restored (
    session_id TEXT PRIMARY KEY,
    at         INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS aging_chat_deleted AFTER DELETE ON chats
BEGIN
    DELETE FROM trimmed WHERE chat = old.rowid;
    DELETE FROM restored WHERE session_id = old.session_id AND old.agent_id = '';
END;";

/// A chat that is being put back from a backup has this in front of its
/// `agent_id` until it is whole, so nothing finds it.
pub(super) const UNFINISHED: &str = "\u{1}";

/// Free pages kept for the next rows (1 MB of 4 KB pages).
const SPARE_PAGES: i64 = 256;

/// When the chats of one session were last used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Age {
    pub session_id: String,
    /// The earliest and the latest time on record for it, Unix ms.
    pub first_at: i64,
    pub last_at: i64,
    /// When the first of them came into the file, by whatever way.
    pub saved_at: i64,
    /// It came from a backup then.
    pub restored_at: Option<i64>,
    /// Some of its items were not looked at for tool output yet.
    pub untrimmed: bool,
}

/// One chat of a session that may still hold tool output.
#[derive(Debug, Clone)]
pub struct Untrimmed {
    pub key: String,
    /// Up to this item it was taken out.
    pub through: u64,
}

/// A stored item that may hold tool output.
#[derive(Debug, Clone)]
pub struct Output {
    pub id: u64,
    pub kind: String,
    pub body: String,
    /// The body of the call that it answers.
    pub call: Option<String>,
}

/// The next of a chat's items to look at.
#[derive(Debug)]
pub struct Outputs {
    /// The chat as it was then.
    pub head: Head,
    pub items: Vec<Output>,
    /// Everything up to this item is in `items` or holds nothing to take out.
    pub through: u64,
    /// There are more.
    pub more: bool,
}

/// A connection of its own that only reads: a long look through the file
/// keeps nobody waiting for the one that serves the chats.
pub struct Looker(pub(super) Connection);

impl ChatDb {
    pub fn looker(&self) -> Result<Looker> {
        let path = lock(&self.write).path().map(str::to_owned);
        let path = path.context("the chats have no file")?;
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY)?;
        Ok(Looker(conn))
    }

    /// Whether the chat of `session_id` is one that this version serves.
    pub fn is_served(&self, session_id: &str) -> bool {
        !self.is_hidden(session_id)
            && !self.is_left_alone(session_id)
            && self.heads.contains_key(session_id)
    }
}

/// Delete the last items of `chat`: about `bytes` of them, or one. How much
/// that was. The last ones, as the search index lets go of everything from the
/// part on that has the first one of them.
pub(super) fn delete_items(tx: &Connection, chat: i64, bytes: usize) -> rusqlite::Result<usize> {
    let (mut from, mut size) = (None, 0);
    {
        let mut found = tx.prepare_cached(
            "SELECT id, length(CAST(body AS BLOB)) FROM items WHERE chat = ?1 ORDER BY id DESC",
        )?;
        let mut rows = found.query([chat])?;
        while size < bytes {
            let Some(row) = rows.next()? else { break };
            from = Some(row.get::<_, i64>(0)?);
            size += row.get::<_, i64>(1)?.max(0) as usize + 64;
        }
    }
    if let Some(from) = from {
        tx.prepare_cached("DELETE FROM items WHERE chat = ?1 AND id >= ?2")?
            .execute([chat, from])?;
    }
    Ok(size)
}

/// When chats last went for their age, as the settings in this file note: a
/// computer that starts with an old time must not date a new chat before that,
/// or it is due once the clock is right.
pub(super) fn known_time(conn: &Connection) -> Result<i64> {
    let of = "SELECT CASE WHEN json_valid(value) THEN json_extract(value, '$.chats_at') END
                FROM retention WHERE key = 'passed'";
    let at = conn.query_row(of, [], |r| r.get::<_, Option<i64>>(0));
    // Later than that, so nobody counts as told of what comes in now.
    Ok(at.optional()?.flatten().unwrap_or(0).saturating_add(1))
}

impl Looker {
    /// How old every session's chats are.
    pub fn ages(&self) -> Result<Vec<Age>> {
        let mut found = self.0.prepare_cached(
            "SELECT c.session_id, MIN(c.created_at, c.updated_at), MAX(c.updated_at),
                    MIN(MIN(c.created_at, c.updated_at)),
                    (SELECT at FROM restored r WHERE r.session_id = c.session_id),
                    MAX(c.seq > COALESCE((SELECT through FROM trimmed t WHERE t.chat = c.rowid), -1)),
                    MIN(c.created_at)
               FROM chats c WHERE c.agent_id NOT LIKE ?1 || '%' GROUP BY c.session_id",
        )?;
        let ages = found.query_map([UNFINISHED], |r| {
            Ok(Age {
                session_id: r.get(0)?,
                last_at: r.get(2)?,
                first_at: r.get(3)?,
                restored_at: r.get(4)?,
                untrimmed: r.get(5)?,
                saved_at: r.get(6)?,
            })
        })?;
        Ok(ages.collect::<rusqlite::Result<_>>()?)
    }

    /// How old the chats of `session_id` are.
    pub fn age(&self, session_id: &str) -> Result<Option<Age>> {
        let found = self
            .0
            .prepare_cached(
                "SELECT MIN(MIN(created_at, updated_at)), MAX(updated_at),
                        (SELECT at FROM restored WHERE session_id = ?1), MIN(created_at)
                   FROM chats WHERE session_id = ?1 AND agent_id NOT LIKE ?2 || '%'",
            )?
            .query_row([session_id, UNFINISHED], |r| {
                let first: Option<i64> = r.get(0)?;
                let (Some(first_at), last_at) = (first, r.get::<_, Option<i64>>(1)?) else {
                    return Ok(None);
                };
                Ok(Some(Age {
                    session_id: session_id.to_owned(),
                    first_at,
                    last_at: last_at.unwrap_or(0),
                    restored_at: r.get(2)?,
                    untrimmed: false,
                    saved_at: r.get(3)?,
                }))
            })?;
        Ok(found)
    }

    /// The chats of `session_id` that may still hold tool output.
    pub fn untrimmed(&self, session_id: &str) -> Result<Vec<Untrimmed>> {
        let mut found = self.0.prepare_cached(
            "SELECT c.agent_id, COALESCE(t.through, 0) FROM chats c
               LEFT JOIN trimmed t ON t.chat = c.rowid
              WHERE c.session_id = ?1 AND c.agent_id NOT LIKE ?2 || '%'
                AND c.seq > COALESCE(t.through, -1)",
        )?;
        let chats = found.query_map([session_id, UNFINISHED], |r| {
            let agent: String = r.get(0)?;
            Ok(Untrimmed {
                key: match agent.as_str() {
                    "" => session_id.to_owned(),
                    agent => super::child_chat(session_id, agent),
                },
                through: r.get::<_, i64>(1)? as u64,
            })
        })?;
        Ok(chats.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether the chats of `session_id` hold something a tool put out that was
    /// not looked at yet.
    pub fn has_output(&self, session_id: &str) -> Result<bool> {
        let of = "SELECT 1 FROM chats c JOIN items i ON i.chat = c.rowid
              WHERE c.session_id = ?1 AND c.agent_id NOT LIKE ?2 || '%'
                AND i.id > COALESCE((SELECT through FROM trimmed t WHERE t.chat = c.rowid), -1)
                AND i.kind IN ('tool_use', 'tool_result', 'command_output')";
        Ok((self.0.prepare_cached(of)?).exists([session_id, UNFINISHED])?)
    }

    /// The items of the chat `key` after `through` that a tool was given or
    /// put out, until they are about `bytes`; `None` when there is no such chat.
    pub fn outputs(&self, key: &str, through: u64, bytes: usize) -> Result<Option<Outputs>> {
        let (session, agent) = owner(key);
        let tx = self.0.unchecked_transaction()?;
        let Some(head) = head_of(&tx, session, agent)? else {
            return Ok(None);
        };
        let mut out = Outputs {
            head,
            items: Vec::new(),
            through: head.seq,
            more: false,
        };
        let mut found = tx.prepare_cached(
            "SELECT id, kind, body, source FROM items
              WHERE chat = ?1 AND id > ?2
                AND kind IN ('tool_use', 'tool_result', 'command_output')
              ORDER BY id",
        )?;
        // The last one before it: some providers count their calls anew.
        let mut call = tx.prepare_cached(
            "SELECT body FROM items WHERE chat = ?1 AND source = ?2 AND id < ?3
              ORDER BY id DESC LIMIT 1",
        )?;
        let mut rows = found.query(params![head.chat, number(through)])?;
        let mut size = 0;
        while let Some(row) = rows.next()? {
            if size >= bytes {
                out.more = true;
                out.through = out.items.last().map_or(through, |last: &Output| last.id);
                break;
            }
            let id: i64 = row.get(0)?;
            let (kind, body): (String, String) = (row.get(1)?, row.get(2)?);
            let source: Option<String> = row.get(3)?;
            let of = source.as_deref().and_then(|it| it.strip_prefix("r:"));
            let call = match of {
                Some(of) => call
                    .query_row(params![head.chat, format!("t:{of}"), id], |r| r.get(0))
                    .optional()?,
                None => None,
            };
            size += body.len() + call.as_ref().map_or(0, String::len) + 64;
            out.items.push(Output {
                id: id as u64,
                kind,
                body,
                call,
            });
        }
        Ok(Some(out))
    }

    /// How long the file is, in bytes.
    pub fn size(&self) -> Result<u64> {
        let path = self.0.path().context("the chats have no file")?;
        Ok(std::fs::metadata(path)?.len())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .prepare_cached("SELECT value FROM retention WHERE key = ?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    }
}

impl Writer<'_> {
    /// Put `bodies` in the place of those items of the chat `key`, which
    /// was looked at up to `through`. `false`: it is not as it was at `head`
    /// any more, and nothing was done.
    pub fn trim(
        &mut self,
        key: &str,
        head: Head,
        bodies: &[(u64, String)],
        through: u64,
    ) -> Result<bool> {
        let (session, agent) = owner(key);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if head_of(&tx, session, agent)?.map(|now| now.state()) != Some(head.state()) {
            return Ok(false);
        }
        for (id, body) in bodies {
            tx.prepare_cached("UPDATE items SET body = ?3 WHERE chat = ?1 AND id = ?2")?
                .execute(params![head.chat, number(*id), body])?;
        }
        tx.prepare_cached("INSERT OR REPLACE INTO trimmed (chat, through) VALUES (?1, ?2)")?
            .execute(params![head.chat, number(through)])?;
        if !bodies.is_empty() {
            tx.prepare_cached("UPDATE chats SET revision = revision + 1 WHERE rowid = ?1")?
                .execute([head.chat])?;
        }
        let now = head_of(&tx, session, agent)?;
        tx.commit()?;
        if !bodies.is_empty() {
            self.know(key, now);
            self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        }
        Ok(true)
    }

    /// Delete about `bytes` of the chats of `session`, which nobody finds any
    /// more. Whether there is much more of them than that.
    pub fn delete_part(&mut self, session: &str, bytes: usize) -> Result<bool> {
        let chats: Vec<i64> = {
            let mut found =
                (self.conn).prepare_cached("SELECT rowid FROM chats WHERE session_id = ?1")?;
            let chats = found.query_map([session], |r| r.get(0))?;
            chats.collect::<rusqlite::Result<_>>()?
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut size = 0;
        for chat in chats {
            if size < bytes {
                size += delete_items(&tx, chat, bytes - size)?;
            }
        }
        tx.commit()?;
        if size > 0 {
            self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        }
        Ok(size >= bytes)
    }

    pub fn set_setting(&mut self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(value) => self
                .conn
                .prepare_cached("INSERT OR REPLACE INTO retention (key, value) VALUES (?1, ?2)")?
                .execute([key, value])?,
            None => self
                .conn
                .prepare_cached("DELETE FROM retention WHERE key = ?1")?
                .execute([key])?,
        };
        Ok(())
    }

    /// Give up to `pages` free pages back to the disk. How many bytes that were;
    /// 0 when there are too few to be worth it. The file is shorter once
    /// [`Self::empty_log`] did its work.
    pub fn give_back(&mut self, pages: i64) -> Result<u64> {
        let free = pragma(&self.conn, "freelist_count")?;
        if free <= SPARE_PAGES || pragma(&self.conn, "auto_vacuum")? != 2 {
            return Ok(0);
        }
        // It frees a page a step.
        let pages = pages.min(free - SPARE_PAGES);
        (self.conn).pragma(None, "incremental_vacuum", pages, |_| Ok(()))?;
        self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        let freed = free - pragma(&self.conn, "freelist_count")?;
        Ok((freed * pragma(&self.conn, "page_size")?).max(0) as u64)
    }
}
