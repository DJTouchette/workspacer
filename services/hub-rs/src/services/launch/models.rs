use crate::model_selection::{
    ModelSelection, claude_argv_model, normalize_model_selection, window_for,
};
use crate::services::{platform::paths, shell::config::Config};
use claudemon::daemon::embedded::Command;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};
use workspacer_kernel::methods;

fn concrete(model: &str) -> Option<(String, Vec<u64>)> {
    let regex = regex::Regex::new(r"^claude-([a-z]+)-(\d+(?:-\d+)*?)(?:-\d{6,})?$").unwrap();
    let captures = regex.captures(model)?;
    Some((
        captures[1].into(),
        captures[2]
            .split('-')
            .map(|n| n.parse().unwrap_or(0))
            .collect(),
    ))
}
/// The bare Claude Code aliases that move with each release.
const ALIAS_FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
fn newer(a: &[u64], b: &[u64]) -> bool {
    (0..a.len().max(b.len()))
        .map(|i| a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0)))
        .find(|o| !o.is_eq())
        .is_some_and(|o| o.is_gt())
}
/// The Claude catalog. `live` is every model id live sessions report
/// running; `alias_runs` pairs what an alias session asked for (`opus`,
/// `opus[1m]`) with the model it reports running. Only those pairs name an
/// alias's version ("Opus 5.5"): a session pinned to `claude-opus-4-1`, or a
/// persisted `seenModels` id (which never recorded what was asked for), says
/// nothing about what `opus` means now.
pub fn catalog(config: &Value, live: &[String], alias_runs: &[(String, String)]) -> Value {
    let persisted = config["seenModels"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let seen: BTreeSet<_> = persisted
        .iter()
        .chain(live)
        .filter_map(|s| normalize_model_selection(s, None).ok().map(|s| s.model))
        .filter(|s| !s.starts_with('<'))
        .collect();
    let canonical = |id: &str| normalize_model_selection(id, None).ok().map(|s| s.model);
    let mut newest = BTreeMap::<String, Vec<u64>>::new();
    for (alias, resolved) in alias_runs {
        let Some(alias) = canonical(alias).filter(|a| ALIAS_FAMILIES.contains(&a.as_str())) else {
            continue;
        };
        if let Some((family, version)) = canonical(resolved).as_deref().and_then(concrete)
            && family == alias
            && newest
                .get(&family)
                .is_none_or(|current| newer(&version, current))
        {
            newest.insert(family, version);
        }
    }
    let seen: Vec<_> = seen
        .into_iter()
        .filter(|id| {
            concrete(id).is_none_or(|(family, version)| newest.get(&family) != Some(&version))
        })
        .collect();
    let mut aliases = Vec::new();
    for (legacy, family, label) in [
        ("fable", "fable", "Fable"),
        ("opus", "opus", "Opus"),
        ("opus[1m]", "opus", "Opus"),
        ("sonnet", "sonnet", "Sonnet"),
        ("sonnet[1m]", "sonnet", "Sonnet"),
        ("haiku", "haiku", "Haiku"),
    ] {
        let selection = normalize_model_selection(legacy, None).unwrap();
        let window = selection
            .context_window
            .or_else(|| window_for(&selection.model))
            .or_else(|| window_for(&format!("claude-{}", selection.model)))
            .expect("builtin model window");
        let label = newest
            .get(family)
            .map(|v| {
                format!(
                    "{label} {}",
                    v.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
                )
            })
            .unwrap_or(label.into());
        let value = claude_argv_model(&ModelSelection {
            model: selection.model.clone(),
            context_window: Some(window),
        })
        .unwrap();
        aliases.push(json!({"model":selection.model,"value":value,"label":label,"contextWindow":window,"context":if window>=1_000_000{format!("{}M",window/1_000_000)}else{format!("{}K",window/1000)}}));
    }
    let selection = normalize_model_selection(
        config["defaultModel"].as_str().unwrap_or(""),
        config["contextWindow"].as_u64(),
    )
    .ok();
    json!({"defaultModel":selection.as_ref().map(|s|s.model.as_str()).unwrap_or(""),"contextWindow":selection.as_ref().and_then(|s|s.context_window),
        "skipPermissionsDefault":config["skipPermissionsDefault"].as_bool().unwrap_or(false),"defaultPermissionMode":config["defaultPermissionMode"].as_str().unwrap_or(""),"aliases":aliases,"seen":seen})
}
/// Put the login's own model list (Claude Code's `initialize` `models`, the
/// rows its `/model` picker shows) ahead of [`catalog`]'s built-in aliases,
/// so a model the account has and the aliases do not name (Mythos, a
/// preview) can be picked. Each row keeps the CLI's `displayName` and
/// `description`. The built-in rows stay after them: the CLI lists no
/// `[1m]` variants, and a client folds rows naming the same model into one.
/// The CLI's `default` row is left out; pickers offer Provider default.
pub fn with_cli_models(mut catalog: Value, cli: &[Value]) -> Value {
    let mut rows = Vec::new();
    for row in cli {
        let Some(value) = row["value"].as_str().map(str::trim) else {
            continue;
        };
        if value.is_empty() || value.eq_ignore_ascii_case("default") {
            continue;
        }
        let Ok(selection) = normalize_model_selection(value, None) else {
            continue;
        };
        let resolved = row["resolvedModel"].as_str().unwrap_or("");
        let window = selection
            .context_window
            .or_else(|| window_for(resolved))
            .or_else(|| window_for(&selection.model))
            .or_else(|| window_for(&format!("claude-{}", selection.model)));
        let Ok(argv) = claude_argv_model(&ModelSelection {
            model: selection.model.clone(),
            context_window: selection.context_window,
        }) else {
            continue;
        };
        let name = row["displayName"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(value);
        let mut out = json!({
            "model": selection.model,
            "value": argv,
            "label": name,
            "displayName": name,
            "source": "cli",
        });
        if let Some(window) = window {
            out["contextWindow"] = json!(window);
            out["context"] = json!(if window >= 1_000_000 {
                format!("{}M", window / 1_000_000)
            } else {
                format!("{}K", window / 1000)
            });
        }
        if let Some(description) = row["description"].as_str().filter(|d| !d.trim().is_empty()) {
            out["description"] = json!(description);
        }
        if row["overflow"].as_bool() == Some(true) {
            out["overflow"] = json!(true);
        }
        rows.push(out);
    }
    if rows.is_empty() {
        return catalog;
    }
    if let Some(builtin) = catalog["aliases"].as_array() {
        rows.extend(builtin.iter().cloned());
    }
    catalog["aliases"] = Value::Array(rows);
    catalog
}

// Which binary a harness launch runs is ONE rule, shared with the engine's own
// probes and the native Settings tab: `claudemon::harness_bin`.
/// The launcher every harness launch, probe and `launch.providers` uses:
/// `agents.binaries.<provider>`, then `WKS_<PROVIDER>_BIN`, then `PATH`, then
/// the bare name.
pub fn resolve_spawn_binary(provider: &str, config: &Value) -> String {
    let configured = claudemon::harness_bin::configured(config, provider);
    claudemon::harness_bin::resolve(provider, configured.as_deref())
}

fn provider_request(
    params: &Value,
    config: &Value,
    home: Option<&Path>,
) -> anyhow::Result<(String, Command)> {
    let provider = params["provider"].as_str().unwrap_or("");
    if !["codex", "copilot", "opencode", "pi", "antigravity", "acp"].contains(&provider) {
        anyhow::bail!(
            "launch.models requires {{ provider: 'claude'|'codex'|'copilot'|'opencode'|'pi'|'antigravity'|'acp' }}"
        );
    }
    // An ACP agent is named by id; the engine looks its command up through
    // the host's resolver, so the request never carries an argv.
    let agent = if provider == "acp" {
        let id = params["acpAgent"].as_str().unwrap_or("");
        Some(super::acp_agents::configured_agent(config, id)?.id)
    } else {
        None
    };
    let requested = params["cwd"].as_str().unwrap_or("");
    let at_home = || {
        let home = home.ok_or_else(|| anyhow::anyhow!("Hub home directory unavailable"))?;
        paths::canonicalize(home)
    };
    // The initial Codex/Antigravity/ACP picker has no project yet. Resolve this explicit
    // discovery request on the hub, never against the client's filesystem.
    let cwd = if matches!(provider, "codex" | "antigravity" | "acp")
        && requested.is_empty()
        && params["useHomeDirectory"].as_bool() == Some(true)
    {
        at_home()?
    } else {
        let cwd = paths::canonicalize(Path::new(requested))?;
        // Asking starts the CLI, and some load plugins or settings from the
        // folder they start in: never from somebody else's pull request.
        if crate::services::workspace::worktrees::review_worktree(&cwd) {
            at_home()?
        } else {
            cwd
        }
    };
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("cwd", &cwd.to_string_lossy());
    if agent.is_some() && params["test"] == true {
        query.append_pair("test", "true");
    }
    match &agent {
        Some(agent) => query.append_pair("agent", agent),
        None => query.append_pair("bin", &resolve_spawn_binary(provider, config)),
    };
    let query = query.finish();
    Ok((
        provider.into(),
        Command::Request {
            method: "GET".into(),
            path: format!("/providers/{provider}/models?{query}"),
            payload: None,
        },
    ))
}

/// `test: true` starts a configured ACP agent on every call and quotes its
/// stderr, which may hold what its `env` gave it: for the owner alone.
fn may_test(caller: &crate::Caller, params: &Value) -> anyhow::Result<()> {
    let owner = caller.keeps_host_trusted_config()
        && crate::services::workspace::tickets::write::in_person(caller);
    if params["test"] == true && !owner {
        anyhow::bail!("Only the server's owner can test an ACP agent.");
    }
    Ok(())
}

fn provider_rows(value: Value) -> Option<Vec<Value>> {
    // Serde also permits tuple-like arrays for structs; Go's JSON object
    // decoder does not. Pin object/null shape before typed deserialization.
    if !value.is_null() && !value.is_object() {
        return None;
    }
    if let Some(rows) = value["models"].as_array()
        && rows.iter().any(|row| !row.is_null() && !row.is_object())
    {
        return None;
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Model {
        id: Option<String>,
        label: Option<String>,
        default: Option<bool>,
        #[serde(rename = "effortLevels")]
        effort_levels: Option<Vec<String>>,
        #[serde(rename = "defaultEffort")]
        default_effort: Option<String>,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Response {
        models: Option<Vec<Option<Model>>>,
    }
    // Go's typed decoder soft-fails the entire response on a wrong field type.
    // Missing/null fields retain zero values, including null model rows.
    let response = serde_json::from_value::<Option<Response>>(value)
        .ok()?
        .unwrap_or_default();
    Some(response.models.unwrap_or_default().into_iter().map(|row| {
        let row = row.unwrap_or_default();
        let mut out = json!({"id":row.id.unwrap_or_default(),"label":row.label.unwrap_or_default(),"default":row.default.unwrap_or_default()});
        if let Some(levels) = row.effort_levels.filter(|l| !l.is_empty()) {
            out["effortLevels"] = json!(levels);
        }
        if let Some(default_effort) = row.default_effort.filter(|s| !s.is_empty()) {
            out["defaultEffort"] = json!(default_effort);
        }
        out
    }).collect())
}
/// How a provider's own documentation installs its CLI on this system. The
/// text the user reads, copies or has a terminal run
/// (`terminals.create { setup: "install" }`), never something a client sends.
pub struct Install {
    pub command: &'static str,
    pub url: &'static str,
}
pub fn install_command(provider: &str, windows: bool) -> Option<Install> {
    let (unix, powershell, url) = match provider {
        "claude" => (
            "curl -fsSL https://claude.ai/install.sh | bash",
            "irm https://claude.ai/install.ps1 | iex",
            "https://code.claude.com/docs/en/setup",
        ),
        "codex" => (
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
            "irm https://chatgpt.com/codex/install.ps1 | iex",
            "https://developers.openai.com/codex/cli",
        ),
        "antigravity" => (
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            "irm https://antigravity.google/cli/install.ps1 | iex",
            "https://antigravity.google/docs/cli/overview",
        ),
        _ => return None,
    };
    Some(Install {
        command: if windows { powershell } else { unix },
        url,
    })
}
/// Before a launch: a provider whose CLI is not found may have been installed
/// since the hub started, so look on the login shell's PATH as it is now.
/// Costs nothing when the CLI is found.
pub async fn look_again_for(provider: &str, config: &Value) {
    use claudemon::harness_bin;
    if install_command(provider, cfg!(windows)).is_none() {
        return;
    }
    let configured = harness_bin::configured(config, provider);
    if harness_bin::resolution(provider, configured.as_deref()).tier == harness_bin::Tier::Bare {
        let _ = tokio::task::spawn_blocking(claudemon::search_path::refresh).await;
    }
}
/// Before a choice that another provider than Claude would win for its want: it
/// may be on the login shell's PATH only, or was installed just now. At most
/// once a minute, as that shell takes its time.
pub async fn look_for_claude(config: &Value) {
    static LOOKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if cfg!(test) || installed("claude", config) || provider_here(config) == "claude" {
        return;
    }
    {
        let mut looked = LOOKED.lock().unwrap_or_else(|p| p.into_inner());
        if looked.is_some_and(|at| at.elapsed().as_secs() < 60) {
            return;
        }
        *looked = Some(std::time::Instant::now());
    }
    look_again_for("claude", config).await;
}
/// One row per provider: the launcher a spawn would run (the same
/// [`resolve_spawn_binary`] rule), whether that file exists here, and which
/// tier chose it (`source`: override, environment, path or missing).
/// `resolvedPath` is null when nothing runnable was found. `install` is how
/// to get it ([`install_command`]).
///
/// `default` marks the one that runs what names none ([`provider_here`]).
pub fn check_all(config: &Value) -> Value {
    use claudemon::harness_bin;
    let search_path = claudemon::search_path::current();
    let default = provider_here(config);
    Value::Array(["claude","codex","antigravity","copilot","opencode","pi"].iter().map(|provider|{
        let custom=config["agents"]["binaries"][provider].as_str().unwrap_or("").trim();
        let chosen=harness_bin::resolution(provider, harness_bin::configured(config, provider).as_deref());
        let resolved=match chosen.tier{
            harness_bin::Tier::Bare=>None,
            _=>harness_bin::locate(&chosen.bin,&search_path,cfg!(windows)),
        };
        let mut row=json!({"provider":provider,"found":resolved.is_some(),"resolvedPath":resolved,"customBin":custom,"source":chosen.tier.as_str()});
        if let Some(install)=install_command(provider,cfg!(windows)){
            row["install"]=json!({"command":install.command,"url":install.url});
        }
        if *provider == default {
            row["default"] = json!(true);
        }
        // What a client may offer: an older hub lists none.
        if *provider=="codex"{
            row[super::codex_access::CAPABILITY]=json!(super::codex_access::levels());
        }
        row
    }).collect())
}
/// The CLI a launch of `provider` would run is on this machine.
fn installed(provider: &str, config: &Value) -> bool {
    use claudemon::harness_bin;
    let custom = harness_bin::configured(config, provider);
    // Tests are the same on a machine with other agents.
    if cfg!(test) && custom.is_none() {
        return provider == "claude" && config["agents"]["binaries"].is_null();
    }
    let chosen = harness_bin::resolution(provider, custom.as_deref());
    !matches!(chosen.tier, harness_bin::Tier::Bare)
        && harness_bin::locate(
            &chosen.bin,
            &claudemon::search_path::current(),
            cfg!(windows),
        )
        .is_some()
}

/// The provider for what names none: Claude where it is installed, else the
/// Fleet Manager's, the Lookout's or the phone pages' (`agents.defaultProvider`),
/// else the first that is. Claude again when
/// none is, so that the error says what is missing.
pub fn provider_here(config: &Value) -> String {
    let agents = &config["agents"];
    let set = |value: &Value| value.as_str().unwrap_or("").trim().to_owned();
    let providers = crate::model_selection::PROVIDERS;
    [
        "claude".into(),
        set(&agents["managerProvider"]),
        set(&agents["lookout"]["provider"]),
        set(&agents["defaultProvider"]),
    ]
    .into_iter()
    .filter(|provider| providers.contains(&provider.as_str()))
    .chain(providers.iter().map(|p| (*p).to_owned()))
    .find(|provider| installed(provider, config))
    .unwrap_or_else(|| "claude".into())
}

/// The Fleet Manager's provider (`agents.managerProvider`), and that of all
/// that follows it. `claude` is there unless someone changed it, so without
/// Claude Code it is no choice and [`provider_here`] decides.
pub fn manager_provider(config: &Value) -> String {
    let set = config["agents"]["managerProvider"]
        .as_str()
        .unwrap_or("")
        .trim();
    if set != "claude" && crate::model_selection::PROVIDERS.contains(&set) {
        return set.to_owned();
    }
    provider_here(config)
}

/// A model of Claude's by its name. Named without a provider it means Claude,
/// installed or not: another would be sent a model that it does not have.
pub fn is_claudes(model: &str) -> bool {
    let model = model.trim().to_lowercase();
    ["claude-", "opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|name| model.starts_with(name))
}

type Engine = Option<claudemon::daemon::embedded::EmbeddedClient>;

/// `launch.models` for Claude: the alias catalog from config, plus the
/// concrete models live sessions run and the aliases that resolved to them.
/// What the login may run is `profile`'s own answer.
async fn claude_models(
    engine: Engine,
    config: Value,
    profile: Option<String>,
) -> anyhow::Result<Value> {
    let mut live = Vec::new();
    let mut alias_runs = Vec::new();
    if let Some(engine) = &engine
        // The models known now: the picker does not wait for transcripts.
        && let Ok(rows) = engine
            .request(Command::Request {
                method: "GET".into(),
                path: "/sessions?ready_usage=true".into(),
                payload: None,
            })
            .await
        && let Some(rows) = rows.as_array()
    {
        for row in rows {
            if let Some(model) = row["usage"]["model"].as_str() {
                live.push(model.to_owned());
                // What the session asked for, when it says.
                if let Some(requested) = row["requested_selection"]["model"]
                    .as_str()
                    .or_else(|| row["requested_model"].as_str())
                {
                    alias_runs.push((requested.to_owned(), model.to_owned()));
                }
            }
        }
    }
    let mut result = catalog(&config["claude"], &live, &alias_runs);
    // What this login's CLI says it may run, when the engine can read it.
    // Without it (no engine, an old CLI, signed out) the built-in aliases
    // still answer.
    if let Some(engine) = engine {
        let path = match profile {
            Some(id) => {
                let mut query = url::form_urlencoded::Serializer::new(String::new());
                query.append_pair("profile", &id);
                format!("/providers/claude/models?{}", query.finish())
            }
            None => "/providers/claude/models".into(),
        };
        let request = Command::Request {
            method: "GET".into(),
            path,
            payload: None,
        };
        match engine.request(request).await {
            Ok(reply) => {
                if let Some(rows) = reply["models"].as_array() {
                    result = with_cli_models(result, rows);
                }
            }
            Err(error) => {
                tracing::debug!(%error, "Claude's own model list is unavailable; built-in aliases only");
            }
        }
    }
    Ok(result)
}

/// `launch.models` for any other provider: the engine asks that Provider
/// CLI for its models in `cwd` and returns the typed rows.
async fn provider_models(
    engine: Engine,
    config: Value,
    home: Option<std::path::PathBuf>,
    params: Value,
) -> anyhow::Result<Value> {
    let (provider, request) = provider_request(&params, &config, home.as_deref())?;
    let Some(engine) = engine else {
        anyhow::bail!("Provider model discovery is unavailable: no execution engine is connected");
    };
    let response = engine.request(request).await;
    let rows = response.as_ref().ok().cloned().and_then(provider_rows);
    response.map_err(|error| anyhow::anyhow!("Could not load {provider} models: {error}"))?;
    let rows =
        rows.ok_or_else(|| anyhow::anyhow!("{provider} returned an invalid model catalog"))?;
    Ok(Value::Array(rows))
}

pub(crate) fn install(
    registrar: &mut crate::Registrar,
    services: &crate::services::Services,
    config: Arc<Config>,
) {
    let engine = services.host.engine.clone();
    let cfg = config.clone();
    let coordinator = services.spawn_coordinator.clone();
    let home = services
        .host
        .home_dir
        .clone()
        .or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()));
    // One model catalog for every provider. Without `provider` (or with
    // `claude`) it answers Claude's alias catalog object; for another
    // provider, that Provider CLI's typed rows.
    registrar.handler(methods::LAUNCH_MODELS, move |caller, params| {
        let (engine, config) = (engine.clone(), cfg.get());
        let home = home.clone();
        let coordinator = coordinator.clone();
        async move {
            may_test(&caller, &params)?;
            match params["provider"].as_str().unwrap_or("") {
                "" | "claude" => {
                    // `profileId`, or the `sessionId` whose account to list.
                    let profile = coordinator
                        .and_then(|launch| launch.models_profile(&params))
                        .map(|profile| profile.id);
                    claude_models(engine, config, profile).await
                }
                _ => provider_models(engine, config, home, params).await,
            }
        }
    });
    // `refresh: true` looks for CLIs installed since the hub started: it asks
    // the login shell for its PATH again before searching it.
    registrar.handler(methods::LAUNCH_PROVIDERS, move |_, params| {
        let cfg = config.clone();
        async move {
            look_for_claude(&cfg.get()).await;
            tokio::task::spawn_blocking(move || {
                if params["refresh"] == true {
                    claudemon::search_path::refresh();
                } else {
                    claudemon::search_path::add_local_bin();
                }
                let config = cfg.get();
                let mut rows = check_all(&config);
                // Then one row per configured ACP agent (`acpAgent` names it).
                if let Some(rows) = rows.as_array_mut() {
                    rows.extend(super::acp_agents::readiness(&config));
                }
                Ok(rows)
            })
            .await?
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn without_claude_an_installed_provider_runs_what_names_none() {
        let dir = tempfile::tempdir().unwrap();
        let here = |providers: &[&str], more: Value| {
            let mut config = json!({"agents": {"binaries": {}, "managerProvider": "claude"}});
            for provider in providers {
                let bin = dir.path().join(provider);
                std::fs::write(&bin, "").unwrap();
                #[cfg(unix)]
                std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                    .unwrap();
                config["agents"]["binaries"][provider] = json!(bin);
            }
            config = crate::services::shell::config::deep_merge(&config, &json!({"agents": more}));
            (provider_here(&config), manager_provider(&config))
        };
        let both = |provider: &str| (provider.to_owned(), provider.to_owned());
        assert_eq!(here(&["pi", "claude", "codex"], json!({})), both("claude"));
        assert_eq!(here(&["pi", "opencode"], json!({})), both("opencode"));
        assert_eq!(
            here(&["pi", "opencode"], json!({"lookout": {"provider": "pi"}})),
            both("pi")
        );
        assert_eq!(
            here(&["pi", "opencode"], json!({"defaultProvider": "pi"})),
            both("pi")
        );
        // Chosen: kept, installed or not.
        assert_eq!(
            here(&["claude"], json!({"managerProvider": "codex"})),
            ("claude".into(), "codex".into())
        );
        assert_eq!(
            here(&["pi"], json!({"managerProvider": "codex"})),
            ("pi".into(), "codex".into())
        );
        assert_eq!(here(&[], json!({})), both("claude"));
    }
    #[test]
    fn every_provider_the_app_starts_says_how_to_install_it() {
        let rows = check_all(&json!({}));
        for provider in ["claude", "codex", "antigravity"] {
            let rows = rows.as_array().unwrap();
            let row = rows.iter().find(|row| row["provider"] == provider).unwrap();
            let command = row["install"]["command"].as_str().unwrap();
            assert!(command.contains("https://"), "{command}");
            assert!(
                row["install"]["url"]
                    .as_str()
                    .unwrap()
                    .starts_with("https://")
            );
            let windows = install_command(provider, true).unwrap().command;
            assert!(windows.starts_with("irm https://") && windows.ends_with(".ps1 | iex"));
        }
        assert!(install_command("pi", false).is_none());
    }
    #[test]
    fn initial_codex_catalog_uses_hub_home_only_when_explicitly_requested() {
        let home = tempfile::tempdir().unwrap();
        let params = json!({"provider":"codex", "cwd":"", "useHomeDirectory":true});
        let (_, command) = provider_request(&params, &json!({}), Some(home.path())).unwrap();
        let Command::Request { path, .. } = command else {
            panic!("wrong engine command")
        };
        let url = url::Url::parse(&format!("http://fixture{path}")).unwrap();
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            query["cwd"],
            paths::canonicalize(home.path()).unwrap().to_string_lossy()
        );
        assert!(provider_request(&params, &json!({}), None).is_err());
        for params in [
            json!({"provider":"codex", "cwd":""}),
            json!({"provider":"acp", "cwd":"", "useHomeDirectory":true}),
            json!({"provider":"acp", "acpAgent":"missing", "cwd":"", "useHomeDirectory":true}),
            json!({"provider":"codex", "cwd":"relative", "useHomeDirectory":true}),
            json!({"provider":"copilot", "cwd":"", "useHomeDirectory":true}),
        ] {
            assert!(provider_request(&params, &json!({}), Some(home.path())).is_err());
        }
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let (_, command) = provider_request(
            &json!({"provider":"codex", "cwd":project, "useHomeDirectory":true}),
            &json!({}),
            Some(home.path()),
        )
        .unwrap();
        let Command::Request { path, .. } = command else {
            panic!("wrong engine command")
        };
        let url = url::Url::parse(&format!("http://fixture{path}")).unwrap();
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            query["cwd"],
            paths::canonicalize(&project).unwrap().to_string_lossy()
        );
    }

    #[test]
    fn binary_search_skips_directories_and_preserves_platform_candidate_order() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir_all(first.join("codex")).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let binary = second.join("codex");
        std::fs::write(&binary, "fixture").unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(
            claudemon::harness_bin::find_on_path("codex", &path, false),
            Some(binary)
        );
        std::fs::write(first.join("codex.exe"), "fixture").unwrap();
        std::fs::write(first.join("codex.cmd"), "fixture").unwrap();
        assert_eq!(
            claudemon::harness_bin::find_on_path("codex", &path, true),
            Some(first.join("codex.cmd"))
        );
        assert_eq!(
            claudemon::harness_bin::find_on_path("absent", &path, false),
            None
        );
        std::fs::write(first.join("agy.exe"), "fixture").unwrap();
        assert_eq!(
            claudemon::harness_bin::find_on_path("antigravity", &path, true),
            Some(first.join("agy.exe"))
        );
    }
    #[test]
    fn provider_relay_preserves_typed_response_defaults_and_rejects_invalid_shapes() {
        assert_eq!(provider_rows(json!({"models":[{"id":"gpt-x","label":"GPT X","default":true},{"id":"gpt-y","label":"GPT Y"}]})).unwrap(), vec![json!({"id":"gpt-x","label":"GPT X","default":true}),json!({"id":"gpt-y","label":"GPT Y","default":false})]);
        for value in [Value::Null, json!({}), json!({"models":null})] {
            assert_eq!(provider_rows(value), Some(vec![]));
        }
        assert_eq!(
            provider_rows(json!({"models":[null,{"id":null,"label":null,"default":null}]}))
                .unwrap(),
            vec![json!({"id":"","label":"","default":false}); 2]
        );
        for invalid in [
            json!([]),
            json!({"models":{}}),
            json!({"models":[{"id":1}]}),
            json!({"models":[{"label":false}]}),
            json!({"models":[{"default":"true"}]}),
            json!({"models":["bad"]}),
            json!({"models":[[]]}),
            json!({"models":[["id","label",true]]}),
        ] {
            assert!(provider_rows(invalid.clone()).is_none(), "{invalid}");
        }
    }
    #[test]
    fn provider_query_encodes_canonical_cwd_and_custom_binary_after_admission() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("spaces & query");
        std::fs::create_dir(&cwd).unwrap();
        for provider in ["codex", "copilot", "opencode", "pi"] {
            let config = json!({"agents":{"binaries":{provider:" custom & binary "}}});
            let (_, command) =
                provider_request(&json!({"provider":provider,"cwd":cwd}), &config, None).unwrap();
            let Command::Request {
                method,
                path,
                payload,
            } = command
            else {
                panic!("wrong engine command")
            };
            assert_eq!(method, "GET");
            assert!(payload.is_none());
            let url = url::Url::parse(&format!("http://fixture{path}")).unwrap();
            assert_eq!(url.path(), format!("/providers/{provider}/models"));
            let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(
                query["cwd"],
                paths::canonicalize(&cwd).unwrap().to_string_lossy()
            );
            assert_eq!(query["bin"], "custom & binary");
        }
        for params in [
            json!({"provider":"claude","cwd":cwd}),
            json!({"provider":"unknown","cwd":cwd}),
            json!({"provider":"codex"}),
            json!({"provider":"codex","cwd":"relative"}),
        ] {
            assert!(provider_request(&params, &json!({}), None).is_err());
        }
    }

    #[test]
    fn a_review_worktree_is_never_where_a_cli_is_asked_for_its_models() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q"]);
        git(&project, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let tree = root.path().join("tree");
        git(&project, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        let asked_in = |home: Option<&Path>| {
            let params = json!({"provider":"opencode","cwd":tree});
            let (_, command) = provider_request(&params, &json!({}), home)?;
            let Command::Request { path, .. } = command else {
                panic!("wrong engine command")
            };
            let url = url::Url::parse(&format!("http://fixture{path}")).unwrap();
            let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
            anyhow::Ok(query["cwd"].clone())
        };
        let shown = |path: &Path| {
            paths::canonicalize(path)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(asked_in(Some(home.path())).unwrap(), shown(&tree));
        let git_dir = git(&tree, &["rev-parse", "--absolute-git-dir"]);
        let mark = Path::new(&git_dir).join("workspacer-allocation.json");
        std::fs::write(mark, r#"{"review":true}"#).unwrap();
        assert_eq!(asked_in(Some(home.path())).unwrap(), shown(home.path()));
        assert!(asked_in(None).is_err());
    }

    #[test]
    fn acp_models_name_a_configured_agent_and_never_carry_its_command() {
        let home = tempfile::tempdir().unwrap();
        // `/opt/gemini` is rooted but not absolute on Windows.
        let gemini = if cfg!(windows) {
            "C:/opt/gemini"
        } else {
            "/opt/gemini"
        };
        let config = json!({"acp":{"agents":[{"id":"gem","name":"Gemini","command":gemini,"args":["--acp"]}]}});
        let (provider, command) = provider_request(
            &json!({"provider":"acp","acpAgent":"gem","cwd":"","useHomeDirectory":true}),
            &config,
            Some(home.path()),
        )
        .unwrap();
        assert_eq!(provider, "acp");
        let Command::Request { path, .. } = command else {
            panic!("wrong engine command")
        };
        let url = url::Url::parse(&format!("http://fixture{path}")).unwrap();
        assert_eq!(url.path(), "/providers/acp/models");
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["agent"], "gem");
        assert!(!query.contains_key("bin"));
        assert!(!path.contains("opt"));
        assert!(!query.contains_key("test"));
        let test =
            json!({"provider":"acp","acpAgent":"gem","cwd":"","useHomeDirectory":true,"test":true});
        let (_, command) = provider_request(&test, &config, Some(home.path())).unwrap();
        let Command::Request { path, .. } = command else {
            panic!("wrong engine command")
        };
        assert!(path.contains("test=true") && path.contains("agent=gem"));
        // Only the owner's own connection starts one and reads its stderr.
        let owner = || crate::Caller {
            call_id: 0,
            activity_seq: 0,
            federated: false,
            connection_id: 0,
            authenticated_host: true,
            trusted: true,
            scope: "operator".into(),
            plugin_id: String::new(),
            token_id: String::new(),
            relay_scope: None,
            shows_browsers: false,
            decider: None,
            hub_service: false,
        };
        may_test(&owner(), &test).unwrap();
        let phone = crate::Caller {
            authenticated_host: false,
            ..owner()
        };
        may_test(&phone, &json!({"provider":"acp"})).unwrap();
        for caller in [
            phone,
            crate::Caller {
                federated: true,
                ..owner()
            },
            crate::Caller {
                plugin_id: "p".into(),
                ..owner()
            },
            // A relay that offers only shared stores.
            crate::Caller {
                relay_scope: Some(crate::provider_relay::Scope::Catalog),
                ..owner()
            },
            // A job, which may be an agent's.
            crate::Caller {
                hub_service: true,
                ..owner()
            },
        ] {
            assert!(may_test(&caller, &test).is_err());
        }
        // A caller cannot name an agent the config does not have, nor hand
        // over a command of its own.
        for params in [
            json!({"provider":"acp","acpAgent":"other","cwd":home.path()}),
            json!({"provider":"acp","command":"/bin/sh","cwd":home.path()}),
        ] {
            assert!(provider_request(&params, &config, Some(home.path())).is_err());
        }
    }
}
