//! A session deleted from History keeps its cost in the totals and nothing
//! that says whose it was.
//!
//! Its rows move to a new random id without folder, name or branch. Nothing
//! links that id to the session, so what it cost can never be changed again:
//! the session's own id is remembered and is not recorded a second time, and
//! neither is the part of its conversation that a later copy starts with.
use super::*;
use rusqlite::OptionalExtension;

/// What the ids of deleted sessions' rows start with.
pub(super) const ANONYMOUS: &str = "deleted-";

/// Whether `id` was deleted from History, or its conversation was counted
/// with one that was.
pub(super) fn is_forgotten(db: &Connection, id: &str) -> Result<bool> {
    let sql = "SELECT 1 FROM forgotten_sessions WHERE session_id=?";
    let found = db.prepare_cached(sql)?.exists([id])?;
    Ok(found)
}

/// Up to when (Unix milliseconds) the usage session `id` reports is in the
/// totals already; 0 for one that counts in full.
///
/// `from` is `{sessionId, at}` for a session that continues a copy of an
/// outside conversation, else null. The answer is settled when the session is
/// first seen: deleting another copy later must not lower what this one adds.
pub(super) fn counted_until(db: &Connection, id: &str, from: &Value, prior: &Value) -> Result<i64> {
    let (Some(source), Some(at)) = (from["sessionId"].as_str(), from["at"].as_i64()) else {
        return Ok(0);
    };
    let settled = db
        .prepare_cached("SELECT counted_until FROM copied_sessions WHERE session_id=?")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    if let Some(until) = settled {
        return Ok(until);
    }
    let until = if prior.is_null() && is_forgotten(db, source)? {
        at
    } else {
        0
    };
    db.execute(
        "INSERT INTO copied_sessions(session_id,source_id,counted_until) VALUES(?,?,?)",
        rusqlite::params![id, source, until],
    )?;
    Ok(until)
}

impl Analytics {
    /// `id` was deleted from History. Whether anything was recorded for it.
    /// Blocks: a pass that is reading transcripts finishes first.
    pub fn forget(&self, id: &str) -> Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let remember = "INSERT OR IGNORE INTO forgotten_sessions(session_id)";
        tx.execute(&format!("{remember} VALUES(?)"), [id])?;
        // What it was copied from is in its cost too.
        tx.execute(
            &format!("{remember} SELECT source_id FROM copied_sessions WHERE session_id=?"),
            [id],
        )?;
        let anonymous = format!("{ANONYMOUS}{}", uuid::Uuid::new_v4());
        let rows = tx.execute(
            "UPDATE session_history SET session_id=?1,cwd='',agent_name='',git_branch='',ended_at='',status='ended',updated_at=started_at WHERE session_id=?2",
            [anonymous.as_str(), id],
        )? + tx.execute(
            "UPDATE session_model_usage SET session_id=?1,updated_at='' WHERE session_id=?2",
            [anonymous.as_str(), id],
        )?;
        for table in ["analytics_sources", "copied_sessions"] {
            tx.execute(&format!("DELETE FROM {table} WHERE session_id=?"), [id])?;
        }
        tx.commit()?;
        self.folded.lock().unwrap().remove(id);
        self.unread.lock().unwrap().remove(id);
        // Best effort: what the log still holds is overwritten in time.
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(rows > 0)
    }
}
