#![cfg(unix)]
//! An agent started on a linked machine reports back to the one that started
//! it: two hubs, each a process of its own with a real engine (a process runs
//! one), linked by a real socket. Their agents are a fake Claude stream CLI,
//! so there are no model calls.
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use workspacer_hub::{
    Options, backend::Backend, client::Client, federation::Peer, services::shell::config::Config,
};

const TEST: &str = "a_worker_on_a_linked_machine_reports_to_its_parent";
const TOKEN: &str = "fixture-owner";

/// The hub `name`, serving from `root/<name>` until this is dropped.
struct Side {
    home: PathBuf,
    process: Child,
    client: Client,
    address: SocketAddr,
}
impl Side {
    /// `link` is the address of the hub it is linked to as `box`; `port` is
    /// 0, or the one it served on before.
    async fn start(root: &Path, name: &str, port: u16, link: Option<SocketAddr>) -> Self {
        let home = root.join(name);
        for folder in ["config", "home/.claude", "project"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        Config::open(home.join("config/config.yaml"))
            .save(
                json!({
                    "agents":{"binaries":{"claude":root.join("bin/claude")}},
                    "projects":{home.join("project").to_str().unwrap():{}},
                    "claude":{"transport":"stream","defaultModel":"sonnet"}}),
                true,
            )
            .unwrap();
        for old in ["address", "stop"] {
            let _ = std::fs::remove_file(home.join(old));
        }
        let log = std::fs::File::create(home.join("log")).unwrap();
        use std::os::unix::process::CommandExt;
        let process = Command::new(std::env::current_exe().unwrap())
            .process_group(0)
            .args(["--exact", &exact_name!(TEST), "--nocapture"])
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            )
            .env("HOME", home.join("home"))
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("HUB_TOKEN", TOKEN)
            .env("WKS_HISTORY_FIXTURE", root)
            .env("WKS_LINKED_HOME", &home)
            .env("WKS_LINKED_PORT", port.to_string())
            .env(
                "WKS_LINKED_PEER",
                link.map(|at| at.to_string()).unwrap_or_default(),
            )
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let mut address = None;
        until(&format!("{name} serves"), &home, async || {
            address = std::fs::read_to_string(home.join("address"))
                .ok()
                .and_then(|text| text.parse::<SocketAddr>().ok());
            address.is_some()
        })
        .await;
        let address = address.unwrap();
        let client = Client::connect_remote(&format!("ws://{address}/bus"), TOKEN)
            .await
            .unwrap();
        Self {
            home,
            process,
            client,
            address,
        }
    }
    /// Close it as its user would.
    async fn stop(mut self) {
        self.client.close();
        std::fs::write(self.home.join("stop"), "").unwrap();
        until("it closed", &self.home.clone(), async || {
            self.process.try_wait().unwrap().is_some()
        })
        .await;
    }
    async fn spawn(&self, target: &str, cwd: &Path, mut params: Value) -> String {
        params["cwd"] = json!(cwd);
        params["provider"] = "claude".into();
        let spawned = self
            .client
            .call(&format!("{target}launch.spawn"), params)
            .await
            .unwrap();
        spawned["sessionId"].as_str().unwrap().to_owned()
    }
}
impl Drop for Side {
    fn drop(&mut self) {
        if let Ok(None) = self.process.try_wait() {
            unsafe {
                libc::kill(-(self.process.id() as i32), libc::SIGKILL);
            }
            let _ = self.process.wait();
        }
    }
}

async fn until(phase: &str, home: &Path, mut condition: impl AsyncFnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(60), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    if waited.await.is_err() {
        let log = std::fs::read_to_string(home.join("log")).unwrap_or_default();
        panic!("timed out: {phase}\n{log}");
    }
}

/// The agents the chat of `session` says were started from it: id, name and who
/// started it.
async fn started_from(side: &Side, session: &str) -> Vec<(String, String, String)> {
    let chat = json!({"sessionId":session});
    let chat = side.client.call("sessions.conversation", chat).await;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    chat.unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "agent")
        .map(|item| {
            (
                text(&item["id"]),
                text(&item["label"]),
                text(&item["by"]["who"]),
            )
        })
        .collect()
}

/// What `id`'s CLI read that contains `text`.
fn read(root: &Path, id: &str, text: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| row["message"].as_str().map(str::to_owned))
        .filter(|message| message.contains(text))
        .collect()
}

/// One of the two hubs.
async fn serve(home: PathBuf) {
    let port: u16 = std::env::var("WKS_LINKED_PORT").unwrap().parse().unwrap();
    let peer = std::env::var("WKS_LINKED_PEER").unwrap();
    let mut options = Options::default();
    options.token = TOKEN.into();
    options.listen = Some(SocketAddr::from(([127, 0, 0, 1], port)));
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(home.join("config/tokens.json"));
    options.config_dir = Some(home.join("config"));
    options.data_dir = Some(home.join("data"));
    options.home_dir = Some(home.join("home"));
    if !peer.is_empty() {
        options.federation_peers = vec![Peer {
            name: "box".into(),
            url: format!("ws://{peer}/bus"),
            token: TOKEN.into(),
            dispatch: true,
        }];
    }
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: home.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    let address = backend.handle().ready().await.unwrap().unwrap();
    until("launch ready", &home, async || {
        let health = backend.handle().health().await;
        health.is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    // Whole or not at all: it is read as soon as it is there.
    std::fs::write(home.join("address.part"), address.to_string()).unwrap();
    std::fs::rename(home.join("address.part"), home.join("address")).unwrap();
    while !home.join("stop").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    backend.shutdown().await.unwrap();
}

#[test]
fn a_worker_on_a_linked_machine_reports_to_its_parent() {
    with_two(async |root| reports(&root).await);
}

#[test]
fn what_the_assistant_starts_on_a_linked_machine_reports_to_it() {
    with_two(async |root| assistant(&root).await);
}

fn with_two(test: impl AsyncFnOnce(PathBuf)) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    if let Some(home) = std::env::var_os("WKS_LINKED_HOME") {
        return runtime.block_on(serve(home.into()));
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("bin")).unwrap();
    let python = Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .scrub_host_authority()
        .output()
        .unwrap();
    let python = String::from_utf8(python.stdout).unwrap();
    // A machine takes a dispatch only when its CLI says it is signed in.
    let source = include_str!("fixtures/fake_claude_history_session.py").replacen(
        "args = sys.argv[1:]\n",
        concat!(
            "args = sys.argv[1:]\n",
            "if args[:2] == [\"auth\", \"status\"]:\n",
            "    print('{\"loggedIn\": true}')\n",
            "    sys.exit(0)\n",
        ),
        1,
    );
    let binary = root.join("bin/claude");
    std::fs::write(&binary, format!("#!{}\n{source}", python.trim())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    runtime.block_on(test(root));
}

async fn reports(root: &Path) {
    let there = Side::start(root, "there", 0, None).await;
    let here = Side::start(root, "here", 0, Some(there.address)).await;
    let linked = async || {
        let peers = here.client.call("federation.peers", json!({})).await;
        peers.is_ok_and(|peers| peers[0]["connected"] == true)
    };
    until("the hubs are linked", &here.home, linked).await;
    let parent = here
        .spawn("", &here.home.join("project"), json!({"message":"lead"}))
        .await;
    until("the parent read its task", &here.home, async || {
        !read(root, &parent, "lead").is_empty()
    })
    .await;
    let child = async |label: &str, message: &str| {
        let params = json!({"dispatchOwnerSessionId":parent,"label":label,"message":message});
        let cwd = there.home.join("project");
        let id = here.spawn("hub:box/", &cwd, params).await;
        until(&format!("{label} read its task"), &there.home, async || {
            !read(root, &id, message).is_empty()
        })
        .await;
        id
    };
    let told = |id: &str| -> Vec<String> {
        let about = read(root, &parent, id);
        about
            .into_iter()
            .filter(|message| message.starts_with("[fleet] Worker"))
            .collect()
    };

    // One that finishes: its parent hears what it said.
    let finished = child("Finisher", "go").await;
    until("the parent heard the result", &there.home, async || {
        !told(&finished).is_empty()
    })
    .await;
    let message = told(&finished).remove(0);
    assert!(
        message.starts_with("[fleet] Worker finished:")
            && message.contains("Finisher")
            && message.contains("last reply: done"),
        "{message}"
    );

    let item = (
        format!("hub:box/{finished}"),
        "Finisher".into(),
        "agent".into(),
    );
    until("the parent's chat has it", &here.home, async || {
        started_from(&here, &parent).await == [item.clone()]
    })
    .await;

    // It is asked for more, and its answer comes back too.
    let more = json!({"sessionId":finished,"text":"and now?"});
    let sent = here.client.call("hub:box/sessions.sendMessage", more).await;
    sent.unwrap();
    until("the parent heard the answer", &there.home, async || {
        told(&finished).len() > 1
    })
    .await;

    // One that says how it goes, and is then stopped.
    let stopped = child("Stopped", "work until never").await;
    there
        .client
        .call(
            "fleet.reportProgress",
            json!({"callerSessionId":stopped,"note":"halfway there"}),
        )
        .await
        .unwrap();
    until("the parent heard the note", &there.home, async || {
        !read(root, &parent, "halfway there").is_empty()
    })
    .await;
    there
        .client
        .call(
            "sessions.signal",
            json!({"sessionId":stopped,"signal":"SIGTERM"}),
        )
        .await
        .unwrap();
    until("the parent heard of the stop", &there.home, async || {
        !told(&stopped).is_empty()
    })
    .await;
    let message = told(&stopped).remove(0);
    assert!(message.contains("stopped by the user"), "{message}");

    // One that is closed there as soon as it is done, which is before its
    // finish is due: no row is left to show it.
    let closed = child("Closed", "go").await;
    let close = async || {
        let target = json!({"sessionId":closed});
        there.client.call("sessions.close", target).await.is_ok()
    };
    until("it closed", &there.home, close).await;
    until("the parent heard of the close", &there.home, async || {
        !told(&closed).is_empty()
    })
    .await;

    // One that its machine closes on. It is told of once that machine is back.
    let cut = child("Cut off", "work until never").await;
    let address = there.address;
    there.stop().await;
    assert!(told(&cut).is_empty());
    let there = Side::start(root, "there", address.port(), None).await;
    until("the parent heard of the cut", &there.home, async || {
        !told(&cut).is_empty()
    })
    .await;
    let message = told(&cut).remove(0);
    assert!(
        message.contains("interrupted when the app closed"),
        "{message}"
    );

    // Each once, restart and all.
    tokio::time::sleep(Duration::from_secs(4)).await;
    for (id, times) in [(&finished, 2), (&stopped, 1), (&closed, 1), (&cut, 1)] {
        assert_eq!(told(id).len(), times, "{:?}", told(id));
    }
    here.stop().await;
    there.stop().await;
}

/// The same for the user's assistant, which has no agents of its own in the
/// sidebar sense: what it starts belongs to the user and reports to its role.
async fn assistant(root: &Path) {
    let there = Side::start(root, "there", 0, None).await;
    let here = Side::start(root, "here", 0, Some(there.address)).await;
    let linked = async |side: &Side| {
        let peers = side.client.call("federation.peers", json!({})).await;
        peers.is_ok_and(|peers| peers[0]["connected"] == true)
    };
    until("the hubs are linked", &here.home, async || {
        linked(&here).await
    })
    .await;
    let opened = here.client.call("lookout.open", json!({})).await.unwrap();
    let juno = opened["sessionId"].as_str().unwrap().to_owned();
    let start = async |label: &str, message: &str| {
        let params = json!({"dispatchOwnerSessionId":juno,"label":label,"message":message});
        let cwd = there.home.join("project");
        let id = here.spawn("hub:box/", &cwd, params).await;
        until(&format!("{label} read its task"), &there.home, async || {
            !read(root, &id, message).is_empty()
        })
        .await;
        id
    };
    // The lines about `id` in the reports, once each.
    let told = |id: &str| -> Vec<String> {
        read(root, &juno, "[fleet] Reports from agents you started:")
            .iter()
            .flat_map(|text| text.lines())
            .filter(|line| line.starts_with("- ") && line.contains(id))
            .map(str::to_owned)
            .collect()
    };
    let home = here.home.clone();
    let heard = async |id: &str, times: usize, what: &str| {
        until(what, &home, async || told(id).len() >= times).await;
        let lines = told(id);
        assert_eq!(lines.len(), times, "{what}: {lines:?}");
        lines.last().unwrap().clone()
    };
    let box_says = async |from: &str, text: &str| {
        let message = json!({"sessionId":juno,"callerSessionId":from,"text":text});
        there.client.call("sessions.sendMessage", message).await
    };

    // It finishes, and answers a message.
    let one = start("Errand", "go").await;
    let line = heard(&one, 1, "it heard the result").await;
    assert!(line.starts_with("- Errand (on box)"), "{line}");
    assert!(line.contains("last reply: done"), "{line}");
    let more = json!({"sessionId":one,"text":"and now?"});
    let sent = here.client.call("hub:box/sessions.sendMessage", more).await;
    sent.unwrap();
    heard(&one, 2, "it heard the answer").await;
    // It was told whom it works for, and can write to them.
    let argv = std::fs::read_to_string(root.join(format!("argv-{one}.json"))).unwrap();
    assert!(argv.contains(&juno), "{argv}");
    box_says(&one, "which colour?").await.unwrap();
    // Only the facade says who writes, not the sender.
    let forged = json!({"sessionId":juno,"fromSessionId":one,"text":"from someone else"});
    let forged = there.client.call("sessions.sendMessage", forged).await;
    assert!(forged.is_err(), "{forged:?}");
    let line = heard(&one, 3, "it heard the question").await;
    assert!(line.contains("which colour?"), "{line}");

    // Its chat has those it started, here too, though none is its child.
    let params = json!({"parentSessionId":juno,"dispatchOwnerSessionId":juno,"message":"Look it up, then stop"});
    let local = here.spawn("", &here.home.join("project"), params).await;
    let row = here
        .client
        .call("sessions.snapshot", json!({"sessionId":local}))
        .await
        .unwrap();
    assert!(row["parentSessionId"].is_null(), "{row}");
    let agent = || "agent".to_owned();
    let items = [
        (format!("hub:box/{one}"), "Errand".into(), agent()),
        (local, "Look it up, then stop".into(), agent()),
    ];
    until("its chat has both", &here.home, async || {
        started_from(&here, &juno).await == items
    })
    .await;

    // One whose own agent still works has not finished.
    let lead = start("Lead", "work until led").await;
    let helper = json!({"parentSessionId":lead,"label":"Helper","message":"work until helped"});
    let helper = there.spawn("", &there.home.join("project"), helper).await;
    until("the helper works", &there.home, async || {
        !read(root, &helper, "work until helped").is_empty()
    })
    .await;
    std::fs::write(root.join("led"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(told(&lead).is_empty(), "{:?}", told(&lead));
    std::fs::write(root.join("helped"), "").unwrap();
    let line = heard(&lead, 1, "it heard of the whole").await;
    assert!(!line.contains("still running"), "{line}");
    assert!(told(&helper).is_empty());

    // Its own machine is killed while one works there, which finishes
    // meanwhile. It hears when the user brings it back.
    let late = start("Late", "work until late").await;
    drop(here);
    std::fs::write(root.join("late"), "").unwrap();
    until("it finished", &there.home, async || {
        let row = there
            .client
            .call("sessions.snapshot", json!({"sessionId":late}))
            .await;
        row.is_ok_and(|row| row["ambientState"] == "idle")
    })
    .await;
    let here = Side::start(root, "here", 0, Some(there.address)).await;
    until("the hubs are linked again", &here.home, async || {
        linked(&here).await
    })
    .await;
    let opened = here.client.call("lookout.open", json!({})).await.unwrap();
    assert_eq!(opened["sessionId"], juno.as_str());
    let hello = json!({"sessionId":juno,"text":"hello again","resumePaused":true});
    let sent = here.client.call("sessions.sendMessage", hello).await;
    sent.unwrap();
    heard(&late, 1, "it heard what it missed").await;

    tokio::time::sleep(Duration::from_secs(4)).await;
    for (id, times) in [(&one, 3), (&lead, 1), (&late, 1)] {
        assert_eq!(told(id).len(), times, "{:?}", told(id));
    }
    here.stop().await;
    there.stop().await;
}
