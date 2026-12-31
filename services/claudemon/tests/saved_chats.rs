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
        // A terminal goes on telling the port that it was started with.
        let known = home.join("hook-port");
        let hooks = std::fs::read_to_string(&known).unwrap_or_else(|_| port());
        std::fs::write(&known, &hooks).unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_claudemon"))
            .args(["serve", "--hook-port", &hooks, "--api-port", &api])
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

    /// One of the agents in `support/agents.py`.
    async fn launch(&self, agent: Agent, home: &Path, resume: bool, first: &str) {
        if agent == TERMINAL {
            // The engine knows a terminal Claude by its name.
            let how = ["--session-id", "--resume"][usize::from(resume)];
            let body = json!({
                "argv": [home.join("claude"), how, SESSION],
                "cwd": home, "session_id": SESSION, "first_message": first,
            });
            let (ok, said) = self.post("/sessions/spawn", body).await;
            assert!(ok, "{said}");
            return;
        }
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

    /// The chat as a client reads it: who said what.
    async fn chat(&self) -> Vec<(String, String)> {
        self.chat_of(SESSION).await
    }

    async fn chat_of(&self, id: &str) -> Vec<(String, String)> {
        let reply = self.get(&format!("/sessions/{id}/conversation")).await;
        let items = reply["items"].as_array().cloned().unwrap_or_default();
        let text = |item: &Value| {
            let kind = item["kind"].as_str().unwrap().to_owned();
            let text = match kind.as_str() {
                "tool_use" => format!("{} {}", item["id"], item["name"]),
                "tool_result" => format!("{} {}", item["tool_use_id"], item["content"]),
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
fn home() -> tempfile::TempDir {
    home_with(AGENT)
}

fn home_with(script: &str) -> tempfile::TempDir {
    let home = tempfile::Builder::new().prefix("chats").tempdir().unwrap();
    let agent = home.path().join("agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, PermissionsExt::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&agent, home.path().join("claude")).unwrap();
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

/// Provider and role instructions of a session. With those Pi has no terminal.
type Agent = (&'static str, Option<&'static str>);
const AGENTS: &str = include_str!("support/agents.py");
const CLAUDE: Agent = ("claude", None);
const TERMINAL: Agent = ("claude in a terminal", None);
/// Words in each of the two texts of a turn (`WORDS` there).
const HALF: usize = 40;

/// What turn `n` of `agent` leaves in the chat.
fn turn_of(agent: Agent, n: usize) -> Vec<(String, String)> {
    let text = |part: &str| -> String {
        let words = (1..=HALF).map(|w| format!("t{n}-{part}{w} "));
        let text: String = words.collect();
        match agent {
            CLAUDE | TERMINAL => text.trim_end().into(),
            _ => text,
        }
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
    reads(engine, said).await;
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    is(engine, said).await;
}

async fn reads(engine: &Engine, said: &[(String, String)]) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while engine.chat().await != said && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    is(engine, said).await;
}

async fn is(engine: &Engine, said: &[(String, String)]) {
    let chat = engine.chat().await;
    assert!(
        chat == said,
        "{:#?}\nis not\n{:#?}",
        brief(&chat),
        brief(said)
    );
}

/// Each item without the middle of its text.
fn brief(chat: &[(String, String)]) -> Vec<String> {
    let brief = |(kind, text): &(String, String)| {
        let words: Vec<&str> = text.split(' ').collect();
        match words.len() {
            0..5 => format!("{kind}: {text}"),
            n => format!("{kind}: {} .. {} ({n})", words[0], words[n - 1]),
        }
    };
    chat.iter().map(brief).collect()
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

/// Typed into a terminal, which the engine may still believe at work.
async fn tells(engine: &Engine, agent: Agent, text: &str) {
    if agent != TERMINAL {
        return sends(engine, text).await;
    }
    let typed = format!("\u{1b}[200~{text}\u{1b}[201~\r");
    let typed = json!({ "text": typed, "newline": false });
    engine.session("/input", typed).await;
    // An engine killed at once would not have passed it on.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// The shim, where the stand-ins can run.
fn shim_and_python() -> Option<PathBuf> {
    let python = Command::new("python3").arg("--version").output();
    let found = shim().filter(|_| python.is_ok());
    if found.is_none() {
        eprintln!("skipping: build crates/workspacer-shim with --bins first, and have python3");
    }
    found
}

async fn a_whole_life(agent: Agent) {
    let Some(shim) = shim_and_python() else {
        return;
    };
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
    // A terminal says that its turn ended in a hook, which the engine that was
    // killed may have had.
    if agent == TERMINAL {
        reads(&engine, &said).await;
    } else {
        comes_to(&engine, &said).await;
    }

    // Killed in a tool call, and the turn ends while there is no engine.
    tells(&engine, agent, "please 2").await;
    shows(&engine, "call_2 bash").await;
    engine.kill();
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let engine = Engine::start(home, &shim).await;
    said.extend(turn_of(agent, 2));
    // Nobody took the terminal's hook.
    if agent != TERMINAL {
        engine.at_its_prompt().await;
    }
    reads(&engine, &said).await;

    // Killed at rest, twice.
    engine.kill();
    Engine::start(home, &shim).await.kill();
    let engine = Engine::start(home, &shim).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    reads(&engine, &said).await;

    // Killed with a message waiting behind the turn.
    tells(&engine, agent, "please 3").await;
    shows(&engine, "t3-a1 ").await;
    tells(&engine, agent, "please 4").await;
    shows(&engine, "call_3 bash").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, &format!("t4-b{HALF}")).await;
    engine.at_its_prompt().await;
    let before = said.len();
    said.extend(turn_of(agent, 3));
    said.extend(turn_of(agent, 4));
    let chat = engine.chat().await;
    assert_eq!(sorted_out(&chat[before..]), sorted_out(&said[before..]));
    let said = chat;

    // Stopped, and read by this engine and the next. A stopped agent does not
    // say it again, and a chat is written a moment after it grew.
    engine.stop().await;
    assert_eq!(engine.chat().await, said);
    tokio::time::sleep(Duration::from_millis(800)).await;
    engine.kill();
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
    let Some(shim) = shim_and_python() else {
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
    let notice = engine.chat().await[said.len()].clone();
    assert!(notice.1.contains("does not remember"), "{notice:?}");
    said.push(notice);
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminals_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(TERMINAL).await;
}

/// The user goes on with the conversation in a terminal of their own.
fn outside(home: &Path, prompt: &str) {
    let mut claude = Command::new(home.join("claude"));
    claude.args(["--resume", SESSION, "--outside", prompt]);
    let done = claude.current_dir(home).env("HOME", home).status();
    assert!(done.unwrap().success());
}

fn transcript(home: &Path) -> PathBuf {
    let projects = std::fs::read_dir(home.join(".claude/projects")).unwrap();
    let project = projects.map(|entry| entry.unwrap().path()).next();
    project.unwrap().join(format!("{SESSION}.jsonl"))
}

fn without_chats(home: &Path) {
    for name in ["chats.db", "chats.db-wal", "chats.db-shm"] {
        let _ = std::fs::remove_file(home.join("data").join(name));
    }
}

/// Said in Workspacer and in plain `claude`, in turn: with no engine, with the
/// session stopped, and before the chats were saved at all. In the end nothing
/// reads the transcript.
async fn in_and_out(agent: Agent) {
    let Some(shim) = shim_and_python() else {
        return;
    };
    let tmp = home_with(AGENTS);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    engine.stop().await;

    // While it is stopped, and while the engine is off.
    outside(home, "please 2");
    said.extend(turn_of(agent, 2));
    reads(&engine, &said).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    engine.kill();
    outside(home, "please 3");
    said.extend(turn_of(agent, 3));
    let engine = Engine::start(home, &shim).await;
    // First seen by a search.
    engine
        .until("it is found", async |e| {
            let found = e.get(&format!("/search?q=t3-b{HALF}")).await;
            found["results"][0]["session_id"] == SESSION
        })
        .await;
    reads(&engine, &said).await;

    // Before a resume, unread.
    outside(home, "please 4");
    said.extend(turn_of(agent, 4));
    engine.launch(agent, home, true, "please 5").await;
    said.extend(turn_of(agent, 5));
    comes_to(&engine, &said).await;

    // An engine that knows of no chats, and saves none.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let kept = home.join("kept.db");
    engine.stop().await;
    engine.kill();
    std::fs::rename(home.join("data/chats.db"), &kept).unwrap();
    without_chats(home);
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, true, "please 6").await;
    said.extend(turn_of(agent, 6));
    comes_to(&engine, &said).await;
    sends(&engine, "please 7").await;
    shows(&engine, "t7-a3 ").await;
    engine.kill();
    without_chats(home);
    std::fs::rename(&kept, home.join("data/chats.db")).unwrap();
    // The chats are back, and lack two turns; one goes on.
    let engine = Engine::start(home, &shim).await;
    said.extend(turn_of(agent, 7));
    comes_to(&engine, &said).await;

    // Claude deletes old transcripts.
    engine.stop().await;
    reads(&engine, &said).await;
    std::fs::remove_file(transcript(home)).unwrap();
    reads(&engine, &said).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    reads(&engine, &said).await;
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_chat_goes_on_in_and_outside_of_workspacer() {
    in_and_out(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminals_chat_goes_on_in_and_outside_of_workspacer() {
    in_and_out(TERMINAL).await;
}

/// `/clear`, `/compact` and a rewind in the terminal, each with the engine
/// killed right after.
#[tokio::test(flavor = "multi_thread")]
async fn a_terminals_clear_compaction_and_rewind_are_in_the_chat_once() {
    let Some(shim) = shim_and_python() else {
        return;
    };
    let tmp = home_with(AGENTS);
    let home = tmp.path();
    let kinds = |chat: &[(String, String)]| -> Vec<String> {
        let brief = |(kind, text): &(String, String)| match kind.as_str() {
            "user_message" => format!("> {text}"),
            _ => kind.clone(),
        };
        chat.iter().map(brief).collect()
    };
    let turn = |n: usize| kinds(&turn_of(TERMINAL, n));
    let mut said = turn(1);
    let mut engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    comes_to(&engine, &turn_of(TERMINAL, 1)).await;
    let steps: [(&str, Vec<String>); 5] = [
        ("please 2", turn(2)),
        ("/rewind please 2", Vec::new()),
        ("please 3", turn(3)),
        (
            "/compact",
            ["compaction", "slash_command", "command_output"]
                .map(String::from)
                .into(),
        ),
        ("please 4", turn(4)),
    ];
    for (n, (step, adds)) in steps.into_iter().enumerate() {
        sends(&engine, step).await;
        if step == "please 3" {
            said.truncate(turn(1).len());
        }
        said.extend(adds);
        engine
            .until(step, async |e| kinds(&e.chat().await) == said)
            .await;
        engine.at_its_prompt().await;
        if n != 1 {
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        engine
            .until("it is still so", async |e| kinds(&e.chat().await) == said)
            .await;
    }
    sends(&engine, "/clear").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    sends(&engine, "please 5").await;
    said.push("slash_command".into());
    said.extend(turn(5));
    engine
        .until("it goes on in a new file", async |e| {
            kinds(&e.chat().await) == said
        })
        .await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    engine
        .until("it is still so", async |e| kinds(&e.chat().await) == said)
        .await;
    engine.kill();
}

/// A fork has what its source had up to there, once, and is on its own then.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_fork_begins_with_the_part_of_its_source() {
    let Some(shim) = shim_and_python() else {
        return;
    };
    let tmp = home_with(AGENTS);
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CLAUDE, home, false, "please 1").await;
    let mut said = turn_of(CLAUDE, 1);
    comes_to(&engine, &said).await;
    sends(&engine, "please 2").await;
    said.extend(turn_of(CLAUDE, 2));
    comes_to(&engine, &said).await;
    let rows = engine
        .get(&format!("/sessions/{SESSION}/conversation"))
        .await;
    let second = rows["items"].as_array().unwrap().iter();
    let second = second.rev().find(|item| item["text"] == "please 2");
    let second = second.unwrap()["uuid"].clone();
    let source = said.clone();
    for (n, (id, before)) in [
        ("0a1b2c3d-0000-4000-8000-0000000000f1", Value::Null),
        ("0a1b2c3d-0000-4000-8000-0000000000f2", second),
    ]
    .into_iter()
    .enumerate()
    {
        let turn = 3 + n;
        let mut wanted = match before.is_null() {
            true => source.clone(),
            false => turn_of(CLAUDE, 1),
        };
        let (ok, why) = engine
            .post(
                "/sessions/spawn-managed",
                json!({
                    "provider": "claude", "bin": home.join("agent"), "cwd": home,
                    "session_id": id, "resume": SESSION, "fork": true,
                    "fork_before": before, "first_message": format!("please {turn}"),
                }),
            )
            .await;
        assert!(ok, "{why}");
        wanted.extend(turn_of(CLAUDE, turn));
        engine
            .until("the fork answers", async |e| e.chat_of(id).await == wanted)
            .await;
    }
    assert_eq!(engine.chat().await, source);
    engine.stop().await;
    engine.session("/forget", json!({})).await;
    let fork = engine.chat_of("0a1b2c3d-0000-4000-8000-0000000000f1").await;
    assert_eq!(fork[..source.len()], source);
    engine.kill();
}
