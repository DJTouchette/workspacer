//! The real hub and its `memory.db`, with stand-in agents that save notes over
//! the bus: killed while it takes over the JSON files of an earlier version and
//! while it writes, and asked among thousands of notes.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use workspacer_hub::{
    auth::{self, Scope},
    client::Client,
};

const OWNER: &str = "memory-db-owner";

struct World {
    dir: tempfile::TempDir,
    port: u16,
    mcp: u16,
}

/// A hub that dies with the test.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        // SIGKILL: nothing is flushed or closed.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["data", "config", "home"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        std::fs::write(
            dir.path().join("config/config.yaml"),
            "agents:\n  sharedMemory: true\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("token"), OWNER).unwrap();
        // The Lookout's conversation, which the hub knows by this record.
        std::fs::write(
            dir.path().join("data/lookout.json"),
            json!({"sessionId": "juno", "provider": "claude"}).to_string(),
        )
        .unwrap();
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (bus, mcp) = (free(), free());
        let port = |listener: &std::net::TcpListener| listener.local_addr().unwrap().port();
        let (port, mcp) = (port(&bus), port(&mcp));
        Self { dir, port, mcp }
    }

    fn data(&self, file: &str) -> PathBuf {
        self.dir.path().join("data").join(file)
    }

    fn start(&self) -> Running {
        let at = |name: &str| self.dir.path().join(name);
        let mut command = Command::new(env!("CARGO_BIN_EXE_wks-hub"));
        command
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .args(["--mcp-listen", &format!("127.0.0.1:{}", self.mcp)])
            .arg("--token-file")
            .arg(at("token"))
            .arg("--tokens-file")
            .arg(at("tokens.json"))
            .arg("--data-dir")
            .arg(at("data"))
            .arg("--config-dir")
            .arg(at("config"))
            .arg("--home-dir")
            .arg(at("home"))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Running(command.spawn().unwrap())
    }

    async fn client(&self, token: &str) -> Client {
        let bus = format!("ws://127.0.0.1:{}/bus", self.port);
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            match Client::connect_remote(&bus, token).await {
                Ok(client) => return client,
                Err(error) if Instant::now() > end => panic!("no hub: {error:#}"),
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }

    /// The token of an agent launched in `project`.
    fn agent(&self, id: &str, project: &str) -> String {
        let tokens = self.dir.path().join("tokens.json");
        let record = auth::mint(&tokens, Scope::Operator, &format!("session:{id}")).unwrap();
        auth::update_records(&tokens, |records| {
            records.last_mut().unwrap().metadata.insert(
                "memory".into(),
                json!({"project": project, "provider": "codex"}),
            );
            Ok(())
        })
        .unwrap();
        record.token
    }

    /// What the Lookout's `lookout_recall` finds: the hub takes the Lookout's
    /// word only through its tools.
    async fn recall(&self, token: &str, topic: &str) -> Value {
        let params = json!({"name": "lookout_recall", "arguments": {"topic": topic}});
        let answer: Value = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{}/mcp", self.mcp))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let text = answer["result"]["content"][0]["text"].as_str();
        serde_json::from_str(text.unwrap_or_else(|| panic!("{answer}"))).unwrap_or(answer)
    }

    /// Every shared note's id and text, as the user's own client lists them.
    async fn shared(&self, owner: &Client) -> Vec<(String, String)> {
        let list = owner.call("memory.list", json!({})).await.unwrap();
        assert!(list["problem"].is_null(), "{}", list["problem"]);
        let projects = list["projects"].as_array().unwrap().iter();
        (list["user"].as_array().unwrap().iter())
            .chain(projects.flat_map(|project| project["notes"].as_array().unwrap()))
            .map(|note| {
                let field = |name: &str| note[name].as_str().unwrap().to_owned();
                (field("id"), field("text"))
            })
            .collect()
    }

    /// The files of the data folder that hold `text`.
    fn holding(&self, text: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for file in std::fs::read_dir(self.data("")).unwrap().flatten() {
            let Ok(bytes) = std::fs::read(file.path()) else {
                continue;
            };
            if String::from_utf8_lossy(&bytes)
                .to_lowercase()
                .contains(&text.to_lowercase())
            {
                found.push(file.path());
            }
        }
        found
    }

    /// The files of an earlier version: `shared` notes over 40 projects and the
    /// user, and `own` of the Lookout's.
    fn earlier_files(&self, shared: usize, own: usize) {
        let notes: Vec<Value> = (0..shared)
            .map(|n| {
                let mut note = json!({"id": format!("{n:08x}"), "key": format!("topic-{}", n % 50),
                    "text": format!("Fact {n}x: the harbour crane{} is serviced. {}", n % 97, "filler words ".repeat(n % 30)),
                    "at": n, "provider": "claude", "sessionId": "s"});
                if n % 41 > 0 {
                    note["project"] = format!("/p{}", n % 41).into();
                }
                note
            })
            .collect();
        std::fs::write(
            self.data("project-memory.json"),
            json!({"version": 2, "notes": notes}).to_string(),
        )
        .unwrap();
        let notes: Vec<Value> = (0..own)
            .map(|n| {
                json!({"id": format!("own-{n}"), "kind": "fact", "at": n,
                    "text": format!("Own {n}x of the lighthouse{}", n % 97),
                    "by": {"sessionId": "juno", "provider": "claude"}})
            })
            .collect();
        std::fs::write(
            self.data("lookout-notes.json"),
            json!({"version": 1, "notes": notes}).to_string(),
        )
        .unwrap();
        std::fs::write(
            self.data("lookout-memory.json"),
            json!({"version": 1, "said": [], "heard": [], "cursor": {"sessionId": "juno", "exchanges": 0},
                "recaps": [{"text": "We spoke of the breakwater.", "at": 1, "sessionId": "juno"}]})
            .to_string(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn a_hub_killed_while_it_takes_the_files_over_loses_and_doubles_nothing() {
    let world = World::new();
    world.earlier_files(5_000, 1_500);
    let before = std::fs::read(world.data("project-memory.json")).unwrap();
    let juno = world.agent("juno", "/p1");
    // Killed ever later, until it has answered.
    let mut wait = Duration::ZERO;
    let mut halfway = 0;
    for _ in 0..400 {
        let hub = world.start();
        tokio::time::sleep(wait).await;
        drop(hub);
        let there = world.data("memory.db").exists();
        let journal = world.data("memory.db-journal").exists();
        halfway += usize::from(journal);
        let done = there && !journal && halfway > 2;
        // Small steps once it is at work.
        wait += Duration::from_millis(if there || journal { 12 } else { 40 });
        if done {
            break;
        }
    }
    assert!(halfway > 0, "never killed halfway");
    for _ in 0..2 {
        let _hub = world.start();
        let owner = world.client(OWNER).await;
        let notes = world.shared(&owner).await;
        let ids: BTreeSet<&String> = notes.iter().map(|(id, _)| id).collect();
        assert_eq!((notes.len(), ids.len()), (5_000, 5_000));
        let found = world.recall(&juno, "1499x breakwater").await;
        assert_eq!(found["notes"].as_array().unwrap().len(), 1, "{found}");
        assert_eq!(found["recaps"][0]["text"], "We spoke of the breakwater.");
    }
    assert_eq!(
        std::fs::read(world.data("project-memory.json")).unwrap(),
        before,
        "the backup is as it was"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_many_agents_were_told_is_saved_survives_a_kill() {
    let world = World::new();
    let agents: Vec<(String, String)> = (0..8)
        .map(|n| {
            let id = format!("agent{n}");
            let token = world.agent(&id, &format!("/p{}", n % 2));
            (id, token)
        })
        .collect();
    let mut kept: BTreeMap<String, String> = BTreeMap::new();
    let mut replaced = Vec::new();
    for round in 0..4_u64 {
        let hub = world.start();
        let owner = world.client(OWNER).await;
        let told = Arc::new(AtomicUsize::new(0));
        let writers: Vec<_> = agents
            .iter()
            .map(|(id, token)| {
                let (id, token, told) = (id.clone(), token.clone(), told.clone());
                let bus = format!("ws://127.0.0.1:{}/bus", world.port);
                tokio::spawn(async move {
                    let client = Client::connect_remote(&bus, &token).await.unwrap();
                    // What it was told is saved, and what is gone.
                    let (mut saved, mut gone) = (Vec::<(String, String)>::new(), Vec::new());
                    for n in 0..40 {
                        let text = format!("zq{id}r{round}n{n}zq is so");
                        let last = saved.last().cloned().filter(|_| n % 4 == 3);
                        let supersedes = last.as_ref().map_or("", |(id, _)| id.as_str());
                        let note = json!({"scope": "project", "key": id, "text": text, "supersedes": supersedes});
                        let Ok(answer) = client.call("memory.note", note).await else {
                            // Killed: this one may be there or not, and so may
                            // the one it was to replace.
                            if last.is_some() {
                                saved.pop();
                            }
                            break;
                        };
                        if let Some(last) = last {
                            saved.pop();
                            gone.push(last.1);
                        }
                        saved.push((answer["id"].as_str().unwrap().to_owned(), text));
                        told.fetch_add(1, Ordering::SeqCst);
                    }
                    (saved, gone)
                })
            })
            .collect();
        // While they all write, however fast the disk is.
        let started = Instant::now();
        while told.load(Ordering::SeqCst) < 30 + 15 * round as usize {
            assert!(started.elapsed() < Duration::from_secs(60), "too slow");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        drop(hub);
        drop(owner);
        for writer in writers {
            let (saved, gone) = writer.await.unwrap();
            kept.extend(saved);
            replaced.extend(gone);
        }
        let _hub = world.start();
        let owner = world.client(OWNER).await;
        let notes = world.shared(&owner).await;
        let there: BTreeMap<String, String> = notes.iter().cloned().collect();
        assert_eq!(there.len(), notes.len());
        for (id, text) in &kept {
            assert_eq!(there.get(id), Some(text), "round {round}");
        }
        // At most one more for each agent, whose answer the kill cut off.
        assert!(notes.len() <= kept.len() + agents.len() * (round as usize + 1) * 2);
        let texts: BTreeSet<&String> = there.values().collect();
        assert_eq!(texts.len(), there.len());
        for text in &replaced {
            assert!(
                world.holding(text).is_empty(),
                "{text}: {:?}",
                world.holding(text)
            );
        }
    }
    assert!(
        kept.len() > 20 && replaced.len() > 5,
        "{} {}",
        kept.len(),
        replaced.len()
    );
}

#[tokio::test]
async fn thousands_of_notes_are_searched_in_a_moment_and_only_those_it_may_see() {
    let world = World::new();
    world.earlier_files(8_000, 2_000);
    let agent = world.agent("one", "/p3");
    let juno = world.agent("juno", "/p3");
    let _hub = world.start();
    let agent = world.client(&agent).await;
    for query in ["crane13 serviced", "is"] {
        let mut took = Vec::new();
        for _ in 0..15 {
            let started = Instant::now();
            let params = json!({"query": query});
            agent.call("memory.recall", params).await.unwrap();
            took.push(started.elapsed());
        }
        quick(query, took);
    }
    for topic in ["lighthouse13", "of"] {
        let mut took = Vec::new();
        for _ in 0..15 {
            let started = Instant::now();
            let found = world.recall(&juno, topic).await;
            took.push(started.elapsed());
            assert!(!found["notes"].as_array().unwrap().is_empty(), "{found}");
        }
        quick(topic, took);
    }
    let found = agent
        .call("memory.recall", json!({"query": "harbour"}))
        .await
        .unwrap();
    // Every 41st is the user's, every 41st this project's.
    let of_this = (0..8_000).filter(|n| matches!(n % 41, 0 | 3)).count() as u64;
    assert_eq!(found["more"], of_this - 12);
    let none = agent
        .call("memory.recall", json!({"query": "lighthouse"}))
        .await;
    assert_eq!(none.unwrap()["notes"], json!([]), "the Lookout's own");
    let none = world.recall(&juno, "harbour").await;
    assert_eq!(none["notes"], json!([]), "the agents' own");
}

fn quick(query: &str, mut took: Vec<Duration>) {
    took.sort();
    let median = took[took.len() / 2];
    println!("{query}: {median:?}");
    // An unoptimized hub on a busy machine; it takes some 10 ms.
    assert!(median < Duration::from_millis(500), "{query}: {median:?}");
}
