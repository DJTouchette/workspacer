#![cfg(unix)]
//! A session paused for idleness still hears from the fleet: its child's
//! finish, a watch it armed and a child's progress note each bring it back,
//! once, through the real delivery path (the bus, the embedded engine and a
//! fake Claude stream CLI; no model calls) with the shortest idle shutdown a
//! user can set. It takes a little over a minute: the engine looks for idle
//! sessions once a minute.
//!
//! And across a restart of the hub, in the same way: what the closing app cut
//! off, who was waiting for it, and what the user stopped themselves.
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

/// Run `body` in a process of its own, as the test `name`, on the fake CLI.
fn isolated<F: Future<Output = ()>>(name: &str, body: impl FnOnce(PathBuf) -> F) {
    if let Some(root) = std::env::var_os("WKS_HISTORY_FIXTURE") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(body(PathBuf::from(root)));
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
    let python = String::from_utf8(python.stdout).unwrap();
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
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
    let mut child = Command::new(std::env::current_exe().unwrap())
        .process_group(0)
        .args(["--exact", name, "--nocapture"])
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
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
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
        "isolated paused-parents fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_paused_session_is_told_what_it_waits_for() {
    isolated(
        &exact_name!("a_paused_session_is_told_what_it_waits_for"),
        paused_for_idleness,
    );
}
#[test]
fn a_restart_loses_neither_a_child_nor_a_watch() {
    isolated(
        &exact_name!("a_restart_loses_neither_a_child_nor_a_watch"),
        restarted,
    );
}

async fn until(phase: &str, seconds: u64, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("paused-parents fixture timed out: {phase}"));
}

/// The messages `id`'s CLI read, over all its lives, that contain `text`.
fn read(root: &Path, id: &str, text: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| row["message"].as_str().map(str::to_owned))
        .filter(|message| message.contains(text))
        .collect()
}

async fn row(client: &Client, id: &str) -> Value {
    client
        .call("sessions.snapshot", json!({"sessionId":id}))
        .await
        .unwrap_or_default()
}

async fn paused_for_idleness(root: PathBuf) {
    prepare(&root);
    let (backend, client) = start(&root).await;
    let spawn = async |label: &str, parent: &str, message: &str| {
        launch(&client, &root, label, parent, message).await
    };
    let parent = spawn("Parent", "", "delegate").await;
    let noted = spawn("Noted", "", "delegate").await;
    let watcher = spawn("Watcher", "", "watch").await;
    let child = spawn("Child", &parent, "work until child-done").await;
    let reporter = spawn("Reporter", &noted, "work until reporter-done").await;
    client
        .call(
            "fleet.notifyWhen",
            json!({"sessionId":child,"notifySessionId":watcher,"on":["finished"]}),
        )
        .await
        .unwrap();

    let waiting = [&parent, &noted, &watcher];
    until("the engine paused who waits", 200, async || {
        for id in waiting {
            let row = row(&client, id).await;
            if row["mode"] != "stopped" || row["stop_reason"] != "idle" {
                return false;
            }
        }
        true
    })
    .await;

    // A note from a child that works on.
    client
        .call(
            "fleet.reportProgress",
            json!({"callerSessionId":reporter,"note":"halfway there"}),
        )
        .await
        .unwrap();
    until("the note arrived", 30, async || {
        !read(&root, &noted, "reports: halfway there").is_empty()
    })
    .await;

    // The finish both its parent and the one watching it wait for.
    std::fs::write(root.join("child-done"), "").unwrap();
    until("the parent was told", 40, async || {
        !read(&root, &parent, "[fleet] Worker finished:").is_empty()
    })
    .await;
    until("the watcher was told", 40, async || {
        !read(&root, &watcher, "[fleet] A threshold").is_empty()
    })
    .await;
    let told = read(&root, &parent, "[fleet]").remove(0);
    assert!(
        told.contains(&format!("Child (session:{child}")) && told.contains("last reply: done"),
        "{told}"
    );
    // Each is running again, in its own conversation, and was told once.
    for id in waiting {
        until("it answered", 30, async || {
            row(&client, id).await["mode"] == "input"
        })
        .await;
        let argv = std::fs::read_to_string(root.join(format!("argv-{id}.json"))).unwrap();
        assert!(argv.contains("--resume"), "{argv}");
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    for id in waiting {
        assert_eq!(read(&root, id, "[fleet]").len(), 1);
    }
    // The finish is on record, so a restart does not tell it again.
    let journal: Value = serde_json::from_slice(
        &std::fs::read(root.join("config/manager-replacements.json")).unwrap(),
    )
    .unwrap();
    assert!(journal.to_string().contains(&child), "{journal}");
    std::fs::write(root.join("reporter-done"), "").unwrap();
    client.close();
    backend.shutdown().await.unwrap();
}

fn prepare(root: &Path) {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(
            json!({
                "agents":{"binaries":{"claude":root.join("bin/claude")}},
                "sessions":{"idleShutdownMinutes":1},
                "claude":{"transport":"stream","defaultModel":"sonnet"}}),
            true,
        )
        .unwrap();
}

async fn start(root: &Path) -> (Backend, Client) {
    let mut options = Options::default();
    options.token = "fixture-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(root.join("config/tokens.json"));
    options.config_dir = Some(root.join("config"));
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
    until("launch ready", 30, async || {
        let health = backend.handle().health().await;
        health.is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap();
    (backend, client)
}

async fn launch(client: &Client, root: &Path, label: &str, parent: &str, message: &str) -> String {
    let spawned = client
        .call(
            "launch.spawn",
            json!({"cwd":root.join("project"),"provider":"claude","transport":"stream","label":label,
                "parentSessionId":parent,"message":message}),
        )
        .await
        .unwrap();
    let id = spawned["sessionId"].as_str().unwrap().to_owned();
    until(&format!("{label} read its task"), 30, async || {
        !read(root, &id, message).is_empty()
    })
    .await;
    id
}

async fn restarted(root: PathBuf) {
    prepare(&root);
    let (backend, client) = start(&root).await;
    let parent = launch(&client, &root, "Parent", "", "delegate").await;
    let watcher = launch(&client, &root, "Watcher", "", "watch").await;
    let child = launch(&client, &root, "Child", &parent, "work until child-done").await;
    let stopped = launch(&client, &root, "Stopped", &parent, "work until never").await;
    client
        .call(
            "fleet.notifyWhen",
            json!({"sessionId":child,"notifySessionId":watcher,"on":["finished"]}),
        )
        .await
        .unwrap();
    // One the user goes on with through the desktop app, which launches it.
    let launched = launch(&client, &root, "Launched", "", "delegate").await;
    let other = launch(&client, &root, "Other", &launched, "work until other-done").await;
    // The user ends one: its parent hears that it was them.
    client
        .call(
            "sessions.signal",
            json!({"sessionId":stopped,"signal":"SIGTERM"}),
        )
        .await
        .unwrap();
    until("the parent heard of the stop", 40, async || {
        !read(&root, &parent, "stopped by the user: do not restart it").is_empty()
    })
    .await;
    // The app closes while the other child works.
    client.close();
    backend.shutdown().await.unwrap();

    let (backend, client) = start(&root).await;
    let paused = async || {
        let rows = client.call("sessions.snapshots", json!({})).await.unwrap();
        let rows = rows.as_array().unwrap().iter();
        rows.filter(|row| row["pausedWithApp"] == true)
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    until("the paused child is listed", 30, async || {
        paused().await.contains(&child)
    })
    .await;
    assert!(!paused().await.contains(&stopped));
    // The user's next message brings the parent back, with the news first.
    let say = async |id: &str, text: &str| {
        client
            .call(
                "sessions.sendMessage",
                json!({"sessionId":id,"text":text,"resumePaused":true}),
            )
            .await
            .unwrap();
        until(text, 30, async || !read(&root, id, text).is_empty()).await;
        read(&root, id, text).remove(0)
    };
    let told = say(&parent, "how is it going?").await;
    assert!(told.starts_with("While you were away"), "{told}");
    assert!(
        told.contains(&format!(
            "- interrupted when the app closed: Child (session:{child})"
        )),
        "{told}"
    );
    assert!(!told.contains(&stopped), "{told}");
    client
        .call(
            "launch.spawn",
            json!({"cwd":root.join("project"),"provider":"claude","transport":"stream",
                "resumeSessionId":launched,"message":"go on"}),
        )
        .await
        .unwrap();
    until("the launch carried the message", 30, async || {
        !read(&root, &launched, "go on").is_empty()
    })
    .await;
    let news = format!("- interrupted when the app closed: Other (session:{other})");
    assert!(read(&root, &launched, "go on")[0].contains(&news));
    // Nothing of it is told to a session with no children; its watch is.
    assert_eq!(say(&watcher, "and here?").await, "and here?");
    until("the watcher was told", 60, async || {
        !read(&root, &watcher, "crossed: interrupted when the app closed").is_empty()
    })
    .await;
    // Told once, and nobody but the user brings the child back.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(read(&root, &parent, &child).len(), 1);
    assert_eq!(read(&root, &launched, &other).len(), 1);
    assert_eq!(read(&root, &watcher, &child).len(), 1);
    assert_eq!(read(&root, &child, "").len(), 1);
    client.close();
    backend.shutdown().await.unwrap();
}
