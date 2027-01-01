//! Pure launch resolution, before any token, worktree, or process is created.
//! The runtime intentionally withholds launch.spawn until its admission,
//! workflow, tool-facade and plugin preparation stages are connected.
use crate::model_selection::{context_for_new_spawn, manager_preferences, normalize_model_input};
use crate::services::{
    accounts::profiles::{Profile, environment},
    launch::models::resolve_spawn_binary,
    platform::paths,
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Plan {
    pub provider: String,
    pub session_id: String,
    pub endpoint: &'static str,
    pub request: Value,
    pub metadata: Value,
    pub full_access: bool,
    pub mcp_item_ids: Vec<String>,
    /// Claude launches with `--strict-mcp-config` even with no library
    /// servers selected (`agents.ignoreExternalMcp`): `.mcp.json`, project
    /// and user servers are skipped; the facade and library picks still load.
    pub strict_mcp: bool,
    /// Launch with the project's shared notes in place of the Provider's own
    /// memory (`agents.sharedMemory`): Claude and Codex, not in a terminal.
    /// `session_facade` does it, and leaves out the Lookout, which has its own
    /// notes, and an `isolated` launch.
    pub shared_memory: bool,
    /// Runs in a checkout of somebody else's code (see [`isolate`]): library
    /// servers come from the user's own library only.
    pub isolated: bool,
}
impl Plan {
    pub fn receipt(&self, response: &Value) -> Result<Value> {
        let id = response["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("spawn response missing session_id"))?;
        let mut receipt = json!({"sessionId":id,"fullAccess":self.full_access});
        if self.request["first_message"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            receipt["messageQueued"] =
                json!(response["first_message_queued"].as_bool().unwrap_or(false));
            if response["message_uuid"].is_string() {
                receipt["messageUuid"] = response["message_uuid"].clone();
            }
        }
        Ok(receipt)
    }
}
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn pinned(args: &[String], flag: &str) -> bool {
    args.iter()
        .any(|a| a == flag || a.starts_with(&format!("{flag}=")))
}
/// Whether a profile's (or ACP agent's) own arguments start it without
/// permission checks, whatever mode the launch names. The session's row says
/// so (`settings.argsSkipPermissions`), for `sessions::full_access`.
pub(crate) fn args_skip_permissions(args: &[String]) -> bool {
    let word = |arg: &str| {
        let arg = arg.to_ascii_lowercase();
        [
            // Claude, Codex; Claude's and Copilot's modes; Codex's settings.
            "dangerously",
            "bypasspermissions",
            "--yolo",
            "--allow-all",
            "danger-full-access",
        ]
        .iter()
        .any(|sign| arg.contains(sign))
            || (arg.contains("approval") && arg.contains("never"))
    };
    args.iter().any(|arg| word(arg))
        // A flag and its value may be two arguments.
        || args
            .windows(2)
            .any(|pair| (pair[0].contains("approval") || pair[0] == "-a") && pair[1].eq_ignore_ascii_case("never"))
}
/// The provider a spawn that names none launches on (the manager aside, which
/// reads `agents.managerProvider`).
pub const DEFAULT_PROVIDER: &str = "claude";
/// The provider this launch runs on: the one it names, else a manager's
/// configured one, else [`DEFAULT_PROVIDER`].
pub fn launch_provider(params: &Value, config: &Value) -> String {
    if let Some(named) = params["provider"].as_str().filter(|p| !p.is_empty()) {
        return named.to_owned();
    }
    let configured = text(&config["agents"], "managerProvider").trim();
    if params["manager"] == true
        && [
            "claude",
            "codex",
            "antigravity",
            "copilot",
            "opencode",
            "pi",
        ]
        .contains(&configured)
    {
        configured.into()
    } else {
        DEFAULT_PROVIDER.into()
    }
}
/// A profile the launch did not name brings its account, not its choices:
/// a model or effort the launch asks for wins over the profile's pin, and
/// its access is only ever what the launch says.
pub fn yield_to_launch(profile: &mut Profile, params: &Value) {
    if !text(params, "model").trim().is_empty() || !text(params, "modelIdentity").trim().is_empty()
    {
        unpin(&mut profile.extra_args, "--model", true);
    }
    if !text(params, "effort").trim().is_empty() {
        unpin(&mut profile.extra_args, "--effort", true);
    }
    unpin(&mut profile.extra_args, "--permission-mode", true);
    for flag in [
        "--dangerously-skip-permissions",
        "--allow-dangerously-skip-permissions",
        "--dangerously-bypass-approvals-and-sandbox",
        "--yolo",
    ] {
        unpin(&mut profile.extra_args, flag, false);
    }
}
/// Drop `flag` (and its separate value, where it takes one) from `args`.
fn unpin(args: &mut Vec<String>, flag: &str, valued: bool) {
    let mut kept = Vec::with_capacity(args.len());
    let mut rest = std::mem::take(args).into_iter().peekable();
    while let Some(arg) = rest.next() {
        if arg == flag {
            if valued {
                rest.next_if(|value| !value.starts_with("--"));
            }
        } else if !arg.starts_with(&format!("{flag}=")) {
            kept.push(arg);
        }
    }
    *args = kept;
}
/// The model a profile's own CLI arguments pin (`--model`), if any.
pub fn profile_model(args: &[String]) -> Option<String> {
    let mut model = None;
    for (index, arg) in args.iter().enumerate() {
        let value = if arg == "--model" {
            args.get(index + 1)
                .filter(|s| !s.starts_with("--"))
                .map(String::as_str)
        } else {
            arg.strip_prefix("--model=")
        };
        if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
            model = Some(value.into());
        }
    }
    model
}

/// What the host knows about a launch's recorded parent. Permission
/// preference only: no token scope or host authority is inferred from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lineage {
    /// A Fleet Manager is an ancestor (`agents.fleetFullAccess`).
    pub fleet: bool,
    /// The parent is a known session of this hub (`agents.childFullAccess`).
    pub local_child: bool,
    /// The assistant's own launch or resume, or one it asked for
    /// (`agents.lookout.fullAccess`). What it asks for has no parent, so
    /// neither grant above can reach it.
    pub assistant: Option<Assistant>,
}

/// How a launch relates to the hub's assistant (the Lookout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assistant {
    /// Its own session, launched or resumed.
    Own,
    /// A session it started for the user.
    Started,
}

impl From<bool> for Lineage {
    fn from(fleet: bool) -> Self {
        Self {
            fleet,
            ..Self::default()
        }
    }
}
/// Why no agent of `provider` is started, on this machine or another.
pub(crate) fn unsupported(provider: &str) -> Option<&'static str> {
    match provider {
        "pi" => Some(
            "Pi is not supported for Workspacer agent spawning: Pi has no MCP bridge, so it cannot receive the required Workspacer tools",
        ),
        "opencode" => Some(
            "OpenCode is not supported for Workspacer agent spawning: the adapter does not work with current OpenCode versions. Choose another provider",
        ),
        _ => None,
    }
}

pub fn resolve(
    params: &Value,
    config: &Value,
    profile: Option<&Profile>,
    home: &Path,
    new_id: &str,
    lineage: impl Into<Lineage>,
) -> Result<Plan> {
    let lineage = lineage.into();
    let fleet_parent = lineage.fleet;
    if !params.is_object() {
        bail!("spawn parameters must be an object");
    }
    for key in [
        "provider",
        "transport",
        "cwd",
        "model",
        "modelIdentity",
        "effort",
        "profileId",
        "permissionMode",
        "resumeSessionId",
        "label",
        "parentSessionId",
        "jobId",
        "continuesFrom",
        "accountFrom",
        "role",
        "message",
        "messageUuid",
        "acpAgent",
    ] {
        if params
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            bail!("{key} must be a string");
        }
    }
    for key in [
        "manager",
        "exactModel",
        "skipPermissions",
        "mcpFacade",
        "fleetFullAccess",
        "toolsAsk",
    ] {
        if params
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.is_boolean())
        {
            bail!("{key} must be a boolean");
        }
    }
    for key in ["cols", "rows"] {
        if params
            .get(key)
            .is_some_and(|value| !value.is_null() && value.as_u64().is_none())
        {
            bail!("{key} must be a nonnegative integer");
        }
    }
    let manager = params["manager"] == true;
    let resume = text(params, "resumeSessionId");
    let provider = launch_provider(params, config);
    if let Some(why) = unsupported(&provider) {
        bail!(why);
    }
    if !["claude", "codex", "antigravity", "copilot", "acp"].contains(&provider.as_str()) {
        bail!("unknown provider");
    }
    // An ACP launch names a configured agent; its command, argv and env come
    // only from `acp.agents`, never from the caller.
    let acp = if provider == "acp" {
        Some(super::acp_agents::configured_agent(
            config,
            text(params, "acpAgent"),
        )?)
    } else {
        if !text(params, "acpAgent").trim().is_empty() {
            bail!("acpAgent only applies to provider acp");
        }
        None
    };
    let requested_cwd = text(params, "cwd").trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let cwd = paths::canonicalize(if requested_cwd.is_empty() {
        home
    } else {
        Path::new(requested_cwd)
    })?;
    let mut model = text(params, "model").to_owned();
    let mut identity = text(params, "modelIdentity").to_owned();
    let mut effort = text(params, "effort").to_owned();
    let mut window_set = params.get("contextWindow").is_some();
    let mut window = match params.get("contextWindow") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|w| *w > 0)
                .ok_or_else(|| anyhow!("invalid-context-window"))?,
        ),
    };
    if manager && resume.is_empty() {
        let preferences = manager_preferences(&config["agents"], false)?;
        if model.trim().is_empty() && identity.trim().is_empty() {
            model = text(&preferences["managerModels"], &provider).trim().into();
        }
        if effort.trim().is_empty() {
            effort = text(&preferences["managerEfforts"], &provider)
                .trim()
                .into();
        }
        if !window_set && let Some(value) = preferences["managerContextWindows"].get(&provider) {
            window = value.as_u64();
            window_set = true;
        }
    }
    // Profiles carry extra argv and env for a built-in provider; an ACP
    // agent's whole launch is its config entry.
    let profile = profile.filter(|p| acp.is_none() && p.serves(&provider));
    let mut mcp_item_ids = match params.get("mcpItemIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow!("mcpItemIds must contain strings"))
            })
            .collect::<Result<Vec<_>>>()?,
        Some(_) => bail!("mcpItemIds must be an array"),
    };
    if let Some(profile) = profile.filter(|p| p.provider.is_empty()) {
        mcp_item_ids.extend(profile.mcp_item_ids.clone());
    }
    if provider != "claude" && !mcp_item_ids.is_empty() {
        bail!("selected library MCP servers require the Claude provider");
    }
    let mut extras = profile.map(|p| p.extra_args.clone()).unwrap_or_default();
    if provider == "claude" {
        if let Some(pinned) = profile_model(&extras) {
            model = pinned;
            identity.clear();
            window = None;
        }
        if !(manager && !resume.is_empty())
            && model.trim().is_empty()
            && identity.trim().is_empty()
            && window.is_none()
        {
            model = text(&config["claude"], "defaultModel").into();
            window = config["claude"]["contextWindow"].as_u64();
        }
    } else if !window_set {
        window = context_for_new_spawn(&provider, window, !resume.is_empty());
    }
    let selection = normalize_model_input(
        &provider,
        (!model.trim().is_empty()).then_some(model.as_str()),
        (!identity.trim().is_empty()).then_some(identity.as_str()),
        window,
    )
    .map_err(|e| anyhow!("invalid {provider} model selection: {}", e.code()))?;
    if let Some(selection) = selection {
        model = selection.legacy_model;
        identity = selection.selection.model;
        window = selection.selection.context_window;
    }
    let mut skip = params["skipPermissions"].as_bool().unwrap_or(
        config["claude"]["skipPermissionsDefault"] == true
            || matches!(
                text(&config["claude"], "defaultPermissionMode"),
                "bypassPermissions" | "yolo"
            ),
    );
    let mut mode = text(params, "permissionMode").to_owned();
    // A sandboxed Codex level is less than any setting below would give, and
    // it was asked for by name.
    let codex_access = super::codex_access::named(&provider, &mode)?;
    let grants = codex_access.is_none();
    skip &= grants;
    // A resume keeps the access it was launched with (its launch record's,
    // restored by the coordinator): never widened by the lineage grant.
    if grants
        && config["agents"]["fleetFullAccess"] == true
        && (manager || fleet_parent)
        && resume.is_empty()
    {
        skip = true;
        mode.clear();
    }
    // The user's explicit "child agents start with full access" choice. It
    // is the provider's own approval policy (Claude bypassPermissions, Codex
    // full access), never a Workspacer approval gate, facade scope or token
    // grant. Only NEW launches whose recorded parent is a session of this hub
    // take it; resumes and running sessions keep what they were started with.
    if grants
        && config["agents"]["childFullAccess"] == true
        && lineage.local_child
        && resume.is_empty()
        && !manager
    {
        skip = true;
        mode.clear();
    }
    // The assistant and the sessions it starts (on unless turned off). Its
    // own session takes this on a resume too, so one recorded before this
    // was on stops asking; a session it started keeps what it had.
    if grants
        && crate::services::shell::config::lookout_full_access(config)
        && match lineage.assistant {
            Some(Assistant::Own) => true,
            Some(Assistant::Started) => resume.is_empty(),
            None => false,
        }
    {
        skip = true;
        mode.clear();
    }
    let transport = if matches!(text(params, "transport"), "pty" | "stream") {
        text(params, "transport")
    } else if matches!(text(&config[&provider], "transport"), "pty" | "stream") {
        text(&config[&provider], "transport")
    } else {
        // Terminal mode (`pty`) is opt-in, for Claude as for the rest.
        "stream"
    };
    let session_id = if resume.is_empty() { new_id } else { resume };
    if session_id.is_empty() {
        bail!("launch requires a session identity");
    }
    let binary = match &acp {
        Some(agent) => agent.command.clone(),
        None => resolve_spawn_binary(&provider, config),
    };
    let mut env = profile.map(|p| environment(p, home)).unwrap_or_default();
    if let Some(agent) = &acp {
        extras = agent.args.clone();
        env.extend(agent.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    let managed = provider != "claude" || transport == "stream";
    let mut request = if managed {
        let mut request =
            json!({"provider":provider,"cwd":cwd,"bin":binary,"session_id":session_id,"yolo":skip});
        if matches!(provider.as_str(), "claude" | "antigravity" | "acp") {
            request["permission_mode"] = json!(if mode.is_empty() { "default" } else { &mode });
        }
        if let Some(agent) = &acp {
            request["acp_agent"] = json!(agent.id);
        }
        if provider == "codex" {
            request["transport"] = json!(transport);
            if let Some(level) = codex_access {
                request["permission_mode"] = json!(level.as_str());
            }
            // Opt-in only (default off): Codex's experimental app-server API
            // — background-terminal stop/list and plan (collaboration) mode.
            if config["codex"]["experimentalApi"] == true {
                request["codex_experimental_api"] = json!(true);
            }
            if let Some(profile) = profile.filter(|p| !p.preset.is_empty()) {
                extras.extend(["-p".into(), profile.preset.clone()]);
            }
        }
        if matches!(
            provider.as_str(),
            "claude" | "codex" | "antigravity" | "acp"
        ) && !resume.is_empty()
        {
            request["resume"] = json!(resume);
        }
        if !effort.is_empty() {
            request["effort"] = json!(effort);
        }
        // Only where someone types: a manager, the assistant and the agents
        // other agents start are mostly driven by messages, so their
        // suggestions would cost and never be read.
        if provider == "claude"
            && crate::services::shell::config::prompt_suggestions(config)
            && !manager
            && !fleet_parent
            && lineage.assistant.is_none()
            && text(params, "parentSessionId").is_empty()
        {
            // The engine drops it for a CLI that does not have it.
            unpin(&mut extras, "--prompt-suggestions", true);
            extras.extend(["--prompt-suggestions".into(), "true".into()]);
        }
        if !extras.is_empty() {
            request["extra_args"] = json!(extras);
        }
        request
    } else {
        let mut argv = vec![binary];
        argv.extend(extras.clone());
        for (flag, value) in [("--model", model.trim()), ("--effort", effort.trim())] {
            if !value.is_empty() && !pinned(&extras, flag) {
                argv.extend([flag.into(), value.into()]);
            }
        }
        let bypass = skip || mode == "bypassPermissions";
        if bypass && !pinned(&extras, "--dangerously-skip-permissions") {
            argv.push("--dangerously-skip-permissions".into());
        }
        if !mode.is_empty()
            && mode != "default"
            && mode != "bypassPermissions"
            && !bypass
            && !pinned(&extras, "--permission-mode")
        {
            argv.extend(["--permission-mode".into(), mode.clone()]);
        }
        if !resume.is_empty() {
            argv.extend(["--resume".into(), resume.into()]);
        } else if !pinned(&extras, "--session-id") {
            argv.extend(["--session-id".into(), session_id.into()]);
        }
        json!({"argv":argv,"cwd":cwd,"session_id":session_id,"cols":params["cols"].as_u64().filter(|n|*n>0).unwrap_or(120),"rows":params["rows"].as_u64().filter(|n|*n>0).unwrap_or(32)})
    };
    if !model.is_empty() {
        request["model"] = json!(model);
    }
    if !identity.is_empty() {
        request["model_identity"] = json!(identity);
    }
    if let Some(window) = window {
        request["context_window"] = json!(window);
    }
    if !env.is_empty() {
        request["env"] = json!(env);
    }
    if !text(params, "message").is_empty() {
        request["first_message"] = params["message"].clone();
        // The caller's own name for it; a terminal's prompt carries none.
        if managed && !text(params, "messageUuid").is_empty() {
            request["first_message_uuid"] = params["messageUuid"].clone();
        }
    }
    let permission = if matches!(provider.as_str(), "claude" | "antigravity" | "acp") {
        if skip {
            "bypassPermissions"
        } else if mode.is_empty() {
            "default"
        } else {
            &mode
        }
    } else if let Some(level) = codex_access {
        level.as_str()
    } else if skip {
        "yolo"
    } else {
        "ask"
    };
    let mut metadata = json!({"settings":{"permissionMode":permission,"bypassAvailable":skip},"isWakeTarget":manager});
    if !model.is_empty() {
        metadata["settings"]["model"] = json!(model);
    }
    // What a later launch.fork copies so the fork runs the same selection:
    // effort, window and exactness as requested at this launch.
    let mut selection = json!({});
    if !effort.is_empty() {
        selection["effort"] = json!(effort);
    }
    if let Some(window) = window {
        selection["contextWindow"] = json!(window);
    }
    if !identity.is_empty() {
        selection["modelIdentity"] = json!(identity);
    }
    if params["exactModel"] == true {
        selection["exactModel"] = json!(true);
    }
    if !selection.as_object().unwrap().is_empty() {
        metadata["launchSelection"] = selection;
    }
    if let Some(profile) = profile {
        metadata["settings"]["profileId"] = json!(profile.id);
    }
    // Which configured agent ran, so a resume relaunches the same one.
    if let Some(agent) = &acp {
        metadata["settings"]["acpAgent"] = json!(agent.id);
        metadata["settings"]["acpAgentName"] = json!(agent.name);
    }
    if params["toolsAsk"] == true {
        metadata["settings"]["toolsAsk"] = json!(true);
    }
    // The engine leaves such arguments out of a sandboxed Codex session.
    if codex_access.is_none() && args_skip_permissions(&extras) {
        metadata["settings"]["argsSkipPermissions"] = json!(true);
    }
    if !mcp_item_ids.is_empty() {
        metadata["settings"]["mcpItemIds"] = json!(mcp_item_ids);
    }
    // `jobId`: the hub job that launched this session, so clients can show
    // where it came from. Attribution only; it grants nothing.
    // `continuesFrom`: the session this one carries on in another provider
    // (a provider switch), so clients show the two as one conversation.
    // The plan only records it: unlike `parentSessionId` it grants nothing.
    // What belongs to that session moves once this one has started
    // (`SpawnCoordinator::set_carry_over`).
    for key in ["label", "parentSessionId", "jobId", "continuesFrom"] {
        if !text(params, key).is_empty() {
            metadata[key] = params[key].clone();
        }
    }
    // Which agent wrote its first message: search does not take that for the
    // user's. The parent may be another one later.
    let writer = match text(params, "resumeSessionId") {
        "" if !text(params, "message").is_empty() => text(params, "parentSessionId"),
        _ => text(params, "taskedBy"),
    };
    if !writer.is_empty() {
        metadata["taskedBy"] = json!(writer);
    }
    // Opt-in automatic naming (a client that has no name to give). A label the
    // user typed always wins, so a labelled launch never owes a title. The
    // opening request is kept, clipped, in the private journal: for providers
    // that prepend instructions to the first turn, the conversation's first
    // user message is not what the user asked.
    match params.get("autoTitle") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            if text(params, "label").trim().is_empty() {
                metadata["autoTitle"] = json!({"state":"pending",
                    "prompt":crate::services::shell::provider_utilities::clip_prompt(text(params, "message"))});
            }
        }
        Some(_) => bail!("autoTitle must be a boolean"),
    }
    let mut contracts = Vec::new();
    if !manager && !text(params, "parentSessionId").trim().is_empty() {
        contracts.push(super::result_contracts::ESCALATION_CONTRACT.to_owned());
    }
    if let Some(schema) = params.get("resultSchema").filter(|v| !v.is_null()) {
        contracts.push(
            super::result_contracts::result_contract(schema).map_err(|error| anyhow!(error))?,
        );
        metadata["resultSchema"] = schema.clone();
    }
    if !contracts.is_empty() {
        if managed {
            request["instructions"] = json!(contracts.join("\n\n"));
        } else {
            let argv = request["argv"].as_array_mut().unwrap();
            argv.extend([
                json!("--append-system-prompt"),
                json!(contracts.join("\n\n")),
            ]);
            crate::services::launch::session_facade::compose_instructions(argv)?;
        }
    }
    for key in ["taskId", "stage", "workflowStepId", "afterDispatchId"] {
        if let Some(value) = params.get(key).filter(|v| !v.is_null()) {
            if !value.is_string() {
                bail!("{key} must be a string");
            }
            if !value.as_str().unwrap().is_empty() {
                metadata[key] = value.clone();
            }
        }
    }
    let strict_mcp = provider == "claude" && config["agents"]["ignoreExternalMcp"] == true;
    let shared_memory = config["agents"]["sharedMemory"] == true
        && matches!(provider.as_str(), "claude" | "codex")
        && managed
        && request["transport"] != "pty";
    Ok(Plan {
        provider,
        session_id: session_id.into(),
        endpoint: if managed {
            "/sessions/spawn-managed"
        } else {
            "/sessions/spawn"
        },
        request,
        metadata,
        full_access: skip,
        mcp_item_ids,
        strict_mcp,
        shared_memory,
        isolated: false,
    })
}

/// Whether `provider` can be started without loading what a checkout says.
pub fn can_isolate(provider: &str) -> Result<()> {
    if !matches!(provider, "claude" | "codex") {
        bail!(
            "this folder holds a pull request under review, somebody else's code; only Claude and Codex can start there without loading its settings"
        );
    }
    Ok(())
}

/// Start in `cwd` without loading what the checkout there says about how to
/// run: it is somebody else's pull request (`worktrees::review_worktree`).
/// Hooks, MCP servers, permissions and skills from its `.claude`, `.mcp.json`
/// and `.codex` are skipped, and `git_config` (`git::foreign_code_guard`)
/// holds for the git commands the agent runs. The user's own
/// settings still apply. What the agent itself decides to run is not limited
/// here: that is the permission mode's part.
pub fn isolate(plan: &mut Plan, cwd: &Path, git_config: &[String]) -> Result<()> {
    can_isolate(&plan.provider)?;
    let key = if plan.endpoint == "/sessions/spawn" {
        "argv"
    } else {
        "extra_args"
    };
    if plan.request[key].is_null() {
        plan.request[key] = json!([]);
    }
    let args = plan.request[key]
        .as_array_mut()
        .ok_or_else(|| anyhow!("invalid provider arguments"))?;
    if plan.provider == "claude" {
        // Not `project` and not `local`: both come with the checkout.
        args.extend([json!("--setting-sources"), json!("user")]);
        plan.strict_mcp = true;
    } else {
        // Codex reads a folder's `.codex` once it is trusted, and a worktree
        // of a trusted project is. An inline table, because a path has dots.
        let mut folders = std::collections::BTreeSet::new();
        for path in [Some(cwd), git_root(cwd).as_deref()].into_iter().flatten() {
            let path = path
                .to_str()
                .ok_or_else(|| anyhow!("the folder's path is not Unicode"))?;
            // Codex names a Windows folder without the verbatim prefix, and
            // in lower case.
            let path = path.strip_prefix(r"\\?\").unwrap_or(path);
            folders.insert(path.to_owned());
            if cfg!(windows) {
                folders.insert(path.to_ascii_lowercase());
            }
        }
        let trust: Vec<String> = folders
            .iter()
            .map(|path| format!("{}={{trust_level=\"untrusted\"}}", json!(path)))
            .collect();
        args.extend([
            json!("-c"),
            json!(format!("projects={{{}}}", trust.join(","))),
            // Its AGENTS.md would speak as the user's own instructions.
            json!("-c"),
            json!("project_doc_max_bytes=0"),
        ]);
    }
    if !plan.request["env"].is_object() {
        plan.request["env"] = json!({});
    }
    // How `git -c` hands its config to the commands it starts.
    let quoted: Vec<String> = git_config
        .iter()
        .map(|pair| format!("'{}'", pair.replace('\'', r"'\''").replace('!', r"'\!'")))
        .collect();
    plan.request["env"]["GIT_CONFIG_PARAMETERS"] = json!(quoted.join(" "));
    // cmd.exe looks for programs in the working directory first.
    if cfg!(windows) {
        plan.request["env"]["NoDefaultCurrentDirectoryInExePath"] = json!("1");
    }
    plan.isolated = true;
    Ok(())
}

fn git_root(cwd: &Path) -> Option<std::path::PathBuf> {
    crate::services::workspace::worktrees::artifact_cleanup::linked_worktree(cwd)
        .ok()
        .flatten()
        .map(|(root, _)| root)
}

/// What the Lookout is told it is, as its system instructions: a template
/// whose `{name}` is the assistant's display name (see [`lookout_doctrine`]).
pub const LOOKOUT_DOCTRINE: &str = include_str!("../../../assets/lookout-doctrine.md");

/// The Lookout doctrine for an assistant called `name` (a name
/// `config::clean_lookout_name` accepted, so it carries no markup).
pub fn lookout_doctrine(name: &str) -> String {
    LOOKOUT_DOCTRINE.trim().replace("{name}", name)
}

/// Turn the Provider's own memory off for a managed stream launch: nothing it
/// kept is read, and it keeps nothing. Its files stay where they are.
pub fn provider_memory_off(plan: &mut Plan) {
    match plan.provider.as_str() {
        "claude" => {
            if !plan.request["env"].is_object() {
                plan.request["env"] = json!({});
            }
            plan.request["env"]["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = json!("1");
        }
        "codex" => {
            if !plan.request["extra_args"].is_array() {
                plan.request["extra_args"] = json!([]);
            }
            let extras = plan.request["extra_args"].as_array_mut().unwrap();
            extras.extend([json!("-c"), json!("features.memories=false")]);
        }
        _ => {}
    }
}

/// The hub's Lookout session: an internal launch role set by the launch
/// operation itself (`SpawnCoordinator::spawn_lookout`, or a resume of a
/// session launched with it), never by a wire spawn key. It runs with the
/// Lookout doctrine as its instructions, Provider-native memory off where
/// the Provider CLI allows it (the hub's Lookout notes are the one memory),
/// and a `lookout` row key clients use to recognise it. `name` is the
/// assistant's display name, which the doctrine calls it.
pub fn lookout_role(plan: &mut Plan, name: &str) -> Result<()> {
    // Only a managed stream launch carries the memory switches below (a
    // PTY launch would bring the Provider's own memory back).
    if plan.endpoint != "/sessions/spawn-managed" || plan.request["transport"] == "pty" {
        bail!(
            "the assistant runs only on the stream transport (its Provider memory stays off there); this launch would use a terminal (PTY)"
        );
    }
    provider_memory_off(plan);
    plan.metadata["lookout"] = json!(true);
    plan.metadata["isWakeTarget"] = json!(false);
    plan.require_contract(&lookout_doctrine(name))
}

impl Plan {
    /// Make sure this launch carries `contract`, exactly once, through the
    /// channel it really reads. A Claude PTY launch (`/sessions/spawn`) never
    /// reads `instructions`: its contracts ride the argv's one
    /// `--append-system-prompt`, composed as `session_facade` composes it.
    /// Every managed launch reads `instructions` (Claude stream as its system
    /// prompt, the others prepended to the first turn).
    pub fn require_contract(&mut self, contract: &str) -> Result<()> {
        if self.endpoint == "/sessions/spawn" {
            let argv = self.request["argv"]
                .as_array_mut()
                .ok_or_else(|| anyhow!("invalid provider arguments"))?;
            crate::services::launch::session_facade::compose_instructions(argv)?;
            let carried = argv.windows(2).any(|pair| {
                pair[0] == "--append-system-prompt"
                    && pair[1]
                        .as_str()
                        .is_some_and(|prompt| prompt.contains(contract))
            });
            if !carried {
                argv.extend([json!("--append-system-prompt"), json!(contract)]);
                crate::services::launch::session_facade::compose_instructions(argv)?;
            }
            return Ok(());
        }
        let mut instructions = self.request["instructions"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if !instructions.contains(contract) {
            if !instructions.is_empty() {
                instructions.push_str("\n\n");
            }
            instructions.push_str(contract);
        }
        self.request["instructions"] = json!(instructions);
        Ok(())
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;

    #[test]
    fn a_checkout_of_a_pull_request_does_not_choose_how_an_agent_runs() {
        let root = tempfile::tempdir().unwrap();
        // A quote and a dot in the path must not end the key early.
        let cwd = root.path().join("we're v1.2");
        std::fs::create_dir(&cwd).unwrap();
        let guard = [
            "core.hooksPath=/dev/null".to_owned(),
            "filter.o'x.clean=".to_owned(),
        ];
        let plan = |provider: &str, transport: &str| {
            let params = json!({"provider":provider,"transport":transport,"cwd":cwd});
            let mut plan = resolve(&params, &json!({}), None, root.path(), "one", false).unwrap();
            isolate(&mut plan, &cwd, &guard).map(|()| plan)
        };
        for (transport, key) in [("pty", "argv"), ("stream", "extra_args")] {
            let plan = plan("claude", transport).unwrap();
            let args = plan.request[key].as_array().unwrap();
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "--setting-sources" && pair[1] == "user"),
                "{args:?}"
            );
            assert!(plan.strict_mcp && plan.isolated);
        }
        let codex = plan("codex", "stream").unwrap();
        let args = serde_json::to_string(&codex.request["extra_args"]).unwrap();
        assert!(args.contains("we're v1.2"), "{args}");
        assert!(
            args.contains("trust_level") && args.contains("untrusted"),
            "{args}"
        );
        assert!(args.contains("project_doc_max_bytes=0"), "{args}");
        assert_eq!(
            codex.request["env"]["GIT_CONFIG_PARAMETERS"],
            r"'core.hooksPath=/dev/null' 'filter.o'\''x.clean='"
        );
        for provider in ["copilot", "antigravity"] {
            assert!(plan(provider, "stream").is_err(), "{provider}");
        }
    }
}

#[cfg(test)]
mod contract_delivery_tests {
    use super::resolve;
    use crate::services::accounts::profiles::Profile;
    use crate::services::launch::result_contracts::ESCALATION_CONTRACT;
    use serde_json::json;

    fn prompts(argv: &serde_json::Value) -> Vec<String> {
        let argv = argv.as_array().unwrap();
        argv.windows(2)
            .filter(|pair| pair[0] == "--append-system-prompt")
            .map(|pair| pair[1].as_str().unwrap().to_owned())
            .collect()
    }

    /// A remote-lease worker's escalation contract reaches a Claude PTY
    /// launch through its argv, once, beside the profile's prompt; a stream
    /// or other-provider launch keeps getting it in `instructions`.
    #[test]
    fn a_required_contract_rides_the_channel_the_launch_reads_once() {
        let root = tempfile::tempdir().unwrap();
        let profile = Profile {
            extra_args: vec!["--append-system-prompt".into(), "PROFILE".into()],
            ..Default::default()
        };
        let plan = |provider: &str, transport: &str, parent: bool| {
            let mut params = json!({"provider":provider,"transport":transport,"cwd":root.path()});
            if parent {
                params["parentSessionId"] = json!("manager");
            }
            resolve(
                &params,
                &json!({}),
                Some(&profile),
                root.path(),
                "worker",
                false,
            )
            .unwrap()
        };

        for parent in [false, true] {
            let mut pty = plan("claude", "pty", parent);
            assert_eq!(pty.endpoint, "/sessions/spawn");
            pty.require_contract(ESCALATION_CONTRACT).unwrap();
            pty.require_contract(ESCALATION_CONTRACT).unwrap();
            let prompts = prompts(&pty.request["argv"]);
            assert_eq!(prompts.len(), 1, "{prompts:?}");
            assert_eq!(prompts[0].matches(ESCALATION_CONTRACT).count(), 1);
            assert!(prompts[0].starts_with("PROFILE\n\n"));
            assert!(pty.request.get("instructions").is_none());
        }

        for (provider, transport) in [
            ("claude", "stream"),
            ("codex", "stream"),
            ("copilot", "stream"),
        ] {
            let mut managed = plan(provider, transport, false);
            assert_eq!(managed.endpoint, "/sessions/spawn-managed");
            let argv_before = managed.request["extra_args"].clone();
            managed.require_contract(ESCALATION_CONTRACT).unwrap();
            managed.require_contract(ESCALATION_CONTRACT).unwrap();
            assert_eq!(
                managed.request["instructions"], ESCALATION_CONTRACT,
                "{provider}"
            );
            assert_eq!(managed.request["extra_args"], argv_before, "{provider}");
            // Beside an existing contract, joined once with the separator.
            let mut worker = plan(provider, transport, true);
            let existing = worker.request["instructions"].as_str().unwrap().to_owned();
            assert!(existing.contains(ESCALATION_CONTRACT));
            worker.require_contract(ESCALATION_CONTRACT).unwrap();
            assert_eq!(worker.request["instructions"], existing.as_str());
            worker.require_contract("OTHER").unwrap();
            assert_eq!(
                worker.request["instructions"],
                format!("{existing}\n\nOTHER")
            );
        }
    }
}

#[cfg(test)]
mod continues_from_tests {
    use super::resolve;
    use serde_json::json;

    /// A provider switch's successor records the session it continues, and
    /// that alone: no parent, no escalation contract, nothing widened.
    #[test]
    fn continues_from_is_recorded_without_a_parents_effects() {
        let root = tempfile::tempdir().unwrap();
        let plan = resolve(
            &json!({"provider":"codex","transport":"stream","cwd":root.path(),
                "continuesFrom":"sess-claude"}),
            &json!({}),
            None,
            root.path(),
            "fixture",
            false,
        )
        .unwrap();
        assert_eq!(plan.metadata["continuesFrom"], "sess-claude");
        assert!(plan.metadata.get("parentSessionId").is_none());
        assert!(plan.request.get("instructions").is_none());
        let refused = resolve(
            &json!({"provider":"codex","cwd":root.path(),"continuesFrom":7}),
            &json!({}),
            None,
            root.path(),
            "fixture",
            false,
        );
        assert!(refused.is_err(), "continuesFrom must be a string");
    }
}

#[cfg(test)]
mod codex_experimental_tests {
    use super::{Assistant, Lineage, resolve};
    use serde_json::{Value, json};

    #[test]
    fn codex_experimental_api_is_opt_in_and_codex_only() {
        let root = tempfile::tempdir().unwrap();
        let plan = |provider: &str, config: serde_json::Value| {
            resolve(
                &json!({"provider":provider,"cwd":root.path()}),
                &config,
                None,
                root.path(),
                "fixture",
                false,
            )
            .unwrap()
            .request
        };
        assert!(
            plan("codex", json!({}))
                .get("codex_experimental_api")
                .is_none()
        );
        assert!(
            plan("codex", json!({"codex":{"experimentalApi":"yes"}}))
                .get("codex_experimental_api")
                .is_none()
        );
        assert_eq!(
            plan("codex", json!({"codex":{"experimentalApi":true}}))["codex_experimental_api"],
            true
        );
        assert!(
            plan("claude", json!({"codex":{"experimentalApi":true}}))
                .get("codex_experimental_api")
                .is_none()
        );
    }

    #[test]
    fn antigravity_spawn_plan_uses_stream_and_passes_permission_mode_and_resume() {
        let root = tempfile::tempdir().unwrap();
        let plan = resolve(
            &json!({
                "provider": "antigravity",
                "cwd": root.path(),
                "model": "gemini-4-neon",
                "effort": "xhigh",
                "permissionMode": "auto",
                "resumeSessionId": "prev-1"
            }),
            &json!({}),
            None,
            root.path(),
            "new-1",
            false,
        )
        .unwrap();
        assert_eq!(plan.provider, "antigravity");
        assert_eq!(plan.endpoint, "/sessions/spawn-managed");
        assert_eq!(plan.request["provider"], "antigravity");
        assert_eq!(plan.request["permission_mode"], "auto");
        assert_eq!(plan.request["model"], "gemini-4-neon");
        assert_eq!(plan.request["effort"], "xhigh");
        assert_eq!(plan.request["resume"], "prev-1");
        assert_eq!(plan.metadata["settings"]["permissionMode"], "auto");
    }

    #[test]
    fn suggestions_are_asked_for_only_where_the_user_types() {
        let root = tempfile::tempdir().unwrap();
        let asks = |mut params: Value, config: Value, lineage: Lineage| {
            params["cwd"] = json!(root.path());
            let plan = resolve(&params, &config, None, root.path(), "new-1", lineage).unwrap();
            let args = plan.request["extra_args"].as_array().cloned();
            args.unwrap_or_default()
                .windows(2)
                .any(|pair| pair == [json!("--prompt-suggestions"), json!("true")])
        };
        let on = || json!({"sessions": {"promptSuggestions": true}});
        let own = || json!({"provider": "claude"});
        assert!(asks(own(), on(), Lineage::default()));
        assert!(
            !asks(own(), json!({}), Lineage::default()),
            "off by default"
        );
        let odd = json!({"sessions": {"promptSuggestions": "yes"}});
        assert!(!asks(own(), odd, Lineage::default()));
        // A resume of the user's own session keeps them.
        let resumed = json!({"provider": "claude", "resumeSessionId": "old-1"});
        assert!(asks(resumed, on(), Lineage::default()));
        for driven in [
            json!({"provider": "codex"}),
            json!({"provider": "claude", "transport": "pty"}),
            json!({"provider": "claude", "manager": true}),
            json!({"provider": "claude", "parentSessionId": "boss"}),
        ] {
            assert!(!asks(driven.clone(), on(), Lineage::default()), "{driven}");
        }
        let assistant = Lineage {
            assistant: Some(Assistant::Own),
            ..Default::default()
        };
        assert!(!asks(own(), on(), assistant));
    }

    #[test]
    fn arguments_that_turn_permission_checks_off_are_recognised() {
        let args = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            super::args_skip_permissions(&args)
        };
        for off in [
            &["--dangerously-skip-permissions"][..],
            &["--permission-mode", "bypassPermissions"],
            &["--permission-mode=bypassPermissions"],
            &["--dangerously-bypass-approvals-and-sandbox"],
            &["--yolo"],
            &["--allow-all-tools"],
            &["-c", "approval_policy=\"never\""],
            &["--ask-for-approval", "never"],
            &["--sandbox", "danger-full-access"],
        ] {
            assert!(args(off), "{off:?}");
        }
        for on in [
            &[][..],
            &["--model", "opus"],
            &["--permission-mode", "plan"],
            &["--ask-for-approval", "on-request"],
        ] {
            assert!(!args(on), "{on:?}");
        }
    }

    #[test]
    fn claude_spawn_plan_passes_auto_permission_mode_without_bypass() {
        let root = tempfile::tempdir().unwrap();
        let stream = resolve(
            &json!({
                "provider": "claude",
                "transport": "stream",
                "cwd": root.path(),
                "skipPermissions": false,
                "permissionMode": "auto"
            }),
            &json!({}),
            None,
            root.path(),
            "new-stream",
            false,
        )
        .unwrap();
        assert_eq!(stream.endpoint, "/sessions/spawn-managed");
        assert_eq!(stream.request["permission_mode"], "auto");
        assert_eq!(stream.request["yolo"], false);
        assert_eq!(stream.metadata["settings"]["permissionMode"], "auto");
        assert!(!stream.full_access);

        let pty = resolve(
            &json!({
                "provider": "claude",
                "transport": "pty",
                "cwd": root.path(),
                "skipPermissions": false,
                "permissionMode": "auto"
            }),
            &json!({}),
            None,
            root.path(),
            "new-pty",
            false,
        )
        .unwrap();
        let argv: Vec<&str> = pty.request["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(argv.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        assert!(!argv.contains(&"--dangerously-skip-permissions"));
        assert_eq!(pty.metadata["settings"]["permissionMode"], "auto");
        assert!(!pty.full_access);
    }

    #[test]
    fn the_lookout_role_turns_provider_memory_off_and_refuses_a_terminal() {
        use crate::services::launch::spawn_plan::lookout_role;
        let root = tempfile::tempdir().unwrap();
        let plan = |provider: &str, transport: &str| {
            resolve(
                &json!({"provider": provider, "transport": transport, "cwd": root.path()}),
                &json!({}),
                None,
                root.path(),
                "lookout-1",
                false,
            )
            .unwrap()
        };
        let mut claude = plan("claude", "stream");
        lookout_role(&mut claude, "Iris").unwrap();
        assert_eq!(
            claude.request["env"]["CLAUDE_CODE_DISABLE_AUTO_MEMORY"],
            "1"
        );
        assert_eq!(claude.metadata["lookout"], true);
        assert_eq!(claude.metadata["isWakeTarget"], false);
        assert!(
            claude.request["instructions"]
                .as_str()
                .unwrap()
                .contains("You are Iris, the user's assistant on this machine")
        );
        assert!(
            !claude.request["instructions"]
                .as_str()
                .unwrap()
                .contains("{name}")
        );
        let mut codex = plan("codex", "stream");
        lookout_role(&mut codex, "Juno").unwrap();
        let extras: Vec<&str> = codex.request["extra_args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            extras
                .windows(2)
                .any(|w| w == ["-c", "features.memories=false"])
        );
        // A terminal (PTY) launch would bring the Provider's memory back.
        for provider in ["claude", "codex"] {
            let mut pty = plan(provider, "pty");
            let error = lookout_role(&mut pty, "Juno").unwrap_err().to_string();
            assert!(error.contains("stream transport"), "{provider}: {error}");
            assert!(pty.metadata.get("lookout").is_none());
        }
    }
}
