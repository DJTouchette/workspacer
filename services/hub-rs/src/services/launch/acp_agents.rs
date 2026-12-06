//! Configured ACP agents: `acp.agents: [{id, name, command, args, env}]`.
//!
//! An ACP launch names an agent by id (`acpAgent`); everything that becomes
//! a process (command, argv, environment) comes from this config section and
//! never from the caller. `acp` is host-trusted for the same reason
//! `agents.binaries` is: a bus `config.save` drops it
//! ([`crate::services::shell::config::drop_host_trusted`]).
//!
//! The engine runs its own short-lived agent processes for the model picker
//! (`/providers/acp/models?agent=<id>`), and it looks the agent up through
//! the resolver [`share_with_engine`] installs, so that GET carries an id
//! and never an argv.
use crate::services::shell::config::Config;
use anyhow::{Result, anyhow, bail};
use claudemon::providers::acp_agent::{AcpAgentDef, command_problem, find_command};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

/// Read one `acp.agents` row. A row without an id or a command is not an
/// agent; non-string args and env values are refused rather than coerced.
fn parse(row: &Value) -> Result<AcpAgentDef> {
    let id = row["id"].as_str().map(str::trim).unwrap_or("");
    if id.is_empty() {
        bail!("an acp.agents entry needs an id");
    }
    let command = row["command"].as_str().map(str::trim).unwrap_or("");
    let name = row["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id);
    let args = match &row["args"] {
        Value::Null => Vec::new(),
        Value::Array(args) => args
            .iter()
            .map(|arg| {
                arg.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow!("acp.agents `{id}`: args must be strings"))
            })
            .collect::<Result<_>>()?,
        _ => bail!("acp.agents `{id}`: args must be a list"),
    };
    let env = match &row["env"] {
        Value::Null => HashMap::new(),
        Value::Object(env) => env
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .map(|value| (key.clone(), value.to_owned()))
                    .ok_or_else(|| anyhow!("acp.agents `{id}`: env values must be strings"))
            })
            .collect::<Result<_>>()?,
        _ => bail!("acp.agents `{id}`: env must be a map"),
    };
    Ok(AcpAgentDef {
        id: id.into(),
        name: name.into(),
        command: command.into(),
        args,
        env,
    })
}

/// Every well-formed configured agent, in config order. A malformed row is
/// skipped here (it cannot be launched; [`configured_agent`] says why).
pub fn agents(config: &Value) -> Vec<AcpAgentDef> {
    config["acp"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| parse(row).ok())
        .collect()
}

/// The configured agent `id` names, ready to launch: unknown and empty ids,
/// malformed rows and relative commands are refused.
pub fn configured_agent(config: &Value, id: &str) -> Result<AcpAgentDef> {
    let id = id.trim();
    if id.is_empty() {
        bail!("an acp launch needs acpAgent: the id of an agent under acp.agents in config.yaml");
    }
    let row = config["acp"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"].as_str().map(str::trim) == Some(id))
        .ok_or_else(|| anyhow!("no ACP agent `{id}` is configured under acp.agents"))?;
    let agent = parse(row)?;
    if let Some(problem) = command_problem(&agent.command) {
        bail!("acp.agents `{id}`: {problem}");
    }
    Ok(agent)
}

/// `launch.providers` rows for the configured agents: one per agent, found
/// when its command is an existing absolute (or `~/`) path or on `PATH`.
pub fn readiness(config: &Value) -> Vec<Value> {
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let home = claudemon::harness_bin::home_dir();
    agents(config)
        .into_iter()
        .map(|agent| {
            let problem = command_problem(&agent.command);
            let resolved = find_command(&agent.command, home.as_deref(), &search_path, cfg!(windows));
            let mut row = json!({"provider":"acp","acpAgent":agent.id,"name":agent.name,
                "found":resolved.is_some(),"resolvedPath":resolved,"customBin":agent.command,"source":"config"});
            if let Some(problem) = problem {
                row["problem"] = json!(problem);
            }
            row
        })
        .collect()
}

/// Let the owned engine look configured agents up by id (the model probe).
/// The config is read on every lookup, so an edited agent applies at once.
pub fn share_with_engine(
    engine: &claudemon::daemon::embedded::EmbeddedClient,
    config: Arc<Config>,
) {
    let resolver: claudemon::providers::acp_agent::AcpAgentResolver =
        Arc::new(move |id: &str| configured_agent(&config.get(), id).ok());
    if let Err(error) = engine.set_acp_agents(Some(resolver)) {
        tracing::warn!(%error, "the engine cannot list configured ACP agents' models");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(rows: Value) -> Value {
        json!({"acp":{"agents":rows}})
    }

    #[test]
    fn configured_agents_come_from_config_and_refuse_bad_rows() {
        // `/opt/agent` is rooted but not absolute on Windows.
        let absolute = if cfg!(windows) {
            "C:/opt/agent"
        } else {
            "/opt/agent"
        };
        let config = config(json!([
            {"id":"gem","name":"Gemini","command":"gemini","args":["--acp"],"env":{"A":"1"}},
            {"id":"home","command":"~/bin/agent"},
            {"id":"abs","command":absolute},
            {"id":"rel","command":"./agent"},
            {"id":"sub","command":"bin/agent"},
            {"id":"none","command":""},
            {"id":"badargs","command":"x","args":"--acp"},
            {"id":"badenv","command":"x","env":{"A":1}},
            {"name":"no id","command":"x"}
        ]));
        let gem = configured_agent(&config, " gem ").unwrap();
        assert_eq!(gem.name, "Gemini");
        assert_eq!(gem.command, "gemini");
        assert_eq!(gem.args, ["--acp"]);
        assert_eq!(gem.env["A"], "1");
        // A missing name reads as the id.
        assert_eq!(configured_agent(&config, "home").unwrap().name, "home");
        assert!(configured_agent(&config, "abs").is_ok());
        for (id, needle) in [
            ("", "needs acpAgent"),
            ("  ", "needs acpAgent"),
            ("missing", "no ACP agent `missing`"),
            ("rel", "relative"),
            ("sub", "relative"),
            ("none", "needs a command"),
            ("badargs", "args must be a list"),
            ("badenv", "env values must be strings"),
        ] {
            let error = configured_agent(&config, id).unwrap_err().to_string();
            assert!(error.contains(needle), "{id}: {error}");
        }
        let ids: Vec<_> = agents(&config).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["gem", "home", "abs", "rel", "sub", "none"]);
        assert!(agents(&json!({})).is_empty());
        assert!(agents(&json!({"acp":{"agents":"x"}})).is_empty());
    }

    #[test]
    fn readiness_rows_report_each_agent() {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("agent");
        std::fs::write(&agent, "fixture").unwrap();
        let config = config(json!([
            {"id":"here","name":"Here","command":agent},
            {"id":"gone","command":root.path().join("gone")},
            {"id":"rel","command":"./agent"}
        ]));
        let rows = readiness(&config);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["provider"], "acp");
        assert_eq!(rows[0]["acpAgent"], "here");
        assert_eq!(rows[0]["name"], "Here");
        assert_eq!(rows[0]["found"], true);
        assert_eq!(rows[0]["resolvedPath"], json!(agent));
        assert_eq!(rows[1]["found"], false);
        assert!(rows[1]["resolvedPath"].is_null());
        assert_eq!(rows[2]["found"], false);
        assert!(rows[2]["problem"].as_str().unwrap().contains("relative"));
    }
}
