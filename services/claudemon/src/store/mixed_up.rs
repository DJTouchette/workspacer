//! Where an engine without `earlier_transcripts` left the sessions whose Claude
//! was cleared.
//!
//! Claude has another id then. That engine gave one it did not know to the
//! terminal of the folder that was started last, whoever had cleared, and after
//! a restart it made a session of its own of it and left the terminal's row in
//! the same transcript. What was said there would be in the chat of a session
//! that has nothing to do with it, or in two.

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection};

use super::{CachedStatements, Db};
use crate::session::state::transcript_id;

/// How many seconds before a conversation the one it follows on can have
/// ended, and after it: both hooks are on their way at once.
const ENDS_BEFORE: i64 = 10;
const ENDS_LATE: i64 = 2;

/// A SessionStart or a SessionEnd.
struct Hook {
    session: String,
    at: i64,
    begins: bool,
    /// The `source` of the one, the `reason` of the other.
    how: String,
    path: String,
}

impl Hook {
    fn names(&self, conversation: &str) -> bool {
        transcript_id(&self.path) == Some(conversation)
    }
}

impl Db {
    /// Take a session back to the last transcript that is known to be its own,
    /// where its row names one that is another session, or that the hooks do
    /// not show to be its. Any other is listed with its first one.
    pub fn settle_transcripts(&self) -> Result<()> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let rows = strays(&guard)?;
        if rows.is_empty() {
            return Ok(());
        }
        let hooks = hooks(&guard)?;
        let tx = guard.transaction()?;
        for (id, path, mut list) in rows {
            let now = transcript_id(&path).unwrap_or_default();
            let first = Path::new(&path).with_file_name(format!("{id}.jsonl"));
            let is_there = first.is_file();
            let own = || hooks.iter().filter(|hook| hook.session == id);
            if list.is_empty() {
                // Claude does not always take the session's id.
                if !is_there && !own().any(|hook| hook.names(&id)) {
                    continue;
                }
                list.push(first.to_string_lossy().into_owned());
            }
            let is_a_session = tx
                .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?
                .exists([now])?;
            // They go a day after the session ended. Then the row is believed.
            let is_told = own().any(|hook| hook.begins && hook.names(now));
            if !is_a_session && (!is_told || went_on_in(&hooks, (&id, &list), now)) {
                list.push(path);
            }
            tx.execute_cached(
                "UPDATE sessions SET transcript_path = ?2, earlier_transcripts = ?3 WHERE id = ?1",
                params![id, list.last(), serde_json::json!(list).to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// The Claude sessions whose row names a transcript that is not the one of
/// their id, and that no engine with a list put there: with it and the list.
fn strays(conn: &Connection) -> Result<Vec<(String, String, Vec<String>)>> {
    let mut rows = conn.prepare(
        "SELECT id, transcript_path, COALESCE(earlier_transcripts, '') FROM sessions
          WHERE COALESCE(provider, '') IN ('', 'claude')
            AND transcript_path <> '' AND instr(transcript_path, id || '.jsonl') = 0",
    )?;
    let rows = rows.query_map([], |r| {
        let list: String = r.get(2)?;
        let list = serde_json::from_str(&list).unwrap_or_default();
        Ok((r.get(0)?, r.get(1)?, list))
    })?;
    let mut rows: Vec<(String, String, Vec<String>)> = rows.collect::<rusqlite::Result<_>>()?;
    rows.retain(|(_, path, list)| {
        let mut known = list.iter().map(|path| transcript_id(path));
        !known.any(|known| known == transcript_id(path))
    });
    Ok(rows)
}

/// In the order in which they came.
fn hooks(conn: &Connection) -> Result<Vec<Hook>> {
    let mut rows = conn.prepare(
        "SELECT id, session_id, timestamp, event_type = 'SessionStart',
                COALESCE(json_extract(payload, '$.source'), json_extract(payload, '$.reason'), ''),
                json_extract(payload, '$.transcript_path') AS path
           FROM (SELECT e.id, e.session_id, e.timestamp, e.event_type,
                        CASE WHEN json_valid(e.payload_json) THEN e.payload_json END AS payload
                   FROM sessions s CROSS JOIN events e
                     ON e.session_id = s.id AND e.event_type IN ('SessionStart', 'SessionEnd'))
          WHERE path <> ''",
    )?;
    let rows = rows.query_map([], |r| {
        let hook = Hook {
            session: r.get(1)?,
            at: r.get(2)?,
            begins: r.get(3)?,
            how: r.get(4)?,
            path: r.get(5)?,
        };
        Ok((r.get::<_, i64>(0)?, hook))
    })?;
    let mut hooks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    hooks.sort_by_key(|(id, _)| *id);
    Ok(hooks.into_iter().map(|(_, hook)| hook).collect())
}

/// Whether the session `id` came to the conversation `now` from one in its
/// `list`, by one `/clear` or `/resume` after the other: each time nothing else
/// ended in that folder in those seconds.
fn went_on_in(hooks: &[Hook], (id, list): (&str, &[String]), now: &str) -> bool {
    let mut own: HashSet<&str> = list.iter().filter_map(|path| transcript_id(path)).collect();
    for begun in hooks
        .iter()
        .filter(|hook| hook.begins && hook.session == id)
    {
        let conversation = transcript_id(&begun.path).unwrap_or_default();
        let folder = Path::new(&begun.path).parent();
        let mut ends = hooks.iter().filter(|hook| {
            !hook.begins
                && hook.how == begun.how
                && !hook.names(conversation)
                && Path::new(&hook.path).parent() == folder
                && (-ENDS_BEFORE..=ENDS_LATE).contains(&(hook.at - begun.at))
        });
        let is_own = |end: &Hook| {
            end.session == id && transcript_id(&end.path).is_some_and(|id| own.contains(id))
        };
        if ends.next().is_some_and(is_own) && ends.all(is_own) {
            own.insert(conversation);
        }
    }
    own.contains(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::HookEvent;

    /// What an engine left that kept no list, in one folder.
    struct Left {
        folder: tempfile::TempDir,
        db: Db,
    }

    impl Left {
        /// `sessions` with the conversation that the row of each names.
        fn new(sessions: &[(&str, &str)]) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let db = Db::open(Path::new(":memory:")).unwrap();
            let left = Self { folder, db };
            for (id, now) in sessions {
                let conn = left.db.conn.lock().unwrap();
                let sql = "INSERT INTO sessions (id, name, project, cwd, worktree_path, state,
                                                 created_at, last_event_at, transcript_path)
                           VALUES (?1, 'n', 'p', '/w', '/w', 'idle', 90, 300, ?2)";
                conn.execute(sql, [*id, &left.path(now)]).unwrap();
            }
            left
        }

        fn path(&self, conversation: &str) -> String {
            let path = self.folder.path().join(format!("{conversation}.jsonl"));
            path.to_str().unwrap().to_owned()
        }

        /// Hooks as `(session, at, what, conversation)`: `+source` of a start,
        /// `-reason` of an end.
        fn heard(&self, hooks: &[(&str, i64, &str, &str)]) {
            for (session, at, what, conversation) in hooks {
                let (event, key) = match what.strip_prefix('+') {
                    Some(_) => ("SessionStart", "source"),
                    None => ("SessionEnd", "reason"),
                };
                let path = self.path(conversation);
                let payload = serde_json::json!({ "transcript_path": path, key: what[1..] });
                let event = HookEvent {
                    event: event.into(),
                    session_id: (*session).into(),
                    cwd: Some("/w".into()),
                    timestamp: time::OffsetDateTime::from_unix_timestamp(*at).ok(),
                    payload: payload.as_object().unwrap().clone(),
                };
                self.db.record_event(&event).unwrap();
            }
        }

        /// The conversations of a session, the one it is in last. A second look
        /// changes nothing.
        fn settled(&self, id: &str) -> Vec<String> {
            let look = || {
                self.db.settle_transcripts().unwrap();
                let row = self.db.history_row(id).unwrap().unwrap();
                let all = row.earlier_transcripts.iter().chain(&row.transcript_path);
                let ids = all.filter_map(|path| transcript_id(path));
                ids.map(str::to_owned).collect::<Vec<_>>()
            };
            let first = look();
            assert_eq!(look(), first);
            first
        }
    }

    #[test]
    fn a_terminal_that_was_cleared_alone_is_where_it_was() {
        let left = Left::new(&[("a", "c")]);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("a", 110, "-clear", "a"),
            ("a", 110, "+clear", "b"),
            ("a", 112, "-clear", "b"),
            ("a", 112, "+clear", "c"),
        ]);
        assert_eq!(left.settled("a"), ["a", "c"]);
    }

    #[test]
    fn a_terminal_has_nothing_of_another_that_was_cleared_in_its_folder() {
        for at_once in [false, true] {
            let left = Left::new(&[("a", "a"), ("b", "y")]);
            left.heard(&[
                ("a", 100, "+startup", "a"),
                ("b", 101, "+startup", "b"),
                ("a", 110, "-clear", "a"),
            ]);
            if at_once {
                left.heard(&[("b", 111, "-clear", "b")]);
            }
            left.heard(&[("b", 111, "+clear", "y")]);
            assert_eq!(left.settled("b"), ["b"]);
            assert_eq!(left.settled("a"), ["a"]);
        }
    }

    #[test]
    fn a_terminal_has_nothing_of_a_claude_that_was_begun_by_hand() {
        for cleared in [false, true] {
            let left = Left::new(&[("a", if cleared { "i" } else { "h" })]);
            left.heard(&[("a", 100, "+startup", "a"), ("a", 105, "+startup", "h")]);
            if cleared {
                left.heard(&[("a", 110, "-clear", "h"), ("a", 110, "+clear", "i")]);
            }
            assert_eq!(left.settled("a"), ["a"]);
        }
    }

    #[test]
    fn two_sessions_are_not_in_one_transcript() {
        let left = Left::new(&[("a", "x"), ("x", "x")]);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("a", 110, "-clear", "a"),
            ("a", 110, "+clear", "x"),
        ]);
        assert_eq!(left.settled("a"), ["a"]);
        assert_eq!(left.settled("x"), ["x"]);
    }

    #[test]
    fn a_row_is_believed_where_no_hook_says_otherwise() {
        // Claude did not take the session's id.
        let left = Left::new(&[("a", "p"), ("p", "p")]);
        assert_eq!(left.settled("a"), ["p"]);
        // The hooks are gone.
        let left = Left::new(&[("a", "b")]);
        std::fs::write(left.path("a"), "").unwrap();
        assert_eq!(left.settled("a"), ["a", "b"]);
    }

    #[test]
    fn what_an_engine_with_a_list_knew_stays() {
        let left = Left::new(&[("a", "x"), ("b", "y")]);
        for (id, now) in [("a", "x"), ("b", "b2")] {
            let list = serde_json::json!([left.path(id), left.path(now)]).to_string();
            let conn = left.db.conn.lock().unwrap();
            let sql = "UPDATE sessions SET earlier_transcripts = ?2 WHERE id = ?1";
            conn.execute(sql, [id, &list]).unwrap();
        }
        // Then an engine without one.
        left.heard(&[("a", 150, "-clear", "x"), ("b", 150, "+clear", "y")]);
        assert_eq!(left.settled("a"), ["a", "x"]);
        assert_eq!(left.settled("b"), ["b", "b2"]);
    }
}
