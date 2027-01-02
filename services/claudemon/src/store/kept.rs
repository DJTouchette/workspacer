//! What a backup of chats says about each session beside its chats, and when
//! every session was last used (`daemon::retention`).

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use super::history::{HistoryFacts, Shown};
use super::{CachedStatements, Db};
use crate::session::conversation::Reaction;
use crate::session::state::{Plan, SubagentInfo, Used};
use crate::session::windows::{restore_persisted_model_selection, PersistedModelSelection};

/// The row of a session in History, as a backup has it: JSON. Paths to the
/// provider's own files are not in it; those are found anew.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Facts {
    cwd: String,
    provider: Option<String>,
    transport: Option<String>,
    title: Option<String>,
    config_root: Option<String>,
    requested_model: Option<String>,
    requested_identity: Option<String>,
    requested_window: Option<i64>,
    tool_calls: u64,
    user_prompts: u64,
    first_prompt: Option<String>,
    /// Unix seconds.
    created_at: i64,
    last_event_at: i64,
    used: Option<Used>,
    plan: Option<Plan>,
    subagents: Value,
    reactions: Vec<Value>,
}

/// When a session of History was last active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastUsed {
    /// Unix ms.
    pub at: i64,
    /// A message resumes it.
    pub rests: bool,
}

impl Db {
    /// When every session of History was last active.
    pub fn last_used(&self) -> Result<HashMap<String, LastUsed>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = guard
            .prepare_cached("SELECT id, last_event_at, stop_reason IS NOT NULL FROM sessions")?;
        let rows = stmt.query_map([], |r| {
            let used = LastUsed {
                at: r.get::<_, i64>(1)?.saturating_mul(1000),
                rests: r.get(2)?,
            };
            Ok((r.get(0)?, used))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What a backup says about `id`. `None` when History has no row of it.
    pub fn facts_to_keep(&self, id: &str) -> Result<Option<String>> {
        let Some(row) = self.history_row(id)? else {
            return Ok(None);
        };
        let Shown { used, plan } = self.shown(id)?;
        let guard = self.conn.lock().expect("db mutex poisoned");
        let subagents: Option<String> = guard
            .query_row_cached("SELECT subagents FROM sessions WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        let mut stmt = guard
            .prepare_cached("SELECT reaction FROM reactions WHERE session_id = ?1 ORDER BY id")?;
        let reactions = stmt.query_map([id], |r| r.get::<_, String>(0))?;
        let reactions = reactions.collect::<rusqlite::Result<Vec<_>>>()?;
        let json = |text: &String| serde_json::from_str(text).ok();
        let facts = Facts {
            cwd: row.cwd,
            provider: row.provider,
            transport: row.transport,
            title: row.title,
            config_root: row.config_root,
            requested_model: row.requested_model,
            requested_identity: row.requested_identity,
            requested_window: row.requested_window,
            tool_calls: row.tool_calls,
            user_prompts: row.user_prompts,
            first_prompt: row.first_prompt,
            created_at: row.created_at,
            last_event_at: row.last_event_at,
            used,
            plan,
            subagents: subagents.as_ref().and_then(json).unwrap_or_default(),
            reactions: reactions.iter().filter_map(json).collect(),
        };
        Ok(Some(serde_json::to_string(&facts)?))
    }

    /// Have `id`, whose chat came back from a backup, in History as `facts`
    /// says, unless there is a row that says more than that it exists. Its
    /// reactions, when it was done.
    pub fn bring_back_facts(&self, id: &str, facts: &str) -> Result<Option<Vec<Reaction>>> {
        let row = self.history_row(id)?;
        if row.is_some_and(|row| row.transport.is_some() || row.title.is_some()) {
            return Ok(None);
        }
        let facts: Facts = serde_json::from_str(facts)?;
        // Another computer, or an account that is gone: the usual one.
        let account = |root: &String| root.is_empty() || std::path::Path::new(root).is_dir();
        let requested = restore_persisted_model_selection(
            facts.requested_identity.as_deref(),
            facts.requested_window,
            facts.requested_model.as_deref(),
        );
        let subagents: Vec<SubagentInfo> =
            serde_json::from_value(facts.subagents).unwrap_or_default();
        let back = HistoryFacts {
            id: id.to_owned(),
            cwd: facts.cwd,
            provider: facts.provider.unwrap_or_else(|| "claude".into()),
            transport: facts.transport,
            title: facts.title,
            transcript_path: None,
            transcripts: Vec::new(),
            config_root: facts.config_root.filter(account),
            requested: requested.map(PersistedModelSelection::from_selection),
            tool_calls: facts.tool_calls,
            user_prompts: facts.user_prompts,
            first_prompt: facts.first_prompt,
            started_at: facts.created_at,
            updated_at: facts.last_event_at,
            // It comes back now, whenever it was deleted.
            as_of: OffsetDateTime::now_utc(),
            stopped: true,
            stop_reason: None,
            last_turn: None,
            surfaced_at: None,
            used: facts.used,
            plan: facts.plan,
            subagents,
        };
        self.record_history(&[(back, true)])?;
        let reactions = facts.reactions.into_iter();
        let reactions: Vec<Reaction> = reactions
            .filter_map(|one| serde_json::from_value(one).ok())
            .collect();
        for reaction in &reactions {
            self.set_reaction(id, reaction)?;
        }
        Ok(Some(reactions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_comes_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("a.db")).unwrap();
        let facts = HistoryFacts {
            id: "s1".into(),
            cwd: "/work/app".into(),
            provider: "codex".into(),
            transport: Some("managed".into()),
            title: Some("The title".into()),
            transcript_path: Some("/somewhere/a.jsonl".into()),
            transcripts: Vec::new(),
            config_root: Some("/not/there".into()),
            requested: None,
            tool_calls: 7,
            user_prompts: 3,
            first_prompt: Some("hello".into()),
            started_at: 1_700_000_000,
            updated_at: 1_700_000_100,
            as_of: OffsetDateTime::now_utc(),
            stopped: true,
            stop_reason: None,
            last_turn: None,
            surfaced_at: None,
            used: Some(Used::default()),
            plan: None,
            subagents: Vec::new(),
        };
        db.record_history(&[(facts, true)]).unwrap();
        let kept = db.facts_to_keep("s1").unwrap().unwrap();
        assert!(!kept.contains("a.jsonl"));
        db.forget_history("s1").unwrap();
        assert!(db.bring_back_facts("s1", &kept).unwrap().is_some());
        let row = db.history_row("s1").unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("The title"));
        assert_eq!((row.tool_calls, row.user_prompts), (7, 3));
        assert_eq!(
            (row.created_at, row.last_event_at),
            (1_700_000_000, 1_700_000_100)
        );
        assert_eq!(row.config_root, None, "that account is not here");
        assert_eq!(db.shown("s1").unwrap().used, Some(Used::default()));
        // A second time changes nothing.
        assert!(db.bring_back_facts("s1", &kept).unwrap().is_none());
    }
}
