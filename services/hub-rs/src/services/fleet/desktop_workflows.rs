//! The owner-only adapter for persisted workflows, and the Claude transcript
//! lookup workflow artifacts use.
use crate::services::{accounts::profiles::Profiles, platform::paths};
use anyhow::bail;
use serde_json::Value;
use std::path::PathBuf;
use workspacer_kernel::methods;
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn identity(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub struct Artifacts {
    home: PathBuf,
    profiles: Profiles,
}
impl Artifacts {
    pub fn new(home: PathBuf, config: PathBuf) -> Self {
        Self {
            home,
            profiles: Profiles::new(config),
        }
    }
    fn roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.home.join(".claude")),
        ];
        roots.extend(
            self.profiles
                .list()
                .into_iter()
                .filter(|p| p.provider.is_empty() || p.provider == "claude")
                .filter(|p| !p.config_dir.is_empty())
                .map(|p| {
                    if let Some(s) = p.config_dir.strip_prefix('~') {
                        PathBuf::from(format!("{}{}", self.home.display(), s))
                    } else {
                        p.config_dir.into()
                    }
                }),
        );
        roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(root.join("projects")).ok())
            .collect()
    }
    pub(crate) fn locate(&self, id: &str, row: &Value) -> Option<PathBuf> {
        if !identity(id) || !text(row, "hub").is_empty() {
            return None;
        }
        let roots = self.roots();
        let mut candidates: Vec<PathBuf> = ["transcriptPath", "transcript_path"]
            .into_iter()
            .filter_map(|key| row[key].as_str())
            .filter(|s| s.ends_with(".jsonl"))
            .map(PathBuf::from)
            .collect();
        for root in &roots {
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        candidates.push(entry.path().join(format!("{id}.jsonl")));
                    }
                }
            }
        }
        for candidate in candidates {
            let Ok(candidate) = std::fs::canonicalize(candidate) else {
                continue;
            };
            if !roots.iter().any(|root| paths::contained(&candidate, root)) || !candidate.is_file()
            {
                continue;
            }
            return Some(candidate);
        }
        None
    }
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    runtime: Option<std::sync::Arc<crate::services::fleet::workflow_runtime::WorkflowRuntime>>,
) {
    if let Some(runtime) = runtime {
        registrar.handler(
            methods::DESKTOP_FLEET_WORKFLOW_REQUEST,
            move |caller, params| {
                let runtime = runtime.clone();
                async move {
                    if !caller.authenticated_host {
                        bail!("desktop services require authenticated owner authority");
                    }
                    tokio::task::spawn_blocking(move || Ok(runtime.request(&params["request"], "")))
                        .await?
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        fleet::task_store::TaskStore, fleet::workflow_runtime::WorkflowRuntime,
        fleet::workflows::WorkflowStore, shell::config::Config,
    };
    use crate::{Hub, client::Client};
    use serde_json::json;
    use std::sync::Arc;
    #[test]
    fn artifact_lookup_discovers_profile_transcripts_and_confines_paths() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("account");
        let project = profile.join("projects/project");
        std::fs::create_dir_all(&project).unwrap();
        let transcript = project.join("session.jsonl");
        std::fs::write(&transcript, "").unwrap();
        std::fs::write(
            dir.path().join("claude-profiles.json"),
            serde_json::to_vec(&json!({"profiles":[{"id":"custom","configDir":profile}]})).unwrap(),
        )
        .unwrap();
        let reader = Artifacts::new(dir.path().into(), dir.path().into());
        let row = json!({"sessionId":"session"});
        assert_eq!(
            reader.locate("session", &row),
            Some(std::fs::canonicalize(&transcript).unwrap())
        );
        assert_eq!(reader.locate("../session", &row), None);
        assert_eq!(reader.locate("missing", &row), None);
        assert_eq!(
            reader.locate("session", &json!({"sessionId":"session","hub":"peer"})),
            None
        );
        #[cfg(unix)]
        {
            std::fs::remove_file(&transcript).unwrap();
            let secret = dir.path().join("outside.jsonl");
            std::fs::write(&secret, "").unwrap();
            std::os::unix::fs::symlink(secret, &transcript).unwrap();
            assert_eq!(reader.locate("session", &row), None);
        }
    }
    #[tokio::test]
    async fn owner_workflow_wrapper_preserves_no_implicit_manager_authority() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(Config::open(dir.path().join("config.yaml")));
        let definitions = Arc::new(WorkflowStore::new(dir.path().into(), config));
        let tasks = Arc::new(TaskStore::open(dir.path().join("tasks.json")).unwrap());
        let mut options = crate::Options::default();
        install(
            options.registrar(),
            Some(Arc::new(WorkflowRuntime::new(
                definitions,
                tasks,
                Arc::new(|id| {
                    (id == "manager").then(||json!({"sessionId":"manager","isWakeTarget":true,"cwd":"/tmp","status":"active"}))
                }),
            ))),
        );
        // A hub without a config directory builds no runtime of its own.
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let client = Client::connect(&hub.handle()).await.unwrap();
        let listed = client
            .call(
                "desktop.fleetWorkflowRequest",
                json!({"request":{"op":"list"}}),
            )
            .await
            .unwrap();
        assert_eq!(listed["ok"], true);
        let result=client.call("desktop.fleetWorkflowRequest",json!({"request":{"op":"start","title":"claimed","cwd":"/tmp","callerSessionId":"manager"}})).await.unwrap();
        assert_eq!(result["ok"], false);
        hub.shutdown().unwrap();
    }
}
