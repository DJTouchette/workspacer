//! The `unsent` table: what [`crate::session::unsent`] keeps over the end of
//! an engine.

use std::collections::HashMap;

use rusqlite::params;

use super::{CachedStatements, Db};
use crate::session::unsent::{Message, Step};

impl Db {
    /// Every session's messages that its agent may not have, oldest first.
    pub(crate) fn unsent(&self) -> rusqlite::Result<HashMap<String, Vec<Message>>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = guard.prepare_cached(
            "SELECT session_id, id, sent_at, text, step, stint FROM unsent ORDER BY nth",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                Message {
                    id: row.get(1)?,
                    at: row.get(2)?,
                    text: row.get(3)?,
                    step: Step::from_number(row.get(4)?),
                    stint: row.get(5)?,
                    earlier: true,
                },
            ))
        })?;
        let mut all: HashMap<String, Vec<Message>> = HashMap::new();
        for row in rows {
            let (session_id, message) = row?;
            all.entry(session_id).or_default().push(message);
        }
        Ok(all)
    }

    /// Keep each of `messages`, or what became of it since, and drop those that
    /// are `done`: all of it or, if the engine is killed, nothing. What an agent
    /// took as one is known only as long as all of it is there.
    pub(crate) fn keep_unsent(&self, session_id: &str, messages: &[&Message], done: &[&str]) {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let write = || {
            let tx = guard.unchecked_transaction()?;
            for message in messages {
                let Message {
                    id,
                    at,
                    text,
                    step,
                    stint,
                    earlier: _,
                } = message;
                tx.execute_cached(
                    "INSERT INTO unsent (session_id, id, sent_at, text, step, stint)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (session_id, id)
                     DO UPDATE SET sent_at = ?3, step = ?5, stint = ?6",
                    params![session_id, id, at, text, *step as i64, stint],
                )?;
            }
            for id in done {
                tx.execute_cached(
                    "DELETE FROM unsent WHERE session_id = ?1 AND id = ?2",
                    params![session_id, id],
                )?;
            }
            tx.commit()
        };
        if let Err(err) = write() {
            tracing::warn!(session = %session_id, ?err, "noting messages on their way failed");
        }
    }
}
