//! Keeping the database file small: what a tool was given and printed is not
//! stored a second time, a session's hooks go a day after it ended, and the
//! space of deleted rows goes back to the disk.
//!
//! SQLite reuses the pages of deleted rows but never shrinks the file by
//! itself. A new database is created with `auto_vacuum = INCREMENTAL`, so its
//! free pages can be cut off a few at a time. An older one can only be
//! switched by one full `VACUUM`, which happens the first time it has space
//! worth giving back. Neither touches `user_version`, and an older engine
//! opens such a file as before.

use std::collections::{HashMap, VecDeque};

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serializer;
use serde_json::{Map, Value};

use super::{CachedStatements, Db};

/// The fields of a finished tool's hook that hold its whole input and output
/// (a file read or written, a command's stdout). Nothing reads them back: the
/// `PreToolUse` before it holds the input too, and a reattached terminal
/// agent's state (`Db::hooks_since_start`) comes from the other fields.
const TOOL_PAYLOAD: [&str; 2] = ["tool_response", "tool_input"];
/// [`TOOL_PAYLOAD`] of a call that failed is left out as well.
const TOOL_DONE: [&str; 2] = ["PostToolUse", "PostToolUseFailure"];

/// Rows looked at under one hold of the connection.
const STRIP_ROWS: i64 = 100;
/// Hook rows deleted or blanked under one hold of the connection.
const TRIM_ROWS: usize = 500;
/// Sessions looked at under one hold of the connection.
const TRIM_SESSIONS: usize = 50;
/// How long a session's hooks are kept once it has ended.
pub(crate) const HOOKS_KEPT_SECS: i64 = 24 * 60 * 60;
/// The write-ahead log is cut back to this after a checkpoint. Without it the
/// log keeps the size of the largest burst there ever was.
const LOG_BYTES: i64 = 8 * 1024 * 1024;
/// Free pages kept for the next rows (1 MB of 4 KB pages): fewer are not
/// worth moving pages for.
const SPARE_PAGES: i64 = 256;
/// Pages given back under one hold of the connection.
const RECLAIM_PAGES: i64 = 256;
/// With more free pages than this (64 MB) and fewer in use than
/// [`REBUILD_USED`], the file is rebuilt: at two pages moved for each one freed
/// that is minutes of small steps, or under a second at once.
const REBUILD_FREE: i64 = 16 * 1024;
/// 100 MB, which is what bounds how long a rebuild holds the connection.
const REBUILD_USED: i64 = 25 * 1024;
const INCREMENTAL: i64 = 2;
/// The SQLite of the first engine that leaves no deleted text behind.
const LEAVES_NOTHING: i32 = 3_055_000;
/// An empty table for as long as the file is to be rebuilt, whatever is free in
/// it.
const REBUILD: &str = "rebuild_due";
/// Has a row once an older SQLite deleted a session.
const OLDER_DELETED: &str = "older_deleted";
/// How long a statement waits for another process's lock.
const BUSY: std::time::Duration = std::time::Duration::from_secs(5);

/// A hook payload as it is stored: without a finished tool's input and output.
pub(super) fn stored_payload(
    event: &str,
    payload: &Map<String, Value>,
) -> serde_json::Result<String> {
    let done = TOOL_DONE.contains(&event);
    let mut json = Vec::new();
    serde_json::Serializer::new(&mut json).collect_map(
        payload
            .iter()
            .filter(|(key, _)| !(done && TOOL_PAYLOAD.contains(&key.as_str()))),
    )?;
    Ok(String::from_utf8(json).expect("serde_json writes UTF-8"))
}

/// Before anything else is written to a new database: later, only a full
/// `VACUUM` can change it.
pub(super) fn prepare(conn: &Connection) -> rusqlite::Result<()> {
    if pragma(conn, "page_count")? == 0 {
        conn.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
    }
    Ok(())
}

/// Whether an SQLite that could leave deleted text in the file at `path`,
/// `secure_delete` or not, wrote to it last, as far as its header says. Before
/// `conn` writes to it.
pub(super) fn is_of_older_sqlite(conn: &Connection, path: &std::path::Path) -> bool {
    use std::io::Read;
    // One that was killed has its header in the log.
    let _ = truncate_log(conn);
    let mut header = [0; 100];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    let by = header[96..].try_into().map(i32::from_be_bytes);
    read.is_ok() && by.is_ok_and(|by| by < LEAVES_NOTHING)
}

/// Have an older SQLite note that it deleted a session: it says so in the
/// header only when it happens to write the first page. Whether one did.
pub(super) fn older_deleted(conn: &Connection) -> rusqlite::Result<bool> {
    let minor = LEAVES_NOTHING / 1000 % 1000;
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {OLDER_DELETED} (x INTEGER PRIMARY KEY);
         CREATE TRIGGER IF NOT EXISTS older_deletes AFTER DELETE ON sessions
         WHEN CAST(substr(sqlite_version(), 3) AS REAL) < {minor}
         BEGIN INSERT OR IGNORE INTO {OLDER_DELETED} VALUES (1); END"
    ))?;
    conn.prepare(&format!("SELECT 1 FROM {OLDER_DELETED}"))?
        .exists([])
}

/// See [`Db::rebuild_mostly_free`].
pub(super) fn ask_for_rebuild(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {REBUILD} (x); DELETE FROM {OLDER_DELETED}"
    ))
}

/// Settings of every connection to the database.
pub(super) fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_size_limit", LOG_BYTES)?;
    // What is deleted is overwritten. On all the time, as a page that is only
    // rearranged leaves copies of its rows behind too.
    conn.pragma_update(None, "secure_delete", true)?;
    // One for each statement this module's callers run again and again.
    conn.set_prepared_statement_cache_capacity(64);
    Ok(())
}

fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, name, |r| r.get(0))
}

/// A row from before the `first_prompt` column has it only in its oldest
/// prompt, which is about to be emptied: History shows and searches it.
fn keep_first_prompt(tx: &Connection, id: &str) -> Result<()> {
    let missing = tx
        .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1 AND first_prompt IS NULL")?
        .exists([id])?;
    if !missing {
        return Ok(());
    }
    let mut stmt = tx.prepare_cached(
        "SELECT payload_json FROM events
          WHERE session_id = ?1 AND event_type = 'UserPromptSubmit' ORDER BY id LIMIT 20",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let payload: Value = serde_json::from_str(&row.get::<_, String>(0)?).unwrap_or_default();
        if let Some(prompt) = super::prompt_of(id, &payload["prompt"]) {
            tx.execute(
                "UPDATE sessions SET first_prompt = ?2 WHERE id = ?1",
                params![id, prompt],
            )?;
            break;
        }
    }
    Ok(())
}

/// Empty the write-ahead log into the database, which is when the file
/// shrinks, and cut the log itself back. Not while another process reads the
/// file: waiting for it would hold up everything that needs the connection.
/// The log then goes with a later call, or as new writes start it over.
pub(super) fn truncate_log(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::ZERO)?;
    let done = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    conn.busy_timeout(BUSY)?;
    done
}

/// See [`Db::find_ended_hooks`].
pub(super) const ENDED_HOOKS: &str = "SELECT s.id, s.last_event_at FROM sessions s
  WHERE (s.last_event_at < ?1 AND s.ended_at < ?1
         AND ((EXISTS (SELECT 1 FROM execution_leases l WHERE l.session_id = s.id)
               AND NOT EXISTS (SELECT 1 FROM events e
                WHERE e.session_id = s.id AND e.event_type = 'SessionStart'
                  AND e.timestamp > s.ended_at))
           OR (SELECT MAX(id) FROM events e
                WHERE e.session_id = s.id AND e.event_type = 'SessionEnd')
              > COALESCE((SELECT MAX(id) FROM events e
                WHERE e.session_id = s.id AND e.event_type = 'SessionStart'), 0)))
     OR (s.last_event_at < ?2 AND s.id NOT IN
         (SELECT id FROM sessions ORDER BY last_event_at DESC, id DESC LIMIT ?3))";

/// Which ended sessions still have hooks to drop, and how far that got.
#[derive(Default)]
pub(crate) struct HookTrim {
    /// Sessions done in this run, with their last activity then: one that was
    /// used since is looked at again.
    done: HashMap<String, i64>,
    queue: VecDeque<(String, i64)>,
}

impl HookTrim {
    /// Whether [`Db::trim_hooks`] has more to do.
    pub(crate) fn pending(&self) -> bool {
        !self.queue.is_empty()
    }
}

impl Db {
    /// Fill `trim` with the sessions whose hooks nobody needs any more:
    ///
    /// - ended before `ended_before`. One this engine started has a lease, and
    ///   ended when its process did. One only known through its hooks (an agent
    ///   in some terminal) also gets an `ended_at` when it is silent for long
    ///   or the engine restarts, so it has to have said so itself, and not
    ///   started again since.
    /// - or idle since before `idle_before` and outside the newest `keep`.
    ///
    /// Whether an agent still runs is not in the database:
    /// [`Self::trim_hooks`] asks for that.
    pub(crate) fn find_ended_hooks(
        &self,
        trim: &mut HookTrim,
        ended_before: i64,
        idle_before: i64,
        keep: usize,
    ) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = guard.prepare_cached(ENDED_HOOKS)?;
        let found = stmt
            .query_map(params![ended_before, idle_before, keep as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        trim.queue = found
            .into_iter()
            .filter(|(id, at)| trim.done.get(id) != Some(at))
            .collect();
        Ok(())
    }

    /// One short step of the trim: delete every hook but `UserPromptSubmit`
    /// of the next sessions in `trim`, and empty those that stay. They are
    /// how often the user wrote (hydration's "was this ever used", History's
    /// `user_prompts`), and their text is in the saved chat. A session that
    /// `running` names, or that was used since it was found, is left alone:
    /// a terminal agent found still running is put back in its state from
    /// these rows. Returns how many rows went or were emptied.
    pub(crate) fn trim_hooks(
        &self,
        trim: &mut HookTrim,
        running: impl Fn(&str) -> bool,
    ) -> Result<usize> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let tx = guard.transaction()?;
        let mut changed = 0;
        let (mut looked, mut trimmed) = (0, Vec::new());
        while let Some((id, at)) = trim.queue.get(looked).filter(|_| looked < TRIM_SESSIONS) {
            // Asked under the connection's lock: whoever starts it says so
            // before its first hook can be written.
            let unused = !running(id)
                && tx
                    .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1 AND last_event_at = ?2")?
                    .exists(params![id, at])?;
            if unused {
                let left = (TRIM_ROWS - changed) as i64;
                changed += tx
                    .prepare_cached(
                        "DELETE FROM events WHERE id IN (
                            SELECT id FROM events
                             WHERE session_id = ?1 AND event_type <> 'UserPromptSubmit'
                             LIMIT ?2)",
                    )?
                    .execute(params![id, left])?;
                if changed < TRIM_ROWS {
                    keep_first_prompt(&tx, id)?;
                    let left = (TRIM_ROWS - changed) as i64;
                    changed += tx
                        .prepare_cached(
                            "UPDATE events SET payload_json = '{}' WHERE id IN (
                                SELECT id FROM events
                                 WHERE session_id = ?1 AND event_type = 'UserPromptSubmit'
                                   AND payload_json <> '{}'
                                 LIMIT ?2)",
                        )?
                        .execute(params![id, left])?;
                }
                if changed >= TRIM_ROWS {
                    // This one may have more.
                    break;
                }
                trimmed.push((id.clone(), *at));
            }
            looked += 1;
        }
        tx.commit()?;
        // Only now: had it failed, they still have their hooks.
        trim.queue.drain(..looked);
        trim.done.extend(trimmed);
        Ok(changed)
    }

    /// Remove the tool input and output an earlier engine stored, from the next
    /// few rows after `after`. Where to go on from, or `None` at the end.
    pub(crate) fn strip_stored_output(&self, after: i64) -> Result<Option<i64>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let last: Option<i64> = guard.query_row_cached(
            "SELECT MAX(id) FROM (SELECT id FROM events WHERE id > ?1 ORDER BY id LIMIT ?2)",
            params![after, STRIP_ROWS],
            |r| r.get(0),
        )?;
        if let Some(last) = last {
            // CASE, as the JSON functions fail on a payload that is not JSON.
            guard.execute_cached(
                "UPDATE events
                    SET payload_json = json_remove(payload_json, '$.tool_response', '$.tool_input')
                  WHERE id > ?1 AND id <= ?2
                    AND event_type IN ('PostToolUse', 'PostToolUseFailure')
                    AND CASE WHEN json_valid(payload_json)
                        THEN json_type(payload_json, '$.tool_response') IS NOT NULL
                          OR json_type(payload_json, '$.tool_input') IS NOT NULL
                        ELSE 0 END",
                params![after, last],
            )?;
        }
        Ok(last)
    }

    /// Rebuild the file when most of it is free, when pages can only be given
    /// back once it was, or, unless that takes long, when it may have text an
    /// older engine deleted. Needs as much free disk as the rows take; an
    /// error is that there is not enough, and nothing has changed.
    pub(crate) fn rebuild_mostly_free(&self) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let free = pragma(&guard, "freelist_count")?;
        let before = pragma(&guard, "page_count")?;
        let in_steps = pragma(&guard, "auto_vacuum")? == INCREMENTAL;
        let is_quick = before - free < REBUILD_USED;
        let mostly_free = free > REBUILD_FREE && is_quick;
        let asked = guard.table_exists(None, REBUILD)?;
        if !(asked && is_quick) && (free <= SPARE_PAGES || (in_steps && !mostly_free)) {
            return Ok(());
        }
        let started = std::time::Instant::now();
        guard.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
        let rebuilt = guard.execute_batch("VACUUM");
        // Also what a failed one left in it: it may have filled the disk.
        truncate_log(&guard)?;
        rebuilt?;
        guard.execute_batch(&format!("DROP TABLE IF EXISTS {REBUILD}"))?;
        tracing::info!(
            pages_before = before,
            pages = pragma(&guard, "page_count")?,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "rebuilt the db file to give its free space back"
        );
        Ok(())
    }

    /// Give some of the file's free pages back to the disk. Whether there are
    /// more: the caller asks again, so other work gets the connection between.
    pub(crate) fn give_back_space(&self) -> Result<bool> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        if pragma(&guard, "freelist_count")? <= SPARE_PAGES
            || pragma(&guard, "auto_vacuum")? != INCREMENTAL
        {
            return Ok(false);
        }
        // One page a step, so every row has to be asked for.
        let mut stmt = guard.prepare(&format!("PRAGMA incremental_vacuum({RECLAIM_PAGES})"))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        drop(rows);
        drop(stmt);
        let more = pragma(&guard, "freelist_count")? > SPARE_PAGES;
        if !more {
            truncate_log(&guard)?;
        }
        Ok(more)
    }
}

/// Run the whole trim as if no agent runs.
#[cfg(test)]
pub(super) fn trim_all(db: &Db, ended_before: i64, idle_before: i64, keep: usize) -> usize {
    let mut trim = HookTrim::default();
    db.find_ended_hooks(&mut trim, ended_before, idle_before, keep)
        .unwrap();
    let mut changed = 0;
    while trim.pending() {
        changed += db.trim_hooks(&mut trim, |_| false).unwrap();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{HookEvent, SessionMode, SessionStore};
    use serde_json::json;

    fn hook(event: &str, payload: Value) -> HookEvent {
        HookEvent {
            event: event.into(),
            session_id: "s1".into(),
            cwd: Some("/tmp/proj".into()),
            timestamp: None,
            payload: payload.as_object().cloned().unwrap(),
        }
    }

    fn read(output: &str) -> HookEvent {
        hook(
            "PostToolUse",
            json!({"tool_name": "Read", "tool_use_id": "t1",
                   "tool_input": {"file_path": "/a.rs"},
                   "tool_response": {"file": {"content": output}}}),
        )
    }

    fn open(dir: &tempfile::TempDir) -> Db {
        Db::open(dir.path().join("state.db")).unwrap()
    }

    fn number(db: &Db, sql: &str) -> i64 {
        let conn = db.conn.lock().unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The database and its write-ahead log on disk.
    fn size(db: &Db) -> u64 {
        ["", "-wal"]
            .iter()
            .filter_map(|end| std::fs::metadata(format!("{}{end}", db.path.display())).ok())
            .map(|meta| meta.len())
            .sum()
    }

    fn strip_all(db: &Db) {
        let mut after = Some(0);
        while let Some(id) = after {
            after = db.strip_stored_output(id).unwrap();
        }
    }

    fn give_back_all(db: &Db) {
        db.rebuild_mostly_free().unwrap();
        while db.give_back_space().unwrap() {}
    }

    /// A database as the engines before this one left it: no auto_vacuum, and
    /// every read's output stored.
    fn older(dir: &tempfile::TempDir, reads: usize) -> Db {
        let conn = Connection::open(dir.path().join("state.db")).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        super::super::schema::migrate(&conn).unwrap();
        drop(conn);
        let db = open(dir);
        db.record_event(&hook("SessionStart", json!({}))).unwrap();
        let payload = serde_json::to_string(&read(&"x".repeat(8 * 1024)).payload).unwrap();
        let mut conn = db.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        for _ in 0..reads {
            tx.execute(
                "INSERT INTO events (session_id, timestamp, event_type, tool_name, payload_json)
                 VALUES ('s1', 1, 'PostToolUse', 'Read', ?1)",
                [&payload],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        drop(conn);
        db
    }

    #[test]
    fn a_finished_tools_input_and_output_are_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        db.record_event(&hook("SessionStart", json!({}))).unwrap();
        for _ in 0..1000 {
            db.record_event(&read(&"x".repeat(4 * 1024))).unwrap();
        }
        let hooks = db.hooks_since_start("s1", 5000).unwrap();
        assert_eq!(hooks.len(), 1001);
        assert_eq!(
            Value::Object(hooks[1].payload.clone()),
            json!({"tool_name": "Read", "tool_use_id": "t1"}),
            "everything else is kept"
        );
        // The hook before the call is where a waiting agent's card comes from.
        let before = hook(
            "PreToolUse",
            json!({"tool_name": "Read", "tool_input": {"a": 1}}),
        );
        db.record_event(&before).unwrap();
        assert_eq!(
            db.hooks_since_start("s1", 5000).unwrap()[1001].payload,
            before.payload
        );
        let stored = number(&db, "SELECT SUM(LENGTH(payload_json)) FROM events");
        assert!(stored < 200_000, "{stored} bytes for 4 MB of output");
    }

    /// The one reader of stored hooks: a terminal agent found still running
    /// is put back in the state it was in, card included, from what is stored.
    #[test]
    fn stored_hooks_rebuild_the_same_state_as_the_live_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let question = json!({"questions": [{"question": "Which?", "options": []}]});
        let events = [
            hook("SessionStart", json!({"transcript_path": "/t.jsonl"})),
            hook("UserPromptSubmit", json!({"prompt": "go"})),
            hook(
                "SubagentStart",
                json!({"agent_id": "child", "agent_type": "Explore"}),
            ),
            hook(
                "PreToolUse",
                json!({"agent_id": "child", "tool_name": "Read", "tool_input": {"file_path": "/a"}}),
            ),
            hook(
                "PostToolUse",
                json!({"agent_id": "child", "tool_name": "Read", "tool_response": "text"}),
            ),
            hook(
                "PreToolUse",
                json!({"tool_name": "Read", "tool_input": {"file_path": "/a.rs"}}),
            ),
            read("output"),
            hook(
                "PreToolUse",
                json!({"tool_name": "AskUserQuestion", "tool_input": question}),
            ),
        ];
        let state = |hooks: Vec<HookEvent>| {
            let store = SessionStore::new();
            for hook in hooks {
                store.ingest(hook);
            }
            let state = store.get("s1").unwrap();
            assert_eq!(state.mode, SessionMode::Question);
            let mut subagents = serde_json::to_value(&state.subagents).unwrap();
            subagents[0]["startedAt"] = Value::Null;
            (
                serde_json::to_value(state.pending()).unwrap(),
                state.transcript_path,
                state.tool_calls,
                state.user_prompts,
                state.live_subagents,
                subagents,
            )
        };
        for event in &events {
            db.record_event(event).unwrap();
        }
        assert_eq!(
            state(db.hooks_since_start("s1", 100).unwrap()),
            state(events.to_vec())
        );
    }

    #[test]
    fn a_new_database_gives_deleted_rows_space_back_in_steps() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), INCREMENTAL);
        db.record_event(&hook("SessionStart", json!({}))).unwrap();
        for _ in 0..2000 {
            let message = "m".repeat(8 * 1024);
            db.record_event(&hook("Notification", json!({ "message": message })))
                .unwrap();
        }
        let full = size(&db);
        assert_eq!(trim_all(&db, 0, i64::MAX, 0), 2001);
        assert!(db.give_back_space().unwrap(), "not all under one hold");
        give_back_all(&db);
        assert!(
            size(&db) < 2 * 1024 * 1024,
            "{} bytes left of {full}",
            size(&db)
        );
        assert_eq!(number(&db, "SELECT COUNT(*) FROM sessions"), 1);
    }

    #[tokio::test]
    async fn an_older_database_loses_its_stored_output_and_shrinks() {
        let dir = tempfile::tempdir().unwrap();
        let db = older(&dir, 2000);
        // Not JSON, and the word in a payload that is not the field: kept.
        for payload in ["{broken", r#"{"message":{"tool_response":"mine"}}"#] {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO events (session_id, timestamp, event_type, payload_json)
                 VALUES ('s1', 1, 'PostToolUse', ?1)",
                [payload],
            )
            .unwrap();
        }
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), 0);
        let full = size(&db);
        assert!(full > 16 * 1024 * 1024, "{full}");

        // As the daemon's maintenance runs it.
        let mut stored_output = Some(0);
        crate::daemon::compact_db(&db, &mut stored_output)
            .await
            .unwrap();
        assert_eq!(stored_output, None, "not looked for again in this run");
        assert!(
            size(&db) < 2 * 1024 * 1024,
            "{} bytes left of {full}",
            size(&db)
        );
        assert_eq!(number(&db, "SELECT COUNT(*) FROM events"), 2003);
        assert_eq!(
            number(
                &db,
                "SELECT COUNT(*) FROM events WHERE payload_json LIKE '%tool_response%'"
            ),
            1
        );
        assert_eq!(
            number(
                &db,
                "SELECT COUNT(*) FROM events WHERE payload_json = '{broken'"
            ),
            1
        );
        // From here on it shrinks in steps, and this survives a restart. The
        // schema version is the one an older engine opens.
        drop(db);
        let db = open(&dir);
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), INCREMENTAL);
        assert_eq!(
            number(&db, "PRAGMA user_version"),
            i64::from(super::super::schema::USER_VERSION)
        );
        let conn = db.conn.lock().unwrap();
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, "ok");
    }

    /// A session on one of this engine's own agents: a prompt between two other
    /// hooks, last used at `at` and, unless it still runs, ended then too.
    fn agent(db: &Db, id: &str, at: i64, ended: bool) {
        for (event, payload) in [
            ("SessionStart", json!({})),
            (
                "UserPromptSubmit",
                json!({"prompt": format!("task for {id}")}),
            ),
            (
                "PreToolUse",
                json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
            ),
        ] {
            let mut hook = hook(event, payload);
            hook.session_id = id.into();
            hook.timestamp = time::OffsetDateTime::from_unix_timestamp(at).ok();
            db.record_event(&hook).unwrap();
        }
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET transport = 'pty', ended_at = ?2 WHERE id = ?1",
            params![id, ended.then_some(at)],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO execution_leases VALUES (?1, '{}')",
            [id],
        )
        .unwrap();
    }

    fn hooks_of(db: &Db, id: &str) -> Vec<(String, String)> {
        let conn = db.conn.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT event_type, payload_json FROM events WHERE session_id = ?1 ORDER BY id",
            )
            .unwrap();
        let rows = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn a_day_after_the_end_only_the_empty_prompts_are_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        agent(&db, "ended", 1000, true);
        agent(&db, "just-ended", 5000, true);
        agent(&db, "not-ended", 1000, false);
        // Known from their hooks only: silent, one that said it ended, and one
        // that did but was started again.
        for id in ["silent", "said-so", "started-again"] {
            agent(&db, id, 1000, true);
        }
        for (id, event) in [
            ("said-so", "SessionEnd"),
            ("started-again", "SessionEnd"),
            ("started-again", "SessionStart"),
        ] {
            let mut hook = hook(event, json!({}));
            hook.session_id = id.into();
            hook.timestamp = time::OffsetDateTime::from_unix_timestamp(1000).ok();
            db.record_event(&hook).unwrap();
        }
        db.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM execution_leases
                  WHERE session_id IN ('silent', 'said-so', 'started-again')",
                [],
            )
            .unwrap();

        // Its process ended, and the user went on with it in a terminal.
        agent(&db, "elsewhere", 1000, true);
        let mut again = hook("SessionStart", json!({}));
        again.session_id = "elsewhere".into();
        again.timestamp = time::OffsetDateTime::from_unix_timestamp(1001).ok();
        db.record_event(&again).unwrap();

        trim_all(&db, 4000, 0, 100);
        assert_eq!(hooks_of(&db, "elsewhere").len(), 4);
        let left = [("UserPromptSubmit".to_string(), "{}".to_string())];
        assert_eq!(hooks_of(&db, "ended"), left);
        assert_eq!(hooks_of(&db, "said-so"), left);
        for kept in ["just-ended", "not-ended", "silent"] {
            let hooks = hooks_of(&db, kept);
            assert_eq!(hooks.len(), 3, "{kept}");
            assert!(hooks[1].1.contains("task for"), "{kept}");
        }
        assert_eq!(hooks_of(&db, "started-again").len(), 5);
        // What is left still answers the readers of these rows.
        let row = db.history_row("ended").unwrap().unwrap();
        assert_eq!(row.first_prompt.as_deref(), Some("task for ended"));
        assert_eq!(row.user_prompts, 1);
        let restored = db.load_recent_sessions(10).unwrap();
        let restored = restored.iter().find(|s| s.id == "ended").unwrap();
        assert_eq!((restored.user_prompt_count, restored.tool_calls), (1, 1));
    }

    #[test]
    fn an_agent_that_runs_or_was_used_since_keeps_its_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        for id in ["running", "resumed", "ended"] {
            agent(&db, id, 1000, true);
        }
        let mut trim = HookTrim::default();
        db.find_ended_hooks(&mut trim, 4000, 0, 100).unwrap();
        // Its first hook comes in between the search and the delete.
        agent(&db, "resumed", 6000, false);
        while trim.pending() {
            db.trim_hooks(&mut trim, |id| id == "running").unwrap();
        }
        assert_eq!(hooks_of(&db, "running").len(), 3);
        assert_eq!(hooks_of(&db, "resumed").len(), 6);
        assert_eq!(hooks_of(&db, "ended").len(), 1);

        // Once it stopped it is found again; what is done is not.
        db.find_ended_hooks(&mut trim, 4000, 0, 100).unwrap();
        assert_eq!(trim.queue, [("running".to_string(), 1000)]);
    }

    #[test]
    fn a_big_session_is_trimmed_in_short_steps() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        agent(&db, "big", 1000, true);
        {
            let mut conn = db.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            for i in 0..3 * TRIM_ROWS {
                let kind = if i % 2 == 0 {
                    "UserPromptSubmit"
                } else {
                    "Stop"
                };
                tx.execute(
                    "INSERT INTO events (session_id, timestamp, event_type, payload_json)
                     VALUES ('big', 1000, ?1, '{\"prompt\":\"more\"}')",
                    [kind],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let mut trim = HookTrim::default();
        db.find_ended_hooks(&mut trim, 4000, 0, 100).unwrap();
        let mut steps = 0;
        while trim.pending() {
            assert!(db.trim_hooks(&mut trim, |_| false).unwrap() <= TRIM_ROWS);
            steps += 1;
        }
        assert!(steps >= 4, "{steps}");
        let hooks = hooks_of(&db, "big");
        assert_eq!(hooks.len(), 1 + 3 * TRIM_ROWS / 2);
        assert!(hooks.iter().all(|(_, payload)| payload == "{}"));
    }

    /// History shows and searches the first prompt. Rows from before its
    /// column have it only in the hook that is about to be emptied.
    #[test]
    fn an_old_rows_first_prompt_is_kept_before_its_hook_is_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        agent(&db, "old", 1000, true);
        db.conn
            .lock()
            .unwrap()
            .execute("UPDATE sessions SET first_prompt = NULL", [])
            .unwrap();
        trim_all(&db, 4000, 0, 100);
        assert_eq!(hooks_of(&db, "old").len(), 1);
        let row = db.history_row("old").unwrap().unwrap();
        assert_eq!(row.first_prompt.as_deref(), Some("task for old"));
    }

    #[test]
    fn a_deleted_session_is_gone_from_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        for i in 0..200 {
            agent(&db, &format!("other-{i}"), 1000, true);
            agent(&db, "unwanted", 1000, true);
        }
        db.forget_history("unwanted").unwrap().unwrap();
        for end in ["", "-wal"] {
            let bytes = std::fs::read(format!("{}{end}", db.path.display())).unwrap();
            // Its id alone stays noted until its chat is deleted too.
            let found = bytes.windows(12).filter(|w| *w == b"for unwanted").count();
            assert_eq!(found, 0, "state.db{end}");
        }
    }

    #[test]
    fn a_delete_does_not_wait_for_another_reader_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        agent(&db, "unwanted", 1000, true);
        let reader = Connection::open(&db.path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT COUNT(*) FROM events;")
            .unwrap();
        let started = std::time::Instant::now();
        assert!(db.forget_history("unwanted").unwrap().is_some());
        assert!(started.elapsed() < BUSY / 2, "{:?}", started.elapsed());
    }

    #[test]
    fn the_log_file_shrinks_back_after_a_large_write() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        assert_eq!(number(&db, "PRAGMA journal_size_limit"), LOG_BYTES);
        db.record_event(&hook("SessionStart", json!({}))).unwrap();
        let message = "m".repeat(16 * 1024 * 1024);
        db.record_event(&hook("Notification", json!({ "message": message })))
            .unwrap();
        // The log starts over with the first write after a checkpoint.
        db.conn
            .lock()
            .unwrap()
            .query_row("PRAGMA wal_checkpoint(FULL)", [], |_| Ok(()))
            .unwrap();
        db.record_event(&hook("Stop", json!({}))).unwrap();
        let log = std::fs::metadata(format!("{}-wal", db.path.display())).unwrap();
        assert!(log.len() <= LOG_BYTES as u64, "{}", log.len());
    }

    #[test]
    fn a_file_that_is_mostly_free_is_rebuilt_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        db.record_event(&hook("SessionStart", json!({}))).unwrap();
        for _ in 0..20 {
            let message = "m".repeat(4 * 1024 * 1024);
            db.record_event(&hook("Notification", json!({ "message": message })))
                .unwrap();
        }
        trim_all(&db, 0, i64::MAX, 0);
        assert!(number(&db, "PRAGMA freelist_count") > REBUILD_FREE);
        db.rebuild_mostly_free().unwrap();
        assert_eq!(number(&db, "PRAGMA freelist_count"), 0);
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), INCREMENTAL);
        assert_eq!(number(&db, "SELECT COUNT(*) FROM sessions"), 1);
    }

    /// Text an older engine deleted can be in a page that is in use, where
    /// nothing else ever takes it out.
    #[test]
    fn what_an_older_engine_left_of_deleted_text_goes_once_this_one_has_started() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let db = open(&dir);
        agent(&db, "kept", 1000, true);
        agent(&db, "unwanted", 1000, true);
        let conn = db.conn.lock().unwrap();
        conn.pragma_update(None, "secure_delete", false).unwrap();
        conn.execute_batch("DELETE FROM events WHERE session_id = 'unwanted'; DELETE FROM sessions WHERE id = 'unwanted'")
            .unwrap();
        drop(conn);
        drop(db);
        let is_left = || {
            let bytes = std::fs::read(&path).unwrap();
            bytes.windows(12).any(|w| w == b"for unwanted")
        };
        // It wrote the file itself: nothing to look for.
        give_back_all(&open(&dir));
        assert!(is_left());

        let mut bytes = std::fs::read(&path).unwrap();
        bytes[96..100].copy_from_slice(&3_046_000_i32.to_be_bytes());
        std::fs::write(&path, bytes).unwrap();
        // The first engine stops before it comes to it.
        drop(open(&dir));
        let db = open(&dir);
        give_back_all(&db);
        assert!(!is_left());
        assert_eq!(number(&db, "SELECT COUNT(*) FROM sessions"), 1);
        drop(db);
        let asked = "SELECT COUNT(*) FROM sqlite_master WHERE name = 'rebuild_due'";
        assert_eq!(number(&open(&dir), asked), 0, "only once");
    }

    /// The header says so only when the first page was written too.
    #[test]
    fn a_session_an_older_sqlite_deleted_has_the_file_rebuilt_once() {
        let dir = tempfile::tempdir().unwrap();
        let asked = "SELECT COUNT(*) FROM sqlite_master WHERE name = 'rebuild_due'";
        let delete = |db: &Db, id: &str| {
            agent(db, id, 1000, true);
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(&format!(
                "DELETE FROM events WHERE session_id = '{id}'; DELETE FROM sessions WHERE id = '{id}'"
            ))
            .unwrap();
        };
        delete(&open(&dir), "here");
        let db = open(&dir);
        assert_eq!(number(&db, asked), 0, "this one leaves nothing");

        let mut conn = db.conn.lock().unwrap();
        let trigger = "SELECT sql FROM sqlite_master WHERE name = 'older_deletes'";
        let trigger: String = conn.query_row(trigger, [], |r| r.get(0)).unwrap();
        for (version, times) in [("3.55.0", 0), ("3.100.1", 0), ("3.46.0", 1)] {
            let as_older = trigger.replace("sqlite_version()", &format!("'{version}'"));
            conn.execute_batch(&format!("DROP TRIGGER older_deletes; {as_older}"))
                .unwrap();
            drop(conn);
            delete(&db, "there");
            assert_eq!(number(&open(&dir), asked), times, "{version}");
            conn = db.conn.lock().unwrap();
        }
        drop(conn);
        db.rebuild_mostly_free().unwrap();
        assert_eq!(number(&open(&dir), asked), 0, "only once");
    }

    #[test]
    fn a_little_free_space_is_kept_for_the_next_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = older(&dir, 50);
        strip_all(&db);
        give_back_all(&db);
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), 0, "no rebuild for it");
    }
}
