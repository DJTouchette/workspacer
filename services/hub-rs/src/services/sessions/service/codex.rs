//! Codex app-server extras on the bus: `sessions.review`, `sessions.setGoal`,
//! `sessions.clearGoal`, `sessions.windowsSandboxSetup` and `sessions.rename`.
//!
//! Each proxies one claudemon route that hands the request to the session's
//! live codex driver (`claudemon::daemon::codex_extras_api`) and answers with
//! Codex's own verdict. `sessions.rename` is the one that is not Codex-only: it
//! records the Workspacer label on the launch record (so every client shows
//! it) and, for a live Codex session, also names the Codex thread.
use super::Sessions;
use super::handlers::{Target, session};
use crate::protocol::Event;
use crate::runtime::params::{lenient, present};
use crate::services::sessions::row::SessionRow;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use workspacer_kernel::{Provider, SessionId, methods};

/// Longest label `sessions.rename` accepts.
const MAX_NAME: usize = 200;

/// The daemon's own error text, when it sent one, instead of the whole
/// `daemon returned 502 …: {json}` transport line.
fn daemon_error(error: anyhow::Error) -> anyhow::Error {
    let text = error.to_string();
    let reason = text
        .find('{')
        .and_then(|at| {
            serde_json::from_str::<Value>(text[at..].trim_end_matches(|c| c != '}')).ok()
        })
        .and_then(|body| body["error"].as_str().map(str::to_owned));
    match reason {
        Some(reason) => anyhow!(reason),
        None => error,
    }
}

/// An optional text field: absent or `null` is `None`, anything else but
/// text is refused.
fn text<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => bail!("{key} must be text"),
    }
}

/// `sessions.review` `target`: Codex's `ReviewTarget`, rebuilt from only the
/// fields its type names (claudemon re-validates).
pub(super) fn review_target(target: &Value) -> Result<Value> {
    let field = |key: &str| -> Result<&str> {
        match target.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(s),
            _ => bail!("target.{key} is required text"),
        }
    };
    Ok(match target.get("type").and_then(Value::as_str) {
        Some("uncommittedChanges") => json!({"type":"uncommittedChanges"}),
        Some("baseBranch") => {
            let branch = field("branch")?;
            // Codex hands the branch to git: an option-looking name is refused.
            if branch.starts_with('-') {
                bail!("target.branch must not start with '-'");
            }
            json!({"type":"baseBranch","branch":branch})
        }
        Some("commit") => {
            let mut out = json!({"type":"commit","sha":field("sha")?});
            if let Some(title) = text(target.get("title").unwrap_or(&Value::Null), "title")? {
                out["title"] = json!(title);
            }
            out
        }
        Some("custom") => json!({"type":"custom","instructions":field("instructions")?}),
        _ => bail!("target.type must be uncommittedChanges, baseBranch, commit or custom"),
    })
}

/// `sessions.review { sessionId, target, delivery? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Review {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// Rebuilt by [`review_target`].
    target: Value,
    /// Text, checked here.
    delivery: Value,
}

/// `sessions.setGoal { sessionId, objective?, status?, tokenBudget? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct SetGoal {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// Text, checked here.
    objective: Value,
    /// Text, checked here.
    status: Value,
    /// Absent leaves the budget alone; `null` clears it.
    #[serde(deserialize_with = "present")]
    token_budget: Option<Value>,
}

/// `sessions.windowsSandboxSetup { sessionId, mode? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct WindowsSandboxSetup {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// Text, checked here.
    mode: Value,
}

/// `sessions.rename { sessionId, name }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Rename {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// Text, checked here.
    name: Value,
}

impl Sessions {
    /// The local session a Codex extra names: a remote session's extras run
    /// on its owning hub.
    fn codex_session(&self, method: &str, id: &Option<SessionId>) -> Result<String> {
        let id = session(id)?.to_owned();
        if self.is_remote(&id) {
            bail!("{method} for a remote session runs on its owning hub");
        }
        Ok(id)
    }

    /// Hand one extra to the session's live codex driver.
    async fn codex_extra(&self, path: String, payload: Value) -> Result<Value> {
        let reply = self
            .request("POST", path, Some(payload))
            .await
            .map_err(daemon_error)?;
        Ok(json!({"ok":true,"result":reply["result"].clone()}))
    }

    /// `sessions.review`.
    pub(super) async fn review(self: Arc<Self>, params: Review) -> Result<Value> {
        let id = self.codex_session(methods::SESSIONS_REVIEW, &params.session_id)?;
        let target = review_target(&params.target)?;
        let body = json!({"target":target});
        // Inline only: detached delivery is deprecated (Codex 0.159)
        // and runs on a thread whose findings this session never sees.
        match text(&params.delivery, "delivery")? {
            None | Some("inline") => {}
            Some(_) => {
                bail!("delivery must be \"inline\" (detached reviews are not supported)")
            }
        }
        self.codex_extra(format!("/sessions/{id}/review"), body)
            .await
    }

    /// `sessions.setGoal`.
    pub(super) async fn set_goal(self: Arc<Self>, params: SetGoal) -> Result<Value> {
        let id = self.codex_session(methods::SESSIONS_SET_GOAL, &params.session_id)?;
        let mut body = json!({});
        for (key, value) in [("objective", &params.objective), ("status", &params.status)] {
            if let Some(value) = text(value, key)? {
                body[key] = json!(value);
            }
        }
        match params.token_budget {
            None => {}
            Some(Value::Null) => body["tokenBudget"] = Value::Null,
            Some(v) if v.as_i64().is_some_and(|n| n > 0) => body["tokenBudget"] = v,
            Some(_) => bail!("tokenBudget must be a positive integer or null"),
        }
        if body.as_object().is_some_and(|b| b.is_empty()) {
            bail!("sessions.setGoal needs an objective, a status or a tokenBudget");
        }
        self.codex_extra(format!("/sessions/{id}/goal"), body).await
    }

    /// `sessions.clearGoal`.
    pub(super) async fn clear_goal(self: Arc<Self>, params: Target) -> Result<Value> {
        let id = self.codex_session(methods::SESSIONS_CLEAR_GOAL, &params.session_id)?;
        self.codex_extra(format!("/sessions/{id}/goal/clear"), json!({}))
            .await
    }

    /// `sessions.windowsSandboxSetup`.
    pub(super) async fn windows_sandbox_setup(
        self: Arc<Self>,
        params: WindowsSandboxSetup,
    ) -> Result<Value> {
        let id = self.codex_session(methods::SESSIONS_WINDOWS_SANDBOX_SETUP, &params.session_id)?;
        let mut body = json!({});
        match text(&params.mode, "mode")? {
            None => {}
            Some(m @ ("elevated" | "unelevated")) => body["mode"] = json!(m),
            Some(_) => bail!("mode must be \"elevated\" or \"unelevated\""),
        }
        self.codex_extra(format!("/sessions/{id}/windows-sandbox/setup"), body)
            .await
    }

    /// Name a session: the Workspacer label (launch record) and, for a live
    /// Codex session, its thread (`thread/name/set`) — so `codex resume` and
    /// the Codex TUI show the same name.
    pub(super) async fn rename(self: Arc<Self>, params: Rename) -> Result<Value> {
        let id = self.codex_session(methods::SESSIONS_RENAME, &params.session_id)?;
        let id = id.as_str();
        let name = text(&params.name, "name")?
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| anyhow!("sessions.rename requires {{ sessionId, name }}"))?;
        if name.len() > MAX_NAME || name.chars().any(char::is_control) {
            bail!("name must be one line of at most {MAX_NAME} bytes");
        }
        let row = self.rows.read().unwrap().get(id).cloned();
        let recorded = self.lifecycle.as_ref().filter(|l| l.contains(id));
        let lifecycle = rename_target(row.is_some(), recorded)?;
        lifecycle.note_label(id, name).await?;
        // Only a live Codex session has a thread to name, and a live
        // session is always in the projection.
        let codex = row.as_ref().is_some_and(|row| {
            SessionRow::new(row).provider() == Provider::Codex && !SessionRow::new(row).ended()
        });
        let thread = if codex {
            match self
                .request(
                    "POST",
                    format!("/sessions/{id}/thread-name"),
                    Some(json!({"name":name})),
                )
                .await
            {
                Ok(_) => json!(true),
                Err(error) => json!(daemon_error(error).to_string()),
            }
        } else {
            Value::Null
        };
        let _mutation = self.mutations.lock().await;
        let row = self.rows.read().unwrap().get(id).cloned();
        if let Some(row) = row {
            self.publish(row).await?;
        } else if let Some(row) = self.retained_row(id) {
            // Listed from history: nothing else would tell its new name.
            self.hub
                .publish_wait(Event::new("sessions.snapshot", "brain", row))
                .await?;
        }
        let mut reply = json!({"ok":true,"label":name});
        match thread {
            Value::Bool(true) => reply["codexThreadNamed"] = json!(true),
            Value::String(error) => {
                reply["codexThreadNamed"] = json!(false);
                reply["codexThreadError"] = json!(error);
            }
            _ => {}
        }
        Ok(reply)
    }

    /// A hub automatic title for a Codex session with no thread name of its
    /// own also names the Codex thread. Best effort.
    pub(super) async fn name_codex_thread(&self, id: &str) {
        let row = self.rows.read().unwrap().get(id).cloned();
        let Some(row) = row.map(|r| self.enrich(r)) else {
            return;
        };
        if SessionRow::new(&row).provider() != Provider::Codex
            || crate::services::sessions::agent_ops::ended(&row)
            || row["thread_name"].as_str().is_some_and(|n| !n.is_empty())
        {
            return;
        }
        let Some(title) = row["autoTitle"]["title"].as_str().filter(|t| !t.is_empty()) else {
            return;
        };
        if let Err(error) = self
            .request(
                "POST",
                format!("/sessions/{id}/thread-name"),
                Some(json!({"name":title})),
            )
            .await
        {
            eprintln!("title: codex thread not named for {id}: {error}");
        }
    }
}

/// What `sessions.rename` names: the session's launch record. A stopped
/// session the projection no longer holds (the engine evicted it, or never
/// loaded it this run) is still listed from history and still has its
/// record, so it is named all the same; only a session with neither is
/// unknown.
fn rename_target<L>(resident: bool, recorded: Option<L>) -> Result<L> {
    match recorded {
        Some(lifecycle) => Ok(lifecycle),
        None if resident => bail!("this session has no Workspacer launch record to name"),
        None => bail!("unknown session"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stopped session missing from the projection is named by its
    /// launch record; only one with neither row nor record is unknown.
    #[test]
    fn a_session_out_of_the_projection_is_named_by_its_launch_record() {
        assert_eq!(rename_target(false, Some("record")).unwrap(), "record");
        assert_eq!(rename_target(true, Some("record")).unwrap(), "record");
        assert_eq!(
            rename_target::<&str>(true, None).unwrap_err().to_string(),
            "this session has no Workspacer launch record to name"
        );
        assert_eq!(
            rename_target::<&str>(false, None).unwrap_err().to_string(),
            "unknown session"
        );
    }

    #[test]
    fn review_targets_are_rebuilt_from_their_own_fields() {
        assert_eq!(
            review_target(&json!({"type":"commit","sha":"abc","title":"t","x":1})).unwrap(),
            json!({"type":"commit","sha":"abc","title":"t"})
        );
        assert_eq!(
            review_target(&json!({"type":"uncommittedChanges","branch":"x"})).unwrap(),
            json!({"type":"uncommittedChanges"})
        );
        for bad in [
            json!(null),
            json!({"type":"baseBranch"}),
            json!({"type":"baseBranch","branch":"-c core.pager=x"}),
            json!({"type":"custom","instructions":" "}),
            json!({"type":"commit","sha":"a","title":3}),
            json!({"type":"nope"}),
        ] {
            assert!(review_target(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn codex_snapshot_fields_get_aliases_and_the_thread_name_ranks_below_labels() {
        use crate::services::sessions::snapshots::{compat, with_auto_title};
        let row = compat(json!({
            "session_id":"s","mode":"input","thread_name":"Codex name",
            "windows_sandbox":{"ready":false,"status":"notConfigured"},
            "collaboration_mode":"plan","goal":{"objective":"o","status":"active"},
            "autoTitle":{"title":"Hub title"}
        }));
        assert_eq!(row["threadName"], "Codex name");
        assert_eq!(row["windowsSandbox"]["status"], "notConfigured");
        assert_eq!(row["collaborationMode"], "plan");
        assert_eq!(row["goal"]["objective"], "o");
        // Unnamed: the Codex thread's own name beats the hub's auto title.
        assert_eq!(with_auto_title(row.clone())["label"], "Codex name");
        let mut untitled = row.clone();
        untitled["thread_name"] = Value::Null;
        assert_eq!(with_auto_title(untitled)["label"], "Hub title");
        // A Workspacer label always wins.
        let mut named = row;
        named["label"] = json!("Mine");
        assert_eq!(with_auto_title(named)["label"], "Mine");
    }

    #[test]
    fn daemon_errors_are_unwrapped_to_their_reason() {
        let raw = anyhow!(
            "daemon returned 502 Bad Gateway: {{\"error\":\"this Codex build does not support thread/goal/set\",\"ok\":false}}; execution outcome is unknown"
        );
        assert_eq!(
            daemon_error(raw).to_string(),
            "this Codex build does not support thread/goal/set"
        );
        assert_eq!(daemon_error(anyhow!("plain")).to_string(), "plain");
    }
}
