//! Which ACP session backs a Workspacer session, so a resume can ask the
//! agent for the same one (`session/load` or `session/resume`), and the
//! session's live approval handling and the messages that wait for its turn
//! to end, so an engine that reattaches to a running agent restores them
//! instead of guessing the one from the launch and losing the other.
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
/// The messages that wait for the agent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Queue {
    /// Whose it is ([`crate::agent_shim::AgentProcess::stint`]).
    #[serde(default)]
    pub stint: String,
    /// How many messages the agent had been sent.
    pub sent: u64,
    pub waiting: Vec<Value>,
}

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

    /// Drop the session's record, whichever agent it was: it was deleted from
    /// History, and nothing resumes it any more.
    pub fn forget(session_id: &str) -> std::io::Result<()> {
        for sidecar in [Self::antigravity(), Self::agent("")] {
            if let Some(path) = sidecar.path(session_id) {
                crate::store::history::remove_if_there(&path)?;
            }
        }
        Ok(())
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

    /// Persist the messages that wait to be sent.
    pub fn record_queue(&self, session_id: &str, queue: &Queue) {
        self.update(session_id, |body| {
            if queue.waiting.is_empty() {
                body.remove("queue");
            } else {
                body.insert("queue".into(), json!(queue));
            }
        });
    }

    /// What [`Self::record_queue`] last wrote.
    pub fn queue(&self, session_id: &str) -> Option<Queue> {
        let queue = self.read(session_id)?.remove("queue")?;
        serde_json::from_value(queue).ok()
    }

    fn path(&self, session_id: &str) -> Option<PathBuf> {
        if !crate::daemon::api::valid_session_id(session_id) {
            return None;
        }
        Some(self.dir_path()?.join(format!("{session_id}.json")))
    }

    /// The session's record, if it is this sidecar's (stamped with its agent).
    ///
    /// A record that is not valid JSON (cut short by a crash, say) still
    /// yields its session id and agent stamp when they can be read, so a
    /// resume keeps working and a later write keeps them; the approval
    /// handling in it is not trusted, so it reads as never recorded.
    fn read(&self, session_id: &str) -> Option<Map<String, Value>> {
        let path = self.path(session_id)?;
        let text = std::fs::read_to_string(&path).ok()?;
        let body = match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(body)) => body,
            _ => {
                let mut body = Map::new();
                for key in ["acp_session_id", "agent"] {
                    if let Some(value) = salvage_string(&text, key) {
                        body.insert(key.into(), json!(value));
                    }
                }
                tracing::warn!(
                    path = %path.display(),
                    kept = ?body.keys().collect::<Vec<_>>(),
                    "ACP session record is unreadable; keeping what could be read of it"
                );
                body
            }
        };
        if let Some(agent) = &self.agent {
            if body.get("agent").and_then(Value::as_str) != Some(agent.as_str()) {
                return None;
            }
        }
        Some(body)
    }

    /// Change the session's record in place, written atomically and
    /// readable by the user alone. A record stamped with another agent is
    /// replaced, never merged into. A record that cannot be written is
    /// logged; the engine that reattaches then asks before each tool call.
    fn update(&self, session_id: &str, change: impl FnOnce(&mut Map<String, Value>)) {
        let Some(path) = self.path(session_id) else {
            return;
        };
        let Some(dir) = path.parent() else { return };
        if let Err(err) = create_private_dir(dir) {
            tracing::warn!(dir = %dir.display(), %err, "cannot create the ACP session record directory");
            return;
        }
        let mut body = self.read(session_id).unwrap_or_default();
        change(&mut body);
        if let Some(agent) = &self.agent {
            body.insert("agent".into(), json!(agent));
        }
        let tmp = dir.join(format!("{session_id}.{}.tmp", std::process::id()));
        if let Err(err) = write_private(&tmp, Value::Object(body).to_string().as_bytes()) {
            tracing::warn!(path = %tmp.display(), %err, "cannot write the ACP session record");
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        if let Err(err) = std::fs::rename(&tmp, &path) {
            tracing::warn!(path = %path.display(), %err, "cannot replace the ACP session record");
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        // The rename itself survives a crash once the directory is synced.
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(dir) {
            let _ = dir.sync_all();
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

/// The directory (and its parents) for session records; on Unix the
/// directory itself is the user's alone.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(dir)?;
        // An earlier release created it with the default mode.
        let mode = std::fs::metadata(dir)?.permissions().mode();
        if mode & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    builder.create(dir)
}

/// Write `bytes` to a new file at `path` (on Unix readable by the user
/// alone) and flush it to disk.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The string value of `"key"` in text that is not valid JSON, when it
/// is still there whole: a plain string, no escapes, not empty.
fn salvage_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)? + needle.len();
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find(['"', '\\'])?;
    if !rest[end..].starts_with('"') {
        return None;
    }
    let value = rest[..end].trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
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
    fn the_queue_rides_beside_the_session_id() {
        let home = tempfile::tempdir().unwrap();
        let car = under(Sidecar::agent("fake"), home.path());
        car.record("s-1", "acp-1");
        assert_eq!(car.queue("s-1"), None);
        let queue = Queue {
            stint: "s-1.abc#2".into(),
            sent: 3,
            waiting: vec![serde_json::json!({ "text": "and then" })],
        };
        car.record_queue("s-1", &queue);
        assert_eq!(car.queue("s-1"), Some(queue));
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
    fn a_cut_short_record_keeps_its_session_id_and_restores_nothing() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".workspacer/acp-sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("s-4.json"),
            r#"{"acp_session_id": "acp-4","agent":"fake","permission":{"modeId":null,"yo"#,
        )
        .unwrap();
        let car = under(Sidecar::agent("fake"), home.path());
        assert_eq!(car.lookup("s-4").as_deref(), Some("acp-4"));
        assert_eq!(car.permission("s-4"), PermissionState::default());
        car.record_permission("s-4", &target(None, false, "default"));
        assert_eq!(
            car.lookup("s-4").as_deref(),
            Some("acp-4"),
            "a write keeps it"
        );
        assert_eq!(
            car.permission("s-4").live,
            Some(target(None, false, "default"))
        );
        // Another agent's cut-short record is still not ours.
        std::fs::write(
            dir.join("s-5.json"),
            r#"{"acp_session_id":"x","agent":"other","#,
        )
        .unwrap();
        assert_eq!(car.lookup("s-5"), None);
        // Nothing to keep: the write starts over.
        std::fs::write(dir.join("s-6.json"), "\0\0\0").unwrap();
        assert_eq!(car.lookup("s-6"), None);
        car.record("s-6", "acp-6");
        assert_eq!(car.lookup("s-6").as_deref(), Some("acp-6"));
    }

    #[test]
    fn salvage_reads_only_a_whole_plain_string() {
        assert_eq!(salvage_string(r#"{"k" : "v","#, "k").as_deref(), Some("v"));
        assert_eq!(
            salvage_string(r#"{"k":"v"#, "k"),
            None,
            "cut inside the value"
        );
        assert_eq!(salvage_string(r#"{"k":"a\"b"}"#, "k"), None, "escapes");
        assert_eq!(salvage_string(r#"{"k":""}"#, "k"), None);
        assert_eq!(salvage_string(r#"{"k":1}"#, "k"), None);
        assert_eq!(salvage_string(r#"{"j":"v"}"#, "k"), None);
    }

    #[cfg(unix)]
    #[test]
    fn records_are_the_users_alone() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".workspacer/acp-sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let car = under(Sidecar::agent("fake"), home.path());
        car.record("s-7", "acp-7");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("s-7.json")), 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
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
