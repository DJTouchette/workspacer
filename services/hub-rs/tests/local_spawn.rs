#![cfg(unix)]
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};
/// Whether the stream fixture received the live effort switch as the CLI's
/// structural `apply_flag_settings` control — never as a `/effort` chat line.
fn effort_switched(root: &Path, id: &str, level: &str) -> bool {
    let rows = rows(root, id);
    assert!(
        !rows
            .iter()
            .any(|row| row["message"] == format!("/effort {level}")),
        "a stream effort switch must not be sent as a chat message"
    );
    rows.iter().any(|row| {
        row["control"]["subtype"] == "apply_flag_settings"
            && row["control"]["settings"]["effortLevel"] == level
    })
}
fn rows(root: &Path, id: &str) -> Vec<Value> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
async fn until(phase: &str, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("local launch fixture timed out: {phase}"));
}
#[test]
fn owned_rpc_spawn_uses_scoped_mcp_and_routes_real_finish_wake_without_models() {
    if let Some(root) = std::env::var_os("WKS_LOCAL_SPAWN_FIXTURE") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(PathBuf::from(root)));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("bin")).unwrap();
    std::fs::create_dir(root.path().join("home")).unwrap();
    let python = Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .scrub_host_authority()
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap();
    let script = format!(
        "#!{}\n{}",
        python.trim(),
        include_str!("fixtures/fake_claude_stream.py")
    );
    let binary = root.path().join("bin/claude");
    std::fs::write(&binary, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let codex = root.path().join("bin/codex");
    std::fs::write(
        &codex,
        format!(
            "#!{}\n{}",
            python.trim(),
            include_str!("fixtures/fake_codex_subagent.py")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.process_group(0);
    let mut child = command
        .args([
            "--exact",
            &exact_name!(
                "owned_rpc_spawn_uses_scoped_mcp_and_routes_real_finish_wake_without_models"
            ),
            "--nocapture",
        ])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.path().join("bin").display()),
        )
        .env("HOME", root.path().join("home"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg"))
        .env("WKS_LOCAL_SPAWN_FIXTURE", root.path())
        .env("HUB_TOKEN", "fixture-owner")
        .env("WKS_MCP_TOKEN", "fixture-owner")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "isolated local-spawn fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
async fn run(root: PathBuf) {
    let home = root.join("home");
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let config_dir = root.join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let profile = root.join("profile");
    std::fs::create_dir(&profile).unwrap();
    Config::open(config_dir.join("config.yaml")).save(json!({"agents":{"binaries":{"claude":root.join("bin/claude"),"codex":root.join("bin/codex")}},"claude":{"transport":"stream","defaultModel":"sonnet"}}),true).unwrap();
    std::fs::write(
        config_dir.join("claude-profiles.json"),
        serde_json::to_vec(
            &json!({"profiles":[{"id":"isolated","name":"Isolated","configDir":profile}]}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut options = Options::default();
    options.token = "fixture-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(config_dir.join("tokens.json"));
    options.config_dir = Some(config_dir.clone());
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(home);
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    until("backend-launch-ready", async || {
        backend
            .handle()
            .health()
            .await
            .is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap();
    let mut events = client.events();
    client
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    let parent=client.call("launch.spawn",json!({"cwd":project,"provider":"claude","transport":"stream","profileId":"isolated","message":"parent-ready-fixture","label":"Fixture parent"})).await.unwrap();
    assert_eq!(parent["messageQueued"], true);
    let parent_id = parent["sessionId"].as_str().unwrap().to_owned();
    until("parent-scoped-mcp-call", async || {
        rows(&root, &parent_id)
            .iter()
            .any(|row| row["scopedMcpCall"] == true)
    })
    .await;
    // The engine says `idle` from the launch on, but takes a message only once
    // its driver runs: the CLI's first line, which names its model, is read then.
    until("parent-initial-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|row| {
                row["ambientState"] == "idle" && row["statusLine"]["modelDisplay"].is_string()
            })
    })
    .await;
    client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":parent_id,"text":"ask-numeric-fixture"}),
        )
        .await
        .unwrap();
    // The fixture's init names CLI 2.1.299, so every frame carries a uuid and
    // a default send is an explicit `priority: "next"` steer.
    until("parent-steer-frame", async || {
        rows(&root, &parent_id).iter().any(|row| {
            row["message"] == "ask-numeric-fixture"
                && row["uuid"].is_string()
                && row["priority"] == "next"
                && row["origin"].is_null()
        })
    })
    .await;
    until("parent-numeric-question", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|row| row["mode"] == "question")
    })
    .await;
    client.call("sessions.answer",json!({"sessionId":parent_id,"answers":["2","3","2"],"answerKinds":["text","text","option"]})).await.unwrap();
    until("numeric-answer-receipt", async || {
        rows(&root, &parent_id).iter().any(|row| {
            row["numericAnswers"]
                == json!({"Literal first":"2","Literal second":"3","Option control":"Blue"})
        })
    })
    .await;
    until("parent-after-question-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|row| row["ambientState"] == "idle")
    })
    .await;
    let launch = rows(&root, &parent_id)
        .into_iter()
        .find(|row| row["launchInstructions"].is_string())
        .unwrap();
    // The ordinary plugin rides `--plugin-dir` from the content-addressed bundle
    // in the backend's home; the instruction line names the same files, and
    // nothing is written into the project.
    let plugin = root
        .join("home/.workspacer/agent-skills")
        .join(workspacer_hub::services::launch::launch_instructions::skill_version())
        .join("workspacer");
    assert_eq!(launch["pluginDir"], json!(plugin));
    let pointer = launch["launchInstructions"].as_str().unwrap();
    assert!(pointer.contains(&serde_json::to_string(&plugin.join("skills")).unwrap()));
    assert_eq!(
        std::fs::read_to_string(plugin.join("skills/spawn-agent/SKILL.md")).unwrap(),
        include_str!("../assets/skills/spawn-agent/SKILL.md")
    );
    assert!(!project.join(".workspacer").exists());
    client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":parent_id,"text":"spawn-ordinary-child-fixture"}),
        )
        .await
        .unwrap();
    until("parent-authenticated-child-spawn", async || {
        rows(&root, &parent_id)
            .iter()
            .any(|row| row["spawnedChild"].is_object())
    })
    .await;
    let child = rows(&root, &parent_id)
        .into_iter()
        .find_map(|row| row.get("spawnedChild").cloned())
        .unwrap();
    assert_eq!(child["messageQueued"], true);
    assert_eq!(child["taskTracking"], false);
    let child_id = child["sessionId"].as_str().unwrap().to_owned();
    until("parent-spawn-tool-transcript", async || {
        client
            .call("sessions.conversation", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|conversation| {
                let text = conversation.to_string();
                text.contains("mcp__workspacer__spawn_agent")
                    && text.contains("ordinary-child-spawn")
                    && text.contains(&child_id)
            })
    })
    .await;
    until("parent-chat-names-the-child", async || {
        client
            .call("sessions.conversation", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|chat| {
                chat["items"].as_array().unwrap().iter().any(|item| {
                    item["kind"] == "agent"
                        && item["id"] == child_id
                        && item["label"] == "Fixture child"
                        && item["provider"] == "claude"
                        && item["by"] == json!({"who":"agent"})
                })
            })
    })
    .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.data.as_ref().is_some_and(|row| {
                row["sessionId"] == child_id && row["ambientState"] == "streaming"
            }) {
                break;
            }
        }
    })
    .await
    .unwrap();
    let snapshot = client
        .call("sessions.snapshot", json!({"sessionId":child_id}))
        .await
        .unwrap();
    assert_eq!(snapshot["label"], "Fixture child");
    assert_eq!(snapshot["parentSessionId"], parent_id);
    assert!(
        client
            .call("sessions.close", json!({"sessionId":child_id}))
            .await
            .is_err()
    );
    std::fs::write(root.join(format!("release-{child_id}")), "go").unwrap();
    until("child-progress-receipt", async || {
        rows(&root, &child_id)
            .iter()
            .any(|row| row["progressMcpCall"] == true)
    })
    .await;
    until("parent-finish-wake-receipt", async || {
        rows(&root, &parent_id)
            .iter()
            .filter_map(|row| row["message"].as_str())
            .any(|message| {
                message.contains(&child_id) && message.contains("child-finished-fixture")
            })
    })
    .await;
    let parent_rows = rows(&root, &parent_id);
    assert!(
        parent_rows
            .iter()
            .filter_map(|row| row["message"].as_str())
            .any(|message| message.contains("fixture milestone"))
    );
    for id in [&parent_id, &child_id] {
        assert!(
            rows(&root, id)
                .iter()
                .any(|row| row["hostCredentialsAbsent"] == true)
        );
    }
    if let Ok(bytes) = std::fs::read(config_dir.join("dispatch-history.json")) {
        let history: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(history["requests"].as_array().is_none_or(Vec::is_empty));
    }
    let successor=client.call("launch.spawn",json!({"cwd":project,"provider":"claude","transport":"stream","profileId":"isolated","message":"parent-ready-fixture","manager":true,"label":"Successor"})).await.unwrap();
    let successor_id = successor["sessionId"].as_str().unwrap().to_owned();
    until("successor-initial-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":successor_id}))
            .await
            .is_ok_and(|r| r["ambientState"] == "idle")
    })
    .await;
    // Priority frames are only written once the driver has read the CLI's
    // `system/init` (an unknown CLI gets plain frames). The fixture emits init
    // after its MCP round trips, so "idle" alone can precede it on a slow
    // runner; its reply to the first message comes after init on stdout.
    until("successor-first-reply", async || {
        client
            .call(
                "sessions.conversation",
                json!({"sessionId":successor_id,"limit":50}),
            )
            .await
            .is_ok_and(|r| r.to_string().contains("parent-fixture-received"))
    })
    .await;
    // `delivery` reaches the stream driver through the hub's tracked send:
    // a person's `now` claims the human origin, an agent's does not.
    for (text, from) in [
        ("now-human-fixture", None),
        ("now-agent-fixture", Some(&parent_id)),
    ] {
        let mut params = json!({"sessionId":successor_id,"text":text,"delivery":"now"});
        if let Some(from) = from {
            params["fromSessionId"] = json!(from);
        }
        client.call("sessions.sendMessage", params).await.unwrap();
    }
    until("successor-now-frames", async || {
        let rows = rows(&root, &successor_id);
        let frame = |needle: &str| {
            rows.iter()
                .find(|row| row["message"].as_str().is_some_and(|m| m.contains(needle)))
                .cloned()
        };
        match (frame("now-human-fixture"), frame("now-agent-fixture")) {
            (Some(human), Some(agent)) => {
                assert_eq!(human["priority"], "now");
                assert_eq!(human["origin"], json!({"kind":"human"}));
                assert_eq!(agent["priority"], "now");
                assert!(agent["origin"].is_null(), "{agent}");
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(
        client
            .call(
                "sessions.sendMessage",
                json!({"sessionId":successor_id,"text":"x","delivery":"later"}),
            )
            .await
            .is_err(),
        "an unknown delivery is refused"
    );
    let mode = client
        .call(
            "sessions.setPermissionMode",
            json!({"sessionId":successor_id,"mode":"plan"}),
        )
        .await
        .unwrap();
    assert_eq!(mode, json!({"ok":true,"mode":"plan"}));
    let changed = client
        .call(
            "sessions.setModel",
            json!({"sessionId":successor_id,"model":"opus[1m]"}),
        )
        .await
        .unwrap();
    assert_eq!(changed["ok"], true, "{changed}");
    assert_eq!(changed["requestedSelection"]["model"], "opus");
    assert_eq!(changed["requestedSelection"]["contextWindow"], 1_000_000);
    let effort = client
        .call(
            "sessions.setEffort",
            json!({"sessionId":successor_id,"effort":"high"}),
        )
        .await
        .unwrap();
    assert_eq!(effort, json!({"ok":true,"effort":"high"}));
    until("successor-effort-high-receipt", async || {
        effort_switched(&root, &successor_id, "high")
    })
    .await;
    let controlled = client
        .call("sessions.snapshot", json!({"sessionId":successor_id}))
        .await
        .unwrap();
    assert_eq!(controlled["settings"]["effort"], "high");
    assert_eq!(controlled["livePermissionMode"], "plan");
    // A successful daemon change must not turn into a retryable RPC failure
    // just because the subsequent local journal cannot be replaced.
    let journal = root.join("data/agent-launches.json");
    let saved = root.join("data/agent-launches.saved");
    std::fs::rename(&journal, &saved).unwrap();
    std::fs::create_dir(&journal).unwrap();
    let accepted = client
        .call(
            "sessions.setEffort",
            json!({"sessionId":successor_id,"effort":"low"}),
        )
        .await
        .unwrap();
    std::fs::remove_dir(&journal).unwrap();
    std::fs::rename(&saved, &journal).unwrap();
    assert_eq!(accepted["ok"], true);
    assert_eq!(accepted["effort"], "low");
    assert!(accepted["warning"].as_str().is_some());
    until(
        "successor-effort-low-after-bookkeeping-failure",
        async || effort_switched(&root, &successor_id, "low"),
    )
    .await;
    assert_eq!(
        client
            .call(
                "sessions.setEffort",
                json!({"sessionId":successor_id,"effort":"high"})
            )
            .await
            .unwrap()["ok"],
        true
    );
    let history = client.call("sessions.recent", json!({})).await.unwrap();
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["sessionId"] == successor_id)
    );
    let handoff = client
        .call("launch.handoffBrief", json!({"sessionId":successor_id}))
        .await
        .unwrap();
    assert_eq!(handoff["ok"], true, "{handoff}");
    assert!(std::path::Path::new(handoff["path"].as_str().unwrap()).is_file());

    until("parent-before-close-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":parent_id}))
            .await
            .is_ok_and(|r| r["ambientState"] == "idle")
    })
    .await;
    client
        .call("sessions.close", json!({"sessionId":parent_id}))
        .await
        .unwrap();
    let orphans = client.call("sessions.orphans", json!({})).await.unwrap();
    assert!(
        orphans["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["sessionId"] == parent_id && r["confirmedManager"] == false)
    );
    let adopted = client
        .call(
            "sessions.reparent",
            json!({"fromSessionId":parent_id,"toSessionId":successor_id}),
        )
        .await
        .unwrap();
    assert!(
        adopted["moved"]
            .as_array()
            .unwrap()
            .contains(&json!(child_id))
    );
    assert_eq!(
        client
            .call("sessions.snapshot", json!({"sessionId":child_id}))
            .await
            .unwrap()["parentSessionId"],
        successor_id
    );
    until("reparented-child-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":child_id}))
            .await
            .is_ok_and(|r| r["ambientState"] == "idle")
    })
    .await;
    // Driver-fed claudemon sessions discard their in-memory conversation on
    // teardown. Clone the observed original while it is available; a missing
    // original must remain an explicit refusal, never an invented dispatch.
    let manager_token = workspacer_hub::auth::load(&config_dir.join("tokens.json"))
        .unwrap()
        .iter()
        .find(|token| token.label == format!("session:{successor_id}"))
        .unwrap()
        .token
        .clone();
    let mcp_address = match *backend.handle().status().borrow() {
        workspacer_hub::Status::Ready {
            mcp_address: Some(address),
            ..
        } => address,
        _ => panic!("owned MCP unavailable"),
    };
    let http = reqwest::Client::new();
    let tool = async |name: &str, arguments: Value| {
        let envelope:Value=http.post(format!("http://{mcp_address}/mcp")).bearer_auth(&manager_token).header("accept","application/json, text/event-stream").header("MCP-Protocol-Version","2025-03-26").json(&json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":name,"arguments":arguments}})).send().await.unwrap().json().await.unwrap();
        assert!(envelope.get("error").is_none(), "{name}: {envelope}");
        assert_ne!(envelope["result"]["isError"], true, "{name}: {envelope}");
        serde_json::from_str::<Value>(envelope["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let changed = tool(
        "get_conversation",
        json!({"sessionId":child_id,"changedFiles":true,"limit":3}),
    )
    .await;
    assert!(
        changed["files"].is_array() && changed["commands"].is_object(),
        "{changed}"
    );
    let context = tool("manager_context", json!({"tasks":[]})).await;
    assert_eq!(context["inbox"]["ok"], true, "{context}");
    assert_eq!(context["tasks"], json!([]));
    let redispatch = tool(
        "respawn_with",
        json!({"sessionId":child_id,"amendment":"Keep this correction exactly.","trackTask":false}),
    )
    .await;
    let retry_id = redispatch["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(retry_id, child_id);
    assert_eq!(redispatch["clonedFrom"], child_id);
    assert_eq!(redispatch["taskTracking"], false);
    std::fs::write(root.join(format!("release-{retry_id}")), "go").unwrap();
    until("retry-progress-receipt", async || {
        rows(&root, &retry_id)
            .iter()
            .any(|row| row["progressMcpCall"] == true)
    })
    .await;
    let retry_snapshot = client
        .call("sessions.snapshot", json!({"sessionId":retry_id}))
        .await
        .unwrap();
    assert_eq!(retry_snapshot["parentSessionId"], successor_id);
    let received = rows(&root, &retry_id);
    assert!(
        received
            .iter()
            .filter_map(|row| row["message"].as_str())
            .any(|message| message.contains("finish-child-fixture")
                && message.contains("CORRECTION FROM YOUR DISPATCHER")
                && message.contains("Keep this correction exactly."))
    );
    let closed = client
        .call("sessions.close", json!({"sessionId":child_id}))
        .await
        .unwrap();
    assert_eq!(closed["removed"], true);
    let retained = client
        .call("sessions.snapshot", json!({"sessionId":child_id}))
        .await
        .unwrap();
    assert_eq!(retained["label"], "Fixture child");
    assert_eq!(retained["parentSessionId"], successor_id);
    let tokens = workspacer_hub::auth::load(&config_dir.join("tokens.json")).unwrap();
    assert!(
        !tokens
            .iter()
            .any(|t| t.label == format!("session:{child_id}"))
    );
    assert!(
        tokens
            .iter()
            .any(|t| t.label == format!("session:{successor_id}"))
    );
    for _ in 0..3 {
        assert!(
            client
                .call("sessions.snapshots", json!({}))
                .await
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["sessionId"] != child_id)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A client may name the session it is about to launch, so it can show
    // the thread before this call answers: only a fresh id of the form the
    // hub mints, and never one that names a session it already has.
    let proposed = "3f2b6c1e-8a4d-4c7b-9e21-5d0a7b6c4f13";
    let codex_launch = |extra: Value| {
        let mut params = json!({"cwd":project,"provider":"codex","transport":"stream","model":"gpt-5.6-luna","message":"fixture subagent parent","trackTask":false});
        for (key, value) in extra.as_object().unwrap() {
            params[key] = value.clone();
        }
        client.call("launch.spawn", params)
    };
    for (refused, why) in [
        (
            json!({"sessionId": proposed.to_uppercase()}),
            "version 4 UUID",
        ),
        (
            json!({"sessionId": "3f2b6c1e-8a4d-1c7b-9e21-5d0a7b6c4f13"}),
            "version 4 UUID",
        ),
        (json!({"sessionId": "../escape"}), "version 4 UUID"),
        (json!({"sessionId": 7}), "must be a string"),
        (json!({"sessionId": parent_id}), "already in use"),
        (
            json!({"sessionId": proposed, "resumeSessionId": parent_id}),
            "a resume keeps",
        ),
    ] {
        let error = codex_launch(refused.clone()).await.unwrap_err().to_string();
        assert!(error.contains(why), "{refused}: {error}");
    }
    let codex = codex_launch(json!({"sessionId": proposed, "continuesFrom": successor_id}))
        .await
        .unwrap();
    let codex_id = codex["sessionId"].as_str().unwrap();
    assert_eq!(codex_id, proposed);
    let error = codex_launch(json!({"sessionId": proposed}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("already in use"), "{error}");
    // Two launches proposing one id at once: one of them owns it from
    // admission, and the other is refused there, before it has done anything
    // (a late "already live" from the lifecycle would mean it had).
    let twin = "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f";
    let (one, two) = tokio::join!(
        codex_launch(json!({"sessionId": twin})),
        codex_launch(json!({"sessionId": twin}))
    );
    let (won, lost) = match (one, two) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => (won, lost.to_string()),
        (one, two) => panic!("exactly one launch owns a proposed id: {one:?} {two:?}"),
    };
    assert_eq!(won["sessionId"], twin);
    assert!(lost.contains("already in use"), "{lost}");
    // Refused, with nothing done, until the launch has reached the session list
    // and again while its first turn runs.
    until("codex-twin-closed", async || {
        client
            .call("sessions.close", json!({"sessionId": twin}))
            .await
            .is_ok_and(|closed| closed["removed"] == true)
    })
    .await;
    until("codex-parent-idle", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":codex_id}))
            .await
            .is_ok_and(|row| {
                assert!(
                    row["status"] != "ended" && row["mode"] != "stopped",
                    "Codex fixture ended before readiness"
                );
                row["ambientState"] == "idle"
            })
    })
    .await;
    until("codex-skill-first-turn", async || {
        std::fs::read_to_string(root.join("codex-turns.jsonl"))
            .is_ok_and(|turns| turns.contains("fixture subagent parent"))
    })
    .await;
    // This Codex session continues the Claude one: handing it on again carries
    // the Claude part too, in the brief and in the transcript it names.
    let switched = client
        .call("launch.handoffBrief", json!({"sessionId":codex_id}))
        .await
        .unwrap();
    assert_eq!(switched["ok"], true, "{switched}");
    let brief_path = switched["path"].as_str().unwrap();
    let transcript_path = brief_path.replace(".md", "-transcript.md");
    let brief = std::fs::read_to_string(brief_path).unwrap();
    assert!(brief.contains(&transcript_path), "{brief}");
    let transcript = std::fs::read_to_string(&transcript_path).unwrap();
    for text in [&brief, &transcript] {
        assert!(
            text.contains(&format!("`{successor_id}` (claude)")),
            "{text}"
        );
        assert!(text.contains("fixture subagent parent"), "{text}");
    }
    let claude_part = transcript.split("(codex)").next().unwrap();
    assert!(claude_part.contains("**User:**"), "{transcript}");
    let codex_turns = std::fs::read_to_string(root.join("codex-turns.jsonl")).unwrap();
    // The ordinary skills reach Codex's own app-server before any thread exists,
    // and the first turn's instructions name them (and their directory).
    let skills = root
        .join("home/.workspacer/agent-skills")
        .join(workspacer_hub::services::launch::launch_instructions::skill_version())
        .join("workspacer/skills");
    let roots: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("codex-skill-roots.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(roots["id"], "workspacer-skill-roots");
    assert_eq!(roots["params"]["extraRoots"], json!([skills]));
    assert!(codex_turns.contains("spawn-agent (before spawning child agents)"));
    assert!(codex_turns.contains("fixture subagent parent"));
    let day = root.join("home/.codex/sessions/2026/09/30");
    std::fs::create_dir_all(&day).unwrap();
    for id in ["fixture-codex-child", "hidden-codex-child"] {
        let messages = [
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"inspect fixture"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"child fixture result"}]}}),
        ];
        std::fs::write(
            day.join(format!("rollout-2026-09-30-{id}.jsonl")),
            messages
                .into_iter()
                .map(|row| row.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
    }
    assert!(
        client
            .call(
                "sessions.subagentConversation",
                json!({"sessionId":codex_id,"agentId":"fixture-codex-child"})
            )
            .await
            .is_err(),
        "rollout must not be readable before parent exposure"
    );
    std::fs::write(root.join("expose-codex-child"), "go").unwrap();
    until("codex-child-exposed", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":codex_id}))
            .await
            .is_ok_and(|row| {
                row["subagents"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["id"] == "fixture-codex-child"))
            })
    })
    .await;
    let conversation = client
        .call(
            "sessions.subagentConversation",
            json!({"sessionId":codex_id,"agentId":"fixture-codex-child"}),
        )
        .await
        .unwrap();
    assert_eq!(conversation["session_id"], codex_id);
    assert_eq!(conversation["agent_id"], "fixture-codex-child");
    assert_eq!(conversation["seq"], 2);
    assert_eq!(conversation["items"][0]["text"], "inspect fixture");
    assert_eq!(conversation["items"][1]["text"], "child fixture result");
    // A caller that holds the first item is sent only the second.
    let rest = client
        .call(
            "sessions.subagentConversation",
            json!({"sessionId":codex_id,"agentId":"fixture-codex-child","sinceSeq":1}),
        )
        .await
        .unwrap();
    assert_eq!((&rest["seq"], &rest["since"]), (&json!(2), &json!(1)));
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert_eq!(rest["items"][0]["text"], "child fixture result");
    // Or only the kinds it asks for.
    let said = client
        .call(
            "sessions.subagentConversation",
            json!({"sessionId":codex_id,"agentId":"fixture-codex-child","kinds":["user_message"]}),
        )
        .await
        .unwrap();
    assert_eq!(said["kinds"], json!(["user_message"]), "{said}");
    assert_eq!(said["items"], json!([conversation["items"][0]]), "{said}");
    for params in [
        json!({"sessionId":codex_id,"agentId":"hidden-codex-child"}),
        json!({"sessionId":codex_id}),
        json!({"sessionId":codex_id,"agentId":"../escape"}),
    ] {
        assert!(
            client
                .call("sessions.subagentConversation", params)
                .await
                .is_err()
        );
    }
    // A paused session takes a model pick: kept for its next start, shown at
    // once, and what the resume (here one naming only the session, then one
    // naming the model by its identity, as the native app does) runs. The
    // window comes along: `sonnet` with a 1M window is one selection.
    let paused = client.call("launch.spawn",json!({"cwd":project,"provider":"claude","transport":"stream","model":"opus","message":"paused-switch-fixture","trackTask":false})).await.unwrap();
    let paused_id = paused["sessionId"].as_str().unwrap().to_owned();
    let settled = async |ended: bool| {
        until("paused-switch-state", async || {
            client
                .call("sessions.snapshot", json!({"sessionId":paused_id}))
                .await
                .is_ok_and(|row| {
                    if ended {
                        row["mode"] == "stopped"
                    } else {
                        row["ambientState"] == "idle"
                    }
                })
        })
        .await
    };
    let pick = |model: &str, window: Option<u64>| {
        client.call(
            "sessions.setModel",
            json!({"sessionId":paused_id,"model":model,"modelIdentity":model,"contextWindow":window}),
        )
    };
    let stop = || {
        client.call(
            "sessions.signal",
            json!({"sessionId":paused_id,"signal":"SIGTERM"}),
        )
    };
    until("paused-switch-first-turn", async || {
        rows(&root, &paused_id)
            .iter()
            .any(|row| row["message"] == "paused-switch-fixture")
    })
    .await;
    settled(false).await;
    let live = pick("sonnet", Some(1_000_000)).await.unwrap();
    assert_eq!(live["ok"], true, "{live}");
    assert_eq!(live["model"], "sonnet[1m]");
    stop().await.unwrap();
    settled(true).await;
    for (model, window, resume, argv) in [
        ("opus", Some(1_000_000), json!({}), "opus[1m]"),
        (
            "sonnet",
            Some(1_000_000),
            json!({"model":"sonnet"}),
            "sonnet[1m]",
        ),
        ("haiku", None, json!({"model":"haiku"}), "haiku"),
    ] {
        let kept = pick(model, window).await.unwrap();
        assert_eq!(kept["ok"], true, "{kept}");
        assert_eq!(kept["disposition"], "next-start", "{kept}");
        let effort = client
            .call(
                "sessions.setEffort",
                json!({"sessionId":paused_id,"effort":"low"}),
            )
            .await
            .unwrap();
        assert_eq!(effort["disposition"], "next-start", "{effort}");
        let row = client
            .call("sessions.snapshot", json!({"sessionId":paused_id}))
            .await
            .unwrap();
        assert_eq!(row["mode"], "stopped", "a pick starts nothing");
        assert_eq!(row["requestedSelection"]["model"], model);
        assert_eq!(row["requestedSelection"]["contextWindow"].as_u64(), window);
        assert_eq!(row["settings"]["effort"], "low");
        let mut params = json!({"resumeSessionId":paused_id,"provider":"claude","cwd":project,"transport":"stream","message":"after-pick-fixture","trackTask":false});
        for (key, value) in resume.as_object().unwrap() {
            params[key] = value.clone();
        }
        client.call("launch.spawn", params).await.unwrap();
        let flag = |args: &[Value], name: &str| {
            let at = args.iter().position(|a| a == name)?;
            args.get(at + 1)?.as_str().map(str::to_owned)
        };
        until("resumed-on-the-pick", async || {
            rows(&root, &paused_id).iter().any(|row| {
                row["argv"].as_array().is_some_and(|args| {
                    flag(args, "--resume").as_deref() == Some(&paused_id)
                        && flag(args, "--model").as_deref() == Some(argv)
                        && flag(args, "--effort").as_deref() == Some("low")
                })
            })
        })
        .await;
        settled(false).await;
        stop().await.unwrap();
        settled(true).await;
    }
    let mut pids = [&parent_id, &child_id, &successor_id, &retry_id, &paused_id]
        .into_iter()
        .flat_map(|id| rows(&root, id))
        .filter_map(|row| row["pid"].as_i64())
        .collect::<Vec<_>>();
    let codex_processes = std::fs::read_to_string(root.join("codex-processes.jsonl")).unwrap();
    let codex_pids: Vec<_> = codex_processes
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["pid"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert!(
        !codex_pids.is_empty(),
        "managed Codex fixture did not launch"
    );
    pids.extend(codex_pids);
    backend.shutdown().await.unwrap();
    until("all-provider-pids-reaped", async || {
        pids.iter()
            .all(|pid| unsafe { libc::kill(*pid as i32, 0) } != 0)
    })
    .await;
}
