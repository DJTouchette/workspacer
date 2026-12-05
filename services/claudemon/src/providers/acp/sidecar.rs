//! Which ACP session backs a Workspacer session, so a resume can ask the
//! agent for the same one (`session/load` or `session/resume`).
//!
//! One small JSON file per Workspacer session under `~/.workspacer/<dir>/`:
//! Antigravity's live in `antigravity-sessions` (where every earlier release
//! wrote them), a configured ACP agent's in `acp-sessions`, stamped with the
//! agent id so a resume never hands one agent another's session.
//!
//! `~` is [`crate::harness_bin::home_dir`]: `HOME` first (`USERPROFILE` on
//! Windows), then the platform lookup. Earlier releases resolved it with
//! `directories::BaseDirs`, whose Unix lookup is the same (`HOME`, then the
//! password database), and whose Windows lookup is the profile folder that
//! `USERPROFILE` names, so existing sidecars are found where they are.

use std::path::PathBuf;

use serde_json::{json, Value};

/// One provider's sidecar directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    dir: &'static str,
    /// The configured agent the sessions belong to; `None` for Antigravity.
    agent: Option<String>,
}

impl Sidecar {
    pub fn antigravity() -> Self {
        Sidecar {
            dir: "antigravity-sessions",
            agent: None,
        }
    }

    pub fn agent(id: &str) -> Self {
        Sidecar {
            dir: "acp-sessions",
            agent: Some(id.to_owned()),
        }
    }

    fn dir_path(&self) -> Option<PathBuf> {
        Some(
            crate::harness_bin::home_dir()?
                .join(".workspacer")
                .join(self.dir),
        )
    }

    /// Persist which ACP session ID backs a Workspacer session.
    pub fn record(&self, session_id: &str, acp_session_id: &str) {
        if !crate::daemon::api::valid_session_id(session_id) || acp_session_id.trim().is_empty() {
            return;
        }
        let Some(dir) = self.dir_path() else { return };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(format!("{session_id}.json"));
        let tmp = dir.join(format!("{session_id}.{}.tmp", std::process::id()));
        let mut body = json!({ "acp_session_id": acp_session_id });
        if let Some(agent) = &self.agent {
            body["agent"] = json!(agent);
        }
        if std::fs::write(&tmp, body.to_string()).is_ok() && std::fs::rename(&tmp, &path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// The ACP session ID recorded for a prior Workspacer session.
    pub fn lookup(&self, session_id: &str) -> Option<String> {
        if !crate::daemon::api::valid_session_id(session_id) {
            return None;
        }
        let path = self.dir_path()?.join(format!("{session_id}.json"));
        let text = std::fs::read_to_string(path).ok()?;
        let value = serde_json::from_str::<Value>(&text).ok()?;
        if let Some(agent) = &self.agent {
            if value.get("agent").and_then(Value::as_str) != Some(agent.as_str()) {
                return None;
            }
        }
        value
            .get("acp_session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}
