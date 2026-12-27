#![cfg(unix)]
//! A provider switch (`launch.spawn {continuesFrom}`) moves the queue, the
//! links, the project folder, the parent and the child agents to the new
//! session, all or nothing, through the real bus and embedded engine with a
//! fake Claude stream CLI (no model calls).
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

const TEST: &str = "a_switched_session_takes_along_what_belongs_to_it";

#[test]
fn a_switched_session_takes_along_what_belongs_to_it() {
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
        "isolated provider-switch fixture failed:\n{}\n{}",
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
    .unwrap_or_else(|_| panic!("provider-switch fixture timed out: {phase}"));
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
                "agents":{"binaries":{"claude":root.join("bin/claude"),"codex":root.join("bin/no-codex")}},
                "claude":{"transport":"stream","defaultModel":"sonnet"}}),
            true,
        )
        .unwrap();
    let backend = start(&root).await;
    let client = connect(&backend).await;
    let call = async |method: &str, params: Value| {
        client
            .call(method, params.clone())
            .await
            .unwrap_or_else(|error| panic!("{method} {params}: {error}"))
    };
    let spawn = async |extra: Value| {
        let mut params = json!({"cwd":project,"provider":"claude","transport":"stream"});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let receipt = call("launch.spawn", params).await;
        (receipt["sessionId"].as_str().unwrap().to_owned(), receipt)
    };
    let release = |name: &str| std::fs::write(root.join(format!("release-{name}")), b"").unwrap();
    let mode = async |id: &str, mode: &str| {
        until(mode, async || snapshot(&client, id).await["mode"] == mode).await
    };

    let (parent, _) = spawn(json!({"message":"lead the work","label":"Lead"})).await;
    let (source, _) =
        spawn(json!({"message":"start hold:source","label":"Checkout","parentSessionId":parent}))
            .await;
    let (child, _) =
        spawn(json!({"message":"help out","label":"Helper","parentSessionId":source})).await;
    mode(&source, "responding").await;
    for text in ["next step hold:next", "last step"] {
        call("sessions.queueAdd", json!({"sessionId":source,"text":text})).await;
    }
    let pr = "https://github.com/acme/shop/pull/7";
    call(
        "sessions.linkPullRequest",
        json!({"sessionId":source,"url":pr}),
    )
    .await;
    let link =
        json!({"sessionId":source,"kind":"link","url":"https://example.com/plan","title":"Plan"});
    call("sessions.attachReference", link).await;
    let belongings = async |id: &str| {
        let row = snapshot(&client, id).await;
        let links = call("sessions.references", json!({"sessionId":id})).await;
        let count = links["references"].as_array().map_or(0, Vec::len);
        let queue = row.get("queuedMessages").map_or(vec![], texts);
        (row, queue, count)
    };
    let (row, _, _) = belongings(&source).await;
    let linked = row["pullRequest"].clone();
    assert!(linked.is_object(), "{row}");

    // 1. A start that fails leaves everything where it was.
    let refused = client
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"codex","transport":"stream","continuesFrom":source}),
        )
        .await;
    assert!(refused.is_err(), "{refused:?}");
    let (row, queue, links) = belongings(&source).await;
    assert_eq!(queue, ["next step hold:next", "last step"]);
    assert_eq!(links, 1);
    assert_eq!(row["parentSessionId"], parent, "{row}");
    assert_eq!(snapshot(&client, &child).await["parentSessionId"], source);

    // 2. So does a move one store refuses, although the session starts.
    let store = find(&root, "message-queues.json").expect("the queue is on disk");
    let aside = root.join("queue-aside");
    std::fs::rename(&store, &aside).unwrap();
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join("in-the-way"), b"").unwrap();
    let (stranded, receipt) = spawn(json!({"continuesFrom":source})).await;
    assert!(receipt["carryOverError"].is_string(), "{receipt}");
    std::fs::remove_file(store.join("in-the-way")).unwrap();
    std::fs::remove_dir(&store).unwrap();
    std::fs::rename(&aside, &store).unwrap();
    let (row, queue, links) = belongings(&source).await;
    assert_eq!(queue, ["next step hold:next", "last step"]);
    assert_eq!((links, &row["pullRequest"]), (1, &linked));
    assert_eq!(row["parentSessionId"], parent);
    let (row, queue, links) = belongings(&stranded).await;
    assert_eq!((queue.len(), links), (0, 0), "{row}");
    assert!(
        row["parentSessionId"].is_null() && row["pullRequest"].is_null(),
        "{row}"
    );

    // 3. The switch itself: all of it goes along.
    let (next, receipt) = spawn(
        json!({"message":"take over hold:takeover","label":"Checkout","continuesFrom":source}),
    )
    .await;
    assert!(receipt.get("carryOverError").is_none(), "{receipt}");
    let (row, queue, links) = belongings(&next).await;
    assert_eq!(queue, ["next step hold:next", "last step"], "{row}");
    assert_eq!((links, &row["pullRequest"]), (1, &linked), "{row}");
    assert_eq!(row["parentSessionId"], parent, "{row}");
    assert_eq!(row["continuesFrom"], source, "{row}");
    assert_eq!(snapshot(&client, &child).await["parentSessionId"], next);
    let (row, queue, links) = belongings(&source).await;
    assert_eq!((queue.len(), links), (0, 0), "{row}");
    assert!(
        row["parentSessionId"].is_null() && row["pullRequest"].is_null(),
        "{row}"
    );

    // The parent is told of the new id, and not that the earlier one ended.
    let told = |text: &str| {
        // No file until the parent's agent has started and read something.
        std::fs::read_to_string(root.join(format!("received-{parent}.jsonl")))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(text))
            .count()
    };
    until("parent told", async || told(&format!("session:{next}")) > 0).await;
    assert_eq!(told("continues the same work as"), 1);
    call(
        "sessions.signal",
        json!({"sessionId":source,"signal":"SIGTERM"}),
    )
    .await;

    // The queue waits for the takeover's turn, then goes out in order.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(received(&root, &next), ["take over hold:takeover"]);
    release("takeover");
    release("next");
    until("queue sent on", async || received(&root, &next).len() == 3).await;
    assert_eq!(
        received(&root, &next)[1..],
        ["next step hold:next", "last step"]
    );
    assert_eq!(received(&root, &source), ["start hold:source"]);
    // It reports to the parent like any agent of its own.
    until("parent hears the finish", async || told(&next) > 1).await;
    assert_eq!(told("continues the same work as"), 1);
    backend.shutdown().await.unwrap();
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if entry.file_name() == name {
            return Some(path);
        }
        path.is_dir().then(|| find(&path, name)).flatten()
    })
}
