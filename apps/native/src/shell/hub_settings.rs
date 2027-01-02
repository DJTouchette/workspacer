//! The hub's shared background and fleet settings that Settings shows
//! (keep-warm, worktree cleanup, the Fleet Manager, Diagnose), read with the
//! hub's own defaults and changed one JSON pointer at a time.
use serde_json::{Value, json};

use crate::kernel::Provider;
use crate::shell::acp_agents::{AcpAgent, AcpChange};

/// One hub setting the native Settings change, by JSON pointer into the
/// shared config. Saved as a nested patch, so the rest of its section stays.
#[derive(Clone, Debug, PartialEq)]
pub struct HubChange {
    pub pointer: &'static str,
    pub value: Value,
    /// An edit of `acp.agents`, a list the hub replaces whole: `value` is
    /// then made from the hub's current list just before the save.
    pub acp: Option<AcpChange>,
}

impl HubChange {
    pub fn new(pointer: &'static str, value: impl Into<Value>) -> Self {
        Self {
            pointer,
            value: value.into(),
            acp: None,
        }
    }

    /// Add, change or remove one ACP agent.
    pub fn acp_agent(change: AcpChange) -> Self {
        Self {
            acp: Some(change),
            ..Self::new("/acp/agents", Value::Null)
        }
    }

    /// The change as it is to be saved over `config`.
    pub(crate) fn made_on(&self, config: &Value) -> anyhow::Result<Self> {
        Ok(match &self.acp {
            Some(change) => Self::new(self.pointer, change.apply(config)?),
            None => self.clone(),
        })
    }

    /// Start the assistant on `agent`. A provider runs titles and Diagnose too;
    /// a custom agent runs the assistant only.
    pub fn assistant(agent: &AssistantAgent) -> Self {
        let agents = match agent {
            AssistantAgent::Provider(provider) => json!({
                "managerProvider": provider.as_str(),
                "lookout": {"provider": null},
            }),
            AssistantAgent::Custom(id) => json!({
                "lookout": {"provider": Provider::Acp.as_str(), "acpAgent": id},
            }),
        };
        Self::new("", json!({ "agents": agents }))
    }

    /// Replace `tickets.jira` with what Settings shows.
    pub fn jira(jira: &JiraSettings) -> Self {
        Self::new(
            "/tickets/jira",
            json!({
                "site": jira.site,
                "email": jira.email,
                "tokenFile": jira.token_file,
                "api": jira.api,
                "projects": jira.projects,
                "jql": jira.jql,
            }),
        )
    }

    /// Replace `gitServers.<kind>` and `tickets.<kind>.projects` with what
    /// Settings shows, in one save. Blank fields clear a server: a save
    /// cannot remove a key, and the hub reads a blank one as not set up.
    /// GitHub's site is beside its projects, and `gh` holds its sign-in.
    pub fn git_server(kind: GitServer, server: &GitServerSettings) -> Self {
        if kind == GitServer::Github {
            return Self::new(
                "",
                json!({"tickets": {"github": {
                    "site": server.site,
                    "projects": server.projects,
                }}}),
            );
        }
        Self::new(
            "",
            json!({
                "gitServers": {kind.id(): {
                    "site": server.site,
                    "tokenFile": server.token_file,
                }},
                "tickets": {kind.id(): {"projects": server.projects}},
            }),
        )
    }

    /// Whether the change writes at or under `pointer`.
    pub fn touches(&self, pointer: &str) -> bool {
        self.pointer.starts_with(pointer)
            || self.pointer.is_empty() && self.value.pointer(pointer).is_some()
    }

    pub(crate) fn patch(&self) -> Value {
        self.pointer
            .split('/')
            .filter(|segment| !segment.is_empty())
            .rev()
            .fold(self.value.clone(), |inner, key| json!({ key: inner }))
    }

    /// Whether the saved config holds the value; numbers compare by value so
    /// a writer that stores 5 for 5.0 still counts, and objects check every
    /// key sent so extra keys on the hub do not look like a failed save.
    pub(crate) fn kept(&self, saved: &Value) -> bool {
        fn matches(saved: &Value, sent: &Value) -> bool {
            match (saved, sent) {
                (Value::Number(saved), Value::Number(sent)) => saved.as_f64() == sent.as_f64(),
                (Value::Object(saved), Value::Object(sent)) => sent
                    .iter()
                    .all(|(k, v)| saved.get(k).is_some_and(|sv| matches(sv, v))),
                (saved, sent) => saved == sent,
            }
        }
        saved
            .pointer(self.pointer)
            .is_some_and(|saved| matches(saved, &self.value))
    }
}

/// Providers keep-warm can warm (the hub's `WARMABLE_PROVIDERS`).
pub const KEEP_WARM_PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];
/// The providers the assistant can run on (`agents.managerProvider`), beside
/// the custom agents.
pub const MANAGER_PROVIDERS: [Provider; 6] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Antigravity,
    Provider::Copilot,
    Provider::OpenCode,
    Provider::Pi,
];

/// What the assistant starts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantAgent {
    Provider(Provider),
    /// A custom (ACP) agent, by its id.
    Custom(String),
}

impl Default for AssistantAgent {
    fn default() -> Self {
        Self::Provider(Provider::default())
    }
}

impl AssistantAgent {
    /// What the hub starts it on with `config` (`Lookout::open_locked`): its
    /// own choice, else the manager's.
    fn of(config: &Value) -> Self {
        let set = |value: &Value| value.as_str().unwrap_or("").trim().to_owned();
        let agents = &config["agents"];
        let own = set(&agents["lookout"]["provider"]);
        if own == Provider::Acp.as_str() {
            return Self::Custom(set(&agents["lookout"]["acpAgent"]));
        }
        [own, set(&agents["managerProvider"])]
            .iter()
            .map(|id| Provider::from(id.as_str()))
            .find(|provider| MANAGER_PROVIDERS.contains(provider))
            .map_or(Self::Provider(Provider::Claude), Self::Provider)
    }
}

/// The hub settings native shows in Settings → Background and Agents, with
/// the hub's own defaults applied so a missing key reads as what it does.
pub fn hub_settings(config: &Value) -> Value {
    let warm = &config["claude"]["keepWarm"];
    let providers: Vec<String> = match &warm["providers"] {
        Value::Null => vec![Provider::Claude.as_str().into()],
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    };
    let cleanup = &config["agents"]["artifactCleanup"];
    let (assistant, custom) = match AssistantAgent::of(config) {
        AssistantAgent::Provider(provider) => (provider, None),
        AssistantAgent::Custom(agent) => (Provider::Acp, Some(agent)),
    };
    let jira = &config["tickets"]["jira"];
    let jira_projects: Vec<String> = jira["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    let jira_api = match jira["api"].as_str().map(str::trim) {
        Some("cloud") => "cloud",
        Some("server" | "datacenter" | "data-center") => "server",
        _ => "",
    };
    json!({
        "keepWarm": {
            "enabled": warm["enabled"] == true,
            "providers": providers,
            "mode": warm["mode"].as_str().unwrap_or("auto"),
            "intervalHours": warm["intervalHours"].as_f64().unwrap_or(5.0),
            "dailyAt": warm["dailyAt"].as_str().unwrap_or("08:00"),
        },
        "artifactCleanup": {
            // The scheduler runs unless `enabled` is present and not true.
            "enabled": cleanup.get("enabled").is_none_or(|e| *e == Value::Bool(true)),
            "minAgeHours": cleanup["minAgeHours"].as_f64().unwrap_or(1.0),
            "worktreeRoot": config["agents"]["worktreeRoot"].as_str().map(str::trim).unwrap_or(""),
        },
        "fleetFullAccess": config["agents"]["fleetFullAccess"] == true,
        // Off unless exactly true, like the hub's spawn plan.
        "sharedMemory": config["agents"]["sharedMemory"] == true,
        "assistantProvider": assistant.as_str(),
        "assistantAcpAgent": custom,
        "pollUsageOnBoot": config["usage"]["pollOnBoot"] != false,
        "checkProviderOnStartup": config["agents"]["checkProviderOnStartup"] != false,
        "idlePauseMinutes": idle_pause_minutes(config),
        "acpAgents": crate::shell::acp_agents::snapshot(config),
        // Off unless exactly true, like the hub's `prewarm_resume`.
        "prewarmResume": config["sessions"]["prewarmResume"] == true,
        // Likewise, like the hub's `keep_awake::enabled`.
        "keepAwake": config["agents"]["keepAwake"] == true,
        // Likewise, like the hub's `prompt_suggestions`.
        "promptSuggestions": config["sessions"]["promptSuggestions"] == true,
        // On unless it is exactly false, like the hub's `lookout_summaries`.
        "lookoutSummaries": config["agents"]["lookout"]["summaries"] != false,
        // Null until someone has chosen: each device then keeps its own.
        "simpleChat": config["ui"]["simpleChat"].as_bool(),
        // The assistant's own folder ("": the hub's default) and when it
        // starts a fresh conversation (8 h unless one of the hub's values).
        "lookoutCwd": config["agents"]["lookout"]["cwd"].as_str().map(str::trim).unwrap_or(""),
        "lookoutFreshAfterIdleHours": config["agents"]["lookout"]["freshAfterIdleHours"]
            .as_u64()
            .filter(|h| LOOKOUT_IDLE_HOURS.contains(h))
            .unwrap_or(DEFAULT_LOOKOUT_IDLE_HOURS),
        // Both on unless exactly false, like the hub's `Settings`.
        "pullRequestAutoLink": config["pullRequests"]["autoLink"] != false,
        "pullRequestNotifyAgent": config["pullRequests"]["notifyAgent"] != false,
        "ticketNotifyAgent": config["tickets"]["notifyAgent"] != false,
        "browserPath": config["browser"]["path"].as_str().map(str::trim).unwrap_or(""),
        // On unless exactly false.
        "browserRecord": config["browser"]["record"] != false,
        "browserKeepDays": config["browser"]["keepRecordingsDays"]
            .as_u64()
            .map_or(7, |days| days.clamp(1, 90)),
        // Off unless exactly true: the browser then asks about each site.
        "browserAllowAllSites": config["browser"]["allowAllSites"] == true,
        // Blank provider: the harness the error came from. Blank Claude
        // model: Sonnet (the hub's `diagnose::target`).
        "diagnose": {
            "provider": config["agents"]["diagnose"]["provider"].as_str().map(str::trim).unwrap_or(""),
            "claudeModel": config["agents"]["diagnose"]["models"]["claude"].as_str().map(str::trim).unwrap_or(""),
        },
        "jira": {
            "site": jira["site"].as_str().map(str::trim).unwrap_or(""),
            "email": jira["email"].as_str().map(str::trim).unwrap_or(""),
            "tokenFile": jira["tokenFile"].as_str().map(str::trim).unwrap_or(""),
            "api": jira_api,
            "projects": jira_projects,
            "jql": jira["jql"].as_str().map(str::trim).unwrap_or(""),
        },
        "gitServers": GitServer::ALL
            .into_iter()
            .map(|kind| {
                let server = match kind {
                    GitServer::Github => &config["tickets"]["github"],
                    _ => &config["gitServers"][kind.id()],
                };
                let text = |key: &str| server[key].as_str().map(str::trim).unwrap_or("");
                let projects: Vec<&str> = config["tickets"][kind.id()]["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|project| !project.is_empty())
                    .collect();
                // As the hub reads it: left out, GitLab's own; blank with the
                // token file, cleared.
                let blank = |key: &str| server[key].is_string() && text(key).is_empty();
                let public = kind == GitServer::Gitlab
                    && server.is_object()
                    && text("site").is_empty()
                    && !(blank("site") && blank("tokenFile"));
                let settings = json!({
                    "site": if public { GITLAB_COM } else { text("site") },
                    "tokenFile": text("tokenFile"),
                    "projects": projects,
                });
                (kind.id().to_owned(), settings)
            })
            .collect::<serde_json::Map<_, _>>(),
    })
}

/// Idle times after which a quiet session is paused, as Settings offers them
/// (`sessions.idleShutdownMinutes`, 0 being off), and the hub's default.
pub const IDLE_PAUSE_MINUTES: [u64; 6] = [0, 5, 15, 30, 60, 240];
pub const DEFAULT_IDLE_PAUSE_MINUTES: u64 = 30;

/// Read as the hub's `idle_shutdown_after` does.
fn idle_pause_minutes(config: &Value) -> u64 {
    let minutes = &config["sessions"]["idleShutdownMinutes"];
    minutes
        .as_u64()
        .or_else(|| {
            minutes
                .as_f64()
                .filter(|m| *m >= 0.)
                .map(|m| m.round() as u64)
        })
        .unwrap_or(DEFAULT_IDLE_PAUSE_MINUTES)
}

/// How long recordings may be kept, as Settings offers it.
pub const BROWSER_KEEP_DAYS: [u64; 4] = [1, 7, 30, 90];

/// The assistant's folder when `agents.lookout.cwd` is empty, as Settings
/// shows it.
pub const DEFAULT_LOOKOUT_FOLDER: &str = "~/.workspacer/lookout";
/// The idle times after which the assistant starts a fresh conversation
/// (`agents.lookout.freshAfterIdleHours`), 0 being off, and the default.
pub const LOOKOUT_IDLE_HOURS: [u64; 4] = [0, 4, 8, 24];
pub const DEFAULT_LOOKOUT_IDLE_HOURS: u64 = 8;

/// The hub settings Settings shows, as [`hub_settings`] reads them (the
/// hub's defaults applied); parsed in `wire::dto::shell`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HubSettings {
    pub keep_warm: KeepWarm,
    pub artifact_cleanup: ArtifactCleanup,
    pub fleet_full_access: bool,
    /// `agents.sharedMemory`: new Claude and Codex sessions share their
    /// notes instead of each keeping its own memory.
    pub shared_memory: bool,
    /// What the assistant starts on.
    pub assistant: AssistantAgent,
    pub poll_usage_on_boot: bool,
    pub check_provider_on_startup: bool,
    /// `sessions.idleShutdownMinutes`: how long a quiet session keeps its
    /// process (0: until it is stopped).
    pub idle_pause_minutes: u64,
    /// `sessions.prewarmResume`: opening a paused Claude session starts its
    /// CLI ahead of the message that resumes it.
    pub prewarm_resume: bool,
    /// `agents.keepAwake`: the hub's computer does not go to sleep while
    /// agents work on it.
    pub keep_awake: bool,
    /// `sessions.promptSuggestions`: Claude suggests the next prompt after a
    /// turn, in the sessions the user starts.
    pub prompt_suggestions: bool,
    /// `agents.lookout.summaries`: the hub keeps running lineage summaries
    /// with the summary model.
    pub lookout_summaries: bool,
    /// `ui.simpleChat`: Simplified chat on every client of the hub; `None` until
    /// it has been switched on one of them.
    pub simple_chat: Option<bool>,
    /// `agents.lookout.cwd`: the assistant's own folder ("": the default,
    /// [`DEFAULT_LOOKOUT_FOLDER`]).
    pub lookout_cwd: String,
    /// `agents.lookout.freshAfterIdleHours`: one of [`LOOKOUT_IDLE_HOURS`]
    /// (0: off).
    pub lookout_fresh_after_idle_hours: u64,
    /// `pullRequests.autoLink`: link a session to its branch's pull request.
    pub pull_request_auto_link: bool,
    /// `pullRequests.notifyAgent`: tell the agent what is new on it.
    pub pull_request_notify_agent: bool,
    /// `tickets.notifyAgent`: tell the agent what others change on the
    /// tickets attached to its session.
    pub ticket_notify_agent: bool,
    /// `browser.path`: the Chromium the hub runs ("": the one it finds).
    pub browser_path: String,
    /// `browser.record`: what agents do in the browser is recorded.
    pub browser_record: bool,
    /// `browser.keepRecordingsDays`: 1 to 90.
    pub browser_keep_days: u64,
    /// `browser.allowAllSites`: agents open any site without asking.
    pub browser_allow_all_sites: bool,
    /// Diagnose's provider ("" = the error's own).
    pub diagnose_provider: String,
    /// Diagnose's Claude model ("" = the hub's default, Sonnet).
    pub diagnose_claude_model: String,
    /// `tickets.jira`.
    pub jira: JiraSettings,
    /// GitLab and Gitea, in the order of [`GitServer::ALL`].
    pub git_servers: [GitServerSettings; 3],
    /// `acp.agents`, without the values of their environment.
    pub acp_agents: Vec<AcpAgent>,
}

pub const GITLAB_COM: &str = "https://gitlab.com";

/// A git server whose issues may be tickets: one the user runs and signs the
/// hub in to by token, or GitHub, where the hub uses `gh`'s sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitServer {
    Gitlab,
    Gitea,
    Github,
}

impl GitServer {
    pub const ALL: [Self; 3] = [Self::Gitlab, Self::Gitea, Self::Github];

    /// As in `gitServers`, `tickets` and the hub's trackers.
    pub fn id(self) -> &'static str {
        match self {
            Self::Gitlab => "gitlab",
            Self::Gitea => "gitea",
            Self::Github => "github",
        }
    }
}

/// `gitServers.<kind>`, and the repositories whose issues are tickets
/// (`tickets.<kind>.projects`). GitHub's site is `tickets.github.site`, blank
/// for github.com, and it has no token file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitServerSettings {
    pub site: String,
    pub token_file: String,
    pub projects: Vec<String>,
}

/// Parse comma- or whitespace-separated repositories (`"team/app, team/lib"`).
pub fn parse_repositories(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        if !part.is_empty() && !out.iter().any(|known| known.eq_ignore_ascii_case(part)) {
            out.push(part.to_owned());
        }
    }
    out
}

/// `tickets.jira`: how the hub reaches Jira.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JiraSettings {
    pub site: String,
    pub email: String,
    pub token_file: String,
    /// `""` (auto-detect), `"cloud"` or `"server"`.
    pub api: String,
    pub projects: Vec<String>,
    pub jql: String,
}

/// API modes Settings offers for Jira ("" = auto-detect from host).
pub const JIRA_APIS: [&str; 3] = ["", "cloud", "server"];

/// Parse comma- or whitespace-separated Jira project keys (`"hvms, ops"` -> `["HVMS", "OPS"]`).
pub fn parse_jira_projects(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let key = part.trim().to_ascii_uppercase();
        if !key.is_empty() && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// `claude.keepWarm`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeepWarm {
    pub enabled: bool,
    pub providers: Vec<String>,
    /// `auto`, `interval` or `daily`.
    pub mode: String,
    pub interval_hours: f64,
    /// `HH:MM`.
    pub daily_at: String,
}

/// `agents.artifactCleanup` and the worktree root it sweeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArtifactCleanup {
    pub enabled: bool,
    pub min_age_hours: f64,
    /// "" = the hub's default (`~/.workspacer/worktrees`).
    pub worktree_root: String,
}

/// Harnesses Settings offers for Diagnose ("" = the error's own).
pub const DIAGNOSE_PROVIDERS: [&str; 3] = ["", "claude", "codex"];
/// Claude models Settings offers for Diagnose ("" = the hub's default, Sonnet).
pub const DIAGNOSE_CLAUDE_MODELS: [&str; 3] = ["", "haiku", "opus"];

/// `dailyAt` moved by whole hours, wrapping at midnight; minutes are kept.
/// An unparseable time starts from 08:00.
pub fn shift_daily_at(at: &str, hours: i32) -> String {
    let (h, m) = at
        .split_once(':')
        .and_then(|(h, m)| Some((h.trim().parse::<i32>().ok()?, m.trim().parse::<i32>().ok()?)))
        .filter(|(h, m)| (0..24).contains(h) && (0..60).contains(m))
        .unwrap_or((8, 0));
    format!("{:02}:{:02}", (h + hours).rem_euclid(24), m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_settings_read_missing_keys_as_the_hubs_defaults() {
        let read = hub_settings(&json!({}));
        assert_eq!(
            read,
            json!({
                "keepWarm": {
                    "enabled": false,
                    "providers": ["claude"],
                    "mode": "auto",
                    "intervalHours": 5.0,
                    "dailyAt": "08:00",
                },
                "artifactCleanup": {"enabled": true, "minAgeHours": 1.0, "worktreeRoot": ""},
                "fleetFullAccess": false,
                "sharedMemory": false,
                "assistantProvider": "claude",
                "assistantAcpAgent": null,
                "pollUsageOnBoot": true,
                "checkProviderOnStartup": true,
                "idlePauseMinutes": 30,
                "acpAgents": [],
                "prewarmResume": false,
                "keepAwake": false,
                "promptSuggestions": false,
                "lookoutSummaries": true,
                "simpleChat": null,
                "pullRequestAutoLink": true,
                "pullRequestNotifyAgent": true,
                "ticketNotifyAgent": true,
                "browserPath": "",
                "browserRecord": true,
                "browserKeepDays": 7,
                "browserAllowAllSites": false,
                "lookoutCwd": "",
                "lookoutFreshAfterIdleHours": 8,
                "diagnose": {"provider": "", "claudeModel": ""},
                "jira": {
                    "site": "",
                    "email": "",
                    "tokenFile": "",
                    "api": "",
                    "projects": [],
                    "jql": "",
                },
                "gitServers": {
                    "gitlab": {"site": "", "tokenFile": "", "projects": []},
                    "gitea": {"site": "", "tokenFile": "", "projects": []},
                    "github": {"site": "", "tokenFile": "", "projects": []},
                },
            })
        );
        assert_eq!(
            hub_settings(&json!({
                "tickets": {
                    "jira": {
                        "site": " https://acme.atlassian.net ",
                        "email": "a@acme.com",
                        "tokenFile": "~/.config/workspacer/jira-token",
                        "api": "cloud",
                        "projects": ["proj", " OPS "],
                        "jql": "project = PROJ",
                    }
                }
            }))["jira"],
            json!({
                "site": "https://acme.atlassian.net",
                "email": "a@acme.com",
                "tokenFile": "~/.config/workspacer/jira-token",
                "api": "cloud",
                "projects": ["PROJ", "OPS"],
                "jql": "project = PROJ",
            })
        );
        let gitea = GitServerSettings {
            site: "https://git.acme.com".into(),
            token_file: "~/gitea-token".into(),
            projects: parse_repositories(" team/app,Team/App\nteam/lib "),
        };
        assert_eq!(gitea.projects, ["team/app", "team/lib"]);
        let change = HubChange::git_server(GitServer::Gitea, &gitea);
        let mut saved = change.patch();
        saved["gitServers"]["gitlab"] = json!({"site": "https://gitlab.acme.com"});
        assert!(change.kept(&saved));
        assert!(change.touches("/gitServers/gitea") && !change.touches("/gitServers/gitlab"));
        assert!(!change.touches("/tickets/jira"));
        let read = hub_settings(&saved);
        assert_eq!(read["gitServers"]["gitea"]["projects"][1], "team/lib");
        let parsed = <HubSettings as crate::requests::Reply>::parse(&read).unwrap();
        assert_eq!(parsed.git_servers[1], gitea);
        assert_eq!(parsed.git_servers[0].site, "https://gitlab.acme.com");
        assert!(!change.kept(&json!({"gitServers": {"gitea": {}}})));
        let github = GitServerSettings {
            projects: vec!["me/app".into()],
            ..Default::default()
        };
        let change = HubChange::git_server(GitServer::Github, &github);
        assert_eq!(
            change.patch(),
            json!({"tickets": {"github": {"site": "", "projects": ["me/app"]}}})
        );
        assert!(change.touches("/tickets/github") && !change.touches("/tickets/gitlab"));
        let parsed =
            <HubSettings as crate::requests::Reply>::parse(&hub_settings(&change.patch())).unwrap();
        assert_eq!(parsed.git_servers[2], github);
        for (gitlab, site) in [
            (json!({}), GITLAB_COM),
            (json!({"site": "", "tokenFile": "~/t"}), GITLAB_COM),
            (json!({"site": "", "tokenFile": ""}), ""),
            (json!(null), ""),
        ] {
            let read = hub_settings(&json!({"gitServers": {"gitlab": gitlab}}));
            assert_eq!(read["gitServers"]["gitlab"]["site"], site);
        }
        assert_eq!(parse_jira_projects("hvms, ops HVMS "), vec!["HVMS", "OPS"]);
        let change = HubChange::new(
            "/tickets/jira",
            json!({"site": "https://acme.atlassian.net"}),
        );
        assert!(change.kept(
            &json!({"tickets": {"jira": {"site": "https://acme.atlassian.net", "extra": 1}}})
        ));
        assert!(!change.kept(&json!({})));
        assert_eq!(
            hub_settings(&json!({"agents": {"diagnose": {"provider": " codex ",
                "models": {"claude": "haiku"}}}}))["diagnose"],
            json!({"provider": "codex", "claudeModel": "haiku"})
        );
        let set = hub_settings(&json!({
            "claude": {"keepWarm": {"enabled": true, "providers": ["claude", "codex"],
                "mode": "daily", "intervalHours": 3, "dailyAt": "06:30"}},
            "agents": {"artifactCleanup": {"enabled": "yes", "minAgeHours": 6},
                "fleetFullAccess": true, "managerProvider": " codex ",
                "checkProviderOnStartup": false, "lookout": {"summaries": false}},
            "usage": {"pollOnBoot": false},
            "pullRequests": {"notifyAgent": false},
            "tickets": {"notifyAgent": false},
        }));
        assert_eq!(set["keepWarm"]["providers"], json!(["claude", "codex"]));
        assert_eq!(set["keepWarm"]["intervalHours"], json!(3.0));
        // Anything but `true` turns the scheduler off, like the hub's policy.
        assert_eq!(set["artifactCleanup"]["enabled"], false);
        assert_eq!(set["assistantProvider"], "codex");
        assert_eq!(set["pollUsageOnBoot"], false);
        assert_eq!(set["checkProviderOnStartup"], false);
        assert_eq!(set["lookoutSummaries"], false);
        assert_eq!(set["pullRequestAutoLink"], true);
        assert_eq!(set["pullRequestNotifyAgent"], false);
        assert_eq!(set["ticketNotifyAgent"], false);
        let browser = hub_settings(&json!({"browser": {
            "path": " /opt/chromium ", "record": false, "keepRecordingsDays": 900}}));
        assert_eq!(browser["browserPath"], "/opt/chromium");
        assert_eq!(browser["browserRecord"], false);
        assert_eq!(browser["browserKeepDays"], 90);
        for (value, on) in [(json!(true), true), (json!("true"), false)] {
            let read = hub_settings(&json!({"browser": {"allowAllSites": value}}));
            assert_eq!(read["browserAllowAllSites"], on);
        }
        for (value, minutes) in [
            (json!(0), 0),
            (json!(12.6), 13),
            (json!(-3), 30),
            (json!("soon"), 30),
        ] {
            let read = hub_settings(&json!({"sessions": {"idleShutdownMinutes": value}}));
            assert_eq!(read["idlePauseMinutes"], minutes);
        }
        for (value, on) in [(json!(true), true), (json!("true"), false)] {
            let read = hub_settings(&json!({"agents": {"keepAwake": value}}));
            assert_eq!(read["keepAwake"], on);
            assert_eq!(
                <HubSettings as crate::requests::Reply>::parse(&read).map(|s| s.keep_awake),
                Some(on)
            );
        }
        // Pre-warm is off unless exactly true.
        assert_eq!(set["prewarmResume"], false);
        for (value, on) in [
            (json!(true), true),
            (json!("yes"), false),
            (json!(1), false),
        ] {
            let read = hub_settings(&json!({"sessions": {"prewarmResume": value}}));
            assert_eq!(read["prewarmResume"], on);
            assert_eq!(
                <HubSettings as crate::requests::Reply>::parse(&read).map(|s| s.prewarm_resume),
                Some(on)
            );
        }
        for (value, on) in [(json!(true), true), (json!("true"), false)] {
            let read = hub_settings(&json!({"agents": {"sharedMemory": value}}));
            assert_eq!(read["sharedMemory"], on);
            assert_eq!(
                <HubSettings as crate::requests::Reply>::parse(&read).map(|s| s.shared_memory),
                Some(on)
            );
        }
        let assistant = hub_settings(&json!({"agents": {"lookout": {
            "cwd": " /srv/juno ", "freshAfterIdleHours": 24}}}));
        assert_eq!(assistant["lookoutCwd"], "/srv/juno");
        assert_eq!(assistant["lookoutFreshAfterIdleHours"], 24);
        assert_eq!(
            hub_settings(&json!({"agents": {"lookout": {"freshAfterIdleHours": 5}}}))["lookoutFreshAfterIdleHours"],
            8
        );
        let assistant = |agents: Value| {
            let read = hub_settings(&json!({ "agents": agents }));
            <HubSettings as crate::requests::Reply>::parse(&read)
                .unwrap()
                .assistant
        };
        let provider = AssistantAgent::Provider;
        let custom = AssistantAgent::Custom("gem".into());
        for (agents, expected) in [
            (json!({}), provider(Provider::Claude)),
            (
                json!({"managerProvider": "gemini"}),
                provider(Provider::Claude),
            ),
            (json!({"managerProvider": "pi"}), provider(Provider::Pi)),
            (
                json!({"managerProvider": "pi", "lookout": {"provider": "codex"}}),
                provider(Provider::Codex),
            ),
            (
                json!({"managerProvider": "pi", "lookout": {"provider": "acp", "acpAgent": "gem"}}),
                custom.clone(),
            ),
        ] {
            assert_eq!(assistant(agents), expected);
        }
        // What is picked is what the hub then starts it on.
        for agent in [provider(Provider::OpenCode), custom] {
            let patch = HubChange::assistant(&agent).patch();
            assert_eq!(assistant(patch["agents"].clone()), agent);
        }
    }
    #[test]
    fn hub_change_patches_one_path_and_verifies_it_on_readback() {
        let change = HubChange::new("/claude/keepWarm/intervalHours", 8.0);
        assert_eq!(
            change.patch(),
            json!({"claude": {"keepWarm": {"intervalHours": 8.0}}})
        );
        assert!(change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 8}}})));
        assert!(!change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 5}}})));
        assert!(!change.kept(&json!({})));
        let providers = HubChange::new("/claude/keepWarm/providers", json!(["codex"]));
        assert!(providers.kept(&json!({"claude": {"keepWarm": {"providers": ["codex"]}}})));
        assert_eq!(shift_daily_at("08:30", 1), "09:30");
        assert_eq!(shift_daily_at("23:00", 1), "00:00");
        assert_eq!(shift_daily_at("00:15", -1), "23:15");
        assert_eq!(shift_daily_at("noon", 1), "09:00");
    }
}
