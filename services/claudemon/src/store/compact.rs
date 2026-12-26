//! Keeping the database file small: what a tool printed is not stored, and
//! the space of deleted rows goes back to the disk.
//!
//! SQLite reuses the pages of deleted rows but never shrinks the file by
//! itself. A new database is created with `auto_vacuum = INCREMENTAL`, so its
//! free pages can be cut off a few at a time. An older one can only be
//! switched by one full `VACUUM`, which happens the first time it has space
//! worth giving back. Neither touches `user_version`, and an older engine
//! opens such a file as before.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serializer;
use serde_json::{Map, Value};

use super::Db;

/// The field of a `PostToolUse` hook that holds the tool's whole output (a
/// file read, a command's stdout). Nothing reads it back: chats come from the
/// provider's transcript, and a reattached terminal agent's state
/// (`Db::hooks_since_start`) from the other fields.
const TOOL_OUTPUT: &str = "tool_response";

/// Rows looked at under one hold of the connection.
const STRIP_ROWS: i64 = 100;
/// Free pages kept for the next rows (1 MB of 4 KB pages): fewer are not
/// worth moving pages for.
const SPARE_PAGES: i64 = 256;
/// Pages given back under one hold of the connection.
const RECLAIM_PAGES: i64 = 256;
const INCREMENTAL: i64 = 2;

/// A hook payload as it is stored: without the tool's output.
pub(super) fn stored_payload(payload: &Map<String, Value>) -> serde_json::Result<String> {
    let mut json = Vec::new();
    serde_json::Serializer::new(&mut json)
        .collect_map(payload.iter().filter(|(key, _)| *key != TOOL_OUTPUT))?;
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

fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, name, |r| r.get(0))
}

/// Empty the write-ahead log into the database, which is when the file
/// shrinks, and cut the log itself back.
fn truncate_log(conn: &Connection) -> rusqlite::Result<()> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
}

impl Db {
    /// Remove the tool output an engine before this one stored, from the next
    /// few rows after `after`. Where to go on from, or `None` at the end.
    pub(crate) fn strip_stored_output(&self, after: i64) -> Result<Option<i64>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let last: Option<i64> = guard.query_row(
            "SELECT MAX(id) FROM (SELECT id FROM events WHERE id > ?1 ORDER BY id LIMIT ?2)",
            params![after, STRIP_ROWS],
            |r| r.get(0),
        )?;
        if let Some(last) = last {
            // CASE, as the JSON functions fail on a payload that is not JSON.
            guard.execute(
                &format!(
                    "UPDATE events SET payload_json = json_remove(payload_json, '$.{TOOL_OUTPUT}')
                      WHERE id > ?1 AND id <= ?2 AND event_type = 'PostToolUse'
                        AND CASE WHEN json_valid(payload_json)
                            THEN json_type(payload_json, '$.{TOOL_OUTPUT}') IS NOT NULL
                            ELSE 0 END"
                ),
                params![after, last],
            )?;
        }
        Ok(last)
    }

    /// Give some of the file's free pages back to the disk. Whether there are
    /// more: the caller asks again, so other work gets the connection between.
    pub(crate) fn give_back_space(&self) -> Result<bool> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        if pragma(&guard, "freelist_count")? <= SPARE_PAGES {
            return Ok(false);
        }
        if pragma(&guard, "auto_vacuum")? != INCREMENTAL {
            let started = std::time::Instant::now();
            let before = pragma(&guard, "page_count")?;
            guard.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
            guard.execute_batch("VACUUM")?;
            truncate_log(&guard)?;
            tracing::info!(
                pages_before = before,
                pages = pragma(&guard, "page_count")?,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "rebuilt the db file to give its free space back"
            );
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
    fn a_tools_output_is_not_stored() {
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
            json!({"tool_name": "Read", "tool_use_id": "t1", "tool_input": {"file_path": "/a.rs"}}),
            "everything but the output is kept"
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
        db.trim_archived_events_before(0, i64::MAX).unwrap();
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
        for payload in ["{broken", r#"{"tool_input":{"tool_response":"mine"}}"#] {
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

    #[test]
    fn a_little_free_space_is_kept_for_the_next_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = older(&dir, 50);
        strip_all(&db);
        assert!(!db.give_back_space().unwrap());
        assert_eq!(number(&db, "PRAGMA auto_vacuum"), 0, "no rebuild for it");
    }
}
