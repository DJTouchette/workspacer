//! Lookout notes: the judgments the Lookout keeps across conversations and
//! Providers, in the hub's `memory.db` ([`MemoryDb`]). The hub is the only
//! writer; what an earlier hub kept in [`JSON_FILE`] is taken over.
//!
//! Append-only with supersede: a replacement is a new note naming the one it
//! supersedes; nothing is edited in place. Forgetting tombstones a note
//! (`forgottenAt`). Two live notes with the same `key` are both kept and
//! reported as a conflict, never resolved by last-writer-wins. Every note
//! carries who wrote it (`by: {sessionId, provider, model}`), taken from the
//! writer's session row, never from the caller.
//!
//! Each note has a kind: `preference` (how the user likes to work and to be
//! talked to), `decision`, `promise` (something the Lookout committed to do
//! or tell the user, resolved by superseding or forgetting it), `watch` and
//! `fact`. A note written before kinds were required, or with a kind this
//! build does not know, loads as a generic `note`. A note the hub proposed
//! itself when a conversation was reset carries `origin: "capturedAtReset"`
//! (see [`super::memory`]); the Lookout's own notes carry none.
use super::events::clip;
use crate::services::workspace::memory_db::{self, MemoryDb, files};
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Longest note text, in characters.
pub const MAX_TEXT: usize = 2_000;
/// Longest key and project, in characters.
pub const MAX_KEY: usize = 200;
pub const MAX_PROJECT: usize = 1_000;
/// Upper bound on live notes: a new note past it is refused.
pub const MAX_LIVE: usize = 2_000;
/// Upper bound on stored notes, live or not; past it the oldest dead
/// (superseded or forgotten) notes go first.
pub const MAX_STORED: usize = 5_000;
/// The characters one recall returns at most (text, key and project).
pub const RECALL_BUDGET: usize = 12_000;
/// The kinds `lookout.note` accepts.
pub const KINDS: [&str; 5] = ["fact", "preference", "decision", "promise", "watch"];
/// The kind a note without one (or with an unknown one) loads as.
pub const GENERIC: &str = "note";
/// The origin of a note the hub captured when a conversation was reset.
pub const CAPTURED_AT_RESET: &str = "capturedAtReset";

fn generic() -> String {
    GENERIC.to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct By {
    pub session_id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    #[serde(default = "generic")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub text: String,
    pub at: i64,
    pub by: By,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgotten_at: Option<i64>,
    /// Who proposed it, when not the Lookout itself: `capturedAtReset` for
    /// a note the hub's summary model proposed at a reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// A note the summary model proposed at a reset, already checked (see
/// `memory::parse_capture`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captured {
    pub kind: String,
    pub key: String,
    pub text: String,
}

/// `lookout.note` parameters.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NoteInput {
    pub kind: Option<String>,
    pub key: Option<String>,
    pub text: Option<String>,
    pub supersedes: Option<String>,
    pub project: Option<String>,
}

fn optional(value: Option<&str>, max: usize, name: &str) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if value.chars().count() > max || value.chars().any(char::is_control) {
        bail!("lookout.note: {name} must be at most {max} characters on one line");
    }
    Ok(Some(value.to_owned()))
}

/// The words a topic or question is matched by: lowercase, two or more
/// characters, at most 32 of them.
pub fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect();
    out.sort();
    out.dedup();
    out.truncate(32);
    out
}

/// The file hubs before `memory.db` kept these notes in.
pub const JSON_FILE: &str = "lookout-notes.json";

const INDEX: &str = "lookout_index";
/// Where the ids of notes that [`trim`] dropped are kept.
const GONE: &str = "trimmed lookout notes";
const COLUMNS: &str = "id, kind, key, text, at, session_id, provider, model, supersedes, project, forgotten_at, origin";
/// Neither forgotten nor superseded by a note that is not forgotten.
const LIVE: &str = "forgotten_at IS NULL AND NOT EXISTS (SELECT 1 FROM lookout_notes later
    WHERE later.supersedes = lookout_notes.id AND later.forgotten_at IS NULL)";

fn note_row(row: &Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: row.get(0)?,
        kind: row.get(1)?,
        key: row.get(2)?,
        text: row.get(3)?,
        at: row.get(4)?,
        by: By {
            session_id: row.get(5)?,
            provider: row.get(6)?,
            model: row.get(7)?,
        },
        supersedes: row.get(8)?,
        project: row.get(9)?,
        forgotten_at: row.get(10)?,
        origin: row.get(11)?,
    })
}

/// The notes `which` selects, newest first.
fn select(conn: &Connection, which: &str, with: impl rusqlite::Params) -> Result<Vec<Note>> {
    let mut notes = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM lookout_notes WHERE {which} ORDER BY at DESC, id DESC"
    ))?;
    let notes = notes.query_map(with, note_row)?;
    Ok(notes.collect::<rusqlite::Result<_>>()?)
}

/// What a note is searched by.
fn searched(note: &Note) -> String {
    memory_db::folded(&[
        note.key.as_deref(),
        Some(&note.text),
        note.project.as_deref(),
    ])
}

fn insert(conn: &Connection, note: &Note) -> Result<()> {
    conn.prepare_cached(&format!(
        "INSERT INTO lookout_notes ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
    ))?
    .execute(params![
        note.id,
        note.kind,
        note.key,
        note.text,
        note.at,
        note.by.session_id,
        note.by.provider,
        note.by.model,
        note.supersedes,
        note.project,
        note.forgotten_at,
        note.origin
    ])?;
    match note.forgotten_at {
        None => memory_db::index(conn, INDEX, conn.last_insert_rowid(), &searched(note)),
        Some(_) => Ok(()),
    }
}

/// Tombstone the note `id`, which then cannot be found.
fn tombstone(conn: &Connection, id: &str, at: i64) -> Result<()> {
    let n: Option<i64> = conn
        .prepare_cached(
            "UPDATE lookout_notes SET forgotten_at = ?2
              WHERE id = ?1 AND forgotten_at IS NULL RETURNING n",
        )?
        .query_row(params![id, at], |r| r.get(0))
        .optional()?;
    n.map_or(Ok(()), |n| memory_db::unindex(conn, INDEX, n))
}

fn live_count(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached(&format!("SELECT COUNT(*) FROM lookout_notes WHERE {LIVE}"))?
        .query_row([], |r| r.get(0))?)
}

/// Drop the oldest dead notes past [`MAX_STORED`].
fn trim(conn: &Connection) -> Result<()> {
    let stored: i64 = conn
        .prepare_cached("SELECT COUNT(*) FROM lookout_notes")?
        .query_row([], |r| r.get(0))?;
    let excess = stored - MAX_STORED as i64;
    if excess <= 0 {
        return Ok(());
    }
    let oldest: Vec<(i64, String)> = conn
        .prepare_cached(&format!(
            "SELECT n, id FROM lookout_notes WHERE NOT ({LIVE}) ORDER BY at, id LIMIT ?1"
        ))?
        .query_map([excess], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (n, id) in oldest {
        files::gone(conn, GONE, &id)?;
        memory_db::unindex(conn, INDEX, n)?;
        conn.prepare_cached("DELETE FROM lookout_notes WHERE n = ?1")?
            .execute([n])?;
    }
    Ok(())
}

/// [`JSON_FILE`] as it is taken in.
const JSON: files::Reader = files::Reader {
    look: |value| match value.is_object() {
        true => files::Look::Good,
        false => files::Look::Damaged("it has no notes".into()),
    },
    ids: |value| {
        json_notes(value)
            .filter_map(read_note)
            .map(|note| note.id)
            .collect()
    },
    merge,
    // Forgotten there too, by this file's rule: a tombstone.
    settle: Some(|conn, value, seen| {
        let mut changed = false;
        for note in value["notes"].as_array_mut().into_iter().flatten() {
            let Some(id) = note["id"].as_str().filter(|id| seen.ever.contains(*id)) else {
                continue;
            };
            if !note["forgottenAt"].is_null() {
                continue;
            }
            let forgotten: Option<i64> = conn
                .prepare_cached("SELECT forgotten_at FROM lookout_notes WHERE id = ?1")?
                .query_row([id], |r| r.get(0))
                .optional()?
                .flatten();
            if let Some(at) = forgotten {
                note["forgottenAt"] = at.into();
                changed = true;
            }
        }
        Ok(changed)
    }),
    restore,
};

/// Add the notes of the backup `from`. One that was forgotten there comes too:
/// it says so, and what it replaced stays replaced.
fn restore(
    conn: &Connection,
    from: &Connection,
    restored: &mut memory_db::backup::Restored,
) -> Result<()> {
    let live: BTreeSet<String> = select(from, LIVE, [])?
        .into_iter()
        .map(|note| note.id)
        .collect();
    let mut gone = files::seen(conn, JSON_FILE)?.ever;
    gone.extend(files::seen(conn, GONE)?.ever);
    let mut kept = live_count(conn)?;
    // Newest first, so what replaced a note is there before it.
    for note in select(from, "TRUE", [])? {
        let counts = u64::from(live.contains(&note.id));
        let known = conn
            .prepare_cached("SELECT 1 FROM lookout_notes WHERE id = ?1")?
            .exists([&note.id])?;
        // Without what replaced it, it would be taken for what holds now.
        let is_outdated = counts == 0
            && note.forgotten_at.is_none()
            && !conn
                .prepare_cached(
                    "SELECT 1 FROM lookout_notes WHERE supersedes = ?1 AND forgotten_at IS NULL",
                )?
                .exists([&note.id])?;
        if known || gone.contains(&note.id) {
            restored.there += counts;
        } else if is_outdated {
        } else if counts > 0 && kept >= MAX_LIVE as i64 {
            restored.left_out += 1;
        } else {
            insert(conn, &note)?;
            restored.added += counts;
            kept += counts as i64;
        }
    }
    trim(conn)
}

fn read_note(note: &Value) -> Option<Note> {
    Note::deserialize(note)
        .ok()
        .filter(|note| !note.id.is_empty() && !note.text.trim().is_empty())
}

fn json_notes(value: &Value) -> impl Iterator<Item = &Value> {
    value["notes"].as_array().into_iter().flatten()
}

/// Notes are only ever added and tombstoned, so that is what an earlier hub
/// can have done since. One this hub saw there before and no longer has was
/// trimmed here.
fn merge(conn: &Connection, value: &Value, seen: &files::Seen) -> Result<files::Merged> {
    let mut merged = files::Merged::default();
    for note in json_notes(value) {
        let Some(mut note) = read_note(note) else {
            merged.unread += 1;
            continue;
        };
        let known = conn
            .prepare_cached("SELECT 1 FROM lookout_notes WHERE id = ?1")?
            .exists([&note.id])?;
        if known {
            if let Some(at) = note.forgotten_at {
                tombstone(conn, &note.id, at)?;
            }
            continue;
        }
        if seen.ever.contains(&note.id) {
            continue;
        }
        note.text = clip(&note.text, MAX_TEXT);
        if !KINDS.contains(&note.kind.as_str()) {
            note.kind = generic();
        }
        note.origin = note.origin.filter(|o| o == CAPTURED_AT_RESET);
        insert(conn, &note)?;
    }
    Ok(merged)
}

/// The Lookout's notes in the database.
pub struct Notes {
    db: Arc<MemoryDb>,
}

impl Notes {
    /// The notes in `db`, those of an earlier hub among them.
    pub fn open(db: Arc<MemoryDb>) -> Self {
        db.take_in(files::Source::new(JSON_FILE, JSON));
        Self { db }
    }

    fn read<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.db.has_taken_in(JSON_FILE)?;
        self.db.read(read)
    }

    fn write<T>(&self, change: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.db.has_taken_in(JSON_FILE)?;
        self.db.write(change)
    }

    /// What is wrong with what is kept of the user, if anything.
    pub fn problem(&self) -> Option<String> {
        self.db.problem(&[JSON_FILE, super::memory::MEMORY_FILE])
    }

    /// The live notes `which` selects, newest first: none while they cannot be
    /// read ([`Self::problem`] says so).
    fn live_where(&self, which: &str, with: impl rusqlite::Params) -> Vec<Note> {
        self.read(|conn| select(conn, &format!("{LIVE} AND ({which})"), with))
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "lookout: the notes cannot be read");
                Vec::new()
            })
    }

    /// Live notes: neither forgotten nor superseded by a live note. Newest
    /// first.
    pub fn live(&self) -> Vec<Note> {
        self.live_where("TRUE", [])
    }

    /// Add a note written by `by`.
    pub fn add(&self, input: &NoteInput, by: By, id: String, now: i64) -> Result<Note> {
        let kind = input.kind.as_deref().unwrap_or("").trim();
        if !KINDS.contains(&kind) {
            bail!("lookout.note: kind must be one of fact, preference, decision, promise, watch");
        }
        let text = input.text.as_deref().unwrap_or("").trim();
        if text.is_empty() {
            bail!("lookout.note requires {{ kind, text }}");
        }
        if text.chars().count() > MAX_TEXT {
            bail!("lookout.note: text must be at most {MAX_TEXT} characters");
        }
        let key = optional(input.key.as_deref(), MAX_KEY, "key")?;
        let project = optional(input.project.as_deref(), MAX_PROJECT, "project")?;
        let supersedes = optional(input.supersedes.as_deref(), 200, "supersedes")?;
        let note = Note {
            id,
            kind: kind.to_owned(),
            key,
            text: text.to_owned(),
            at: now,
            by,
            supersedes,
            project,
            forgotten_at: None,
            origin: None,
        };
        self.write(|conn| {
            match &note.supersedes {
                Some(old) => {
                    if select(conn, &format!("id = ?1 AND {LIVE}"), [old])?.is_empty() {
                        bail!("lookout.note: supersedes must name a live note");
                    }
                }
                None => {
                    if live_count(conn)? >= MAX_LIVE as i64 {
                        bail!(
                            "lookout.note: {MAX_LIVE} live notes is the limit; supersede or forget one first"
                        );
                    }
                }
            }
            insert(conn, &note)?;
            trim(conn)
        })?;
        Ok(note)
    }

    /// Tombstone the live notes matching every given selector. Returns how
    /// many were forgotten.
    pub fn forget(
        &self,
        id: Option<&str>,
        by_session: Option<&str>,
        by_provider: Option<&str>,
        now: i64,
    ) -> Result<usize> {
        fn blank(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|v| !v.is_empty())
        }
        let (id, by_session, by_provider) = (blank(id), blank(by_session), blank(by_provider));
        if id.is_none() && by_session.is_none() && by_provider.is_none() {
            bail!("lookout.forget requires {{ id }}, {{ bySession }} or {{ byProvider }}");
        }
        let forgotten = self.write(|conn| {
            let notes = select(
                conn,
                &format!(
                    "{LIVE} AND (?1 IS NULL OR id = ?1) AND (?2 IS NULL OR session_id = ?2)
                       AND (?3 IS NULL OR provider = ?3)"
                ),
                params![id, by_session, by_provider],
            )?;
            for note in &notes {
                tombstone(conn, &note.id, now)?;
            }
            Ok(notes.len())
        })?;
        if forgotten > 0 {
            self.db.settle_files();
        }
        Ok(forgotten)
    }

    /// Live notes of `kind`, newest first.
    pub fn of_kind(&self, kind: &str) -> Vec<Note> {
        self.live_where("kind = ?1", [kind])
    }

    /// The keys of the live notes of one of `kinds` that belong to no
    /// project (the ones a capture may replace), newest first, each once.
    pub fn keys_of(&self, kinds: &[&str]) -> Vec<String> {
        let mut seen = BTreeSet::new();
        self.live_where("project IS NULL AND key IS NOT NULL", [])
            .into_iter()
            .filter(|n| kinds.contains(&n.kind.as_str()))
            .filter_map(|n| n.key)
            .filter(|k| seen.insert(k.clone()))
            .collect()
    }

    /// Save notes the hub captured at a reset (already validated): each is
    /// marked `capturedAtReset` and written by `by`. Only a live note of the
    /// same kind and key that belongs to no project is matched: one with the
    /// same text (ignoring case and spaces) drops the proposal as a
    /// duplicate, one with other text is superseded (the newest such note).
    /// A note of another kind, or a project's, is never replaced. Never past
    /// [`MAX_LIVE`]. Returns the notes saved.
    pub fn capture(&self, proposed: &[Captured], by: &By, now: i64) -> Result<Vec<Note>> {
        fn same(a: &str, b: &str) -> bool {
            let words = |t: &str| {
                t.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            };
            words(a) == words(b)
        }
        self.write(|conn| {
            let mut saved = Vec::new();
            for (index, proposal) in proposed.iter().enumerate() {
                let previous = select(
                    conn,
                    &format!("{LIVE} AND key = ?1 AND kind = ?2 AND project IS NULL"),
                    [&proposal.key, &proposal.kind],
                )?
                .into_iter()
                .next();
                if let Some(previous) = &previous
                    && same(&previous.text, &proposal.text)
                {
                    continue;
                }
                if previous.is_none() && live_count(conn)? >= MAX_LIVE as i64 {
                    continue;
                }
                let note = Note {
                    id: uuid::Uuid::new_v4().to_string(),
                    kind: proposal.kind.clone(),
                    key: Some(proposal.key.clone()),
                    text: proposal.text.clone(),
                    // In order, newest last.
                    at: now + index as i64,
                    by: by.clone(),
                    supersedes: previous.map(|previous| previous.id),
                    project: None,
                    forgotten_at: None,
                    origin: Some(CAPTURED_AT_RESET.to_owned()),
                };
                insert(conn, &note)?;
                saved.push(note);
            }
            trim(conn)?;
            Ok(saved)
        })
    }

    /// Live notes matching `topic` (any of its words in the key, text or
    /// project) and `project` (the same project, or none), newest first,
    /// within `budget` characters. `conflicts` groups the live notes that
    /// share a key with a returned note.
    pub fn recall(
        &self,
        topic: Option<&str>,
        project: Option<&str>,
        budget: usize,
    ) -> Result<Value> {
        let words = words(topic.unwrap_or(""));
        let project = project.map(str::trim).filter(|p| !p.is_empty());
        self.read(|conn| {
            const IN_PROJECT: &str = "(?1 IS NULL OR project IS NULL OR project = ?1)";
            let found = match memory_db::any_of(&words) {
                Some(any) => select(
                    conn,
                    &format!(
                        "{LIVE} AND {IN_PROJECT}
                         AND n IN (SELECT rowid FROM {INDEX} WHERE {INDEX} MATCH ?2)"
                    ),
                    params![project, any],
                )?,
                None => select(conn, &format!("{LIVE} AND {IN_PROJECT}"), [project])?,
            };
            let mut used = 0usize;
            let mut notes = Vec::new();
            let mut truncated = false;
            for note in found {
                let text = searched(&note);
                if !words.is_empty() && !words.iter().any(|w| text.contains(w)) {
                    continue;
                }
                let size = note.text.chars().count()
                    + note.key.as_deref().map_or(0, |k| k.chars().count())
                    + note.project.as_deref().map_or(0, |p| p.chars().count());
                if used + size > budget {
                    truncated = true;
                    continue;
                }
                used += size;
                notes.push(note);
            }
            let mut by_key: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for key in notes.iter().filter_map(|n| n.key.as_deref()) {
                if !by_key.contains_key(key) {
                    let same = select(conn, &format!("key = ?1 AND {LIVE}"), [key])?;
                    by_key.insert(key, same.into_iter().map(|n| n.id).collect());
                }
            }
            let conflicts: Vec<Value> = by_key
                .into_iter()
                .filter(|(_, ids)| ids.len() > 1)
                .map(|(key, ids)| json!({"key": key, "ids": ids}))
                .collect();
            Ok(json!({"notes": notes, "conflicts": conflicts, "truncated": truncated}))
        })
    }

    /// Notes of their own holding `value`, as an earlier hub wrote it.
    #[cfg(test)]
    pub fn load(value: &Value) -> Self {
        let notes = Self::default();
        notes
            .write(|conn| merge(conn, value, &files::Seen::default()))
            .unwrap();
        notes
    }

    /// Every note, oldest first.
    #[cfg(test)]
    pub fn to_value(&self) -> Value {
        let mut all = self.read(|conn| select(conn, "TRUE", [])).unwrap();
        all.reverse();
        json!({"notes": all})
    }
}

#[cfg(test)]
impl Default for Notes {
    fn default() -> Self {
        Self::open(MemoryDb::in_memory())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by(session: &str, provider: &str) -> By {
        By {
            session_id: session.into(),
            provider: provider.into(),
            model: None,
        }
    }

    fn input(kind: &str, key: Option<&str>, text: &str) -> NoteInput {
        NoteInput {
            kind: Some(kind.into()),
            key: key.map(Into::into),
            text: Some(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn supersede_replaces_and_a_shared_key_is_a_conflict() {
        let notes = Notes::default();
        let first = notes
            .add(
                &input("preference", Some("tests"), "Use Codex for tests"),
                by("l1", "claude"),
                "n1".into(),
                1,
            )
            .unwrap();
        let mut replace = input("preference", Some("tests"), "Use Claude for tests");
        replace.supersedes = Some(first.id.clone());
        notes
            .add(&replace, by("l1", "claude"), "n2".into(), 2)
            .unwrap();
        let recalled = notes.recall(None, None, RECALL_BUDGET).unwrap();
        assert_eq!(recalled["notes"].as_array().unwrap().len(), 1);
        assert_eq!(recalled["notes"][0]["id"], "n2");
        assert_eq!(recalled["conflicts"], json!([]));
        // A second writer on the same key, without superseding: both stay.
        notes
            .add(
                &input("preference", Some("tests"), "Never run tests"),
                by("l2", "codex"),
                "n3".into(),
                3,
            )
            .unwrap();
        let recalled = notes.recall(Some("tests"), None, RECALL_BUDGET).unwrap();
        assert_eq!(recalled["notes"][0]["id"], "n3", "newest first");
        assert_eq!(
            recalled["conflicts"],
            json!([{"key": "tests", "ids": ["n3", "n2"]}])
        );
        // Superseding a note that is no longer live is refused.
        let mut stale = input("fact", None, "x");
        stale.supersedes = Some("n1".into());
        assert!(
            notes
                .add(&stale, by("l1", "claude"), "n4".into(), 4)
                .is_err()
        );
    }

    #[test]
    fn validation_bounds_every_field() {
        let notes = Notes::default();
        let who = || by("l", "claude");
        assert!(
            notes
                .add(&input("rumour", None, "x"), who(), "a".into(), 1)
                .is_err()
        );
        assert!(
            notes
                .add(&input("fact", None, "  "), who(), "a".into(), 1)
                .is_err()
        );
        let long = "x".repeat(MAX_TEXT + 1);
        assert!(
            notes
                .add(&input("fact", None, &long), who(), "a".into(), 1)
                .is_err()
        );
        let key = "k".repeat(MAX_KEY + 1);
        assert!(
            notes
                .add(&input("fact", Some(&key), "x"), who(), "a".into(), 1)
                .is_err()
        );
        assert!(
            notes
                .add(&input("fact", Some("a\nb"), "x"), who(), "a".into(), 1)
                .is_err()
        );
        for i in 0..MAX_LIVE {
            notes
                .add(&input("fact", None, "x"), who(), format!("n{i}"), i as i64)
                .unwrap();
        }
        assert!(
            notes
                .add(&input("fact", None, "x"), who(), "over".into(), 9)
                .is_err()
        );
        // Superseding stays possible at the cap.
        let mut replace = input("fact", None, "y");
        replace.supersedes = Some("n0".into());
        assert!(notes.add(&replace, who(), "swap".into(), 9).is_ok());
    }

    #[test]
    fn forget_tombstones_by_id_session_or_provider() {
        let notes = Notes::default();
        notes
            .add(&input("fact", None, "a"), by("s1", "claude"), "a".into(), 1)
            .unwrap();
        notes
            .add(&input("fact", None, "b"), by("s1", "codex"), "b".into(), 2)
            .unwrap();
        notes
            .add(&input("fact", None, "c"), by("s2", "codex"), "c".into(), 3)
            .unwrap();
        assert!(notes.forget(None, None, None, 4).is_err());
        assert_eq!(notes.forget(None, None, Some("codex"), 4).unwrap(), 2);
        assert_eq!(notes.forget(Some("a"), None, None, 5).unwrap(), 1);
        assert_eq!(notes.forget(Some("a"), None, None, 5).unwrap(), 0);
        assert!(notes.live().is_empty());
        // Tombstones survive a reload.
        let reloaded = Notes::load(&notes.to_value());
        assert!(reloaded.live().is_empty());
    }

    #[test]
    fn kinds_round_trip_and_notes_without_one_still_load() {
        let notes = Notes::default();
        for (i, kind) in KINDS.iter().enumerate() {
            notes
                .add(
                    &input(kind, Some(kind), "x"),
                    by("l", "claude"),
                    format!("n{i}"),
                    i as i64,
                )
                .unwrap();
        }
        let reloaded = Notes::load(&notes.to_value());
        let kinds: BTreeSet<String> = reloaded.live().into_iter().map(|n| n.kind).collect();
        assert_eq!(kinds, KINDS.map(str::to_owned).into_iter().collect());
        assert_eq!(reloaded.of_kind("promise").len(), 1);
        // A note from before kinds were required, and one of a kind this
        // build does not know, load as generic notes.
        let legacy = json!({"version": 3, "notes": [
            {"id": "old", "text": "The user is on holiday in May", "at": 1,
             "by": {"sessionId": "l", "provider": "claude"}},
            {"id": "odd", "kind": "rumour", "text": "y", "at": 2,
             "by": {"sessionId": "l", "provider": "claude"}, "origin": "elsewhere"}
        ]});
        let loaded = Notes::load(&legacy);
        let live = loaded.live();
        assert_eq!(live.len(), 2);
        assert!(live.iter().all(|n| n.kind == GENERIC));
        // An origin this build does not know is not kept.
        assert!(live.iter().all(|n| n.origin.is_none()));
        assert_eq!(
            loaded.recall(Some("holiday"), None, RECALL_BUDGET).unwrap()["notes"][0]["id"],
            "old"
        );
        // "note" itself is not a kind lookout.note accepts.
        let notes = Notes::default();
        assert!(
            notes
                .add(&input(GENERIC, None, "x"), by("l", "claude"), "g".into(), 1)
                .is_err()
        );
    }

    #[test]
    fn captured_notes_are_deduped_supersede_and_carry_their_origin() {
        let notes = Notes::default();
        let mine = notes
            .add(
                &input("preference", Some("tone"), "Formal please"),
                by("l1", "claude"),
                "mine".into(),
                1,
            )
            .unwrap();
        notes
            .add(
                &input("decision", Some("db"), "Postgres  for billing"),
                by("l1", "claude"),
                "db".into(),
                2,
            )
            .unwrap();
        let hub = By {
            session_id: "l1".into(),
            provider: "hub".into(),
            model: None,
        };
        let saved = notes
            .capture(
                &[
                    Captured {
                        kind: "preference".into(),
                        key: "tone".into(),
                        text: "Casual and brief".into(),
                    },
                    Captured {
                        kind: "decision".into(),
                        key: "db".into(),
                        text: "postgres for billing".into(),
                    },
                    Captured {
                        kind: "promise".into(),
                        key: "ping".into(),
                        text: "Ping on deploy".into(),
                    },
                ],
                &hub,
                10,
            )
            .unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].supersedes.as_deref(), Some(mine.id.as_str()));
        assert!(
            saved
                .iter()
                .all(|n| n.origin.as_deref() == Some(CAPTURED_AT_RESET) && n.by == hub)
        );
        let reloaded = Notes::load(&notes.to_value());
        assert_eq!(reloaded.live().len(), 3);
        assert_eq!(reloaded.of_kind("preference")[0].text, "Casual and brief");
        assert_eq!(
            reloaded.of_kind("promise")[0].origin.as_deref(),
            Some(CAPTURED_AT_RESET)
        );
        // The same capture again changes nothing.
        let again = Notes::load(&notes.to_value());
        assert!(
            again
                .capture(
                    &[Captured {
                        kind: "preference".into(),
                        key: "tone".into(),
                        text: "casual and  brief".into()
                    }],
                    &hub,
                    11,
                )
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_capture_replaces_only_a_same_kind_note_outside_any_project() {
        let notes = Notes::default();
        let watch = notes
            .add(
                &input("watch", Some("deploy"), "Watch the deploy"),
                by("l1", "claude"),
                "w".into(),
                1,
            )
            .unwrap();
        let mut scoped = input("decision", Some("db"), "Postgres for billing");
        scoped.project = Some("/w/billing".into());
        let project = notes
            .add(&scoped, by("l1", "claude"), "p".into(), 2)
            .unwrap();
        let mine = notes
            .add(
                &input("preference", Some("tone"), "Formal please"),
                by("l1", "claude"),
                "t".into(),
                3,
            )
            .unwrap();
        // Only capture kinds outside a project are offered to the model.
        assert_eq!(
            notes.keys_of(&["preference", "decision", "promise"]),
            ["tone"]
        );
        let hub = By {
            session_id: "l1".into(),
            provider: "hub".into(),
            model: None,
        };
        let saved = notes
            .capture(
                &[
                    Captured {
                        kind: "promise".into(),
                        key: "deploy".into(),
                        text: "Say when the deploy is out".into(),
                    },
                    Captured {
                        kind: "decision".into(),
                        key: "db".into(),
                        text: "Sqlite everywhere".into(),
                    },
                    Captured {
                        kind: "decision".into(),
                        key: "tone".into(),
                        text: "Formal please".into(),
                    },
                ],
                &hub,
                10,
            )
            .unwrap();
        // Three new notes; none replaces the watch, the project's decision
        // or the preference of the same key.
        assert_eq!(saved.len(), 3);
        assert!(saved.iter().all(|n| n.supersedes.is_none()));
        let live: Vec<String> = notes.live().into_iter().map(|n| n.id).collect();
        for kept in [&watch.id, &project.id, &mine.id] {
            assert!(live.contains(kept), "{kept} is still live");
        }
    }

    #[test]
    fn recall_matches_topic_and_project_within_its_budget() {
        let notes = Notes::default();
        let who = || by("l", "claude");
        let mut scoped = input("decision", Some("db"), "Postgres for billing");
        scoped.project = Some("/w/billing".into());
        notes.add(&scoped, who(), "p".into(), 1).unwrap();
        notes
            .add(
                &input("fact", None, "The user is on holiday in May"),
                who(),
                "h".into(),
                2,
            )
            .unwrap();
        let by_topic = notes
            .recall(Some("billing database"), None, RECALL_BUDGET)
            .unwrap();
        assert_eq!(by_topic["notes"].as_array().unwrap().len(), 1);
        let elsewhere = notes.recall(None, Some("/w/other"), RECALL_BUDGET).unwrap();
        assert_eq!(elsewhere["notes"].as_array().unwrap().len(), 1);
        assert_eq!(elsewhere["notes"][0]["id"], "h");
        let tight = notes.recall(None, None, 30).unwrap();
        assert_eq!(tight["notes"].as_array().unwrap().len(), 1);
        assert_eq!(tight["truncated"], true);
    }

    /// A hub from before the database on the same folder, by its rules for the
    /// file: notes are added and tombstoned.
    #[test]
    fn an_earlier_hubs_notes_and_tombstones_are_taken_over_and_it_sees_ours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(JSON_FILE);
        let note = |id: &str, more: Value| {
            let mut note = json!({"id": id, "kind": "fact", "key": "k", "text": format!("Text {id}."),
                "at": 1, "by": {"sessionId": "s", "provider": "claude"}});
            (note.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
            note
        };
        let file = json!({"version": 9, "notes": [
            note("a", json!({})),
            note("b", json!({"supersedes": "a"})),
            note("c", json!({"forgottenAt": 2})),
            note("d", json!({"kind": "promise"})),
            {"id": "broken"},
        ]});
        std::fs::write(&path, file.to_string()).unwrap();
        // Registered folders are shared in a process: dropped, each is a start.
        let open = || Notes::open(MemoryDb::at(dir.path()));
        let live = |notes: &Notes| -> BTreeSet<String> {
            notes.live().into_iter().map(|n| n.id).collect()
        };
        let set = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
        let notes = open();
        assert_eq!(live(&notes), set(&["b", "d"]));
        assert!(notes.problem().unwrap().starts_with("1 of"));
        // Forgetting the one that replaced it brings the earlier back, as ever.
        notes.forget(Some("b"), None, None, 7).unwrap();
        assert_eq!(live(&notes), set(&["a", "d"]));
        notes
            .add(
                &input("fact", None, "Ours"),
                by("s", "claude"),
                "e".into(),
                8,
            )
            .unwrap();
        drop(notes);
        let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let theirs = file["notes"].as_array_mut().unwrap();
        assert_eq!(theirs[1]["forgottenAt"], 7);
        assert!(theirs[0]["forgottenAt"].is_null());
        theirs[3]["forgottenAt"] = 9.into();
        theirs.push(note("f", json!({})));
        std::fs::write(&path, file.to_string()).unwrap();
        for _ in 0..2 {
            let notes = open();
            assert_eq!(live(&notes), set(&["a", "e", "f"]));
            assert_eq!(notes.to_value()["notes"].as_array().unwrap().len(), 6);
        }
    }

    #[test]
    fn a_backup_brings_back_nothing_outdated_or_dropped() {
        let (lost, here) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let db = MemoryDb::at(lost.path());
        let notes = Notes::open(db.clone());
        let add = |notes: &Notes, id: &str, supersedes: Option<&str>, at| {
            let mut input = input("fact", None, id);
            input.supersedes = supersedes.map(str::to_owned);
            notes.add(&input, by("l", "claude"), id.into(), at).unwrap();
        };
        add(&notes, "a", None, 1);
        add(&notes, "b", Some("a"), 2);
        add(&notes, "c", Some("b"), 3);
        add(&notes, "x", None, 4);
        let folder = tempfile::tempdir().unwrap();
        let made = db.back_up(folder.path()).unwrap().unwrap();

        // Dropped for good, tombstone and all.
        notes.forget(Some("x"), None, None, 5).unwrap();
        db.write(|conn| {
            conn.execute("DELETE FROM lookout_notes WHERE id = 'x'", [])?;
            files::gone(conn, GONE, "x")
        })
        .unwrap();
        assert_eq!(db.restore(&made.path).unwrap().added, 0);
        assert_eq!(notes.live().len(), 1);

        // As many as can be but one: what was replaced does not come instead.
        let db = MemoryDb::at(here.path());
        let notes = Notes::open(db.clone());
        db.write(|conn| {
            for n in 1..MAX_LIVE {
                let note = Note {
                    id: format!("n{n}"),
                    kind: "fact".into(),
                    key: None,
                    text: "here".into(),
                    at: 1,
                    by: by("l", "claude"),
                    supersedes: None,
                    project: None,
                    forgotten_at: None,
                    origin: None,
                };
                insert(conn, &note)?;
            }
            Ok(())
        })
        .unwrap();
        let restored = db.restore(&made.path).unwrap();
        assert_eq!((restored.added, restored.left_out), (1, 1));
        let live: BTreeSet<String> = notes.live().into_iter().map(|note| note.id).collect();
        assert_eq!(live.len(), MAX_LIVE);
        assert!(live.contains("x") && ["a", "b", "c"].iter().all(|id| !live.contains(*id)));
    }
}
