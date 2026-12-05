//! Which ACP session backs a Workspacer session, so a resume can ask the
//! agent for the same one (`session/load` or `session/resume`), and the
//! session's live approval handling, so an engine that reattaches to a
//! running agent restores it instead of guessing it from the launch.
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

use serde_json::{json, Map, Value};

use super::protocol::ModeTarget;

/// The approval handling a reattaching engine restores: whether Workspacer
/// answers the agent's permission requests itself and the mode it reported
/// (`live`), and a mode switch that was sent but not yet answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionState {
    /// `None` when no engine recorded it (an older release).
    pub live: Option<ModeTarget>,
    pub switching: Option<ModeTarget>,
}

/// One provider's sidecar directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    dir: &'static str,
    /// The configured agent the sessions belong to; `None` for Antigravity.
    agent: Option<String>,
    /// Tests: a home other than `~`.
    #[cfg(test)]
    home: Option<PathBuf>,
}

impl Sidecar {
    pub fn antigravity() -> Self {
        Sidecar {
            dir: "antigravity-sessions",
            agent: None,
            #[cfg(test)]
            home: None,
        }
    }

    pub fn agent(id: &str) -> Self {
        Sidecar {
            dir: "acp-sessions",
            agent: Some(id.to_owned()),
            #[cfg(test)]
            home: None,
        }
    }

    fn dir_path(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(home) = &self.home {
            return Some(home.join(".workspacer").join(self.dir));
        }
        Some(
            crate::harness_bin::home_dir()?
                .join(".workspacer")
                .join(self.dir),
        )
    }

    /// Persist which ACP session ID backs a Workspacer session.
    pub fn record(&self, session_id: &str, acp_session_id: &str) {
        if acp_session_id.trim().is_empty() {
            return;
        }
        self.update(session_id, |body| {
            body.insert("acp_session_id".into(), json!(acp_session_id));
        });
    }

    /// Persist the approval handling now in force; a pending switch is over.
    pub fn record_permission(&self, session_id: &str, live: &ModeTarget) {
        self.update(session_id, |body| {
            body.insert("permission".into(), target_json(live));
            body.remove("switching");
        });
    }

    /// Persist a mode switch about to go out, so its answer means the same
    /// thing to an engine that reattaches before it arrives.
    pub fn record_switching(&self, session_id: &str, target: &ModeTarget) {
        self.update(session_id, |body| {
            body.insert("switching".into(), target_json(target));
        });
    }

    /// A pending switch was refused.
    pub fn clear_switching(&self, session_id: &str) {
        self.update(session_id, |body| {
            body.remove("switching");
        });
    }

    /// The approval handling recorded for a session.
    pub fn permission(&self, session_id: &str) -> PermissionState {
        let Some(body) = self.read(session_id) else {
            return PermissionState::default();
        };
        PermissionState {
            live: body.get("permission").and_then(target_from),
            switching: body.get("switching").and_then(target_from),
        }
    }

    fn path(&self, session_id: &str) -> Option<PathBuf> {
        if !crate::daemon::api::valid_session_id(session_id) {
            return None;
        }
        Some(self.dir_path()?.join(format!("{session_id}.json")))
    }

    /// The session's record, if it is this sidecar's (stamped with its agent).
    fn read(&self, session_id: &str) -> Option<Map<String, Value>> {
        let text = std::fs::read_to_string(self.path(session_id)?).ok()?;
        let Value::Object(body) = serde_json::from_str::<Value>(&text).ok()? else {
            return None;
        };
        if let Some(agent) = &self.agent {
            if body.get("agent").and_then(Value::as_str) != Some(agent.as_str()) {
                return None;
            }
        }
        Some(body)
    }

    /// Change the session's record in place, written atomically. A record
    /// stamped with another agent is replaced, never merged into.
    fn update(&self, session_id: &str, change: impl FnOnce(&mut Map<String, Value>)) {
        let Some(path) = self.path(session_id) else {
            return;
        };
        let Some(dir) = path.parent() else { return };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let mut body = self.read(session_id).unwrap_or_default();
        change(&mut body);
        if let Some(agent) = &self.agent {
            body.insert("agent".into(), json!(agent));
        }
        let tmp = dir.join(format!("{session_id}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, Value::Object(body).to_string()).is_ok()
            && std::fs::rename(&tmp, &path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// The ACP session ID recorded for a prior Workspacer session.
    pub fn lookup(&self, session_id: &str) -> Option<String> {
        self.read(session_id)?
            .get("acp_session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

fn target_json(target: &ModeTarget) -> Value {
    json!({
        "modeId": target.acp_mode,
        "yolo": target.yolo,
        "mode": target.canonical,
    })
}

fn target_from(value: &Value) -> Option<ModeTarget> {
    Some(ModeTarget {
        acp_mode: value
            .get("modeId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        yolo: value.get("yolo")?.as_bool()?,
        canonical: value.get("mode")?.as_str()?.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(mode: Option<&str>, yolo: bool, canonical: &str) -> ModeTarget {
        ModeTarget {
            acp_mode: mode.map(str::to_owned),
            yolo,
            canonical: canonical.into(),
        }
    }

    fn under(mut sidecar: Sidecar, home: &std::path::Path) -> Sidecar {
        sidecar.home = Some(home.to_path_buf());
        sidecar
    }

    #[test]
    fn the_approval_handling_rides_beside_the_session_id() {
        let home = tempfile::tempdir().unwrap();
        let car = under(Sidecar::agent("fake"), home.path());
        assert_eq!(car.permission("s-1"), PermissionState::default());
        car.record("s-1", "acp-1");
        car.record_permission("s-1", &target(None, true, "bypassPermissions"));
        let ask = target(Some("code"), false, "default");
        car.record_switching("s-1", &ask);
        car.record("s-1", "acp-1");
        assert_eq!(car.lookup("s-1").as_deref(), Some("acp-1"));
        assert_eq!(
            car.permission("s-1"),
            PermissionState {
                live: Some(target(None, true, "bypassPermissions")),
                switching: Some(ask.clone()),
            }
        );
        // The switch landed: it is the live handling and nothing is pending.
        car.record_permission("s-1", &ask);
        assert_eq!(
            car.permission("s-1"),
            PermissionState {
                live: Some(ask.clone()),
                switching: None,
            }
        );
        car.record_switching("s-1", &target(Some("yolo"), true, "bypassPermissions"));
        car.clear_switching("s-1");
        assert_eq!(car.permission("s-1").switching, None);
        assert_eq!(car.lookup("s-1").as_deref(), Some("acp-1"));
    }

    #[test]
    fn another_agents_record_is_neither_read_nor_merged_into() {
        let home = tempfile::tempdir().unwrap();
        let theirs = under(Sidecar::agent("theirs"), home.path());
        theirs.record("s-2", "acp-theirs");
        theirs.record_permission("s-2", &target(None, true, "bypassPermissions"));
        let ours = under(Sidecar::agent("ours"), home.path());
        assert_eq!(ours.lookup("s-2"), None);
        assert_eq!(ours.permission("s-2"), PermissionState::default());
        ours.record_permission("s-2", &target(None, false, "default"));
        assert_eq!(
            ours.lookup("s-2"),
            None,
            "their session id is not inherited"
        );
        assert_eq!(theirs.lookup("s-2"), None);
    }

    #[test]
    fn an_older_antigravity_record_still_resumes_and_restores_nothing() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".workspacer/antigravity-sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s-3.json"), r#"{"acp_session_id":"agy-1"}"#).unwrap();
        let car = under(Sidecar::antigravity(), home.path());
        assert_eq!(car.lookup("s-3").as_deref(), Some("agy-1"));
        assert_eq!(car.permission("s-3"), PermissionState::default());
        assert_eq!(car.lookup("../s-3"), None);
    }
}
