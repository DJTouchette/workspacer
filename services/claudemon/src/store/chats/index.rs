//! The index that finds what was said, in `chats.db` beside the chats.
//!
//! For each chat, `search_index` holds which messages have which three
//! characters in a row, so any piece of a word finds its messages, in every
//! script. A search takes the messages that have all pieces of its words and
//! looks at their text ([`Reader::item`]): the index only says where to look.
//!
//! A chat is indexed in parts of about [`PART_BYTES`]. A part is written once
//! and never added to: what was said after the last one is read as it is, until
//! it is enough for a part or the chat has been quiet for a while. So a reply
//! that streams costs the index nothing, and is found at once.
//!
//! What keeps it right, whoever writes the chats:
//!
//! - Triggers in the file: an item that is deleted or changed takes the part it
//!   is in along, in the same transaction, and a chat all of its parts. An
//!   engine that knows nothing of the index runs them too. What went that way is
//!   indexed again, from `search_chats.upto` on.
//! - `search_chats.seq` is the chat's `seq` when the index last had all of it.
//!   If they differ, somebody added to the chat.
//! - A part's rows lie together in the file, so a delete takes them out quickly,
//!   and `secure_delete` blanks them. That is why this is not SQLite's own
//!   FTS5 (3.46.0) with three-character tokens. With its `secure-delete` a
//!   delete is slow and ends in a "malformed" index. A contentless table with
//!   `detail=none` works, but keeps deleted words in the file until it merges,
//!   an older engine would not delete from it, and it cannot look for two
//!   characters.
//!
//! SQLite cannot drop a table with a damaged page. Such an index is given up
//! under another name ([`OLD`]) and a new one made beside it; until that is
//! whole, the chats are read instead. Then the file is written anew without the
//! old one ([`Writer::drop_old_indexes`]), as it may have words of chats that
//! are deleted since.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::Ordering;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use workspacer_kernel::search_text::{fold, stands_alone, Words};

use super::aging::UNFINISHED;
use super::{number, owner, ChatDb, Writer};

/// Counted up when [`fold`], [`pieces`] or what somebody said (`said`) changes:
/// a chat indexed by another version is indexed anew.
const FORMAT: i64 = 5;
/// How much of what was said one part holds, about.
pub const PART_BYTES: usize = 128 * 1024;
/// This many messages are a part, however short they are: a search reads the
/// ones that are in none, of every chat somebody works in.
const PART_MESSAGES: usize = 64;
/// Pieces of a query that are looked up. More of a long one say nothing new.
const MAX_PIECES: usize = 32;

/// The kinds of item that somebody said, and those that link to something by
/// its name, as they are stored.
macro_rules! said {
    () => {
        "('user_message', 'assistant_text', 'assistant_questions', 'slash_command', 'decision',
          'board', 'pull_request', 'ticket', 'agent')"
    };
}

const TABLES_SQL: &str = "
CREATE TABLE search_chats (
    chat   INTEGER PRIMARY KEY,
    format INTEGER NOT NULL,
    -- Everything said before the item of this id is in search_index.
    upto   INTEGER NOT NULL,
    -- chats.seq when there was nothing else; -1: look again.
    seq    INTEGER NOT NULL
);
CREATE TABLE search_parts (
    chat  INTEGER NOT NULL,
    -- It holds the messages from this id up to the next part's.
    first INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (chat, first)
) WITHOUT ROWID;
CREATE TABLE search_index (
    chat  INTEGER NOT NULL,
    first INTEGER NOT NULL,
    -- Two characters next to each other, and every third one after them with
    -- the messages that say it (`store/chats/index.rs`).
    pair  INTEGER NOT NULL,
    items BLOB NOT NULL,
    PRIMARY KEY (chat, first, pair)
) WITHOUT ROWID;";

const TRIGGERS: &str = concat!(
    "
CREATE TRIGGER search_item_deleted AFTER DELETE ON items
WHEN old.kind IN ",
    said!(),
    " AND old.id < (SELECT upto FROM search_chats WHERE chat = old.chat)
BEGIN
    UPDATE search_chats SET seq = -1, upto = COALESCE(
        (SELECT MAX(first) FROM search_parts WHERE chat = old.chat AND first <= old.id), 0)
     WHERE chat = old.chat;
    DELETE FROM search_index WHERE chat = old.chat
       AND first >= (SELECT upto FROM search_chats WHERE chat = old.chat);
    DELETE FROM search_parts WHERE chat = old.chat
       AND first >= (SELECT upto FROM search_chats WHERE chat = old.chat);
END;
CREATE TRIGGER search_item_changed AFTER UPDATE OF kind, body ON items
WHEN old.id < (SELECT upto FROM search_chats WHERE chat = old.chat)
 AND (old.kind IN ",
    said!(),
    " OR new.kind IN ",
    said!(),
    ") AND (old.body IS NOT new.body OR old.kind IS NOT new.kind)
BEGIN
    UPDATE search_chats SET seq = -1, upto = COALESCE(
        (SELECT MAX(first) FROM search_parts WHERE chat = old.chat AND first <= old.id), 0)
     WHERE chat = old.chat;
    DELETE FROM search_index WHERE chat = old.chat
       AND first >= (SELECT upto FROM search_chats WHERE chat = old.chat);
    DELETE FROM search_parts WHERE chat = old.chat
       AND first >= (SELECT upto FROM search_chats WHERE chat = old.chat);
END;
CREATE TRIGGER search_chat_deleted AFTER DELETE ON chats
BEGIN
    DELETE FROM search_index WHERE chat = old.rowid;
    DELETE FROM search_parts WHERE chat = old.rowid;
    DELETE FROM search_chats WHERE chat = old.rowid;
END;"
);

const DROP_TRIGGERS: &str = "
DROP TRIGGER IF EXISTS search_item_deleted;
DROP TRIGGER IF EXISTS search_item_changed;
DROP TRIGGER IF EXISTS search_chat_deleted;";
const TABLES: [&str; 3] = ["search_index", "search_parts", "search_chats"];
/// Tables and triggers of a whole index.
const NAMES: &str = "('search_index', 'search_parts', 'search_chats',
    'search_item_deleted', 'search_item_changed', 'search_chat_deleted')";

/// An index that is no longer one: damaged so that SQLite cannot drop it, it
/// only got other names (`search_index_old_1`).
const OLD: &str = "_old_";
/// There is such a table while the file still has pages of an old index that are
/// in no table any more.
const REBUILD: &str = "search_rebuild";

/// The damage is in the index, not in the chats. Beside it is SQLite's error.
#[derive(Debug)]
struct IndexDamaged;

impl std::fmt::Display for IndexDamaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the search index is damaged")
    }
}

/// A chat is deleted, but an old index that is damaged still has pieces of what
/// was said in it, until there is a whole new one. Beside it is SQLite's error.
#[derive(Debug)]
pub struct PiecesLeft;

impl std::fmt::Display for PiecesLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pieces of it are in a damaged part of the search index")
    }
}

/// Whether `err` says that the index is damaged, wherever the chats are.
pub fn is_index_damage(err: &anyhow::Error) -> bool {
    err.is::<IndexDamaged>()
}

/// Of a read or a write that only touches the index, and what [`super::heads`]
/// could read when the file was opened.
fn of_index<T, E: Into<anyhow::Error>>(result: Result<T, E>) -> Result<T> {
    result.map_err(|err| {
        let err = err.into();
        if super::is_damage(&err) {
            err.context(IndexDamaged)
        } else {
            err
        }
    })
}

/// Have a whole index. One that lacks a table or a trigger misses matches
/// without a word: it is made anew.
pub(super) fn open(conn: &Connection) -> Result<()> {
    let there: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM sqlite_master WHERE name IN {NAMES}"),
        [],
        |r| r.get(0),
    )?;
    // Emptied by somebody else: it would find nothing and not say so.
    let is_hollow = there == 6
        && conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM search_parts) AND NOT EXISTS (SELECT 1 FROM search_index)",
            [],
            |r| r.get(0),
        )?;
    if there == 6 && !is_hollow {
        return renew_triggers(conn);
    }
    make_anew(conn)
}

/// Have the triggers of this version: those an earlier one made do not know
/// every kind that is indexed now.
fn renew_triggers(conn: &Connection) -> Result<()> {
    let is_of_now: bool = conn.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master WHERE type = 'trigger'
            AND name IN ('search_item_deleted', 'search_item_changed') AND instr(sql, ?1) > 0",
        [said!()],
        |r| r.get(0),
    )?;
    if is_of_now {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(DROP_TRIGGERS)?;
    tx.execute_batch(TRIGGERS)?;
    Ok(tx.commit()?)
}

/// A new, empty index. What there is of the one before gets other names, which
/// does not touch what is damaged in it ([`Writer::drop_old_indexes`]).
fn make_anew(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(DROP_TRIGGERS)?;
    let mut names = tx.prepare("SELECT 1 FROM sqlite_master WHERE name = ?1")?;
    for table in TABLES {
        if !names.exists([table])? {
            continue;
        }
        let mut n = 1;
        while names.exists([format!("{table}{OLD}{n}")])? {
            n += 1;
        }
        tx.execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}{OLD}{n}"))?;
    }
    drop(names);
    tx.execute_batch(TABLES_SQL)?;
    tx.execute_batch(TRIGGERS)?;
    Ok(tx.commit()?)
}

/// The tables of old indexes, or only those `of` one kind.
fn old_tables(conn: &Connection, of: &str) -> rusqlite::Result<Vec<String>> {
    let mut found = conn.prepare_cached(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name GLOB ?1 ORDER BY name",
    )?;
    let names = found.query_map([format!("{of}{OLD}[0-9]*")], |r| r.get(0))?;
    names.collect()
}

/// Take what was said in `chat` out of the old indexes. An error of damage says
/// that some of it is left. Not within a transaction: SQLite cannot commit one
/// in which it found damage while it wrote.
pub(super) fn clear_old(conn: &Connection, chat: i64) -> Result<()> {
    debug_assert!(conn.is_autocommit());
    let mut all = Ok(());
    for table in old_tables(conn, "search_index")? {
        let cleared = conn.execute(&format!("DELETE FROM {table} WHERE chat = ?1"), [chat]);
        all = all.and(cleared.map(drop).map_err(Into::into));
    }
    all
}

/// What a stored item says, for [`Reader`] and [`Reader::next_part`]: `None`
/// when that is nothing to search.
pub type Said = fn(kind: &str, body: &str) -> Option<String>;

// ── Pieces ───────────────────────────────────────────────────────────────

fn pair(a: char, b: char) -> i64 {
    // Most text is ASCII, and a small number takes less room.
    if a.is_ascii() && b.is_ascii() {
        (a as i64) << 7 | b as i64
    } else {
        1 << 42 | (a as i64) << 21 | b as i64
    }
}

/// Every two characters of `folded` next to each other within a word, and the
/// one after them, `'\0'` at the end of the word. A last one that can be all
/// that is looked for has `'\0'` beside it, so that each such character is the
/// first of some pair.
fn pieces(folded: &str, mut each: impl FnMut(i64, char)) {
    let chars = folded.chars().map(|c| if c == ' ' { '\0' } else { c });
    let (mut a, mut b) = ('\0', '\0');
    for c in chars.chain(['\0'; 2]) {
        if a != '\0' && b != '\0' {
            each(pair(a, b), c);
        } else if stands_alone(a) {
            each(pair(a, '\0'), '\0');
        }
        (a, b) = (b, c);
    }
}

/// The pieces every message with all of some words has: pairs from one to
/// another, and what comes after them, if that is known.
#[derive(Debug, Clone)]
pub struct Pieces(Vec<(i64, i64, Option<char>)>);

impl Pieces {
    pub fn of(words: &Words) -> Self {
        let mut all = Vec::new();
        for word in words.iter().flat_map(|word| word.split(' ')) {
            let mut chars = word.chars();
            match (chars.next(), chars.next(), chars.next()) {
                (Some(a), None, _) if stands_alone(a) => {
                    all.push((pair(a, '\0'), pair(a, char::MAX), None));
                }
                (Some(a), Some(b), None) => all.push((pair(a, b), pair(a, b), None)),
                _ => pieces(word, |pair, third| {
                    // The end of what was typed is not the end of the word.
                    if third != '\0' {
                        all.push((pair, pair, Some(third)));
                    }
                }),
            }
        }
        all.sort_unstable();
        all.dedup();
        if all.len() > MAX_PIECES {
            let every = all.len().div_ceil(MAX_PIECES);
            all = all.into_iter().step_by(every).collect();
        }
        Self(all)
    }
}

fn put(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn take(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The rows of a part: for each pair, its thirds in order, each as the
/// difference to the one before, the length of its list and the list: the
/// messages by the difference to the one before, the first to the part's.
fn rows_of(first: u64, messages: &[(u64, String)]) -> Vec<(i64, Vec<u8>)> {
    let mut found: Vec<(i64, u32, u32)> = Vec::new();
    for (ix, (_, text)) in messages.iter().enumerate() {
        pieces(&fold(text), |pair, third| {
            found.push((pair, third as u32, ix as u32));
        });
    }
    found.sort_unstable();
    found.dedup();
    let (mut rows, mut list) = (Vec::new(), Vec::new());
    for of_pair in found.chunk_by(|a, b| a.0 == b.0) {
        let (mut items, mut before) = (Vec::new(), 0);
        for of_third in of_pair.chunk_by(|a, b| a.1 == b.1) {
            let third = of_third[0].1;
            put(&mut items, u64::from(third - before));
            before = third;
            list.clear();
            let mut last = first;
            for (_, _, ix) in of_third {
                let id = messages[*ix as usize].0;
                put(&mut list, id - last);
                last = id;
            }
            put(&mut items, list.len() as u64);
            items.extend_from_slice(&list);
        }
        rows.push((of_pair[0].0, items));
    }
    rows
}

/// Add the messages of a row that have `third`, or any, to `found`; `None` for a
/// damaged row.
fn messages_of(
    first: u64,
    mut items: &[u8],
    third: Option<char>,
    found: &mut Vec<u64>,
) -> Option<()> {
    let mut at = 0;
    while !items.is_empty() {
        at += take(&mut items)?;
        let length = usize::try_from(take(&mut items)?).ok()?;
        let mut list = items.get(..length)?;
        items = &items[length..];
        if third.is_some_and(|third| at != u64::from(third as u32)) {
            continue;
        }
        let mut id = first;
        while !list.is_empty() {
            id = id.checked_add(take(&mut list)?)?;
            found.push(id);
        }
    }
    Some(())
}

// ── Reading ──────────────────────────────────────────────────────────────

/// A connection of its own to search and index with, so that neither waits for
/// somebody who reads or writes a chat, or the other way round.
pub struct Reader {
    conn: Connection,
}

/// A chat as a search sees it.
#[derive(Debug, Clone)]
pub struct Searched {
    pub chat: i64,
    pub session_id: String,
    pub agent_id: String,
    pub updated_at: i64,
    /// What was said from this id on is not in the index...
    pub upto: u64,
    /// ...and there may be something.
    pub behind: bool,
}

/// A stored item that somebody said.
#[derive(Debug, Clone)]
pub struct SaidItem {
    pub id: u64,
    pub seq: u64,
    pub kind: String,
    pub at: Option<String>,
    pub body: String,
}

fn said_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<SaidItem> {
    Ok(SaidItem {
        id: r.get::<_, i64>(0)? as u64,
        seq: r.get::<_, i64>(1)? as u64,
        kind: r.get(2)?,
        at: r.get(3)?,
        body: r.get(4)?,
    })
}

/// What was said in `chat` between two ids, the oldest first, until `each` says
/// that it is enough.
fn said_between(
    conn: &Connection,
    chat: i64,
    ids: Range<u64>,
    mut each: impl FnMut(SaidItem) -> bool,
) -> Result<()> {
    let mut found = conn.prepare_cached(concat!(
        "SELECT id, seq, kind, at, body FROM items
          WHERE chat = ?1 AND id >= ?2 AND id < ?3 AND kind IN ",
        said!(),
        " ORDER BY id"
    ))?;
    let mut rows = found.query(params![chat, number(ids.start), number(ids.end)])?;
    while let Some(row) = rows.next()? {
        if !each(said_item(row)?) {
            break;
        }
    }
    Ok(())
}

/// One part to write, and what the chat was like when it was read.
pub struct Part {
    chat: i64,
    created_at: i64,
    revision: i64,
    /// `search_chats` had this; `None`: nothing, or of another format.
    was: Option<(i64, i64)>,
    first: u64,
    /// Everything said before this id is in it or in a part before.
    end: u64,
    bytes: usize,
    rows: Vec<(i64, Vec<u8>)>,
    /// The chat's `seq`, when nothing was said after `end`.
    whole: Option<i64>,
}

impl Reader {
    /// Everything `look` reads is of one moment.
    pub fn at_once<T>(&mut self, look: impl FnOnce(&Snapshot<'_>) -> Result<T>) -> Result<T> {
        look(&Snapshot(self.conn.transaction()?))
    }

    /// The chats that have something to index, the ones used last first, with
    /// their keys and when something was last said in them (Unix ms).
    pub fn behind(&self) -> Result<Vec<(i64, String, i64)>> {
        of_index(self.behind_now())
    }

    fn behind_now(&self) -> rusqlite::Result<Vec<(i64, String, i64)>> {
        let mut found = self.conn.prepare_cached(
            "SELECT c.rowid, c.session_id, c.agent_id, c.updated_at
               FROM chats c LEFT JOIN search_chats s ON s.chat = c.rowid
              WHERE (s.seq IS NOT c.seq OR s.format IS NOT ?1)
                AND c.agent_id NOT LIKE ?2 || '%'
              ORDER BY c.updated_at DESC",
        )?;
        let chats = found.query_map(params![FORMAT, UNFINISHED], |r| {
            let (session, agent): (String, String) = (r.get(1)?, r.get(2)?);
            let key = match agent.as_str() {
                "" => session,
                agent => super::child_chat(&session, agent),
            };
            Ok((r.get(0)?, key, r.get(3)?))
        })?;
        chats.collect()
    }

    /// What of `chat` to index next. `None`: nothing, or, unless it is `quiet`,
    /// too little for a part.
    pub fn next_part(&mut self, chat: i64, quiet: bool, said: Said) -> Result<Option<Part>> {
        let tx = self.conn.transaction()?;
        let state = tx
            .prepare_cached(
                "SELECT c.seq, c.revision, s.upto, s.seq, s.format, c.created_at
                   FROM chats c LEFT JOIN search_chats s ON s.chat = c.rowid
                  WHERE c.rowid = ?1",
            )?
            .query_row([chat], |r| {
                let format: Option<i64> = r.get(4)?;
                let was = match format {
                    Some(FORMAT) => Some((r.get(2)?, r.get(3)?)),
                    _ => None,
                };
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get(5)?, was))
            })
            .optional();
        let Some((seq, revision, created_at, was)) = of_index(state)? else {
            return Ok(None);
        };
        let upto = was.map_or(0, |(upto, _)| upto as u64);
        let (mut messages, mut bytes) = (Vec::new(), 0);
        let (mut end, mut whole, mut read) = (upto, true, 0);
        said_between(&tx, chat, upto..u64::MAX, |item| {
            if bytes >= PART_BYTES {
                whole = false;
                return false;
            }
            end = item.id + 1;
            read += 1;
            if let Some(text) = said(&item.kind, &item.body) {
                bytes += text.len();
                messages.push((item.id, text));
            }
            true
        })?;
        if whole && !quiet && read < PART_MESSAGES {
            return Ok(None);
        }
        let mut first = upto;
        // Small parts make a search slow: this one takes the last along.
        let last = tx
            .prepare_cached(
                "SELECT first, bytes FROM search_parts WHERE chat = ?1 ORDER BY first DESC LIMIT 1",
            )?
            .query_row([chat], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as usize))
            })
            .optional();
        if let Some((from, held)) = of_index(last)? {
            if was.is_some() && !messages.is_empty() && held + bytes <= PART_BYTES {
                let mut both = Vec::new();
                said_between(&tx, chat, from..upto, |item| {
                    both.extend(said(&item.kind, &item.body).map(|text| (item.id, text)));
                    true
                })?;
                both.append(&mut messages);
                (first, messages, bytes) = (from, both, held + bytes);
            }
        }
        drop(tx);
        Ok(Some(Part {
            chat,
            created_at,
            revision,
            was,
            first,
            end,
            bytes,
            rows: rows_of(first, &messages),
            whole: whole.then_some(seq),
        }))
    }
}

#[cfg(test)]
impl Reader {
    /// The ids the index has of messages that are not there any more.
    pub fn of_nothing(&self) -> Vec<u64> {
        let now = self.conn.unchecked_transaction().unwrap();
        let sql = "SELECT chat, first, items FROM search_index";
        let mut rows = now.prepare(sql).unwrap();
        let mut rows = rows.query([]).unwrap();
        let mut indexed = std::collections::HashSet::new();
        while let Some(row) = rows.next().unwrap() {
            let (chat, first): (i64, i64) = (row.get(0).unwrap(), row.get(1).unwrap());
            let (items, mut ids): (Vec<u8>, _) = (row.get(2).unwrap(), Vec::new());
            messages_of(first as u64, &items, None, &mut ids).unwrap();
            indexed.extend(ids.into_iter().map(|id| (chat, id)));
        }
        let mut there = now
            .prepare("SELECT 1 FROM items WHERE chat = ?1 AND id = ?2")
            .unwrap();
        indexed.retain(|(chat, id)| !there.exists(params![chat, number(*id)]).unwrap());
        indexed.into_iter().map(|(_, id)| id).collect()
    }
}

/// As SQLite says it ([`super::is_damage`]).
fn damaged() -> rusqlite::Error {
    let why = "a row of the search index does not end where it should";
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Blob, why.into())
}

/// The chats and the index at one moment.
pub struct Snapshot<'a>(Transaction<'a>);

impl Snapshot<'_> {
    /// A time (Unix ms) after everything that is in the snapshot.
    pub fn now(&self) -> Result<i64> {
        // The first read is what takes it.
        self.0
            .query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(super::now_ms())
    }

    /// Every chat after `(updated_at, chat)`, the ones used last first, until
    /// `each` says that it is enough.
    pub fn chats(
        &self,
        after: (i64, i64),
        mut each: impl FnMut(Searched) -> Result<bool>,
    ) -> Result<()> {
        let mut found = self.0.prepare_cached(
            "SELECT c.rowid, c.session_id, c.agent_id, c.updated_at, s.upto, s.seq IS NOT c.seq
               FROM chats c
               LEFT JOIN search_chats s ON s.chat = c.rowid AND s.format = ?3
              WHERE (c.updated_at, c.rowid) < (?1, ?2) AND c.agent_id NOT LIKE ?4 || '%'
              ORDER BY c.updated_at DESC, c.rowid DESC",
        )?;
        let chats = found.query_map(params![after.0, after.1, FORMAT, UNFINISHED], |r| {
            Ok(Searched {
                chat: r.get(0)?,
                session_id: r.get(1)?,
                agent_id: r.get(2)?,
                updated_at: r.get(3)?,
                upto: r.get::<_, Option<i64>>(4)?.unwrap_or(0) as u64,
                behind: r.get(5)?,
            })
        })?;
        for chat in chats {
            if !each(of_index(chat)?)? {
                break;
            }
        }
        Ok(())
    }

    /// Where the parts of `chat` begin, the newest first.
    pub fn parts(&self, chat: &Searched) -> Result<Vec<u64>> {
        if chat.upto == 0 {
            return Ok(Vec::new());
        }
        let mut found = self
            .0
            .prepare_cached("SELECT first FROM search_parts WHERE chat = ?1 ORDER BY first DESC")?;
        let parts = found.query_map([chat.chat], |r| Ok(r.get::<_, i64>(0)? as u64))?;
        of_index(parts.collect::<rusqlite::Result<_>>())
    }

    /// The messages of the part from `first` up to `end` that have all of
    /// `pieces`, the newest first. The piece that is missing most often moves
    /// to the front, to be asked for first in the next part.
    pub fn having(
        &self,
        chat: &Searched,
        (first, end): (u64, u64),
        pieces: &mut Pieces,
    ) -> Result<Vec<u64>> {
        if pieces.0.is_empty() {
            let mut found = self.0.prepare_cached(concat!(
                "SELECT id FROM items WHERE chat = ?1 AND id >= ?2 AND id < ?3 AND kind IN ",
                said!(),
                " ORDER BY id DESC"
            ))?;
            let ids = found.query_map(params![chat.chat, number(first), number(end)], |r| {
                Ok(r.get::<_, i64>(0)? as u64)
            })?;
            return Ok(ids.collect::<rusqlite::Result<_>>()?);
        }
        let mut read = self.0.prepare_cached(
            "SELECT items FROM search_index
              WHERE chat = ?1 AND first = ?2 AND pair BETWEEN ?3 AND ?4",
        )?;
        let mut rows: HashMap<i64, Vec<Vec<u8>>> = HashMap::new();
        let mut all: Option<Vec<u64>> = None;
        for ix in 0..pieces.0.len() {
            let (pair, last, third) = pieces.0[ix];
            if let std::collections::hash_map::Entry::Vacant(place) = rows.entry(pair) {
                let items = read
                    .query_map(params![chat.chat, number(first), pair, last], |r| r.get(0))
                    .and_then(Iterator::collect);
                place.insert(of_index(items)?);
            }
            let mut found = Vec::new();
            for items in &rows[&pair] {
                let read = messages_of(first, items, third, &mut found);
                of_index(read.ok_or_else(damaged))?;
            }
            if third.is_none() {
                found.sort_unstable();
                found.dedup();
            }
            let both = match all {
                None => found,
                Some(mut all) => {
                    all.retain(|id| found.binary_search(id).is_ok());
                    all
                }
            };
            if both.is_empty() {
                if ix > 0 {
                    pieces.0.swap(ix, ix / 2);
                }
                return Ok(both);
            }
            all = Some(both);
        }
        let mut all = all.unwrap_or_default();
        all.reverse();
        Ok(all)
    }

    /// The newest `limit` of what was said in `chat` since it was indexed.
    pub fn after_index(&self, chat: &Searched, limit: usize) -> Result<Vec<SaidItem>> {
        let mut found = self.0.prepare_cached(concat!(
            "SELECT id, seq, kind, at, body FROM items
              WHERE chat = ?1 AND id >= ?2 AND kind IN ",
            said!(),
            " ORDER BY id DESC LIMIT ?3"
        ))?;
        let items = found.query_map(
            params![chat.chat, number(chat.upto), number(limit as u64)],
            said_item,
        )?;
        Ok(items.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether nothing was asked in `chat` before the item `id`.
    pub fn is_first(&self, chat: i64, id: u64) -> Result<bool> {
        let mut earlier = self.0.prepare_cached(
            "SELECT 1 FROM items WHERE chat = ?1 AND id < ?2 AND kind = 'user_message'",
        )?;
        Ok(!earlier.exists(params![chat, number(id)])?)
    }

    pub fn item(&self, chat: &Searched, id: u64) -> Result<Option<SaidItem>> {
        Ok(self
            .0
            .prepare_cached(concat!(
                "SELECT id, seq, kind, at, body FROM items
                  WHERE chat = ?1 AND id = ?2 AND kind IN ",
                said!()
            ))?
            .query_row(params![chat.chat, number(id)], said_item)
            .optional()?)
    }
}

/// Empty tables that a connection finds in the place of the index.
const NO_INDEX: &str = "
CREATE TEMP TABLE search_chats (chat INTEGER, format INTEGER, upto INTEGER, seq INTEGER);
CREATE TEMP TABLE search_parts (chat INTEGER, first INTEGER, bytes INTEGER);
CREATE TEMP TABLE search_index (chat INTEGER, first INTEGER, pair INTEGER, items BLOB);";

impl ChatDb {
    /// A connection to search or index with.
    pub fn reader(&self) -> Result<Reader> {
        Ok(Reader {
            conn: super::connect(&self.path)?,
        })
    }

    /// One that searches as if nothing were indexed yet.
    pub fn reader_without_index(&self) -> Result<Reader> {
        let reader = self.reader()?;
        reader.conn.execute_batch(NO_INDEX)?;
        Ok(reader)
    }

    /// There is an index, or could be none made.
    pub fn has_index(&self) -> bool {
        self.has_index.load(Ordering::Relaxed)
    }

    /// Whether no reader finds the chat `key`.
    pub fn is_hidden_chat(&self, key: &str) -> bool {
        let session = owner(key).0;
        self.is_hidden(session) || self.is_left_alone(session)
    }

    /// The chats that were given something said earlier at or after `since`
    /// (Unix ms), and the first item that came by that.
    pub fn brought_up_since(&self, since: i64) -> HashMap<i64, u64> {
        let first = |times: &[(i64, u64)]| {
            let later = times.iter().filter(|(at, _)| *at >= since);
            later.map(|(_, first)| *first).min()
        };
        let chats = self.brought_up.iter();
        chats
            .filter_map(|chat| Some((*chat.key(), first(chat.value())?)))
            .collect()
    }

    /// The items of `chat` from `first` on were said earlier and came `now`.
    pub(super) fn note_brought_up(&self, chat: i64, now: i64, first: u64) {
        let mut times = self.brought_up.entry(chat).or_default();
        // Nobody pages through a search for longer.
        times.retain(|(at, _)| *at > now - 24 * 60 * 60 * 1000);
        times.push((now, first));
    }
}

impl Writer<'_> {
    /// Put `part` in the index. `false` when the chat was written to since it
    /// was read: read it again.
    pub fn index(&mut self, part: &Part) -> Result<bool> {
        of_index(self.index_part(part))
    }

    fn index_part(&mut self, part: &Part) -> Result<bool> {
        if part.was.is_none() {
            // Nobody asks an old index: what is damaged there stays.
            match clear_old(&self.conn, part.chat) {
                Err(err) if !super::is_damage(&err) => return Err(err),
                _ => {}
            }
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = tx
            .prepare_cached(
                "SELECT c.revision, s.upto, s.seq, s.format, c.created_at
                   FROM chats c LEFT JOIN search_chats s ON s.chat = c.rowid
                  WHERE c.rowid = ?1",
            )?
            .query_row([part.chat], |r| {
                let was = match r.get::<_, Option<i64>>(3)? {
                    Some(FORMAT) => Some((r.get(1)?, r.get(2)?)),
                    _ => None,
                };
                Ok((r.get::<_, i64>(4)?, r.get::<_, i64>(0)?, was))
            })
            .optional()?;
        // The row of a deleted chat may have gone to another one.
        if now != Some((part.created_at, part.revision, part.was)) {
            return Ok(false);
        }
        if !part.rows.is_empty() || part.was.is_none() {
            for table in ["search_index", "search_parts"] {
                tx.prepare_cached(&format!(
                    "DELETE FROM {table} WHERE chat = ?1 AND first >= ?2"
                ))?
                .execute(params![part.chat, number(part.first)])?;
            }
        }
        if !part.rows.is_empty() {
            tx.prepare_cached("INSERT INTO search_parts (chat, first, bytes) VALUES (?1, ?2, ?3)")?
                .execute(params![
                    part.chat,
                    number(part.first),
                    number(part.bytes as u64)
                ])?;
            let mut put = tx.prepare_cached(
                "INSERT INTO search_index (chat, first, pair, items) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (pair, items) in &part.rows {
                put.execute(params![part.chat, number(part.first), pair, items])?;
            }
        }
        tx.prepare_cached(
            "INSERT OR REPLACE INTO search_chats (chat, format, upto, seq) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            part.chat,
            FORMAT,
            number(part.end),
            part.whole.unwrap_or(-1)
        ])?;
        tx.commit()?;
        Ok(true)
    }

    /// Whether the index is what is damaged, when something in the file is.
    /// Reads all of it.
    pub fn index_is_damaged(&self) -> bool {
        TABLES.iter().any(|table| {
            let check = format!("PRAGMA quick_check('{table}')");
            let said = self.conn.query_row(&check, [], |r| r.get::<_, String>(0));
            !matches!(said.as_deref(), Ok("ok"))
        })
    }

    /// Make a new index: there is none, or it is damaged. That one gets other
    /// names and is emptied chat by chat in [`Self::index`]. After an error
    /// there is none, and the chats can be written.
    pub fn renew_index(&mut self) -> Result<()> {
        let made = make_anew(&self.conn);
        if made.is_err() {
            self.conn.execute_batch(DROP_TRIGGERS)?;
        }
        self.db.has_index.store(made.is_ok(), Ordering::Relaxed);
        made
    }

    /// Delete what is left of old indexes. Whether the file was written anew
    /// for one that is damaged: [`Self::empty_log`] has how it was.
    pub fn drop_old_indexes(&mut self) -> Result<bool> {
        let mut damaged = Vec::new();
        for table in old_tables(&self.conn, "search_*")? {
            let dropped = self.conn.execute_batch(&format!("DROP TABLE {table}"));
            match dropped.map_err(anyhow::Error::from) {
                Err(err) if super::is_damage(&err) => damaged.push(table),
                dropped => dropped?,
            }
        }
        let is_due: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = ?1)",
            [REBUILD],
            |r| r.get(0),
        )?;
        if damaged.is_empty() && !is_due {
            return Ok(false);
        }
        self.give_up(&damaged)?;
        self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        // While there is room: what is in the log may make the file longer, and
        // without that it cannot be emptied after a disk that got full.
        self.empty_log();
        self.db.log_holds_deleted.store(true, Ordering::Relaxed);
        // It reads every chat, and none of the pages that belong to nobody.
        self.db.rewriting.store(true, Ordering::Relaxed);
        let stops = self.db.stops.clone();
        let asks = move || stops.load(Ordering::Relaxed);
        self.conn.progress_handler(1000, Some(asks))?;
        let written = self.conn.execute_batch("VACUUM");
        self.conn.progress_handler(0, None::<fn() -> bool>)?;
        self.db.rewriting.store(false, Ordering::Relaxed);
        written?;
        self.conn.execute_batch(&format!("DROP TABLE {REBUILD}"))?;
        Ok(true)
    }

    /// Take `tables` off the file's list without a look at their pages, and
    /// note that the file is to be written anew without those.
    fn give_up(&mut self, tables: &[String]) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {REBUILD} (x)"))?;
        tx.pragma_update(None, "writable_schema", true)?;
        let listed = tables.iter().try_for_each(|table| {
            tx.execute("DELETE FROM sqlite_master WHERE tbl_name = ?1", [table])
                .map(drop)
        });
        tx.pragma_update(None, "writable_schema", false)?;
        listed?;
        tx.commit()?;
        // Forget what was read of them.
        Ok(self.conn.execute_batch("PRAGMA writable_schema = RESET")?)
    }
}
