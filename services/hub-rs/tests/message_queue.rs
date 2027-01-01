#![cfg(unix)]
//! The hub-owned outbound message queue through the real bus, the embedded
//! engine and a deterministic fake Claude stream CLI (no model calls): queued
//! entries wait for the turn to end, go one per turn, never over an open
//! question, can be sent now, pause on a failed delivery and survive a restart.
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

const TEST: &str = "queued_messages_wait_for_turn_ends_and_survive_a_restart";

#[test]
fn queued_messages_wait_for_turn_ends_and_survive_a_restart() {
    if let Some(root) = std::env::var_os("WKS_QUEUE_FIXTURE") {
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
    use std::os::unix::fs::PermissionsExt;
    let binary = root.path().join("bin/claude");
    std::fs::write(
        &binary,
        format!(
            "#!{}\n{}",
            python.trim(),
            include_str!("fixtures/fake_claude_queue_session.py")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.process_group(0);
    let mut child = command
        .args(["--exact", &exact_name!(TEST), "--nocapture"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.path().join("bin").display()),
        )
        .env("HOME", root.path().join("home"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg"))
        .env("WKS_QUEUE_FIXTURE", root.path())
        .env("HUB_TOKEN", "fixture-owner")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(180);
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
        "isolated message-queue fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn until(phase: &str, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("message-queue fixture timed out: {phase}"));
}

async fn snapshot(client: &Client, id: &str) -> Value {
    client
        .call("sessions.snapshot", json!({"sessionId":id}))
        .await
        .unwrap_or(Value::Null)
}

fn received(root: &Path, id: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        // A launch message arrives behind the hub's launch instructions.
        .filter_map(|row| {
            row["message"]
                .as_str()
                .and_then(|m| m.rsplit('\n').next())
                .map(str::to_owned)
        })
        .collect()
}

/// How the CLI received the user frame whose text ends with `text`: its
/// `(priority, origin)`.
fn delivered_as(root: &Path, id: &str, text: &str) -> (Value, Value) {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|row| row["message"].as_str().is_some_and(|m| m.ends_with(text)))
        .map(|row| (row["priority"].clone(), row["origin"].clone()))
        .unwrap_or_else(|| panic!("{text:?} was never received"))
}

fn texts(queue: &Value) -> Vec<String> {
    queue
        .as_array()
        .unwrap_or_else(|| panic!("queue is not an array: {queue}"))
        .iter()
        .map(|entry| entry["text"].as_str().unwrap().to_owned())
        .collect()
}

async fn start(root: &Path) -> Backend {
    let config_dir = root.join("config");
    let mut options = Options::default();
    options.token = "fixture-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(config_dir.join("tokens.json"));
    options.config_dir = Some(config_dir);
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(root.join("home"));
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
    backend
}

async fn connect(backend: &Backend) -> Client {
    let address = backend.handle().ready().await.unwrap().unwrap();
    Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap()
}

async fn run(root: PathBuf) {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(
            json!({
                "agents":{"binaries":{"claude":root.join("bin/claude")}},
                "claude":{"transport":"stream","defaultModel":"sonnet"}}),
            true,
        )
        .unwrap();
    let backend = start(&root).await;
    let client = connect(&backend).await;
    let mut events = client.events();
    client
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    let published: Arc<Mutex<Vec<Value>>> = Default::default();
    let sink = published.clone();
    let collector = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let Some(data) = event.data {
                        sink.lock().unwrap().push(data);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    let published_queue = |id: &str| -> Option<Vec<String>> {
        published
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|row| row["sessionId"] == id && row.get("queuedMessages").is_some())
            .map(|row| texts(&row["queuedMessages"]))
    };
    let release = |name: &str| std::fs::write(root.join(format!("release-{name}")), b"").unwrap();

    let receipt = client
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"claude","transport":"stream","message":"first hold:first"}),
        )
        .await
        .unwrap();
    let id = receipt["sessionId"].as_str().unwrap().to_owned();
    let mut polls = 0;
    until("first turn running", async || {
        let row = snapshot(&client, &id).await;
        polls += 1;
        if polls % 200 == 0 {
            eprintln!("waiting: received={:?} row={row}", received(&root, &id));
        }
        received(&root, &id) == ["first hold:first"] && row["mode"] == "responding"
    })
    .await;
    assert!(
        snapshot(&client, &id).await.get("queuedMessages").is_none(),
        "rows of sessions that never queued carry no queue field"
    );

    // 1. Added while busy: nothing is sent; the snapshot and the published
    //    sessions.snapshot carry the queue in send order.
    let first = client
        .call(
            "sessions.queueAdd",
            json!({"sessionId":id,"text":"second hold:second"}),
        )
        .await
        .unwrap();
    let second_id = first["id"].as_str().unwrap().to_owned();
    assert!(second_id.starts_with("q-"), "{first}");
    assert_eq!(texts(&first["queue"]), ["second hold:second"]);
    assert!(first["queue"][0]["createdAt"].as_i64().unwrap() > 0);
    let added = client
        .call(
            "sessions.queueAdd",
            json!({"sessionId":id,"text":"third ask-question"}),
        )
        .await
        .unwrap();
    let third_id = added["id"].as_str().unwrap().to_owned();
    // Reorder and edit: the question entry goes first.
    let moved = client
        .call(
            "sessions.queueMove",
            json!({"sessionId":id,"id":third_id,"index":0}),
        )
        .await
        .unwrap();
    assert_eq!(
        texts(&moved["queue"]),
        ["third ask-question", "second hold:second"]
    );
    let edited = client
        .call(
            "sessions.queueUpdate",
            json!({"sessionId":id,"id":second_id,"text":"second edited hold:second"}),
        )
        .await
        .unwrap();
    assert_eq!(
        texts(&edited["queue"]),
        ["third ask-question", "second edited hold:second"]
    );
    for bad in [
        json!({"sessionId":id,"id":third_id,"index":2}),
        json!({"sessionId":id,"id":"q-missing","index":0}),
        json!({"sessionId":id,"id":third_id,"index":-1}),
    ] {
        assert!(client.call("sessions.queueMove", bad).await.is_err());
    }
    assert!(
        client
            .call(
                "sessions.queueAdd",
                json!({"sessionId":"never-seen","text":"x"})
            )
            .await
            .is_err()
    );
    for bad in [
        json!({"sessionId":id,"text":""}),
        json!({"sessionId":id,"text":"x".repeat(64 * 1024 + 1)}),
        json!({"sessionId":id,"text":"with a file","attachments":[{"name":"x.png"}]}),
    ] {
        assert!(client.call("sessions.queueAdd", bad).await.is_err());
    }
    let row = snapshot(&client, &id).await;
    assert_eq!(
        texts(&row["queuedMessages"]),
        ["third ask-question", "second edited hold:second"]
    );
    assert_eq!(row["queuePaused"], false);
    until("queue change published", async || {
        published_queue(&id)
            == Some(vec![
                "third ask-question".into(),
                "second edited hold:second".into(),
            ])
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        received(&root, &id),
        ["first hold:first"],
        "sent while busy"
    );

    // 2. The turn ends: exactly the head is sent. It opens a question, and an
    //    open question blocks the next entry.
    release("first");
    until("head sent at turn end", async || {
        received(&root, &id).len() == 2
    })
    .await;
    assert_eq!(
        received(&root, &id),
        ["first hold:first", "third ask-question"]
    );
    until("question open", async || {
        snapshot(&client, &id).await["mode"] == "question"
    })
    .await;
    // Live provider status rides the row: delivery receipts, and MCP /
    // fast-mode controls through the bus (the fake answers controls while a
    // question is open, not while it holds a turn).
    until("delivery receipt on the row", async || {
        snapshot(&client, &id).await["messageReceipts"]
            .as_array()
            .is_some_and(|receipts| receipts.iter().any(|r| r["state"] == "started"))
    })
    .await;
    let status = client
        .call("sessions.mcpStatus", json!({"sessionId":id}))
        .await
        .unwrap();
    assert_eq!(
        status,
        json!({"ok":true,"mcpServers":[{"name":"fixture-mcp","status":"connected"}]})
    );
    until("mcp servers on the row", async || {
        snapshot(&client, &id).await["mcpServers"][0]["name"] == "fixture-mcp"
    })
    .await;
    assert_eq!(
        client
            .call(
                "sessions.mcpReconnect",
                json!({"sessionId":id,"server":"fixture-mcp"})
            )
            .await
            .unwrap(),
        json!({"ok":true,"server":"fixture-mcp"})
    );
    assert!(
        client
            .call(
                "sessions.mcpReconnect",
                json!({"sessionId":id,"server":"not-listed"})
            )
            .await
            .is_err()
    );
    assert_eq!(
        client
            .call(
                "sessions.setFastMode",
                json!({"sessionId":id,"enabled":true})
            )
            .await
            .unwrap(),
        json!({"ok":true,"enabled":true})
    );
    assert!(
        client
            .call(
                "sessions.setFastMode",
                json!({"sessionId":id,"enabled":"yes"})
            )
            .await
            .is_err()
    );
    // The first turn's result reported the CLI's own fast-mode state, and its
    // receipt completed.
    let row = snapshot(&client, &id).await;
    assert_eq!(row["fastMode"], "off", "{row}");
    assert!(
        row["messageReceipts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["state"] == "completed"),
        "{row}"
    );
    assert_eq!(
        texts(&snapshot(&client, &id).await["queuedMessages"]),
        ["second edited hold:second"]
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(received(&root, &id).len(), 2, "sent over an open question");

    // 3. Answering ends that turn; the next entry goes once.
    client
        .call(
            "sessions.answer",
            json!({"sessionId":id,"answers":["Yes"],"answerKinds":["text"]}),
        )
        .await
        .unwrap();
    until("second sent after the answered turn", async || {
        received(&root, &id).len() == 3
    })
    .await;
    assert_eq!(received(&root, &id)[2], "second edited hold:second");
    until("drained queue published", async || {
        published_queue(&id) == Some(vec![])
    })
    .await;

    // 4. Send now: removed and sent immediately while the agent is busy; the
    //    rest still waits for a turn end. `delivery: "now"` reaches the CLI as
    //    `priority: "now"` from a human — the queue only holds what a person
    //    typed.
    for text in ["fourth hold:fourth", "fifth"] {
        client
            .call("sessions.queueAdd", json!({"sessionId":id,"text":text}))
            .await
            .unwrap();
    }
    let queue = snapshot(&client, &id).await["queuedMessages"].clone();
    let fourth_id = queue[0]["id"].as_str().unwrap().to_owned();
    let sent = client
        .call(
            "sessions.queueSendNow",
            json!({"sessionId":id,"id":fourth_id,"delivery":"now"}),
        )
        .await
        .unwrap();
    assert_eq!(texts(&sent["queue"]), ["fifth"]);
    assert!(
        client
            .call(
                "sessions.queueSendNow",
                json!({"sessionId":id,"id":fourth_id})
            )
            .await
            .is_err(),
        "an entry is sent at most once"
    );
    assert!(
        client
            .call(
                "sessions.queueSendNow",
                json!({"sessionId":id,"id":queue[1]["id"],"delivery":"later"})
            )
            .await
            .is_err()
    );
    // Idempotent remove.
    let removed = client
        .call(
            "sessions.queueRemove",
            json!({"sessionId":id,"id":fourth_id}),
        )
        .await
        .unwrap();
    assert_eq!(texts(&removed["queue"]), ["fifth"]);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(received(&root, &id).len(), 3);
    release("second");
    until("sent-now entry delivered", async || {
        received(&root, &id).len() >= 4
    })
    .await;
    assert_eq!(received(&root, &id)[3], "fourth hold:fourth");
    assert_eq!(
        delivered_as(&root, &id, "fourth hold:fourth"),
        (json!("now"), json!({"kind":"human"})),
        "send-now delivery and sender reach the engine"
    );
    // The held turn that the sent-now text waited behind has ended, but the
    // sent-now text's own turn is still running: the next entry waits for it.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(received(&root, &id).len(), 4);
    assert_eq!(
        texts(&snapshot(&client, &id).await["queuedMessages"]),
        ["fifth"],
        "flushed in the same turn end as the sent-now text"
    );
    release("fourth");
    until("fifth after the next turn end", async || {
        received(&root, &id).len() == 5
    })
    .await;
    assert_eq!(received(&root, &id)[4], "fifth");
    // An automatic flush is an ordinary steer.
    assert_eq!(
        delivered_as(&root, &id, "fifth"),
        (json!("next"), Value::Null)
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(received(&root, &id).len(), 5, "an entry was sent twice");

    // 5. A failed delivery pauses the queue with the error; nothing retries
    //    until the user acts. A hook-only session at its prompt has no input
    //    plumbing, so the daemon refuses the message.
    let hooks = backend.engine_endpoints().unwrap().hook_addr;
    let http = reqwest::Client::new();
    let orphan = "queue-orphan-session";
    for event in ["SessionStart", "UserPromptSubmit"] {
        http.post(format!("http://{hooks}/hook"))
            .json(&json!({"hook_event_name":event,"session_id":orphan,"cwd":project}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    until("orphan busy", async || {
        snapshot(&client, orphan).await["mode"] == "responding"
    })
    .await;
    client
        .call(
            "sessions.queueAdd",
            json!({"sessionId":orphan,"text":"cannot deliver"}),
        )
        .await
        .unwrap();
    http.post(format!("http://{hooks}/hook"))
        .json(&json!({"hook_event_name":"Stop","session_id":orphan,"cwd":project}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    until("failed send paused the queue", async || {
        snapshot(&client, orphan).await["queuePaused"] == true
    })
    .await;
    let row = snapshot(&client, orphan).await;
    assert_eq!(texts(&row["queuedMessages"]), ["cannot deliver"]);
    assert!(
        row["queueError"].as_str().is_some_and(|e| !e.is_empty()),
        "{row}"
    );
    until("the paused queue was published", async || {
        published.lock().unwrap().iter().any(|row| {
            row["sessionId"] == orphan
                && row["queuePaused"] == true
                && row["queueError"].is_string()
        })
    })
    .await;
    // Adding while paused keeps it paused; an explicit resume retries the
    // head (which fails again).
    let added = client
        .call(
            "sessions.queueAdd",
            json!({"sessionId":orphan,"text":"also queued"}),
        )
        .await
        .unwrap();
    assert_eq!(texts(&added["queue"]), ["cannot deliver", "also queued"]);
    let row = snapshot(&client, orphan).await;
    assert_eq!(row["queuePaused"], true, "{row}");
    assert!(row["queueError"].is_string(), "{row}");
    // An edit from stale text is refused with the current text.
    let entry = row["queuedMessages"][1]["id"].clone();
    let conflict = client
        .call(
            "sessions.queueUpdate",
            json!({"sessionId":orphan,"id":entry,"text":"mine","expectedText":"stale"}),
        )
        .await
        .unwrap();
    assert_eq!(conflict["ok"], false);
    assert_eq!(conflict["conflict"]["currentText"], "also queued");
    let resumed = client
        .call("sessions.queueResume", json!({"sessionId":orphan}))
        .await
        .unwrap();
    assert_eq!(texts(&resumed["queue"]), ["cannot deliver", "also queued"]);
    until("retried and paused again", async || {
        let row = snapshot(&client, orphan).await;
        row["queuePaused"] == true
            && texts(&row["queuedMessages"]) == ["cannot deliver", "also queued"]
    })
    .await;
    // A send-now failure restores the entry and reports the error.
    let head = snapshot(&client, orphan).await["queuedMessages"][1]["id"].clone();
    assert!(
        client
            .call(
                "sessions.queueSendNow",
                json!({"sessionId":orphan,"id":head})
            )
            .await
            .is_err()
    );
    let row = snapshot(&client, orphan).await;
    assert_eq!(
        texts(&row["queuedMessages"]),
        ["cannot deliver", "also queued"]
    );

    // 6. Restart: the queue (and its paused state) is restored from the data
    //    directory and carried on the restored snapshot.
    let document: Value =
        serde_json::from_slice(&std::fs::read(root.join("data/message-queues.json")).unwrap())
            .unwrap();
    assert_eq!(
        texts(&document["sessions"][orphan]["entries"]),
        ["cannot deliver", "also queued"]
    );
    collector.abort();
    drop(client);
    backend.shutdown().await.unwrap();
    let backend = start(&root).await;
    let client = connect(&backend).await;
    until("queue restored after restart", async || {
        let row = snapshot(&client, orphan).await;
        row.get("queuedMessages")
            .is_some_and(|q| texts(q) == ["cannot deliver", "also queued"])
    })
    .await;
    let cleared = client
        .call("sessions.queueClear", json!({"sessionId":orphan}))
        .await
        .unwrap();
    assert_eq!(cleared["queue"], json!([]));
    let row = snapshot(&client, orphan).await;
    assert_eq!(row["queuedMessages"], json!([]));
    assert_eq!(row["queuePaused"], false);
    assert!(row.get("queueError").is_none(), "{row}");
    tokio::join!(
        held_by_how_a_turn_ended(&root, &project, &client),
        allowed_together(&root, &project, &client),
        ended_and_resumed(&root, &project, &client),
        gone_on_with_another_account(&root, &project, &client),
    );
    drop(client);
    backend.shutdown().await.unwrap();
}

/// A stop and a usage limit hold what is queued; the reset lets it go.
async fn held_by_how_a_turn_ended(root: &Path, project: &Path, client: &Client) {
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();
    let held = async |id: &str, outcome: &str| {
        until(outcome, async || {
            snapshot(client, id).await["queueHeld"]["outcome"] == outcome
        })
        .await;
        let row = snapshot(client, id).await;
        assert_eq!(row["queuePaused"], true, "{row}");
        assert_eq!(row["mode"], "input", "{row}");
    };
    let launch = json!({"cwd":project,"provider":"claude","transport":"stream",
        "message":"until-stopped"});
    let receipt = call("launch.spawn", launch).await;
    let id = receipt["sessionId"].as_str().unwrap().to_owned();
    let working = async || {
        until("working", async || {
            snapshot(client, &id).await["mode"] == "responding"
        })
        .await
    };
    working().await;
    let queue = json!({"sessionId":id,"text":"limit:2"});
    call("sessions.queueAdd", queue).await;
    let queue = json!({"sessionId":id,"text":"the rest"});
    call("sessions.queueAdd", queue).await;

    // The user stops the turn: nothing goes out until they say so.
    let stop = json!({"sessionId":id,"signal":"SIGINT"});
    call("sessions.signal", stop).await;
    held(&id, "stopped").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(received(root, &id), ["until-stopped"]);

    // Sent on, it hits a usage limit, and the message after it waits too.
    call("sessions.queueResume", json!({"sessionId":id})).await;
    held(&id, "limit").await;
    assert_eq!(received(root, &id), ["until-stopped", "limit:2"]);
    let armed = call("sessions.continueAtReset", json!({"sessionId":id})).await;
    let at = armed["at"].as_i64().unwrap();
    assert_eq!(snapshot(client, &id).await["continuesAt"], at);
    until("carried on at the reset", async || {
        received(root, &id).len() == 3
    })
    .await;
    assert!(chrono::Utc::now().timestamp_millis() >= at);
    assert_eq!(received(root, &id)[2], "the rest");
    until("finished", async || {
        snapshot(client, &id).await["lastTurn"]["outcome"] == "finished"
    })
    .await;
    let row = snapshot(client, &id).await;
    assert_eq!(row["queuePaused"], false, "{row}");
    assert!(row["continuedAt"].is_i64(), "{row}");
    assert!(row.get("continuesAt").is_none(), "{row}");
    // Nothing left to go on with.
    let again = json!({"sessionId":id});
    assert!(
        client
            .call("sessions.continueAtReset", again)
            .await
            .is_err()
    );
}

async fn launched(project: &Path, client: &Client, message: &str) -> String {
    let launch = json!({"cwd":project,"provider":"claude","transport":"stream","message":message});
    let receipt = client.call("launch.spawn", launch).await.unwrap();
    receipt["sessionId"].as_str().unwrap().to_owned()
}

/// `sessions.approveSame` allows the approvals it is given and no other.
async fn allowed_together(root: &Path, project: &Path, client: &Client) {
    let asked = async |message: &str| {
        let id = launched(project, client, message).await;
        until("asked", async || {
            snapshot(client, &id).await["pendingApproval"]["requestId"].is_string()
        })
        .await;
        let row = snapshot(client, &id).await;
        let request = row["pendingApproval"]["requestId"].clone();
        (id.clone(), json!({"sessionId":id,"requestId":request}))
    };
    let (one, two, unnamed, other) = tokio::join!(
        asked("run:npm test"),
        asked("run:npm test"),
        asked("run:npm test"),
        asked("run:rm -rf build"),
    );
    let allow = async |items: Value| {
        client
            .call("sessions.approveSame", json!({"items":items}))
            .await
    };
    assert!(
        allow(json!([one.1, other.1])).await.is_err(),
        "not the same"
    );
    assert!(allow(json!([one.1, one.1])).await.is_err(), "named twice");
    assert_eq!(received(root, &one.0).len(), 1, "and nothing was allowed");

    let answer = allow(json!([one.1, two.1])).await.unwrap();
    assert_eq!(answer["approved"], json!([one.0, two.0]), "{answer}");
    for id in [&one.0, &two.0] {
        until("allowed", async || {
            snapshot(client, id).await["lastTurn"]["outcome"] == "finished"
        })
        .await;
    }
    for id in [&unnamed.0, &other.0] {
        assert_eq!(snapshot(client, id).await["mode"], "approval");
    }
    // One was answered since it was shown: the rest go on.
    let answer = allow(json!([one.1, unnamed.1])).await.unwrap();
    assert_eq!(answer["approved"], json!([unnamed.0]), "{answer}");
    assert_eq!(answer["missed"][0]["sessionId"], one.0);
}

/// At a usage limit the user picks another of their Claude accounts: the same
/// session goes on there with its conversation, the cut-off turn first. And
/// back again.
async fn gone_on_with_another_account(root: &Path, project: &Path, client: &Client) {
    let work = root.join("home/.claude-work");
    std::fs::write(
        root.join("config/claude-profiles.json"),
        json!({"profiles":[
            {"id":"default","name":"Default","configDir":"","isDefault":true},
            {"id":"work","name":"Work","configDir":"~/.claude-work"},
            {"id":"loose","name":"Loose","configDir":"~/.claude-loose",
                "extraArgs":["--dangerously-skip-permissions"]},
            {"id":"broken","name":"Broken","configDir":"~/.claude-broken",
                "extraArgs":["--model=not\u{7}one"]},
            {"id":"cx","name":"Codex","configDir":"","provider":"codex"}]})
        .to_string(),
    )
    .unwrap();
    let resumed = |id: &str| -> Vec<Value> {
        std::fs::read_to_string(root.join(format!("resumed-{id}.jsonl")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    };
    let id = launched(project, client, "account: limit:3600").await;
    until("limit", async || {
        snapshot(client, &id).await["lastTurn"]["outcome"] == "limit"
    })
    .await;
    let queued = json!({"sessionId":id,"text":"account: the rest"});
    client.call("sessions.queueAdd", queued).await.unwrap();
    let last = json!({"sessionId":id,"text":"then this"});
    client.call("sessions.queueAdd", last).await.unwrap();
    let wait = json!({"sessionId":id});
    client.call("sessions.continueAtReset", wait).await.unwrap();
    let go_on = async |profile: Value| {
        client
            .call(
                "sessions.endAndResume",
                json!({"sessionId":id,"profileId":profile}),
            )
            .await
    };
    // Refused before anything ends; the last would stop asking.
    for profile in [
        json!("gone"),
        json!("cx"),
        json!(""),
        json!(7),
        json!("loose"),
    ] {
        assert!(go_on(profile).await.is_err());
    }
    assert_eq!(snapshot(client, &id).await["mode"], "input");
    assert!(resumed(&id).is_empty());

    // One that cannot start there is back where it was, and still goes on at
    // the reset; nothing went out meanwhile.
    let error = format!("{:#}", go_on(json!("broken")).await.unwrap_err());
    assert!(error.contains("back on the account it was on"), "{error}");
    until("started again", async || resumed(&id).len() == 1).await;
    let again = resumed(&id).pop().unwrap();
    assert_eq!(again["account"], json!(root.join("home/.claude")));
    let row = snapshot(client, &id).await;
    assert!(row["continuesAt"].is_i64(), "{row}");
    assert_eq!(row["queuePaused"], true, "{row}");
    assert_eq!(received(root, &id).len(), 1);

    let went = go_on(json!("work")).await.unwrap();
    assert_eq!(went["continued"], true, "{went}");
    until("goes on there", async || {
        received(root, &id) == ["account: limit:3600", "account: the rest", "then this"]
    })
    .await;
    let there = resumed(&id);
    assert_eq!(there.len(), 2, "{there:?}");
    assert_eq!(there[1]["account"], json!(work), "{there:?}");
    let said = there[1]["transcript"].as_str().unwrap();
    assert!(said.contains("limit:3600"), "with its conversation: {said}");
    until("finished there", async || {
        snapshot(client, &id).await["lastTurn"]["outcome"] == "finished"
    })
    .await;
    let row = snapshot(client, &id).await;
    assert_eq!(
        received(root, &id).len(),
        3,
        "each once, and no \"continue\" too"
    );
    assert_eq!(row["settings"]["profileId"], "work", "{row}");
    assert!(row.get("continuesAt").is_none(), "{row}");

    // Back, with what was said there; no turn was cut short, so none is sent.
    // The row above can still be of the turn before "then this": the hub's copy
    // follows the engine, which is asked here and refuses while that one runs.
    let mut back = Value::Null;
    until("the last turn ended", async || {
        match go_on(json!("default")).await {
            Ok(went) => back = went,
            Err(error) => assert!(
                format!("{error:#}").contains("the agent is working"),
                "{error:#}"
            ),
        }
        !back.is_null()
    })
    .await;
    assert_eq!(back["continued"], false, "{back}");
    until("back home", async || resumed(&id).len() == 3).await;
    let home = resumed(&id).pop().unwrap();
    assert_eq!(home["account"], json!(root.join("home/.claude")));
    let said = home["transcript"].as_str().unwrap();
    assert!(said.contains("the rest"), "{said}");
    assert_eq!(received(root, &id).len(), 3);
    assert_eq!(snapshot(client, &id).await["mode"], "input");

    // Back where it was after a failure, it answers.
    let error = format!("{:#}", go_on(json!("broken")).await.unwrap_err());
    assert!(error.contains("back on the account it was on"), "{error}");
    until("started again", async || resumed(&id).len() == 4).await;
    let again = resumed(&id).pop().unwrap();
    assert_eq!(again["account"], home["account"]);
    let row = snapshot(client, &id).await;
    assert_eq!(row["settings"]["profileId"], "default", "{row}");
    let more = json!({"sessionId":id,"text":"still here"});
    client.call("sessions.sendMessage", more).await.unwrap();
    until("answers", async || received(root, &id).len() == 4).await;
}

/// An agent that answers nothing, not even the interrupt, is said to be deaf
/// and starts again on the same conversation.
async fn ended_and_resumed(root: &Path, project: &Path, client: &Client) {
    let id = launched(project, client, "frozen").await;
    until("frozen", async || received(root, &id).len() == 1).await;
    let stop = json!({"sessionId":id,"signal":"SIGINT"});
    let _ = client.call("sessions.signal", stop).await;
    until("deaf", async || {
        snapshot(client, &id).await["interruptUnanswered"].is_i64()
    })
    .await;
    let queued = json!({"sessionId":id,"text":"after"});
    client.call("sessions.queueAdd", queued).await.unwrap();
    // Nowhere to start it again: it is not ended.
    let away = project.with_extension("away");
    std::fs::rename(project, &away).unwrap();
    let again = client.call("sessions.endAndResume", json!({"sessionId":id}));
    let why = again.await.unwrap_err().to_string();
    assert!(why.contains("no longer exists"), "{why}");
    assert_ne!(snapshot(client, &id).await["mode"], json!("stopped"));
    std::fs::rename(&away, project).unwrap();
    client
        .call("sessions.endAndResume", json!({"sessionId":id}))
        .await
        .unwrap();
    let row = snapshot(client, &id).await;
    assert_eq!(row["mode"], "input", "{row}");
    assert!(
        row.get("interruptUnanswered").is_none_or(Value::is_null),
        "{row}"
    );
    assert_eq!(texts(&row["queuedMessages"]), ["after"], "held: {row}");
    client
        .call("sessions.queueResume", json!({"sessionId":id}))
        .await
        .unwrap();
    until("goes on", async || {
        received(root, &id) == ["frozen", "after"]
    })
    .await;
}
