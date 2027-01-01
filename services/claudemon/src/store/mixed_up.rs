//! Where an engine without `earlier_transcripts` left the sessions whose Claude
//! was cleared.
//!
//! Claude has another id then. That engine gave one it did not know to the
//! terminal of the folder that was started last, whoever had cleared, and after
//! a restart it made a session of its own of it and left the terminal's row in
//! the same transcript. What was said there would be in the chat of a session
//! that has nothing to do with it, or in two.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::{CachedStatements, Db};
use crate::session::state::transcript_id;

/// How many seconds before a conversation the one it follows on can have
/// ended.
const ENDS_BEFORE: i64 = 10;

#[derive(PartialEq)]
enum What {
    Begins,
    Ends,
    Prompt,
}

struct Hook {
    session: String,
    at: i64,
    what: What,
    /// The `source` of a start, the `reason` of an end.
    how: String,
    path: String,
}

impl Hook {
    fn conversation(&self) -> &str {
        transcript_id(&self.path).unwrap_or_default()
    }

    /// Whether the Claude that ended a conversation like this can have begun
    /// `next` then, and whether it is known to do so.
    fn goes_on_in(&self, next: &Self) -> (bool, bool) {
        let quits = match self.how.as_str() {
            "logout" | "prompt_input_exit" | "bypass_permissions_disabled" => true,
            "other" => next.how == "startup",
            _ => false,
        };
        let pair = (self.how.as_str(), next.how.as_str());
        let is_known = matches!(
            pair,
            ("clear", "clear") | ("resume", "resume") | ("resume", "fork")
        );
        (!quits, is_known)
    }
}

impl Db {
    /// Take a session back to the last transcript that is known to be its own,
    /// where its row names one that is another session, or that another Claude
    /// began, which gets it. Any other is listed with its first one.
    pub fn settle_transcripts(&self) -> Result<()> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let rows = rows(&guard)?;
        if !rows.iter().any(is_stray) {
            return Ok(());
        }
        let hooks = hooks(&guard)?;
        let of_others = of_others(&hooks, &rows);
        let named = hooks
            .iter()
            .filter(|hook| hook.conversation() == hook.session);
        let named: HashSet<&str> = named.map(|hook| hook.session.as_str()).collect();
        let begins = hooks.iter().enumerate();
        let begins = begins.filter(|(_, hook)| hook.what == What::Begins);
        let began: HashMap<&str, usize> =
            begins.map(|(n, hook)| (hook.conversation(), n)).collect();
        let mut given = Vec::new();
        let tx = guard.transaction()?;
        for (id, path, list) in rows.iter().filter(|row| is_stray(row)) {
            let now = transcript_id(path).unwrap_or_default();
            let mut list = list.clone();
            if list.is_empty() {
                let first = Path::new(path).with_file_name(format!("{id}.jsonl"));
                // Claude does not always take the session's id.
                if !first.is_file() && !named.contains(id.as_str()) {
                    continue;
                }
                list.push(first.to_string_lossy().into_owned());
            }
            let is_a_session = tx
                .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?
                .exists([now])?;
            match of_others.get(&(id.as_str(), now)) {
                _ if is_a_session => {}
                Some(owner) => given.push((*owner, path)),
                None => list.push(path.clone()),
            }
            put_transcripts(&tx, id, &list)?;
        }
        // It would be in no chat at all otherwise.
        for (owner, path) in given {
            let Some((_, now, mut list)) = row_of(&tx, owner)? else {
                continue;
            };
            if list.is_empty() {
                list.push(now);
            }
            list.push(path.clone());
            list.sort_by_key(|path| transcript_id(path).and_then(|id| began.get(id)));
            put_transcripts(&tx, owner, &list)?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// A Claude session: its id, the transcript its row names, and the list of those
/// an engine knew to be its own.
type Row = (String, String, Vec<String>);

/// Whether the row names a transcript that is not the one of its id, and that no
/// engine with a list put there.
fn is_stray((id, path, list): &Row) -> bool {
    let now = transcript_id(path);
    let mut known = list.iter().map(|path| transcript_id(path));
    now != Some(id) && !known.any(|known| known == now)
}

const ROWS: &str = "SELECT id, transcript_path, COALESCE(earlier_transcripts, '') AS list
                      FROM sessions
                     WHERE COALESCE(provider, '') IN ('', 'claude') AND transcript_path <> ''";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let list: String = r.get(2)?;
    let list = serde_json::from_str(&list).unwrap_or_default();
    Ok((r.get(0)?, r.get(1)?, list))
}

/// The sessions that may be [strays](is_stray), and those with a list.
fn rows(conn: &Connection) -> Result<Vec<Row>> {
    let mut rows = conn.prepare(&format!(
        "{ROWS} AND (list <> '' OR instr(transcript_path, id || '.jsonl') = 0)"
    ))?;
    let rows = rows.query_map([], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn row_of(conn: &Connection, id: &str) -> Result<Option<Row>> {
    let mut of = conn.prepare_cached(&format!("{ROWS} AND id = ?1"))?;
    Ok(of.query_row([id], row).optional()?)
}

/// The last of `list` is the one the session is in.
fn put_transcripts(conn: &Connection, id: &str, list: &[String]) -> Result<()> {
    conn.execute_cached(
        "UPDATE sessions SET transcript_path = ?2, earlier_transcripts = ?3 WHERE id = ?1",
        params![id, list.last(), serde_json::json!(list).to_string()],
    )?;
    Ok(())
}

/// The starts and ends in the order in which they came, and the prompts of a
/// session whose row names another transcript than its first.
fn hooks(conn: &Connection) -> Result<Vec<Hook>> {
    let mut rows = conn.prepare(
        "SELECT id, session_id, timestamp, event_type,
                COALESCE(json_extract(payload, '$.source'), json_extract(payload, '$.reason'), ''),
                json_extract(payload, '$.transcript_path') AS path
           FROM (SELECT e.id, e.session_id, e.timestamp, e.event_type,
                        CASE WHEN json_valid(e.payload_json) THEN e.payload_json END AS payload
                   FROM sessions s CROSS JOIN events e
                     ON e.session_id = s.id
                    AND (e.event_type IN ('SessionStart', 'SessionEnd')
                         OR e.event_type = 'UserPromptSubmit'
                            AND instr(s.transcript_path, s.id || '.jsonl') = 0))
          WHERE path <> ''",
    )?;
    let rows = rows.query_map([], |r| {
        let hook = Hook {
            session: r.get(1)?,
            at: r.get(2)?,
            what: match r.get_ref(3)?.as_str()? {
                "SessionStart" => What::Begins,
                "SessionEnd" => What::Ends,
                _ => What::Prompt,
            },
            how: r.get(4)?,
            path: r.get(5)?,
        };
        Ok((r.get::<_, i64>(0)?, hook))
    })?;
    let mut hooks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    hooks.sort_by_key(|(id, _)| *id);
    Ok(hooks.into_iter().map(|(_, hook)| hook).collect())
}

/// The sessions with the conversations under their hooks that another Claude
/// began, and that one's session, which for one begun by hand can be none. Only
/// what speaks for that counts: hooks can be missing, or say what no Claude said
/// so far, and a terminal alone in its folder went on.
fn of_others<'a>(hooks: &'a [Hook], rows: &'a [Row]) -> HashMap<(&'a str, &'a str), &'a str> {
    let mut of_others = HashMap::new();
    // Whose a conversation is, as far as it was heard.
    let mut whose = HashMap::new();
    for row in rows {
        let (id, _, list) = row;
        let known = list.iter().filter_map(|path| transcript_id(path));
        let known = known.chain(is_stray(row).then_some(id.as_str()));
        whose.extend(known.map(|known| (known, id.as_str())));
    }
    // The one a session is in, where no end was heard of the one before.
    let mut unsure = HashMap::new();
    // The ends that a start was found for.
    let mut answered = HashSet::new();
    for (n, hook) in hooks.iter().enumerate() {
        let (id, conversation) = (hook.session.as_str(), hook.conversation());
        match hook.what {
            What::Begins => {}
            What::Prompt if whose.get(conversation) == Some(&id) => {
                // It never left: that is another Claude.
                if let Some(other) = unsure.get(id).filter(|other| **other != conversation) {
                    whose.insert(*other, *other);
                    of_others.insert((id, *other), *other);
                    unsure.remove(id);
                }
                continue;
            }
            _ => continue,
        }
        let ends = ends_before(hooks, n, &answered);
        let starts = hook.how == "startup";
        let is_known = match whose.get(conversation) {
            Some(owner) => *owner == id,
            None => conversation == id && starts,
        };
        let is_of = |end: &usize| whose.get(hooks[*end].conversation()).copied();
        let its = ends.iter().find(|end| is_of(end) == Some(id));
        // Where more than one ended, or nobody heard whose it was that did, it
        // cannot be told.
        let owner = match ends[..] {
            _ if starts => Some(conversation),
            [end] => is_of(&end),
            _ => None,
        };
        match owner {
            Some(owner) if !is_known && its.is_none() => {
                whose.insert(conversation, owner);
                of_others.insert((id, conversation), owner);
            }
            _ => {
                unsure.remove(id);
                if !is_known && ends.is_empty() {
                    unsure.insert(id, conversation);
                }
                whose.insert(conversation, id);
                of_others.remove(&(id, conversation));
            }
        }
        if let Some(end) = its.or(ends.first().filter(|_| !starts && ends.len() == 1)) {
            answered.insert(*end);
        }
    }
    of_others
}

/// The ends of which one may be of the Claude that the hook `n` is of, when it
/// began another conversation in that folder.
fn ends_before(hooks: &[Hook], n: usize, answered: &HashSet<usize>) -> Vec<usize> {
    let next = &hooks[n];
    let fits = |end: &usize| {
        let hook = &hooks[*end];
        hook.what == What::Ends
            && !answered.contains(end)
            && hook.conversation() != next.conversation()
            && Path::new(&hook.path).parent() == Path::new(&next.path).parent()
            && hook.goes_on_in(next).0
    };
    let before = (0..n).rev();
    let before = before.take_while(|end| next.at - hooks[*end].at <= ENDS_BEFORE);
    let mut ends: Vec<_> = before.filter(fits).collect();
    let is_known = |end: &usize| hooks[*end].goes_on_in(next).1;
    if ends.iter().any(is_known) {
        ends.retain(is_known);
    }
    ends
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
        /// `-reason` of an end, `?` of a prompt, nothing of one that was not
        /// heard.
        fn heard(&self, hooks: &[(&str, i64, &str, &str)]) {
            for (session, at, what, conversation) in hooks {
                let (event, key) = match what.chars().next() {
                    Some('+') => ("SessionStart", "source"),
                    Some('-') => ("SessionEnd", "reason"),
                    Some(_) => ("UserPromptSubmit", "prompt"),
                    None => continue,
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

    /// What Claude says as it goes on, what it may say one day, and what was
    /// not heard.
    #[test]
    fn a_terminal_alone_in_its_folder_is_where_it_was_whatever_it_said() {
        let ends = [
            "-clear",
            "-resume",
            "-other",
            "-logout",
            "-prompt_input_exit",
            "-bypass_permissions_disabled",
            "-new",
            "-",
            "",
        ];
        let starts = ["+clear", "+resume", "+fork", "+compact", "+new", "+", ""];
        for end in ends {
            for start in starts {
                let left = Left::new(&[("a", "b")]);
                left.heard(&[
                    ("a", 100, "+startup", "a"),
                    ("a", 105, "?", "a"),
                    ("a", 110, end, "a"),
                    ("a", 110, start, "b"),
                    ("a", 115, "?", "b"),
                ]);
                assert_eq!(left.settled("a"), ["a", "b"], "{end} {start}");
            }
        }
        for end in ["-clear", "-resume", "-new"] {
            let left = Left::new(&[("a", "b")]);
            left.heard(&[("a", 100, "+startup", "a"), ("a", 110, end, "a")]);
            left.heard(&[("a", 110, "+startup", "b")]);
            assert_eq!(left.settled("a"), ["a", "b"], "{end}");
        }
    }

    #[test]
    fn a_terminal_is_where_it_was_when_another_ended_that_did_not_go_on_there() {
        // It quit, went on in a conversation that is known, or was cleared
        // only after that.
        let quit = &[("b", 109, "-prompt_input_exit", "b")][..];
        let killed = &[("b", 109, "-other", "b")][..];
        let known = &[("b", 109, "-clear", "b"), ("b", 109, "+clear", "y")][..];
        let later = &[("b", 111, "-clear", "b"), ("y", 111, "+clear", "y")][..];
        for (before, after) in [
            (quit, &[][..]),
            (killed, &[]),
            (known, &[]),
            (&[], quit),
            (&[], later),
        ] {
            let left = Left::new(&[("b", "b"), ("y", "y"), ("a", "c")]);
            left.heard(&[("b", 90, "+startup", "b"), ("a", 100, "+startup", "a")]);
            left.heard(before);
            left.heard(&[("a", 110, "-clear", "a"), ("a", 110, "+clear", "c")]);
            left.heard(after);
            assert_eq!(left.settled("a"), ["a", "c"]);
        }
    }

    #[test]
    fn a_terminal_that_goes_on_where_it_was_did_not_go_on_elsewhere() {
        for (goes_on, known) in [(false, &["a", "h"][..]), (true, &["a"])] {
            let left = Left::new(&[("a", "h")]);
            left.heard(&[("a", 100, "+startup", "a"), ("a", 105, "+resume", "h")]);
            if goes_on {
                left.heard(&[("a", 110, "?", "a"), ("a", 120, "?", "h")]);
            }
            assert_eq!(left.settled("a"), known);
        }
    }

    #[test]
    fn a_terminal_has_nothing_of_another_that_was_cleared_in_its_folder() {
        let left = Left::new(&[("a", "a"), ("b", "y")]);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("b", 101, "+startup", "b"),
            ("a", 110, "-clear", "a"),
            ("b", 111, "+clear", "y"),
        ]);
        assert_eq!(left.settled("b"), ["b"]);
        assert_eq!(left.settled("a"), ["a", "y"]);
    }

    #[test]
    fn what_is_taken_from_a_terminal_is_where_it_was_said() {
        // It is in there still, or went back to its first.
        for (then, now, known) in [
            (None, "b", ["b", "y"]),
            (Some(("+resume", "b")), "b", ["y", "b"]),
        ] {
            let left = Left::new(&[("b", now), ("c", "y")]);
            left.heard(&[
                ("b", 100, "+startup", "b"),
                ("c", 101, "+startup", "c"),
                ("b", 110, "-clear", "b"),
                ("c", 110, "+clear", "y"),
            ]);
            if let Some((start, to)) = then {
                left.heard(&[("c", 120, "-resume", "y"), ("b", 120, start, to)]);
            }
            assert_eq!(left.settled("c"), ["c"]);
            assert_eq!(left.settled("b"), known);
        }
    }

    #[test]
    fn a_row_is_believed_where_it_cannot_be_told_who_began_it() {
        let left = Left::new(&[("a", "a"), ("b", "b"), ("c", "x"), ("y", "y")]);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("b", 101, "+startup", "b"),
            ("c", 102, "+startup", "c"),
            ("a", 110, "-clear", "a"),
            ("b", 110, "-clear", "b"),
            ("c", 110, "+clear", "x"),
            ("y", 110, "+clear", "y"),
        ]);
        assert_eq!(left.settled("c"), ["c", "x"]);
    }

    #[test]
    fn two_terminals_that_are_cleared_one_after_the_other_are_where_they_were() {
        for apart in 0..15 {
            for at_once in [false, true] {
                let left = Left::new(&[("a", "a2"), ("b", "b2")]);
                left.heard(&[("a", 90, "+startup", "a"), ("b", 91, "+startup", "b")]);
                let mut hooks = [
                    ("a", 100, "-clear", "a"),
                    ("a", 100, "+clear", "a2"),
                    ("b", 100 + apart, "-clear", "b"),
                    ("b", 100 + apart, "+clear", "b2"),
                ];
                // Both have ended before either begins: it cannot be told.
                if at_once {
                    hooks.swap(1, 2);
                }
                left.heard(&hooks);
                assert_eq!(left.settled("a"), ["a", "a2"], "{apart} {at_once}");
                assert_eq!(left.settled("b"), ["b", "b2"], "{apart} {at_once}");
            }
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

    /// What it went on in then is a session of its own, and so are its hooks.
    #[test]
    fn a_terminal_that_was_cleared_after_a_restart_of_that_engine_is_where_it_was() {
        let sessions = [("a", "d"), ("b", "b"), ("c", "c")];
        let left = Left::new(&sessions);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("a", 110, "-clear", "a"),
            ("a", 110, "+clear", "b"),
            ("b", 210, "-clear", "b"),
            ("c", 210, "+clear", "c"),
            ("c", 220, "-clear", "c"),
            ("a", 220, "+clear", "d"),
        ]);
        assert_eq!(left.settled("a"), ["a", "d"]);
    }

    #[test]
    fn a_row_is_believed_where_it_was_not_heard_who_ended() {
        let left = Left::new(&[("a", "c"), ("b", "b")]);
        left.heard(&[
            ("a", 100, "+startup", "a"),
            ("a", 110, "-clear", "a"),
            ("b", 210, "-clear", "b"),
            ("a", 210, "+clear", "c"),
        ]);
        assert_eq!(left.settled("a"), ["a", "c"]);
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
        assert_eq!(left.settled("b"), ["b", "b2"]);
        assert_eq!(left.settled("a"), ["a", "x", "y"]);
    }
}
