//! The engine's own binary and an agent under a real shim: what is said is in
//! the saved chat exactly once, whatever happens to the engine. An ACP agent
//! first, then the providers that have drivers of their own
//! (`support/agents.py`).
//!
//! Needs `crates/workspacer-shim` built (`cargo build --bins`), like
//! `agent_shim_reattach`; skipped without it.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use claudemon::daemon::embedded::{EmbeddedDaemon, Options};
use claudemon::daemon::ServeConfig;
use serde_json::{json, Value};

/// An agent that answers every prompt with `WORDS` numbered words, one a
/// message, slowly enough to be interrupted (and gets no further than half of
/// turn N while there is a file `half-N`); and recites the first turn when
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
        while [ -e hold ] || { [ $n -gt $((WORDS / 2)) ] && [ -e "half-$turn" ]; }; do sleep 0.05; done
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
    /// What it logs, and those before it.
    log: PathBuf,
    base: String,
    http: reqwest::Client,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(process) = &mut self.process {
            let _ = process.kill();
            let _ = process.wait();
        }
        if std::thread::panicking() {
            let log = std::fs::read(&self.log).unwrap_or_default();
            eprintln!("{}", String::from_utf8_lossy(&log));
        }
    }
}

impl Engine {
    async fn start(home: &Path, shim: &Path) -> Engine {
        let log = home.join("engine.log");
        let before = std::fs::read(&log).map_or(0, |log| log.len());
        let file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&log);
        let file = file.unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_claudemon"))
            .args(["serve", "--hook-port", "0", "--api-port", "0"])
            .arg("--db-path")
            .arg(home.join("data/state.db"))
            .env("HOME", home)
            .env(claudemon::agent_shim::BIN_ENV, shim)
            .env_remove(claudemon::agent_shim::MODE_ENV)
            // Nothing here may start this machine's `claude` or use its sign-in.
            .env(claudemon::session::account_usage::POLL_ON_BOOT_ENV, "0")
            .env("WKS_CLAUDE_BIN", home.join("no-claude"))
            .env("RUST_LOG", "claudemon=debug")
            .env("NO_COLOR", "1")
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .spawn()
            .unwrap();
        let mut engine = Engine {
            process: Some(process),
            log,
            base: String::new(),
            http: reqwest::Client::new(),
        };
        // A port picked here could be another's by the time the engine asks.
        let address = std::cell::OnceCell::new();
        engine
            .until("it listens", async |e| {
                let log = std::fs::read(&e.log).unwrap();
                let log = String::from_utf8_lossy(&log[before..]).into_owned();
                let said = log.split_once("api_addr=");
                let said = said.and_then(|(_, rest)| rest.split_once('\n'));
                said.is_some_and(|(at, _)| address.set(at.to_owned()).is_ok())
            })
            .await;
        engine.base = format!("http://{}", address.into_inner().unwrap());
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

    /// One of the agents in `support/agents.py`.
    async fn launch(&self, agent: Agent, home: &Path, resume: bool, first: &str) {
        let mut body = json!({
            "provider": agent.0, "instructions": agent.1, "bin": home.join("agent"),
            "cwd": home, "session_id": SESSION, "first_message": first,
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

    /// The chat as a client reads it: who said what, and the tool calls by
    /// their number in it.
    async fn chat(&self) -> Vec<(String, String)> {
        // Said of an agent that takes longer than ten seconds, as any does on
        // a machine that is busy enough.
        let mut chat = self.chat_with_all_notices().await;
        chat.retain(|item| !item.1.contains(SLOW));
        chat
    }

    async fn chat_with_all_notices(&self) -> Vec<(String, String)> {
        let reply = self.get(&format!("/sessions/{SESSION}/conversation")).await;
        let items = reply["items"].as_array().cloned().unwrap_or_default();
        let calls: Vec<&Value> = items
            .iter()
            .filter(|item| item["kind"] == "tool_use")
            .map(|item| &item["id"])
            .collect();
        let call = |id: &Value| match calls.iter().position(|call| *call == id) {
            Some(at) => format!("call_{}", at + 1),
            None => format!("unknown {id}"),
        };
        let text = |item: &Value| {
            let kind = item["kind"].as_str().unwrap().to_owned();
            let text = match kind.as_str() {
                "tool_use" => format!("{} {}", call(&item["id"]), item["name"]),
                "tool_result" => format!("{} {}", call(&item["tool_use_id"]), item["content"]),
                _ => item["text"].as_str().unwrap_or_default().to_owned(),
            };
            (kind, text.replace('"', ""))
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

/// A home with the ACP agent in it.
/// The home of one test. No agent outlives it, also when the test fails.
struct Home(tempfile::TempDir);

impl Home {
    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        all_die(self.path());
    }
}

fn home() -> Home {
    home_with(AGENT)
}

fn home_with(script: &str) -> Home {
    let home = tempfile::Builder::new().prefix("chats").tempdir().unwrap();
    let agent = home.path().join("agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, PermissionsExt::from_mode(0o755)).unwrap();
    Home(home)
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
    let half = home.join("half-1");
    std::fs::write(&half, "").unwrap();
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
    std::fs::remove_file(half).unwrap();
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
    let begin = || {
        let config = ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: home.join("data/state.db"),
        };
        let options = Options {
            usage_poll_on_boot: Some(false),
        };
        EmbeddedDaemon::start_with_options(config, options).unwrap()
    };
    let start = async || {
        let mut daemon = begin();
        let ready = daemon.ready().await.unwrap();
        let engine = Engine {
            process: None,
            log: PathBuf::new(),
            base: format!("http://{}", ready.api_addr),
            http: reqwest::Client::new(),
        };
        (daemon, engine)
    };

    std::fs::write(home.join("half-2"), "").unwrap();
    let (daemon, engine) = start().await;
    engine.spawn(home, false, Some("count, please")).await;
    engine
        .until("half a reply", async |e| e.words(1).await >= WORDS / 4)
        .await;
    // Waits for the turn to end, and so for the next engine.
    sends(&engine, "and again").await;
    claudemon::agent_shim::set_detach_on_shutdown(true);
    daemon.shutdown().await.unwrap();

    // A start that is given up leaves it at work too.
    let daemon = begin();
    claudemon::agent_shim::set_detach_on_shutdown(true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    daemon.shutdown().await.unwrap();

    let (daemon, engine) = start().await;
    engine
        .until("half a second reply", async |e| {
            e.words(2).await >= WORDS / 4
        })
        .await;
    let seen = engine.chat().await;
    let said = [
        of("user_message", "count, please"),
        of("assistant_text", &turn(1)),
        of("user_message", "and again"),
    ];
    assert_eq!(seen[..3], said);
    // Never to be sent: this time the agent is stopped.
    sends(&engine, "once more").await;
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
    assert_eq!(chat[4], of("user_message", "once more"));
    assert!(chat[5].1.contains("before it got the last message"));

    // A Copilot between two turns has no process that could go on.
    let (ok, said) = engine
        .post(&format!("/sessions/{SESSION}/forget"), json!({}))
        .await;
    assert!(ok, "{said}");
    std::fs::write(home.join("agent"), AGENTS).unwrap();
    let agent = ("copilot", None);
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    claudemon::agent_shim::set_detach_on_shutdown(true);
    daemon.shutdown().await.unwrap();
    let (daemon, engine) = start().await;
    engine.at_its_prompt().await;
    sends(&engine, "please 2").await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    daemon.shutdown().await.unwrap();
}

/// Provider and role instructions of a session. With those Pi has no terminal.
type Agent = (&'static str, Option<&'static str>);
const AGENTS: &str = include_str!("support/agents.py");
/// Words in each of the two texts of a turn (`WORDS` there).
const HALF: usize = 40;

/// What turn `n` of `agent` leaves in the chat.
fn turn_of(agent: Agent, n: usize) -> Vec<(String, String)> {
    let text = |part: &str| -> String {
        let words = (1..=HALF).map(|w| format!("t{n}-{part}{w} "));
        words.collect()
    };
    let mut turn = vec![
        of("user_message", &format!("please {n}")),
        of("assistant_text", &text("a")),
        of("tool_use", &format!("call_{n} bash")),
        of("tool_result", &format!("call_{n} out-{n}")),
        of("assistant_text", &text("b")),
    ];
    if agent.0 == "copilot" {
        turn.push(of("assistant_text", &format!("over {n}")));
    }
    turn
}

/// Everything the agent said, and every message of the user's, for turns that
/// lie across each other.
fn sorted_out(chat: &[(String, String)]) -> (String, Vec<String>) {
    let text = |kind: &str| {
        let kind = kind.to_owned();
        let of_kind = chat.iter().filter(move |item| item.0 == kind);
        of_kind.map(|item| item.1.clone())
    };
    (
        text("assistant_text").collect(),
        text("user_message").collect(),
    )
}

/// The chat becomes `said`, and stays that.
async fn comes_to(engine: &Engine, said: &[(String, String)]) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while engine.chat().await != said && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(engine.chat().await, said);
}

async fn shows(engine: &Engine, what: &str) {
    engine
        .until(what, async |e| {
            e.chat().await.iter().any(|item| item.1.contains(what))
        })
        .await;
}

async fn sends(engine: &Engine, text: &str) {
    engine.session("/message", json!({ "text": text })).await;
}

async fn a_whole_life(agent: Agent) {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let python = Command::new("python3").arg("--version").output();
    if python.is_err() {
        eprintln!("skipping: no python3 for the agent stand-ins");
        return;
    }
    let tmp = home_with(AGENTS);
    let home = tmp.path();

    // Killed in the first text of the reply, and again in the second.
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "t1-a9 ").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "t1-b1 ").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;

    // Killed in a tool call, and the turn ends while there is no engine.
    sends(&engine, "please 2").await;
    shows(&engine, "call_2 bash").await;
    engine.kill();
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let engine = Engine::start(home, &shim).await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;

    // Killed at rest, twice.
    engine.kill();
    Engine::start(home, &shim).await.kill();
    let engine = Engine::start(home, &shim).await;
    comes_to(&engine, &said).await;

    // Killed with a message waiting behind the turn.
    sends(&engine, "please 3").await;
    shows(&engine, "t3-a1 ").await;
    sends(&engine, "please 4").await;
    shows(&engine, "please 4").await;
    shows(&engine, "call_3 bash").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, &format!("t4-b{HALF} ")).await;
    engine.at_its_prompt().await;
    let before = said.len();
    said.extend(turn_of(agent, 3));
    said.extend(turn_of(agent, 4));
    let chat = engine.chat().await;
    assert_eq!(sorted_out(&chat[before..]), sorted_out(&said[before..]));
    let said = chat;

    // Stopped, and read by this engine and the next. A stopped agent does not
    // say it again, so its end is written before it goes.
    engine.stop().await;
    let seen = engine.chat().await;
    engine.kill();
    assert_eq!(seen, said);
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.chat().await, said);

    // Resumed: the agent remembers, and counts on.
    engine.launch(agent, home, true, "please 5").await;
    let mut said = said;
    said.extend(turn_of(agent, 5));
    comes_to(&engine, &said).await;

    engine.stop().await;
    engine.session("/forget", json!({})).await;
    assert!(engine.chat().await.is_empty());
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert!(engine.chat().await.is_empty());
    assert!(!in_the_files(home, "please 1"));
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(("opencode", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pi_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(("pi", Some("Be brief."))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pi_terminals_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(("pi", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copilot_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(("copilot", None)).await;
}

/// OpenCode lost the conversation: the chat stays, and says what the agent
/// does not know any more.
#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_that_forgot_says_so_in_the_chat() {
    let agent = ("opencode", None);
    let python = Command::new("python3").arg("--version").output();
    let (Some(shim), Ok(_)) = (shim(), python) else {
        eprintln!("skipping: no shim, or no python3");
        return;
    };
    let tmp = home_with(AGENTS);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    engine.stop().await;
    std::fs::remove_dir_all(home.join("opencode")).unwrap();

    engine.launch(agent, home, true, "please 2").await;
    shows(&engine, "t2-a1 ").await;
    let notice = engine.chat().await[said.len() + 1].clone();
    assert!(notice.1.contains("does not remember"), "{notice:?}");
    let mut turn = turn_of(agent, 2);
    turn.insert(1, notice);
    said.extend(turn);
    comes_to(&engine, &said).await;
    engine.stop().await;
}

/// A server that answers nothing holds up its own session only: the engine is
/// up, the chat is whole as far as it is saved, and the agent still at work.
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_starts_while_an_opencode_does_not_answer() {
    let Some((shim, tmp)) = agents() else { return };
    let (home, agent) = (tmp.path(), ("opencode", None));
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "call_1 bash").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let half = engine.chat().await;
    engine.kill();

    std::fs::write(home.join("hangs"), "").unwrap();
    let began = Instant::now();
    let engine = Engine::start(home, &shim).await;
    let took = began.elapsed();
    assert!(took < Duration::from_secs(15), "up after {took:?}");
    assert_eq!(engine.mode().await, "responding");
    assert_eq!(engine.chat().await[..half.len()], half);

    // Its turn ends before it answers again.
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    std::fs::remove_file(home.join("hangs")).unwrap();
    shows(&engine, &format!("t1-b{HALF} ")).await;
    engine.at_its_prompt().await;
    assert_eq!(engine.chat().await, turn_of(agent, 1));
    engine.stop().await;
}

/// The next engine has the card and can stop the turn before the server says a
/// word, and the card does not come back once it is answered.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_opencode_asks_is_answered_while_it_does_not_answer() {
    let Some((shim, tmp)) = agents() else { return };
    let (home, agent) = (tmp.path(), ("opencode", None));
    std::fs::write(home.join("asks"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    engine
        .until("it asks", async |e| e.mode().await == "approval")
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    engine.kill();

    std::fs::write(home.join("hangs"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.mode().await, "approval");
    engine
        .session("/signal", json!({ "signal": "SIGINT" }))
        .await;
    engine
        .until("it is told", async |_| home.join("aborted").exists())
        .await;
    engine
        .session("/approve", json!({ "decision": "yes" }))
        .await;
    engine
        .until("it goes on", async |e| e.mode().await == "responding")
        .await;
    std::fs::remove_file(home.join("hangs")).unwrap();
    let mut said = turn_of(agent, 1);
    let ran = said.iter().position(|item| item.0 == "tool_result");
    said.insert(ran.unwrap(), ("decision".into(), String::new()));
    comes_to(&engine, &said).await;
    engine.at_its_prompt().await;
    engine.stop().await;
}

/// It tells what happens, and hangs when it is asked what the chat missed.
#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_that_hangs_half_way_is_stopped_all_the_same() {
    let Some((shim, tmp)) = agents() else { return };
    let (home, agent) = (tmp.path(), ("opencode", None));
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "call_1 bash").await;
    engine.kill();
    std::fs::write(home.join("hangs"), "events").unwrap();
    let engine = Engine::start(home, &shim).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    sends(&engine, "please 2").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    engine.stop().await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    std::fs::remove_file(home.join("hangs")).unwrap();
}

/// An OpenCode in its first answer whose next engine gets no answer, with
/// "please 2" sent to that engine.
async fn sent_to_a_hanging_opencode(home: &Path, shim: &Path) -> Engine {
    std::fs::write(home.join("hold"), "").unwrap();
    std::fs::write(home.join("mute"), "").unwrap();
    let engine = Engine::start(home, shim).await;
    engine
        .launch(("opencode", None), home, false, "please 1")
        .await;
    shows(&engine, "t1-a20 ").await;
    engine.kill();
    std::fs::write(home.join("hangs"), "").unwrap();
    let engine = Engine::start(home, shim).await;
    sends(&engine, "please 2").await;
    shows(&engine, "please 2").await;
    engine
}

/// What the chat missed, and the text that was being written, were said before
/// what was sent meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_opencode_said_before_a_message_stands_before_it() {
    for goes_on_first in [true, false] {
        let Some((shim, tmp)) = agents() else { return };
        let (home, agent) = (tmp.path(), ("opencode", None));
        let engine = sent_to_a_hanging_opencode(home, &shim).await;
        let files = match goes_on_first {
            true => ["mute", "hangs", "hold"],
            false => ["hangs", "mute", "hold"],
        };
        for file in files {
            std::fs::remove_file(home.join(file)).unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let mut said = turn_of(agent, 1);
        let mut next = turn_of(agent, 2);
        said.insert(if goes_on_first { 3 } else { 2 }, next.remove(0));
        said.extend(next);
        comes_to(&engine, &said).await;
        engine.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_is_for_what_waits_for_a_hanging_opencode_too() {
    for is_over in [false, true] {
        let Some((shim, tmp)) = agents() else { return };
        let (home, agent) = (tmp.path(), ("opencode", None));
        let engine = sent_to_a_hanging_opencode(home, &shim).await;
        engine
            .session("/signal", json!({ "signal": "SIGINT" }))
            .await;
        shows(&engine, "did not get the last message").await;
        let aborted = home.join("aborted");
        engine
            .until("it is told to stop", async |_| aborted.exists())
            .await;
        std::fs::remove_file(&aborted).unwrap();
        let files = match is_over {
            true => ["mute", "hold", "hangs"],
            false => ["hangs", "mute", "hold"],
        };
        for file in files {
            std::fs::remove_file(home.join(file)).unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        engine.at_its_prompt().await;
        // It is told again if it works on all the same.
        assert_eq!(aborted.exists(), !is_over);
        if is_over {
            let row = engine.get(&format!("/sessions/{SESSION}")).await;
            assert_eq!(row["last_turn"]["outcome"], "stopped", "{row}");
        }
        let mut chat = engine.chat().await;
        chat.retain(|item| item.1 != "please 2" && !item.1.contains("did not get"));
        assert_eq!(chat, turn_of(agent, 1));
        engine.stop().await;
    }
}

/// It is as true at every resume, and the chat says it already.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_without_workspacers_tools_says_so_once_in_its_chat() {
    let Some(shim) = shim() else { return };
    let tmp = home_with(AGENT);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    for (turns, resume) in [(1, Value::Null), (2, json!(SESSION))] {
        let (ok, said) = engine
            .post(
                "/sessions/spawn-managed",
                json!({
                    "provider": "acp", "acp_agent": "stub", "bin": home.join("agent"),
                    "cwd": home, "session_id": SESSION, "resume": resume,
                    "mcp": "http://127.0.0.1:9/mcp", "first_message": "hi",
                    "env": { "WORDS": WORDS.to_string() },
                }),
            )
            .await;
        assert!(ok, "{said}");
        engine
            .until("it answers", async |e| {
                let chat = e.chat().await;
                let ends = chat.iter().filter(|item| item.1.contains("t1-w200 "));
                ends.count() == turns
            })
            .await;
        engine.stop().await;
    }
    let chat = engine.chat().await;
    let told = chat.iter().filter(|item| item.1.contains("tools are not"));
    assert_eq!(told.count(), 1, "{chat:?}");
}

/// Home, shim and agents for one test, or nothing where they cannot run.
fn agents() -> Option<(PathBuf, Home)> {
    let python = Command::new("python3").arg("--version").output();
    let (Some(shim), Ok(_)) = (shim(), python) else {
        eprintln!("skipping: no shim, or no python3");
        return None;
    };
    Some((shim, home_with(AGENTS)))
}

/// End every shim under `home` and its agent, as a machine that goes down.
fn all_die(home: &Path) {
    let Ok(states) = std::fs::read_dir(home.join("data/agent-shims")) else {
        return;
    };
    for state in states.flatten() {
        let info = std::fs::read(state.path().join("shim.json")).unwrap_or_default();
        let Ok(info) = serde_json::from_slice::<Value>(&info) else {
            continue;
        };
        for pid in ["shim_pid", "child_pid"] {
            let pid = info[pid].to_string();
            let _ = Command::new("kill").args(["-9", &pid]).output();
        }
    }
}

const SLOW: &str = "is still starting";
const CUT_OFF: &str = "The agent was cut off here: it stopped together with Workspacer.";

/// The agent goes on without the engine, and then everything stops: the next
/// engine shows what it said, and the session goes on.
async fn a_power_cut(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    // It gets no further than its tool call.
    std::fs::write(home.join("hold"), "").unwrap();
    sends(&engine, "please 2").await;
    shows(&engine, "t2-a1 ").await;
    engine.kill();
    tokio::time::sleep(Duration::from_secs(1)).await;
    all_die(home);
    std::fs::remove_file(home.join("hold")).unwrap();

    // At once: a session that starts again finds all of it there.
    let engine = Engine::start(home, &shim).await;
    let mut chat = engine.chat().await;
    assert_eq!(chat.pop(), Some(of("assistant_text", CUT_OFF)));
    said.extend(turn_of(agent, 2));
    let (all, _) = sorted_out(&said);
    let (heard, asked) = sorted_out(&chat);
    assert!(all.starts_with(&heard), "{heard}");
    assert!(heard.contains(&format!("t2-a{HALF} ")), "{heard}");
    assert_eq!(asked, ["please 1", "please 2"]);
    chat.push(of("assistant_text", CUT_OFF));
    let mut said = chat;
    engine.kill();

    // Once.
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.chat().await, said);
    engine.launch(agent, home, true, "please 3").await;
    said.extend(turn_of(agent, 3));
    comes_to(&engine, &said).await;
    engine.stop().await;
}

/// Each of them would wait for the file on its own.
#[tokio::test(flavor = "multi_thread")]
async fn agents_that_are_gone_hold_up_no_start_while_another_program_keeps_the_chats() {
    const AGENTS: usize = 8;
    let Some(shim) = shim() else { return };
    let tmp = home_with(AGENT);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    std::fs::write(home.join("hold"), "").unwrap();
    for n in 0..AGENTS {
        let (ok, said) = engine
            .post(
                "/sessions/spawn-managed",
                json!({
                    "provider": "acp", "acp_agent": "stub", "bin": home.join("agent"), "cwd": home,
                    "session_id": format!("{SESSION}-{n}"), "first_message": "hi",
                    "env": { "WORDS": WORDS.to_string() },
                }),
            )
            .await;
        assert!(ok, "{said}");
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    engine.kill();
    all_die(home);
    let chats = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
    chats.execute_batch("BEGIN IMMEDIATE").unwrap();
    let log = home.join("engine.log");
    let before = std::fs::read(&log).unwrap().len();
    // Until it listens: a start also waits for the chats to be saved.
    let kept = std::thread::spawn(move || {
        let started = Instant::now();
        let listens = || {
            let log = std::fs::read(&log).unwrap();
            String::from_utf8_lossy(&log[before..]).contains("api_addr=")
        };
        while !listens() && started.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(chats);
        started.elapsed()
    });
    let _engine = Engine::start(home, &shim).await;
    let took = kept.join().unwrap();
    assert!(took < Duration::from_secs(8), "{took:?}");
}

/// Nothing is left of the agent but the record of what it was sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_an_agent_was_at_work_on_is_not_shown_again_when_it_resumes() {
    let Some(shim) = shim() else { return };
    let tmp = home_with(AGENT);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    std::fs::write(home.join("half-1"), "").unwrap();
    engine.spawn(home, false, Some("one")).await;
    shows(&engine, "t1-w100 ").await;
    sends(&engine, "two").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    engine.kill();
    all_die(home);
    std::fs::remove_dir_all(home.join("data/agent-shims")).unwrap();
    std::fs::remove_file(home.join("half-1")).unwrap();

    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, true, Some("three")).await;
    shows(&engine, "t1-w200 ").await;
    let chat = engine.chat().await;
    assert_eq!(asked(&engine).await, ["one", "two", "three"]);
    let cut = chat.iter().position(|item| item.1 == CUT_OFF).unwrap();
    let two = chat.iter().position(|item| item.1 == "two").unwrap();
    assert!(cut < two, "{chat:?}");
    assert!(chat[two + 1].1.contains("before it got"), "{chat:?}");
    engine.stop().await;
}

/// The journal of an agent that is gone is read only when the session was
/// started again long since: the message in hand is the new agent's.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_journal_does_not_take_the_message_of_the_agent_after_it() {
    let Some(shim) = shim() else { return };
    let tmp = home_with(AGENT);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    std::fs::write(home.join("half-1"), "").unwrap();
    engine.spawn(home, false, Some("one")).await;
    shows(&engine, "t1-w100 ").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    engine.kill();
    all_die(home);
    let states = std::fs::read_dir(home.join("data/agent-shims")).unwrap();
    let mut states = states.flatten().map(|state| state.path().join("journal"));
    let journal = states.find(|journal| journal.exists()).unwrap();
    let said = std::fs::read(&journal).unwrap();
    std::fs::remove_file(&journal).unwrap();
    let made = Command::new("mkfifo").arg(&journal).status().unwrap();
    assert!(made.success());

    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, true, Some("two")).await;
    engine
        .until("it is at work", async |e| asked(e).await.len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let state = journal.parent().unwrap().to_owned();
    tokio::task::spawn_blocking(move || std::fs::write(&journal, said).unwrap())
        .await
        .unwrap();
    engine
        .until("the journal is done with", async |_| !state.exists())
        .await;
    std::fs::remove_file(home.join("half-1")).unwrap();
    shows(&engine, "t1-w200 ").await;
    assert_eq!(asked(&engine).await, ["one", "two"]);
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_copilot_said_before_a_power_cut_is_in_the_chat() {
    a_power_cut(("copilot", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_pi_said_before_a_power_cut_is_in_the_chat() {
    a_power_cut(("pi", Some("Be brief."))).await;
}

/// A Copilot at rest, and its history as the engine that was killed just now
/// left it: with a turn of "please 2" that had come as far as `lines`.
async fn a_copilot_killed_at(lines: &[Value]) -> Option<(Engine, Home)> {
    let agent = ("copilot", None);
    let (shim, tmp) = agents()?;
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    comes_to(&engine, &turn_of(agent, 1)).await;
    engine.kill();
    let states = std::fs::read_dir(home.join("data/agent-shims")).unwrap();
    let history = states
        .flatten()
        .map(|state| state.path().join("history.jsonl"))
        .find(|path| path.is_file())
        .unwrap();
    let now = time::OffsetDateTime::now_utc();
    let format = &time::format_description::well_known::Rfc3339;
    let mut written = vec![
        json!({ "u": "please 2", "id": "sent-2", "at": now.format(format).unwrap() }),
        json!({ "s": "please 2", "r": false, "at": now.unix_timestamp() * 1000 }),
    ];
    written.extend(lines.iter().cloned());
    let written: String = written.iter().map(|line| format!("{line}\n")).collect();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(history)
        .unwrap();
    std::io::Write::write_all(&mut file, written.as_bytes()).unwrap();
    Some((Engine::start(home, &shim).await, tmp))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_whose_copilot_never_started_is_sent_again() {
    let Some((engine, _home)) = a_copilot_killed_at(&[]).await else {
        return;
    };
    let agent = ("copilot", None);
    let mut said = turn_of(agent, 1);
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_whose_copilot_is_gone_without_a_trace_is_reported_lost() {
    let Some((engine, _home)) = a_copilot_killed_at(&[json!({ "r": true })]).await else {
        return;
    };
    shows(&engine, "the rest of its answer is lost").await;
    engine.at_its_prompt().await;
    let chat = engine.chat().await;
    assert_eq!(chat.len(), turn_of(("copilot", None), 1).len() + 2);
    assert_eq!(chat[chat.len() - 2], of("user_message", "please 2"));
    engine.stop().await;
}

/// The engine has written down that `message` waits.
async fn is_on_record(engine: &Engine, home: &Path, message: &str) {
    let record = home.join(format!(".workspacer/acp-sessions/{SESSION}.json"));
    engine
        .until("it is on record", async |_| {
            std::fs::read_to_string(&record).is_ok_and(|record| record.contains(message))
        })
        .await;
}

/// Two messages wait behind an ACP agent's turn when the engine goes.
#[tokio::test(flavor = "multi_thread")]
async fn messages_waiting_behind_an_acp_turn_are_sent_once_by_the_next_engine() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let tmp = home();
    let home = tmp.path();
    let hold = home.join("hold");
    std::fs::write(&hold, "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, false, Some("count, please")).await;
    shows(&engine, "t1-w1 ").await;
    sends(&engine, "a second").await;
    sends(&engine, "a third").await;
    is_on_record(&engine, home, "a third").await;
    // With the one at work, which may not have left this engine.
    is_on_record(&engine, home, "count, please").await;
    engine.kill();
    std::fs::remove_file(&hold).unwrap();
    // Killed again while the second is answered.
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "t2-w10 ").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    let said: Vec<_> = ["count, please", "a second", "a third"]
        .iter()
        .zip(1..)
        .flat_map(|(text, n)| [of("user_message", text), of("assistant_text", &turn(n))])
        .collect();
    engine
        .until("a third reply", async |e| e.words(3).await == WORDS)
        .await;
    comes_to(&engine, &said).await;

    // The agent dies with one waiting: it is shown as not sent.
    std::fs::write(&hold, "").unwrap();
    sends(&engine, "a fourth").await;
    shows(&engine, "t4-w1 ").await;
    sends(&engine, "a fifth").await;
    is_on_record(&engine, home, "a fifth").await;
    engine.kill();
    all_die(home);
    std::fs::remove_file(&hold).unwrap();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "stopped before it got the last message").await;
    let chat = engine.chat().await;
    let tail: Vec<&str> = chat[chat.len() - 3..]
        .iter()
        .map(|item| item.1.as_str())
        .collect();
    assert_eq!(tail[..2], [CUT_OFF, "a fifth"]);
}

/// The sidecar still has the queue of an engine that is long gone: another one
/// drove the agent since, and what it said to it nobody knows.
#[tokio::test(flavor = "multi_thread")]
async fn a_queue_of_an_earlier_engine_is_shown_and_never_sent() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let tmp = home();
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, false, Some("count, please")).await;
    shows(&engine, "t1-w10 ").await;
    std::fs::write(home.join("hold"), "").unwrap();
    sends(&engine, "a second").await;
    let sidecar = home.join(format!(".workspacer/acp-sessions/{SESSION}.json"));
    let read = || std::fs::read_to_string(&sidecar).unwrap_or_default();
    engine
        .until("it is recorded", async |_| read().contains("a second"))
        .await;
    engine.kill();
    let mut record: Value = serde_json::from_str(&read()).unwrap();
    record["queue"]["stint"] = json!("");
    std::fs::write(&sidecar, record.to_string()).unwrap();
    std::fs::remove_file(home.join("hold")).unwrap();

    let engine = Engine::start(home, &shim).await;
    shows(&engine, "did not get the last message").await;
    engine.at_its_prompt().await;
    let chat = engine.chat().await;
    let (heard, asked) = sorted_out(&chat);
    let notice = "stub did not get the last message. Send again what you still need.";
    assert_eq!(heard.replace(notice, ""), turn(1));
    assert_eq!(asked, ["count, please", "a second"]);
    assert!(!read().contains("a second"));
    sends(&engine, "a third").await;
    engine
        .until("the next turn", async |e| e.words(2).await == WORDS)
        .await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copilot_that_lost_the_conversation_says_so_when_it_goes_on() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let agent = ("copilot", None);
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    engine.stop().await;
    engine.launch(agent, home, true, "please 2").await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    engine.stop().await;

    std::fs::remove_dir_all(home.join(".copilot")).unwrap();
    engine.launch(agent, home, true, "please 3").await;
    shows(&engine, "over 3").await;
    let chat = engine.chat().await;
    assert!(chat[said.len()].1.contains("does not remember"), "{chat:?}");
    assert_eq!(chat[said.len() + 1..], turn_of(agent, 3));
}

/// How the stand-ins start from here on: after so many seconds, or "not".
fn starts(home: &Path, how: &str) {
    std::fs::write(home.join("starts"), how).unwrap();
}

/// How many messages the agent was given.
fn turns_run(home: &Path) -> u64 {
    let files = std::fs::read_dir(home.join("conversations"));
    let files = files.into_iter().flatten().flatten();
    files.map(|file| file.metadata().unwrap().len()).sum()
}

async fn asked(engine: &Engine) -> Vec<String> {
    sorted_out(&engine.chat().await).1
}

/// Messages for an agent that is still starting are in the chat at once. The
/// next engine sends them, or the chat says that the agent never got them.
async fn messages_while_it_starts(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    starts(home, "3");
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    sends(&engine, "please 2").await;
    engine
        .until("both are shown", async |e| asked(e).await.len() == 2)
        .await;
    assert_ne!(engine.mode().await, "input");
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    assert_eq!(turns_run(home), 0);
    shows(&engine, "t2-b40 ").await;
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    assert_eq!(turns_run(home), 2);
    engine.stop().await;

    // Stopped before the chat could know what else was said: the message and
    // its fate are in it all the same.
    engine.launch(agent, home, true, "please 3").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.stop().await;
    shows(&engine, "stopped before it got the last message").await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2", "please 3"]);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(turns_run(home), 2);
}

/// Nobody reads the file of a stopped Pi again, so it stops once that is saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_pi_terminal_that_stops_leaves_all_it_said_in_the_saved_chat() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(("pi", None), home, false, "please 1").await;
    shows(&engine, "call_1 bash").await;
    // A disk that is busy for a moment.
    let busy = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    shows(&engine, "t1-b1 ").await;
    let free = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        drop(busy);
    });
    engine.stop().await;
    engine.kill();
    free.await.unwrap();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.chat().await, turn_of(("pi", None), 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_for_an_opencode_that_starts_are_not_lost() {
    messages_while_it_starts(("opencode", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_for_a_pi_terminal_that_starts_are_not_lost() {
    messages_while_it_starts(("pi", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_that_does_not_start_says_so_in_the_chat() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    starts(home, "not");
    let engine = Engine::start(home, &shim).await;
    let agent = ("opencode", None);
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "OpenCode did not start").await;
    shows(&engine, "stopped before it got the last message").await;
    assert_eq!(asked(&engine).await, ["please 1"]);
    engine
        .until("it stops", async |e| e.mode().await == "stopped")
        .await;
}

/// Everything stops while a message waits behind a turn. Whether OpenCode came
/// to it nobody knows, but it still has the conversation.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_opencode_may_not_have_got_before_a_power_cut_is_told() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let agent = ("opencode", None);
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    sends(&engine, "please 2").await;
    engine
        .until("it is shown", async |e| asked(e).await.len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.kill();
    all_die(home);
    std::fs::remove_file(home.join("hold")).unwrap();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "OpenCode may not have got the last message.").await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);

    engine.launch(agent, home, true, "please 3").await;
    shows(&engine, "-b40 ").await;
    let (heard, _) = sorted_out(&engine.chat().await);
    assert!(!heard.contains("does not remember"), "{heard}");
    engine.stop().await;
}

/// Two messages wait behind a turn when the user stops the session.
async fn waiting_at_a_stop(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    engine
        .until("it is at work", async |_| turns_run(home) == 1)
        .await;
    // Pi's terminal writes its file at the end of what it says.
    if agent != ("pi", None) {
        shows(&engine, "t1-a1 ").await;
    }
    sends(&engine, "please 2").await;
    sends(&engine, "please 3").await;
    // At once: the driver may not have come to them.
    engine.stop().await;
    shows(&engine, "stopped before it got the last 2 messages").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2", "please 3"]);
    let chat = engine.chat().await;
    let told = chat.iter().filter(|item| item.1.contains("before it got"));
    assert_eq!(told.count(), 1);
    assert_eq!(turns_run(home), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_opencode_is_told() {
    waiting_at_a_stop(("opencode", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_pi_is_told() {
    waiting_at_a_stop(("pi", Some("Be brief."))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_pi_terminal_is_told() {
    waiting_at_a_stop(("pi", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_copilot_is_told() {
    waiting_at_a_stop(("copilot", None)).await;
}

/// Nothing of turns 1 and 2 comes after the message that the session was
/// resumed with, except where the agent took so long to start that the message
/// is shown before anybody could know of the rest.
async fn goes_on_behind_them(engine: &Engine, agent: Agent, home: &Path) {
    engine.launch(agent, home, true, "please 3").await;
    shows(engine, &format!("t3-b{HALF} ")).await;
    engine.at_its_prompt().await;
    let chat = engine.chat().await;
    let shown_early = engine.chat_with_all_notices().await;
    if shown_early.iter().any(|item| item.1.contains(SLOW)) {
        let all: Vec<_> = (1..4).flat_map(|n| turn_of(agent, n)).collect();
        assert_eq!(sorted_out(&chat), sorted_out(&all));
        return;
    }
    let third = of("user_message", "please 3");
    let at = chat.iter().position(|item| *item == third).unwrap();
    let both: Vec<_> = (1..3).flat_map(|n| turn_of(agent, n)).collect();
    assert_eq!(
        sorted_out(&chat[..at]),
        sorted_out(&both),
        "then {:?}",
        &chat[at..]
    );
    let last = turn_of(agent, 3);
    assert_eq!(sorted_out(&chat[at..]), sorted_out(&last));
}

/// The server knows of a turn that no engine saw.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_resumed_opencode_comes_after_what_the_chat_missed() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let agent = ("opencode", None);
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    comes_to(&engine, &turn_of(agent, 1)).await;
    std::fs::write(home.join("hold"), "").unwrap();
    sends(&engine, "please 2").await;
    shows(&engine, "call_2 bash").await;
    engine.kill();
    std::fs::remove_file(home.join("hold")).unwrap();
    // It ends the turn alone.
    let ended = format!("t2-b{HALF} ");
    let told = |file: std::fs::DirEntry| {
        std::fs::read_to_string(file.path()).is_ok_and(|chat| chat.contains(&ended))
    };
    let kept = || std::fs::read_dir(home.join("opencode")).unwrap().flatten();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !kept().any(told) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the turn ends");
    all_die(home);
    let engine = Engine::start(home, &shim).await;
    goes_on_behind_them(&engine, agent, home).await;
    engine.stop().await;
}

/// The conversation is from a version that saved no chats.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_resumed_pi_terminal_comes_after_its_file() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let agent = ("pi", None);
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    sends(&engine, "please 2").await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    engine.stop().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.kill();
    for file in ["chats.db", "chats.db-wal", "chats.db-shm"] {
        let _ = std::fs::remove_file(home.join("data").join(file));
    }
    // One that takes a while to read.
    let ends = |path: &PathBuf| {
        path.to_string_lossy()
            .ends_with(&format!("_{SESSION}.jsonl"))
    };
    let folders = std::fs::read_dir(home.join(".pi/agent/sessions")).unwrap();
    let mut files = folders
        .flatten()
        .flat_map(|folder| std::fs::read_dir(folder.path()).unwrap().flatten())
        .map(|entry| entry.path());
    let file = files.find(ends).unwrap();
    let nothing = "{\"type\":\"label\"}\n".repeat(50_000);
    let conversation = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, nothing + &conversation).unwrap();
    let engine = Engine::start(home, &shim).await;
    goes_on_behind_them(&engine, agent, home).await;
    engine.stop().await;
}

/// Announces a call without its input, and dies there when asked to; else it
/// says what it runs and ends the turn once there is a file `go`.
const CALLER: &str = r#"#!/bin/sh
up() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":%s}}\n' "$1"
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      up '{"sessionUpdate":"tool_call","toolCallId":"c","title":"bash"}'
      up '{"sessionUpdate":"usage_update","used":77,"size":100}'
      case "$line" in *die*) sleep 0.3; exit 3 ;; esac
      while [ ! -e go ]; do sleep 0.05; done
      up '{"sessionUpdate":"tool_call_update","toolCallId":"c","status":"completed","rawInput":{"command":"ls"}}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_input_does_not_come_is_in_the_chat_however_it_ends() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    for asked in ["die", "work"] {
        let tmp = home_with(CALLER);
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        engine.spawn(home, false, Some(asked)).await;
        if asked == "work" {
            // What the agent sent after the call has been read.
            engine
                .until("it calls", async |e| {
                    let row = e.get(&format!("/sessions/{SESSION}")).await;
                    row["status_line"]["context_used_pct"] == 77.0
                })
                .await;
            engine.stop().await;
        }
        engine
            .until("it stops", async |e| e.mode().await == "stopped")
            .await;
        let call = of("tool_use", "call_1 bash");
        assert_eq!(engine.chat().await[1], call, "{asked}");
        engine.kill();
        let engine = Engine::start(home, &shim).await;
        assert_eq!(engine.chat().await[1], call, "{asked}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_shows_while_it_runs_and_gets_its_input_from_the_next_engine() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let tmp = home_with(CALLER);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.spawn(home, false, Some("work")).await;
    shows(&engine, "call_1 bash").await;
    assert_eq!(engine.mode().await, "responding");
    tokio::time::sleep(Duration::from_secs(1)).await;
    engine.kill();
    std::fs::write(home.join("go"), "").unwrap();
    let mut engine = Engine::start(home, &shim).await;
    engine.at_its_prompt().await;
    for _ in 0..2 {
        let path = format!("/sessions/{SESSION}/conversation");
        let items = engine.get(&path).await["items"].take();
        let items = items.as_array().unwrap().clone();
        let kinds: Vec<_> = items.iter().map(|item| item["kind"].clone()).collect();
        assert_eq!(kinds, ["user_message", "tool_use", "tool_result"]);
        assert_eq!(items[1]["input"], json!({ "command": "ls" }));
        tokio::time::sleep(Duration::from_secs(1)).await;
        engine.kill();
        engine = Engine::start(home, &shim).await;
    }
}
