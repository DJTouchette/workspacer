//! `list_hosts`: every connected machine's load, for an agent deciding
//! where to start work. It is `queue.targets` (placement's own observation of
//! this host and its peers) said in the terms `spawn_agent` takes: a row's
//! `hub` and `cwd` are what to pass on. It reserves and grants nothing.
use crate::client::Client;
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use workspacer_kernel::methods;

/// Folders listed per peer when the caller names no `cwd`.
const FOLDERS: usize = 30;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Asked {
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    cwd: Option<String>,
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    provider: Option<String>,
}

pub(super) async fn call(client: &Client, params: Value) -> Result<Value> {
    let params: Asked = crate::runtime::params::parse(params)?;
    let named = |text: Option<String>| text.map(|t| t.trim().to_owned()).unwrap_or_default();
    let (cwd, provider) = (named(params.cwd), named(params.provider));
    let targets = client
        .call(
            methods::QUEUE_TARGETS,
            json!({"kind": "spawn", "cwd": cwd, "provider": provider}),
        )
        .await?;
    Ok(answer(&targets, !cwd.is_empty()))
}

fn answer(targets: &Value, cwd_asked: bool) -> Value {
    let hosts: Vec<Value> = targets["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|target| host(target, cwd_asked))
        .collect();
    let mut answer = json!({"hosts": hosts, "suggested": targets["best"]});
    if hosts.len() == 1 {
        answer["note"] = json!("This is the only host; no peers are linked.");
    }
    answer
}

fn host(target: &Value, cwd_asked: bool) -> Value {
    let local = target["local"] == true;
    let mut row = json!({
        "host": target["host"],
        "connected": target["connected"],
        "canTakeAgent": target["eligible"],
        "why": target["reasons"],
    });
    if !local {
        row["hub"] = target["host"].clone();
    }
    if cwd_asked {
        row["cwd"] = target["resolvedCwd"].clone();
        if target["resolvedCwd"].is_null()
            && target["suggestions"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
        {
            row["possibleCwds"] = target["suggestions"].clone();
        }
    } else if !local {
        // Older peers list plain paths.
        let folders = target["cwds"].as_array().into_iter().flatten();
        row["folders"] = folders
            .map(|dir| dir.get("path").unwrap_or(dir).clone())
            .take(FOLDERS)
            .collect();
    }
    row["providers"] = target["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["found"] == true && p["authenticated"] != false)
        .map(|p| p["provider"].clone())
        .collect();
    let resources = &target["resources"];
    // `canTakeAgent` is about being able to (linked, signed in, the folder);
    // a host over its limits can, but should be the last choice.
    if let Some(open) = resources["queue"]["gate"]["open"].as_bool() {
        row["busy"] = json!(!open);
    }
    if resources.is_object() {
        let (cpu, memory, queue) = (&resources["cpu"], &resources["memory"], &resources["queue"]);
        let mut stats = Map::new();
        let mut stat = |key: &str, value: Value| {
            // Unknown is left out, so it cannot be read as zero.
            if !value.is_null() {
                stats.insert(key.into(), value);
            }
        };
        stat("os", resources["system"]["os"].clone());
        stat("arch", resources["system"]["arch"].clone());
        stat("cpuModel", cpu["model"].clone());
        stat("cores", cpu["cores"].clone());
        stat("cpuPct", tenth(&cpu["usagePct"]));
        stat("cpuPctLastMinute", tenth(&cpu["usageAvgPct"]));
        stat("load1", tenth(&cpu["load1"]));
        stat("cpuPressure", tenth(&cpu["pressureAvg10"]));
        stat("memoryTotalMb", memory["totalMb"].clone());
        stat("memoryAvailableMb", memory["availableMb"].clone());
        stat("memoryPressure", tenth(&memory["pressureAvg10"]));
        stat("ioPressure", tenth(&resources["io"]["pressureAvg10"]));
        stat("diskFreeMb", resources["disk"]["freeMb"].clone());
        stat("liveAgents", resources["sessions"]["live"].clone());
        stat("workingAgents", resources["sessions"]["working"].clone());
        stat("queued", queue["queued"].clone());
        row["stats"] = Value::Object(stats);
    }
    row
}

fn tenth(value: &Value) -> Value {
    value
        .as_f64()
        .map_or(Value::Null, |v| json!((v * 10.0).round() / 10.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_say_what_to_pass_to_spawn_agent_and_leave_unknowns_out() {
        let targets = json!({"best": "gpu-box", "targets": [
            {"host": "local", "local": true, "connected": true, "eligible": false,
             "reasons": ["cwd /work/app is not an existing directory on this host"],
             "resolvedCwd": null, "suggestions": [], "cwds": [], "providers": [],
             "resources": {"cpu": {"cores": 8, "usagePct": 91.26, "pressureAvg10": null}, "memory": {"availableMb": 900}}},
            {"host": "gpu-box", "local": false, "connected": true, "eligible": true,
             "reasons": ["accepting work"], "resolvedCwd": "/srv/app", "suggestions": [],
             "cwds": [{"path": "/srv/app"}, "/srv/old-hub"],
             "providers": [{"provider": "claude", "found": true, "authenticated": true},
                           {"provider": "codex", "found": true, "authenticated": false}],
             "resources": {"sessions": {"live": 12, "working": 3}, "queue": {"queued": 0, "gate": {"open": false}}}},
            {"host": "laptop", "local": false, "connected": false, "eligible": false,
             "reasons": ["not connected"], "resolvedCwd": null,
             "suggestions": [{"path": "/Users/dj/app", "why": "name"}],
             "cwds": [], "providers": [], "resources": null},
        ]});
        let asked = answer(&targets, true);
        assert_eq!(asked["suggested"], "gpu-box");
        let rows = asked["hosts"].as_array().unwrap();
        assert!(rows[0].get("hub").is_none(), "local work takes no hub");
        assert_eq!(rows[0]["stats"]["cpuPct"], 91.3);
        assert!(rows[0]["stats"].get("cpuPressure").is_none());
        assert_eq!(rows[1]["hub"], "gpu-box");
        assert_eq!(rows[1]["cwd"], "/srv/app");
        assert_eq!(rows[1]["providers"], json!(["claude"]));
        assert_eq!(rows[1]["stats"]["liveAgents"], 12);
        assert_eq!(rows[2]["possibleCwds"][0]["path"], "/Users/dj/app");
        assert!(rows[2].get("stats").is_none());
        assert_eq!(rows[1]["busy"], true, "over its limits, still able to");
        assert!(rows[2].get("busy").is_none(), "nothing is known offline");

        let open = answer(&targets, false);
        assert_eq!(
            open["hosts"][1]["folders"],
            json!(["/srv/app", "/srv/old-hub"])
        );
        assert!(open["hosts"][1].get("cwd").is_none());
    }
}
