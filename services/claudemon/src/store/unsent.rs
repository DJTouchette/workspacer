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

    /// Keep `message`, or what became of it since.
    pub(crate) fn keep_unsent(&self, session_id: &str, message: &Message) {
        let Message {
            id,
            at,
            text,
            step,
            stint,
            earlier: _,
        } = message;
        self.write_unsent(
            session_id,
            "INSERT INTO unsent (session_id, id, sent_at, text, step, stint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (session_id, id) DO UPDATE SET sent_at = ?3, step = ?5, stint = ?6",
            params![session_id, id, at, text, *step as i64, stint],
        );
    }

    pub(crate) fn drop_unsent(&self, session_id: &str, id: &str) {
        self.write_unsent(
            session_id,
            "DELETE FROM unsent WHERE session_id = ?1 AND id = ?2",
            params![session_id, id],
        );
    }

    fn write_unsent(&self, session_id: &str, sql: &str, params: impl rusqlite::Params) {
        let guard = self.conn.lock().expect("db mutex poisoned");
        if let Err(err) = guard.execute_cached(sql, params) {
            tracing::warn!(session = %session_id, ?err, "noting a message on its way failed");
        }
    }
}
