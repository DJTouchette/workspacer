//! Moving a session's work between two linked hubs: two real hubs, a real
//! link through a proxy that can cut it, and real repositories. Only the
//! agents are made up, by a [`Fake`] host.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::watch;
use workspacer_hub::{
    Hub, Options,
    auth::{self, Scope},
    client::Client,
    federation::Peer,
    services::{
        launch::agent_lifecycle::Operation,
        scheduling::work_queue::project_links::Link,
        topology::{
            remote_dispatch::{Capabilities, Directory, Provider},
            session_move::{Activity, Brief, Host, Launch, Notes, Session, Started, Told},
        },
    },
};

const DATA: &str = "objects.pack";
const SESSION: &str = "source-session";

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// Every file under `root`, git's own included.
fn everything(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    files_but(root, &|_| false)
}

/// The same next to a real engine: without what comes and goes there with its
/// checkpoint of a turn, at a time of its own. Those are its refs, a temporary
/// index, and objects while git writes them.
fn everything_at_rest(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let git = root.join(".git");
    files_but(root, &|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        let passing = name.starts_with("workspacer-checkpoint-") || name.starts_with("tmp_");
        path.starts_with(&git) && (passing || path == git.join("refs/workspacer"))
    })
}

fn files_but(root: &Path, left_out: &dyn Fn(&Path) -> bool) -> BTreeMap<PathBuf, Vec<u8>> {
    let (mut all, mut open) = (BTreeMap::new(), vec![root.to_owned()]);
    while let Some(folder) = open.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if left_out(&path) {
                continue;
            }
            if path.is_dir() {
                open.push(path);
            } else {
                all.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    all
}

/// The agents of one machine.
struct Fake {
    projects: Vec<PathBuf>,
    trees: PathBuf,
    sessions: Mutex<HashMap<String, Session>>,
    refuse: Mutex<Option<String>>,
    /// Why the notes that were asked for could not be written.
    instead: Mutex<Option<String>>,
    provider: Mutex<Provider>,
    links: Mutex<Vec<Link>>,
    launched: Mutex<Vec<(String, PathBuf, Launch, String)>>,
    briefs: AtomicUsize,
    setups: AtomicUsize,
    /// The step that waits, until it is empty.
    hold: watch::Sender<&'static str>,
    reached: watch::Sender<&'static str>,
    /// The next launch fails, before or after it started a session.
    fail_start: AtomicBool,
    lose_start: AtomicBool,
    /// The agents that start do not get their first message.
    deaf: AtomicBool,
    in_use: AtomicBool,
    /// Called when work is about to be unpacked, and when a session started.
    unpacks: Mutex<Option<Box<dyn Fn() + Send>>>,
    starts: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Fake {
    fn new(project: &Path, trees: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            projects: vec![project.to_owned()],
            trees,
            sessions: Mutex::default(),
            refuse: Mutex::default(),
            instead: Mutex::default(),
            provider: Mutex::new(Provider {
                provider: "claude".into(),
                found: true,
                authenticated: Some(true),
                note: String::new(),
            }),
            links: Mutex::default(),
            launched: Mutex::default(),
            briefs: AtomicUsize::default(),
            setups: AtomicUsize::default(),
            hold: watch::channel("").0,
            reached: watch::channel("").0,
            fail_start: AtomicBool::default(),
            lose_start: AtomicBool::default(),
            deaf: AtomicBool::default(),
            in_use: AtomicBool::default(),
            unpacks: Mutex::default(),
            starts: Mutex::default(),
        })
    }
    async fn at(&self, step: &'static str) {
        self.reached.send_replace(step);
        let mut hold = self.hold.subscribe();
        hold.wait_for(|held| *held != step).await.unwrap();
    }
    async fn wait_at(&self, step: &'static str) {
        let mut reached = self.reached.subscribe();
        tokio::time::timeout(Duration::from_secs(20), reached.wait_for(|at| *at == step))
            .await
            .unwrap_or_else(|_| panic!("never at {step}"))
            .unwrap();
    }
    fn told(&self) -> Told {
        if self.deaf.load(SeqCst) {
            Told::Unsure
        } else {
            Told::Yes
        }
    }
    fn launches(&self) -> Vec<(String, PathBuf, Launch, String)> {
        self.launched.lock().unwrap().clone()
    }
    fn change(&self, change: impl FnOnce(&mut Session)) {
        change(self.sessions.lock().unwrap().get_mut(SESSION).unwrap());
    }
}

impl Host for Fake {
    fn session(&self, id: &str) -> anyhow::Result<Session> {
        if let Some(why) = &*self.refuse.lock().unwrap() {
            anyhow::bail!("{why}");
        }
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(id).cloned();
        session.ok_or_else(|| anyhow::anyhow!("There is no such session."))
    }
    fn brief<'a>(&'a self, id: &'a str, kind: Brief) -> Operation<'a, Notes> {
        Box::pin(async move {
            self.briefs.fetch_add(1, SeqCst);
            self.at("brief").await;
            // An agent that is asked takes a turn.
            if let Some(session) = self.sessions.lock().unwrap().get_mut(id) {
                session.turn += "+";
            }
            Ok(Notes {
                text: format!("The notes, {kind:?}."),
                instead: self.instead.lock().unwrap().clone(),
            })
        })
    }
    fn capabilities(&self) -> Operation<'_, Capabilities> {
        Box::pin(async move {
            let provider = self.provider.lock().unwrap().clone();
            Ok(Capabilities {
                protocol: 1,
                exact_model: true,
                codex_access: vec![],
                executes: true,
                follow_ups: false,
                scope: "operator".into(),
                providers: vec![provider],
                cwds: self.projects().await?,
                unsupported_reason: None,
            })
        })
    }
    fn projects(&self) -> Operation<'_, Vec<Directory>> {
        Box::pin(async move {
            let directory = |path: &PathBuf| Directory {
                path: path.as_path().into(),
                source: "project".into(),
                git: true,
                ..Default::default()
            };
            Ok(self.projects.iter().map(directory).collect())
        })
    }
    fn project_links(&self) -> Vec<Link> {
        self.links.lock().unwrap().clone()
    }
    fn worktrees(&self) -> anyhow::Result<PathBuf> {
        if let Some(unpacks) = &*self.unpacks.lock().unwrap() {
            unpacks();
        }
        Ok(self.trees.clone())
    }
    fn set_up<'a>(&'a self, _: &'a Path, worktree: &'a Path) -> Operation<'a, String> {
        Box::pin(async move {
            self.setups.fetch_add(1, SeqCst);
            self.at("setup").await;
            std::fs::write(worktree.join("made-by-setup"), "x")?;
            Ok(String::new())
        })
    }
    fn start<'a>(
        &'a self,
        id: &'a str,
        folder: &'a Path,
        launch: &'a Launch,
        message: String,
    ) -> Operation<'a, Told> {
        Box::pin(async move {
            self.at("start").await;
            if self.fail_start.swap(false, SeqCst) {
                anyhow::bail!("the agent did not start");
            }
            let launched = (id.to_owned(), folder.to_owned(), launch.clone(), message);
            self.launched.lock().unwrap().push(launched);
            if let Some(starts) = &*self.starts.lock().unwrap() {
                starts();
            }
            if self.lose_start.swap(false, SeqCst) {
                anyhow::bail!("the engine did not answer");
            }
            self.at("started").await;
            Ok(self.told())
        })
    }
    fn started<'a>(&'a self, id: &'a str) -> Operation<'a, Started> {
        Box::pin(async move {
            Ok(if self.launches().iter().any(|launch| launch.0 == id) {
                Started::Yes(self.told())
            } else {
                Started::No
            })
        })
    }
    fn in_use<'a>(&'a self, _: &'a Path) -> Operation<'a, bool> {
        Box::pin(async move { Ok(self.in_use.load(SeqCst)) })
    }
}

/// The cable between the two hubs.
#[derive(Clone)]
struct Cable {
    address: SocketAddr,
    to: Arc<Mutex<Option<SocketAddr>>>,
    /// Changes to cut every connection.
    cuts: watch::Sender<u64>,
    /// How many bytes pass before it is cut and stays so.
    left: Arc<AtomicU64>,
    passed: Arc<AtomicU64>,
}

impl Cable {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cable = Self {
            address: listener.local_addr().unwrap(),
            to: Arc::default(),
            cuts: watch::channel(0).0,
            left: Arc::new(AtomicU64::new(u64::MAX)),
            passed: Arc::default(),
        };
        let own = cable.clone();
        tokio::spawn(async move {
            loop {
                let (near, _) = listener.accept().await.unwrap();
                let Some(to) = *own.to.lock().unwrap() else {
                    continue;
                };
                tokio::spawn(own.clone().carry(near, to));
            }
        });
        cable
    }
    async fn carry(self, near: tokio::net::TcpStream, to: SocketAddr) {
        let mut cut = self.cuts.subscribe();
        let Ok(far) = tokio::net::TcpStream::connect(to).await else {
            return;
        };
        let (near, far) = (near.into_split(), far.into_split());
        tokio::select! {
            _ = cut.changed() => {}
            _ = self.pass(near.0, far.1) => {}
            _ = self.pass(far.0, near.1) => {}
        }
    }
    async fn pass(
        &self,
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut bytes = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = from.read(&mut bytes).await {
            self.passed.fetch_add(n as u64, SeqCst);
            if self.left.load(SeqCst) < n as u64 {
                self.unplug();
                return;
            }
            self.left.fetch_sub(n as u64, SeqCst);
            if to.write_all(&bytes[..n]).await.is_err() {
                return;
            }
        }
    }
    fn unplug(&self) {
        *self.to.lock().unwrap() = None;
        self.cut();
    }
    fn cut(&self) {
        self.cuts.send_modify(|cuts| *cuts += 1);
    }
}

struct Side {
    home: PathBuf,
    project: PathBuf,
    fake: Arc<Fake>,
    hub: Option<Hub>,
}

impl Side {
    fn new(home: PathBuf) -> Self {
        let project = home.join("project");
        let fake = Fake::new(&project, home.join("trees"));
        Self {
            home,
            project,
            fake,
            hub: None,
        }
    }
    fn tokens(&self) -> PathBuf {
        self.home.join("tokens.json")
    }
    fn options(&self) -> Options {
        let mut options = Options::default();
        options.config_dir = Some(self.home.join("config"));
        options.home_dir = Some(self.home.join("home"));
        options.data_dir = Some(self.home.join("data"));
        options.scoped_tokens = Some(self.tokens());
        options.move_host = Some(self.fake.clone());
        options
    }
    fn journal(&self, part: &str) -> Vec<Value> {
        let file = self.home.join(format!("config/session-moves/{part}.json"));
        let rows: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        match rows {
            Value::Array(rows) => rows,
            Value::Object(rows) => rows.into_values().collect(),
            _ => panic!("not rows"),
        }
    }
    fn data(&self, part: &str) -> Vec<PathBuf> {
        let folder = self.home.join(format!("config/session-moves/{part}"));
        let entries = std::fs::read_dir(folder).into_iter().flatten();
        entries.map(|entry| entry.unwrap().path()).collect()
    }
    /// What a move made here: worktrees, branches, sessions, data.
    fn assert_clean(&self) {
        assert_eq!(self.data("source"), Vec::<PathBuf>::new());
        assert_eq!(self.data("target"), Vec::<PathBuf>::new());
        assert_eq!(
            git(&self.project, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        let branches = git(&self.project, &["branch", "--format=%(refname:short)"]);
        assert!(!branches.contains("wks/"), "{branches}");
        assert_eq!(self.fake.launches().len(), 0);
    }
}

/// `here`, which drives, and `there`, linked to it as `box`.
struct World {
    here: Side,
    there: Side,
    cable: Cable,
    link: String,
    client: Option<Client>,
    dispatch: bool,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        Self::with(Scope::Operator, true).await
    }
    async fn with(scope: Scope, dispatch: bool) -> Self {
        let mut world = Self::unlinked(scope, dispatch).await;
        world.start_there().await;
        world.start_here().await;
        world
    }
    async fn unlinked(scope: Scope, dispatch: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let (here, there) = (Side::new(base.join("here")), Side::new(base.join("there")));
        for side in [&here, &there] {
            for folder in ["config", "home", "data"] {
                std::fs::create_dir_all(side.home.join(folder)).unwrap();
            }
        }
        std::fs::create_dir(&here.project).unwrap();
        git(&here.project, &["init", "-qb", "main"]);
        std::fs::write(here.project.join("a.txt"), "one\n").unwrap();
        std::fs::write(here.project.join(".gitignore"), "secret.env\n").unwrap();
        git(&here.project, &["add", "."]);
        git(&here.project, &["commit", "-qm", "first"]);
        git(
            &base,
            &[
                "clone",
                "-q",
                here.project.to_str().unwrap(),
                there.project.to_str().unwrap(),
            ],
        );
        // They are known as one project by their name only, which a person
        // has to confirm; the link says so here.
        here.fake.links.lock().unwrap().push(Link {
            local_path: here.project.as_path().into(),
            peer: "box".into(),
            peer_path: there.project.as_path().into(),
            created_at: 0,
        });
        let link = auth::mint(&there.tokens(), scope, "linked").unwrap().token;
        let cable = Cable::new().await;
        Self {
            client: None,
            here,
            there,
            cable,
            link,
            dispatch,
            _dir: dir,
        }
    }
    async fn start_there(&mut self) {
        // Its engine's answer to a delete, for the tests that have none.
        let mut options = self
            .there
            .options()
            .handler("sessions.forget", |_, _| async { Ok(json!({"ok": true})) });
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.token = "owner-of-there".into();
        let hub = Hub::start(options).unwrap();
        let address = hub.ready().await.unwrap().unwrap();
        *self.cable.to.lock().unwrap() = Some(address);
        self.cable.left.store(u64::MAX, SeqCst);
        self.there.hub = Some(hub);
    }
    async fn start_here(&mut self) {
        let mut options = self.here.options();
        options.federation_peers = vec![Peer {
            name: "box".into(),
            url: format!("ws://{}/bus", self.cable.address),
            token: self.link.clone(),
            dispatch: self.dispatch,
        }];
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        self.client = Some(Client::connect(&hub.handle()).await.unwrap());
        self.here.hub = Some(hub);
        self.connected().await;
    }
    async fn connected(&self) {
        tokio::time::timeout(Duration::from_secs(15), async {
            while self.call("federation.peers", json!({})).await.unwrap()[0]["connected"] != true {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the hubs are linked");
    }
    /// The session's own machine is `here` or `there`; it has every kind of
    /// uncommitted work.
    fn session(&self, on: &Side) -> BTreeMap<PathBuf, Vec<u8>> {
        let p = &on.project;
        git(p, &["checkout", "-qb", "work"]);
        std::fs::write(p.join("b.txt"), "a commit of its own\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-qm", "second"]);
        std::fs::write(p.join("a.txt"), "stashed\n").unwrap();
        git(p, &["stash", "-q"]);
        std::fs::write(p.join("a.txt"), "staged\n").unwrap();
        git(p, &["add", "a.txt"]);
        std::fs::write(p.join("a.txt"), "staged, then changed\n").unwrap();
        std::fs::write(p.join("new.txt"), "untracked\n").unwrap();
        std::fs::write(p.join("secret.env"), "TOKEN=1\n").unwrap();
        on.fake.sessions.lock().unwrap().insert(
            SESSION.into(),
            Session {
                activity: Activity::Idle,
                folder: p.clone(),
                turn: "1".into(),
                launch: Launch {
                    provider: "claude".into(),
                    permission_mode: "acceptEdits".into(),
                    label: "Fix the thing".into(),
                    model: "opus".into(),
                    ..Default::default()
                },
                background_tasks: 0,
            },
        );
        everything(p)
    }
    fn client(&self) -> &Client {
        self.client.as_ref().unwrap()
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.client().call(method, params).await
    }
    async fn refused(&self, method: &str, params: Value) -> String {
        match self.call(method, params.clone()).await {
            Ok(answer) => panic!("{method} {params} answered {answer}"),
            Err(error) => error.to_string(),
        }
    }
    async fn begin(&self, params: Value) -> String {
        let mut all = json!({"sessionId": SESSION});
        for (key, value) in params.as_object().unwrap() {
            all[key] = value.clone();
        }
        let begun = self.call("sessions.move", all).await.unwrap();
        begun["moveId"].as_str().unwrap().to_owned()
    }
    async fn row(&self, id: &str) -> Value {
        let moves = self.call("sessions.moves", json!({})).await.unwrap();
        let rows = moves["moves"].as_array().unwrap();
        rows.iter().find(|row| row["moveId"] == id).unwrap().clone()
    }
    async fn settles(&self, id: &str, state: &str) -> Value {
        let mut last = Value::Null;
        for _ in 0..1200 {
            last = self.row(id).await;
            if last["state"] == state {
                return last;
            }
            let over = ["done", "stopped", "cancelled"].iter();
            assert!(
                !over.clone().any(|over| last["state"] == *over),
                "not {state}: {last:#}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never {state}: {last:#}");
    }
    async fn go(&self, method: &str, id: &str) {
        self.call(method, json!({"moveId": id})).await.unwrap();
    }
}

/// The new worktree holds what `source` holds, but for what git ignores.
fn assert_same_work(source: &Path, copy: &Path) {
    for args in [
        &["rev-parse", "HEAD"][..],
        &["ls-files", "--stage"],
        &["diff"],
        &["diff", "--cached"],
    ] {
        assert_eq!(git(copy, args), git(source, args), "{args:?}");
    }
    assert_eq!(std::fs::read(copy.join("new.txt")).unwrap(), b"untracked\n");
    assert!(
        !copy.join("secret.env").exists(),
        "an ignored file was sent"
    );
}

fn assert_moved(world: &World, from: &Side, to: &Side, row: &Value) {
    let launches = to.fake.launches();
    assert_eq!(launches.len(), 1, "started once");
    let (id, folder, launch, message) = &launches[0];
    assert_eq!(row["newSessionId"], json!(id));
    assert_eq!(row["folder"], json!(folder));
    assert_same_work(&from.project, folder);
    assert!(folder.starts_with(&to.home), "{folder:?}");
    assert_eq!(launch.permission_mode, "acceptEdits");
    assert!(!launch.full_access);
    assert!(message.contains("The notes, Agent."), "{message}");
    assert!(message.contains("secret.env"), "{message}");
    assert_eq!(from.fake.briefs.load(SeqCst), 1);
    assert_eq!(to.fake.setups.load(SeqCst), 1);
    let source = &from.journal("source")[0];
    assert_eq!(source["released"]["continuedOn"]["sessionId"], json!(id));
    for side in [&world.here, &world.there] {
        assert_eq!(side.data("source"), Vec::<PathBuf>::new());
        assert_eq!(side.data("target"), Vec::<PathBuf>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn work_goes_to_a_linked_hub_and_the_source_stays_as_it_was() {
    let world = World::new().await;
    let before = world.session(&world.here);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let checked = world.call("sessions.moveCheck", ask).await.unwrap();
    assert_eq!(checked["project"], json!(world.there.project));
    assert_eq!(checked["changedFiles"], 2);
    assert_eq!(
        checked["staysBehind"]["ignored"]["names"],
        json!(["secret.env"])
    );
    assert_eq!(checked["staysBehind"]["stashes"], 1);
    assert_eq!(checked["permissionMode"], "acceptEdits");
    let notes = checked["notes"].to_string();
    assert!(notes.contains("secret.env"), "{notes}");
    assert_eq!(world.here.fake.briefs.load(SeqCst), 0, "a check only looks");
    let events = &mut world.client().events();
    let topics = ["sessions.moves.changed".to_owned()].into();
    world.client().topics(topics).await.unwrap();

    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
    assert_eq!(row["sourceChanged"], false);
    assert_eq!(
        world.here.journal("source")[0]["released"]["continuedOn"]["hub"],
        "box"
    );
    assert!(everything(&world.here.project) == before);
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.topic, "sessions.moves.changed");
    assert_eq!(event.data, Some(json!({})));
    // It is over: nothing can be done with it again.
    for method in ["sessions.moveResume", "sessions.moveCancel"] {
        world.refused(method, json!({"moveId": id})).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn work_is_brought_here_from_a_linked_hub() {
    let world = World::new().await;
    let before = world.session(&world.there);
    let id = world.begin(json!({"from": "box"})).await;
    let row = world.settles(&id, "done").await;
    assert_moved(&world, &world.there, &world.here, &row);
    assert_eq!(world.here.journal("target")[0]["from"]["hub"], "box");
    assert!(everything(&world.there.project) == before);
}

/// Its session is deleted from History while the move goes on, and another
/// after it was over.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_of_a_deleted_session_is_forgotten_once_it_is_over() {
    let world = World::new().await;
    world.session(&world.there);
    let forget = async || {
        let id = json!({"sessionId": SESSION});
        world.call("hub:box/sessions.forget", id).await.unwrap();
    };
    world.here.fake.hold.send_replace("start");
    let id = world.begin(json!({"from": "box"})).await;
    world.here.fake.wait_at("start").await;
    forget().await;
    assert_eq!(world.row(&id).await["title"], "Fix the thing");
    world.here.fake.hold.send_replace("");
    tokio::time::timeout(Duration::from_secs(20), async {
        while !world.here.journal("moves").is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("nothing names it once it is over");
    assert_eq!(world.here.fake.launches().len(), 1);

    let id = world.begin(json!({"from": "box"})).await;
    world.settles(&id, "done").await;
    forget().await;
    assert!(world.here.journal("moves").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn bringing_work_here_needs_no_right_to_run_work_there() {
    let world = World::with(Scope::Operator, false).await;
    world.session(&world.there);
    world.session(&world.here);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    for method in ["sessions.move", "sessions.moveCheck"] {
        let why = world.refused(method, ask.clone()).await;
        assert!(why.contains("may not run work on box"), "{why}");
    }
    let id = world.begin(json!({"from": "box"})).await;
    world.settles(&id, "done").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_lost_after_unpacking_is_looked_up() {
    let world = World::new().await;
    world.session(&world.here);
    let cable = world.cable.clone();
    let cuts = AtomicUsize::default();
    *world.there.fake.unpacks.lock().unwrap() = Some(Box::new(move || {
        if cuts.fetch_add(1, SeqCst) == 0 {
            cable.cut();
        }
    }));
    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
    let trees = git(&world.there.project, &["worktree", "list", "--porcelain"]);
    assert_eq!(trees.matches("worktree ").count(), 2, "{trees}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_lost_after_the_launch_starts_nothing_twice() {
    let world = World::new().await;
    world.session(&world.here);
    let cable = world.cable.clone();
    *world.there.fake.starts.lock().unwrap() = Some(Box::new(move || cable.cut()));
    // The engine's answer is lost too.
    world.there.fake.lose_start.store(true, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_there_after_the_launch_starts_nothing_twice() {
    let mut world = World::new().await;
    let before = world.session(&world.here);
    world.there.fake.hold.send_replace("started");
    let id = world.begin(json!({"to": "box"})).await;
    world.there.fake.wait_at("started").await;
    world.cable.unplug();
    world.there.hub = None;
    let row = world.settles(&id, "stopped").await;
    assert_eq!(row["reached"], "unpacked");
    assert!(row["why"].as_str().unwrap().contains("box does not answer"));
    let target = &world.there.journal("target")[0];
    assert_eq!(target["started"], false);
    assert_eq!(
        target["sessionId"],
        json!(world.there.fake.launches()[0].0),
        "the id was saved before the launch"
    );
    assert!(world.here.journal("source")[0]["released"].is_null());
    assert!(everything(&world.here.project) == before);

    // Whether it started is not known, so it is not called cancelled.
    world.go("sessions.moveCancel", &id).await;
    let row = world.settles_again(&id, "stopped").await;
    assert!(
        row["why"].as_str().unwrap().contains("not known whether"),
        "{row:#}"
    );

    world.there.fake.hold.send_replace("");
    world.start_there().await;
    world.connected().await;
    // Now it is: a session runs there, so it cannot be cancelled.
    world.go("sessions.moveCancel", &id).await;
    let row = world.settles_again(&id, "stopped").await;
    assert_eq!(row["reached"], "started", "{row:#}");
    let why = world
        .refused("sessions.moveCancel", json!({"moveId": id}))
        .await;
    assert!(why.contains("has started"), "{why}");
    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
}

impl World {
    /// As `settles`, for a move that was in a final state a moment ago.
    async fn settles_again(&self, id: &str, state: &str) -> Value {
        for _ in 0..1200 {
            let row = self.row(id).await;
            let still = row["cancelling"] == true;
            if row["state"] == state && !still {
                // It may not have begun to go on yet.
                tokio::time::sleep(Duration::from_millis(200)).await;
                let row = self.row(id).await;
                if row["state"] == state && row["cancelling"] != true {
                    return row;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never {state} again: {:#}", self.row(id).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_here_resumes_nothing_by_itself() {
    let mut world = World::new().await;
    let before = world.session(&world.here);
    world.there.fake.hold.send_replace("setup");
    let id = world.begin(json!({"to": "box"})).await;
    world.there.fake.wait_at("setup").await;
    world.here.hub = None;
    world.start_here().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let row = world.row(&id).await;
    assert_eq!(row["state"], "stopped");
    assert!(row["why"].as_str().unwrap().contains("was closed"));
    world.there.fake.hold.send_replace("");
    let why = world
        .refused("sessions.move", json!({"sessionId": SESSION, "to": "box"}))
        .await;
    assert!(why.contains("already being moved"), "{why}");

    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
    assert!(everything(&world.here.project) == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_restarts_is_still_marked() {
    let mut world = World::new().await;
    let before = world.session(&world.there);
    world.here.fake.hold.send_replace("setup");
    let id = world.begin(json!({"from": "box"})).await;
    world.here.fake.wait_at("setup").await;
    world.there.hub = None;
    world.start_there().await;
    world.here.fake.hold.send_replace("");
    let row = world.settles(&id, "done").await;
    assert_moved(&world, &world.there, &world.here, &row);
    assert!(everything(&world.there.project) == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_nobody_continues_is_removed_after_seven_days() {
    let mut world = World::new().await;
    world.session(&world.here);
    world.there.fake.fail_start.store(true, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    world.settles(&id, "stopped").await;
    world.here.hub = None;
    world.there.hub = None;
    for side in [&world.here, &world.there] {
        for part in ["source", "target", "moves"] {
            let file = side.home.join(format!("config/session-moves/{part}.json"));
            let Ok(text) = std::fs::read(&file) else {
                continue;
            };
            let mut rows: Value = serde_json::from_slice(&text).unwrap();
            let rows_in: Vec<&mut Value> = match &mut rows {
                Value::Array(rows) => rows.iter_mut().collect(),
                Value::Object(rows) => rows.values_mut().collect(),
                _ => panic!("not rows"),
            };
            for row in rows_in {
                let old = json!(row["at"].as_i64().unwrap() - 8 * 24 * 60 * 60 * 1000);
                row["at"] = old.clone();
                if part == "moves" {
                    row["updatedAt"] = old;
                }
            }
            std::fs::write(&file, rows.to_string()).unwrap();
        }
    }
    world.start_there().await;
    world.start_here().await;
    let row = world.settles_again(&id, "cancelled").await;
    assert!(row["why"].as_str().unwrap().contains("for 7 days"));
    // The other hub cleans up by itself after its start.
    for _ in 0..400 {
        if world.there.data("target").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    world.here.assert_clean();
    world.there.assert_clean();
}

/// Cut the cable in the middle of an upload of 8 MiB.
async fn cut_upload(world: &World) -> (String, u64) {
    let big: Vec<u8> = (0..8 * 1024 * 1024 / 16)
        .flat_map(|_| uuid::Uuid::new_v4().into_bytes())
        .collect();
    std::fs::write(world.here.project.join("big.bin"), big).unwrap();
    world.cable.left.store(5 * 1024 * 1024, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "stopped").await;
    assert_eq!(row["reached"], "sending");
    let there = &world.there.data("target")[0].join(DATA);
    let arrived = std::fs::metadata(there).unwrap().len();
    assert!(arrived >= 2 * 1024 * 1024, "{arrived}");
    assert!(row["totalBytes"].as_u64().unwrap() > 7 * 1024 * 1024);
    (id, arrived)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_goes_on_where_it_stopped_after_a_restart_there() {
    let mut world = World::new().await;
    world.session(&world.here);
    let (id, arrived) = cut_upload(&world).await;
    world.there.hub = None;
    world.start_there().await;
    world.connected().await;
    world.cable.passed.store(0, SeqCst);
    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "done").await;
    // Base64, made a little smaller by the link.
    let whole = 8 * 1024 * 1024;
    let passed = world.cable.passed.load(SeqCst);
    assert!(passed < (whole - arrived) * 3 / 2 + 512 * 1024, "{passed}");
    assert_moved(&world, &world.here, &world.there, &row);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_upload_leaves_nothing() {
    let mut world = World::new().await;
    world.session(&world.here);
    let (id, _) = cut_upload(&world).await;
    let before = everything(&world.here.project);
    world.there.hub = None;
    world.start_there().await;
    world.connected().await;
    world.go("sessions.moveCancel", &id).await;
    world.settles_again(&id, "cancelled").await;
    world.here.assert_clean();
    world.there.assert_clean();
    assert_eq!(world.there.journal("target").len(), 0);
    assert_eq!(world.here.journal("source").len(), 0);
    assert!(everything(&world.here.project) == before);
    // The session can be moved again.
    let id = world.begin(json!({"to": "box"})).await;
    world.settles(&id, "done").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_with_the_other_machine_off_says_what_stays_there() {
    let world = World::new().await;
    world.session(&world.here);
    let (id, _) = cut_upload(&world).await;
    world.go("sessions.moveCancel", &id).await;
    // It is not stopped meanwhile, or a client would offer to continue it.
    let row = world.row(&id).await;
    assert_eq!(row["cancelling"], true, "{row:#}");
    assert_eq!(row["state"], "sending", "{row:#}");
    let why = world
        .refused("sessions.moveResume", json!({"moveId": id}))
        .await;
    assert!(why.contains("being cancelled"), "{why}");
    let row = world.settles_again(&id, "cancelled").await;
    let notes = row["notes"].to_string();
    assert!(
        notes.contains("removes what was sent to it after 7 days"),
        "{notes}"
    );
    world.here.assert_clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_says_why_the_summary_that_was_chosen_is_not_the_one_that_was_sent() {
    let world = World::new().await;
    world.session(&world.there);
    *world.there.fake.instead.lock().unwrap() = Some("the agent is busy".into());
    let id = world.begin(json!({"from": "box"})).await;
    let row = world.settles(&id, "done").await;
    let notes = row["notes"].to_string();
    assert!(notes.contains("the agent is busy"), "{notes}");
    assert_moved(&world, &world.there, &world.here, &row);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_while_the_notes_are_written_leaves_nothing() {
    let world = World::new().await;
    let before = world.session(&world.here);
    world.here.fake.hold.send_replace("brief");
    let id = world.begin(json!({"to": "box"})).await;
    world.here.fake.wait_at("brief").await;
    let twice = json!({"sessionId": SESSION, "to": "box"});
    let why = world.refused("sessions.move", twice).await;
    assert!(why.contains("already being moved"), "{why}");
    world.go("sessions.moveCancel", &id).await;
    world.here.fake.hold.send_replace("");
    world.settles(&id, "cancelled").await;
    world.here.assert_clean();
    world.there.assert_clean();
    assert!(everything(&world.here.project) == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_launch_can_be_tried_again_or_cancelled() {
    let world = World::new().await;
    let before = world.session(&world.here);
    world.there.fake.fail_start.store(true, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "stopped").await;
    let why = row["why"].as_str().unwrap();
    assert!(why.contains("the agent did not start"), "{why}");
    assert_eq!(row["reached"], "unpacked");
    assert!(world.here.journal("source")[0]["released"].is_null());
    let folder = PathBuf::from(row["folder"].as_str().unwrap());
    assert!(folder.join("made-by-setup").exists());

    world.there.fake.fail_start.store(true, SeqCst);
    world.go("sessions.moveResume", &id).await;
    world.settles_again(&id, "stopped").await;
    assert_eq!(world.there.fake.setups.load(SeqCst), 1);
    // What the setup made does not count as somebody's work.
    world.go("sessions.moveCancel", &id).await;
    world.settles_again(&id, "cancelled").await;
    assert!(!folder.exists());
    world.here.assert_clean();
    world.there.assert_clean();
    assert!(everything(&world.here.project) == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_keeps_a_folder_somebody_worked_in() {
    let world = World::new().await;
    world.session(&world.here);
    for used in [false, true] {
        world.there.fake.fail_start.store(true, SeqCst);
        let id = world.begin(json!({"to": "box"})).await;
        let row = world.settles(&id, "stopped").await;
        let folder = PathBuf::from(row["folder"].as_str().unwrap());
        if used {
            world.there.fake.in_use.store(true, SeqCst);
        } else {
            std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        }
        world.go("sessions.moveCancel", &id).await;
        let row = world.settles_again(&id, "cancelled").await;
        assert!(
            row["notes"].to_string().contains("was left there"),
            "{row:#}"
        );
        assert!(folder.exists());
        assert_eq!(world.there.data("target"), Vec::<PathBuf>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_went_on_is_not_marked() {
    for by_turn in [true, false] {
        let world = World::new().await;
        world.session(&world.here);
        world.there.fake.hold.send_replace("setup");
        let id = world.begin(json!({"to": "box"})).await;
        world.there.fake.wait_at("setup").await;
        if by_turn {
            world.here.fake.change(|session| session.turn += "+");
        } else {
            std::fs::write(world.here.project.join("a.txt"), "later\n").unwrap();
        }
        world.there.fake.hold.send_replace("");
        let row = world.settles(&id, "done").await;
        assert_eq!(row["sourceChanged"], true);
        assert!(row["notes"].to_string().contains("not marked as continued"));
        assert_eq!(world.here.journal("source")[0]["released"], "changed");
        assert_eq!(world.there.fake.launches().len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_went_on_before_it_was_sent_stops_the_move() {
    let world = World::new().await;
    world.session(&world.here);
    let (id, _) = cut_upload(&world).await;
    std::fs::write(world.here.project.join("a.txt"), "later\n").unwrap();
    world.go("sessions.moveResume", &id).await;
    // The link is down, and the source is asked last.
    let row = world.settles_again(&id, "stopped").await;
    assert_eq!(row["reached"], "sending");
    let address = world.there.hub.as_ref().unwrap().ready().await.unwrap();
    *world.cable.to.lock().unwrap() = address;
    world.cable.left.store(u64::MAX, SeqCst);
    world.connected().await;
    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "stopped").await;
    let why = row["why"].as_str().unwrap();
    assert!(why.contains("went on after its work was packed"), "{why}");
    assert_eq!(world.there.fake.launches().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_moved_is_refused_before_anything_is_sent() {
    let world = World::new().await;
    world.session(&world.here);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let refused = async |ask: &Value, words: &str| {
        for method in ["sessions.moveCheck", "sessions.move"] {
            let why = world.refused(method, ask.clone()).await;
            assert!(why.contains(words), "{why}");
        }
    };
    for (activity, words) in [
        (Activity::Working, "in the middle of a turn"),
        (Activity::Approval, "waits for a permission"),
        (Activity::Question, "asked a question"),
    ] {
        world
            .here
            .fake
            .change(|session| session.activity = activity);
        refused(&ask, words).await;
    }
    world
        .here
        .fake
        .change(|session| session.activity = Activity::Idle);
    *world.here.fake.refuse.lock().unwrap() = Some("A Fleet Manager cannot be moved.".into());
    refused(&ask, "A Fleet Manager cannot").await;
    *world.here.fake.refuse.lock().unwrap() = None;

    world.there.fake.provider.lock().unwrap().authenticated = Some(false);
    refused(&ask, "claude is not logged in on box").await;
    world.there.fake.provider.lock().unwrap().found = false;
    refused(&ask, "claude is not installed on box").await;
    *world.there.fake.provider.lock().unwrap() = Provider {
        provider: "claude".into(),
        found: true,
        authenticated: None,
        note: String::new(),
    };
    let checked = world.call("sessions.moveCheck", ask.clone()).await.unwrap();
    assert!(checked["notes"].to_string().contains("not certain"));

    refused(
        &json!({"sessionId": SESSION, "to": "nobody"}),
        "no link named nobody",
    )
    .await;
    refused(
        &json!({"sessionId": SESSION}),
        "between this computer and one",
    )
    .await;
    refused(
        &json!({"sessionId": SESSION, "to": "box", "from": "box"}),
        "between this computer and one",
    )
    .await;
    refused(
        &json!({"sessionId": SESSION, "to": "box", "fullAccess": true}),
        "cannot have more access",
    )
    .await;
    refused(
        &json!({"sessionId": SESSION, "to": "box", "project": "/etc"}),
        "not one of the projects",
    )
    .await;

    // Without a saved link the name is only a suggestion.
    world.here.fake.links.lock().unwrap().clear();
    let checked = world.call("sessions.moveCheck", ask.clone()).await.unwrap();
    assert_eq!(checked["project"], Value::Null);
    assert_eq!(
        checked["candidates"][0]["path"],
        json!(world.there.project),
        "{checked:#}"
    );
    let why = world.refused("sessions.move", ask.clone()).await;
    assert!(why.contains("Pick one"), "{why}");

    // A merge that is not finished.
    std::fs::write(world.here.project.join(".git/MERGE_HEAD"), "0").unwrap();
    let why = world.refused("sessions.moveCheck", ask).await;
    assert!(why.to_lowercase().contains("merge"), "{why}");

    assert_eq!(
        world.call("sessions.moves", json!({})).await.unwrap()["moves"],
        json!([])
    );
    world.here.assert_clean();
    world.there.assert_clean();
}

/// Another project of the same name is refused before the agent is asked for
/// its notes, and no move is left to continue.
#[tokio::test(flavor = "multi_thread")]
async fn an_unrelated_project_is_refused_before_the_notes_are_written() {
    let world = World::new().await;
    world.session(&world.here);
    let there = &world.there.project;
    std::fs::remove_dir_all(there.join(".git")).unwrap();
    git(there, &["init", "-qb", "main"]);
    git(there, &["add", "."]);
    git(there, &["commit", "-qm", "another first"]);
    let ask = json!({"sessionId": SESSION, "to": "box", "project": there});
    for method in ["sessions.moveCheck", "sessions.move"] {
        let why = world.refused(method, ask.clone()).await;
        assert!(why.contains("no commit in common"), "{why}");
    }
    // Picked from the list, it was only a suggestion until now.
    world.here.fake.links.lock().unwrap().clear();
    let listed = json!({"sessionId": SESSION, "to": "box"});
    let checked = world.call("sessions.moveCheck", listed).await.unwrap();
    assert_eq!(checked["project"], Value::Null);
    assert_eq!(world.here.fake.briefs.load(SeqCst), 0);
    let moves = world.call("sessions.moves", json!({})).await.unwrap();
    assert_eq!(moves["moves"], json!([]));
    world.here.assert_clean();
    world.there.assert_clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn full_access_goes_along_only_when_it_is_asked_for() {
    let world = World::new().await;
    world.session(&world.here);
    world
        .here
        .fake
        .change(|session| session.launch.full_access = true);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let checked = world.call("sessions.moveCheck", ask).await.unwrap();
    assert_eq!(checked["fullAccessNow"], true);
    assert_eq!(checked["fullAccess"], false);
    assert!(
        checked["notes"]
            .to_string()
            .contains("The new one will ask")
    );
    for asked in [false, true] {
        let id = world.begin(json!({"to": "box", "fullAccess": asked})).await;
        world.settles(&id, "done").await;
        let launches = world.there.fake.launches();
        assert_eq!(launches.last().unwrap().2.full_access, asked);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_hub_or_a_smaller_link_is_said_plainly() {
    let world = World::with(Scope::Triage, true).await;
    world.session(&world.here);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let why = world.refused("sessions.move", ask.clone()).await;
    assert!(why.contains("does not have Full control there"), "{why}");

    let mut older = Options::default();
    older.listen = Some("127.0.0.1:0".parse().unwrap());
    older.token = "older".into();
    let older = Hub::start(older).unwrap();
    let mut options = world.here.options();
    options.config_dir = Some(world.here.home.join("other-config"));
    options.federation_peers = vec![Peer {
        name: "old".into(),
        url: format!("ws://{}/bus", older.ready().await.unwrap().unwrap()),
        token: "older".into(),
        dispatch: true,
    }];
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    while client.call("federation.peers", json!({})).await.unwrap()[0]["connected"] != true {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ask = json!({"sessionId": SESSION, "to": "old"});
    let why = client.call("sessions.move", ask).await.unwrap_err();
    assert!(why.to_string().contains("may be too old"), "{why}");
}

/// A connection to `hub` with `token`, as a linked hub or not.
async fn with_token(hub: &Side, token: &str, federated: bool) -> Client {
    let handle = hub.hub.as_ref().unwrap().handle();
    let connection = handle.connect_authenticated(token.to_owned(), federated);
    Client::from_connection(connection.await.unwrap())
}

const PARTS: [&str; 13] = [
    "moves.look",
    "moves.brief",
    "moves.pack",
    "moves.read",
    "moves.release",
    "moves.drop",
    "moves.folders",
    "moves.have",
    "moves.receive",
    "moves.write",
    "moves.unpack",
    "moves.start",
    "moves.discard",
];

#[tokio::test(flavor = "multi_thread")]
async fn only_a_full_control_link_or_the_user_may_move_anything() {
    let world = World::new().await;
    let before = world.session(&world.there);
    let tokens = world.there.tokens();
    let mint = |scope, label: &str| auth::mint(&tokens, scope, label).unwrap().token;
    let id = uuid::Uuid::new_v4().to_string();
    let params = json!({"moveId": id, "sessionId": SESSION, "have": [], "offset": 0});
    let mut others = Vec::new();
    for federated in [false, true] {
        for (scope, label) in [
            (Scope::View, "view"),
            (Scope::Triage, "triage"),
            (Scope::Operator, "session:agent"),
        ] {
            let token = mint(scope, label);
            others.push((
                format!("{label} {federated}"),
                with_token(&world.there, &token, federated).await,
                true,
                true,
            ));
        }
    }
    // The owner and a user's own device have no part methods, and a linked
    // hub cannot make this one drive.
    let operator = mint(Scope::Operator, "phone");
    others.push((
        "a device".into(),
        with_token(&world.there, &operator, false).await,
        true,
        false,
    ));
    others.push((
        "the owner".into(),
        with_token(&world.there, "owner-of-there", false).await,
        true,
        false,
    ));
    others.push((
        "a linked hub".into(),
        with_token(&world.there, &operator, true).await,
        false,
        true,
    ));
    for (who, client, no_parts, no_moves) in &others {
        let moves = [
            "sessions.moveCheck",
            "sessions.move",
            "sessions.moves",
            "sessions.moveResume",
            "sessions.moveCancel",
        ];
        let parts = PARTS.iter().filter(|_| *no_parts);
        for method in parts.chain(moves.iter().filter(|_| *no_moves)) {
            let why = client.call(method, params.clone()).await.unwrap_err();
            assert!(
                why.to_string().contains("not authorized"),
                "{who} {method}: {why}"
            );
        }
    }
    // Nor does a client's own call to another hub do for it.
    for method in PARTS {
        let why = world
            .refused(&format!("hub:box/{method}"), params.clone())
            .await;
        assert!(why.contains("not authorized"), "{method}: {why}");
    }
    assert_eq!(world.there.fake.briefs.load(SeqCst), 0);
    world.there.assert_clean();
    assert!(everything(&world.there.project) == before);
}

/// What a part method answered: `done`, or the refusal.
async fn part(client: &Client, method: &str, params: Value) -> Result<Value, String> {
    let answer = client.call(method, params).await.unwrap();
    match (answer.get("done"), answer.get("refused")) {
        (Some(done), None) => Ok(done.clone()),
        (None, Some(why)) => Err(why.as_str().unwrap().to_owned()),
        _ => panic!("{method}: {answer}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_hub_reaches_only_its_own_moves_and_cannot_send_too_much() {
    let world = World::new().await;
    world.session(&world.there);
    let tokens = world.there.tokens();
    let mint = |label: &str| auth::mint(&tokens, Scope::Operator, label).unwrap().token;
    let one = with_token(&world.there, &mint("one"), true).await;
    let two = with_token(&world.there, &mint("two"), true).await;
    let id = uuid::Uuid::new_v4().to_string();
    let project = json!({"project": world.there.project});
    let have = part(&one, "moves.have", project).await.unwrap();
    let source = json!({"moveId": id, "sessionId": SESSION, "have": have["ids"]});
    // Only the first step opens a move.
    let why = part(&one, "moves.pack", source.clone()).await.unwrap_err();
    assert!(why.contains("not known here"), "{why}");
    part(&one, "moves.brief", source.clone()).await.unwrap();
    let packed = part(&one, "moves.pack", source.clone()).await.unwrap();
    let manifest = packed["manifest"].clone();
    let digest = manifest["digest"].clone();

    // The other credential sees nothing of it.
    let read = json!({"moveId": id, "offset": 0});
    let release =
        json!({"moveId": id, "sessionId": "new", "digest": digest, "offset": 0, "have": []});
    let marked = part(&two, "moves.release", release.clone()).await.unwrap();
    assert_eq!(marked["released"], false);
    assert_eq!(marked["unknown"], true);
    for method in ["moves.brief", "moves.pack", "moves.read"] {
        let mut params = release.clone();
        params["sessionId"] = json!(SESSION);
        let why = part(&two, method, params).await.unwrap_err();
        assert!(why.contains("not known here"), "{method}: {why}");
    }
    part(&two, "moves.drop", read.clone()).await.unwrap();
    let why = part(
        &two,
        "moves.brief",
        json!({"moveId": uuid::Uuid::new_v4().to_string(), "sessionId": SESSION, "have": []}),
    );
    assert!(why.await.unwrap_err().contains("already being moved"));
    let chunk = part(&one, "moves.read", read).await.unwrap();
    assert_eq!(chunk["done"], true);

    // What is not a move id is never a file name.
    for bad in ["../../x", "", "A", "/etc", &id.to_uppercase()] {
        let mut params = source.clone();
        params["moveId"] = json!(bad);
        for method in ["moves.brief", "moves.pack", "moves.drop", "moves.discard"] {
            assert!(part(&one, method, params.clone()).await.is_err(), "{bad:?}");
        }
    }

    // As a target: not the project, too large, out of order, too many.
    let receive = |id: &str, project: &Path, manifest: &Value| json!({"moveId": id, "project": project, "sessionId": "theirs", "manifest": manifest});
    let own = &world.there.project;
    let new_id = || uuid::Uuid::new_v4().to_string();
    for project in [
        &world.there.home,
        &own.join(".git"),
        &own.join("../project"),
    ] {
        let ask = receive(&new_id(), project, &manifest);
        let why = part(&one, "moves.receive", ask).await.unwrap_err();
        assert!(why.contains("not one of the projects"), "{why}");
    }
    let mut large = manifest.clone();
    large["data"]["size"] = json!(u64::MAX);
    assert!(
        part(&one, "moves.receive", receive(&new_id(), own, &large))
            .await
            .is_err()
    );
    let target = new_id();
    let ask = receive(&target, own, &manifest);
    assert_eq!(
        part(&one, "moves.receive", ask.clone()).await.unwrap(),
        json!({"offset": 0})
    );
    let write = |offset: u64, data: &Value| json!({"moveId": target, "offset": offset, "data": data, "project": own});
    let data = &chunk["data"];
    assert!(part(&two, "moves.write", write(0, data)).await.is_err());
    for method in ["moves.unpack", "moves.start"] {
        let ask = json!({"moveId": target, "brief": "", "launch": {}});
        assert!(part(&two, method, ask.clone()).await.is_err());
        assert!(part(&one, method, ask).await.is_err(), "{method} too early");
    }
    assert!(part(&one, "moves.write", write(5, data)).await.is_err());
    let next = part(&one, "moves.write", write(0, data)).await.unwrap();
    assert_eq!(next["offset"], manifest["data"]["size"]);
    // More than was announced, or the same again.
    for offset in [0, next["offset"].as_u64().unwrap()] {
        assert!(
            part(&one, "moves.write", write(offset, data))
                .await
                .is_err()
        );
    }
    let huge = json!("A".repeat(3 * 1024 * 1024));
    assert!(part(&one, "moves.write", write(0, &huge)).await.is_err());
    for _ in 0..3 {
        let ask = receive(&new_id(), own, &manifest);
        part(&one, "moves.receive", ask).await.unwrap();
    }
    let ask = receive(&new_id(), own, &manifest);
    let why = part(&one, "moves.receive", ask).await.unwrap_err();
    assert!(why.contains("Too many moves"), "{why}");
    assert_eq!(world.there.data("target").len(), 4);

    // Full access cannot hide in a permission mode.
    part(&one, "moves.unpack", json!({"moveId": target}))
        .await
        .unwrap();
    let launch = json!({"provider": "claude", "permissionMode": "bypassPermissions"});
    let ask = json!({"moveId": target, "brief": "", "launch": launch});
    assert!(part(&one, "moves.start", ask).await.is_err());
    // Nor in one that is padded, or that nobody here knows.
    for mode in [
        "bypassPermissions ",
        "\u{a0}yolo",
        "acceptEdits ",
        "",
        "newMode",
    ] {
        let launch = json!({"provider": "claude", "permissionMode": mode});
        let ask = json!({"moveId": target, "brief": "", "launch": launch});
        let why = part(&one, "moves.start", ask).await.unwrap_err();
        assert!(why.contains("does not know the permission mode"), "{why}");
    }
    assert_eq!(world.there.fake.launches().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_that_is_not_on_the_list_is_refused_both_ways() {
    let world = World::new().await;
    for (side, way) in [(&world.here, "to"), (&world.there, "from")] {
        world.session(side);
        for (provider, mode) in [
            ("claude", "bypassPermissions "),
            ("antigravity", "bypassPermissions "),
            ("codex", " yolo"),
            ("claude", "newMode"),
        ] {
            side.fake.change(|session| {
                session.launch.provider = provider.into();
                session.launch.permission_mode = mode.into();
            });
            for fake in [&world.here.fake, &world.there.fake] {
                fake.provider.lock().unwrap().provider = provider.into();
            }
            let mut ask = json!({"sessionId": SESSION});
            ask[way] = json!("box");
            for method in ["sessions.moveCheck", "sessions.move"] {
                let why = world.refused(method, ask.clone()).await;
                assert!(
                    why.contains("does not know the permission mode"),
                    "{method} {provider} {mode:?}: {why}"
                );
            }
        }
    }
    world.here.assert_clean();
    world.there.assert_clean();
}

/// Make the rows of a hub that is off older.
fn age(side: &Side, part: &str, by: i64) {
    let file = side.home.join(format!("config/session-moves/{part}.json"));
    let mut rows: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for row in rows.as_array_mut().unwrap() {
        row["at"] = json!(row["at"].as_i64().unwrap() - by);
    }
    std::fs::write(&file, rows.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_starts_once_the_source_has_forgotten_the_move() {
    let mut world = World::new().await;
    world.session(&world.here);
    world.there.fake.fail_start.store(true, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "stopped").await;
    assert_eq!(row["reached"], "unpacked");
    world.here.hub = None;
    age(&world.here, "source", 2 * 60 * 60 * 1000);
    world.start_here().await;
    // Another hub moves the same session in the meantime.
    let token = auth::mint(&world.here.tokens(), Scope::Operator, "other hub").unwrap();
    let other = with_token(&world.here, &token.token, true).await;
    let ask = json!({"moveId": uuid::Uuid::new_v4().to_string(), "sessionId": SESSION});
    part(&other, "moves.brief", ask).await.unwrap();

    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "stopped").await;
    assert!(row["why"].as_str().unwrap().contains("not known here"));
    assert_eq!(world.there.fake.launches().len(), 0, "a second agent");
    world.go("sessions.moveCancel", &id).await;
    world.settles_again(&id, "cancelled").await;
    world.there.assert_clean();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_ends_when_its_source_can_never_be_marked() {
    // While the agent started, the source forgot the move or lost its link.
    for forgotten in [true, false] {
        let mut world = World::new().await;
        let (source, target, way) = match forgotten {
            true => (&world.here, &world.there, "to"),
            false => (&world.there, &world.here, "from"),
        };
        world.session(source);
        let target = target.fake.clone();
        target.hold.send_replace("started");
        let mut ask = json!({});
        ask[way] = json!("box");
        let id = world.begin(ask).await;
        target.wait_at("started").await;
        world.here.hub = None;
        target.hold.send_replace("");
        if forgotten {
            let file = world.here.home.join("config/session-moves/source.json");
            std::fs::write(file, "[]").unwrap();
            world.start_here().await;
        } else {
            let hub = Hub::start(world.here.options()).unwrap();
            hub.ready().await.unwrap();
            world.client = Some(Client::connect(&hub.handle()).await.unwrap());
            world.here.hub = Some(hub);
        }
        world.go("sessions.moveResume", &id).await;
        let row = world.settles_again(&id, "done").await;
        let notes = row["notes"].to_string();
        assert!(notes.contains("could not be marked"), "{notes}");
        assert_eq!(row["sourceChanged"], false);
        assert_eq!(target.launches().len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_allows_it_again_is_still_marked() {
    let world = World::new().await;
    world.session(&world.there);
    let target = &world.here.fake;
    target.hold.send_replace("started");
    let id = world.begin(json!({"from": "box"})).await;
    target.wait_at("started").await;
    let tokens = std::fs::read_to_string(world.there.tokens()).unwrap();
    let less = tokens.replace("\"operator\"", "\"triage\"");
    assert_ne!(less, tokens);
    std::fs::write(world.there.tokens(), less).unwrap();
    // The open link still has what it began with until this is noticed.
    tokio::time::sleep(Duration::from_secs(6)).await;
    target.hold.send_replace("");
    let row = world.settles(&id, "stopped").await;
    assert_eq!(row["reached"], "started");
    assert!(row["why"].as_str().unwrap().contains("Full control"));

    std::fs::write(world.there.tokens(), tokens).unwrap();
    // The link connects again with the access it has now.
    let mut row = Value::Null;
    for _ in 0..100 {
        row = world.row(&id).await;
        match row["state"].as_str() {
            Some("done") => break,
            Some("stopped") => world.go("sessions.moveResume", &id).await,
            _ => (),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(row["state"], "done", "{row:#}");
    assert!(!row["notes"].to_string().contains("could not be marked"));
    let marked = &world.there.journal("source")[0]["released"]["continuedOn"];
    assert_eq!(marked["sessionId"], row["newSessionId"]);
    assert_eq!(target.launches().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_that_did_not_arrive_are_kept_and_nothing_starts_again() {
    // Also when it is a cancel that finds out that the session started.
    for cancelled in [false, true] {
        let mut world = World::new().await;
        world.session(&world.here);
        world.there.fake.deaf.store(true, SeqCst);
        if cancelled {
            world.there.fake.hold.send_replace("started");
        }
        let id = world.begin(json!({"to": "box"})).await;
        if cancelled {
            world.there.fake.wait_at("started").await;
            world.cable.unplug();
            world.there.hub = None;
            world.settles(&id, "stopped").await;
            world.there.fake.hold.send_replace("");
            world.start_there().await;
            world.connected().await;
            world.go("sessions.moveCancel", &id).await;
            world.settles_again(&id, "stopped").await;
            world.go("sessions.moveResume", &id).await;
        }
        let row = world.settles_again(&id, "done").await;
        assert!(
            row["notes"]
                .to_string()
                .contains("may not have got its notes")
        );
        let file = PathBuf::from(row["notesFile"].as_str().unwrap());
        let launches = world.there.fake.launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), launches[0].3);
        // A restart keeps them, and seven days do not.
        world.there.hub = None;
        world.start_there().await;
        assert!(file.exists());
        world.there.hub = None;
        age(&world.there, "target", 8 * 24 * 60 * 60 * 1000);
        world.start_there().await;
        assert!(!file.exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_that_could_not_be_saved_can_still_be_continued() {
    let world = World::new().await;
    world.session(&world.here);
    world.there.fake.hold.send_replace("start");
    world.there.fake.fail_start.store(true, SeqCst);
    let id = world.begin(json!({"to": "box"})).await;
    world.there.fake.wait_at("start").await;
    let going_on = world
        .refused("sessions.moveResume", json!({"moveId": id}))
        .await;
    assert!(going_on.contains("going on already"), "{going_on}");
    // Nothing can be written over a folder.
    let file = world.here.home.join("config/session-moves/moves.json");
    let aside = file.with_extension("aside");
    std::fs::rename(&file, &aside).unwrap();
    std::fs::create_dir_all(file.join("in the way")).unwrap();
    world.there.fake.hold.send_replace("");
    let row = world.settles(&id, "stopped").await;
    assert!(row["why"].as_str().unwrap().contains("could not be saved"));
    std::fs::remove_dir_all(&file).unwrap();
    std::fs::rename(&aside, &file).unwrap();
    world.go("sessions.moveResume", &id).await;
    let row = world.settles_again(&id, "done").await;
    assert_moved(&world, &world.here, &world.there, &row);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_other_hub_says_is_cleaned_before_it_is_shown() {
    let world = World::new().await;
    world.session(&world.there);
    let nasty = format!("\u{1b}[2Jno\u{202e}pe {}", "x".repeat(10_000));
    *world.there.fake.refuse.lock().unwrap() = Some(nasty.clone());
    let ask = json!({"sessionId": SESSION, "from": "box"});
    let why = world.refused("sessions.moveCheck", ask.clone()).await;
    let bad = |c: char| c.is_control() || c == '\u{202e}';
    assert!(why.contains("pe xx") && !why.contains(bad), "{why}");
    assert!(why.chars().count() < 4200);
    *world.there.fake.refuse.lock().unwrap() = None;

    let name = format!("a\u{1b}[31m\u{202e}{}.env", "n".repeat(100));
    std::fs::write(world.there.project.join(".git/info/exclude"), "*.env").unwrap();
    std::fs::write(world.there.project.join(&name), "x").unwrap();
    git(&world.there.project, &["branch", "side\u{202e}ways"]);
    let checked = world.call("sessions.moveCheck", ask).await.unwrap();
    let stays = &checked["staysBehind"];
    assert_eq!(stays["ignored"]["count"], 2);
    assert!(!checked.to_string().contains("\\u001b"), "{checked:#}");
    assert!(!checked.to_string().contains('\u{202e}'), "{checked:#}");
    for key in [
        "tags",
        "lfsContents",
        "lfsUnchecked",
        "lfsFiles",
        "emptyFolders",
        "unmarkedFiles",
        "lineEndings",
    ] {
        assert!(!stays[key].is_null(), "{key}: {stays:#}");
    }
    assert_eq!(stays["ignored"]["bytesComplete"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_move_says_what_only_packing_could_find() {
    let world = World::new().await;
    world.session(&world.here);
    let p = &world.here.project;
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 9\n",
        "a".repeat(64)
    );
    std::fs::write(p.join(".gitattributes"), "*.big filter=lfs -text\n").unwrap();
    std::fs::write(p.join("old.big"), pointer).unwrap();
    git(p, &["add", ".gitattributes", "old.big"]);
    git(p, &["commit", "-qm", "big"]);
    git(p, &["rm", "-q", "old.big"]);
    git(p, &["commit", "-qm", "not big"]);
    git(p, &["tag", "mine"]);
    std::fs::create_dir(p.join("empty")).unwrap();
    // A submodule whose commit only a tag has.
    let module = p.join("module");
    std::fs::create_dir(&module).unwrap();
    git(&module, &["init", "-qb", "main"]);
    git(&module, &["commit", "-qm", "one", "--allow-empty"]);
    git(&module, &["tag", "v1"]);
    git(p, &["-c", "advice.addEmbeddedRepo=false", "add", "module"]);
    git(p, &["commit", "-qm", "module", "--", "module"]);
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let unproven = "submodule commits that may be on no remote";
    let checked = world.call("sessions.moveCheck", ask).await.unwrap();
    assert!(
        checked["notes"].to_string().contains(unproven),
        "{checked:#}"
    );
    world
        .here
        .fake
        .change(|session| session.folder = p.join("empty"));

    let id = world.begin(json!({"to": "box"})).await;
    let row = world.settles(&id, "done").await;
    let notes = row["notes"].to_string();
    for words in [
        "local tags (1)",
        "contents of Git LFS files that are not on disk (1)",
        "The new session starts in the top folder of the project.",
    ] {
        assert_eq!(notes.matches(words).count(), 1, "{words}: {notes}");
    }
    assert_eq!(notes.matches("git stashes (1)").count(), 1, "{notes}");
    assert_eq!(notes.matches(unproven).count(), 1, "{notes}");
    let launched = &world.there.fake.launches()[0];
    let folder = PathBuf::from(row["folder"].as_str().unwrap());
    assert!(folder.join("a.txt").exists() && !folder.join("empty").exists());
    assert_eq!(launched.1, folder);
    assert!(launched.3.contains("local tags (1)"), "{}", launched.3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_says_that_the_agent_writes_the_notes() {
    let world = World::new().await;
    world.session(&world.here);
    let mut ask = json!({"sessionId": SESSION, "to": "box"});
    let words = "adds a turn to its conversation";
    let checked = world.call("sessions.moveCheck", ask.clone()).await.unwrap();
    assert!(checked["notes"].to_string().contains(words), "{checked:#}");
    for brief in ["summary", "digest"] {
        ask["brief"] = json!(brief);
        let checked = world.call("sessions.moveCheck", ask.clone()).await.unwrap();
        assert!(!checked["notes"].to_string().contains(words), "{checked:#}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_cannot_be_read_stops_moves_and_not_the_hub() {
    let mut world = World::new().await;
    world.session(&world.here);
    world.here.hub = None;
    let file = world.here.home.join("config/session-moves/source.json");
    std::fs::write(&file, "not a record").unwrap();
    world.start_here().await;
    let ask = json!({"sessionId": SESSION, "to": "box"});
    let why = world.refused("sessions.move", ask).await;
    assert!(why.contains("cannot be moved now"), "{why}");
    assert_eq!(std::fs::read(&file).unwrap(), b"not a record");
}

/// A hub with real sessions, whose agent is a made-up `claude`: moved away
/// from it, and to it. In a process of its own, for its environment.
#[test]
fn real_sessions_leave_and_arrive() {
    if std::env::var_os("WKS_MOVE_FIXTURE").is_some() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        return runtime.block_on(real_sessions());
    }
    use claudemon::child_env::SanitizeChildEnvironment;
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let python = std::process::Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .scrub_host_authority()
        .output()
        .unwrap();
    let python = String::from_utf8(python.stdout).unwrap();
    let binary = root.path().join("claude");
    // It also writes a handoff brief where it is asked to.
    let source = include_str!("fixtures/fake_claude_title_session.py").replace(
        "    emit({\"type\": \"stream_event\"",
        concat!(
            "    words = json.dumps(frame).split(\"handoff brief to \")\n",
            "    if len(words) > 1:\n",
            "        Path(words[1].split(\" \")[0]).write_text(\"My own notes.\")\n",
            "    emit({\"type\": \"stream_event\""
        ),
    );
    std::fs::write(&binary, format!("#!{}\n{source}", python.trim())).unwrap();
    std::fs::set_permissions(&binary, PermissionsExt::from_mode(0o700)).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &exact_name!("real_sessions_leave_and_arrive")])
        .arg("--nocapture")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.path().display()))
        .env("HOME", root.path().join("home"))
        .env("WKS_MOVE_FIXTURE", root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn real_sessions() {
    use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
    let mut world = World::unlinked(Scope::Operator, true).await;
    let setup = json!({"agents": {"worktreeRoot": world.there.home.join("trees")},
        "projects": {world.there.project.to_str().unwrap(): {"worktreeSetup": ["touch made-by-setup"]}},
        "claude": {"transport": "stream"}});
    let file = world.there.home.join("config/config.yaml");
    workspacer_hub::services::shell::config::Config::open(file)
        .save(setup, true)
        .unwrap();
    let mut options = world.there.options();
    options.move_host = None;
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "owner-of-there".into();
    let engine = ServeConfig {
        host: "127.0.0.1".into(),
        hook_port: 0,
        api_port: 0,
        db_path: world.there.home.join("sessions.db"),
    };
    let quiet = EngineOptions {
        usage_poll_on_boot: Some(false),
    };
    let there = workspacer_hub::backend::Backend::start(engine, quiet, options)
        .await
        .unwrap();
    let address = there.handle().ready().await.unwrap().unwrap();
    while there.handle().health().await.unwrap()["launchReady"] != true {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    *world.cable.to.lock().unwrap() = Some(address);
    world.start_here().await;
    let owner = Client::connect_remote(&format!("ws://{address}/bus"), "owner-of-there")
        .await
        .unwrap();
    let row = async |id: &str| {
        owner
            .call("sessions.snapshot", json!({"sessionId": id}))
            .await
            .unwrap_or(Value::Null)
    };
    let idle = async |id: &str| {
        for _ in 0..400 {
            let row = row(id).await;
            if row["mode"] == "input" && !row["lastTurn"].is_null() {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never idle: {:#}", row(id).await);
    };

    // Away from it.
    let spawn = json!({"cwd": world.there.project, "provider": "claude", "transport": "stream",
        "permissionMode": "acceptEdits", "label": "Real", "message": "Begin."});
    let spawned = owner.call("launch.spawn", spawn).await.unwrap();
    let old = spawned["sessionId"].as_str().unwrap();
    idle(old).await;
    std::fs::write(world.there.project.join("a.txt"), "changed there\n").unwrap();
    let before = everything_at_rest(&world.there.project);
    let begun = json!({"sessionId": old, "from": "box"});
    let begun = world.call("sessions.move", begun).await.unwrap();
    let id = begun["moveId"].as_str().unwrap();
    let done = world.settles(id, "done").await;
    assert_eq!(done["title"], "Real", "{done:#}");
    assert_eq!(done["sourceChanged"], false, "{done:#}");
    let (new, folder, launch, message) = world.here.fake.launches().remove(0);
    assert_eq!(launch.permission_mode, "acceptEdits");
    assert!(message.contains("My own notes."), "{message}");
    let copied = std::fs::read_to_string(folder.join("a.txt")).unwrap();
    assert_eq!(copied, "changed there\n");
    // Its last turn, for the notes, is all that is new: a checkpoint, which
    // the hub keeps in git's folder for every turn.
    let after = everything_at_rest(&world.there.project);
    let new_files: Vec<_> = after
        .keys()
        .filter(|path| !before.contains_key(*path))
        .collect();
    let changed: Vec<_> = before
        .iter()
        .filter(|(path, was)| after.get(*path) != Some(was))
        .map(|(path, _)| path)
        .collect();
    assert!(changed.is_empty(), "{changed:?}");
    let checkpoint = |path: &&&PathBuf| path.starts_with(world.there.project.join(".git"));
    assert!(
        new_files.iter().all(|path| checkpoint(&path)),
        "{new_files:?}"
    );
    let marked = row(old).await;
    assert_eq!(marked["continuedOn"]["sessionId"], json!(new), "{marked:#}");
    assert_eq!(marked["mode"], "input", "it was not stopped");

    // Those who are waited for there stay there.
    let child = json!({"cwd": world.there.project, "provider": "claude", "transport": "stream",
        "message": "Help.", "parentSessionId": old});
    let child = owner.call("launch.spawn", child).await.unwrap();
    idle(child["sessionId"].as_str().unwrap()).await;
    let manager = json!({"cwd": world.there.project, "provider": "claude", "transport": "stream",
        "message": "Lead.", "manager": true});
    let manager = owner.call("launch.spawn", manager).await.unwrap();
    let manager = manager["sessionId"].as_str().unwrap();
    idle(manager).await;
    for (session, words) in [
        (old, "Agents this session started"),
        (manager, "A Fleet Manager cannot be moved"),
        ("nobody", "no such session"),
    ] {
        let ask = json!({"sessionId": session, "from": "box"});
        let why = world.refused("sessions.move", ask).await;
        assert!(why.contains(words), "{why}");
    }

    // And to it.
    git(&world.there.project, &["checkout", "-q", "--", "a.txt"]);
    world.session(&world.here);
    let id = world.begin(json!({"to": "box", "brief": "summary"})).await;
    let done = world.settles(&id, "done").await;
    let new = done["newSessionId"].as_str().unwrap();
    let arrived = idle(new).await;
    assert_eq!(arrived["cwd"], done["folder"], "{arrived:#}");
    assert_eq!(arrived["movedFrom"]["sessionId"], SESSION);
    assert_eq!(arrived["label"], "Fix the thing");
    let folder = Path::new(done["folder"].as_str().unwrap());
    assert_same_work(&world.here.project, folder);
    let said = owner
        .call("sessions.conversation", json!({"sessionId": new}))
        .await
        .unwrap();
    let first = said["items"][0]["text"].as_str().unwrap();
    assert!(first.contains("You continue the work"), "{said}");
    assert!(workspacer_kernel::user_request::is_generated(first));

    // The new session's folder is a worktree: its project is offered once.
    let checked = json!({"sessionId": SESSION, "to": "box"});
    let checked = world.call("sessions.moveCheck", checked).await.unwrap();
    assert_eq!(
        checked["project"],
        json!(world.there.project),
        "{checked:#}"
    );

    // Both are deleted there: what is left of the moves are ids and digests.
    let folders = ["project", "trees"].map(|name| world.there.home.join(name));
    let texts = ["Real", "Fix the thing", "wks/"].map(str::to_owned);
    let named = |side: &Side, part: &str| {
        let rows = json!(side.journal(part)).to_string();
        let folders = folders.iter().map(|folder| folder.display().to_string());
        let words = texts.iter().cloned().chain(folders);
        words
            .filter(|word| rows.contains(word.as_str()))
            .collect::<Vec<_>>()
    };
    assert!(!named(&world.here, "moves").is_empty() && !named(&world.there, "target").is_empty());
    for session in [old, new] {
        let id = json!({"sessionId": session});
        owner.call("sessions.close", id.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Err(error) = world.call("hub:box/sessions.forget", id.clone()).await {
                assert!(error.to_string().contains("still running"), "{error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(named(&world.there, "source"), Vec::<String>::new());
    assert_eq!(named(&world.there, "target"), Vec::<String>::new());
    assert!(world.here.journal("moves").is_empty());
    // Asked again, as after a lost answer, it still says what it started.
    let target = &world.there.journal("target")[0];
    assert_eq!(target["sessionId"], new);
    drop(there);
}
