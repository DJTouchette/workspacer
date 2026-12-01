//! Owner-only adapters for persisted workflows and captured requests, and the
//! Claude transcript lookup workflow artifacts use.
use super::{paths, profiles::Profiles};
use crate::Options;
use anyhow::bail;
use serde_json::{Value, json};
use std::path::PathBuf;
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
pub(crate) fn install(mut options: Options) -> Options {
    if let Some(runtime) = options.workflow_runtime.clone() {
        options = options.handler("desktop.fleetWorkflowRequest", move |caller, params| {
            let runtime = runtime.clone();
            async move {
                if !caller.authenticated_host {
                    bail!("desktop services require authenticated owner authority");
                }
                tokio::task::spawn_blocking(move || Ok(runtime.request(&params["request"], "")))
                    .await?
            }
        });
        if let (Some(engine), Some(tracker)) =
            (options.engine.clone(), options.message_tracker.clone())
        {
            let requests = options.workflow_runtime.as_ref().unwrap().requests.clone();
            options=options.handler("desktop.managerRequestSend",move|caller,params|{let engine=engine.clone();let tracker=tracker.clone();let requests=requests.clone();async move{
                if !caller.authenticated_host{bail!("desktop services require authenticated owner authority");}
                let session=text(&params,"sessionId").to_owned();let request=text(&params,"requestId").to_owned();if session.is_empty()||request.is_empty(){bail!("captured message requires sessionId and requestId");}
                let store=requests.clone();let sid=session.clone();let rid=request.clone();let delivery=tokio::task::spawn_blocking(move||store.begin_delivery(&sid,&rid)).await??;
                if let Some(delivery)=delivery {
                    let source=json!({"requestId":request,"deliveryId":delivery["deliveryId"]});
                    let sent=super::manager_replacements::messages::send_engine(&engine,&tracker,&session,text(&delivery,"text"),&[],Some(source),false,Some(&requests)).await;
                    let status=match &sent{Ok(sent) if sent.held=>"pending",Ok(sent)=>match sent.outcome{super::manager_replacements::SendOutcome::Accepted=>"accepted",super::manager_replacements::SendOutcome::Rejected{..}=>"rejected",_=>"unknown"},Err(_)=>"unknown"};
                    requests.finish_delivery(&request,text(&delivery,"deliveryId"),status)?;
                }
                let receipt=requests.host_request(&session,&request)?;Ok(json!({"ok":matches!(text(&receipt,"delivery"),"accepted"|"pending"),"requestId":receipt["requestId"],"delivery":receipt["delivery"],"mode":receipt["delivery"]}))
            }});
        }
    }
    options
}

#[cfg(test)]
mod tests {
    use super::super::{
        config::Config, task_store::TaskStore, workflow_runtime::WorkflowRuntime,
        workflows::WorkflowStore,
    };
    use super::*;
    use crate::{Hub, client::Client};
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
        let mut options = Options::default();
        options.workflow_runtime = Some(Arc::new(WorkflowRuntime::new(
            definitions,
            tasks,
            Arc::new(|id| {
                (id == "manager").then(||json!({"sessionId":"manager","isWakeTarget":true,"cwd":"/tmp","status":"active"}))
            }),
        )));
        let hub = Hub::start(install(options)).unwrap();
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
    #[tokio::test]
    async fn captured_send_uses_engine_receipts_and_never_replays_unknown() {
        let _engine_guard = crate::backend::ENGINE_TEST_LOCK.lock().await;
        use super::super::manager_replacements::{MessageTracker, ReplacementState};
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("daemon.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )
        .unwrap();
        engine.ready().await.unwrap();
        let config = Arc::new(Config::open(dir.path().join("config.yaml")));
        let definitions = Arc::new(WorkflowStore::new(dir.path().into(), config));
        let tasks = Arc::new(TaskStore::open(dir.path().join("tasks.json")).unwrap());
        let cwd = dir.path().to_owned();
        let runtime = Arc::new(WorkflowRuntime::new(
            definitions,
            tasks,
            Arc::new(move |id| {
                (id=="manager").then(||json!({"sessionId":"manager","isWakeTarget":true,"cwd":cwd,"status":"active"}))
            }),
        ));
        let requests = runtime.requests.clone();
        let prepared = requests.prepare("manager", "Inspect safely", true).unwrap();
        let id = prepared["requestId"].as_str().unwrap();
        let state = ReplacementState::open(dir.path().join("replacements.json")).unwrap();
        let mut options = Options::default();
        options.engine = Some(engine.client());
        options.workflow_runtime = Some(runtime);
        options.message_tracker = Some(MessageTracker::new(state));
        let token = crate::auth::mint(
            &dir.path().join("tokens.json"),
            crate::auth::Scope::Operator,
            "ordinary operator",
        )
        .unwrap();
        options.token = "owner".into();
        options.scoped_tokens = Some(dir.path().join("tokens.json"));
        let hub = Hub::start(install(options)).unwrap();
        hub.ready().await.unwrap();
        let host = Client::connect(&hub.handle()).await.unwrap();
        let scoped = Client::from_connection(
            hub.handle()
                .connect_authenticated(token.token, false)
                .await
                .unwrap(),
        );
        let params = json!({"sessionId":"manager","requestId":id});
        assert!(
            scoped
                .call("desktop.managerRequestSend", params.clone())
                .await
                .is_err()
        );
        assert_eq!(
            requests.host_request("manager", id).unwrap()["attempts"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let response = host
            .call("desktop.managerRequestSend", params.clone())
            .await
            .unwrap();
        assert_eq!(response["delivery"], "rejected");
        assert_eq!(response["ok"], false);
        let retry = requests.begin_delivery("manager", id).unwrap().unwrap();
        requests
            .finish_delivery(id, text(&retry, "deliveryId"), "unknown")
            .unwrap();
        let response = host
            .call("desktop.managerRequestSend", params)
            .await
            .unwrap();
        assert_eq!(response["delivery"], "unknown");
        assert_eq!(
            requests.host_request("manager", id).unwrap()["attempts"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        hub.shutdown().unwrap();
        engine.shutdown().await.unwrap();
    }
}
