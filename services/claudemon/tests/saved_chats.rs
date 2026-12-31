//! The engine's own binary and an ACP agent under a real shim: what is said
//! is in the saved chat exactly once, whatever happens to the engine.
//!
//! Needs `crates/workspacer-shim` built (`cargo build --bins`), like
//! `agent_shim_reattach`; skipped without it.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use claudemon::daemon::embedded::{EmbeddedDaemon, Options};
use claudemon::daemon::ServeConfig;
use serde_json::{json, Value};

/// An agent that answers every prompt with `WORDS` numbered words, one a
/// message, slowly enough to be interrupted; and recites the first turn when
/// it is asked to load the session.
const AGENT: &str = r#"#!/bin/sh
turn=0
say() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"%s","content":{"type":"text","text":"%s"}}}}\n' "$1" "$2"
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/load"'*)
      say user_message_chunk "recited question"
      say agent_message_chunk "recited answer"
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      turn=$((turn + 1)); n=1
      while [ $n -le $WORDS ]; do
        say agent_message_chunk "t$turn-w$n "
        [ $((n % 10)) -eq 0 ] && sleep 0.05
        n=$((n + 1))
      done
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done
"#;
const WORDS: usize = 200;
const SESSION: &str = "0a1b2c3d-0000-4000-8000-0000000000c1";

fn shim() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WKS_SHIM_TEST_BIN") {
        return Some(path.into());
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    ["debug", "release"]
        .iter()
        .map(|profile| target.join(profile).join("wks-shim"))
        .find(|path| path.is_file())
}

struct Engine {
    /// `None` for one inside this process.
    process: Option<Child>,
    base: String,
    http: reqwest::Client,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(process) = &mut self.process {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Engine {
    async fn start(home: &Path, shim: &Path) -> Engine {
        let port = || {
            let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port().to_string()
        };
        let api = port();
        let process = Command::new(env!("CARGO_BIN_EXE_claudemon"))
            .args(["serve", "--hook-port", &port(), "--api-port", &api])
            .arg("--db-path")
            .arg(home.join("data/state.db"))
            .env("HOME", home)
            .env(claudemon::agent_shim::BIN_ENV, shim)
            .env_remove(claudemon::agent_shim::MODE_ENV)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let engine = Engine {
            process: Some(process),
            base: format!("http://127.0.0.1:{api}"),
            http: reqwest::Client::new(),
        };
        engine
            .until("it answers", async |e| {
                let reply = e.http.get(format!("{}/health", e.base)).send().await;
                reply.is_ok_and(|r| !r.headers().contains_key("x-workspacer-chats"))
            })
            .await;
        engine
    }

    /// `kill -9`: the shim and its agent go on.
    fn kill(self) {}

    async fn until(&self, what: &str, done: impl AsyncFn(&Engine) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(40);
        while !done(self).await {
            assert!(Instant::now() < deadline, "never happened: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn get(&self, path: &str) -> Value {
        let reply = self.http.get(format!("{}{path}", self.base));
        let reply = reply.send().await.unwrap();
        reply.json().await.unwrap_or_default()
    }

    async fn post(&self, path: &str, body: Value) -> (bool, String) {
        let request = self.http.post(format!("{}{path}", self.base)).json(&body);
        let reply = request.send().await.unwrap();
        (reply.status().is_success(), reply.text().await.unwrap())
    }

    async fn session(&self, path: &str, body: Value) {
        let (ok, said) = self.post(&format!("/sessions/{SESSION}{path}"), body).await;
        assert!(ok, "{path}: {said}");
    }

    async fn spawn(&self, home: &Path, resume: bool, first: Option<&str>) {
        let mut body = json!({
            "provider": "acp", "acp_agent": "stub", "bin": home.join("agent"),
            "cwd": home, "session_id": SESSION, "first_message": first,
            "env": { "WORDS": WORDS.to_string() },
        });
        if resume {
            body["resume"] = json!(SESSION);
        }
        let (ok, said) = self.post("/sessions/spawn-managed", body).await;
        assert!(ok, "{said}");
    }

    async fn mode(&self) -> String {
        let row = self.get(&format!("/sessions/{SESSION}")).await;
        row["mode"].as_str().unwrap_or_default().to_owned()
    }

    /// The chat as a client reads it: who said what.
    async fn chat(&self) -> Vec<(String, String)> {
        let reply = self.get(&format!("/sessions/{SESSION}/conversation")).await;
        let items = reply["items"].as_array().cloned().unwrap_or_default();
        let text = |item: &Value| {
            let kind = item["kind"].as_str().unwrap().to_owned();
            (kind, item["text"].as_str().unwrap_or_default().to_owned())
        };
        items.iter().map(text).collect()
    }

    /// Words of the reply to prompt `turn` that are in the chat.
    async fn words(&self, turn: usize) -> usize {
        let prefix = format!("t{turn}-w");
        let chat = self.chat().await;
        chat.iter()
            .map(|(_, text)| text.matches(&prefix).count())
            .sum()
    }

    async fn at_its_prompt(&self) {
        self.until("the turn ends", async |e| e.mode().await == "input")
            .await;
    }

    async fn stop(&self) {
        self.session("/signal", json!({ "signal": "SIGTERM" }))
            .await;
        self.until("it stops", async |e| e.mode().await == "stopped")
            .await;
    }
}

fn turn(n: usize) -> String {
    (1..=WORDS).map(|w| format!("t{n}-w{w} ")).collect()
}

fn of(kind: &str, text: &str) -> (String, String) {
    (kind.into(), text.into())
}

fn in_the_files(home: &Path, text: &str) -> bool {
    ["chats.db", "chats.db-wal", "chats.db-shm"]
        .iter()
        .filter_map(|name| std::fs::read(home.join("data").join(name)).ok())
        .any(|bytes| memchr::memmem::find(&bytes, text.as_bytes()).is_some())
}

/// A home with the agent in it.
fn home() -> tempfile::TempDir {
    let home = tempfile::Builder::new().prefix("chats").tempdir().unwrap();
    let agent = home.path().join("agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, PermissionsExt::from_mode(0o755)).unwrap();
    home
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_survives_its_agent_its_engine_and_ends_with_its_delete() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let tmp = home();
    let home = tmp.path();

    // Killed twice in the middle of the reply.
    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, false, Some("count, please")).await;
    engine
        .until("half a reply", async |e| e.words(1).await >= WORDS / 4)
        .await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    engine
        .until("it is picked up", async |e| e.mode().await == "responding")
        .await;
    assert!(
        engine.words(1).await < WORDS,
        "killed too late to say anything"
    );
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    engine.at_its_prompt().await;
    let mut said = vec![
        of("user_message", "count, please"),
        of("assistant_text", &turn(1)),
    ];
    assert_eq!(engine.chat().await, said);
    engine
        .session("/message", json!({ "text": "and again" }))
        .await;
    engine
        .until("a second reply", async |e| e.words(2).await == WORDS)
        .await;
    engine.at_its_prompt().await;
    said.push(of("user_message", "and again"));
    said.push(of("assistant_text", &turn(2)));
    assert_eq!(engine.chat().await, said);

    // Stopped, and read by this engine and the next.
    engine.stop().await;
    assert_eq!(engine.chat().await, said);
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.chat().await, said);
    let found = engine.get("/search?q=t2-w150").await;
    assert_eq!(found["results"][0]["session_id"], SESSION, "{found}");
    let (ok, brief) = engine
        .post(&format!("/sessions/{SESSION}/handoff"), json!({}))
        .await;
    assert!(ok && brief.contains("and again"), "{brief}");

    // Resumed: what the agent recites is not said again.
    engine.spawn(home, true, Some("once more")).await;
    engine
        .until("a third reply", async |e| e.chat().await.len() == 6)
        .await;
    engine.at_its_prompt().await;
    said.push(of("user_message", "once more"));
    // The agent is another process, and counts its turns from one.
    said.push(of("assistant_text", &turn(1)));
    assert_eq!(engine.chat().await, said);

    engine.stop().await;
    engine.session("/forget", json!({})).await;
    assert!(engine.chat().await.is_empty());
    assert!(!in_the_files(home, "count, please"));
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert!(engine.chat().await.is_empty());
    engine.kill();
}

/// The engine inside the app: an update restart leaves the agent at work, and
/// closing the app stops it. Neither loses or doubles a word.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_survives_the_app_restarting_and_closing() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let tmp = home();
    let home = tmp.path();
    // The other test hands its engine an environment of its own.
    std::env::set_var("HOME", home);
    std::env::set_var(claudemon::agent_shim::BIN_ENV, shim);
    std::env::remove_var(claudemon::agent_shim::MODE_ENV);
    let start = async || {
        let config = ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: home.join("data/state.db"),
        };
        let options = Options {
            usage_poll_on_boot: Some(false),
        };
        let mut daemon = EmbeddedDaemon::start_with_options(config, options).unwrap();
        let ready = daemon.ready().await.unwrap();
        let engine = Engine {
            process: None,
            base: format!("http://{}", ready.api_addr),
            http: reqwest::Client::new(),
        };
        (daemon, engine)
    };

    let (daemon, engine) = start().await;
    engine.spawn(home, false, Some("count, please")).await;
    engine
        .until("half a reply", async |e| e.words(1).await >= WORDS / 4)
        .await;
    claudemon::agent_shim::set_detach_on_shutdown(true);
    daemon.shutdown().await.unwrap();

    let (daemon, engine) = start().await;
    engine.at_its_prompt().await;
    let said = [
        of("user_message", "count, please"),
        of("assistant_text", &turn(1)),
    ];
    assert_eq!(engine.chat().await, said);
    engine
        .session("/message", json!({ "text": "and again" }))
        .await;
    engine
        .until("half a second reply", async |e| {
            e.words(2).await >= WORDS / 4
        })
        .await;
    let seen = engine.chat().await;
    daemon.shutdown().await.unwrap();

    let (daemon, engine) = start().await;
    let chat = engine.chat().await;
    assert_eq!(chat[..3], seen[..3]);
    let (all, saved, seen) = (turn(2), &chat[3].1, &seen[3].1);
    assert!(all.starts_with(saved), "{saved}");
    assert!(
        saved.starts_with(seen),
        "everything that was shown is saved"
    );
    assert!(saved.len() < all.len(), "it was stopped in the middle");
    daemon.shutdown().await.unwrap();
}
