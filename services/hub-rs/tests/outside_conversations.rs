#![cfg(unix)]
//! Conversations started with plain `claude` and `codex`, listed
//! (`sessions.outside`) and continued (`launch.continueOutside`) through the
//! real bus and the embedded engine with fake CLIs that, like the real ones,
//! append to the transcript they resume, and (Claude) delete old transcripts
//! at every start. The originals must keep their exact bytes and modification
//! time through all of it: continued, spoken to, closed before and after a
//! first message, resumed and deleted here, by CLIs that fail to start, and
//! across a restart of the hub.
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

const TEST: &str = "an_outside_conversation_is_continued_in_a_copy";
const CLAUDE: &str = "0197a1b2-0000-7000-8000-00000000000a";
const CODEX: &str = "0197a1b2-0000-7000-8000-00000000000b";
const GONE: &str = "0197a1b2-0000-7000-8000-00000000000c";
const SECOND: &str = "0197a1b2-0000-7000-8000-00000000000d";

#[test]
fn an_outside_conversation_is_continued_in_a_copy() {
    if let Some(root) = std::env::var_os("WKS_OUTSIDE_FIXTURE") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(PathBuf::from(root)));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    std::fs::create_dir(root.join("bin")).unwrap();
    std::fs::create_dir(root.join("home")).unwrap();
    let python = Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .scrub_host_authority()
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap();
    for (name, script) in [
        ("claude", include_str!("fixtures/fake_claude_outside.py")),
        ("codex", include_str!("fixtures/fake_codex_subagent.py")),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let binary = root.join("bin").join(name);
        std::fs::write(&binary, format!("#!{}\n{script}", python.trim())).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .process_group(0)
        .args(["--exact", &exact_name!(TEST), "--nocapture"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg"))
        .env("WKS_OUTSIDE_FIXTURE", &root)
        .env("WKS_LOCAL_SPAWN_FIXTURE", &root)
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
        "isolated outside-conversation fixture failed:\n{}\n{}",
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
    .unwrap_or_else(|_| panic!("outside-conversation fixture timed out: {phase}"));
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

/// The originals, and what they were before Workspacer saw them.
struct Originals(BTreeMap<PathBuf, (Vec<u8>, SystemTime)>);
impl Originals {
    fn write(&mut self, path: PathBuf, rows: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(&path, body).unwrap();
        // Long ago, so that any later touch shows.
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(
                SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000 + self.0.len() as u64, 123),
            )
            .unwrap();
        let now = Self::read(&path);
        self.0.insert(path, now);
    }
    fn read(path: &Path) -> (Vec<u8>, SystemTime) {
        (
            std::fs::read(path).unwrap(),
            std::fs::metadata(path).unwrap().modified().unwrap(),
        )
    }
    #[track_caller]
    fn unchanged(&self, after: &str) {
        for (path, before) in &self.0 {
            assert!(
                path.exists() && Self::read(path) == *before,
                "{after} changed {}",
                path.display()
            );
        }
    }
}

/// The files under `folder` that contain `text`, in their name or bytes.
fn naming(folder: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(naming(&path, text));
        } else if std::fs::read(&path).is_ok_and(|bytes| {
            bytes
                .windows(text.len())
                .any(|part| part == text.as_bytes())
        }) {
            found.push(path);
        }
    }
    found
}

struct Fixture {
    root: PathBuf,
    client: Client,
}
impl Fixture {
    async fn listed(&self) -> Vec<String> {
        let reply = self
            .client
            .call("sessions.outside", json!({}))
            .await
            .unwrap();
        reply["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    }
    async fn resume(&self, provider: &str, id: &str) -> Result<String, String> {
        self.client
            .call(
                "launch.continueOutside",
                json!({"provider": provider, "id": id}),
            )
            .await
            .map(|receipt| receipt["sessionId"].as_str().unwrap().to_owned())
            .map_err(|error| error.to_string())
    }
    async fn conversation(&self, id: &str) -> String {
        self.client
            .call("sessions.conversation", json!({"sessionId": id}))
            .await
            .map(|reply| reply["items"].to_string())
            .unwrap_or_default()
    }
    async fn says(&self, id: &str, text: &str) {
        for _ in 0..1500 {
            if self.conversation(id).await.contains(text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let row = self
            .client
            .call("sessions.snapshot", json!({"sessionId": id}))
            .await;
        panic!(
            "{id} never said {text:?}\n{}\n{row:?}\n{:#?}",
            self.conversation(id).await,
            self.launches()
        );
    }
    async fn stop(&self, id: &str) {
        self.client
            .call(
                "sessions.signal",
                json!({"sessionId": id, "signal": "SIGTERM"}),
            )
            .await
            .unwrap();
        until("stopped", async || {
            self.client
                .call("sessions.snapshot", json!({"sessionId": id}))
                .await
                .is_ok_and(|row| row["mode"] == "stopped")
                || !self.runs(id).await
        })
        .await;
    }
    async fn runs(&self, id: &str) -> bool {
        self.client
            .call("sessions.snapshots", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                (row["session_id"] == id || row["sessionId"] == id) && row["mode"] != "stopped"
            })
    }
    /// Resume `id` here with a message.
    async fn send(&self, id: &str, message: &str) -> Result<Value, String> {
        self.client
            .call(
                "launch.spawn",
                json!({"resumeSessionId": id, "message": message}),
            )
            .await
            .map_err(|error| error.to_string())
    }
    /// The session's row once its agent has failed to start, and why.
    async fn failed(&self, id: &str) -> String {
        let mut why = String::new();
        until("failed start", async || {
            let rows = self
                .client
                .call("sessions.snapshots", json!({}))
                .await
                .unwrap();
            why = rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["session_id"] == id || row["sessionId"] == id)
                .find_map(|row| row["startFailed"].as_str().or(row["start_failed"].as_str()))
                .unwrap_or_default()
                .to_owned();
            !why.is_empty()
        })
        .await;
        why
    }
    /// The threads Codex was given turns in.
    fn turns(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("codex-turns.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let turn: Value = serde_json::from_str(line).unwrap();
                turn["threadId"].as_str().unwrap().to_owned()
            })
            .collect()
    }
    /// The argv of each Claude launch so far.
    fn launches(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("claude-launches.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let launch: Value = serde_json::from_str(line).unwrap();
                launch["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }
}

async fn run(root: PathBuf) {
    let project = root.join("my.project");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(
            json!({"agents":{"binaries":{
                "claude":root.join("bin/claude"),"codex":root.join("bin/codex")}}}),
            true,
        )
        .unwrap();
    let mut originals = Originals(BTreeMap::new());
    let folder = |cwd: &Path| {
        let name: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        root.join("home/.claude/projects").join(name)
    };
    let claude = |id: &str, cwd: &Path| {
        vec![
            json!({"type":"user","uuid":"u1","parentUuid":null,"cwd":cwd,"sessionId":id,"entrypoint":"cli","message":{"role":"user","content":"plan the webhook retry"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","cwd":cwd,"sessionId":id,"entrypoint":"cli","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Backoff it is."}]}}),
        ]
    };
    // A second account, whose launches bring a settings file of their own.
    let second = root.join("second");
    std::fs::create_dir(&second).unwrap();
    let own = root.join("second-settings.json");
    std::fs::write(&own, r#"{"env":{"FIXTURE":"only-in-the-file"}}"#).unwrap();
    std::fs::write(
        root.join("config/claude-profiles.json"),
        json!({"profiles":[
            {"id":"default","name":"Default","isDefault":true},
            {"id":"work","name":"Work","configDir":second,"extraArgs":["--settings",own]}]})
        .to_string(),
    )
    .unwrap();
    let gone = root.join("gone");
    let original = folder(&project).join(format!("{CLAUDE}.jsonl"));
    originals.write(original.clone(), &claude(CLAUDE, &project));
    originals.write(
        folder(&gone).join(format!("{GONE}.jsonl")),
        &claude(GONE, &gone),
    );
    originals.write(
        second
            .join("projects")
            .join(folder(&project).file_name().unwrap())
            .join(format!("{SECOND}.jsonl")),
        &claude(SECOND, &project),
    );
    let text = |role: &str, kind: &str, text: &str| json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":kind,"text":text}]}});
    originals.write(
        root.join("home/.codex/sessions/2026/01/02").join(format!(
            "rollout-2026-01-02T03-04-05-{CODEX}.jsonl"
        )),
        &[
            json!({"type":"session_meta","payload":{"id":CODEX,"cwd":project,"originator":"codex_cli_rs","source":"cli"}}),
            text("user", "input_text", "<environment_context>x</environment_context>"),
            text("user", "input_text", "name the parser"),
            text("assistant", "output_text", "Call it Reader."),
        ],
    );

    let backend = start(&root).await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let fixture = Fixture {
        client: Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
            .await
            .unwrap(),
        root: root.clone(),
    };
    assert_eq!(fixture.listed().await, [CODEX, SECOND, GONE, CLAUDE]);
    originals.unchanged("listing");

    // Claude: the history is there at once, the agent is started on a copy.
    let copy = fixture.resume("claude", CLAUDE).await.unwrap();
    assert_ne!(copy, CLAUDE);
    fixture.says(&copy, "Backoff it is.").await;
    until("first launch", async || fixture.launches().len() == 1).await;
    let forked = format!("--resume {CLAUDE} --fork-session --session-id {copy}");
    assert!(fixture.launches()[0].contains(&forked));
    let row = fixture
        .client
        .call("sessions.snapshot", json!({"sessionId": copy}))
        .await
        .unwrap();
    assert_eq!(row["cwd"], json!(project), "{row}");
    originals.unchanged("continuing with Claude");
    // It is an ordinary session now.
    assert_eq!(fixture.listed().await, [CODEX, SECOND, GONE]);
    // There is nothing of its own to fork yet.
    let refused = fixture
        .client
        .call("launch.fork", json!({"sessionId": copy}))
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("send it a message"), "{refused}");
    originals.unchanged("a refused fork of the copy");

    // Closed before anything was said: the copy has no transcript to resume,
    // so its next message copies the original again.
    fixture.stop(&copy).await;
    fixture
        .client
        .call(
            "launch.spawn",
            json!({"resumeSessionId": copy, "message": "and the tests?"}),
        )
        .await
        .unwrap();
    fixture.says(&copy, "I remember 2 rows").await;
    assert!(fixture.launches()[1].contains(&forked));
    assert!(folder(&project).join(format!("{copy}.jsonl")).exists());
    originals.unchanged("the first message");
    // From here on it is resumed under its own id.
    fixture.stop(&copy).await;
    fixture
        .client
        .call(
            "launch.spawn",
            json!({"resumeSessionId": copy, "message": "go on"}),
        )
        .await
        .unwrap();
    fixture.says(&copy, "I remember 4 rows").await;
    let last = fixture.launches().pop().unwrap();
    assert!(last.contains(&format!("--resume {copy}")) && !last.contains("--fork-session"));
    originals.unchanged("resuming the copy");

    // In a terminal, with settings that keep the originals.
    fixture.stop(&copy).await;
    let before = fixture.launches().len();
    fixture
        .client
        .call(
            "launch.spawn",
            json!({"resumeSessionId": copy, "transport": "pty"}),
        )
        .await
        .unwrap();
    until("terminal launch", async || {
        fixture.launches().len() > before
    })
    .await;
    let last = fixture.launches().pop().unwrap();
    assert!(last.contains(&format!("--resume {copy}")) && !last.contains("--print"));
    let settings = last.split("--settings ").nth(1).unwrap();
    let settings = settings.split(' ').next().unwrap();
    let settings: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert_eq!(settings["cleanupPeriodDays"], 36_500);
    originals.unchanged("resuming the copy in a terminal");

    // Codex: a thread of its own, and a turn that goes to it.
    let thread = fixture.resume("codex", CODEX).await.unwrap();
    fixture.says(&thread, "Call it Reader.").await;
    assert!(
        !fixture
            .conversation(&thread)
            .await
            .contains("environment_context")
    );
    fixture
        .client
        .call(
            "sessions.sendMessage",
            json!({"sessionId": thread, "text": "shorter?"}),
        )
        .await
        .unwrap();
    until("codex turn", async || fixture.turns().len() == 1).await;
    assert_ne!(fixture.turns()[0], CODEX);
    originals.unchanged("continuing with Codex");
    // Stopped and gone on with: still that thread.
    fixture.stop(&thread).await;
    fixture.send(&thread, "and in French?").await.unwrap();
    until("second codex turn", async || fixture.turns().len() == 2).await;
    assert_eq!(fixture.turns()[0], fixture.turns()[1]);
    // Codex gives a copy the access its original had, so each says its own.
    let log = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    let forked: Value = serde_json::from_str(log("codex-forks.jsonl").trim()).unwrap();
    assert_eq!(forked["sandbox"], "workspace-write", "{forked}");
    assert_eq!(forked["approvalPolicy"], "on-request", "{forked}");
    for turn in log("codex-turns.jsonl").lines() {
        let turn: Value = serde_json::from_str(turn).unwrap();
        assert_eq!(turn["sandboxPolicy"]["type"], "workspaceWrite", "{turn}");
    }
    originals.unchanged("resuming the Codex copy");
    assert_eq!(fixture.listed().await, [SECOND, GONE]);

    // On its own account, with what that account's launches bring.
    let other = fixture.resume("claude", SECOND).await.unwrap();
    fixture.says(&other, "Backoff it is.").await;
    fixture
        .client
        .call(
            "sessions.sendMessage",
            json!({"sessionId": other, "text": "and here?"}),
        )
        .await
        .unwrap();
    fixture.says(&other, "I remember 2 rows").await;
    let launch = fixture
        .launches()
        .into_iter()
        .rfind(|launch| launch.contains(&other))
        .unwrap();
    assert!(launch.contains("claude-settings-") && !launch.contains("only-in-the-file"));
    originals.unchanged("continuing on the second account");
    // Its settings cannot be read any more: nothing runs without them.
    fixture.stop(&other).await;
    let settings = std::fs::read(&own).unwrap();
    std::fs::write(&own, "{ not json").unwrap();
    let before = fixture.launches().len();
    let refused = fixture.send(&other, "go on").await.unwrap_err();
    assert!(refused.contains("could not be kept safe"), "{refused}");
    assert_eq!(fixture.launches().len(), before);
    std::fs::write(&own, settings).unwrap();
    originals.unchanged("settings that cannot be read");

    // The folder it ran in is gone, or the id is nothing to continue.
    let refused = fixture.resume("claude", GONE).await.unwrap_err();
    assert!(refused.contains("no longer exists"), "{refused}");
    let refused = fixture.resume("claude", CODEX).await.unwrap_err();
    assert!(refused.contains("not found"), "{refused}");
    let refused = fixture.resume("claude", &copy).await.unwrap_err();
    assert!(refused.contains("already a session here"), "{refused}");
    assert!(fixture.resume("copilot", CLAUDE).await.is_err());

    // Deleting the copy from History leaves the original, which is back.
    fixture.stop(&copy).await;
    until("deleted", async || {
        fixture
            .client
            .call("sessions.forget", json!({"sessionId": copy}))
            .await
            .is_ok()
    })
    .await;
    originals.unchanged("deleting the copy");
    // Its launch says nothing now but that there was one.
    let launches = std::fs::read(root.join("data/agent-launches.json")).unwrap();
    let launches: Value = serde_json::from_slice(&launches).unwrap();
    assert_eq!(launches[&copy]["metadata"], json!({"forgotten": true}));
    // Two files remember its id, so that neither starts over with it.
    until("only its id is remembered", async || {
        let mut left = naming(&root.join("data"), &copy);
        left.extend(naming(&root.join("config"), &copy));
        left.iter().all(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name == "agent-launches.json" || name.starts_with("headless-analytics.sqlite")
        })
    })
    .await;
    let again = fixture
        .client
        .call("sessions.forget", json!({"sessionId": copy}))
        .await
        .unwrap_err()
        .to_string();
    assert!(again.contains("History has no session"), "{again}");
    // Its id is taken for good, and there is nothing to fork.
    for (method, params, why) in [
        (
            "launch.spawn",
            json!({"sessionId": copy, "cwd": project, "provider": "claude"}),
            "already in use",
        ),
        (
            "launch.fork",
            json!({"sessionId": copy}),
            "no launch record",
        ),
        (
            "launch.spawn",
            json!({"resumeSessionId": copy, "message": "go on"}),
            "was deleted from History",
        ),
        (
            "launch.spawn",
            json!({"resumeSessionId": copy, "cwd": project, "provider": "claude", "message": "go on"}),
            "was deleted from History",
        ),
        (
            "launch.spawn",
            json!({"resumeSessionId": uuid::Uuid::new_v4().to_string(), "provider": "claude"}),
            "does not know this session",
        ),
    ] {
        let refused = fixture.client.call(method, params).await.unwrap_err();
        assert!(refused.to_string().contains(why), "{method}: {refused}");
    }
    assert_eq!(fixture.listed().await, [GONE, CLAUDE]);

    // A Claude too old to copy: the session says so, and the original is
    // still there to try again.
    std::fs::write(root.join("claude-cannot-fork"), "").unwrap();
    let old = fixture.resume("claude", CLAUDE).await.unwrap();
    let why = fixture.failed(&old).await;
    assert!(
        why.contains("Update Claude Code, then try again. The original was not changed."),
        "{why}"
    );
    assert!(fixture.listed().await.contains(&CLAUDE.to_owned()));
    originals.unchanged("a Claude that cannot copy");
    std::fs::remove_file(root.join("claude-cannot-fork")).unwrap();
    fixture.send(&old, "now then").await.unwrap();
    fixture.says(&old, "I remember 2 rows").await;
    originals.unchanged("trying again");

    // One that dies with the message, before writing it down.
    let dying = fixture.resume("claude", CLAUDE).await.unwrap();
    fixture.says(&dying, "Backoff it is.").await;
    std::fs::write(root.join("claude-dies"), "").unwrap();
    fixture
        .client
        .call(
            "sessions.sendMessage",
            json!({"sessionId": dying, "text": "hello?"}),
        )
        .await
        .unwrap();
    assert!(fixture.failed(&dying).await.contains("out of memory"));
    std::fs::remove_file(root.join("claude-dies")).unwrap();
    fixture.send(&dying, "hello again").await.unwrap();
    fixture.says(&dying, "I remember 2 rows").await;
    originals.unchanged("a start that failed with a message");

    // The hub restarts before anything was said.
    let waiting = fixture.resume("claude", CLAUDE).await.unwrap();
    fixture.says(&waiting, "Backoff it is.").await;
    fixture.client.close();
    backend.shutdown().await.unwrap();
    let backend = start(&root).await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let fixture = Fixture {
        client: Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
            .await
            .unwrap(),
        root: root.clone(),
    };
    if fixture.runs(&waiting).await {
        fixture.says(&waiting, "Backoff it is.").await;
    }
    fixture.send(&waiting, "still there?").await.unwrap();
    fixture.says(&waiting, "I remember 2 rows").await;
    assert!(
        fixture
            .conversation(&waiting)
            .await
            .contains("Backoff it is.")
    );
    originals.unchanged("a restart before the first message");

    // A Codex too old to copy says so, and nothing is resumed in its place.
    std::fs::write(root.join("codex-cannot-fork"), "").unwrap();
    let failed = fixture.resume("codex", CODEX).await.unwrap();
    fixture.says(&failed, "Update Codex").await;
    originals.unchanged("a Codex that cannot copy");
    std::fs::remove_file(root.join("codex-cannot-fork")).unwrap();
    // Nor is one listened to that would go on in the original.
    std::fs::write(root.join("codex-names-source"), "").unwrap();
    let failed = fixture.resume("codex", CODEX).await.unwrap();
    fixture
        .client
        .call(
            "sessions.sendMessage",
            json!({"sessionId": failed, "text": "hello"}),
        )
        .await
        .unwrap();
    fixture.says(&failed, "Update Codex").await;
    assert_eq!(fixture.turns().len(), 2);
    originals.unchanged("a Codex that names the original");

    // Gone on with in its terminal since: worth listing again.
    let again = fixture.resume("claude", CLAUDE).await.unwrap();
    fixture.says(&again, "Backoff it is.").await;
    assert!(!fixture.listed().await.contains(&CLAUDE.to_owned()));
    std::fs::File::options()
        .write(true)
        .open(&original)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    assert!(fixture.listed().await.contains(&CLAUDE.to_owned()));

    // Cleared, it goes on in a file with another id, which is this session's
    // too: also once it is deleted.
    let files = || std::fs::read_dir(folder(&project)).unwrap().count();
    let before = (files(), fixture.listed().await);
    for text in ["/clear", "from here on"] {
        let message = json!({"sessionId": again, "text": text});
        let sent = fixture.client.call("sessions.sendMessage", message);
        sent.await.unwrap();
    }
    fixture.says(&again, "I remember 0 rows").await;
    fixture.stop(&again).await;
    assert_eq!(
        (files(), fixture.listed().await),
        (before.0 + 1, before.1.clone())
    );
    until("deleted", async || {
        let target = json!({"sessionId": again});
        fixture.client.call("sessions.forget", target).await.is_ok()
    })
    .await;
    assert_eq!((files(), fixture.listed().await), (before.0 + 1, before.1));
    fixture.client.close();
    backend.shutdown().await.unwrap();
}
