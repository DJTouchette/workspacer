#![cfg(unix)]
//! Whose message brings back a session the closing app paused, and which
//! one, through the real bus, the embedded engine and a fake Claude stream
//! CLI (no model calls): the user's own, from a client that asks
//! (`resumePaused`), resumes the current manager or Lookout conversation;
//! one written to a replaced manager or a former Lookout conversation goes
//! to the current one, and the old one stays stopped. Anyone else's wakes
//! nothing, and what the user ended stays ended.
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

const TEST: &str = "a_users_message_resumes_only_the_conversation_it_belongs_to";

#[test]
fn a_users_message_resumes_only_the_conversation_it_belongs_to() {
    if let Some(root) = std::env::var_os("WKS_HISTORY_FIXTURE") {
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
    std::fs::create_dir_all(root.path().join("home/.claude")).unwrap();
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
            include_str!("fixtures/fake_claude_history_session.py")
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
        .env("WKS_HISTORY_FIXTURE", root.path())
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
        "isolated paused-sends fixture failed:\n{}\n{}",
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
    .unwrap_or_else(|_| panic!("paused-sends fixture timed out: {phase}"));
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

/// The messages `id`'s CLI read, over all its lives, that end in `text`
/// (a launch's, and the Lookout's, come behind the hub's own words).
fn read(root: &Path, id: &str, text: &str) -> Vec<Value> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["message"].as_str().is_some_and(|m| m.ends_with(text)))
        .collect()
}

async fn mode(client: &Client, id: &str) -> String {
    let rows = client.call("sessions.snapshots", json!({})).await.unwrap();
    let rows = rows.as_array().unwrap();
    let row = rows.iter().find(|row| row["sessionId"] == id);
    row.and_then(|row| row["mode"].as_str())
        .unwrap_or("missing")
        .to_owned()
}

/// `id`'s CLI answered `text`, and the session waits at its prompt again.
async fn answered(root: &Path, client: &Client, id: &str, text: &str) {
    until(&format!("{id} read {text:?}"), async || {
        !read(root, id, text).is_empty() && mode(client, id).await == "input"
    })
    .await;
}

async fn connect(backend: &Backend) -> Client {
    let address = backend.handle().ready().await.unwrap().unwrap();
    Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap()
}

/// The user's own send, as the native composer makes it.
async fn typed(client: &Client, id: &str, text: &str) -> anyhow::Result<Value> {
    client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":id,"text":text,"resumePaused":true}),
        )
        .await
}

fn refusal(result: anyhow::Result<Value>) -> String {
    let error = result.unwrap_err();
    let refusal = workspacer_kernel::Refusal::of(error.as_ref());
    refusal.map_or_else(|| format!("untyped: {error:#}"), |r| r.code.clone())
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
    let manager = async || {
        let spawned = client
            .call(
                "launch.spawn",
                json!({"cwd":project,"provider":"claude","transport":"stream",
                    "manager":true,"message":"hello"}),
            )
            .await
            .unwrap();
        let id = spawned["sessionId"].as_str().unwrap().to_owned();
        answered(&root, &client, &id, "hello").await;
        id
    };
    let (current, old, new) = (manager().await, manager().await, manager().await);
    let (images, ended, quiet) = (manager().await, manager().await, manager().await);
    let lookout = async |fresh: bool| {
        let opened = client
            .call(
                "lookout.open",
                json!({"provider":"claude","model":"sonnet","fresh":fresh}),
            )
            .await
            .unwrap();
        let id = opened["sessionId"].as_str().unwrap().to_owned();
        // The engine says `input` from the launch on, but takes a message only
        // once its driver runs: the CLI's first line, which names its model,
        // is read then.
        until("the Lookout is up", async || {
            let row = client
                .call("sessions.snapshot", json!({"sessionId":id}))
                .await
                .unwrap_or_default();
            row["mode"] == "input" && row["statusLine"]["modelDisplay"].is_string()
        })
        .await;
        id
    };
    let former = lookout(false).await;
    typed(&client, &former, "first words").await.unwrap();
    answered(&root, &client, &former, "first words").await;
    let watching = lookout(true).await;
    assert_ne!(former, watching);
    typed(&client, &watching, "second words").await.unwrap();
    answered(&root, &client, &watching, "second words").await;
    until("the reset closed the former one", async || {
        mode(&client, &former).await == "missing"
    })
    .await;
    // Read again through History > Resume, so the closing app pauses it too.
    // (Refused while its CLI still exits.)
    until("the former one resumed", async || {
        client
            .call(
                "launch.spawn",
                json!({"resumeSessionId":former,"message":"looking back"}),
            )
            .await
            .is_ok()
    })
    .await;
    answered(&root, &client, &former, "looking back").await;
    client
        .call(
            "sessions.signal",
            // With what it left running, which changes nothing else.
            json!({"sessionId":ended,"signal":"SIGTERM","processes":true}),
        )
        .await
        .unwrap();
    until("the user's end is recorded", async || {
        let open = client.call("sessionOpen.get", json!({})).await.unwrap();
        !open["ended"][&ended].is_null()
    })
    .await;

    // One started with no message, never used.
    let unused = client
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"claude","transport":"stream"}),
        )
        .await
        .unwrap();
    let unused = unused["sessionId"].as_str().unwrap().to_owned();
    until("the unused one is up", async || {
        mode(&client, &unused).await == "input"
    })
    .await;

    // The app closes. A journal from the desktop board has `new` replacing
    // `old`.
    client.close();
    backend.shutdown().await.unwrap();
    let path = root.join("config/manager-replacements.json");
    let mut journal: Value = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({"version":1,"operations":[],"launches":{}}));
    journal["operations"] = json!([{
        "operationId":uuid::Uuid::new_v4().to_string(),
        "sourceSessionId":old,"successorSessionId":new,
        "paneId":"pane","workspaceId":"workspace","phase":"complete",
        "createdAt":1,"updatedAt":1,"committed":true,"bound":true,
        "artifactPath":"","workerIds":[],"taskIds":[],"deliveries":[],
        "launch":{"options":{"manager":true,"toolScope":"operator","cwd":project,
            "provider":"claude","transport":"stream"},"grants":"identity"},
        "metadata":[{"sessionId":old,"cwd":project,"isWakeTarget":true},
            {"sessionId":new,"cwd":project,"isWakeTarget":true}],
        "signatures":{},"finishes":{}
    }]);
    std::fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();

    let backend = start(&root).await;
    let client = connect(&backend).await;
    let all = [
        &current, &old, &new, &images, &ended, &quiet, &former, &watching,
    ];
    for id in all {
        assert_eq!(mode(&client, id).await, "stopped");
    }
    // Every used session is in the restarted engine's own default list (what
    // the terminal client reads) and among the recent ones, though no hook
    // ever fired; the unused one is in neither. The sidebar still has it, and
    // its row says there is nothing to resume without anyone opening it.
    let api = backend.engine_endpoints().unwrap().api_addr;
    let engine: Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{api}/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let recent = client.call("sessions.recent", json!({})).await.unwrap();
    for (name, rows) in [("engine", &engine), ("recent", &recent)] {
        let has = |id: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["session_id"] == id || row["sessionId"] == id)
        };
        for id in all {
            assert!(has(id), "{name}: {rows}");
        }
        assert!(!has(&unused), "{name}: {rows}");
    }
    let rows = client.call("sessions.snapshots", json!({})).await.unwrap();
    for row in rows.as_array().unwrap() {
        let never = row["sessionId"] == unused.as_str();
        assert_eq!(row["neverWritten"] == true, never, "{row}");
        assert_eq!(row["mode"], "stopped");
    }
    assert_eq!(rows.as_array().unwrap().len(), all.len() + 1);

    // A client that does not say the user typed it, an agent and the hub's
    // own deliveries wake nothing the user closed.
    let hub = Client::connect(&backend.handle()).await.unwrap();
    for (sender, params) in [
        (&client, json!({"sessionId":quiet,"text":"plain"})),
        (
            &client,
            json!({"sessionId":quiet,"text":"plain","resumePaused":true,"fromSessionId":current}),
        ),
        (
            &hub,
            json!({"sessionId":quiet,"text":"plain","resumePaused":true,"callerSessionId":current}),
        ),
    ] {
        assert_eq!(
            refusal(sender.call("sessions.sendMessage", params).await),
            workspacer_kernel::refusal::ENDED
        );
    }
    assert_eq!(mode(&client, &quiet).await, "stopped");

    // The current manager resumes with the message, once, though two race.
    let (one, two) = tokio::join!(
        typed(&client, &current, "carry on"),
        typed(&client, &current, "and this")
    );
    for sent in [&one, &two] {
        let sent = sent.as_ref().unwrap();
        assert_eq!(sent["redirected"], Value::Null, "{sent}");
    }
    let resumed = [&one, &two].map(|sent| sent.as_ref().unwrap()["resumed"] == true);
    assert_eq!(resumed.iter().filter(|r| **r).count(), 1, "one resume");
    for text in ["carry on", "and this"] {
        answered(&root, &client, &current, text).await;
        assert_eq!(read(&root, &current, text).len(), 1, "{text}");
    }
    let argv = std::fs::read_to_string(root.join(format!("argv-{current}.json"))).unwrap();
    assert!(argv.contains("--resume"), "its own conversation: {argv}");

    // A replaced manager's message resumes the one that replaced it, then
    // reaches it live; the old one never runs.
    // Its caller's id is on the frame that CLI read, and in the reply.
    let named = uuid::Uuid::new_v4().to_string();
    // Sent twice at once, as by a phone whose connection was lost on the way:
    // one of them waits for the other.
    let send = || {
        client.call(
            "sessions.sendMessage",
            json!({"sessionId":old,"text":"for the manager","resumePaused":true,
                "messageUuid":named}),
        )
    };
    let (one, two) = tokio::join!(send(), send());
    let (one, two) = (one.unwrap(), two.unwrap());
    let (sent, again) = if one["duplicate"] == true {
        (two, one)
    } else {
        (one, two)
    };
    assert_eq!(sent["duplicate"], Value::Null, "{sent}");
    let as_sent = |mut reply: Value| {
        assert_eq!(reply["duplicate"].take(), true, "{reply}");
        reply.as_object_mut().unwrap().remove("duplicate");
        reply
    };
    assert_eq!(as_sent(again), sent);
    assert_eq!(sent["sessionId"], new, "{sent}");
    assert_eq!(sent["messageUuid"], named, "{sent}");
    assert_eq!(
        (&sent["redirected"], &sent["resumed"]),
        (&json!(true), &json!(true))
    );
    answered(&root, &client, &new, "for the manager").await;
    assert_eq!(read(&root, &new, "for the manager")[0]["uuid"], named);
    let sent = typed(&client, &old, "once it is up").await.unwrap();
    assert_eq!(
        (&sent["sessionId"], &sent["resumed"]),
        (&json!(new), &Value::Null)
    );
    // Sent again when it had long arrived: the same answer, and nothing said.
    assert_eq!(as_sent(send().await.unwrap())["sessionId"], new);
    answered(&root, &client, &new, "once it is up").await;
    assert_eq!(read(&root, &new, "for the manager").len(), 1);

    // Nor is it resumed on its own: the hub refuses that launch outright.
    let stale = client
        .call(
            "launch.spawn",
            json!({"resumeSessionId":old,"message":"for the manager"}),
        )
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("Retired"), "{stale:#}");

    // Images do not fit in a launch: they follow it, never left behind.
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let upload = client
        .call("files.upload", json!({"name":"shot.png","dataBase64":png}))
        .await
        .unwrap();
    let sent = client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":images,"text":"look at this","resumePaused":true,
                "images":[{"path":upload["path"]}]}),
        )
        .await
        .unwrap();
    assert_eq!(sent["resumed"], true, "{sent}");
    answered(&root, &client, &images, "look at this").await;
    let looked = read(&root, &images, "look at this");
    assert_eq!(looked.len(), 1);
    // (Its engine runs in a process of its own, which takes images by path.)
    let path = upload["path"].as_str().unwrap();
    assert!(
        looked[0]["message"].as_str().unwrap().contains(path),
        "{looked:?}"
    );

    // A former Lookout conversation's message resumes the current one.
    let sent = typed(&client, &former, "what is new").await.unwrap();
    assert_eq!(sent["sessionId"], watching, "{sent}");
    answered(&root, &client, &watching, "what is new").await;
    assert_eq!(read(&root, &watching, "what is new").len(), 1);

    // Ended by the user: refused, the replaced one's message too.
    assert_eq!(
        refusal(typed(&client, &ended, "come back").await),
        workspacer_kernel::refusal::ENDED
    );
    for id in [&new, &watching] {
        client
            .call(
                "sessions.signal",
                json!({"sessionId":id,"signal":"SIGTERM"}),
            )
            .await
            .unwrap();
        until("it ended", async || mode(&client, id).await == "stopped").await;
    }
    // Stopped, its transcript says which messages it read, by id.
    let other = uuid::Uuid::new_v4().to_string();
    for (uuid, recorded) in [(&named, true), (&other, false)] {
        let read = client
            .call(
                "sessions.conversation",
                json!({"sessionId":new,"limit":5,"messageUuid":uuid}),
            )
            .await
            .unwrap();
        assert_eq!(read["message_recorded"], recorded, "{read}");
    }
    // The refusal names the session it was routed to, not the one written to.
    for (id, routed) in [
        (&old, &new),
        (&new, &new),
        (&former, &watching),
        (&watching, &watching),
    ] {
        let error = typed(&client, id, "come back").await.unwrap_err();
        let refused = workspacer_kernel::Refusal::of(error.as_ref()).unwrap();
        assert_eq!(refused.code, workspacer_kernel::refusal::ENDED);
        assert_eq!(refused.session.as_deref(), Some(routed.as_str()));
    }
    // With the Lookout off, no conversation of its is the current one.
    client.call("lookout.close", json!({})).await.unwrap();
    assert_eq!(
        refusal(typed(&client, &former, "come back").await),
        workspacer_kernel::refusal::ENDED
    );
    for id in [&old, &ended, &quiet, &former] {
        assert_eq!(mode(&client, id).await, "stopped");
    }
    for id in all {
        assert!(read(&root, id, "come back").is_empty());
        assert!(read(&root, id, "plain").is_empty());
    }
    for (id, text) in [
        (&old, "for the manager"),
        (&old, "once it is up"),
        (&former, "what is new"),
    ] {
        assert!(read(&root, id, text).is_empty(), "{text}");
    }

    // History > Resume names the session itself, and still works.
    let resumed = client
        .call(
            "launch.spawn",
            json!({"resumeSessionId":ended,"message":"after all","messageUuid":other}),
        )
        .await
        .unwrap();
    assert_eq!(resumed["messageUuid"], other, "{resumed}");
    answered(&root, &client, &ended, "after all").await;
    client.close();
    hub.close();
    backend.shutdown().await.unwrap();
}
