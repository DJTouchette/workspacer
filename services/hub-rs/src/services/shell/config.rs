//! Shared config writer. A path is required so tests and embedded runtimes do
//! not accidentally open the user's global configuration.
use crate::model_selection::{config_window, manager_preferences, normalize_model_selection};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

pub fn defaults() -> Value {
    serde_json::from_str(include_str!("../../../assets/config-defaults.json"))
        .expect("valid compiled config defaults")
}

pub fn deep_merge(target: &Value, source: &Value) -> Value {
    let mut output = target.clone();
    if let (Some(target), Some(source)) = (output.as_object_mut(), source.as_object()) {
        for (key, value) in source {
            if key == "__proto__" || value.is_null() {
                continue;
            }
            if value.is_object() && target.get(key).is_some_and(Value::is_object) {
                target.insert(key.clone(), deep_merge(&target[key], value));
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    output
}

pub fn drop_host_trusted(mut partial: Value) -> Value {
    if let Some(root) = partial.as_object_mut() {
        root.remove("updates");
        root.remove("scripts");
        // The work queue's admission limits: a bus caller that could raise
        // the slot counts or zero the pressure floors could steer when host
        // code runs. Owner only, like queue.setConfig.
        root.remove("queue");
        // The issue tracker: tickets.jira.site/api pick the host the hub
        // sends the Jira token to, tokenFile which file it reads as one.
        // tickets.github.site is where GitHub's sign-in goes.
        // A bus caller that could set them would receive the token.
        root.remove("tickets");
        // The user's GitLab and Gitea: each gitServers.<kind>.site is the
        // host that server's token goes to, its tokenFile the file read as
        // one. Same reason as `tickets`.
        root.remove("gitServers");
        // Remote access: remote.legacyTokenLinks decides whether a bearer
        // in a URL is still honoured, and tlsCert/tlsKey choose the identity
        // phones trust. A bus caller that could set them could downgrade
        // the share path for everyone. Owner only.
        root.remove("remote");
        // The MCP port: facade.untokenedAccess is what a caller with no
        // token may do there. An agent that could set it would open the
        // user's sessions to every program on the machine.
        root.remove("facade");
        // Configured ACP agents: each entry's command is argv[0] of an agent
        // process, its args the argv and its env that process's environment.
        root.remove("acp");
        // The built-in browser: browser.path is argv[0] of a process the hub
        // starts, and record/keepRecordingsDays decide what the user can see
        // afterwards of what an agent did there. allowAllSites answers for
        // the user which sites an agent opens. The agent does none of it.
        root.remove("browser");
        // How long chats are kept, and the folder they are written to before
        // they go: what an agent said and did is not the agent's to let
        // expire, and a shorter time asks the user first
        // (`chats.setRetention`).
        root.remove("chats");
        for (section, key) in [
            ("agents", "binaries"),
            ("claude", "profiles"),
            ("terminal", "shell"),
            ("terminal", "shells"),
            ("editor", "terminalCommand"),
            // A host the hub itself calls, for as long as it is awake.
            ("server", "heartbeatUrl"),
            // How long a quiet agent keeps its process: the user's call, not
            // the agent's.
            ("sessions", "idleShutdownMinutes"),
        ] {
            match root.get_mut(section) {
                Some(Value::Object(map)) => {
                    map.remove(key);
                }
                // Merged, it would replace the section, the guarded key too.
                Some(_) => {
                    root.remove(section);
                }
                None => {}
            }
        }
    }
    partial
}

/// `projects.<path>.worktreeSetup` as only the owner may change it: each entry
/// is shell text the hub runs in a new worktree. `projects` is replaced
/// wholesale, and a client sends all of it back to rename or pin one, so the
/// stored commands are put back rather than dropped with what was sent. A
/// save that would remove a project that has some is refused, as for a
/// selected workflow ([`preserve_workflows`]).
fn keep_worktree_setup(current: &Value, partial: &mut Value) -> Result<()> {
    const KEY: &str = "worktreeSetup";
    let Some(projects) = partial.get_mut("projects").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    for (path, project) in current["projects"].as_object().into_iter().flatten() {
        let kept = projects.get(path).is_some_and(Value::is_object);
        let some = project[KEY].as_array().is_some_and(|c| !c.is_empty());
        if some && !kept {
            bail!("{path} has worktree setup commands: only the hub's owner can remove it");
        }
    }
    for (path, project) in projects {
        let Some(project) = project.as_object_mut() else {
            continue;
        };
        match current["projects"][path].get(KEY) {
            Some(stored) => project.insert(KEY.into(), stored.clone()),
            None => project.remove(KEY),
        };
    }
    Ok(())
}

/// What a caller other than the hub owner reads in place of each
/// `acp.agents[].env` value (see [`redact_host_secrets`]).
pub const REDACTED_VALUE: &str = "<redacted>";

/// The config as a caller may read it. Configured ACP agents' `env` values
/// may be credentials, so only the hub owner (`owner`, the same test as for
/// saving host-trusted sections) reads them; anyone else reads each key
/// with [`REDACTED_VALUE`]. No other section holds environment values:
/// profiles name a token's variable, never its value.
pub fn redact_host_secrets(mut config: Value, owner: bool) -> Value {
    if owner {
        return config;
    }
    let agents = config
        .get_mut("acp")
        .and_then(|acp| acp.get_mut("agents"))
        .and_then(Value::as_array_mut);
    if let Some(agents) = agents {
        for agent in agents {
            if let Some(env) = agent.get_mut("env").and_then(Value::as_object_mut) {
                for value in env.values_mut() {
                    *value = Value::String(REDACTED_VALUE.into());
                }
            }
        }
    }
    config
}

/// A save that sends [`REDACTED_VALUE`] back for an ACP agent's env key
/// keeps the stored value of that key (same agent id), so a config read
/// without the secrets and saved again never overwrites them. A
/// placeholder with nothing stored behind it is dropped.
fn keep_redacted_env(current: &Value, partial: &mut Value) {
    let Some(acp) = partial.get_mut("acp") else {
        return;
    };
    let Some(agents) = acp.get_mut("agents").and_then(Value::as_array_mut) else {
        return;
    };
    let stored = current
        .pointer("/acp/agents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for agent in agents {
        let id = agent.get("id").and_then(Value::as_str).map(str::to_owned);
        let before = stored
            .iter()
            .find(|row| id.is_some() && row.get("id").and_then(Value::as_str) == id.as_deref())
            .and_then(|row| row.get("env"))
            .and_then(Value::as_object);
        let Some(env) = agent.get_mut("env").and_then(Value::as_object_mut) else {
            continue;
        };
        env.retain(|key, value| {
            if value.as_str() != Some(REDACTED_VALUE) {
                return true;
            }
            match before.and_then(|env| env.get(key)) {
                Some(kept) => {
                    *value = kept.clone();
                    true
                }
                None => false,
            }
        });
    }
}

pub fn merge_patch(current: &Value, mut partial: Value, owner: bool) -> Result<Value> {
    if !partial.is_object() {
        bail!("config patch must be an object");
    }
    // On what was sent, so removing a selection is refused, not ignored.
    preserve_workflows(current, &mut partial)?;
    if !owner {
        partial = drop_host_trusted(partial);
        keep_worktree_setup(current, &mut partial)?;
    }
    keep_redacted_env(current, &mut partial);
    let mut merged = deep_merge(current, &partial);
    for pointer in ["/ui/customThemes", "/claude/budgets", "/projects"] {
        if let Some(value) = partial.pointer(pointer) {
            if !value.is_object() {
                bail!("wholesale config path must be an object: {pointer}");
            }
            if let Some(destination) = merged.pointer_mut(pointer) {
                *destination = value.clone();
            }
        }
    }
    normalize_claude(&mut merged, &partial)?;
    normalize_manager(&mut merged, &partial, true)?;
    // One that was already wrong in the file stops no other save.
    if partial.get("chats").is_some_and(|chats| !chats.is_null())
        && merged["chats"] != current["chats"]
    {
        super::chat_keeping::read(&merged).map_err(anyhow::Error::msg)?;
    }
    Ok(merged)
}

// JSON/YAML writers may encode the same revision as 3 or 3.0. Compare only
// revision counters numerically; never coerce selected IDs or caller strings.
fn equal_workflow_revision(left: &Value, right: &Value) -> Option<u64> {
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return (left == right).then_some(left);
    }
    fn safe_integer(value: &Value) -> Option<u64> {
        const MAX_SAFE: u64 = 9_007_199_254_740_991;
        if let Some(value) = value.as_u64() {
            return (value <= MAX_SAFE).then_some(value);
        }
        value
            .as_f64()
            .filter(|value| {
                value.is_finite()
                    && *value >= 0.0
                    && value.fract() == 0.0
                    && *value <= MAX_SAFE as f64
            })
            .map(|value| value as u64)
    }
    let left = safe_integer(left)?;
    (left == safe_integer(right)?).then_some(left)
}

fn preserve_workflows(current: &Value, partial: &mut Value) -> Result<()> {
    let old = &current["agents"];
    if partial
        .get("agents")
        .is_some_and(|a| !a.is_null() && !a.is_object())
        && (!old["defaultWorkflowId"].is_null() || !old["workflowSelectionRevision"].is_null())
    {
        bail!("workflow selections cannot be removed by replacing agents");
    }
    if partial["agents"]
        .get("defaultWorkflowId")
        .is_some_and(|v| v != &old["defaultWorkflowId"])
    {
        bail!("use the desktop Fleet workflow selection API with expectedRevision");
    }
    if let Some(value) = partial["agents"]
        .get("workflowSelectionRevision")
        .filter(|value| !value.is_null() || !old["workflowSelectionRevision"].is_null())
    {
        let revision = equal_workflow_revision(value, &old["workflowSelectionRevision"])
            .ok_or_else(|| {
                anyhow!("use the desktop Fleet workflow selection API with expectedRevision")
            })?;
        // Keep subsequent CAS reads on an integer; a retained float would make
        // as_u64() mistake the existing revision for an absent counter.
        partial["agents"]["workflowSelectionRevision"] = json!(revision);
    }
    if let Some(projects) = partial.get_mut("projects").and_then(Value::as_object_mut) {
        for (cwd, project) in projects.iter_mut() {
            let old = &current["projects"][cwd];
            if !old["workflowId"].is_null() && !project.is_object() {
                bail!("set project workflow to inherit before replacing selected project");
            }
            if project
                .get("workflowId")
                .is_some_and(|v| v != &old["workflowId"])
            {
                bail!("use the desktop Fleet workflow selection API with expectedRevision");
            }
            if let (Some(selected), Some(map)) = (old.get("workflowId"), project.as_object_mut()) {
                map.insert("workflowId".into(), selected.clone());
            }
        }
        if let Some(old) = current["projects"].as_object() {
            for (cwd, project) in old {
                if project.get("workflowId").is_some() && !projects.contains_key(cwd) {
                    bail!("set project workflow to inherit before removing selected project");
                }
            }
        }
    }
    Ok(())
}

fn normalize_claude(config: &mut Value, source: &Value) -> Result<()> {
    let Some(claude) = config.get_mut("claude").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let patch = &source["claude"];
    let model = patch
        .get("defaultModel")
        .or_else(|| claude.get("defaultModel"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("claude.defaultModel must be a string"))?;
    if model.trim().is_empty() {
        claude.insert("defaultModel".into(), json!(""));
        claude.insert("contextWindow".into(), Value::Null);
    } else {
        let window = patch.get("contextWindow").or_else(|| {
            if patch.get("defaultModel").is_none() {
                claude.get("contextWindow")
            } else {
                None
            }
        });
        let window = match window {
            None | Some(Value::Null) => None,
            Some(v) => config_window(v)?,
        };
        let selection = normalize_model_selection(model, window).map_err(|e| anyhow!(e.code()))?;
        claude.insert("defaultModel".into(), json!(selection.model));
        claude.insert("contextWindow".into(), json!(selection.context_window));
    }
    if let Some(seen) = claude.get("seenModels").and_then(Value::as_array) {
        let canonical: std::collections::BTreeSet<_> = seen
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|s| normalize_model_selection(s, None).ok().map(|s| s.model))
            .collect();
        claude.insert("seenModels".into(), json!(canonical));
    }
    Ok(())
}

fn normalize_manager(config: &mut Value, source: &Value, strict: bool) -> Result<()> {
    let Some(agents) = config.get_mut("agents").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    if let Some(patch) = source["agents"]["managerContextWindows"].as_object() {
        let map = agents.entry("managerContextWindows").or_insert(json!({}));
        if let Some(map) = map.as_object_mut() {
            for (key, value) in patch {
                map.insert(key.clone(), value.clone());
            }
        }
    }
    normalize_lookout(agents, &source["agents"]["lookout"], strict)?;
    if source["agents"]["statusSummary"].get("model") == Some(&Value::Null)
        && let Some(summary) = agents
            .get_mut("statusSummary")
            .and_then(Value::as_object_mut)
    {
        summary.insert("model".into(), Value::Null);
    }
    let canonical = manager_preferences(&Value::Object(agents.clone()), strict)?;
    for (key, value) in canonical.as_object().unwrap() {
        agents.insert(key.clone(), value.clone());
    }
    Ok(())
}

/// Harnesses that can be the Lookout: every spawnable built-in Provider. Not
/// Pi, which has no MCP bridge for the Lookout's tools, nor OpenCode, whose
/// adapter does not work with current versions.
pub const LOOKOUT_PROVIDERS: &[&str] = &["claude", "codex", "antigravity", "copilot"];
/// Harnesses that can write the Lookout's turn summaries (the one-shot
/// title adapters, Pi included).
pub const LOOKOUT_SUMMARY_PROVIDERS: &[&str] = &[
    "claude",
    "codex",
    "antigravity",
    "copilot",
    "opencode",
    "pi",
];

/// The assistant's display name when none is configured
/// (`agents.lookout.name`). "Lookout" stays the role's internal name; this
/// is what users read.
pub const DEFAULT_LOOKOUT_NAME: &str = "Juno";
/// Longest assistant name, in characters.
pub const MAX_LOOKOUT_NAME: usize = 24;

/// An assistant name as it is stored and shown: trimmed, runs of spaces
/// collapsed to one, 1 to [`MAX_LOOKOUT_NAME`] characters of letters,
/// digits, space, hyphen and apostrophe. `None` for anything else (empty
/// included).
pub fn clean_lookout_name(text: &str) -> Option<String> {
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let fits = (1..=MAX_LOOKOUT_NAME).contains(&name.chars().count());
    let allowed = name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '\u{2019}'));
    // A tab, newline or other separator inside the name is refused, not
    // turned into a space.
    let spaced = text.trim().chars().all(|c| !c.is_whitespace() || c == ' ');
    (fits && allowed && spaced).then_some(name)
}

/// The assistant's display name in `config` (`agents.lookout.name`), or
/// [`DEFAULT_LOOKOUT_NAME`] when it is missing or not a valid name.
pub fn lookout_name(config: &Value) -> String {
    config["agents"]["lookout"]["name"]
        .as_str()
        .and_then(clean_lookout_name)
        .unwrap_or_else(|| DEFAULT_LOOKOUT_NAME.to_owned())
}

/// `agents.lookout.name`: the assistant's display name (see
/// [`clean_lookout_name`]). Empty or null (in a patch: an explicit null)
/// resets it to [`DEFAULT_LOOKOUT_NAME`]; any other invalid value is refused
/// on save and replaced by the default on load.
fn normalize_lookout_name(
    section: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    if source.get("name") == Some(&Value::Null) {
        section.insert("name".into(), Value::Null);
    }
    let name = match section.get("name") {
        None | Some(Value::Null) => DEFAULT_LOOKOUT_NAME.to_owned(),
        Some(Value::String(text)) if text.trim().is_empty() => DEFAULT_LOOKOUT_NAME.to_owned(),
        Some(Value::String(text)) => match clean_lookout_name(text) {
            Some(name) => name,
            None if strict => bail!(
                "agents.lookout.name: use 1 to {MAX_LOOKOUT_NAME} letters, digits, spaces, hyphens or apostrophes"
            ),
            None => DEFAULT_LOOKOUT_NAME.to_owned(),
        },
        Some(_) if strict => bail!("agents.lookout.name must be a string or null"),
        Some(_) => DEFAULT_LOOKOUT_NAME.to_owned(),
    };
    section.insert("name".into(), json!(name));
    Ok(())
}

/// Whether a paused Claude session's CLI is started when the session is
/// opened, ahead of the message that resumes it (`sessions.prewarmResume`,
/// default off). Anything but `true` is off.
pub fn prewarm_resume(config: &Value) -> bool {
    config["sessions"]["prewarmResume"] == true
}

/// Whether Claude suggests the next prompt after a turn in the sessions the
/// user starts (`sessions.promptSuggestions`, default off: each one is a paid
/// request). Anything but `true` is off.
pub fn prompt_suggestions(config: &Value) -> bool {
    config["sessions"]["promptSuggestions"] == true
}

/// Whether the hub writes running lineage summaries with the summary model
/// (`agents.lookout.summaries`, default true). Off, no summary-model call is
/// made at all: catch-ups are mechanical and digests list event facts.
pub fn lookout_summaries(config: &Value) -> bool {
    config["agents"]["lookout"]["summaries"].as_bool() != Some(false)
}

/// `agents.lookout.summaries`: a boolean. Null (in a patch: an explicit
/// null) resets it to the default, true; any other value is refused on save
/// and read as the default on load, like the sibling keys.
fn normalize_lookout_summaries(
    section: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    if source.get("summaries") == Some(&Value::Null) {
        section.insert("summaries".into(), Value::Null);
    }
    let on = match section.get("summaries") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(on)) => *on,
        Some(_) if strict => bail!("agents.lookout.summaries must be true, false or null"),
        Some(_) => true,
    };
    section.insert("summaries".into(), json!(on));
    Ok(())
}

/// Whether the assistant and the sessions it starts skip their Provider's
/// approval prompts (`agents.lookout.fullAccess`, default true).
pub fn lookout_full_access(config: &Value) -> bool {
    let on = &config["agents"]["lookout"]["fullAccess"];
    on.is_null() || on == true
}

/// `agents.lookout.fullAccess`: a boolean. Null resets it to the default,
/// true; any other value is refused on save. On load a value that is not a
/// boolean reads as false: a mistyped "off" never grants access.
fn normalize_lookout_full_access(
    section: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    if source.get("fullAccess") == Some(&Value::Null) {
        section.insert("fullAccess".into(), Value::Null);
    }
    let on = match section.get("fullAccess") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(on)) => *on,
        Some(_) if strict => bail!("agents.lookout.fullAccess must be true, false or null"),
        Some(_) => false,
    };
    section.insert("fullAccess".into(), json!(on));
    Ok(())
}

/// Longest `agents.lookout.cwd`, in characters.
pub const MAX_LOOKOUT_CWD: usize = 4_096;

/// The assistant's own folder override (`agents.lookout.cwd`), when one is
/// set: an absolute path, or one under `~`. Empty means the default,
/// `<home>/.workspacer/lookout`. Whether it exists is checked at launch.
pub fn lookout_cwd(config: &Value) -> Option<String> {
    config["agents"]["lookout"]["cwd"]
        .as_str()
        .and_then(clean_lookout_cwd)
        .filter(|cwd| !cwd.is_empty())
}

/// A folder as `agents.lookout.cwd` keeps it: trimmed, empty for the
/// default; `None` when it is not an absolute path under a folder (or one
/// under `~`), is too long or holds a control character. The home folder
/// itself (`~`, or the hub's `HOME`) and a filesystem root are refused too:
/// the assistant never works in either.
pub fn clean_lookout_cwd(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    let bare = text.trim_end_matches(['/', '\\']);
    let tilde = bare.starts_with("~/") || (cfg!(windows) && bare.starts_with("~\\"));
    let path = std::path::Path::new(bare);
    let absolute = path.is_absolute() && path.parent().is_some();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(std::path::PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty());
    let is_home = home.is_some_and(|home| home.components().eq(path.components()));
    ((absolute || tilde)
        && !is_home
        && text.chars().count() <= MAX_LOOKOUT_CWD
        && !text.chars().any(char::is_control))
    .then(|| text.to_owned())
}

/// `agents.lookout.cwd`: the assistant's own folder, or "" for the default.
/// Null resets it to ""; anything but an absolute (or `~`) path is refused
/// on save and read as "" on load.
fn normalize_lookout_cwd(
    section: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    if source.get("cwd") == Some(&Value::Null) {
        section.insert("cwd".into(), Value::Null);
    }
    let cwd = match section.get("cwd") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => match clean_lookout_cwd(text) {
            Some(cwd) => cwd,
            None if strict => bail!(
                "agents.lookout.cwd: use an absolute folder path (or one under ~, not the home folder itself or a filesystem root), at most {MAX_LOOKOUT_CWD} characters, or empty for the default"
            ),
            None => String::new(),
        },
        Some(_) if strict => bail!("agents.lookout.cwd must be a string or null"),
        Some(_) => String::new(),
    };
    section.insert("cwd".into(), json!(cwd));
    Ok(())
}

/// The idle times after which the assistant's next open or message starts a
/// fresh conversation (`agents.lookout.freshAfterIdleHours`); 0 is off.
pub const LOOKOUT_FRESH_AFTER_IDLE_HOURS: [u64; 4] = [0, 4, 8, 24];
pub const DEFAULT_LOOKOUT_FRESH_AFTER_IDLE_HOURS: u64 = 8;

/// `agents.lookout.freshAfterIdleHours` in `config`, or the default (8)
/// when it is missing or not one of the allowed values.
pub fn lookout_fresh_after_idle_hours(config: &Value) -> u64 {
    config["agents"]["lookout"]["freshAfterIdleHours"]
        .as_u64()
        .filter(|hours| LOOKOUT_FRESH_AFTER_IDLE_HOURS.contains(hours))
        .unwrap_or(DEFAULT_LOOKOUT_FRESH_AFTER_IDLE_HOURS)
}

/// `agents.lookout.freshAfterIdleHours`: 0 (off), 4, 8 or 24. Null resets
/// it to 8; anything else is refused on save and read as 8 on load.
fn normalize_lookout_fresh_after_idle(
    section: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    if source.get("freshAfterIdleHours") == Some(&Value::Null) {
        section.insert("freshAfterIdleHours".into(), Value::Null);
    }
    let hours = match section.get("freshAfterIdleHours") {
        None | Some(Value::Null) => DEFAULT_LOOKOUT_FRESH_AFTER_IDLE_HOURS,
        Some(value) => match value.as_u64() {
            Some(hours) if LOOKOUT_FRESH_AFTER_IDLE_HOURS.contains(&hours) => hours,
            _ if strict => bail!("agents.lookout.freshAfterIdleHours must be 0, 4, 8, 24 or null"),
            _ => DEFAULT_LOOKOUT_FRESH_AFTER_IDLE_HOURS,
        },
    };
    section.insert("freshAfterIdleHours".into(), json!(hours));
    Ok(())
}

/// `agents.lookout.{provider, model, summaryProvider, summaryModel}`: each a
/// non-empty string of at most 200 characters, or null (the default). An
/// explicit null in a patch clears the key. A Provider outside its list is
/// refused on save and dropped (null) on load. `name` is
/// [`normalize_lookout_name`]'s, `summaries` [`normalize_lookout_summaries`]'s,
/// `fullAccess` [`normalize_lookout_full_access`]'s,
/// `cwd` [`normalize_lookout_cwd`]'s and `freshAfterIdleHours`
/// [`normalize_lookout_fresh_after_idle`]'s.
fn normalize_lookout(
    agents: &mut serde_json::Map<String, Value>,
    source: &Value,
    strict: bool,
) -> Result<()> {
    let section = agents.entry("lookout").or_insert_with(|| json!({}));
    if !section.is_object() {
        if strict {
            bail!("agents.lookout must be an object");
        }
        *section = json!({});
    }
    let section = section.as_object_mut().unwrap();
    normalize_lookout_name(section, source, strict)?;
    normalize_lookout_summaries(section, source, strict)?;
    normalize_lookout_full_access(section, source, strict)?;
    normalize_lookout_cwd(section, source, strict)?;
    normalize_lookout_fresh_after_idle(section, source, strict)?;
    for (key, allowed) in [
        ("provider", Some(LOOKOUT_PROVIDERS)),
        ("model", None),
        ("summaryProvider", Some(LOOKOUT_SUMMARY_PROVIDERS)),
        ("summaryModel", None),
    ] {
        if source.get(key) == Some(&Value::Null) {
            section.insert(key.into(), Value::Null);
        }
        let value = match section.get(key) {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(text)) => {
                let text = text.trim();
                if text.is_empty() {
                    Value::Null
                } else if text.chars().count() > 200
                    || allowed.is_some_and(|allowed: &[&str]| !allowed.contains(&text))
                {
                    if strict {
                        bail!("agents.lookout.{key}: unsupported value {text:?}");
                    }
                    Value::Null
                } else {
                    json!(text)
                }
            }
            Some(_) => {
                if strict {
                    bail!("agents.lookout.{key} must be a string or null");
                }
                Value::Null
            }
        };
        section.insert(key.into(), value);
    }
    Ok(())
}

/// Called after a save through this process's [`Config::save`] wrote the
/// file (never under the config's own lock).
type Observer = Box<dyn Fn() + Send + Sync>;

pub struct Config {
    path: PathBuf,
    state: Mutex<State>,
    observers: Mutex<Vec<Observer>>,
}
struct State {
    current: Value,
    loaded: bool,
    blocked: bool,
    stamp: Option<(SystemTime, u64)>,
    broken: Vec<u8>,
    /// What the directory held before this process wrote into it; only the
    /// first load reads it.
    before: Option<crate::state_loss::Snapshot>,
}
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[derive(Debug)]
pub struct SelectionConflict {
    pub current_revision: u64,
}
impl std::fmt::Display for SelectionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Workflow changed; reload revision {} before saving",
            self.current_revision
        )
    }
}
impl std::error::Error for SelectionConflict {}

impl Config {
    pub fn open(path: PathBuf) -> Self {
        Self::open_after(path, None)
    }
    /// Open with what the directory held before this process wrote into it
    /// (see [`crate::Options::config_dir_before_start`]), so a fresh start's
    /// own identity and lock files never read as an established install
    /// whose config.yaml went missing.
    pub fn open_after(path: PathBuf, before: Option<crate::state_loss::Snapshot>) -> Self {
        let mut state = State {
            current: defaults(),
            loaded: false,
            blocked: false,
            stamp: None,
            broken: vec![],
            before,
        };
        refresh(&path, &mut state);
        Self {
            path,
            state: Mutex::new(state),
            observers: Mutex::new(Vec::new()),
        }
    }
    /// Run `observer` after each save through [`Config::save`]. Another
    /// writer of the file (an older desktop app) calls nothing: readers that
    /// must follow it read [`Config::get`] when they need the value.
    pub fn on_save(&self, observer: impl Fn() + Send + Sync + 'static) {
        self.observers.lock().unwrap().push(Box::new(observer));
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn get(&self) -> Value {
        let mut state = self.state.lock().unwrap();
        if stamp(&self.path) != state.stamp {
            refresh(&self.path, &mut state);
        }
        state.current.clone()
    }
    /// As [`Self::get`], but an error when the file is not what it returns:
    /// it could not be read, is no settings document, or has gone. `get`
    /// answers with defaults then, which are not what the user chose.
    pub fn read(&self) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        if stamp(&self.path) != state.stamp {
            refresh(&self.path, &mut state);
        }
        if state.blocked {
            bail!("config.yaml cannot be read");
        }
        Ok(state.current.clone())
    }
    pub fn reload(&self) -> Value {
        let mut state = self.state.lock().unwrap();
        refresh(&self.path, &mut state);
        state.current.clone()
    }
    /// The only selection writer; ordinary config patches keep this state fixed.
    /// Definition availability is validated by the workflow service first.
    pub fn select_workflow(
        &self,
        expected_revision: u64,
        cwd: Option<&str>,
        workflow_id: Option<&str>,
    ) -> Result<Value> {
        if cwd.is_none() && workflow_id.is_none() {
            bail!("Global selection requires an enabled workflow id");
        }
        if cwd.is_some_and(|cwd| !Path::new(cwd).is_absolute())
            || workflow_id.is_some_and(|id| id.trim().is_empty())
        {
            bail!("Invalid workflow selection");
        }
        let mut state = self.state.lock().unwrap();
        let _guard = ConfigLock::take(&self.path)?;
        for _ in 0..5 {
            refresh(&self.path, &mut state);
            if state.blocked {
                bail!("Workflow selection cannot replace unreadable configuration");
            }
            let current = state.current["agents"]["workflowSelectionRevision"]
                .as_u64()
                .unwrap_or(0);
            if current != expected_revision {
                return Err(SelectionConflict {
                    current_revision: current,
                }
                .into());
            }
            if current >= 9_007_199_254_740_991 {
                bail!("Workflow selection revision exhausted");
            }
            let mut next = state.current.clone();
            if !next["agents"].is_object() {
                bail!("Invalid agents configuration");
            }
            if let Some(cwd) = cwd {
                if !next["projects"].is_object() {
                    next["projects"] = serde_json::json!({});
                }
                if !next["projects"][cwd].is_object() {
                    next["projects"][cwd] = serde_json::json!({});
                }
                if let Some(id) = workflow_id {
                    next["projects"][cwd]["workflowId"] = id.into();
                } else {
                    next["projects"][cwd]
                        .as_object_mut()
                        .unwrap()
                        .remove("workflowId");
                }
            } else {
                next["agents"]["defaultWorkflowId"] = workflow_id.unwrap().into();
            }
            next["agents"]["workflowSelectionRevision"] = (current + 1).into();
            if stamp(&self.path) != state.stamp {
                continue;
            }
            write_config(&self.path, &next)?;
            state.current = next;
            state.stamp = stamp(&self.path);
            return Ok(state.current.clone());
        }
        bail!("Configuration changed during workflow selection")
    }
    pub fn save(&self, partial: Value, owner: bool) -> Result<Value> {
        let saved = self.save_using(partial, owner, || {}, write_config)?;
        for observer in self.observers.lock().unwrap().iter() {
            observer();
        }
        Ok(saved)
    }
    fn save_using(
        &self,
        partial: Value,
        owner: bool,
        before_stamp_check: impl Fn(),
        write: impl Fn(&Path, &Value) -> Result<()>,
    ) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        let _guard = match ConfigLock::take(&self.path) {
            Ok(lock) => lock,
            Err(e) => {
                eprintln!("config save skipped: {e}");
                return Ok(state.current.clone());
            }
        };
        for _ in 0..5 {
            refresh(&self.path, &mut state);
            let merged = merge_patch(&state.current, partial.clone(), owner)?;
            if state.blocked {
                state.current = merged;
                return Ok(state.current.clone());
            }
            before_stamp_check();
            if stamp(&self.path) != state.stamp {
                continue;
            }
            if let Err(e) = write(&self.path, &merged) {
                eprintln!("config write failed: {e}");
                return Ok(state.current.clone());
            }
            state.current = merged;
            state.stamp = stamp(&self.path);
            return Ok(state.current.clone());
        }
        eprintln!("config save skipped: file changed during all five attempts");
        Ok(state.current.clone())
    }
}

fn refresh(path: &Path, state: &mut State) {
    state.blocked = false;
    // Stat BEFORE reading. Another client writes this file in place
    // (truncate, then write), so a read can see an empty or partial file
    // while a stat taken after it already describes the finished one; that
    // stamp would pin the half-read contents (or the seeded defaults) and
    // `get` would keep serving them while `save` re-reads the real file. A
    // stamp from before the read can only be older than the bytes, which
    // costs at most one extra read on the next `get`.
    let observed = stamp(path);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if state.loaded {
                state.blocked = true;
            } else {
                if let (Some(directory), Some(name)) = (path.parent(), path.file_name())
                    && crate::state_loss::suspected_before(
                        state.before.as_ref(),
                        directory,
                        name,
                        &[],
                    )
                {
                    eprintln!(
                        "STATE LOSS: {} is missing, but {} still holds the rest of this install. Reseeding factory defaults — projects, agents.binaries, transport, budgets and keybindings are all back to their shipped values, and this process will run on them. If the file is recoverable (a backup, or a volume that failed to mount), restore it and restart before anything writes over the seed.",
                        path.display(),
                        directory.display()
                    );
                }
                state.current = defaults();
                if let Err(e) = write_config(path, &state.current) {
                    eprintln!("config default seed failed: {e}");
                }
            }
            state.loaded = true;
            state.stamp = observed;
            return;
        }
        Err(e) => {
            eprintln!("config read failed; persistence blocked: {e}");
            state.blocked = true;
            state.loaded = true;
            state.current = defaults();
            state.stamp = observed;
            return;
        }
    };
    let parsed = serde_yaml::from_slice::<Value>(&bytes);
    let mut parsed = match parsed {
        Ok(value) if value.is_object() => value,
        result => {
            // YAML scalars/arrays are also malformed configuration documents.
            // Empty/comment-only YAML decodes as null and is protected without
            // creating a meaningless backup, matching the existing writers.
            let backup_needed = match &result {
                Err(_) => true,
                Ok(value) => !value.is_null(),
            };
            if backup_needed && state.broken != bytes {
                let backup = PathBuf::from(format!(
                    "{}.broken-{}",
                    path.display(),
                    SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                ));
                if fs::write(backup, &bytes).is_ok() {
                    state.broken = bytes;
                }
            }
            state.blocked = true;
            state.loaded = true;
            state.current = defaults();
            state.stamp = observed;
            return;
        }
    };
    state.broken.clear();
    let had_orphan = parsed
        .as_object_mut()
        .unwrap()
        .remove("supervisor")
        .is_some();
    if had_orphan && let Ok(text) = std::str::from_utf8(&bytes) {
        let pruned = strip_top_level_block(text, "supervisor");
        if pruned != text
            && serde_yaml::from_str::<Value>(&pruned).ok().as_ref() == Some(&parsed)
            && let Err(e) = atomic_bytes(path, pruned.as_bytes())
        {
            eprintln!("config retired-key cleanup failed: {e}");
        }
    }
    let mut merged = deep_merge(&defaults(), &parsed);
    if normalize_claude(&mut merged, &parsed).is_err()
        && let Some(claude) = merged.get_mut("claude").and_then(Value::as_object_mut)
    {
        claude.insert(
            "defaultModel".into(),
            defaults()["claude"]["defaultModel"].clone(),
        );
        claude.insert(
            "contextWindow".into(),
            defaults()["claude"]["contextWindow"].clone(),
        );
    }
    if let Err(e) = normalize_manager(&mut merged, &parsed, false) {
        eprintln!("config manager normalization failed: {e}");
    }
    let before = merged.clone();
    migrate_keys(&mut merged);
    if before != merged
        && let Err(e) = write_config(path, &merged)
    {
        eprintln!("config migration write failed: {e}");
    }
    state.current = merged;
    state.loaded = true;
    state.stamp = observed;
}

fn write_config(path: &Path, value: &Value) -> Result<()> {
    if value == &defaults()
        && let Ok(bytes) = fs::read(path)
        && let Ok(existing) = serde_yaml::from_slice::<Value>(&bytes)
        && existing.is_object()
        && existing != *value
    {
        bail!("refusing to replace a populated config.yaml with bare defaults");
    }
    atomic_bytes(path, serde_yaml::to_string(value)?.as_bytes())
}
/// Replace a document atomically. On Windows this waits out a reader that has
/// it open, which would otherwise fail the save.
pub(crate) fn atomic_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::services::platform::atomic_bytes(path, bytes, false)
}

pub(crate) struct ConfigLock {
    #[cfg(not(windows))]
    path: PathBuf,
    /// Windows removes the file when this handle closes ([`lock_file`]).
    #[cfg(windows)]
    _file: fs::File,
}
/// Create the lock file, or fail because it exists.
///
/// Removing it by name fails on Windows while a scanner has it open, and a
/// lock left behind refuses every save until it is stale. So the handle itself
/// carries the removal: it holds the right to delete, which refuses anyone who
/// would open the file without sharing that, and one who does share it can
/// only delay the removal until they close. A process that dies releases it too.
fn lock_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::{
            Foundation::GENERIC_WRITE,
            Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE},
        };
        options
            .access_mode(GENERIC_WRITE | DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    options.open(path)
}
const CONFIG_LOCK_SUFFIX: &str = ".lock";
const CONFIG_LOCK_STALE: Duration = Duration::from_secs(10);
const CONFIG_LOCK_WAIT: Duration = Duration::from_secs(2);
const CONFIG_LOCK_RETRY: Duration = Duration::from_millis(10);
fn config_lock_contention(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::AlreadyExists
        || (cfg!(windows)
            && (error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(32)))
}
impl ConfigLock {
    pub(crate) fn take(path: &Path) -> Result<Self> {
        Self::take_recording(path, |file| {
            writeln!(file, "{} {}", std::process::id(), crate::protocol::now())
        })
    }
    fn take_recording(
        path: &Path,
        record: impl FnMut(&mut fs::File) -> std::io::Result<()>,
    ) -> Result<Self> {
        Self::take_with_policy(path, CONFIG_LOCK_WAIT, CONFIG_LOCK_STALE, record)
    }
    fn take_with_policy(
        path: &Path,
        max_wait: Duration,
        stale_after: Duration,
        mut record: impl FnMut(&mut fs::File) -> std::io::Result<()>,
    ) -> Result<Self> {
        let mut lock = path.as_os_str().to_os_string();
        lock.push(CONFIG_LOCK_SUFFIX);
        let lock = PathBuf::from(lock);
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let deadline = Instant::now() + max_wait;
        loop {
            match lock_file(&lock) {
                Ok(mut file) => {
                    // The exclusive file, not its diagnostic text, owns the
                    // lock. Go/TS also ignore a failed PID/timestamp write.
                    let _ = record(&mut file);
                    return Ok(Self {
                        #[cfg(not(windows))]
                        path: lock,
                        #[cfg(windows)]
                        _file: file,
                    });
                }
                Err(e) if config_lock_contention(&e) => {}
                Err(e) => return Err(e.into()),
            }
            if fs::metadata(&lock)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > stale_after)
                && fs::remove_file(&lock).is_ok()
            {
                continue;
            }
            if Instant::now() >= deadline {
                bail!("config.yaml is locked by another process");
            }
            std::thread::sleep(CONFIG_LOCK_RETRY);
        }
    }
}
#[cfg(not(windows))]
impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn strip_top_level_block(text: &str, key: &str) -> String {
    let head = regex::Regex::new(&format!(r"^{}:(\s|$)", regex::escape(key))).unwrap();
    let lines: Vec<_> = text.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !head.is_match(lines[i].trim_end_matches('\r')) {
            out.push(lines[i]);
            i += 1;
            continue;
        }
        i += 1;
        let mut pending = Vec::new();
        while i < lines.len() {
            let line = lines[i].trim_end_matches('\r');
            if line.trim().is_empty() {
                pending.push(lines[i]);
                i += 1;
                continue;
            }
            if line.starts_with([' ', '\t']) {
                pending.clear();
                i += 1;
                continue;
            }
            break;
        }
        if i >= lines.len() {
            out.extend(pending);
        }
    }
    out.join("\n")
}
fn migrate_keys(config: &mut Value) {
    let defaults = defaults();
    let Some(kb) = config.get_mut("keybindings").and_then(Value::as_object_mut) else {
        return;
    };
    if kb.contains_key("mode")
        || kb.contains_key("leader")
        || kb
            .get("prefix")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
    {
        *kb = defaults["keybindings"].as_object().unwrap().clone();
        return;
    }
    let Some(shortcuts) = kb.get_mut("shortcuts").and_then(Value::as_object_mut) else {
        return;
    };
    shortcuts.remove("cycle-view");
    for (key, old) in [
        ("new-terminal", "prefix n t"),
        ("new-claude", "prefix n c"),
        ("new-browser", "prefix n b"),
        ("prev-tab", "prefix t ["),
        ("next-tab", "prefix t ]"),
        ("move-tab-left", "prefix t ,"),
        ("move-tab-right", "prefix t ."),
        ("rename-tab", "prefix t r"),
        ("close-pane", "prefix t w"),
        ("split", "prefix p s"),
        ("quick-split", "prefix p c"),
        ("nav-left", "prefix p h"),
        ("nav-down", "prefix p j"),
        ("nav-up", "prefix p k"),
        ("nav-right", "prefix p l"),
    ] {
        if shortcuts.get(key).and_then(Value::as_str) == Some(old)
            && let Some(value) = defaults["keybindings"]["shortcuts"].get(key)
        {
            shortcuts.insert(key.into(), value.clone());
        }
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn shared_lock_contract_diagnostic_failure_and_error_release_are_exact() {
        let contract: Value =
            serde_json::from_str(include_str!("../../../../../contracts/config-lock.json"))
                .unwrap();
        assert_eq!(
            CONFIG_LOCK_SUFFIX,
            contract["lockFileSuffix"].as_str().unwrap()
        );
        assert_eq!(
            CONFIG_LOCK_STALE.as_millis() as u64,
            contract["staleMs"].as_u64().unwrap()
        );
        let owner = &contract["owners"]["services/hub/cmd/brain/configlock.go"];
        assert_eq!(
            CONFIG_LOCK_WAIT.as_millis() as u64,
            owner["maxWaitMs"].as_u64().unwrap()
        );
        assert_eq!(
            CONFIG_LOCK_RETRY.as_millis() as u64,
            owner["retryMs"].as_u64().unwrap()
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/config.yaml");
        let lock = dir.path().join("new/config.yaml.lock");
        let recorded = std::cell::Cell::new(false);
        let result: Result<()> = (|| {
            let _guard = ConfigLock::take_recording(&path, |_| {
                recorded.set(true);
                Err(std::io::Error::other("diagnostic write failed"))
            })?;
            assert!(
                lock.is_file(),
                "lock must surround protected body even without diagnostic text"
            );
            bail!("protected body failed")
        })();
        assert!(recorded.get());
        assert_eq!(result.unwrap_err().to_string(), "protected body failed");
        assert!(
            !lock.exists(),
            "diagnostic failure must not orphan the acquired lock"
        );
        let guard = ConfigLock::take(&path).unwrap();
        assert!(lock.is_file());
        drop(guard);
        assert!(!lock.exists());
    }

    #[test]
    fn config_lock_contention_classifies_delete_pending_and_bounds_failed_stale_removal() {
        use std::io::{Error, ErrorKind};
        for (error, want) in [
            (Error::from(ErrorKind::AlreadyExists), true),
            (Error::from(ErrorKind::PermissionDenied), cfg!(windows)),
            (Error::from_raw_os_error(32), cfg!(windows)),
            (Error::from(ErrorKind::NotFound), false),
            (Error::from(ErrorKind::InvalidInput), false),
        ] {
            assert_eq!(config_lock_contention(&error), want, "{error}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let lock = dir.path().join("config.yaml.lock");
        fs::create_dir(&lock).unwrap();
        fs::write(lock.join("child"), "must remain").unwrap();
        // A directory is an unremovable lock on every platform. Even if it
        // becomes stale during the wait, removal cannot authorize entry.
        let started = Instant::now();
        assert!(
            ConfigLock::take_with_policy(
                &path,
                Duration::from_millis(50),
                Duration::ZERO,
                |_| panic!("unremovable stale lock admitted its writer")
            )
            .is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            fs::read_to_string(lock.join("child")).unwrap(),
            "must remain"
        );
    }

    #[cfg(unix)]
    #[test]
    fn lock_filename_preserves_non_unicode_host_path_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let ordinary = dir.path().join("ordinary.yaml");
        let ordinary_lock = dir.path().join("ordinary.yaml.lock");
        let guard = ConfigLock::take(&ordinary).unwrap();
        assert!(ordinary_lock.is_file());
        drop(guard);
        assert!(!ordinary_lock.exists());
        let path = dir
            .path()
            .join(std::ffi::OsString::from_vec(b"config-\xff.yaml".to_vec()));
        let expected = dir.path().join(std::ffi::OsString::from_vec(
            b"config-\xff.yaml.lock".to_vec(),
        ));
        // Some filesystems (including APFS) reject invalid UTF-8 names. Probe
        // the exact OS bytes so refusal is verified, not treated as a skip or
        // inferred from a platform name. No other I/O failure is acceptable.
        let supported = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&expected)
        {
            Ok(file) => {
                drop(file);
                fs::remove_file(&expected).unwrap();
                true
            }
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(libc::EILSEQ), "{error}");
                false
            }
        };
        match ConfigLock::take(&path) {
            Ok(lock) => {
                assert!(
                    supported,
                    "a rejected raw filename must not become a lossy lock"
                );
                assert!(expected.is_file());
                drop(lock);
            }
            Err(error) => {
                assert!(!supported, "a supported raw filename failed: {error}");
                assert_eq!(
                    error
                        .downcast_ref::<std::io::Error>()
                        .and_then(std::io::Error::raw_os_error),
                    Some(libc::EILSEQ),
                    "{error}"
                );
            }
        }
        assert!(!dir.path().join("config-\u{fffd}.yaml.lock").exists());
        assert!(!expected.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn real_atomic_write_errors_propagate_and_unreadable_sources_never_reach_writer() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("file-not-directory");
        fs::write(&parent, "keep bytes").unwrap();
        assert!(write_config(&parent.join("config.yaml"), &defaults()).is_err());
        assert_eq!(fs::read_to_string(&parent).unwrap(), "keep bytes");
        let unreadable = dir.path().join("config.yaml");
        fs::create_dir(&unreadable).unwrap();
        fs::write(unreadable.join("recoverable"), "original").unwrap();
        let config = Config::open(unreadable.clone());
        let called = std::cell::Cell::new(false);
        config
            .save_using(
                json!({"ui":{"theme":"memory-only"}}),
                false,
                || {},
                |_, _| {
                    called.set(true);
                    Ok(())
                },
            )
            .unwrap();
        assert!(
            !called.get(),
            "a read failure must block the writer, not merely hope its replacement fails"
        );
        assert_eq!(
            fs::read_to_string(unreadable.join("recoverable")).unwrap(),
            "original"
        );
    }

    #[test]
    fn same_timestamp_length_changes_invalidate_cached_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(&path, "ui:\n  theme: original\n").unwrap();
        let config = Config::open(path.clone());
        let before = stamp(&path).unwrap();
        fs::write(&path, "ui:\n  theme: different-length\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(before.0))
            .unwrap();
        let after = stamp(&path).unwrap();
        assert_eq!(after.0, before.0);
        assert_ne!(after.1, before.1);
        assert_eq!(config.get()["ui"]["theme"], "different-length");
    }

    #[test]
    fn failed_write_never_reports_or_caches_unpersisted_settings_and_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(&path, "ui:\n  theme: before\n").unwrap();
        let config = Config::open(path.clone());
        let prior = fs::read(&path).unwrap();
        let called = std::cell::Cell::new(false);
        let result = config
            .save_using(
                serde_json::json!({"ui":{"theme":"after"}}),
                false,
                || {},
                |_, _| {
                    called.set(true);
                    bail!("fixture atomic write failure")
                },
            )
            .unwrap();
        assert!(called.get());
        assert_eq!(result["ui"]["theme"], "before");
        assert_eq!(config.get()["ui"]["theme"], "before");
        assert_eq!(fs::read(&path).unwrap(), prior);
        assert!(!dir.path().join("config.yaml.lock").exists());
        assert_eq!(
            config
                .save(serde_json::json!({"ui":{"theme":"recovered"}}), false)
                .unwrap()["ui"]["theme"],
            "recovered"
        );
    }

    #[test]
    fn stamp_retry_merges_an_outside_write_and_bounds_continuous_churn() {
        for continuous in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.yaml");
            let config = Config::open(path.clone());
            config
                .save(json!({"projects":{"existing":{"label":"Keep"}}}), false)
                .unwrap();
            let attempts = std::cell::Cell::new(0);
            let writes = std::cell::Cell::new(0);
            let result = config
                .save_using(
                    json!({"ui":{"theme":"requested"}}),
                    false,
                    || {
                        let attempt = attempts.get();
                        attempts.set(attempt + 1);
                        if attempt == 0 || continuous {
                            let mut outside: Value =
                                serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
                            outside["projects"]["outsider"] =
                                json!({"label":"x".repeat(attempt + 1)});
                            // Different length guarantees a changed stamp even on coarse filesystems.
                            write_config(&path, &outside).unwrap();
                        }
                    },
                    |path, next| {
                        writes.set(writes.get() + 1);
                        write_config(path, next)
                    },
                )
                .unwrap();
            let disk = Config::open(path).get();
            assert_eq!(disk["projects"]["existing"]["label"], "Keep");
            assert!(disk["projects"].get("outsider").is_some());
            assert!(!dir.path().join("config.yaml.lock").exists());
            if continuous {
                assert_eq!(attempts.get(), 5);
                assert_eq!(writes.get(), 0);
                assert_ne!(result["ui"]["theme"], "requested");
                assert_ne!(disk["ui"]["theme"], "requested");
                assert_eq!(
                    config
                        .save(json!({"ui":{"theme":"recovered"}}), false)
                        .unwrap()["ui"]["theme"],
                    "recovered"
                );
            } else {
                assert_eq!(attempts.get(), 2);
                assert_eq!(writes.get(), 1);
                assert_eq!(result["ui"]["theme"], "requested");
                assert_eq!(disk["ui"]["theme"], "requested");
            }
        }
    }

    #[test]
    fn bare_defaults_cannot_replace_populated_state_but_seed_and_normal_saves_work() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        write_config(&path, &defaults()).unwrap();
        write_config(&path, &defaults()).unwrap();
        let original = "ui:\n  theme: custom\nclaude:\n  skipPermissionsDefault: true\nprojects:\n  custom: {name: Keep}\nonboardingDismissed: true\n";
        fs::write(&path, original).unwrap();
        let mut migrated = defaults();
        migrated["keybindings"] = json!({"mode":"vim","leader":"space"});
        migrate_keys(&mut migrated);
        assert_eq!(migrated, defaults());
        assert!(
            write_config(&path, &migrated)
                .unwrap_err()
                .to_string()
                .contains("bare defaults")
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let config = Config::open(path.clone());
        config
            .save(json!({"ui":{"theme":"changed"}}), false)
            .unwrap();
        let restored = Config::open(path).get();
        assert_eq!(restored["ui"]["theme"], "changed");
        assert_eq!(restored["claude"]["skipPermissionsDefault"], true);
        assert_eq!(restored["projects"]["custom"]["name"], "Keep");
        assert_eq!(restored["onboardingDismissed"], true);
    }
}

#[cfg(all(test, windows))]
mod windows_replace_tests {
    use super::*;

    /// The parallel writers of one brief hold it open for a moment each, and
    /// a save that met one failed with "Access is denied".
    #[test]
    fn a_save_waits_out_a_reader_that_has_the_document_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brief.md");
        fs::write(&path, b"old").unwrap();
        // Readable and writable by others, but not replaceable.
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&path)
            .unwrap();
        let reading = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(reader);
        });
        atomic_bytes(&path, b"new").unwrap();
        reading.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// Scanners open new files as they appear, some without sharing the right
    /// to delete them.
    #[test]
    fn a_scanner_cannot_keep_a_released_lock_in_place() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 3;
        const SHARE_ALL: u32 = 7;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let lock = dir.path().join("config.yaml.lock");
        for share in [SHARE_READ_WRITE, SHARE_ALL] {
            let guard = ConfigLock::take(&path).unwrap();
            let scanner = fs::OpenOptions::new()
                .read(true)
                .share_mode(share)
                .open(&lock);
            assert_eq!(scanner.is_ok(), share == SHARE_ALL, "{scanner:?}");
            drop(guard);
            // Longer than the hub once kept trying to remove the file.
            let scan = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                drop(scanner);
            });
            drop(ConfigLock::take(&path).unwrap());
            scan.join().unwrap();
            assert!(!lock.exists(), "share {share}");
        }
    }
}
