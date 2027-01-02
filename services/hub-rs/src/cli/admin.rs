use super::{
    CommandLine, FleetCommand, JobsCommand, print_json,
    target::{self, Kind, Target},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::Path,
    time::Duration,
};
use workspacer_kernel::methods;
/// Where an engine's API is unless `serve` was told otherwise.
pub(super) const DEFAULT_API_PORT: u16 = 7891;

async fn call(args: &CommandLine, method: &str, params: Value) -> Result<Value> {
    ask(&target::require(args).await?, method, params).await
}
pub(super) async fn ask(target: &Target, method: &str, params: Value) -> Result<Value> {
    let client = target.connect().await?;
    let result = client
        .call_with_timeout(method, params, Duration::from_secs(20))
        .await;
    client.close();
    result
}
pub(super) async fn status(
    args: &CommandLine,
    api_port: Option<u16>,
    out: &mut dyn Write,
) -> Result<i32> {
    async fn probe(base: String, token: String, daemon: bool) -> Value {
        let loopback = target::loopback(&base);
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3));
        if loopback {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(client) => client,
            Err(_) => return json!({"ok":false,"detail":"not running (probe unavailable)"}),
        };
        let response = match client
            .get(format!("{base}/health"))
            .bearer_auth(token)
            .send()
            .await
        {
            Ok(response) if response.status() == reqwest::StatusCode::OK => response,
            Ok(response) => {
                return json!({"ok":false,"detail":format!("not running (HTTP {})",response.status())});
            }
            Err(_) => return json!({"ok":false,"detail":"not running (unreachable)"}),
        };
        if daemon {
            let sessions = client.get(format!("{base}/sessions")).send().await;
            return match sessions {
                Ok(response) if response.status() == reqwest::StatusCode::OK => {
                    match response.json::<Value>().await {
                        Ok(Value::Array(rows)) => {
                            json!({"ok":true,"detail":format!("healthy, {} session(s)",rows.len())})
                        }
                        _ => json!({"ok":true,"detail":"healthy"}),
                    }
                }
                _ => json!({"ok":true,"detail":"healthy (sessions unreadable)"}),
            };
        }
        match response.json::<Value>().await {
            Ok(health) if health["status"] == "ok" => match health["methods"].as_u64() {
                Some(methods) => {
                    json!({"ok":true,"detail":format!("healthy, {methods} capability method(s)")})
                }
                None => {
                    json!({"ok":true,"detail":"healthy (token not accepted — method count hidden)"})
                }
            },
            _ => json!({"ok":false,"detail":"unexpected /health answer"}),
        }
    }
    // Status must still describe an unauthenticated hub; unlike mutating admin
    // commands it does not require a stored pairing credential to probe health.
    let target = target::whereabouts(args).await?;
    let base = target::web(&target.url).unwrap_or_else(|| target.url.clone());
    let hub = probe(base.clone(), target.token.clone(), false).await;
    let info = if hub["ok"] == true {
        tokio::time::timeout(
            Duration::from_secs(5),
            ask(&target, "brain.info", json!({})),
        )
        .await
        .map_err(|_| "probe failed (timed out)".to_owned())
        .and_then(|info| info.map_err(|error| format!("probe failed ({error})")))
    } else {
        Err("not checked (hub is down)".into())
    };
    // The engine of this hub, which only its own machine can reach.
    let engine = match (api_port, &info) {
        (Some(port), _) => Some(args.authority(port)),
        (None, Ok(info)) if target.local() && info["engineApi"].is_u64() => {
            Some(format!("127.0.0.1:{}", info["engineApi"]))
        }
        (None, _) if args.hub.is_some() || matches!(target.kind, Kind::Desktop | Kind::Service) => {
            None
        }
        (None, _) => Some(args.authority(DEFAULT_API_PORT)),
    }
    .map(|address| format!("http://{address}"));
    let daemon = match &engine {
        Some(engine) => probe(engine.clone(), String::new(), true).await,
        None if target.local() => {
            json!({"ok":null,"detail":"not checked (the hub does not say where its engine is; pass --claudemon-api-port)"})
        }
        None => {
            json!({"ok":null,"detail":"not checked (only the hub's own machine can reach it)"})
        }
    };
    let brain = match info {
        Ok(_) => json!({"ok":true,"detail":"registered (brain.info answered)"}),
        Err(detail) => json!({"ok":false,"detail":detail}),
    };
    let success = daemon["ok"] != false && hub["ok"] == true;
    let report = json!({"claudemon":daemon,"hub":hub,"brain":brain});
    if args.json {
        print_json(out, &report)?
    } else {
        for (name, endpoint) in [("claudemon", engine), ("hub", Some(base)), ("brain", None)] {
            writeln!(
                out,
                "  {name:<10} {:<5} {}{}",
                match report[name]["ok"].as_bool() {
                    Some(true) => "up",
                    Some(false) => "down",
                    None => "-",
                },
                report[name]["detail"].as_str().unwrap_or(""),
                endpoint
                    .map(|address| format!(" — {address}"))
                    .unwrap_or_default()
            )?;
        }
    }
    Ok(if success { 0 } else { 1 })
}
/// Exits 1 when some could not be read.
pub(super) async fn import_chats(
    args: &CommandLine,
    only_status: bool,
    out: &mut dyn Write,
) -> Result<i32> {
    let mut status = if only_status {
        call(args, methods::SESSIONS_CHAT_IMPORT, json!({})).await?
    } else {
        call(args, methods::SESSIONS_IMPORT_CHATS, json!({})).await?
    };
    while !only_status && status["running"] == true {
        tokio::time::sleep(Duration::from_secs(1)).await;
        status = call(args, methods::SESSIONS_CHAT_IMPORT, json!({})).await?;
    }
    let failed = status["failed"].as_array().cloned().unwrap_or_default();
    if args.json {
        print_json(out, &status)?;
    } else {
        let summary = status["summary"].as_str().unwrap_or("");
        let none = "No earlier session has a transcript to read.";
        writeln!(out, "{}", if summary.is_empty() { none } else { summary })?;
        for session in &failed {
            let text = |key: &str| session[key].as_str().unwrap_or("").to_owned();
            writeln!(
                out,
                "  {} {}: {}",
                text("session_id"),
                text("title"),
                text("why")
            )?;
        }
    }
    Ok(if failed.is_empty() { 0 } else { 1 })
}
async fn find_job(args: &CommandLine, prefix: &str) -> Result<Value> {
    let result = call(args, "jobs.list", json!({})).await?;
    let jobs = result["jobs"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid jobs list"))?;
    let matches: Vec<_> = jobs
        .iter()
        .filter(|job| job["id"].as_str().is_some_and(|id| id.starts_with(prefix)))
        .collect();
    if prefix.is_empty() || matches.len() != 1 {
        bail!("job id must match exactly one job")
    };
    let mut job = matches[0].clone();
    for field in [
        "nextRunAt",
        "running",
        "run",
        "lastRun",
        "problems",
        "access",
    ] {
        job.as_object_mut().unwrap().remove(field);
    }
    Ok(job)
}
pub(super) async fn jobs(
    args: &CommandLine,
    command: &JobsCommand,
    out: &mut dyn Write,
) -> Result<i32> {
    let result = match command {
        JobsCommand::List => call(args, "jobs.list", json!({})).await?,
        JobsCommand::Add { file } => {
            let mut bytes = vec![];
            if file == Path::new("-") {
                std::io::stdin().take(64 << 20).read_to_end(&mut bytes)?;
            } else {
                bytes = std::fs::read(file)?;
            }
            let job: Value = serde_json::from_slice(&bytes)?;
            call(args, "jobs.upsert", job).await?
        }
        JobsCommand::Show { id } => find_job(args, id).await?,
        JobsCommand::History { id } => {
            let job = find_job(args, id).await?;
            call(args, "jobs.history", json!({"id":job["id"]})).await?
        }
        JobsCommand::Run { id } => {
            let job = find_job(args, id).await?;
            let result = call(args, "jobs.run", json!({"id":job["id"]})).await?;
            if result["started"] != true {
                print_json(out, &result)?;
                return Ok(1);
            }
            result
        }
        JobsCommand::Remove { id } => {
            let job = find_job(args, id).await?;
            call(args, "jobs.remove", json!({"id":job["id"]})).await?
        }
        JobsCommand::Approve { id, disabled } => {
            let mut job = find_job(args, id).await?;
            if job["proposedBy"].as_str().is_none_or(str::is_empty) {
                job
            } else {
                job["proposedBy"] = "".into();
                job["enabled"] = (!disabled).into();
                call(args, "jobs.upsert", job).await?
            }
        }
        JobsCommand::Enable { id } | JobsCommand::Disable { id } => {
            let mut job = find_job(args, id).await?;
            let enabled = matches!(command, JobsCommand::Enable { .. });
            if enabled && job["proposedBy"].as_str().is_some_and(|p| !p.is_empty()) {
                bail!("job is an unapproved proposal; use jobs approve")
            };
            job["enabled"] = enabled.into();
            call(args, "jobs.upsert", job).await?
        }
    };
    print_json(out, &result)?;
    Ok(0)
}
pub(super) async fn fleet(
    args: &CommandLine,
    command: &FleetCommand,
    out: &mut dyn Write,
) -> Result<i32> {
    let (method, quiet) = match command {
        FleetCommand::Quiescence { quiet } => ("fleet.quiescence", *quiet),
        FleetCommand::Idle { quiet } => ("machine.power", *quiet),
    };
    let raw = call(args, method, json!({})).await?;
    let answer = if method == "machine.power" {
        if raw["idleMode"]
            .as_str()
            .is_none_or(|mode| mode.is_empty() || mode == "off")
        {
            bail!("machine idle detector is disabled or unavailable")
        }
        &raw["idle"]
    } else {
        &raw
    };
    let quiescent = answer["quiescent"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("invalid quiescence response"))?;
    if !quiet {
        if args.json {
            print_json(out, &raw)?
        } else {
            writeln!(out, "{}", if quiescent { "at rest" } else { "not at rest" })?;
            if let Some(blockers) = answer["blockers"].as_array() {
                for blocker in blockers {
                    writeln!(out, "{}", blocker)?;
                }
            }
        }
    }
    Ok(if quiescent { 0 } else { 1 })
}
