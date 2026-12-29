#![cfg(all(unix, feature = "rust-hub"))]
//! A session moved between two linked machines and back, as the app does it:
//! two complete apps with their own hub, engine and repository, joined by a
//! real link, and driven only through the controllers. A process holds one
//! engine, so the second app runs in one of its own. The agent is a made-up
//! `claude`; no model is called.
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use wks_native::{
    controller::{Command, Controller, NewSession, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::{ContextRequest, Policy, TopologyRequest},
    sessions::session::Session,
    topology::{
        federation::{self, PeerAction},
        session_move::{Ask, Brief, Checked, Move, Offer, State, continued_on, moved_from, offer},
    },
};

/// Long: other tests share the processors.
const PATIENCE: Duration = Duration::from_secs(60);

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {said}");
    String::from_utf8(out.stdout).unwrap()
}

/// The second machine's app, in a process of its own: this test again, with
/// [`STUDIO`] set. It answers each line it is sent with one line.
struct Studio {
    process: tokio::process::Child,
    answers: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    config: PathBuf,
    project: PathBuf,
    url: String,
}

/// The folder everything is in; set for the second machine's process.
const STUDIO: &str = "WKS_MOVE_STUDIO";
/// What starts its answers, among what the test harness prints.
const SAID: &str = "studio says ";

impl Studio {
    async fn start(root: &Path) -> Self {
        use tokio::io::AsyncBufReadExt;
        let mut process = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_session_goes_on_there_and_another_comes_here"])
            .arg("--nocapture")
            .env(STUDIO, root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let out = process.stdout.take().unwrap();
        let mut studio = Self {
            process,
            answers: tokio::io::BufReader::new(out).lines(),
            config: root.join("studio/state/config"),
            project: root.join("studio/home/shop"),
            url: String::new(),
        };
        studio.url = studio.answer().await;
        studio
    }

    async fn answer(&mut self) -> String {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let line = self.answers.next_line().await.unwrap();
                let line = line.expect("the studio's app ended");
                if let Some((_, said)) = line.split_once(SAID) {
                    return said.to_owned();
                }
            }
        })
        .await
        .expect("the studio does not answer")
    }

    /// Start a session there, by its own app.
    async fn session(&mut self, label: &str) -> String {
        use tokio::io::AsyncWriteExt;
        let asked = format!("{label}\n");
        let stdin = self.process.stdin.as_mut().unwrap();
        stdin.write_all(asked.as_bytes()).await.unwrap();
        self.answer().await
    }

    /// Close its app, which stops its agents.
    async fn close(mut self) {
        drop(self.process.stdin.take());
        let ended = tokio::time::timeout(PATIENCE, self.process.wait()).await;
        assert!(ended.unwrap().unwrap().success());
    }

    /// The other side of it.
    async fn run(root: &Path) {
        use tokio::io::AsyncBufReadExt;
        let machine = Machine::start(root, "studio").await;
        println!("{SAID}{}", machine.url);
        let mut asked = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Some(label) = asked.next_line().await.unwrap() {
            println!("{SAID}{}", machine.session(&label).await);
        }
        machine.app.shutdown().await.unwrap();
    }
}

/// Every file under `root`, git's own included, except what comes and goes
/// there with the engine's checkpoint of a turn, at a time of its own: its
/// refs, a temporary index, and objects while git writes them.
fn everything(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let refs = root.join(".git/refs/workspacer");
    let passing = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        path == refs
            || ["workspacer-checkpoint-", "tmp_"]
                .iter()
                .any(|p| name.starts_with(p))
    };
    let (mut all, mut open) = (BTreeMap::new(), vec![root.to_owned()]);
    while let Some(folder) = open.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if passing(&path) {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                open.push(path);
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) => drop(all.insert(path, bytes)),
                // Gone since it was listed; one that should be there is
                // missed in the comparison.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("{path:?}: {error}"),
            }
        }
    }
    all
}

/// Every file is there as it was, and only git objects, which a checkpoint
/// makes, are new.
fn assert_untouched(before: &BTreeMap<PathBuf, Vec<u8>>, project: &Path) {
    let after = everything(project);
    for (path, was) in before {
        assert!(after.get(path) == Some(was), "{path:?} was changed");
    }
    let objects = project.join(".git/objects");
    let added = after
        .keys()
        .find(|path| !before.contains_key(*path) && !path.starts_with(&objects));
    assert_eq!(added, None);
}

/// One machine: the app, and the project it has.
struct Machine {
    app: EmbeddedBackend,
    controller: Controller,
    config: PathBuf,
    project: PathBuf,
    url: String,
}

impl Machine {
    async fn start(root: &Path, name: &str) -> Self {
        let home = root.join(name);
        std::fs::create_dir_all(home.join("home")).unwrap();
        let project = home.join("home/shop");
        let (from, to) = (root.join("origin"), project.to_str().unwrap());
        git(root, &["clone", "-q", from.to_str().unwrap(), to]);
        let mut options = RustOptions::isolated(home.join("state")).unwrap();
        options.home_dir = home.join("home");
        options.usage_poll_on_boot = Some(false);
        options.claude_hooks = false;
        let config = options.config_dir.clone();
        // The first start makes the hub's own state; the settings are written
        // while it is stopped. (JSON is valid YAML.)
        let first = EmbeddedBackend::start(Mode::Rust(options.clone())).unwrap();
        first.ready().await.unwrap();
        first.shutdown().await.unwrap();
        let settings = json!({
            "agents": {"binaries": {"claude": root.join("claude")}, "worktreeRoot": home.join("trees"),
                "autoTitle": {"enabled": false}},
            "projects": {to: {}},
            "claude": {"transport": "stream"},
        });
        std::fs::write(config.join("config.yaml"), settings.to_string()).unwrap();
        let app = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
        let ready = app.ready().await.unwrap();
        let machine = Self {
            controller: app.controller(),
            app,
            config,
            project,
            // Engine API, engine hook, bus, then the MCP facade.
            url: format!("http://{}", ready.owned_listeners[2]),
        };
        machine.until("connected", |v| v.shell.connected).await;
        machine
    }

    async fn until(&self, what: &str, holds: impl Fn(&View) -> bool) -> Arc<View> {
        let mut views = self.controller.views.clone();
        let found = tokio::time::timeout(PATIENCE, async {
            loop {
                let view: Arc<View> = views.borrow_and_update().clone();
                if holds(&view) {
                    return view;
                }
                views.changed().await.unwrap();
            }
        });
        if let Ok(view) = found.await {
            return view;
        }
        let view = self.controller.views.borrow().clone();
        panic!(
            "never: {what}\n{:#?}\n{:#?}",
            view.topology.moves.ready(),
            view.sessions.roster
        )
    }

    async fn ask(&self, request: TopologyRequest) -> Arc<View> {
        let request = ContextRequest::from(request);
        let key = request.key();
        let before = (self.controller.views.borrow().status(key)).map_or(0, |s| s.number);
        self.controller.command(Command::Request(request)).unwrap();
        self.until(key, |view| {
            view.status(key)
                .is_some_and(|s| !s.loading && s.number > before)
        })
        .await
    }

    /// Link to `other` as Settings does, and wait for its sessions.
    async fn link(&self, other: &Studio, name: &str) {
        let token = std::fs::read(other.config.join("remote-token")).unwrap();
        std::fs::write(self.config.join("studio.token"), token).unwrap();
        let added = self
            .ask(TopologyRequest::PeerAction(PeerAction::Add {
                name: name.into(),
                url: other.url.clone(),
                token_file: "studio.token".into(),
                dispatch: true,
            }))
            .await;
        assert_eq!(added.topology.peer_action.failure(), None);
        self.until("the link is up", |v| v.topology.peers.reachable(name))
            .await;
        self.until("the moves are read", |v| v.topology.moves().is_some())
            .await;
    }

    /// Start a session in the project, and wait until its turn is over.
    async fn session(&self, label: &str) -> String {
        self.controller
            .command(Command::Create(NewSession {
                provider: "claude".into(),
                cwd: self.project.display().to_string(),
                label: label.into(),
                message: "Begin.".into(),
                ..Default::default()
            }))
            .unwrap();
        let created = self
            .until("a receipt", |v| v.launch.spawn_receipt.is_some())
            .await;
        let receipt = created.launch.spawn_receipt.clone().unwrap();
        assert_eq!(receipt.error, None);
        let id = receipt.session.unwrap().to_string();
        self.idle(&id).await;
        id
    }

    async fn idle(&self, id: &str) -> Session {
        let view = self
            .until("the session is idle", |v| {
                row(v, id).is_some_and(|s| s.mode == Some("input".into()) && s.last_turn.is_some())
            })
            .await;
        row(&view, id).unwrap().clone()
    }

    async fn check(&self, ask: &Ask) -> Checked {
        let view = self.ask(TopologyRequest::MoveCheck(ask.clone())).await;
        let slot = &view.topology.move_check;
        assert_eq!(slot.failure(), None);
        slot.ready().unwrap().clone()
    }

    /// Start the move and follow it as the app does, from the hub's list.
    async fn go(&self, ask: &Ask) -> Move {
        let view = self.ask(TopologyRequest::MoveStart(ask.clone())).await;
        let start = &view.topology.move_start;
        assert_eq!(start.failure(), None);
        let id = start.ready().unwrap().id.clone();
        let find = |v: &View| v.topology.moves()?.get(&id).cloned();
        let view = self
            .until("the move ends", |v| {
                find(v).is_some_and(|m| m.over() || m.stopped())
            })
            .await;
        let done = find(&view).unwrap();
        assert_eq!(done.state, State::Done, "{done:#?}");
        assert!(!done.source_changed, "{done:#?}");
        assert_eq!(done.session, ask.session);
        assert_eq!(done.undelivered(), None);
        done
    }

    /// Open a session: its conversation is read, from whichever machine.
    async fn open(&self, id: &str) -> String {
        self.controller.command(Command::Select(id.into())).unwrap();
        let view = self
            .until("the conversation is open", |v| {
                v.selected_id() == Some(id)
                    && !v.conversation.loading
                    && v.conversation.transcript.rows.len() > 1
            })
            .await;
        let rows = &view.conversation.transcript.rows;
        rows.front().unwrap().text.to_string()
    }
}

fn row<'a>(view: &'a View, id: &str) -> Option<&'a Session> {
    view.sessions.roster.iter().find(|s| s.id == *id)
}

/// Pick the only project the hub offers, as the dialog would.
fn pick(ask: &mut Ask, checked: &Checked, project: &Path) {
    assert_eq!(checked.project, None, "{checked:#?}");
    let [only] = &checked.candidates[..] else {
        panic!("{checked:#?}")
    };
    assert_eq!(Path::new(&only.path), project);
    ask.project = Some(only.path.clone());
}

/// A commit of its own, then staged, unstaged, deleted, untracked and
/// ignored changes.
fn work(project: &Path) {
    let write = |name: &str, text: &str| std::fs::write(project.join(name), text).unwrap();
    git(project, &["checkout", "-qb", "fix-login"]);
    write("b.txt", "a commit of its own\n");
    git(project, &["add", "."]);
    git(project, &["commit", "-qm", "second"]);
    write("a.txt", "staged\n");
    git(project, &["add", "a.txt"]);
    write("a.txt", "staged, then changed\n");
    std::fs::remove_file(project.join("gone.txt")).unwrap();
    write("new.txt", "untracked\n");
    write("secret.env", "TOKEN=1\n");
}

fn assert_same_work(source: &Path, copy: &Path) {
    for args in [
        &["rev-parse", "HEAD"][..],
        &["ls-files", "--stage"],
        &["diff"],
        &["diff", "--cached"],
        &["status", "--porcelain"],
    ] {
        assert_eq!(git(copy, args), git(source, args), "{args:?}");
    }
    let new = std::fs::read(copy.join("new.txt")).unwrap();
    assert_eq!(new, b"untracked\n");
    assert!(!copy.join("secret.env").exists(), "an ignored file went");
}

/// The made-up `claude`, which also writes a handoff brief where it is asked.
fn claude(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let python = std::process::Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    let python = String::from_utf8(python.stdout).unwrap();
    let plain =
        include_str!("../../../services/hub-rs/tests/fixtures/fake_claude_title_session.py");
    let source = plain.replace(
        "    emit({\"type\": \"stream_event\"",
        concat!(
            "    words = json.dumps(frame).split(\"handoff brief to \")\n",
            "    if len(words) > 1:\n",
            "        Path(words[1].split(\" \")[0]).write_text(\"My own notes.\")\n",
            "    emit({\"type\": \"stream_event\""
        ),
    );
    assert_ne!(source, plain);
    let path = bin.join("claude");
    std::fs::write(&path, format!("#!{}\n{source}", python.trim())).unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_goes_on_there_and_another_comes_here() {
    if let Some(root) = std::env::var_os(STUDIO) {
        return Studio::run(Path::new(&root)).await;
    }
    let root = std::env::temp_dir().join(format!(
        "wks-native-move-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("origin")).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    claude(&root);
    let origin = root.join("origin");
    git(&origin, &["init", "-q", "-b", "main"]);
    for (name, text) in [
        ("a.txt", "a\n"),
        ("gone.txt", "g\n"),
        (".gitignore", "*.env\n"),
    ] {
        std::fs::write(origin.join(name), text).unwrap();
    }
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "-qm", "first"]);

    let desk = Machine::start(&root, "desk").await;
    let mut studio = Studio::start(&root).await;
    let old = desk.session("Fix the login").await;
    desk.link(&studio, "studio").await;
    work(&desk.project);

    // There. The check for each brief, which is the only thing they differ in.
    let view = desk.controller.views.borrow().clone();
    let offered = offer(row(&view, &old).unwrap(), &view.topology);
    assert_eq!(offered, Some(Offer::There));
    let mut ask = Ask::new(old.as_str().into(), Some("studio".into()));
    let by_agent = desk.check(&ask).await;
    let about_the_turn = |c: &Checked| c.notes.iter().any(|n| n.contains("writes the notes"));
    assert!(about_the_turn(&by_agent), "{by_agent:#?}");
    ask.brief = Brief::Digest;
    let checked = desk.check(&ask).await;
    assert!(!about_the_turn(&checked), "{checked:#?}");
    assert_eq!(checked.branch, "fix-login");
    assert_eq!(checked.changed_files, 3, "{checked:#?}");
    // Clones of a local folder have no remote the hub could go by, so the
    // project is picked.
    pick(&mut ask, &checked, &studio.project);
    let left: Vec<_> = checked.left.iter().map(|l| l.names.as_str()).collect();
    assert_eq!(left, ["secret.env", "main"], "{checked:#?}");

    let before = everything(&desk.project);
    let done = desk.go(&ask).await;
    assert_untouched(&before, &desk.project);
    let new = done.new_session.unwrap().to_string();
    assert_eq!(federation::host_of(&new), Some("studio"));
    let arrived = desk.idle(&new).await;
    let first = desk.open(&new).await;
    assert!(first.contains("You continue the work"), "{first}");
    // In a worktree of the studio's project.
    assert_eq!(arrived.label, "Fix the login");
    let folder = PathBuf::from(federation::bare(arrived.cwd.as_str()));
    assert!(folder.starts_with(root.join("studio/trees")), "{folder:?}");
    assert_same_work(&desk.project, &folder);
    // Each says where the other is, and leads to it.
    let view = desk
        .until("the original is marked", |v| {
            row(v, &old).is_some_and(|s| s.continued_on.is_some())
        })
        .await;
    let moves = view.topology.moves().unwrap();
    let source = row(&view, &old).unwrap();
    let on = continued_on(source, &view.sessions.roster, moves).unwrap();
    assert_eq!(on.place, "studio");
    assert_eq!(on.session, Some(new.as_str().into()));
    let from = moved_from(&arrived, &view.sessions.roster, moves).unwrap();
    assert_eq!(from.place, "this computer");
    assert_eq!(from.session, Some(old.as_str().into()));

    // Here: another session of the studio, with notes from its own agent.
    let far = studio.session("Tidy the cart").await;
    work(&studio.project);
    let far = federation::qualify("studio", &far).to_string();
    let listed = desk.idle(&far).await;
    let view = desk.controller.views.borrow().clone();
    assert_eq!(offer(&listed, &view.topology), Some(Offer::Here));
    let mut ask = Ask::new(far.as_str().into(), None);
    let checked = desk.check(&ask).await;
    pick(&mut ask, &checked, &desk.project);
    let before = everything(&studio.project);
    let done = desk.go(&ask).await;
    assert_untouched(&before, &studio.project);
    let new = done.new_session.unwrap().to_string();
    assert_eq!(federation::host_of(&new), None);
    let here = desk.idle(&new).await;
    let first = desk.open(&new).await;
    assert!(first.contains("My own notes."), "{first}");
    assert_same_work(&studio.project, Path::new(here.cwd.as_str()));
    let view = desk
        .until("the studio's session is marked", |v| {
            row(v, &far).is_some_and(|s| s.continued_on.is_some())
        })
        .await;
    let moves = view.topology.moves().unwrap();
    let on = continued_on(row(&view, &far).unwrap(), &view.sessions.roster, moves).unwrap();
    assert_eq!(on.place, "this computer");
    assert_eq!(on.session, Some(new.as_str().into()));
    let from = moved_from(row(&view, &new).unwrap(), &view.sessions.roster, moves).unwrap();
    assert_eq!(from.session, Some(far.as_str().into()));

    studio.close().await;
    desk.app.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
