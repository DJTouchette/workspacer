//! Launch replies read into the Launch slice's slots: provider setup checks,
//! provider CLI reports and updates, forks.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{exactly_true, lenient, object};
use crate::kernel::SessionId;
use crate::launch::state::{
    CliRelease, CliReleases, CliReport, CliRow, CliUpdated, Forked, Setup, UpdatePlan,
};
use crate::requests::Reply;

/// `sessions.spawn`'s receipt: the new session and whether its first
/// message was queued with it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Spawned {
    #[serde(default, deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(default, deserialize_with = "exactly_true")]
    pub message_queued: bool,
    /// The id the first message carries, when its provider keeps one.
    #[serde(default, deserialize_with = "lenient")]
    pub message_uuid: Option<String>,
    /// Present when an isolated worktree was asked for.
    #[serde(default, deserialize_with = "lenient")]
    pub worktree: Option<SpawnedWorktree>,
    /// Why the queue, links and agents of a continued session stayed with it.
    #[serde(default, deserialize_with = "lenient")]
    pub carry_over_error: Option<String>,
}

/// `launch.spawn`'s `worktree`: where the agent actually runs.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpawnedWorktree {
    /// The worktree's folder, or the project folder after a fallback.
    #[serde(default, deserialize_with = "lenient")]
    pub execution_cwd: Option<String>,
    #[serde(default, deserialize_with = "exactly_true")]
    pub allocated: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub branch: Option<String>,
    /// Why no worktree was made.
    #[serde(default, deserialize_with = "lenient")]
    pub error: Option<String>,
    /// The commit its branch started from; older hubs do not say.
    #[serde(default)]
    base: Value,
}

impl SpawnedWorktree {
    /// The folder the agent runs in, when the hub named one.
    pub fn execution_cwd(&self) -> Option<&str> {
        self.execution_cwd
            .as_deref()
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
    }

    /// What the New session notice says about it.
    pub fn notice(&self) -> String {
        let made = self.made();
        match super::workspace::starts_from(&self.base).filter(|_| self.allocated) {
            Some(start) => {
                let note = start.note.as_deref().map(|note| format!(". {note}"));
                format!(
                    "{made}, starting from {}{}",
                    start.label(),
                    note.unwrap_or_default()
                )
            }
            None => made,
        }
    }

    fn made(&self) -> String {
        match (
            self.allocated,
            self.branch.as_deref().filter(|b| !b.is_empty()),
        ) {
            (true, Some(branch)) => format!("Session created in an isolated worktree on {branch}"),
            (true, None) => "Session created in an isolated worktree".into(),
            (false, _) => format!(
                "Session created in the project folder: no isolated worktree ({})",
                self.error
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .unwrap_or("the hub could not make one")
            ),
        }
    }
}

impl Spawned {
    pub fn parse(reply: &Value) -> Self {
        object(reply)
    }

    /// The session the hub made, when it named one.
    pub fn session(&self) -> Option<&SessionId> {
        self.session_id.as_ref().filter(|id| !id.is_empty())
    }
}

/// The provider CLIs found on the hub's host (`agents.installed`, or a
/// setup reply's `installed`): `(provider, found)`, rows missing either
/// skipped; `None` unless an array. Configured ACP agents' rows (one per
/// agent, all `provider:"acp"`) are [`acp_agents`]' and skipped here.
pub fn installed<C: FromIterator<(String, bool)>>(rows: &Value) -> Option<C> {
    #[derive(Default, Deserialize)]
    struct Row {
        #[serde(default, deserialize_with = "lenient")]
        provider: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        found: Option<bool>,
    }
    Some(
        rows.as_array()?
            .iter()
            .filter_map(|row| {
                let row: Row = object(row);
                Some((row.provider.filter(|p| p != "acp")?, row.found?))
            })
            .collect(),
    )
}

/// The Codex access levels a `launch.providers` answer lists on its Codex row
/// (`codexAccess`). Empty from a hub that knows only `ask` and full access.
pub fn codex_access(rows: &Value) -> Vec<String> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["provider"] == "codex")
        .filter_map(|row| row["codexAccess"].as_array())
        .flatten()
        .filter_map(|level| level.as_str().map(str::to_owned))
        .collect()
}

/// The configured ACP agents in a `launch.providers` answer, in the hub's
/// order: rows `{provider:"acp", acpAgent, name, found, problem?}`. A row
/// without an id is skipped; `None` unless an array.
pub fn acp_agents(rows: &Value) -> Option<Vec<crate::launch::AcpAgentChoice>> {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(default, deserialize_with = "lenient")]
        provider: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        acp_agent: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        name: Option<String>,
        #[serde(default, deserialize_with = "exactly_true")]
        found: bool,
        #[serde(default, deserialize_with = "lenient")]
        problem: Option<String>,
    }
    Some(
        rows.as_array()?
            .iter()
            .filter_map(|row| {
                let row: Row = object(row);
                let id = row
                    .acp_agent
                    .filter(|id| row.provider.as_deref() == Some("acp") && !id.trim().is_empty())?;
                Some(crate::launch::AcpAgentChoice {
                    name: row
                        .name
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| id.clone()),
                    id,
                    found: row.found,
                    problem: row.problem.filter(|p| !p.is_empty()),
                })
            })
            .collect(),
    )
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// `{installed, readiness, readinessError}` (see `LaunchRequest::Setup`).
impl Reply for Setup {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Setup {
            installed: installed(&reply["installed"]).unwrap_or_default(),
            readiness: text(&reply["readiness"]["state"]),
            readiness_error: text(&reply["readinessError"]),
            install: reply["installed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    let command = text(&row["install"]["command"]).filter(|c| !c.is_empty())?;
                    let url = text(&row["install"]["url"]).unwrap_or_default();
                    // It is opened on a click: a web page or nothing.
                    let url = Some(url).filter(|u| u.starts_with("https://"));
                    Some((
                        text(&row["provider"])?,
                        crate::launch::state::Install {
                            command,
                            url: url.unwrap_or_default(),
                        },
                    ))
                })
                .collect(),
        })
    }
}

/// `crate::launch::provider_cli::report`'s rows; no answer unless an array.
impl Reply for CliReport {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = reply.as_array()?;
        Some(CliReport(
            rows.iter()
                .map(|row| CliRow {
                    provider: text(&row["provider"]).unwrap_or_default(),
                    custom_bin: text(&row["customBin"]).unwrap_or_default(),
                    local: row["local"] == true,
                    auto_path: text(&row["autoPath"]),
                    resolved_path: text(&row["resolvedPath"]),
                    source: text(&row["source"]),
                    env_var: text(&row["envVar"]),
                    error: text(&row["error"]),
                    version: text(&row["version"]),
                    version_error: text(&row["versionError"]),
                    update: UpdatePlan {
                        runnable: row["update"]["runnable"] == true,
                        display: text(&row["update"]["display"]).unwrap_or_default(),
                        command: row["update"]["command"] == true,
                        method: text(&row["update"]["method"]).unwrap_or_default(),
                    },
                })
                .collect(),
        ))
    }
}

/// `crate::launch::provider_cli::releases`' rows; no answer unless an array.
impl Reply for CliReleases {
    fn parse(reply: &Value) -> Option<Self> {
        Some(CliReleases(
            reply
                .as_array()?
                .iter()
                .map(|row| CliRelease {
                    provider: text(&row["provider"]).unwrap_or_default(),
                    installed: text(&row["installed"]),
                    latest: text(&row["latest"]),
                    channel: text(&row["channel"]).unwrap_or_else(|| "latest".into()),
                    error: text(&row["error"]),
                })
                .collect(),
        ))
    }
}

/// `crate::launch::provider_cli::update`'s answer.
impl Reply for CliUpdated {
    fn parse(reply: &Value) -> Option<Self> {
        Some(CliUpdated {
            before: text(&reply["before"]),
            after: text(&reply["after"]),
        })
    }
}

/// `launch.fork`: the new session's id.
impl Reply for Forked {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Forked {
            session: super::session::named_session(reply)?,
        })
    }
}
