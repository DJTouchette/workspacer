#![cfg(target_os = "linux")]
//! A client's resume pre-warms go with its bus connection, end to end: a
//! real hub with its embedded engine serves the bus, two clients connect
//! over the wire and each pre-warms a resume (a deterministic fake Claude
//! stream CLI, never a model call), and closing one connection stops that
//! client's pre-warmed CLI while the other client's stays up and is the one
//! its launch adopts.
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

const TEST: &str = "closing_a_connection_discards_its_prewarm_and_spares_a_live_peers";

#[test]
fn closing_a_connection_discards_its_prewarm_and_spares_a_live_peers() {
    if let Some(root) = std::env::var_os("WKS_PREWARM_FIXTURE") {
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
            include_str!("fixtures/fake_claude_prewarm.py")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Its own process group, so a hung run takes its CLIs down with it.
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
        .env("WKS_PREWARM_FIXTURE", root.path())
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
        "isolated pre-warm disconnect fixture failed:\n{}\n{}",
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
    .unwrap_or_else(|_| panic!("pre-warm disconnect fixture timed out: {phase}"));
}

/// Every fake CLI started so far: (pid, argv).
fn processes(root: &Path) -> Vec<(i32, Vec<String>)> {
    let Ok(entries) = std::fs::read_dir(root.join("procs")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|record| {
            let argv = record["argv"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            (record["pid"].as_i64().unwrap() as i32, argv)
        })
        .collect()
}

/// The pids of the CLIs started to resume `session`.
fn resumes_of(root: &Path, session: &str) -> Vec<i32> {
    processes(root)
        .into_iter()
        .filter(|(_, argv)| {
            argv.windows(2)
                .any(|w| w[0] == "--resume" && w[1] == session)
        })
        .map(|(pid, _)| pid)
        .collect()
}

/// Running: present and not a zombie awaiting its parent's reap.
fn running(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next().map(|s| s != "Z"))
        })
        .unwrap_or(false)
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

fn resume(project: &Path, session: &str) -> Value {
    json!({"cwd":project,"provider":"claude","transport":"stream","resumeSessionId":session})
}

async fn run(root: PathBuf) {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(
            json!({
                "agents":{"binaries":{"claude":root.join("bin/claude")}},
                "claude":{"transport":"stream","defaultModel":"sonnet"},
                "sessions":{"prewarmResume":true}}),
            true,
        )
        .unwrap();
    let backend = start(&root).await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let bus = format!("ws://{address}/bus");
    let leaving = Client::connect_remote(&bus, "fixture-owner").await.unwrap();
    let staying = Client::connect_remote(&bus, "fixture-owner").await.unwrap();

    // Each client pre-warms its own resume over the wire.
    for (client, session) in [(&leaving, "leaving"), (&staying, "staying")] {
        let answer = client
            .call("launch.prewarm", resume(&project, session))
            .await
            .unwrap();
        assert_eq!(answer, json!({"prewarmed": true}), "{session}");
    }
    until("both pre-warmed CLIs running", async || {
        resumes_of(&root, "leaving").len() == 1 && resumes_of(&root, "staying").len() == 1
    })
    .await;
    let (left, stayed) = (
        resumes_of(&root, "leaving")[0],
        resumes_of(&root, "staying")[0],
    );
    assert!(running(left) && running(stayed));

    // The first client's connection closes: its pre-warm is discarded and
    // its CLI stopped, long before the pre-warm's own expiry.
    leaving.close();
    until("the closed connection's pre-warm stopped", async || {
        !running(left)
    })
    .await;
    // The live peer's survives the other's close...
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(running(stayed), "a live peer's pre-warm survives");
    assert_eq!(resumes_of(&root, "staying"), [stayed]);

    // ...and is what its launch adopts: the message reaches that same CLI,
    // and no second one starts.
    let receipt = staying
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"claude","transport":"stream",
                   "resumeSessionId":"staying","message":"carry on"}),
        )
        .await
        .unwrap();
    assert_eq!(receipt["sessionId"], "staying", "{receipt}");
    let received = root.join("received-staying.jsonl");
    // The file is there before its first line is: wait for the whole line.
    let mut lines = String::new();
    until("the adopted CLI got the message", async || {
        lines = std::fs::read_to_string(&received).unwrap_or_default();
        lines.contains('\n')
    })
    .await;
    let got: Value = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
    assert_eq!(got["pid"], json!(stayed), "the pre-warmed CLI was adopted");
    assert_eq!(resumes_of(&root, "staying"), [stayed]);
    // The closed client's resume never started again.
    assert_eq!(resumes_of(&root, "leaving"), [left]);

    staying.close();
    backend.shutdown().await.unwrap();
}
