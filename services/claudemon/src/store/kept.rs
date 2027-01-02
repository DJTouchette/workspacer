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
use crate::session::state::{transcript_id, Plan, Provider, SessionState, SubagentInfo, Used};
use crate::session::windows::{restore_persisted_model_selection, PersistedModelSelection};

/// The row of a session in History, as a backup has it: JSON.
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
    /// The provider's own files of it, the one it was in last is the last. By
    /// its own id alone it would go on before a `/clear`.
    transcripts: Vec<String>,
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

    /// The subagents that the session `id` had.
    pub fn subagents_of(&self, id: &str) -> Result<Vec<SubagentInfo>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let of = "SELECT subagents FROM sessions WHERE id = ?1";
        let json: Option<Option<String>> =
            guard.query_row_cached(of, [id], |r| r.get(0)).optional()?;
        let json = json.flatten();
        Ok(json
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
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
        let mut transcripts = row.earlier_transcripts;
        // Else it would be taken for its own.
        transcripts.extend(row.transcript_path.filter(|_| !row.may_be_anothers));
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
            transcripts,
        };
        Ok(Some(serde_json::to_string(&facts)?))
    }

    /// Have `id`, whose chat came back from a backup, in History as `facts`
    /// says, unless there is a row that says more than that it exists. Its
    /// reactions, when it was done. `find`: where a file of it is now, for a
    /// session as it is told.
    pub fn bring_back_facts(
        &self,
        id: &str,
        facts: &str,
        find: impl Fn(&SessionState, &str) -> Option<String>,
    ) -> Result<Option<Vec<Reaction>>> {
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
        let config_root = facts.config_root.filter(account);
        let provider = facts.provider.unwrap_or_else(|| "claude".into());
        let mut state = SessionState::new(id.to_owned(), Some(facts.cwd.clone()));
        state.provider = Provider::from(provider.as_str());
        state.config_root = config_root.clone();
        let mut transcripts = Vec::new();
        for path in facts.transcripts {
            // Somebody went on with that conversation in a session of its own.
            if transcript_id(&path) == Some(id) || !self.is_anothers(id, &path)? {
                transcripts.push((find(&state, &path), path));
            }
        }
        // The one by its own id is looked for whenever it is needed.
        let is_found_later =
            |(now, was): &(Option<String>, String)| now.is_none() && transcript_id(was) == Some(id);
        if transcripts.iter().all(is_found_later) {
            transcripts.clear();
        }
        // One that is gone may come back; one of somebody else's home is none.
        let transcripts = transcripts.into_iter().filter_map(|(now, was)| {
            let is_gone = matches!(std::path::Path::new(&was).try_exists(), Ok(false));
            now.or_else(|| is_gone.then_some(was))
        });
        let transcripts: Vec<String> = transcripts.collect();
        let back = HistoryFacts {
            id: id.to_owned(),
            cwd: facts.cwd,
            provider,
            transport: facts.transport,
            title: facts.title,
            transcript_path: transcripts.last().cloned(),
            transcripts: if transcripts.len() > 1 {
                transcripts
            } else {
                Vec::new()
            },
            config_root,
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
            transcript_path: Some("/somewhere/b.jsonl".into()),
            transcripts: ["a", "b"].map(|it| format!("/somewhere/{it}.jsonl")).into(),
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
        db.forget_history("s1").unwrap();
        // Its account is in another folder now, and one file is not there.
        let find = |_: &SessionState, path: &str| {
            path.ends_with("b.jsonl")
                .then(|| "/else/b.jsonl".to_owned())
        };
        assert!(db.bring_back_facts("s1", &kept, find).unwrap().is_some());
        let row = db.history_row("s1").unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("The title"));
        assert_eq!((row.tool_calls, row.user_prompts), (7, 3));
        assert_eq!(
            (row.created_at, row.last_event_at),
            (1_700_000_000, 1_700_000_100)
        );
        assert_eq!(row.config_root, None, "that account is not here");
        assert_eq!(db.shown("s1").unwrap().used, Some(Used::default()));
        assert_eq!(row.transcript_path.as_deref(), Some("/else/b.jsonl"));
        assert_eq!(row.earlier_transcripts, ["/somewhere/a.jsonl"]);
        assert!(!row.may_be_anothers);
        // A second time changes nothing.
        assert!(db.bring_back_facts("s1", &kept, find).unwrap().is_none());
    }
}
