#![cfg(unix)]
//! A session paused for idleness still hears from the fleet: its child's
//! finish, a watch it armed and a child's progress note each bring it back,
//! once, through the real delivery path (the bus, the embedded engine and a
//! fake Claude stream CLI; no model calls) with the shortest idle shutdown a
//! user can set. It takes a little over a minute: the engine looks for idle
//! sessions once a minute.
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

const TEST: &str = "a_paused_session_is_told_what_it_waits_for";

#[test]
fn a_paused_session_is_told_what_it_waits_for() {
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

async fn run(root: PathBuf) {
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
    let spawn = async |label: &str, parent: &str, message: &str| {
        let spawned = client
            .call(
                "launch.spawn",
                json!({"cwd":project,"provider":"claude","transport":"stream","label":label,
                    "parentSessionId":parent,"message":message}),
            )
            .await
            .unwrap();
        let id = spawned["sessionId"].as_str().unwrap().to_owned();
        until(&format!("{label} read its task"), 30, async || {
            !read(&root, &id, message).is_empty()
        })
        .await;
        id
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
