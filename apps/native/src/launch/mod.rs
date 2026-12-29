//! Native launch choices. Catalogs come from the connected hub, never local CLIs.
//! [`provider_cli`] resolves, probes and updates the installed provider CLIs.
pub mod handoff;
pub mod launch_controller;
pub mod model_catalog;
pub mod new_session;
pub mod prewarm;
pub mod provider_cli;
pub mod requests;
pub mod state;

use anyhow::{Result, ensure};
use serde_json::Value;

use crate::kernel::{CodexAccess, Provider};

/// The built-in providers native launches offer, in picker order. Configured
/// ACP agents ([`Provider::Acp`], one row each) follow them.
pub const LAUNCH_PROVIDERS: [Provider; 3] =
    [Provider::Claude, Provider::Codex, Provider::Antigravity];

/// Launch-side questions about a [`Provider`]; the kernel enum itself stays
/// free of any one client's choices.
pub trait LaunchProvider {
    /// A built-in provider native launches start ([`LAUNCH_PROVIDERS`]).
    /// Configured ACP agents launch too, but only as the agent rows the hub
    /// lists ([`Provider::Acp`] with an agent id), never as a default.
    fn launchable(&self) -> bool;
    /// Speaks Claude Code's permission vocabulary (Claude, and Antigravity
    /// and ACP agents through the shared ACP client, which maps it onto the
    /// agent's own modes): `default`, `acceptEdits`, `auto`, `plan`,
    /// `bypassPermissions`.
    fn claude_permissions(&self) -> bool;
    /// The launchable provider after this one, wrapping around.
    fn next_launchable(&self) -> Provider;
}

impl LaunchProvider for Provider {
    fn launchable(&self) -> bool {
        LAUNCH_PROVIDERS.contains(self)
    }

    fn claude_permissions(&self) -> bool {
        matches!(
            self,
            Provider::Claude | Provider::Antigravity | Provider::Acp
        )
    }

    fn next_launchable(&self) -> Provider {
        let at = LAUNCH_PROVIDERS.iter().position(|p| p == self);
        LAUNCH_PROVIDERS[at.map_or(0, |at| (at + 1) % LAUNCH_PROVIDERS.len())].clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Codex only: [`CodexAccess::ReadOnly`].
    ReadOnly,
    /// Codex only: [`CodexAccess::Workspace`].
    Workspace,
    #[default]
    Ask,
    AcceptEdits,
    Auto,
    Plan,
    FullAccess,
}

impl From<CodexAccess> for Permission {
    fn from(level: CodexAccess) -> Self {
        match level {
            CodexAccess::ReadOnly => Self::ReadOnly,
            CodexAccess::Workspace => Self::Workspace,
            CodexAccess::Ask => Self::Ask,
            CodexAccess::Full => Self::FullAccess,
        }
    }
}

impl Permission {
    /// Every mode `provider` has, which is what a running session can be
    /// switched between. A new one may be offered fewer: [`Self::offered`].
    pub fn choices(provider: &Provider) -> &'static [Self] {
        match provider {
            Provider::Codex => &[Self::ReadOnly, Self::Workspace, Self::Ask, Self::FullAccess],
            provider if provider.claude_permissions() => &[
                Self::Ask,
                Self::AcceptEdits,
                Self::Auto,
                Self::Plan,
                Self::FullAccess,
            ],
            _ => &[Self::Ask, Self::FullAccess],
        }
    }

    /// What a new `provider` session can start with on a hub that lists
    /// `codex_access` (`launch.providers`' Codex row). An older hub lists
    /// nothing and would start a sandboxed level at Ask, so it is not offered
    /// one.
    pub fn offered(provider: &Provider, codex_access: &[String]) -> Vec<Self> {
        Self::choices(provider)
            .iter()
            .copied()
            .filter(|choice| {
                choice
                    .sandboxed()
                    .is_none_or(|level| codex_access.iter().any(|l| l == level.as_str()))
            })
            .collect()
    }

    /// The Codex level this is, if it is one of the two that state their own
    /// sandbox. Neither is full access, and only Codex has them.
    pub fn sandboxed(self) -> Option<CodexAccess> {
        match self {
            Self::ReadOnly => Some(CodexAccess::ReadOnly),
            Self::Workspace => Some(CodexAccess::Workspace),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read only",
            Self::Workspace => "Own folder only",
            Self::Ask => "Ask to approve",
            Self::AcceptEdits => "Accept edits",
            Self::Auto => "Auto",
            Self::Plan => "Plan mode",
            Self::FullAccess => "Full access",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ReadOnly => {
                "Reads files and runs commands that change nothing. Asks before it changes a file or goes online."
            }
            Self::Workspace => {
                "Never asks. Can read everything and change files in its own folder and the temp folder. Changes elsewhere, git commits and going online are refused."
            }
            Self::Ask => "The agent asks when a tool needs approval.",
            Self::AcceptEdits => "Allow file edits; other tools may still need approval.",
            Self::Auto => "Approve edits and safe commands; ask before irreversible actions.",
            Self::Plan => "Explore and plan before making changes.",
            Self::FullAccess => "Run tools without approval prompts.",
        }
    }

    /// The choice a session's reported mode (`livePermissionMode` or its
    /// launch setting) names, if it is one this client offers. A Codex level
    /// from a newer release reads as the least access; `None` for Codex means
    /// only that nothing was reported.
    pub fn from_wire(provider: &Provider, mode: &str) -> Option<Self> {
        if *provider == Provider::Codex {
            let mode = mode.trim();
            return (!mode.is_empty()).then(|| CodexAccess::read(mode).into());
        }
        let normalized = match mode {
            "accept-edits" => "acceptEdits",
            other => other,
        };
        Self::choices(provider)
            .iter()
            .copied()
            .find(|choice| choice.wire(provider).is_ok_and(|wire| wire == normalized))
    }

    pub fn wire(self, provider: &Provider) -> Result<&'static str> {
        ensure!(
            Self::choices(provider).contains(&self),
            "Permission mode is unavailable for this provider"
        );
        Ok(match (provider.claude_permissions(), self) {
            (true, Self::Ask) => "default",
            (true, Self::FullAccess) => "bypassPermissions",
            (_, Self::Ask) => "ask",
            (_, Self::FullAccess) => "yolo",
            (_, Self::AcceptEdits) => "acceptEdits",
            (_, Self::Auto) => "auto",
            (_, Self::Plan) => "plan",
            (_, Self::ReadOnly) => CodexAccess::ReadOnly.as_str(),
            (_, Self::Workspace) => CodexAccess::Workspace.as_str(),
        })
    }
}

pub fn absolute_directory(cwd: &str) -> bool {
    let cwd = cwd.trim();
    let bytes = cwd.as_bytes();
    !cwd.contains('\0')
        && (cwd.starts_with('/')
            || cwd.starts_with("\\\\")
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\')))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
    pub windows: Vec<u64>,
    pub is_default: bool,
    /// Reasoning-effort ids this model accepts, as its provider reports them
    /// (Codex `model/list`); empty when the catalog does not say.
    pub efforts: Vec<String>,
    /// The level a launch runs at when no effort is sent, when reported.
    pub default_effort: Option<String>,
}

/// Claude Code's `--effort` ladder. Claude reports no per-model list; this is
/// the launch flag's vocabulary (the desktop's `CLAUDE_EFFORT_LEVELS`), not the
/// wider `/effort` command's, so a launch never sends a level the flag rejects.
pub const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Codex's ladder until the live catalog says what the chosen model accepts.
pub const CODEX_FALLBACK_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// The effort levels a launch may request for this provider and model choice.
/// `model` is the catalog row for the chosen ID; `None` for Provider default
/// or a custom ID. Provider default uses the catalog's default model when one
/// is marked, since that is the model the launch will actually run.
pub fn effort_levels(
    provider: &Provider,
    model: Option<&ModelChoice>,
    catalog: &[ModelChoice],
) -> Vec<String> {
    if provider.is_claude() {
        return CLAUDE_EFFORTS.iter().map(|s| (*s).to_owned()).collect();
    }
    let row = model.or_else(|| catalog.iter().find(|m| m.is_default));
    match row {
        Some(row) if !row.efforts.is_empty() => row.efforts.clone(),
        // An ACP agent's levels are only what its catalog says.
        _ if *provider == Provider::Acp => Vec::new(),
        _ => CODEX_FALLBACK_EFFORTS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    }
}

/// Codex's Persistent mode, as the reasoning-effort value that turns it on
/// (`ReasoningEffort::Persistent`). Offered only where the model catalog
/// lists it.
pub const PERSISTENT_EFFORT: &str = "persistent";

pub fn effort_label(id: &str) -> String {
    match id {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        // Codex Persistent mode rides the effort slot: the model keeps
        // working toward the goal (checking, resting, resuming) in one turn.
        PERSISTENT_EFFORT => "∞ Persistent".into(),
        other => other.to_owned(),
    }
}

impl ModelChoice {
    /// The label with the raw ID beside it when that says more. Which model
    /// is the provider's default is not marked; menus offer "Provider
    /// default" as its own row instead.
    pub fn picker_label(&self) -> String {
        // The id adds nothing when the label is just its pretty name.
        let same = self.label.eq_ignore_ascii_case(&self.id)
            || crate::launch::model_catalog::model_display_name(&self.label)
                == crate::launch::model_catalog::model_display_name(&self.id);
        if same {
            self.label.clone()
        } else {
            format!("{} · {}", self.label, self.id)
        }
    }
}

/// The key of a harness's catalog in [`state::LaunchState::known`] and of
/// its favorites: the provider, or `acp/<agent>` for a configured ACP agent.
pub fn catalog_slot(provider: &Provider, agent: &str) -> String {
    if *provider == Provider::Acp {
        format!("acp/{agent}")
    } else {
        provider.as_str().to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogKey {
    pub provider: Provider,
    pub cwd: String,
    /// The configured ACP agent whose catalog this is (`acpAgent`), or for
    /// Claude the launch profile whose account it lists (empty: the default
    /// one); empty for every other provider. Each has its own models.
    pub agent: String,
}

impl CatalogKey {
    /// Its key in [`state::LaunchState::known`].
    pub fn known_slot(&self) -> String {
        if self.provider.is_claude() {
            account_slot(&self.agent)
        } else {
            catalog_slot(&self.provider, &self.agent)
        }
    }
}

/// [`CatalogKey::known_slot`] of a Claude account (a launch profile's id;
/// empty: the default one).
pub fn account_slot(profile: &str) -> String {
    let claude = catalog_slot(&Provider::Claude, "");
    if profile.is_empty() {
        claude
    } else {
        format!("{claude}@{profile}")
    }
}

/// One configured ACP agent, from the hub's `launch.providers` rows
/// (`{provider:"acp", acpAgent, name, found}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpAgentChoice {
    pub id: String,
    pub name: String,
    /// Its command exists on the hub's machine.
    pub found: bool,
    /// Why its config entry cannot launch (a relative command), when it
    /// cannot.
    pub problem: Option<String>,
}

/// No request: a catalog nobody asked for must not read as the answer for
/// Claude (the provider's own default) with no project, the key the form
/// asks for first, or it shows "No models were returned" before asking.
impl Default for CatalogKey {
    fn default() -> Self {
        Self {
            provider: Provider::Unknown(String::new()),
            cwd: String::new(),
            agent: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub key: CatalogKey,
    pub loading: bool,
    pub models: Vec<ModelChoice>,
    pub error: Option<String>,
}

/// Effort ids are short ASCII words; anything else is not sent to a provider.
pub fn valid_effort(effort: &str) -> bool {
    !effort.is_empty()
        && effort.len() <= 32
        && effort
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether a launch error says the agent may have started anyway: the hub's
/// "launch admission may have executed … inspect its outcome before retrying"
/// and "do not retry blindly", or this client's own outcome-unknown receipts.
/// Such a failure is not a clean refusal; starting again could launch twice.
pub fn uncertain_outcome(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "may have executed",
        "outcome unknown",
        "outcome is unknown",
        "do not retry",
    ]
    .iter()
    .any(|phrase| error.contains(phrase))
}

/// Whether a launch error says the provider's CLI is not on the hub's host
/// (claudemon's `MissingCli`), so nothing started and Provider setup helps.
pub fn missing_provider(error: &str) -> bool {
    [
        "isn't installed where Workspacer can find it",
        "can't start: there is no program to run at",
    ]
    .iter()
    .any(|phrase| error.contains(phrase))
}

/// Rename a parsed Claude catalog's aliases after what they mean changed
/// (see [`crate::launch::model_catalog::alias_versions_generation`]). True when any name
/// changed.
pub fn relabel_claude_models(models: &mut [ModelChoice]) -> bool {
    let mut changed = false;
    for model in models {
        let label = crate::launch::model_catalog::model_display_name(&model.id);
        if model.label != label {
            model.label = label;
            changed = true;
        }
    }
    changed
}

/// The hub Claude catalog's guess at each alias's version, as (alias, label)
/// pairs: its labels name the newest model it has seen an alias session run
/// ("Opus 5.5"). Read here, applied by whoever knows the catalog is still the
/// current hub's ([`apply_alias_guesses`]), so a late answer from a hub this
/// client has since left teaches nothing.
pub fn claude_alias_guesses(value: &Value) -> Result<Vec<(String, String)>> {
    let rows = value
        .get("aliases")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Hub returned an invalid model catalog"))?;
    Ok(rows
        .iter()
        .take(500)
        .filter_map(|row| {
            let alias = row["model"].as_str().or_else(|| row["value"].as_str())?;
            Some((alias.to_owned(), row["label"].as_str()?.to_owned()))
        })
        .collect())
}

/// Seed every alias name from the connected hub's guesses until a session
/// reports its own, so a fresh launch shows versions too.
pub fn apply_alias_guesses(guesses: &[(String, String)]) {
    for (alias, label) in guesses {
        crate::launch::model_catalog::guess_alias_version(alias, label);
    }
}

pub fn parse_models(provider: &Provider, value: Value) -> Result<Vec<ModelChoice>> {
    let claude = provider.is_claude();
    let rows = if claude {
        value.get("aliases")
    } else {
        Some(&value)
    }
    .and_then(Value::as_array)
    .ok_or_else(|| anyhow::anyhow!("Hub returned an invalid model catalog"))?;
    let mut models: Vec<ModelChoice> = Vec::new();
    for row in rows.iter().take(500) {
        let raw = if claude {
            row["model"].as_str().or_else(|| row["value"].as_str())
        } else {
            row["id"].as_str()
        };
        let Some(raw) = raw.filter(|id| !id.trim().is_empty() && !id.starts_with('<')) else {
            continue;
        };
        let id = if claude {
            raw.strip_suffix("[1m]").unwrap_or(raw)
        } else {
            raw
        };
        let window = if claude {
            row["contextWindow"]
                .as_u64()
                .filter(|w| *w > 0)
                .or_else(|| raw.ends_with("[1m]").then_some(1_000_000))
        } else {
            None
        };
        if let Some(existing) = models.iter_mut().find(|m| m.id == id) {
            if let Some(window) = window
                && !existing.windows.contains(&window)
            {
                existing.windows.push(window);
            }
            continue;
        }
        // Claude Code's own name for a row from its model list ("Opus 5.5",
        // "Mythos …"); a built-in alias is named the way every other label
        // names it: the newer of the hub's guess and what a session showed
        // it resolving to.
        let label = if claude {
            row["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| crate::launch::model_catalog::model_display_name(id))
        } else {
            row["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned()
        };
        let efforts = row["effortLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|e| valid_effort(e))
            .map(str::to_owned)
            .collect();
        models.push(ModelChoice {
            id: id.into(),
            label,
            windows: window.into_iter().collect(),
            is_default: row["default"].as_bool().unwrap_or(false),
            efforts,
            default_effort: row["defaultEffort"]
                .as_str()
                .filter(|e| valid_effort(e))
                .map(Into::into),
        });
    }
    for model in &mut models {
        model.windows.sort_unstable();
    }
    // Claude's Provider default is the hub's configured model
    // (`claude.defaultModel`), when it names one: that row is the default.
    if let Some(default) = claude
        .then(|| value["defaultModel"].as_str())
        .flatten()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        let default = default.strip_suffix("[1m]").unwrap_or(default);
        for model in &mut models {
            model.is_default = model.id == default;
        }
    }
    Ok(models)
}

/// The model a launch of `request` runs, as the hub's spawn plan decides
/// it: the one its launch profile pins (only a Claude launch naming a
/// profile, as [`new_session::NewSession::params`] sends one), else the one
/// it names, else (Provider default) the catalog's default for Claude, when
/// the catalog is Claude's and says. Another provider with none named runs
/// whatever its CLI defaults to, which nothing here knows: empty, as when
/// nothing says.
pub fn launch_model(
    request: &new_session::NewSession,
    catalog: &Catalog,
    profiles: Option<&crate::shell::launch_profiles::Profiles>,
) -> String {
    let pinned = request
        .profile_id
        .as_deref()
        .filter(|_| request.provider == Provider::Claude && request.resume_session_id.is_none())
        .and_then(|id| profiles?.get(id)?.pinned_model());
    if let Some(pinned) = pinned {
        return pinned.to_owned();
    }
    let named = request.model.trim();
    if !named.is_empty() {
        return named.to_owned();
    }
    if request.provider != Provider::Claude || catalog.key.provider != request.provider {
        return String::new();
    }
    catalog
        .models
        .iter()
        .find(|m| m.is_default)
        .map(|m| m.id.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A catalog nobody asked for is no answer to the first request the
    /// form makes (Claude, no project).
    #[test]
    fn an_unrequested_catalog_answers_no_key() {
        let first = CatalogKey {
            provider: Provider::Claude,
            cwd: String::new(),
            agent: String::new(),
        };
        assert_ne!(Catalog::default().key, first);
        assert!(!Catalog::default().key.provider.launchable());
    }

    /// Rows from Claude Code's own list keep its names; the built-in alias
    /// rows after them fold into the same model (adding a `[1m]` window).
    #[test]
    fn claude_rows_from_the_cli_keep_their_names() {
        let models = parse_models(
            &Provider::Claude,
            json!({"aliases":[
                {"model":"opus","value":"opus","displayName":"Opus 5.5","contextWindow":1000000},
                {"model":"claude-mythos-1","value":"claude-mythos-1","displayName":"Mythos [CVE]"},
                {"model":"sonnet","value":"sonnet","label":"Sonnet","contextWindow":200000},
                {"model":"sonnet","value":"sonnet[1m]","label":"Sonnet","contextWindow":1000000},
                {"model":"opus","value":"opus","label":"Opus","contextWindow":200000}
            ]}),
        )
        .unwrap();
        let named: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("opus", "Opus 5.5"),
                ("claude-mythos-1", "Mythos [CVE]"),
                (
                    "sonnet",
                    crate::launch::model_catalog::model_display_name("sonnet").as_str()
                ),
            ]
        );
        assert_eq!(models[0].windows, [200_000, 1_000_000]);
        assert_eq!(models[2].windows, [200_000, 1_000_000]);
    }

    #[test]
    fn acp_launches_name_their_agent_and_never_queue() {
        use crate::controller::NewSession;
        let launch = |agent: &str, resume: Option<&str>| NewSession {
            provider: Provider::Acp,
            cwd: "/project".into(),
            acp_agent: agent.into(),
            resume_session_id: resume.map(Into::into),
            ..Default::default()
        };
        let params = launch("gem", None).params().unwrap();
        assert_eq!(params["provider"], "acp");
        assert_eq!(params["acpAgent"], "gem");
        // ACP agents take Claude's access vocabulary, mapped by the engine.
        assert_eq!(params["permissionMode"], "default");
        assert!(launch("", None).params().is_err());
        // A resume may leave the agent to the hub's launch record.
        let resumed = launch("", Some("s")).params().unwrap();
        assert!(resumed.get("acpAgent").is_none());
        // An agent id rides only with provider acp.
        let mut codex = launch("gem", None);
        codex.provider = Provider::Codex;
        assert!(codex.params().is_err());
        // Built-in defaults only: an ACP agent is never the default provider.
        assert!(!Provider::Acp.launchable());
        assert!(Provider::Acp.resumable());
        // Queued and peer launches refuse it.
        let submit = crate::topology::hosts::SpawnSubmit {
            host: crate::topology::hosts::HostChoice::Best,
            provider: Provider::Acp,
            cwd: "/project".into(),
            prompt: "do it".into(),
            model: String::new(),
            effort: String::new(),
            permission_mode: String::new(),
            label: String::new(),
            worktree: false,
        };
        assert!(submit.params().unwrap_err().contains("cannot be queued"));
        // The hub's rows: built-ins by provider, agents by id.
        let rows = serde_json::json!([
            {"provider":"claude","found":true},
            {"provider":"codex","codexAccess":["read-only",7,"workspace"]},
            {"provider":"acp","acpAgent":"gem","name":"Gemini","found":true},
            {"provider":"acp","acpAgent":"rel","found":false,"problem":"relative"},
            {"provider":"acp","name":"no id","found":true}
        ]);
        let installed: Vec<(String, bool)> = crate::wire::dto::launch::installed(&rows).unwrap();
        assert_eq!(installed, [("claude".to_owned(), true)]);
        assert_eq!(
            crate::wire::dto::launch::codex_access(&rows),
            ["read-only", "workspace"]
        );
        let older = serde_json::json!([{"provider":"codex","found":true}]);
        assert!(crate::wire::dto::launch::codex_access(&older).is_empty());
        let agents = crate::wire::dto::launch::acp_agents(&rows).unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0].name, "Gemini");
        assert!(agents[0].found);
        assert_eq!(agents[1].name, "rel");
        assert_eq!(agents[1].problem.as_deref(), Some("relative"));
    }

    #[test]
    fn uncertain_outcomes_are_told_apart_from_clean_refusals() {
        for error in [
            "launch admission may have executed for session s: daemon returned 503; inspect its outcome before retrying",
            "spawn failed; launch admission may have executed for session s; reservation retained, do not retry blindly",
            "Disconnected; outcome unknown",
            "Spawn returned no session ID; outcome unknown. Refresh sessions before retrying",
        ] {
            assert!(uncertain_outcome(error), "{error}");
        }
        for error in [
            "Choose a project folder first.",
            "provider executable not found",
            "",
        ] {
            assert!(!uncertain_outcome(error), "{error}");
        }
    }

    /// Claude's Provider default is the hub's configured model: its row is
    /// the default, and a launch that names no model shows it.
    #[test]
    fn claudes_configured_default_is_the_launchs_model() {
        let models = parse_models(
            &Provider::Claude,
            json!({"defaultModel":"haiku","aliases":[{"model":"opus"},{"model":"haiku"}]}),
        )
        .unwrap();
        assert_eq!(
            models.iter().map(|m| m.is_default).collect::<Vec<_>>(),
            [false, true]
        );
        let catalog = Catalog {
            key: CatalogKey {
                provider: Provider::Claude,
                ..CatalogKey::default()
            },
            models,
            ..Default::default()
        };
        let mut request = new_session::NewSession {
            provider: Provider::Claude,
            ..Default::default()
        };
        assert_eq!(launch_model(&request, &catalog, None), "haiku");
        request.model = "opus".into();
        assert_eq!(launch_model(&request, &catalog, None), "opus");
        // Another provider's catalog says nothing of this launch.
        let codex = new_session::NewSession {
            provider: "codex".into(),
            ..Default::default()
        };
        assert_eq!(launch_model(&codex, &catalog, None), "");
        // Nor does another provider's own catalog: its CLI's default is
        // not this client's to name.
        let codex_catalog = Catalog {
            key: CatalogKey {
                provider: "codex".into(),
                ..CatalogKey::default()
            },
            models: catalog.models.clone(),
            ..Default::default()
        };
        assert_eq!(launch_model(&codex, &codex_catalog, None), "");

        // A launch profile's pin outranks the model asked for, as the
        // hub's spawn plan has it, in both spellings, the last one named.
        let profile = |args: &[&str]| crate::shell::launch_profiles::Profile {
            id: "p".into(),
            extra_args: args.iter().map(|a| a.to_string()).collect(),
            ..Default::default()
        };
        let profiles = |args: &[&str]| {
            crate::shell::launch_profiles::Profiles(vec![profile(args)], Default::default())
        };
        request.profile_id = Some("p".into());
        let pinned = profiles(&["--model", "sonnet"]);
        assert_eq!(launch_model(&request, &catalog, Some(&pinned)), "sonnet");
        let pinned = profiles(&["--model=sonnet", "--verbose", "--model", "fast"]);
        assert_eq!(launch_model(&request, &catalog, Some(&pinned)), "fast");
        // No pin, a flag where its value should be, or no such profile.
        for args in [&["--verbose"][..], &["--model", "--verbose"][..]] {
            let none = profiles(args);
            assert_eq!(launch_model(&request, &catalog, Some(&none)), "opus");
        }
        assert_eq!(launch_model(&request, &catalog, None), "opus");
        // Only a launch that sends its profile: not a resume.
        request.resume_session_id = Some("a".into());
        assert_eq!(launch_model(&request, &catalog, Some(&pinned)), "opus");
    }

    #[test]
    fn claude_families_group_windows() {
        let models = parse_models(
            &Provider::Claude,
            json!({"aliases": [
            {"model":"opus","contextWindow":200000},
            {"model":"opus","contextWindow":1000000},
            {"value":"sonnet[1m]","label":"Sonnet"},
            {"model":"opus","contextWindow":1000000},
            {"model":"<synthetic>"}
        ],"seen":["claude-old-model"]}),
        )
        .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0],
            ModelChoice {
                id: "opus".into(),
                label: "Opus".into(),
                windows: vec![200000, 1000000],
                is_default: false,
                ..Default::default()
            }
        );
        assert_eq!(models[1].id, "sonnet");
        assert_eq!(models[1].windows, vec![1000000]);
        assert_eq!(models[0].picker_label(), "Opus");
    }

    #[test]
    fn claude_rows_name_the_version_a_session_saw_the_alias_run_as() {
        crate::launch::model_catalog::learn_alias_version("opus", "claude-opus-5-5");
        let models = parse_models(
            &Provider::Claude,
            json!({"aliases": [{"model":"opus","label":"Opus 4.99"}, {"model":"haiku"}]}),
        )
        .unwrap();
        assert_eq!(models[0].label, "Opus 5.5");
        // The alias adds nothing to its own pretty name.
        assert_eq!(models[0].picker_label(), "Opus 5.5");
        assert_eq!(models[1].picker_label(), "Haiku");
    }

    #[test]
    fn the_hub_catalog_seeds_alias_versions_until_a_session_reports_newer() {
        let generation = crate::launch::model_catalog::alias_versions_generation();
        // The hub's guess from transcripts names the aliases at startup; a
        // family it has no version for stays the family.
        let catalog = json!({"aliases": [
            {"model":"opus","label":"Opus 5.5"},
            {"model":"opus[1m]","label":"Opus 5.5","contextWindow":1000000},
            {"model":"haiku","label":"Haiku"},
            // A label that names another family teaches nothing.
            {"model":"sonnet","label":"Opus 9"}
        ]});
        // Parsing alone applies nothing: only the controller, once it knows
        // the answer is the connected hub's, applies the guesses.
        let mut models = parse_models(&Provider::Claude, catalog.clone()).unwrap();
        let labels =
            |models: &[ModelChoice]| models.iter().map(|m| m.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&models), ["Opus", "Haiku", "Sonnet"]);
        assert_eq!(
            crate::launch::model_catalog::alias_versions_generation(),
            generation
        );
        apply_alias_guesses(&claude_alias_guesses(&catalog).unwrap());
        assert!(relabel_claude_models(&mut models));
        assert_eq!(labels(&models), ["Opus 5.5", "Haiku", "Sonnet"]);
        assert!(crate::launch::model_catalog::alias_versions_generation() > generation);
        assert_eq!(
            crate::launch::model_catalog::model_display_name("opus[1m]"),
            "Opus 5.5 · 1M"
        );
        assert!(!relabel_claude_models(&mut models));
        // An older live report does not undo the guess.
        crate::launch::model_catalog::learn_alias_version("opus", "claude-opus-5-1");
        assert!(!relabel_claude_models(&mut models));
        // A newer one renames every cached alias row.
        crate::launch::model_catalog::learn_alias_version("haiku", "claude-haiku-5");
        crate::launch::model_catalog::learn_alias_version("opus", "Opus 5.6");
        assert!(relabel_claude_models(&mut models));
        assert_eq!(labels(&models), ["Opus 5.6", "Haiku 5", "Sonnet"]);
        // And a later, older guess does not downgrade it either.
        apply_alias_guesses(
            &claude_alias_guesses(&json!({"aliases": [{"model":"opus","label":"Opus 5.5"}]}))
                .unwrap(),
        );
        assert!(!relabel_claude_models(&mut models));
        // Forgetting the guesses (a new hub connection) keeps what sessions
        // reported themselves.
        crate::launch::model_catalog::forget_alias_guesses();
        assert!(!relabel_claude_models(&mut models));
        assert!(claude_alias_guesses(&json!([])).is_err());
    }

    #[test]
    fn live_models_preserve_exact_ids_and_labels() {
        let models = parse_models(
            &Provider::Codex,
            json!([
                {"id":"model-a","label":"Model A","default":true},
                {"id":"model-a","label":"Duplicate"},
                {"id":"model-b[1m]","label":""},
                {"id":""}
            ]),
        )
        .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].label, "Model A");
        assert_eq!(models[0].picker_label(), "Model A · model-a");
        assert_eq!(models[1].id, "model-b[1m]");
        assert!(parse_models(&Provider::Codex, json!({"error":"no catalog"})).is_err());
    }

    #[test]
    fn codex_catalog_uses_live_display_labels_without_rewriting_launch_ids() {
        let models = parse_models(
            &Provider::Codex,
            json!([
                {"id":"gpt-6.1-sol","label":"GPT-6.1-Sol","default":true},
                {"id":"account-special","label":"GPT-6-Astra","default":false}
            ]),
        )
        .unwrap();
        assert_eq!(models[0].picker_label(), "GPT-6.1-Sol");
        assert_eq!(models[1].picker_label(), "GPT-6-Astra · account-special");
        assert!(models[0].is_default);
        let request = crate::controller::NewSession {
            provider: "codex".into(),
            cwd: "/project".into(),
            model: models[1].id.clone(),
            ..Default::default()
        };
        assert_eq!(request.params().unwrap()["model"], "account-special");
    }

    #[test]
    fn permissions_and_context_reach_spawn_without_cross_provider_modes() {
        use crate::controller::NewSession;
        for provider in ["claude", "codex"] {
            for &permission in Permission::choices(&Provider::from(provider)) {
                assert_eq!(
                    Permission::from_wire(
                        &Provider::from(provider),
                        permission.wire(&Provider::from(provider)).unwrap()
                    ),
                    Some(permission)
                );
                let request = NewSession {
                    provider: provider.into(),
                    cwd: "/project".into(),
                    model: "exact-model".into(),
                    context_window: Some(1000000),
                    permission,
                    ..Default::default()
                };
                let params = request.params().unwrap();
                assert_eq!(
                    params["permissionMode"],
                    permission.wire(&Provider::from(provider)).unwrap()
                );
                assert_eq!(
                    params["skipPermissions"],
                    permission == Permission::FullAccess
                );
                assert_eq!(params["model"], "exact-model");
                assert_eq!(params["contextWindow"], 1000000);
            }
        }
        assert!(Permission::Plan.wire(&Provider::Codex).is_err());
        assert!(Permission::AcceptEdits.wire(&Provider::Claude).is_ok());
        assert_eq!(Permission::Auto.wire(&Provider::Claude).unwrap(), "auto");
        assert_eq!(
            Permission::from_wire(&Provider::Claude, "auto"),
            Some(Permission::Auto)
        );
        assert!(Permission::Auto.wire(&Provider::Codex).is_err());
        assert_eq!(
            Permission::Ask.wire(&Provider::Antigravity).unwrap(),
            "default"
        );
        assert_eq!(
            Permission::AcceptEdits
                .wire(&Provider::Antigravity)
                .unwrap(),
            "acceptEdits"
        );
        assert_eq!(
            Permission::Auto.wire(&Provider::Antigravity).unwrap(),
            "auto"
        );
        assert_eq!(
            Permission::Plan.wire(&Provider::Antigravity).unwrap(),
            "plan"
        );
        assert_eq!(
            Permission::FullAccess.wire(&Provider::Antigravity).unwrap(),
            "bypassPermissions"
        );
        assert_eq!(
            Permission::from_wire(&Provider::Antigravity, "accept-edits"),
            Some(Permission::AcceptEdits)
        );
        assert_eq!(
            Permission::from_wire(&Provider::Antigravity, "auto"),
            Some(Permission::Auto)
        );
    }

    #[test]
    fn the_sandboxed_levels_are_codexs_and_only_where_the_hub_lists_them() {
        use Permission::{Ask, FullAccess, ReadOnly, Workspace};
        assert_eq!(
            Permission::choices(&Provider::Codex),
            [ReadOnly, Workspace, Ask, FullAccess]
        );
        assert_eq!(ReadOnly.wire(&Provider::Codex).unwrap(), "read-only");
        assert_eq!(Workspace.wire(&Provider::Codex).unwrap(), "workspace");
        for provider in [
            Provider::Claude,
            Provider::Antigravity,
            Provider::Acp,
            Provider::Copilot,
        ] {
            assert!(
                Permission::choices(&provider)
                    .iter()
                    .all(|p| p.sandboxed().is_none())
            );
            assert!(Workspace.wire(&provider).is_err());
            assert_eq!(Permission::from_wire(&provider, "workspace"), None);
        }
        let levels: Vec<String> = CodexAccess::ALL.map(|l| l.as_str().to_owned()).into();
        assert_eq!(
            Permission::offered(&Provider::Codex, &levels),
            Permission::choices(&Provider::Codex)
        );
        assert_eq!(
            Permission::offered(&Provider::Codex, &[]),
            [Ask, FullAccess],
            "an older hub"
        );
        assert_eq!(
            Permission::offered(&Provider::Claude, &[]),
            Permission::choices(&Provider::Claude)
        );
    }

    #[test]
    fn a_codex_level_nobody_here_knows_is_the_least_one() {
        let read = |mode| Permission::from_wire(&Provider::Codex, mode);
        assert_eq!(read("network"), Some(Permission::ReadOnly));
        assert_eq!(read("acceptEdits"), Some(Permission::Ask));
        assert_eq!(read(""), None, "not reported yet");
    }

    #[test]
    fn effort_follows_the_model_catalog_and_reaches_spawn_only_when_chosen() {
        let models = parse_models(
            &Provider::Codex,
            json!([
                {"id":"sol","label":"Sol","default":true,"effortLevels":["low","medium","high","xhigh"],"defaultEffort":"medium"},
                {"id":"mini","label":"Mini","effortLevels":["minimal","low","bad effort!"],"defaultEffort":"low"},
                {"id":"plain","label":"Plain"}
            ]),
        )
        .unwrap();
        assert_eq!(
            models[1].efforts,
            ["minimal", "low"],
            "malformed ids are dropped"
        );
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(
            effort_levels(&Provider::Codex, Some(&models[1]), &models),
            ["minimal", "low"]
        );
        assert_eq!(
            effort_levels(&Provider::Codex, None, &models),
            ["low", "medium", "high", "xhigh"],
            "provider default runs the catalog's default model"
        );
        assert_eq!(
            effort_levels(&Provider::Codex, Some(&models[2]), &models),
            CODEX_FALLBACK_EFFORTS
        );
        assert_eq!(effort_levels(&Provider::Claude, None, &[]), CLAUDE_EFFORTS);
        use crate::controller::NewSession;
        let mut request = NewSession {
            provider: "codex".into(),
            cwd: "/project".into(),
            ..Default::default()
        };
        assert!(
            request.params().unwrap().get("effort").is_none(),
            "default sends nothing"
        );
        request.effort = "xhigh".into();
        assert_eq!(request.params().unwrap()["effort"], "xhigh");
        request.effort = "x; rm".into();
        assert!(request.params().is_err());
        assert!(Permission::AcceptEdits.wire(&Provider::Codex).is_err());
    }
}
