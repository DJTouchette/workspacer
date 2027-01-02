#![cfg(unix)]
//! The CLI's agent commands from end to end: the real binary, a real
//! background hub with its engine, and a fake Claude CLI (no model calls).
use serde_json::Value;
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const FAILED: i32 = 1;
const USAGE: i32 = 2;
const NO_HUB: i32 = 3;
const NEEDS_YOU: i32 = 4;
const TIMED_OUT: i32 = 124;

pub(super) struct Ran {
    code: i32,
    out: String,
    err: String,
}
impl Ran {
    #[track_caller]
    pub(super) fn is(self, code: i32) -> Self {
        assert_eq!(self.code, code, "out: {}\nerr: {}", self.out, self.err);
        self
    }
    #[track_caller]
    fn says(self, text: &str) -> Self {
        assert!(
            self.err.contains(text) || self.out.contains(text),
            "no {text:?} in\nout: {}\nerr: {}",
            self.out,
            self.err
        );
        self
    }
    pub(super) fn json(&self) -> Value {
        serde_json::from_str(&self.out).unwrap_or_else(|e| panic!("{e}: {}", self.out))
    }
    fn id(&self) -> String {
        self.out.trim().to_owned()
    }
}
/// A machine of its own: home, project, and no hub yet.
pub(super) struct Machine {
    root: tempfile::TempDir,
}
impl Machine {
    pub(super) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["bin", "home/.claude", "project", "plain"] {
            std::fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        let python = Command::new("python3")
            .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
            .output()
            .unwrap();
        let python = String::from_utf8(python.stdout).unwrap();
        let claude = root.path().join("bin/claude");
        std::fs::write(
            &claude,
            format!(
                "#!{}\n{}",
                python.trim(),
                include_str!("fixtures/fake_claude_cli_session.py")
            ),
        )
        .unwrap();
        use std::os::unix::fs::{PermissionsExt, symlink};
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(
            env!("CARGO_BIN_EXE_workspacer-rust"),
            root.path().join("bin/workspacer"),
        )
        .unwrap();
        let machine = Self { root };
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "fixture@example.invalid"],
            &["config", "user.name", "Fixture"],
            &["commit", "-q", "--allow-empty", "-m", "start"],
        ] {
            let mut git = Command::new("git");
            machine.environment(&mut git);
            assert!(
                git.current_dir(machine.path("project"))
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        machine
    }
    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    fn config(&self) -> PathBuf {
        self.path("xdg/workspacer")
    }
    /// The desktop app's folder. A Mac has one place for it and does not read
    /// `XDG_DATA_HOME`.
    fn desktop_config(&self) -> PathBuf {
        let data = if cfg!(target_os = "macos") {
            "home/Library/Application Support"
        } else {
            "data"
        };
        self.path(data).join("Workspacer Native/config")
    }
    pub(super) fn environment(&self, command: &mut Command) {
        command
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("xdg"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("WORKSPACER_USAGE_POLL_ON_BOOT", "0");
    }
    fn with_input(&self, args: &[&str], input: &str) -> Ran {
        let mut command = Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
        self.environment(&mut command);
        let mut child = command
            .current_dir(self.path("project"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that takes no input may be gone already.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let output = child.wait_with_output().unwrap();
        Ran {
            code: output.status.code().unwrap_or(-1),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }
    pub(super) fn cli(&self, args: &[&str]) -> Ran {
        self.with_input(args, "")
    }
    /// The background hub, on ports of its own.
    pub(super) fn serve(&self) -> Ran {
        self.serve_with(&[])
    }
    fn bus(&self) -> String {
        let recorded = read(&self.config().join("background-hub.json"));
        serde_json::from_str::<Value>(&recorded).unwrap()["busUrl"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn token(&self) -> String {
        read(&self.config().join("remote-token")).trim().to_owned()
    }
    /// Another process may take a free port before the hub does, so then it
    /// is started on others.
    fn serve_with(&self, more: &[&str]) -> Ran {
        for _ in 0..5 {
            let ran = self.serve_once(more);
            if ran.code == 0 || !ran.err.contains("Address already in use") {
                return ran;
            }
        }
        self.serve_once(more)
    }
    fn serve_once(&self, more: &[&str]) -> Ran {
        let port = || {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port().to_string()
        };
        let (api, hook) = (port(), port());
        let database = self.path("engine.sqlite");
        let args = [
            "serve",
            "--detach",
            "--hub-port",
            "0",
            "--mcp-port",
            "0",
            "--claudemon-api-port",
            &api,
            "--claudemon-hook-port",
            &hook,
            "--claudemon-db-path",
            database.to_str().unwrap(),
        ];
        self.cli(&[&args, more].concat())
    }
    pub(super) fn state(&self, agent: &str) -> String {
        let rows = self.cli(&["ps", "--all", "--json"]).is(0).json();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["shortId"] == agent || row["label"] == agent)
            .map_or("absent", |row| row["state"].as_str().unwrap())
            .to_owned()
    }
}
impl Drop for Machine {
    fn drop(&mut self) {
        // The hub outlives the command that started it, so not this test.
        let _ = self.cli(&["shutdown", "--force"]);
    }
}
fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn agents_run_from_the_command_line_without_an_app() {
    let machine = Machine::new();
    let cli = |args: &[&str]| machine.cli(args);
    let config = machine.config();

    // Nothing runs, and nothing was asked to start.
    cli(&["shutdown"]).is(NO_HUB).says("no background hub");
    cli(&["run"]).is(USAGE).says("prompt");
    cli(&[
        "run",
        "--provider",
        "codex",
        "--permission-mode",
        "plan",
        "x",
    ])
    .is(USAGE);
    assert!(!config.exists(), "a refused command left state behind");

    // The hub returns once it is ready, and starts once.
    machine.serve().is(0).says("started");
    machine.serve().is(0).says("already running");
    let log = read(&config.join("background-hub.log"));
    let token = read(&config.join("remote-token"));
    assert!(!log.contains(token.trim()), "the credential is in the log");
    assert!(!log.contains("STATE LOSS"), "{log}");

    // Walk away, or wait.
    cli(&["run", "--cwd", "/no/such/directory", "x"]).is(USAGE);
    let first = cli(&["run", "--name", "First", "hello"]).is(0);
    let id = first.id();
    assert_eq!(id.len(), 8, "stdout is the id alone: {:?}", first.out);
    let done = cli(&["run", "--wait", "--json", "hi", "there"])
        .is(0)
        .json();
    assert_eq!(done["reply"], "echo: hi there");
    assert_eq!(done["outcome"], "finished");
    let piped = machine
        .with_input(&["run", "--wait", "summarise", "-"], "a\nb\n")
        .is(0);
    assert_eq!(piped.out, "echo: summarise\n\na\nb\n");
    let followed = cli(&["run", "--follow", "follow me"]).is(0);
    assert_eq!(followed.out, "> follow me\n\necho: follow me\n");

    // Read and message it, by name or id.
    cli(&["wait", "first"]).is(0).says("finished");
    assert_eq!(cli(&["logs", &id, "--last"]).is(0).out, "echo: hello\n");
    let sent = cli(&["send", "FIRST", "--wait", "again"]).is(0);
    assert_eq!(sent.out, "echo: again\n");
    assert_eq!(
        cli(&["logs", "first"]).is(0).out,
        "> hello\n\necho: hello\n\n> again\n\necho: again\n"
    );
    assert_eq!(
        cli(&["logs", "first", "--json"]).is(0).out.lines().count(),
        4
    );
    // Sent while another message is answered, it waits for its own answer.
    cli(&["send", "first", "slow", "one"]).is(0);
    let second = cli(&["send", "first", "--wait", "slow", "two"]).is(0);
    assert!(second.out.ends_with("echo: slow two\n"), "{}", second.out);
    // From its last entries on, each is printed once.
    cli(&["send", "first", "slow", "three"]).is(0);
    let followed = cli(&["logs", "first", "--follow", "--json", "--tail", "2"]).is(0);
    let entries = followed.out.lines().collect::<Vec<_>>();
    assert!(
        matches!(entries[..], [two, _, three] if two.contains("echo: slow two") && three.contains("echo: slow three")),
        "{entries:#?}"
    );
    cli(&["logs", "nobody"]).is(FAILED).says("no agent called");
    cli(&["approve", "first"]).is(FAILED).says("not waiting");

    // What waits for the user says so, and is settled from here.
    cli(&["run", "--name", "ship", "--wait", "approve it"])
        .is(NEEDS_YOU)
        .says("Bash: make release");
    assert_eq!(machine.state("ship"), "needs-approval");
    cli(&["answer", "ship", "1"]).is(FAILED).says("approve");
    cli(&["approve", "ship", "--always"]).is(USAGE);
    cli(&["approve", "ship"]).is(0).says("make release");
    cli(&["wait", "ship"]).is(0);
    cli(&["logs", "ship", "--last"]).is(0).says("\"allow\"");
    cli(&["send", "ship", "--wait", "approve again"]).is(NEEDS_YOU);
    cli(&["deny", "ship", "not", "today"]).is(0);
    cli(&["wait", "ship"]).is(0);
    cli(&["logs", "ship", "--last"]).is(0).says("not today");
    cli(&["run", "--name", "poll", "--wait", "ask me"])
        .is(NEEDS_YOU)
        .says("2. Blue");
    cli(&["answer", "poll", "3"]).is(USAGE);
    cli(&["answer", "poll", "2"]).is(0);
    cli(&["wait", "poll"]).is(0);
    cli(&["logs", "poll", "--last"]).is(0).says("Blue");

    // Trouble has an exit code.
    cli(&["run", "--name", "bad", "--wait", "fail now"])
        .is(FAILED)
        .says("on holiday");
    cli(&["logs", "bad", "--last"])
        .is(0)
        .says("last turn failed: the model is on holiday");
    cli(&["run", "--name", "slow", "hang"]).is(0);
    cli(&["wait", "slow", "--timeout", "1s"]).is(TIMED_OUT);
    cli(&["wait", "first", "bad", "slow", "--timeout", "1s"]).is(FAILED);
    cli(&["shutdown"]).is(FAILED).says("slow");
    cli(&["stop", "slow", "--interrupt"]).is(0);
    cli(&["wait", "slow"]).is(FAILED).says("stopped");
    cli(&["stop", "nobody", "slow"]).is(FAILED);
    assert_eq!(machine.state("slow"), "stopped", "one bad name stops none");
    cli(&["stop", "slow", "bad"]).is(0);
    assert_eq!(machine.state("slow"), "ended");
    cli(&["send", "slow", "hi"])
        .is(FAILED)
        .says("workspacer resume");
    cli(&["resume", "first"]).is(FAILED).says("is running");
    let back = cli(&["resume", "slow", "--wait", "and", "now"]).is(0);
    assert_eq!(back.out, "echo: and now\n");
    cli(&["stop", "slow"]).is(0);
    // A name used again means the one that runs, then the newest.
    let old = cli(&["run", "--name", "again", "--wait", "one"]).is(0);
    assert_eq!(old.out, "echo: one\n");
    cli(&["run", "--name", "Again", "--wait", "two"])
        .is(0)
        .says("is also the name of");
    assert_eq!(cli(&["logs", "again", "--last"]).is(0).out, "echo: two\n");
    cli(&["stop", "again"]).is(0);
    assert_eq!(cli(&["logs", "again", "--last"]).is(0).out, "echo: one\n");
    cli(&["stop", "again"]).is(0);

    // A worktree each, or no agent.
    let tree = cli(&[
        "run",
        "--worktree",
        "--name",
        "tree",
        "--wait",
        "--json",
        "x",
    ])
    .is(0)
    .json();
    assert_eq!(tree["worktree"]["allocated"], true);
    assert!(
        Path::new(tree["cwd"].as_str().unwrap())
            .join(".git")
            .exists()
    );
    assert!(tree["worktree"]["base"]["commit"].is_string(), "{tree}");
    cli(&["run", "--base", "main", "x"]).is(USAGE);
    cli(&[
        "run",
        "--worktree",
        "--base",
        "HEAD",
        "--name",
        "based",
        "--wait",
        "x",
    ])
    .is(0)
    .says("Starting from ");
    let plain = machine.path("plain");
    let before = cli(&["ps", "--all", "--json"])
        .json()
        .as_array()
        .unwrap()
        .len();
    cli(&["run", "--worktree", "--cwd", plain.to_str().unwrap(), "x"])
        .is(FAILED)
        .says("no worktree could be made");
    cli(&["run", "--worktree", "--base", "no-such-branch", "x"])
        .is(FAILED)
        .says("no-such-branch");
    let after = cli(&["ps", "--all", "--json"])
        .json()
        .as_array()
        .unwrap()
        .len();
    assert_eq!(before, after);

    // Somebody else's hub, and somebody else's credential.
    let url = serde_json::from_str::<Value>(&read(&config.join("background-hub.json"))).unwrap()
        ["busUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    cli(&["ps", "--hub", &url, "--token", "wrong"])
        .is(NO_HUB)
        .says("refused");
    cli(&["ps", "--hub", &url, "--token", token.trim()]).is(0);
    cli(&["ps", "--hub", "ws://127.0.0.1:1"]).is(NO_HUB);

    // An agent uses the same commands, as itself.
    let agent = cli(&[
        "run",
        "--name",
        "boss",
        "--wait",
        "cli workspacer run --name kid --wait hello && workspacer send boss hi",
    ])
    .is(0);
    // The hub's word that kid finished can start another turn before the look:
    // what is printed is still the answer to this prompt.
    assert!(agent.out.contains("echo: hello"), "{}", agent.out);
    assert!(agent.out.contains("cannot message itself"), "{}", agent.out);
    let rows = cli(&["ps", "--json"]).is(0).json();
    let find = |name: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["label"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(find("kid")["parentSessionId"], find("boss")["sessionId"]);
    // The hub tells an agent when one it started has finished, which is a turn
    // of its own: its reply would hide the next one from --wait, and closing
    // now would rightly say that it is still at work.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !cli(&["logs", "boss"])
        .is(0)
        .out
        .contains("echo: [fleet] Worker finished")
    {
        assert!(Instant::now() < deadline, "boss never heard that kid ended");
        std::thread::sleep(Duration::from_millis(100));
    }
    cli(&["wait", "boss"]).is(0);
    cli(&["send", "boss", "--wait", "cli workspacer shutdown --force"])
        .is(0)
        .says("not available inside an agent's session");

    // Closing pauses, and the user's next message resumes.
    cli(&["shutdown"]).is(0).says("stopped");
    // Whatever else runs on this machine, it is not this one's.
    cli(&["ps"]).is(NO_HUB);
    machine.serve().is(0).says("started");
    assert_eq!(machine.state("First"), "paused");
    assert_eq!(machine.state("slow"), "ended");
    cli(&["send", "first", "--wait", "back"])
        .is(0)
        .says("echo: back");
    cli(&["shutdown"]).is(0);

    // A paused one can be ended without starting it, and started again.
    machine.serve().is(0);
    assert_eq!(machine.state("ship"), "paused");
    cli(&["stop", "ship"]).is(0).says("stopped");
    assert_eq!(machine.state("ship"), "ended");
    cli(&["send", "ship", "hi"]).is(FAILED).says("has ended");
    cli(&["resume", "ship"]).is(0).says("Resumed");
    cli(&["send", "ship", "--wait", "here"])
        .is(0)
        .says("echo: here");
    cli(&["shutdown"]).is(0);
}

/// The app's own folder stands in for the app: closed, then running.
#[test]
fn the_desktop_app_is_linked_to_the_background_hub() {
    let machine = Machine::new();
    let app = machine.desktop_config();
    machine
        .cli(&["link-app"])
        .is(FAILED)
        .says("has not been used");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("remote-token"), "app-owner\n").unwrap();
    machine.cli(&["link-app"]).is(NO_HUB);
    machine.serve().is(0).says("link-app");
    // Twice: the second replaces the first, credential and all.
    machine.cli(&["link-app"]).is(0);
    machine.cli(&["link-app"]).is(0).says("will show");
    let peers: Value = serde_json::from_str(&read(&app.join("peers.json"))).unwrap();
    assert_eq!(peers.as_array().unwrap().len(), 1);
    assert_eq!(peers[0]["name"], "background");
    let token = read(&app.join("background-hub.token"));
    let known = read(&machine.config().join("tokens.json"));
    assert_eq!(known.matches("desktop-app-link").count(), 1);
    let url = peers[0]["url"].as_str().unwrap();
    machine
        .cli(&["ps", "--hub", url, "--token", token.trim()])
        .is(0);
}

/// The app and `wks-tui` keep their settings where `serve` keeps its state.
#[test]
fn the_apps_files_are_no_lost_hub_and_a_lost_one_can_be_replaced() {
    let machine = Machine::new();
    let config = machine.config();
    std::fs::create_dir_all(config.join("native-turn-timings/hub")).unwrap();
    for name in [
        "native-settings.json",
        "native-settings.json.unreadable",
        "native-theme.json",
        "native-model-versions.json",
        "native-turn-timings/hub/session.json",
        "tui.json",
    ] {
        std::fs::write(config.join(name), "{}").unwrap();
    }
    machine.serve().is(0).says("started");
    let log = read(&config.join("background-hub.log"));
    assert!(!log.contains("STATE LOSS"), "{log}");
    machine.cli(&["shutdown"]).is(0);
    // Now a hub did run here, and its identity is gone.
    let lost = machine.token();
    std::fs::remove_file(config.join("remote-token")).unwrap();
    let refused = machine.serve().is(FAILED).says("STATE LOSS");
    assert!(!refused.err.contains("native-"), "{}", refused.err);
    machine
        .cli(&["run", "hello"])
        .is(FAILED)
        .says("--allow-new-token");
    machine
        .cli(&["run", "--allow-new-token=false", "hello"])
        .is(FAILED)
        .says("STATE LOSS");
    machine.serve_with(&["--allow-new-token"]).is(0);
    assert_ne!(machine.token(), lost);
}

/// Two hubs: what `--hub` names is what every command uses.
#[test]
fn every_command_uses_the_hub_it_is_given() {
    let (here, there) = (Machine::new(), Machine::new());
    here.serve().is(0);
    there.serve().is(0);
    let job = here.path("job.json");
    std::fs::write(
        &job,
        r#"{"name":"only there","enabled":false,"trigger":{"kind":"manual"},"action":{"kind":"shell","shell":{"command":"true"}}}"#,
    )
    .unwrap();
    // The address as it is shared: no `/bus`, and as a web address too.
    let bus = there.bus();
    let bare = bus.strip_suffix("/bus").unwrap().to_owned();
    let web = bare.replacen("ws://", "http://", 1);
    let token = there.token();
    let named =
        |hub: &str, args: &[&str]| here.cli(&[&["--hub", hub, "--token", &token], args].concat());
    named(&bare, &["jobs", "add", "-f", job.to_str().unwrap()]).is(0);
    named(&web, &["jobs", "list"]).is(0).says("only there");
    let own = here.cli(&["jobs", "list"]).is(0);
    assert!(!own.out.contains("only there"), "{}", own.out);

    named(&bare, &["run", "--name", "busy", "hang"]).is(0);

    // Each hub's own engine, though neither is on the usual port.
    let status = named(&web, &["status"]).is(0);
    assert!(status.out.contains(&web), "{}", status.out);
    assert!(
        status.out.contains("healthy, 1 session(s)"),
        "{}",
        status.out
    );
    let status = here.cli(&["status"]).is(0);
    assert!(
        status.out.contains("healthy, 0 session(s)"),
        "{}",
        status.out
    );
    named("ws://127.0.0.1:1", &["status"])
        .is(FAILED)
        .says("down");
    named("ws://127.0.0.1:1", &["jobs", "list"]).is(NO_HUB);
    let fleet = named("ws://127.0.0.1:1", &["fleet", "quiescence"]);
    assert!(fleet.err.contains("127.0.0.1:1"), "{}", fleet.err);

    // Its worktrees are in the other home, and its engine knows them.
    named(&bare, &["run", "--worktree", "--wait", "hello"]).is(0);
    let root = there.path("home/.workspacer/worktrees");
    let root = ["cleanup-agents", "--root", root.to_str().unwrap()];
    let report = named(&bare, &root).is(0).json();
    assert_eq!(report["scannedWorktrees"], 1, "{report}");
    let kept = report["skipped"].to_string();
    assert!(!kept.to_lowercase().contains("daemon"), "{report}");
    named("ws://127.0.0.1:1", &["cleanup-agents"]).is(NO_HUB);
}

/// The app answers for a background hub that is gone, and says so.
#[test]
fn the_app_does_not_quietly_answer_for_the_background_hub() {
    let (machine, app) = (Machine::new(), Machine::new());
    machine.serve().is(0);
    app.serve().is(0);
    let folder = machine.desktop_config();
    std::fs::create_dir_all(&folder).unwrap();
    let bus = app.bus();
    let port = bus.rsplit(':').next().unwrap().trim_end_matches("/bus");
    std::fs::write(folder.join("hub-port"), port).unwrap();
    std::fs::write(folder.join("remote-token"), app.token()).unwrap();
    let quiet = machine.cli(&["ps"]).is(0);
    assert_eq!(quiet.err, "");
    // Not a shutdown: that leaves no record.
    let pid = serde_json::from_str::<Value>(&read(&machine.config().join("background-hub.json")))
        .unwrap()["pid"]
        .to_string();
    assert!(
        Command::new("kill")
            .args(["-9", &pid])
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let said = loop {
        let ran = machine.cli(&["ps", "--json"]).is(0);
        if !ran.err.is_empty() {
            break ran;
        }
        assert!(Instant::now() < deadline, "nothing said");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(said.err.contains("serve --detach"), "{}", said.err);
    said.json();
    machine.cli(&["shutdown"]).is(NO_HUB);
    assert_eq!(machine.cli(&["ps"]).is(0).err, "");
}
