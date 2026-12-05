//! Launch replies read into the Launch slice's slots: provider setup checks,
//! provider CLI reports and updates, forks.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{exactly_true, lenient, object};
use crate::kernel::SessionId;
use crate::launch::state::{
    CliReport, CliRow, CliUpdated, Forked, RoutePreview, RoutingMode, Setup, UpdatePlan,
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
    /// Present when an isolated worktree was asked for.
    #[serde(default, deserialize_with = "lenient")]
    pub worktree: Option<SpawnedWorktree>,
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

/// A `routing.preferences` view: `effective.modes.global` (a mode the hub
/// does not name reads as `auto`) and `configurable`; no answer unless an
/// object.
impl Reply for RoutingMode {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        let mode = reply["effective"]["modes"]["global"]
            .as_str()
            .filter(|mode| crate::launch::ROUTING_MODES.contains(mode))
            .unwrap_or("auto");
        Some(RoutingMode {
            mode: mode.to_owned(),
            configurable: reply["configurable"] == true,
        })
    }
}

/// `routing.preview`'s public projection; no answer unless an object.
impl Reply for RoutePreview {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        let word = |key: &str| text(&reply[key]).unwrap_or_default();
        Some(RoutePreview {
            provider: word("provider"),
            model: word("model"),
            effort: word("effort"),
            capability: word("capability"),
            mode: word("mode"),
            eligible: reply["eligible"] == true,
            reasons: reply["reason"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        })
    }
}
