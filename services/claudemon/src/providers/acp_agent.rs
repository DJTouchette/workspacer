//! Any agent that speaks the Agent Client Protocol, configured by the user
//! under `acp.agents: [{id, name, command, args, env}]`, on the shared ACP
//! driver ([`super::acp`]).
//!
//! - **Launch:** argv only, never a shell. The command is a bare name found
//!   on `PATH`, an absolute path, or `~/…`; a relative path (`./x`, `bin/x`)
//!   is refused, because it would run whatever the session's cwd holds.
//! - **Tools:** the Workspacer MCP facade and the per-session question shim
//!   (`POST /mcp/ask/:session_id`, its stand-in for `AskUserQuestion`) go in
//!   `session/new`'s `mcpServers` as `{name, type:"http", url, headers:[]}`,
//!   only when the agent advertises `mcpCapabilities.http`.
//! - **Role instructions:** prepended to the first prompt of every fresh
//!   session (ACP has no system-prompt channel); never for a loaded one.
//! - **Modes:** Workspacer's permission modes map by alias or by advertised
//!   id ([`super::acp::protocol::resolve_mode`]).
//! - **Models:** what the agent reports, else a single `default`.
//! - **Usage:** unknown unless the agent sends a USD cost.
//!
//! Which agent a session runs rides beside `provider: "acp"` as its agent id
//! (`acp_agent` on `/sessions/spawn-managed`). The hub resolves the command
//! from its own config; `GET /providers/acp/models?agent=<id>` resolves it
//! through the host-installed [`AcpAgentResolver`], never from the request.
//!
//! **Trust boundary.** `/sessions/spawn-managed` trusts its loopback caller
//! for `bin`, `args` and `env`, as it does for every provider: the hub that
//! owns this engine resolves them from `acp.agents` (owner-only config) and
//! the engine runs what it is given. Only the model probe resolves an agent
//! here, by id, through the host's resolver.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::process::Command;

use super::acp::protocol::{self as acp, AgentCaps, ModeCatalog, ModeTarget};
use super::acp::{Preset, Run, Sidecar};
use super::{Facade, ModelInfo};
use crate::agent_shim::EngineRecord;
use crate::session::state::Provider;
use crate::session::{ConversationStore, SessionStore};

/// One configured ACP agent, as the host's config defines it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AcpAgentDef {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// The host's trusted lookup of a configured agent by id (see
/// [`crate::daemon::embedded::EmbeddedClient::set_acp_agents`]).
pub type AcpAgentResolver = Arc<dyn Fn(&str) -> Option<AcpAgentDef> + Send + Sync>;

/// Why `command` cannot be an ACP agent's command, if it cannot: empty, or a
/// relative path. Allowed: a bare name (found on `PATH`), an absolute path,
/// or `~/…`.
pub fn command_problem(command: &str) -> Option<String> {
    let command = command.trim();
    if command.is_empty() {
        return Some("an ACP agent needs a command".into());
    }
    if command.starts_with("~/") || (cfg!(windows) && command.starts_with("~\\")) {
        return None;
    }
    if Path::new(command).is_absolute() || is_windows_absolute(command) {
        return None;
    }
    if command.contains('/') || command.contains('\\') || command == "." || command == ".." {
        return Some(format!(
            "ACP agent command `{command}` is a relative path; use a name on PATH, an absolute path, or ~/"
        ));
    }
    None
}

fn is_windows_absolute(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// The program to run for `command`: `~/` expanded against `home`.
pub fn resolve_command(command: &str, home: Option<&Path>) -> String {
    crate::harness_bin::expand_home(command.trim(), home, cfg!(windows))
}

/// Where `command` is: the absolute path when it exists, else the first
/// `search_path` entry holding the bare name (`.cmd`, `.exe`, then bare on
/// Windows). `None` for a relative command or one that is not there.
pub fn find_command(
    command: &str,
    home: Option<&Path>,
    search_path: &std::ffi::OsStr,
    windows: bool,
) -> Option<PathBuf> {
    if command_problem(command).is_some() {
        return None;
    }
    let resolved = resolve_command(command, home);
    let path = Path::new(&resolved);
    if path.is_absolute() || is_windows_absolute(&resolved) {
        return path.is_file().then(|| path.to_path_buf());
    }
    let names: Vec<String> = if windows {
        vec![
            format!("{resolved}.cmd"),
            format!("{resolved}.exe"),
            resolved.clone(),
        ]
    } else {
        vec![resolved.clone()]
    };
    std::env::split_paths(search_path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

/// Spawn-time configuration for one configured agent's session. Serialized
/// beside an agent shim so a later engine can drive the same agent again.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SpawnConfig {
    pub session_id: String,
    pub cwd: String,
    /// The configured agent's id.
    pub agent: String,
    /// Its display name, for errors and notices.
    pub name: String,
    /// The command as configured (`~/` expanded at launch).
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub resume: Option<String>,
    /// The resume must rejoin the recorded session or fail (never fresh).
    #[serde(default)]
    pub require_resume: bool,
    pub yolo: bool,
    pub facade: Facade,
    /// What the session used in its earlier lives.
    #[serde(default)]
    pub used: crate::session::state::Used,
    /// How long `initialize` and `session/new` may take, and how long a
    /// `session/load` may go without a line, in milliseconds; `None` is
    /// [`super::acp::driver::HANDSHAKE_TIMEOUT`] and
    /// [`super::acp::driver::LOAD_IDLE_TIMEOUT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handshake_timeout_ms: Option<u64>,
}

/// One configured agent on the shared ACP driver.
struct AgentPreset {
    cfg: SpawnConfig,
    run: Run,
}

impl AgentPreset {
    fn new(cfg: SpawnConfig) -> Arc<Self> {
        let run = Run {
            session_id: cfg.session_id.clone(),
            cwd: cfg.cwd.clone(),
            model: cfg.model.clone(),
            effort: cfg.effort.clone(),
            permission_mode: cfg.permission_mode.clone(),
            resume: cfg.resume.clone(),
            require_resume: cfg.require_resume,
            yolo: cfg.yolo,
            facade: cfg.facade.clone(),
            used: cfg.used.clone(),
        };
        Arc::new(AgentPreset { cfg, run })
    }
}

/// The per-session question shim's URL, or `None` when the daemon's HTTP API
/// is not up (unit tests).
fn ask_url(session_id: &str) -> Option<String> {
    let api_base = crate::daemon::API_BASE.get()?;
    Some(format!("{api_base}/mcp/ask/{session_id}"))
}

/// `mcpServers` for a configured agent: the facade and the question shim,
/// only when the agent takes HTTP MCP servers.
pub fn mcp_servers(facade: &Facade, ask: Option<String>, caps: &AgentCaps) -> Value {
    if !caps.mcp_http {
        return json!([]);
    }
    let mut servers = Vec::new();
    if let Some(url) = facade
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        servers.push(json!({ "name": "workspacer", "type": "http", "url": url, "headers": [] }));
    }
    if let Some(url) = ask {
        servers
            .push(json!({ "name": "workspacer_ask", "type": "http", "url": url, "headers": [] }));
    }
    Value::Array(servers)
}

impl Preset for AgentPreset {
    fn label(&self) -> &str {
        &self.cfg.name
    }

    fn provider(&self) -> Provider {
        Provider::Acp
    }

    fn run(&self) -> &Run {
        &self.run
    }

    fn command(&self) -> Command {
        let home = crate::harness_bin::home_dir();
        let mut cmd = Command::new(resolve_command(&self.cfg.command, home.as_deref()));
        cmd.args(&self.cfg.args)
            .current_dir(&self.cfg.cwd)
            .envs(&self.cfg.env);
        cmd
    }

    fn shim_record(&self) -> EngineRecord {
        EngineRecord {
            session_id: self.cfg.session_id.clone(),
            provider: "acp".into(),
            transport: "acp".into(),
            config: serde_json::to_value(&self.cfg).unwrap_or_default(),
        }
    }

    fn sidecar(&self) -> Sidecar {
        Sidecar::agent(&self.cfg.agent)
    }

    fn tools_need_http_mcp(&self) -> bool {
        true
    }

    fn handshake_timeout(&self) -> std::time::Duration {
        self.cfg
            .handshake_timeout_ms
            .map(std::time::Duration::from_millis)
            .unwrap_or(super::acp::driver::HANDSHAKE_TIMEOUT)
    }

    fn load_idle_timeout(&self) -> std::time::Duration {
        self.cfg
            .handshake_timeout_ms
            .map(std::time::Duration::from_millis)
            .unwrap_or(super::acp::driver::LOAD_IDLE_TIMEOUT)
    }

    fn mcp_servers(&self, caps: &AgentCaps) -> Value {
        if !caps.mcp_http && self.cfg.facade.mcp_url.is_some() {
            tracing::warn!(
                session = %self.cfg.session_id,
                agent = %self.cfg.agent,
                "ACP agent does not advertise HTTP MCP servers; Workspacer tools are not available to it"
            );
        }
        mcp_servers(&self.cfg.facade, ask_url(&self.cfg.session_id), caps)
    }

    fn prepends_instructions(&self) -> bool {
        true
    }

    fn resolve_mode(&self, requested: &str, modes: &ModeCatalog) -> Result<ModeTarget, String> {
        acp::resolve_mode(requested, modes, &self.cfg.name)
    }

    fn observed_mode(&self, mode_id: &str, yolo: bool, modes: &ModeCatalog) -> String {
        acp::observed_mode(mode_id, yolo, modes).to_owned()
    }
}

/// Spawn a configured agent's session and drive it until termination.
pub fn spawn_session(store: SessionStore, conv: ConversationStore, cfg: SpawnConfig) {
    super::acp::driver::spawn(store, conv, AgentPreset::new(cfg));
}

/// Pick up a configured agent a previous engine left running under a shim.
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
) -> tokio::sync::oneshot::Receiver<()> {
    let cfg: SpawnConfig = match serde_json::from_value(found.record.config.clone()) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return tokio::sync::oneshot::channel().1;
        }
    };
    super::acp::driver::reattach(store, conv, AgentPreset::new(cfg), found)
}

/// The catalog when the agent reports no models: its own default.
fn default_catalog() -> Vec<ModelInfo> {
    vec![ModelInfo {
        id: "default".into(),
        label: "Default".into(),
        default: true,
        effort_levels: Vec::new(),
        default_effort: None,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    }]
}

/// A short hash of an agent's env for the model cache key: a changed env is
/// a different catalog, and the values never appear in the key.
fn env_hash(env: &HashMap<String, String>) -> String {
    let mut pairs: Vec<(&String, &String)> = env.iter().collect();
    pairs.sort();
    let mut hash: u64 = 0xcbf29ce484222325;
    for (key, value) in pairs {
        for byte in key.bytes().chain([0xff]).chain(value.bytes()).chain([0xfe]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    format!("{hash:016x}")
}

/// The model cache key for `def`: its id, command, argv and an env hash.
pub fn models_cache_key(def: &AcpAgentDef) -> String {
    format!(
        "acp:{}:{}:{}:{}",
        def.id,
        def.command,
        def.args.join("\u{1f}"),
        env_hash(&def.env)
    )
}

/// The models a configured agent offers, live-queried through a short-lived
/// handshake and cached with the shared provider model cache.
pub async fn list_models(def: AcpAgentDef, cwd: String) -> anyhow::Result<Vec<ModelInfo>> {
    if let Some(problem) = command_problem(&def.command) {
        anyhow::bail!(problem);
    }
    super::cached_or_refresh(models_cache_key(&def), async move {
        let (cmd, label) = probe_command(&def);
        let result = super::acp::driver::probe_session(cmd, &cwd, &label, false, true).await?;
        Ok(offered_models(&result))
    })
    .await
}

/// Start a configured agent now, whatever is cached, and say what it offers
/// or why it does not answer, in its own last words where it has any.
pub async fn test(def: AcpAgentDef, cwd: String) -> anyhow::Result<Vec<ModelInfo>> {
    if let Some(problem) = command_problem(&def.command) {
        anyhow::bail!(problem);
    }
    let (cmd, label) = probe_command(&def);
    let result = super::acp::driver::test_session(cmd, &cwd, &label).await?;
    let models = offered_models(&result);
    super::models::model_cache_put(&models_cache_key(&def), &models);
    Ok(models)
}

fn probe_command(def: &AcpAgentDef) -> (Command, String) {
    let home = crate::harness_bin::home_dir();
    let mut cmd = Command::new(resolve_command(&def.command, home.as_deref()));
    cmd.args(&def.args).envs(&def.env);
    let label = if def.name.trim().is_empty() {
        def.id.clone()
    } else {
        def.name.clone()
    };
    (cmd, label)
}

fn offered_models(session: &serde_json::Value) -> Vec<ModelInfo> {
    let models = acp::parse_acp_models(session);
    if models.is_empty() {
        default_catalog()
    } else {
        models
    }
}

/// A configured agent's [`ProviderAdapter`](super::adapter::ProviderAdapter).
pub struct AcpAgentAdapter;

/// The one ACP agent adapter, returned by [`super::adapter::managed_adapter`].
pub static ADAPTER: AcpAgentAdapter = AcpAgentAdapter;

/// The display name of agent `id`, from the host's config when it knows it.
fn agent_name(id: &str) -> String {
    crate::daemon::ACP_AGENTS
        .read()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|resolve| resolve(id)))
        .map(|def| def.name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_owned())
}

impl super::adapter::ProviderAdapter for AcpAgentAdapter {
    fn provider(&self) -> Provider {
        Provider::Acp
    }

    fn spawn(&self, launch: super::adapter::ManagedLaunch<'_>) {
        let payload = launch.payload;
        launch
            .store
            .set_transport(launch.session_id, crate::session::state::Transport::Stream);
        // `handle_managed` refuses an ACP spawn without an agent id.
        let agent = payload.acp_agent.clone().unwrap_or_default();
        spawn_session(
            launch.store.clone(),
            launch.conv.clone(),
            SpawnConfig {
                session_id: launch.session_id.to_string(),
                cwd: payload.cwd.clone(),
                name: agent_name(&agent),
                agent,
                command: launch.bin,
                args: payload.extra_args.clone(),
                env: payload.env.clone(),
                model: payload.model.clone(),
                effort: payload.effort.clone(),
                permission_mode: payload.permission_mode.clone(),
                resume: payload.resume.clone(),
                require_resume: payload.require_resume,
                yolo: payload.yolo,
                facade: launch.facade,
                used: launch.used,
                handshake_timeout_ms: None,
            },
        );
    }

    fn honours_spawn_env(&self) -> bool {
        true
    }

    fn prepends_instructions(&self) -> bool {
        true
    }

    /// Served by `/providers/acp/models?agent=<id>`, which resolves the agent
    /// through the host (the plain `list_models` has no agent to run).
    fn saves_chats(&self) -> bool {
        true
    }

    fn lists_models(&self) -> bool {
        true
    }

    fn image_use(&self) -> crate::session::images::ImageUse {
        crate::session::images::ImageUse::Inline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_names_absolute_paths_or_home_relative() {
        for ok in [
            "gemini",
            "claude-code-acp",
            "/usr/local/bin/agent",
            "~/bin/agent",
        ] {
            assert_eq!(command_problem(ok), None, "{ok}");
        }
        for bad in [
            "./agent",
            "bin/agent",
            "../agent",
            "",
            "  ",
            ".",
            "sub\\agent",
        ] {
            assert!(command_problem(bad).is_some(), "{bad:?}");
        }
        assert_eq!(
            resolve_command("~/bin/agent", Some(Path::new("/home/u"))),
            "/home/u/bin/agent"
        );
    }

    #[test]
    fn mcp_servers_need_http_support() {
        let facade = Facade {
            mcp_url: Some("http://127.0.0.1:1/mcp".into()),
            instructions: None,
        };
        let http = AgentCaps {
            mcp_http: true,
            ..AgentCaps::default()
        };
        let servers = mcp_servers(&facade, Some("http://127.0.0.1:2/mcp/ask/s".into()), &http);
        assert_eq!(
            servers,
            json!([
                {"name": "workspacer", "type": "http", "url": "http://127.0.0.1:1/mcp", "headers": []},
                {"name": "workspacer_ask", "type": "http", "url": "http://127.0.0.1:2/mcp/ask/s", "headers": []}
            ])
        );
        assert_eq!(
            mcp_servers(&facade, Some("x".into()), &AgentCaps::default()),
            json!([])
        );
    }

    #[test]
    fn the_models_cache_key_hashes_env_values() {
        let mut def = AcpAgentDef {
            id: "g".into(),
            name: "G".into(),
            command: "gemini".into(),
            args: vec!["--experimental-acp".into()],
            env: HashMap::from([("API_KEY".into(), "secret-value".into())]),
        };
        let key = models_cache_key(&def);
        assert!(!key.contains("secret-value"), "{key}");
        def.env.insert("API_KEY".into(), "other".into());
        assert_ne!(models_cache_key(&def), key);
    }

    /// A test starts the agent each time, and a failure is in its own words.
    #[cfg(unix)]
    #[tokio::test]
    async fn testing_an_agent_starts_it_and_quotes_what_it_said() {
        let agent = |script: &str| AcpAgentDef {
            id: format!("test-{}", uuid::Uuid::new_v4()),
            name: "Shell".into(),
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: HashMap::from([("MODEL".into(), "one".into())]),
        };
        let answers = agent(
            r#"read _; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read _; echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s","models":{"currentModelId":"'$MODEL'","availableModels":[{"modelId":"'$MODEL'","name":"One"}]}}}'
read _"#,
        );
        let models = test(answers.clone(), "/".into()).await.unwrap();
        assert_eq!(models[0].id, "one");
        // Cached under the same key; a test asks again all the same.
        assert_eq!(
            list_models(answers.clone(), "/".into()).await.unwrap(),
            models
        );
        let broken = agent("echo 'please log in' >&2; exit 3");
        let error = test(broken.clone(), "/".into()).await.unwrap_err();
        assert!(error.to_string().contains("please log in"), "{error}");
        // The picker's own question never quotes it.
        let error = list_models(broken, "/".into()).await.unwrap_err();
        assert!(!error.to_string().contains("log in"), "{error}");
        // What a session would refuse is no answer.
        let no_session = agent(
            r#"read _; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read _; echo '{"jsonrpc":"2.0","id":2,"result":{}}'; read _"#,
        );
        let error = test(no_session, "/".into()).await.unwrap_err();
        assert!(error.to_string().contains("no sessionId"), "{error}");
        // A wrapper takes the agent it started along.
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("pid");
        let wrapper = agent(&format!(
            "sleep 300 & echo $! > '{}'; exit 3",
            left.display()
        ));
        test(wrapper, "/".into()).await.unwrap_err();
        let pid = std::fs::read_to_string(left).unwrap();
        let stat = format!("/proc/{}/stat", pid.trim());
        // Killed, and until something has reaped it a zombie (Z), then dead (X).
        let runs = || {
            let stat = std::fs::read_to_string(&stat);
            stat.is_ok_and(|stat| !stat.contains(") Z ") && !stat.contains(") X "))
        };
        for _ in 0..100 {
            if !runs() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!runs(), "the agent was left running");
        let missing = AcpAgentDef {
            command: "/no/such/agent".into(),
            ..answers
        };
        let error = format!("{:#}", test(missing, "/".into()).await.unwrap_err());
        assert!(error.contains("failed to launch Shell"), "{error}");
    }
}
