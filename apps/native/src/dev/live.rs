//! Explicit live-provider exercise for the `native-harness` CLI. Never used by demo or tests.
use crate::kernel::methods;
use crate::{
    controller::{Action, Command, Controller, View},
    wire::bus::{Client, Config, Event},
};
use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

async fn wait_for(controller: &Controller, predicate: impl Fn(&View) -> bool) -> Result<Arc<View>> {
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let view = views.borrow_and_update().clone();
            if predicate(&view) {
                return Ok(view);
            }
            if let Some(receipt) = &view.sessions.receipt
                && let Some(error) = &receipt.error
            {
                return Err(anyhow!("Live action failed: {error}"));
            }
            views.changed().await?;
        }
    })
    .await
    .map_err(|_| anyhow!("Timed out waiting for live session state"))?
}

async fn select(controller: &Controller, id: &str) -> Result<Arc<View>> {
    wait_for(controller, |v| v.sessions.roster.iter().any(|s| s.id == id)).await?;
    controller.command(Command::Select(id.into()))?;
    wait_for(controller, |v| {
        v.selected_id() == Some(id) && !v.conversation.loading
    })
    .await
}

fn answered(view: &View, session: &str, marker: &str) -> bool {
    view.selected_id() == Some(session)
        && view
            .conversation
            .transcript
            .rows
            .iter()
            .any(|row| row.role == "Assistant" && row.text.contains(marker))
}

/// Starts exactly one disposable agent, exercises the production Controller,
/// then terminates only that session. No automatic retries of mutations.
/// `keep_open` is explicit so the native window can inspect the same session.
pub async fn run(
    mut config: Config,
    provider: String,
    cwd: PathBuf,
    keep_open: bool,
) -> Result<Value> {
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "Live-test cwd must be an existing absolute directory"
    );
    config.call_timeout = Duration::from_secs(60);
    let (bus, events) = Client::start(config.clone());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await? {
                Event::Connected => return Ok(()),
                Event::Disconnected(reason) => return Err(anyhow!(reason)),
                Event::PowerPaused => {
                    return Err(anyhow!(
                        "Server requested a reconnect pause; probe did not wake it"
                    ));
                }
                Event::Missed | Event::Data { .. } => {}
            }
        }
    })
    .await??;
    let started = Instant::now();
    let spawn = bus.call(methods::LAUNCH_SPAWN,json!({"provider":provider,"transport":"stream","cwd":cwd,
        "label":"Native client live test","skipPermissions":false,
        "message":"This is a disposable native-client integration test. Do not use tools or modify files. Reply with exactly NATIVE_TEST_READY."})).await?;
    let id = crate::wire::dto::launch::Spawned::parse(&spawn)
        .session()
        .map(|id| id.as_str().to_owned())
        .ok_or_else(|| {
            anyhow!("Spawn returned no sessionId; inspect the backend before retrying")
        })?;
    eprintln!("Disposable live session: {id}");
    let result = async {
        let controller = Controller::start(config.clone());
        let initial = select(&controller,&id).await?;
        if !answered(&initial,&id,"NATIVE_TEST_READY") {
            wait_for(&controller, |v| answered(v,&id,"NATIVE_TEST_READY")).await?;
        }
        let first_reply_ms = started.elapsed().as_millis();
        controller.command(Command::Act {session:id.as_str().into(),action:Action::Send(
            "Do not use tools. Reply with exactly NATIVE_FOLLOWUP_OK.".into())})?;
        let reply = wait_for(&controller, |v| answered(v,&id,"NATIVE_FOLLOWUP_OK") && v.sessions.receipt.as_ref().is_some_and(|r| r.error.is_none() && r.session == id)).await?;
        let transcript_rows = reply.conversation.transcript.rows.len();
        drop(controller);
        // A new client must reconstruct the server's conversation without the
        // old client's cache. Socket-drop recovery itself is covered by tests.
        let reconnected = Controller::start(config.clone());
        let restored = select(&reconnected,&id).await?;
        if !answered(&restored,&id,"NATIVE_FOLLOWUP_OK") {
            wait_for(&reconnected, |v| answered(v,&id,"NATIVE_FOLLOWUP_OK")).await?;
        }
        Ok::<_,anyhow::Error>(json!({"session_id":id,"provider":provider,"first_reply_ms":first_reply_ms,
            "elapsed_ms":started.elapsed().as_millis(),"controller_send_verified":true,
            "assistant_reply_verified":true,"fresh_client_reseed_verified":true,"transcript_rows":transcript_rows,
            "kept_open":keep_open}))
    }.await;
    if !keep_open || result.is_err() {
        let cleanup = bus
            .call(
                methods::SESSIONS_SIGNAL,
                json!({"sessionId":id,"signal":"SIGTERM"}),
            )
            .await;
        if let Err(error) = cleanup {
            return Err(anyhow!(
                "Live test result: {result:?}; cleanup failed for {id}: {error}"
            ));
        }
    }
    result
}

/// The pids of `claude --resume <id>` CLIs running now (not their shims).
/// Empty where `ps` is not available.
fn resume_pids(id: &str) -> Vec<u32> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-Ao", "pid=,args="])
        .output()
    else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("--resume") && line.contains(id) && !line.contains("wks-shim"))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    pids.sort_unstable();
    pids
}

/// Session `id`'s Claude transcript, under `CLAUDE_CONFIG_DIR` or
/// `~/.claude`.
fn transcript_file(id: &str) -> Option<PathBuf> {
    let root = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))?;
    let name = format!("{id}.jsonl");
    std::fs::read_dir(root.join("projects"))
        .ok()?
        .flatten()
        .map(|project| project.path().join(&name))
        .find(|path| path.is_file())
}

/// Resume pre-warm against a real provider: one disposable Claude session,
/// stopped and resumed twice through the production Controller, cold and
/// then pre-warmed (`Command::Prewarm` a few seconds ahead of the message),
/// timing each resume from its message to the reply. The hub must have
/// `sessions.prewarmResume` on; its log says whether the CLI was adopted
/// (`prewarm_adopted`, `first_reply prewarmed=true`).
pub async fn prewarm(config: Config, cwd: PathBuf, model: String, lead: Duration) -> Result<Value> {
    use crate::launch::{Permission, new_session::NewSession};
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "Live-test cwd must be an existing absolute directory"
    );
    let controller = Controller::start(config.clone());
    wait_for(&controller, |v| v.shell.connected).await?;
    let (bus, events) = Client::start(config.clone());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await? {
                Event::Connected => return Ok(()),
                Event::Disconnected(reason) => return Err(anyhow!(reason)),
                _ => {}
            }
        }
    })
    .await??;
    let spawn = bus
        .call(
            methods::LAUNCH_SPAWN,
            json!({"provider":"claude","transport":"stream","cwd":cwd,"model":model,
                "label":"Native pre-warm live test","skipPermissions":false,
                "message":"Disposable pre-warm test. Do not use tools. Reply with exactly READY_0."}),
        )
        .await?;
    let id = spawn["sessionId"]
        .as_str()
        .ok_or_else(|| anyhow!("spawn answered {spawn}"))?
        .to_owned();
    let request = |message: &str| NewSession {
        provider: crate::kernel::Provider::Claude,
        cwd: cwd.to_string_lossy().into_owned(),
        label: "Native pre-warm live test".into(),
        model: model.clone(),
        message: message.into(),
        permission: Permission::Ask,
        resume_session_id: Some(id.clone()),
        ..Default::default()
    };
    select(&controller, &id).await?;
    wait_for(&controller, |v| answered(v, &id, "READY_0")).await?;
    let stop = || async {
        bus.call(
            methods::SESSIONS_SIGNAL,
            json!({"sessionId":id,"signal":"SIGTERM"}),
        )
        .await?;
        wait_for(&controller, |v| {
            v.sessions
                .roster
                .iter()
                .any(|s| s.id == id.as_str() && s.stopped())
        })
        .await
    };
    let mut report = json!({"session_id": id, "model": model, "lead_ms": lead.as_millis() as u64});
    for (round, warm) in [("cold", false), ("prewarmed", true)] {
        stop().await?;
        let mut warmed = Vec::new();
        if warm {
            controller.command(Command::Prewarm(Some(request(""))))?;
            tokio::time::sleep(lead).await;
            warmed = resume_pids(&id);
        }
        let marker = format!("{}_OK", round.to_uppercase());
        let started = Instant::now();
        controller.command(Command::Create(request(&format!(
            "Do not use tools. Reply with exactly {marker}."
        ))))?;
        wait_for(&controller, |v| answered(v, &id, &marker)).await?;
        report[round] = json!({"message_to_reply_ms": started.elapsed().as_millis() as u64});
        if warm {
            // Adopted: the one CLI started ahead of the message answered
            // it, and no second one was started.
            let after = resume_pids(&id);
            report[round]["adopted"] = json!(warmed.len() == 1 && after == warmed);
            report[round]["resume_pids"] = json!({"before": warmed, "after": after});
        }
    }
    // Pre-warmed and then let go: the row, its unseen mark and its
    // transcript read exactly as before.
    stop().await?;
    let settle = || async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        controller.command(Command::Refresh)?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let view = controller.views.borrow().clone();
        let row = view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == id.as_str())
            .cloned();
        let unseen = view.sessions.unseen_since(&id);
        // The transcript file itself, byte for byte: a CLI that exits on
        // its own appends to it even with no turn taken.
        let transcript = transcript_file(&id).and_then(|path| std::fs::read(path).ok());
        Ok::<_, anyhow::Error>((row, unseen, transcript))
    };
    let before = settle().await?;
    controller.command(Command::Prewarm(Some(request(""))))?;
    tokio::time::sleep(lead).await;
    controller.command(Command::Prewarm(None))?;
    let after = settle().await?;
    report["discarded"] = json!({
        "row_unchanged": before.0 == after.0,
        "unseen_unchanged": before.1 == after.1,
        "transcript_found": before.2.is_some(),
        "transcript_file_unchanged": before.2.is_some() && before.2 == after.2,
        "still_stopped": after.0.as_ref().is_some_and(|s| s.stopped()),
    });
    Ok(report)
}
