//! A session deleted from History keeps its cost in the totals and nothing
//! that says whose it was.
//!
//! Its rows move to a new random id without folder, name or branch. Nothing
//! links that id to the session, so what it cost can never be changed again.
//! Instead the session's own id is remembered with the time: when it runs
//! again (resumed in a terminal, or under an older hub), only what it uses
//! after that counts, in a new row. So it does for a later copy of the same
//! outside conversation.
use super::*;
use rusqlite::OptionalExtension;

/// What the ids of deleted sessions' rows start with.
pub(super) const ANONYMOUS: &str = "deleted-";

/// Whether `id` was deleted from History and was not used since; `updated` is
/// when its row says it last was. A pass that read the row before the delete
/// must not bring it back.
pub(super) fn is_gone(db: &Connection, id: &str, updated: &str) -> Result<bool> {
    let sql = "SELECT forgotten_at FROM forgotten_sessions WHERE session_id=?";
    let at = time_of(db, sql, id)?;
    Ok(at.is_some_and(|at| updated <= iso(&at.into()).as_str()))
}

fn time_of(db: &Connection, sql: &str, id: &str) -> Result<Option<i64>> {
    let mut found = db.prepare_cached(sql)?;
    Ok(found.query_row([id], |row| row.get(0)).optional()?)
}

/// Up to when (Unix milliseconds) the usage session `id` reports is in the
/// totals already; 0 for one that counts in full.
///
/// `from` is `{sessionId, at}` for a session that continues a copy of an
/// outside conversation, else null: then its own past is asked about. The answer is settled when the session is
/// first seen: deleting another copy later must not lower what this one adds.
pub(super) fn counted_until(db: &Connection, id: &str, from: &Value, prior: &Value) -> Result<i64> {
    let settled = "SELECT counted_until FROM copied_sessions WHERE session_id=?";
    if let Some(until) = time_of(db, settled, id)? {
        return Ok(until);
    }
    let copied = from["sessionId"].as_str();
    let source = copied.unwrap_or(id);
    let counted = "SELECT counted_until FROM counted_sources WHERE session_id=?1 UNION ALL SELECT forgotten_at FROM forgotten_sessions WHERE session_id=?1 ORDER BY 1 DESC LIMIT 1";
    let until = match prior.is_null() {
        true => time_of(db, counted, source)?.unwrap_or(0),
        false => 0,
    };
    if copied.is_some() || until > 0 {
        db.execute(
            "INSERT INTO copied_sessions(session_id,source_id,copied_at,counted_until) VALUES(?,?,?,?)",
            rusqlite::params![id, source, from["at"].as_i64().unwrap_or(0), until],
        )?;
    }
    Ok(until)
}

/// Leave out of `record` what a session that is not counted in full began with.
/// `reported` is what the provider says now, as in [`USAGE`]'s first three.
///
/// Only its running totals are known, and those do not say what the
/// conversation had used before. So the first totals it reports are taken for
/// that, which leaves out its first new turn when it reports none before.
pub(super) fn leave_out_baseline(
    db: &Connection,
    id: &str,
    prior: &Value,
    reported: [f64; 3],
    record: &mut Value,
) -> Result<()> {
    let known = "SELECT baseline FROM copied_sessions WHERE session_id=? AND baseline IS NOT NULL";
    let known: Option<String> = db
        .prepare_cached(known)?
        .query_row([id], |row| row.get(0))
        .optional()?;
    let any = reported.iter().any(|used| *used > 0.);
    let baseline = match known {
        Some(baseline) => serde_json::from_str(&baseline)?,
        None => {
            if any {
                db.execute(
                    "UPDATE copied_sessions SET baseline=? WHERE session_id=?",
                    rusqlite::params![json!(reported).to_string(), id],
                )?;
            }
            reported
        }
    };
    for (index, (to, from)) in USAGE.into_iter().take(3).enumerate() {
        // Totals only grow: less than at first says nothing.
        let own = reported[index] - baseline[index];
        record[to] = if own >= 0. { own } else { n(&[&prior[from]]) }.into();
    }
    Ok(())
}

/// An older hub, which knows none of this, used the store last. Where it
/// recorded a deleted session again, or counted one in full that is not to
/// be, what is in the totals already is there twice.
///
/// How much of a row that is cannot be told here. So it starts from nothing,
/// and the next pass reads its transcript again; where that is gone, or only
/// running totals are known, what it used under the older hub is not counted.
pub(super) fn after_an_older_hub(db: &Connection) -> Result<()> {
    let again = "SELECT session_id FROM session_history WHERE session_id IN (SELECT session_id FROM forgotten_sessions) AND session_id NOT IN (SELECT session_id FROM copied_sessions)";
    for row in store::query(db, again, vec![])? {
        let id = text(&row["session_id"]);
        for change in [
            "INSERT INTO copied_sessions(session_id,source_id,copied_at,counted_until,baseline)
              SELECT session_id,session_id,0,forgotten_at,
               CASE WHEN provider IN ('','claude') THEN NULL ELSE json_array(input_tokens,output_tokens,cost_usd) END
              FROM session_history JOIN forgotten_sessions USING(session_id) WHERE session_id=?",
            "UPDATE session_history SET input_tokens=0,output_tokens=0,cost_usd=0,unpriced_tokens=0 WHERE session_id=?",
            "DELETE FROM session_model_usage WHERE session_id=?",
        ] {
            db.execute(change, [id])?;
        }
    }
    // And those this hub had counted in part before.
    db.execute_batch(
        "DELETE FROM analytics_sources WHERE session_id IN (SELECT session_id FROM copied_sessions WHERE counted_until>0)",
    )?;
    Ok(())
}

/// Empty the write-ahead log, which still has what was deleted. Best effort:
/// what stays in it is overwritten in time. Does not wait for another process
/// that reads the store: every reader here would wait along.
pub(super) fn empty_log(db: &Connection) {
    let _ = db.busy_timeout(std::time::Duration::ZERO);
    let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    let _ = db.busy_timeout(super::BUSY);
}

impl Analytics {
    /// `id` was deleted from History. Whether anything was recorded for it.
    ///
    /// `known` says that there was such a session: a pass may still hold its
    /// row, so it is remembered though nothing was recorded yet. Blocks: a
    /// pass that is reading transcripts finishes first.
    pub fn forget(&self, id: &str, known: bool) -> Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let used = "SELECT 1 FROM session_history WHERE session_id=? AND (cost_usd>0 OR input_tokens>0 OR output_tokens>0)";
        if tx.prepare_cached(used)?.exists([id])? {
            // The rows that stay hold all of what it was copied from. A copy
            // nobody wrote in holds nothing.
            tx.execute(
                "INSERT INTO counted_sources(session_id,counted_until) SELECT source_id,copied_at FROM copied_sessions WHERE session_id=? AND source_id<>session_id ON CONFLICT(session_id) DO UPDATE SET counted_until=MAX(counted_until,excluded.counted_until)",
                [id],
            )?;
        }
        let anonymous = format!("{ANONYMOUS}{}", uuid::Uuid::new_v4());
        let rows = tx.execute(
            "UPDATE session_history SET session_id=?1,cwd='',agent_name='',git_branch='',ended_at='',status='ended',updated_at=COALESCE(started_at,'') WHERE session_id=?2",
            [anonymous.as_str(), id],
        )? + tx.execute(
            "UPDATE session_model_usage SET session_id=?1,updated_at='' WHERE session_id=?2",
            [anonymous.as_str(), id],
        )?;
        if known || rows > 0 {
            tx.execute(
                "INSERT OR REPLACE INTO forgotten_sessions(session_id,forgotten_at) VALUES(?,?)",
                rusqlite::params![id, chrono::Utc::now().timestamp_millis()],
            )?;
        }
        for table in ["analytics_sources", "copied_sessions"] {
            tx.execute(&format!("DELETE FROM {table} WHERE session_id=?"), [id])?;
        }
        tx.commit()?;
        self.folded.lock().unwrap().remove(id);
        self.unread.lock().unwrap().remove(id);
        empty_log(&db);
        Ok(rows > 0)
    }
}
