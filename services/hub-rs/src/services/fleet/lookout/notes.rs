//! Lookout notes: the judgments the Lookout keeps across conversations and
//! Providers (`lookout-notes.json`). The hub is the only writer.
//!
//! Append-only with supersede: a replacement is a new note naming the one it
//! supersedes; nothing is edited in place. Forgetting tombstones a note
//! (`forgottenAt`). Two live notes with the same `key` are both kept and
//! reported as a conflict, never resolved by last-writer-wins. Every note
//! carries who wrote it (`by: {sessionId, provider, model}`), taken from the
//! writer's session row, never from the caller.
use super::events::clip;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
pub const KINDS: [&str; 4] = ["fact", "preference", "decision", "watch"];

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

#[derive(Debug, Default)]
pub struct Notes {
    notes: Vec<Note>,
    version: i64,
}

impl Notes {
    pub fn load(value: &Value) -> Self {
        let mut seen = BTreeSet::new();
        let notes = value["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| serde_json::from_value::<Note>(v.clone()).ok())
            .filter(|n| {
                !n.id.is_empty()
                    && KINDS.contains(&n.kind.as_str())
                    && !n.text.trim().is_empty()
                    && seen.insert(n.id.clone())
            })
            .map(|mut n| {
                n.text = clip(&n.text, MAX_TEXT);
                n
            })
            .collect();
        let mut notes = Self {
            notes,
            version: value["version"].as_i64().unwrap_or(0).max(0),
        };
        notes.trim();
        notes
    }

    pub fn to_value(&self) -> Value {
        json!({"version": self.version, "notes": self.notes})
    }

    fn superseded(&self) -> BTreeSet<&str> {
        self.notes
            .iter()
            .filter(|n| n.forgotten_at.is_none())
            .filter_map(|n| n.supersedes.as_deref())
            .collect()
    }

    /// Live notes: neither forgotten nor superseded by a live note. Newest
    /// first.
    pub fn live(&self) -> Vec<&Note> {
        let superseded = self.superseded();
        let mut live: Vec<&Note> = self
            .notes
            .iter()
            .filter(|n| n.forgotten_at.is_none() && !superseded.contains(n.id.as_str()))
            .collect();
        live.sort_by(|a, b| (b.at, &b.id).cmp(&(a.at, &a.id)));
        live
    }

    /// Drop the oldest dead notes past [`MAX_STORED`].
    fn trim(&mut self) {
        if self.notes.len() <= MAX_STORED {
            return;
        }
        let live: BTreeSet<String> = self.live().iter().map(|n| n.id.clone()).collect();
        let mut dead: Vec<(i64, String)> = self
            .notes
            .iter()
            .filter(|n| !live.contains(&n.id))
            .map(|n| (n.at, n.id.clone()))
            .collect();
        dead.sort();
        let excess = self.notes.len() - MAX_STORED;
        let drop: BTreeSet<String> = dead.into_iter().take(excess).map(|(_, id)| id).collect();
        self.notes.retain(|n| !drop.contains(&n.id));
    }

    /// Add a note written by `by`.
    pub fn add(&mut self, input: &NoteInput, by: By, id: String, now: i64) -> Result<Note> {
        let kind = input.kind.as_deref().unwrap_or("").trim();
        if !KINDS.contains(&kind) {
            bail!("lookout.note: kind must be one of fact, preference, decision, watch");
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
        let live = self.live();
        if let Some(old) = &supersedes
            && !live.iter().any(|n| &n.id == old)
        {
            bail!("lookout.note: supersedes must name a live note");
        }
        if supersedes.is_none() && live.len() >= MAX_LIVE {
            bail!(
                "lookout.note: {MAX_LIVE} live notes is the limit; supersede or forget one first"
            );
        }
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
        };
        self.notes.push(note.clone());
        self.version += 1;
        self.trim();
        Ok(note)
    }

    /// Tombstone the live notes matching every given selector. Returns how
    /// many were forgotten.
    pub fn forget(
        &mut self,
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
        let live: BTreeSet<String> = self.live().iter().map(|n| n.id.clone()).collect();
        let mut count = 0;
        for note in &mut self.notes {
            if live.contains(&note.id)
                && id.is_none_or(|id| note.id == id)
                && by_session.is_none_or(|s| note.by.session_id == s)
                && by_provider.is_none_or(|p| note.by.provider == p)
            {
                note.forgotten_at = Some(now);
                count += 1;
            }
        }
        if count > 0 {
            self.version += 1;
        }
        Ok(count)
    }

    /// Live notes matching `topic` (any of its words in the key, text or
    /// project) and `project` (the same project, or none), newest first,
    /// within `budget` characters. `conflicts` groups the live notes that
    /// share a key with a returned note.
    pub fn recall(&self, topic: Option<&str>, project: Option<&str>, budget: usize) -> Value {
        let words = words(topic.unwrap_or(""));
        let project = project.map(str::trim).filter(|p| !p.is_empty());
        let live = self.live();
        let matches = |n: &&&Note| {
            let project_ok = match (project, n.project.as_deref()) {
                (Some(want), Some(have)) => want == have,
                _ => true,
            };
            let haystack = format!(
                "{} {} {}",
                n.key.as_deref().unwrap_or(""),
                n.text,
                n.project.as_deref().unwrap_or("")
            )
            .to_lowercase();
            project_ok && (words.is_empty() || words.iter().any(|w| haystack.contains(w)))
        };
        let mut used = 0usize;
        let mut notes = Vec::new();
        let mut truncated = false;
        for note in live.iter().filter(matches) {
            let size = note.text.chars().count()
                + note.key.as_deref().map_or(0, |k| k.chars().count())
                + note.project.as_deref().map_or(0, |p| p.chars().count());
            if used + size > budget {
                truncated = true;
                continue;
            }
            used += size;
            notes.push(*note);
        }
        let returned_keys: BTreeSet<&str> = notes.iter().filter_map(|n| n.key.as_deref()).collect();
        let mut by_key: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for note in &live {
            if let Some(key) = note.key.as_deref()
                && returned_keys.contains(key)
            {
                by_key.entry(key).or_default().push(note.id.as_str());
            }
        }
        let conflicts: Vec<Value> = by_key
            .into_iter()
            .filter(|(_, ids)| ids.len() > 1)
            .map(|(key, ids)| json!({"key": key, "ids": ids}))
            .collect();
        json!({"notes": notes, "conflicts": conflicts, "truncated": truncated})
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
        let mut notes = Notes::default();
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
        let recalled = notes.recall(None, None, RECALL_BUDGET);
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
        let recalled = notes.recall(Some("tests"), None, RECALL_BUDGET);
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
        let mut notes = Notes::default();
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
        let mut notes = Notes::default();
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
    fn recall_matches_topic_and_project_within_its_budget() {
        let mut notes = Notes::default();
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
        let by_topic = notes.recall(Some("billing database"), None, RECALL_BUDGET);
        assert_eq!(by_topic["notes"].as_array().unwrap().len(), 1);
        let elsewhere = notes.recall(None, Some("/w/other"), RECALL_BUDGET);
        assert_eq!(elsewhere["notes"].as_array().unwrap().len(), 1);
        assert_eq!(elsewhere["notes"][0]["id"], "h");
        let tight = notes.recall(None, None, 30);
        assert_eq!(tight["notes"].as_array().unwrap().len(), 1);
        assert_eq!(tight["truncated"], true);
    }
}
