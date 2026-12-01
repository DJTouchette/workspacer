//! Launch replies read into the Launch slice's slots: provider setup checks,
//! provider CLI reports and updates, forks.
use serde_json::Value;

use crate::launch::state::{CliReport, CliRow, CliUpdated, Forked, Setup, UpdatePlan};
use crate::requests::Reply;

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// `{installed, readiness, readinessError}` (see `LaunchRequest::Setup`).
impl Reply for Setup {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Setup {
            installed: reply["installed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| Some((text(&row["provider"])?, row["found"].as_bool()?)))
                .collect(),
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
            session: reply["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty())?
                .into(),
        })
    }
}
