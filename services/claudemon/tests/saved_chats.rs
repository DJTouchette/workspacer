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

#[path = "support/retention.rs"]
mod retention;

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

/// A port that is still free when the next engine asks for it again: below the
/// ones a system gives to whoever asks for any.
fn port_to_keep() -> u16 {
    static TRIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    loop {
        let tried = TRIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let port =
            20_000 + ((std::process::id().wrapping_mul(61).wrapping_add(tried)) % 10_000) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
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
        // A terminal goes on telling the port that it was started with.
        let known = home.join("hook-port");
        let hooks = std::fs::read_to_string(&known).unwrap_or_else(|_| port_to_keep().to_string());
        std::fs::write(&known, &hooks).unwrap();
        let log = home.join("engine.log");
        let before = std::fs::read(&log).map_or(0, |log| log.len());
        let file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&log);
        let file = file.unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_claudemon"))
            .args(["serve", "--hook-port", &hooks, "--api-port", "0"])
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
            if Instant::now() >= deadline {
                let row = self.get(&format!("/sessions/{SESSION}")).await;
                panic!("never happened: {what}; {row}");
            }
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
            return self.open_terminal(SESSION, home, resume, first).await;
        }
        if agent == CODEX_ALONE {
            let body = json!({
                "argv": [home.join("agent")], "rollout_provider": "codex",
                "cwd": home, "session_id": SESSION,
            });
            let (ok, said) = self.post("/sessions/spawn", body).await;
            assert!(ok, "{said}");
            // Nothing says that it is at its prompt before its rollout does.
            return tells(self, TERMINAL, first).await;
        }
        let provider = agent.0.split(' ').next();
        let mut body = json!({
            "provider": provider, "instructions": agent.1, "bin": home.join("agent"),
            "cwd": home, "session_id": SESSION, "first_message": first,
        });
        if agent == CODEX {
            body["transport"] = json!("stream");
        }
        if resume {
            body["resume"] = json!(SESSION);
        }
        let (ok, said) = self.post("/sessions/spawn-managed", body).await;
        assert!(ok, "{said}");
    }

    /// Whether a search finds this session by `words`.
    async fn finds(&self, words: &str) -> bool {
        self.finds_in(SESSION, words).await
    }

    async fn finds_in(&self, session: &str, words: &str) -> bool {
        let found = self.get(&format!("/search?q={words}")).await;
        let hits = found["results"].as_array().cloned().unwrap_or_default();
        hits.iter().any(|hit| hit["session_id"] == session)
    }

    /// Whether a search finds the turns in the chat of `session`, which says
    /// `said`, and none that it went back on.
    async fn search_agrees(&self, session: &str, said: &[(String, String)]) {
        for n in 1..=7 {
            let asked = format!("please {n}");
            let wanted = said
                .iter()
                .any(|(kind, text)| kind == "user_message" && text.contains(&asked));
            let words = format!("%22please%20{n}%22");
            self.until(&format!("search finds turn {n}: {wanted}"), async |e| {
                e.finds_in(session, &words).await == wanted
            })
            .await;
        }
    }

    /// A terminal with Claude in it, as session `id`.
    async fn open_terminal(&self, id: &str, home: &Path, resume: bool, first: &str) {
        // The engine knows a terminal Claude by its name.
        let how = ["--session-id", "--resume"][usize::from(resume)];
        let body = json!({
            "argv": [home.join("claude"), how, id],
            "cwd": home, "session_id": id, "first_message": first,
        });
        let (ok, said) = self.post("/sessions/spawn", body).await;
        assert!(ok, "{said}");
    }

    async fn mode(&self) -> String {
        let row = self.get(&format!("/sessions/{SESSION}")).await;
        row["mode"].as_str().unwrap_or_default().to_owned()
    }

    /// The end of its last turn, which finished with a reply.
    async fn end_of_its_turn(&self) -> Value {
        let end = async |e: &Engine| {
            let mut row = e.get(&format!("/sessions/{SESSION}")).await;
            row["last_turn"].take()
        };
        let finished = async |e: &Engine| end(e).await["outcome"] == "finished";
        self.until("the turn is finished", finished).await;
        let end = end(self).await;
        assert!(end["reply"].is_string(), "{end}");
        end
    }

    /// Where a reader is that has read everything, and what each item is
    /// known by.
    async fn place(&self) -> (u64, Value) {
        let mut chat = self.get(&format!("/sessions/{SESSION}/conversation")).await;
        (chat["seq"].as_u64().unwrap(), chat["item_ids"].take())
    }

    /// The chat as a client reads it: who said what, and the tool calls by
    /// their number in it.
    async fn chat(&self) -> Vec<(String, String)> {
        // Said of an agent that takes longer than ten seconds, as any does on
        // a machine that is busy enough.
        let mut chat = self.chat_of(SESSION).await;
        chat.retain(|item| !item.1.contains(SLOW));
        chat
    }

    async fn chat_of(&self, id: &str) -> Vec<(String, String)> {
        let reply = self.get(&format!("/sessions/{id}/conversation")).await;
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

/// A home with the ACP agent in it.
fn home() -> Home {
    home_with(AGENT)
}

fn home_with(script: &str) -> Home {
    let home = tempfile::Builder::new().prefix("chats").tempdir().unwrap();
    let agent = home.path().join("agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, PermissionsExt::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&agent, home.path().join("claude")).unwrap();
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
    engine
        .until("it is found while it is said", async |e| {
            e.finds("count%20please").await && e.finds("t1-w20").await
        })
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
    for said in ["t1-w199", "t2-w150", "and%20again"] {
        let until = format!("{said} is found");
        engine.until(&until, async |e| e.finds(said).await).await;
    }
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
    assert!(!engine.finds("count%20please").await);
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert!(engine.chat().await.is_empty());
    assert!(!engine.finds("count%20please").await);
    engine.kill();
}

/// Chats another build wrote are made searchable after the start. The engine is
/// killed again and again while it does that, and goes on from where it was.
#[tokio::test(flavor = "multi_thread")]
async fn chats_from_before_the_index_are_found_whatever_kills_the_engine() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    const CHATS: usize = 200;
    let tmp = home();
    let home = tmp.path();
    Engine::start(home, &shim).await.kill();
    let db = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
    let text = |chat: usize, n: usize| {
        let filler: String = (0..1500).map(|w| format!("w{} ", w * n + chat)).collect();
        json!({ "text": format!("marker{chat} {filler}") }).to_string()
    };
    db.execute_batch("BEGIN").unwrap();
    for chat in 0..CHATS {
        db.execute(
            "INSERT INTO chats (session_id, seq, revision, created_at, updated_at)
             VALUES (?1, 10, 1, ?2, ?2)",
            rusqlite::params![format!("old-{chat}"), 1_700_000_000_000 + chat as i64],
        )
        .unwrap();
        let row = db.last_insert_rowid();
        for id in 1..=10 {
            db.execute(
                "INSERT INTO items (chat, id, seq, kind, body)
                 VALUES (?1, ?2, ?2, 'assistant_text', ?3)",
                rusqlite::params![row, id as i64, text(chat, id)],
            )
            .unwrap();
        }
    }
    db.execute_batch("COMMIT").unwrap();
    let left = || -> i64 {
        let sql = "SELECT COUNT(*) FROM chats WHERE rowid NOT IN (SELECT chat FROM search_chats)";
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    };

    let (mut kills, mut before) = (0, i64::MAX);
    loop {
        let engine = Engine::start(home, &shim).await;
        let now = left();
        assert!(now <= before, "{now} chats left after {before}");
        if now == 0 {
            break;
        }
        engine
            .until("it goes on", async |_| left() + 20 <= now || now <= 20)
            .await;
        before = now;
        kills += 1;
        engine.kill();
        if now <= 20 {
            break;
        }
    }
    assert!(kills > 1, "too quick to be killed at it");
    let engine = Engine::start(home, &shim).await;
    engine
        .until("everything is searchable", async |e| {
            let found = e.get("/search?q=marker7").await;
            found.get("results").is_some() && found.get("incomplete").is_none()
        })
        .await;
    for chat in (0..CHATS).step_by(23) {
        let found = engine.get(&format!("/search?q=marker{chat}")).await;
        let of: std::collections::BTreeSet<_> = found["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["session_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(of, [format!("old-{chat}")].into(), "{found}");
    }
    let sound: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sound, "ok");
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
    // A terminal goes on telling the port that it was started with.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hook_port = free.local_addr().unwrap().port();
    drop(free);
    let begin = || {
        let config = ServeConfig {
            host: "127.0.0.1".into(),
            hook_port,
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

    // An agent that has nothing more to say holds no close up.
    claudemon::agent_shim::set_detach_on_shutdown(false);
    let (mut daemon, mut engine) = start().await;
    std::fs::write(home.join("claude"), AGENTS).unwrap();
    for agent in [CLAUDE, CODEX, TERMINAL, CODEX_ALONE] {
        let forgets = format!("/sessions/{SESSION}/forget");
        for written in [".claude/projects", ".codex/sessions"] {
            let _ = std::fs::remove_dir_all(home.join(written));
        }
        engine
            .until("it is deleted", async |e| {
                e.post(&forgets, json!({})).await.0
            })
            .await;
        engine.launch(agent, home, false, "please 1").await;
        shows(&engine, &format!("-b{HALF}")).await;
        engine.at_its_prompt().await;
        let said = engine.chat().await;
        assert_eq!(said.len(), 5, "{agent:?}: {:?}", brief(&said));
        let began = Instant::now();
        daemon.shutdown().await.unwrap();
        let took = began.elapsed();
        assert!(took < Duration::from_millis(1500), "{agent:?}: {took:?}");
        (daemon, engine) = start().await;
        reads(&engine, &said).await;
    }

    // What the user says right before it is the agent's all the same.
    for agent in [CLAUDE, CODEX, TERMINAL, CODEX_TERMINAL] {
        let forgets = format!("/sessions/{SESSION}/forget");
        engine
            .until("it is deleted", async |e| {
                e.post(&forgets, json!({})).await.0
            })
            .await;
        for written in [".claude/projects", ".codex/sessions", "conversations"] {
            let _ = std::fs::remove_dir_all(home.join(written));
        }
        engine.launch(agent, home, false, "please 1").await;
        has_them_all(&engine, home, 1).await;
        engine.at_its_prompt().await;
        sends(&engine, "please 2").await;
        claudemon::agent_shim::set_detach_on_shutdown(true);
        daemon.shutdown().await.unwrap();
        (daemon, engine) = start().await;
        let got = has_them_all(&engine, home, 2).await;
        engine.at_its_prompt().await;
        std::fs::write(home.join("hold"), "").unwrap();
        sends(&engine, "please 3").await;
        shows(&engine, &format!("t{}-a{HALF}", got + 1)).await;
        sends(&engine, "please 4").await;
        claudemon::agent_shim::set_detach_on_shutdown(true);
        daemon.shutdown().await.unwrap();
        std::fs::remove_file(home.join("hold")).unwrap();
        (daemon, engine) = start().await;
        has_them_all(&engine, home, 4).await;
        engine.at_its_prompt().await;

        // Or the chat says that it is not, when the agent is stopped too.
        claudemon::agent_shim::set_detach_on_shutdown(false);
        sends(&engine, "please 5").await;
        daemon.shutdown().await.unwrap();
        (daemon, engine) = start().await;
        shows(&engine, "please 5").await;
        let chat = engine.chat().await;
        let asked = sorted_out(&chat).1;
        assert_eq!(asked.len(), 5, "{agent:?}: {asked:?}");
        let told = chat.iter().any(|item| item.1.contains("the last message"));
        assert!(
            told || turns_run(home) == 5,
            "{agent:?}: {:?}",
            brief(&chat)
        );
    }
    daemon.shutdown().await.unwrap();
}

/// Provider and role instructions of a session. With those Pi has no terminal.
type Agent = (&'static str, Option<&'static str>);
const AGENTS: &str = include_str!("support/agents.py");
const CLAUDE: Agent = ("claude", None);
const TERMINAL: Agent = ("claude in a terminal", None);
const CODEX: Agent = ("codex", None);
const CODEX_TERMINAL: Agent = ("codex in a terminal", None);
/// Only its terminal, which the engine knows nothing of but its rollout.
const CODEX_ALONE: Agent = ("codex alone in a terminal", None);
/// Words in each of the two texts of a turn (`WORDS` there).
const HALF: usize = 40;
/// With these a message is so long that Claude's terminal marks it as a paste.
const LINES: &str = "one\ntwo\n\n\tthree\nfour\nfive\nsix\nseven\n";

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
    let tool = match agent {
        CODEX | CODEX_TERMINAL | CODEX_ALONE => "shell",
        _ => "bash",
    };
    let mut turn = vec![
        of("user_message", &format!("please {n}")),
        of("assistant_text", &text("a")),
        of("tool_use", &format!("call_{n} {tool}")),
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

/// A terminal tells the end of its turn in a hook, which the engine that was
/// killed may have had, or none.
async fn comes_to_after_a_kill(engine: &Engine, agent: Agent, said: &[(String, String)]) {
    match agent {
        TERMINAL => reads(engine, said).await,
        _ => comes_to(engine, said).await,
    }
}

async fn reads(engine: &Engine, said: &[(String, String)]) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while engine.chat().await != said && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    is(engine, said).await;
    engine.search_agrees(SESSION, said).await;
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

/// Home, shim and agents for one test, or nothing where they cannot run.
fn agents() -> Option<(PathBuf, Home)> {
    let python = Command::new("python3").arg("--version").output();
    let (Some(shim), Ok(_)) = (shim(), python) else {
        eprintln!("skipping: no shim, or no python3");
        return None;
    };
    Some((shim, home_with(AGENTS)))
}

async fn a_whole_life(agent: Agent) {
    if let Some((shim, tmp)) = agents() {
        a_whole_life_in(agent, &shim, tmp.path()).await;
    }
}

async fn a_whole_life_in(agent: Agent, shim: &Path, home: &Path) {
    // Killed in the first text of the reply, and again in the second.
    let engine = Engine::start(home, shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "t1-a9 ").await;
    engine.kill();
    let engine = Engine::start(home, shim).await;
    shows(&engine, "t1-b1 ").await;
    engine.kill();
    let engine = Engine::start(home, shim).await;
    let mut said = turn_of(agent, 1);
    comes_to_after_a_kill(&engine, agent, &said).await;

    // Killed in a tool call that goes on, and the turn ends while there is no
    // engine.
    let holds = agent != ("pi", None); // It writes nothing of its turn yet.
    if holds {
        std::fs::write(home.join("hold"), "").unwrap();
    }
    tells(&engine, agent, "please 2").await;
    shows(&engine, "call_2 ").await;
    engine.kill();
    if holds {
        let engine = Engine::start(home, shim).await;
        engine
            .until("it works", async |e| e.mode().await == "responding")
            .await;
        engine.kill();
        std::fs::remove_file(home.join("hold")).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let started = std::time::SystemTime::now();
    let engine = Engine::start(home, shim).await;
    said.extend(turn_of(agent, 2));
    // Nobody took the terminal's hook.
    if agent != TERMINAL {
        engine.at_its_prompt().await;
        let end = engine.end_of_its_turn().await;
        let started = started.duration_since(std::time::UNIX_EPOCH).unwrap();
        if matches!(agent.0.split(' ').next(), Some("codex" | "opencode")) {
            assert!(end["at"].as_u64().unwrap() < started.as_millis() as u64);
        }
    }
    reads(&engine, &said).await;

    // Killed at rest, twice, with everything written.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let place = engine.place().await;
    engine.kill();
    Engine::start(home, shim).await.kill();
    let engine = Engine::start(home, shim).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    reads(&engine, &said).await;
    assert_eq!(engine.place().await, place);

    // Killed with a message waiting behind the turn.
    tells(&engine, agent, "please 3").await;
    shows(&engine, "t3-a1 ").await;
    tells(&engine, agent, "please 4").await;
    shows(&engine, "please 4").await;
    shows(&engine, "call_3 ").await;
    engine.kill();
    let engine = Engine::start(home, shim).await;
    shows(&engine, &format!("t4-b{HALF}")).await;
    engine.at_its_prompt().await;
    let before = said.len();
    let since = format!("/sessions/{SESSION}/conversation?since={}", place.0);
    let since = engine.get(&since).await["items"].take();
    assert!(since[0]["text"].as_str().unwrap().contains("please 3"));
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
    let engine = Engine::start(home, shim).await;
    // A terminal's end is read once more from its transcript.
    match agent {
        TERMINAL => reads(&engine, &said).await,
        _ => assert_eq!(engine.chat().await, said),
    }

    // Resumed: the agent remembers, and counts on.
    engine.launch(agent, home, true, "please 5").await;
    let mut said = said;
    said.extend(turn_of(agent, 5));
    comes_to(&engine, &said).await;
    if !matches!(agent, CLAUDE | TERMINAL) {
        used(&engine, "please 1", 5, 5).await;
    }

    engine.stop().await;
    engine.session("/forget", json!({})).await;
    assert!(engine.chat().await.is_empty());
    engine.kill();
    let engine = Engine::start(home, shim).await;
    assert!(engine.chat().await.is_empty());
    assert!(!in_the_files(home, "please 1"));
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(("opencode", None)).await;
}

/// What the hub adds goes in at once where an agent rests that the engine came
/// back to: nobody waits for the end of a message that was heard before.
async fn the_hub_adds_to_a_chat_after_a_kill(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let board = |revision: u64| {
        json!({"items": [{
            "kind": "board", "id": "b1", "title": "Load test", "revision": revision, "via": "hub",
            "by": {"who": "agent"}, "link": {"open": "board", "target": "b1"},
        }]})
    };
    // The file is written a moment later, and nobody says it again.
    let saved = async |engine: &Engine, revision: u64| {
        let text = format!("\"revision\":{revision}");
        engine
            .until("it is saved", async |_| in_the_files(home, &text))
            .await;
    };
    let boards = async |engine: &Engine| {
        let chat = engine
            .get(&format!("/sessions/{SESSION}/conversation"))
            .await;
        let items = chat["items"].as_array().cloned().unwrap_or_default();
        let boards = items.iter().filter(|item| item["kind"] == "board");
        boards
            .map(|item| item["revision"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    engine.at_its_prompt().await;
    engine.session("/items", board(1)).await;
    engine
        .until("the board is in", async |e| boards(e).await == [1])
        .await;
    saved(&engine, 1).await;
    engine.kill();

    let engine = Engine::start(home, &shim).await;
    engine.at_its_prompt().await;
    // The first is known, though another engine put it in.
    engine.session("/items", board(1)).await;
    engine.session("/items", board(2)).await;
    engine
        .until("the next one is in", async |e| boards(e).await == [1, 2])
        .await;
    saved(&engine, 2).await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(boards(&engine).await, [1, 2]);
    assert!(engine.finds("load%20test").await);
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_adds_to_an_opencode_chat_after_a_kill() {
    the_hub_adds_to_a_chat_after_a_kill(("opencode", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_adds_to_a_pi_chat_after_a_kill() {
    the_hub_adds_to_a_chat_after_a_kill(("pi", Some("Be brief."))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_adds_to_a_copilot_chat_after_a_kill() {
    the_hub_adds_to_a_chat_after_a_kill(("copilot", None)).await;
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

/// What History and the session's row say it was used for.
async fn used(engine: &Engine, first: &str, prompts: u64, calls: u64) {
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    assert_eq!(
        (&row["user_prompts"], &row["tool_calls"]),
        (&json!(prompts), &json!(calls))
    );
    let counted = async |e: &Engine| {
        let search = format!("/history?q={}", first.replace(' ', "%20"));
        let found = e.get(&search).await["sessions"].take();
        let row = found.as_array().and_then(|found| found.first()).cloned();
        let row = row.unwrap_or_default();
        row["session_id"] == SESSION
            && row["first_prompt"] == first
            && (&row["user_prompts"], &row["tool_calls"]) == (&json!(prompts), &json!(calls))
    };
    engine.until("History has its use", counted).await;
}

/// The chat of the one subagent `nth` turned to.
async fn of_subagent(engine: &Engine, nth: usize) -> Vec<(String, String)> {
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    let id = row["subagents"][nth]["id"].as_str().unwrap_or("none");
    engine.chat_of(&format!("{SESSION}/subagents/{id}")).await
}

fn work_of_subagent(n: usize) -> Vec<(String, String)> {
    let text = |part: &str| -> String {
        let words = (1..=HALF).map(|w| format!("t{n}-{part}{w} "));
        words.collect()
    };
    vec![
        of("user_message", &format!("task {n}")),
        of("assistant_text", &text("ka")),
        of("tool_use", "call_1 bash"),
        of("tool_result", &format!("call_1 k-out-{n}")),
        of("assistant_text", &text("kb")),
    ]
}

/// Listed once each, and with these chats.
async fn has_subagents(engine: &Engine, chats: &[Vec<(String, String)>]) {
    let deadline = Instant::now() + Duration::from_secs(40);
    for (nth, chat) in chats.iter().enumerate() {
        while of_subagent(engine, nth).await != *chat && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let read = of_subagent(engine, nth).await;
        assert!(
            read == *chat,
            "{:#?}\nis not\n{:#?}",
            brief(&read),
            brief(chat)
        );
    }
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    let listed = row["subagents"].as_array().map_or(0, Vec::len);
    assert_eq!(listed, chats.len(), "{}", row["subagents"]);
}

async fn a_subagent_is_saved(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let says = async |engine: &Engine, what: &str| {
        engine
            .until(what, async |e| {
                of_subagent(e, 0).await.iter().any(|i| i.1.contains(what))
            })
            .await;
    };
    // Killed while the subagent speaks, and again in its tool call.
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "delegate 1").await;
    says(&engine, "t1-ka9 ").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    says(&engine, "call_1 bash").await;
    let running = work_of_subagent(1)[..3].to_vec();
    has_subagents(&engine, &[running]).await;
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    assert_eq!(row["subagents"][0]["status"], "running");
    engine.kill();
    // It ends, and its parent, while there is no engine.
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let engine = Engine::start(home, &shim).await;
    has_subagents(&engine, &[work_of_subagent(1)]).await;
    engine.at_its_prompt().await;
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    assert_eq!(row["subagents"][0]["status"], "complete");
    let chat = engine.chat().await;
    assert!(!chat
        .iter()
        .any(|i| i.1.contains("-ka") || i.1.contains("-kb") || i.1 == "task 1"));
    // Its words, prompts and tools are not its parent's.
    used(&engine, "delegate 1", 1, 2).await;

    // Another one, heard to its end by one engine.
    sends(&engine, "delegate 2").await;
    shows(&engine, &format!("t2-b{HALF}")).await;
    engine.at_its_prompt().await;
    let both = [work_of_subagent(1), work_of_subagent(2)];
    has_subagents(&engine, &both).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    has_subagents(&engine, &both).await;

    engine.stop().await;
    has_subagents(&engine, &both).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_subagents(&engine, &both).await;
    used(&engine, "delegate 1", 2, 4).await;

    // Resumed: what is saved already is not added again.
    engine.launch(agent, home, true, "please 3").await;
    shows(&engine, &format!("t3-b{HALF}")).await;
    engine.at_its_prompt().await;
    has_subagents(&engine, &both).await;
    used(&engine, "delegate 1", 3, 5).await;

    engine.stop().await;
    assert!(in_the_files(home, "t1-ka9 "));
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    let child = row["subagents"][0]["id"].as_str().unwrap().to_owned();
    let child = format!("{SESSION}/subagents/{child}");
    engine.session("/forget", json!({})).await;
    assert!(engine.chat_of(&child).await.is_empty());
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert!(engine.chat_of(&child).await.is_empty());
    assert!(!in_the_files(home, "t1-ka9 "));
    assert!(!in_the_files(home, "task 2"));
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_subagents_chat_is_saved_once_through_kills_and_a_resume() {
    a_subagent_is_saved(("opencode", None)).await;
}

/// Nobody listens to its end, and the server that does know it goes as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_completes_the_chat_of_an_opencode_subagent_that_was_cut_off() {
    let Some((shim, tmp)) = agents() else { return };
    let (home, agent) = (tmp.path(), ("opencode", None));
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "delegate 1").await;
    has_subagents(&engine, &[work_of_subagent(1)[..3].to_vec()]).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    engine.kill();
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    all_die(home);
    let engine = Engine::start(home, &shim).await;
    has_subagents(&engine, &[work_of_subagent(1)[..3].to_vec()]).await;
    engine.launch(agent, home, true, "please 2").await;
    has_subagents(&engine, &[work_of_subagent(1)]).await;
    shows(&engine, &format!("t2-b{HALF}")).await;
    engine.stop().await;
    has_subagents(&engine, &[work_of_subagent(1)]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copilot_subagents_chat_is_saved_once_through_kills_and_a_resume() {
    a_subagent_is_saved(("copilot", None)).await;
}

/// OpenCode lost the conversation: the chat stays, and says what the agent
/// does not know any more.
#[tokio::test(flavor = "multi_thread")]
async fn an_opencode_that_forgot_says_so_in_the_chat() {
    let agent = ("opencode", None);
    let Some((shim, tmp)) = agents() else { return };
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

/// From the engine's first answer on, a Codex at work reads so, and the chat
/// has what it said with no engine there: whether it answers or not.
async fn at_work_through_a_restart(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let (hold, hangs) = (home.join("hold"), home.join("hangs"));
    std::fs::write(&hold, "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "call_1 shell").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.mode().await, "responding");
    engine.kill();

    // Its turn goes on while it answers nothing.
    std::fs::write(&hangs, "").unwrap();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.mode().await, "responding");
    engine.kill();
    std::fs::remove_file(&hold).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let began = Instant::now();
    let engine = Engine::start(home, &shim).await;
    let took = began.elapsed();
    assert!(took < Duration::from_secs(15), "up after {took:?}");
    is(&engine, &turn_of(agent, 1)).await;
    std::fs::remove_file(&hangs).unwrap();
    comes_to(&engine, &turn_of(agent, 1)).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    assert_eq!(engine.mode().await, "input");
    is(&engine, &turn_of(agent, 1)).await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_at_work_reads_so_from_the_first_answer_of_the_next_engine() {
    at_work_through_a_restart(CODEX).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_at_work_reads_so_from_the_first_answer_of_the_next_engine() {
    at_work_through_a_restart(CODEX_TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_alone_at_work_reads_so_from_the_first_answer_of_the_next_engine() {
    at_work_through_a_restart(CODEX_ALONE).await;
}

/// What Codex says with nobody connected is in its rollout once its turn is
/// over: it is not stopped before, and the chat has all of it.
async fn a_turn_goes_on_without_its_connection(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let hold = home.join("hold");
    std::fs::write(&hold, "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, "call_1 shell").await;
    std::fs::write(home.join("drops"), "").unwrap();
    std::fs::remove_file(&hold).unwrap();
    engine
        .until("the connection is gone", async |_| {
            !home.join("drops").exists()
        })
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    sends(&engine, "nobody hears this").await;
    engine
        .until("it stops", async |e| e.mode().await == "stopped")
        .await;
    let mut chat = engine.chat().await;
    let told = chat.split_off(turn_of(agent, 1).len());
    assert_eq!(chat, turn_of(agent, 1));
    let [dropped, unheard, missed] = &told[..] else {
        panic!("{told:?}");
    };
    assert!(dropped.1.contains("closed its connection"), "{told:?}");
    assert_eq!(unheard.1, "nobody hears this");
    assert!(missed.1.contains("stopped before"), "{told:?}");

    engine.launch(agent, home, true, "please 2").await;
    shows(&engine, "call_2 out-2").await;
    engine.at_its_prompt().await;
    let mut chat = engine.chat().await;
    chat.retain(|item| !told.contains(item));
    assert_eq!(chat, [turn_of(agent, 1), turn_of(agent, 2)].concat());
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_that_drops_the_connection_ends_its_turn() {
    a_turn_goes_on_without_its_connection(CODEX).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_that_drops_the_connection_ends_its_turn() {
    a_turn_goes_on_without_its_connection(CODEX_TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminals_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(CODEX).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminals_chat_is_saved_once_through_kills_and_a_resume() {
    a_whole_life(CODEX_TERMINAL).await;
}

/// An engine is killed in the moment after it told a reader what it had not
/// written yet. That reader goes on from its place with the next engine, and
/// gets all that it has not seen. `CHAT_KILLS` says how often.
async fn a_reader_goes_on_after_a_kill(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let kills = std::env::var("CHAT_KILLS").map_or(4, |kills| kills.parse().unwrap());
    let mut engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, &format!("t1-b{HALF}")).await;
    let said = |chat: &Value| -> String {
        let items = chat["items"].as_array().unwrap().iter();
        // The words, each with a space after it.
        let text = items.filter_map(|item| item["text"].as_str());
        text.map(|text| format!("{text} ")).collect()
    };
    let mut missed = Vec::new();
    for kill in 0..kills {
        let turn = 2 + 2 * kill;
        engine.at_its_prompt().await;
        tells(&engine, agent, &format!("please {turn}")).await;
        let moment = match (agent, kill % 2) {
            // Its text comes in one piece.
            (TERMINAL, 0) => format!("t{turn}-a1 "),
            (_, 1) => format!("call_{turn} "),
            _ => format!("t{turn}-a{} ", 5 + 7 * kill % 30),
        };
        shows(&engine, &moment).await;
        let whole = format!("/sessions/{SESSION}/conversation");
        let held = engine.get(&whole).await;
        engine.kill();

        engine = Engine::start(home, &shim).await;
        shows(&engine, &format!("t{turn}-b{HALF}")).await;
        // Nobody may have taken the terminal's hook.
        if agent != TERMINAL {
            engine.at_its_prompt().await;
        }
        tells(&engine, agent, &format!("please {}", turn + 1)).await;
        shows(&engine, &format!("t{}-b{HALF}", turn + 1)).await;
        let since = engine.get(&format!("{whole}?since={}", held["seq"])).await;
        let (held, since) = (said(&held), said(&since));
        let words = (1..=HALF).flat_map(|w| ["a", "b"].map(|part| format!("{part}{w} ")));
        let words: Vec<String> = words.collect();
        for turn in [turn, turn + 1] {
            let words = words.iter().map(|word| format!("t{turn}-{word}"));
            for word in words.chain([format!("please {turn} ")]) {
                if !held.contains(&word) && !since.contains(&word) {
                    missed.push(word);
                }
            }
        }
    }
    assert!(missed.is_empty(), "never told to the reader: {missed:?}");
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_a_claude_goes_on_after_a_kill() {
    a_reader_goes_on_after_a_kill(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_a_claude_terminal_goes_on_after_a_kill() {
    a_reader_goes_on_after_a_kill(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_a_codex_goes_on_after_a_kill() {
    a_reader_goes_on_after_a_kill(CODEX).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_a_codex_terminal_goes_on_after_a_kill() {
    a_reader_goes_on_after_a_kill(CODEX_TERMINAL).await;
}

/// The user goes on with the conversation in a terminal of their own.
fn outside(home: &Path, agent: Agent, prompt: &str) {
    let mut cli = Command::new(home.join("agent"));
    match agent {
        CODEX => cli.args(["exec", "resume", &codex_thread(home), prompt]),
        _ => cli.args(["--resume", SESSION, "--outside", prompt]),
    };
    let done = cli.current_dir(home).env("HOME", home).status();
    assert!(done.unwrap().success());
}

fn codex_thread(home: &Path) -> String {
    let noted = home.join(format!(".workspacer/codex-threads/{SESSION}.json"));
    let noted: Value = serde_json::from_slice(&std::fs::read(noted).unwrap()).unwrap();
    noted["thread_id"].as_str().unwrap().to_owned()
}

/// Its provider deletes what it wrote.
fn delete_transcript(home: &Path, agent: Agent) {
    match agent {
        CODEX => std::fs::remove_dir_all(home.join(".codex/sessions")).unwrap(),
        _ => std::fs::remove_file(transcript(home)).unwrap(),
    }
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

/// Said in Workspacer and in the plain CLI, in turn: with no engine, with the
/// session stopped, and before the chats were saved at all. In the end nothing
/// reads the transcript.
async fn in_and_out(agent: Agent) {
    if let Some((shim, tmp)) = agents() {
        in_and_out_in(agent, &shim, tmp.path()).await;
    }
}

async fn in_and_out_in(agent: Agent, shim: &Path, home: &Path) {
    let engine = Engine::start(home, shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    engine.stop().await;

    // While it is stopped, and while the engine is off.
    outside(home, agent, "please 2");
    said.extend(turn_of(agent, 2));
    reads(&engine, &said).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    engine.kill();
    outside(home, agent, "please 3");
    said.extend(turn_of(agent, 3));
    let engine = Engine::start(home, shim).await;
    // First seen by a search.
    engine
        .until("it is found", async |e| {
            let found = e.get(&format!("/search?q=t3-b{HALF}")).await;
            found["results"][0]["session_id"] == SESSION
        })
        .await;
    reads(&engine, &said).await;

    // Before a resume, unread.
    outside(home, agent, "please 4");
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
    let engine = Engine::start(home, shim).await;
    engine.launch(agent, home, true, "please 6").await;
    said.extend(turn_of(agent, 6));
    comes_to(&engine, &said).await;
    sends(&engine, "please 7").await;
    shows(&engine, "t7-a3 ").await;
    engine.kill();
    without_chats(home);
    std::fs::rename(&kept, home.join("data/chats.db")).unwrap();
    // The chats are back, and lack two turns; one goes on.
    let engine = Engine::start(home, shim).await;
    said.extend(turn_of(agent, 7));
    comes_to_after_a_kill(&engine, agent, &said).await;

    engine.stop().await;
    reads(&engine, &said).await;
    delete_transcript(home, agent);
    reads(&engine, &said).await;
    engine.kill();
    let engine = Engine::start(home, shim).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_chat_goes_on_in_and_outside_of_workspacer() {
    in_and_out(CODEX).await;
}

/// Its files have no ids of messages, and are not as its wire tells them.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_with_an_older_codex_is_saved_once_too() {
    for life in [true, false] {
        let Some((shim, tmp)) = agents() else { return };
        std::fs::write(tmp.path().join("old"), "").unwrap();
        match life {
            true => a_whole_life_in(CODEX, &shim, tmp.path()).await,
            false => in_and_out_in(CODEX, &shim, tmp.path()).await,
        }
    }
}

/// A Codex without an app-server is followed by its rollout alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_codex_that_is_only_a_terminal_has_its_chat_saved_from_its_rollout() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("no-server"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX_TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    let mut said = engine.chat().await;
    said.truncate(1);
    assert!(said[0].1.contains("rollout"), "{said:?}");
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    said.extend(turn_of(CODEX, 1));
    reads(&engine, &said).await;
    engine.at_its_prompt().await;
    sends(&engine, "please 2").await;
    shows(&engine, "t2-a1 ").await;
    engine.kill();
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let engine = Engine::start(home, &shim).await;
    said.extend(turn_of(CODEX, 2));
    comes_to(&engine, &said).await;
    engine.end_of_its_turn().await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    reads(&engine, &said).await;
    // The next terminal begins a conversation of its own, in the same chat.
    engine.launch(CODEX_TERMINAL, home, true, "please 3").await;
    shows(&engine, "t3-a1 ").await;
    let notice = engine.chat().await.swap_remove(said.len());
    assert!(notice.1.contains("rollout"), "{notice:?}");
    said.push(notice);
    said.extend(turn_of(CODEX, 3));
    comes_to(&engine, &said).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    engine.at_its_prompt().await;
    sends(&engine, "please 4").await;
    said.extend(turn_of(CODEX, 4));
    comes_to(&engine, &said).await;
    engine.kill();
}

/// It takes nothing while it starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_stopped_while_it_starts_says_what_it_did_not_get() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("no-server"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX_TERMINAL, home, false, "please 1").await;
    shows(&engine, "rollout").await;
    engine.stop().await;
    shows(&engine, "Codex stopped before it got the last message.").await;
    let said = engine.chat().await;
    assert!(said.iter().any(|(_, text)| text == "please 1"), "{said:?}");
    engine.kill();
}

/// What the user types in its terminal.
async fn types(engine: &Engine, keys: &str) {
    let keys = json!({ "text": keys, "newline": false });
    engine.session("/input", keys).await;
}

/// Whether to trust a folder is the user's to say. An Enter there is a yes, and
/// a message ends with one.
#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_that_asks_about_its_folder_is_given_no_message_before_the_answer() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    for file in ["no-server", "asks-trust"] {
        std::fs::write(home.join(file), "").unwrap();
    }
    let typed = || std::fs::read_to_string(home.join("typed-at-question")).unwrap_or_default();
    let engine = Engine::start(home, &shim).await;
    let with_a_role = (CODEX_TERMINAL.0, Some("You look after the tests."));
    engine.launch(with_a_role, home, false, "please 1").await;
    tokio::time::sleep(Duration::from_secs(13)).await;
    assert_eq!(typed(), "");
    shows(&engine, "“1. Trust and continue”").await;
    // It waits through a restart of the engine too.
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(typed(), "");
    types(&engine, "\r").await;
    shows(&engine, "t1-b40").await;
    let said = engine.chat().await;
    let asked = |(_, text): &&(String, String)| text == "please 1";
    assert_eq!(said.iter().filter(asked).count(), 1, "{said:?}");
    assert_eq!(typed(), "\r");
    // And so does its role, which goes with the first message.
    sends(&engine, "please 2").await;
    shows(&engine, "t2-b40").await;
    let rollouts = home.join(".codex/sessions");
    let rows = std::process::Command::new("grep")
        .args(["-rh", "please [12]"])
        .arg(rollouts)
        .output();
    let rows = String::from_utf8(rows.unwrap().stdout).unwrap();
    for row in rows.lines() {
        let has_role = row.contains("You look after the tests.");
        assert_eq!(has_role, row.contains("please 1"), "{row}");
    }
    assert!(rows.contains("please 1"));
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_whose_folder_is_not_trusted_says_what_it_did_not_get() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    for file in ["no-server", "asks-trust"] {
        std::fs::write(home.join(file), "").unwrap();
    }
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX_TERMINAL, home, false, "please 1").await;
    shows(&engine, "“1. Trust and continue”").await;
    types(&engine, "2").await;
    shows(&engine, "Codex did not get the last message.").await;
    let said = engine.chat().await;
    assert!(said.iter().any(|(_, text)| text == "please 1"), "{said:?}");
    engine.kill();
}

/// A rollout says nothing of which terminal it is of. The folder has one that
/// just stopped, and two that start together.
#[tokio::test(flavor = "multi_thread")]
async fn codex_terminals_in_a_folder_keep_their_chats_apart() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("no-server"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX_TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-b40").await;
    engine.end_of_its_turn().await;
    engine.stop().await;
    let pair = [
        "7b6c2f0e-1d0a-4f0e-9a53-3c1c6a1f2b02",
        "7b6c2f0e-1d0a-4f0e-9a53-3c1c6a1f2b03",
    ];
    for id in pair {
        let body = json!({
            "provider": "codex", "bin": home.join("agent"), "cwd": home, "session_id": id,
        });
        let (ok, said) = engine.post("/sessions/spawn-managed", body).await;
        assert!(ok, "{said}");
    }
    // What was asked in each of the two.
    let asked = async |e: &Engine| {
        let mut asked = Vec::new();
        for id in pair {
            let said = e.chat_of(id).await.into_iter().map(|(_, text)| text);
            asked.push(said.filter(|text| text.starts_with("please")).collect());
        }
        <[Vec<String>; 2]>::try_from(asked).unwrap()
    };
    let none: [Vec<String>; 2] = Default::default();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(asked(&engine).await, none);

    for (number, id) in pair.into_iter().enumerate().rev() {
        let message = json!({ "text": format!("please {number} of two") });
        let path = format!("/sessions/{id}/message");
        let (ok, said) = engine.post(&path, message).await;
        assert!(ok, "{said}");
        let has_it = async |e: &Engine| !asked(e).await[number].is_empty();
        engine.until("its chat has the message", has_it).await;
        // The other one looks for its rollout too.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let own = [0, 1].map(|number| vec![format!("please {number} of two")]);
    assert_eq!(asked(&engine).await, own);
    engine.kill();
}

/// Titles can be off in Codex's settings.
#[tokio::test(flavor = "multi_thread")]
async fn a_codex_terminal_without_titles_gets_its_messages() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    for file in ["no-server", "no-titles"] {
        std::fs::write(home.join(file), "").unwrap();
    }
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX_TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-b40").await;
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_codex_chat_went_back_on_is_gone_and_a_compaction_takes_nothing() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CODEX, home, false, "please 1").await;
    let mut said = turn_of(CODEX, 1);
    comes_to(&engine, &said).await;
    sends(&engine, "please 2").await;
    comes_to(&engine, &[said.clone(), turn_of(CODEX, 2)].concat()).await;
    let second = message_id(&engine, "please 2").await;
    engine
        .session("/revert", json!({ "user_message_id": second }))
        .await;
    comes_to(&engine, &said).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    comes_to(&engine, &said).await;
    sends(&engine, "please 3").await;
    let third = |number: usize| -> Vec<(String, String)> {
        let turn = turn_of(CODEX, 3).into_iter();
        turn.map(|(kind, text)| (kind, text.replace("call_3", &format!("call_{number}"))))
            .collect()
    };
    said.extend(third(2));
    comes_to(&engine, &said).await;
    engine.session("/compact", json!({})).await;
    said.push(of("compaction", ""));
    comes_to(&engine, &said).await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    reads(&engine, &said).await;
    // From its rollouts alone, it is the same.
    engine.kill();
    without_chats(home);
    let engine = Engine::start(home, &shim).await;
    reads(&engine, &said).await;
    engine.kill();
}

/// `/clear`, `/compact` and a rewind in the terminal, each with the engine
/// killed right after.
#[tokio::test(flavor = "multi_thread")]
async fn a_terminals_clear_compaction_and_rewind_are_in_the_chat_once() {
    let Some((shim, tmp)) = agents() else { return };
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
            // What the hook told is saved a moment later.
            tokio::time::sleep(Duration::from_millis(300)).await;
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        engine
            .until("it is still so", async |e| kinds(&e.chat().await) == said)
            .await;
        // A rewind shows with the next prompt.
        assert_eq!(engine.finds("t2-b3").await, n <= 1, "{step}");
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

/// Claude has a new session id after each `/clear`, and names the folder of
/// both terminals. What is typed into one goes on in its chat.
#[tokio::test(flavor = "multi_thread")]
async fn terminals_in_one_folder_keep_their_chats_however_often_they_clear() {
    const OTHER: &str = "0a1b2c3d-0000-4000-8000-0000000000c2";
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let prompts = async |engine: &Engine, id: &str| -> Vec<String> {
        let mut chat = engine.chat_of(id).await;
        chat.retain(|item| item.0 == "user_message");
        chat.into_iter().map(|item| item.1).collect()
    };
    let mut engine = Engine::start(home, &shim).await;
    let mut said = [(SESSION, Vec::new()), (OTHER, Vec::new())];
    for (id, said) in &mut said {
        let first = format!("first {id}");
        engine.open_terminal(id, home, false, &first).await;
        said.push(first);
    }
    let rests = async |engine: &Engine, id: &str, count: usize| {
        let rests = async |e: &Engine| {
            let row = e.get(&format!("/sessions/{id}")).await;
            row["mode"] == "input" && prompts(e, id).await.len() == count
        };
        engine.until("the turn ends", rests).await;
    };
    for round in 1..=4 {
        for (id, said) in &mut said {
            rests(&engine, id, said.len()).await;
            let row = format!("/sessions/{id}");
            let before = engine.get(&row).await;
            for text in ["/clear".to_owned(), format!("{round} {id}")] {
                let (ok, why) = engine
                    .post(&format!("{row}/message"), json!({ "text": text }))
                    .await;
                assert!(ok, "{why}");
                // A session that starts over takes no message in between.
                let cleared = async |e: &Engine| {
                    let now = e.get(&row).await;
                    now["transcript_path"] != before["transcript_path"] && now["mode"] == "input"
                };
                engine.until("it is cleared", cleared).await;
            }
            said.push(format!("{round} {id}"));
            rests(&engine, id, said.len()).await;
        }
        if round == 2 {
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        for (id, said) in &said {
            assert_eq!(&prompts(&engine, id).await, said, "round {round}");
        }
    }
    let rows = engine.get("/sessions").await;
    assert_eq!(rows.as_array().map(Vec::len), Some(2), "{rows}");
    for (id, said) in &mut said {
        let end = json!({ "signal": "SIGTERM" });
        let (ok, why) = engine.post(&format!("/sessions/{id}/signal"), end).await;
        assert!(ok, "{why}");
        let stopped = async |e: &Engine| {
            let row = e.get(&format!("/sessions/{id}")).await;
            row["mode"] == "stopped"
        };
        engine.until("it stops", stopped).await;
        let last = format!("last {id}");
        engine.open_terminal(id, home, true, &last).await;
        said.push(last);
        rests(&engine, id, said.len()).await;
    }
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    for (id, said) in &said {
        assert_eq!(&prompts(&engine, id).await, said);
    }
    engine.kill();
}

/// After a `/clear` Claude goes on in another file, with nothing of before. So
/// do a resume and a fork, and the chat has what is in all of them, once.
async fn a_clear(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let projects = || transcript(home).parent().unwrap().to_owned();
    let said = |chat: &[(String, String)]| -> Vec<String> {
        let says = |kind: &str| ["user_message", "assistant_text", "error"].contains(&kind);
        let words = chat.iter().filter(|(kind, _)| says(kind));
        let words = words.filter(|(_, text)| text != "/clear");
        // "t1-a1 t1-a2 ..": its first word says which it is.
        let brief = |text: &str| match text.contains("overloaded") {
            true => "failed".to_owned(),
            false if text.starts_with('t') => text.split(' ').next().unwrap().to_owned(),
            false => text.to_owned(),
        };
        words.map(|(_, text)| brief(text)).collect()
    };
    let latest = async |engine: &Engine| -> PathBuf {
        let row = engine.get(&format!("/sessions/{SESSION}")).await;
        row["transcript_path"].as_str().unwrap_or_default().into()
    };
    let turn = |n: usize| said(&turn_of(agent, n));
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut wanted = turn(1);
    let has = async |engine: &Engine, wanted: &[String]| {
        let deadline = Instant::now() + Duration::from_secs(40);
        while said(&engine.chat().await) != wanted && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let rests = async |e: &Engine| ["input", "stopped"].contains(&e.mode().await.as_str());
        engine.until("it rests", rests).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(said(&engine.chat().await), wanted);
    };
    has(&engine, &wanted).await;
    for (n, again) in [(2, "please 3"), (4, "please 5")] {
        for text in ["fail", "/clear", &format!("please {n}"), again] {
            sends(&engine, text).await;
            match text {
                "fail" => {
                    wanted.extend(["fail", "failed"].map(String::from));
                    shows(&engine, "overloaded").await;
                    has(&engine, &wanted).await;
                }
                "/clear" => tokio::time::sleep(Duration::from_millis(700)).await,
                text => {
                    wanted.extend(turn(text[7..].parse().unwrap()));
                    has(&engine, &wanted).await;
                }
            }
        }
    }
    let last = latest(&engine).await;
    assert!(!last.ends_with(format!("{SESSION}.jsonl")));
    assert_eq!(std::fs::read_dir(projects()).unwrap().count(), 3);

    // Forked at what was said since, and before.
    for (n, before, keeps) in [(1, "please 5", "please 4"), (2, "please 3", "please 2")] {
        let before = message_id(&engine, before).await;
        let id = format!("0a1b2c3d-0000-4000-8000-0000000000f{n}");
        let (ok, why) = engine
            .post(
                "/sessions/spawn-managed",
                json!({
                    "provider": "claude", "bin": home.join("agent"), "cwd": home, "session_id": id,
                    "resume": SESSION, "fork": true, "fork_before": before, "first_message": "fail",
                }),
            )
            .await;
        assert!(ok, "{why}");
        let file = projects().join(format!("{id}.jsonl"));
        engine
            .until("the fork answers", async |_| {
                std::fs::read_to_string(&file).is_ok_and(|file| file.contains("overloaded"))
            })
            .await;
        let file = std::fs::read_to_string(&file).unwrap();
        assert!(file.contains(keeps) && !file.contains("please 1"));
        let stop = json!({ "signal": "SIGTERM" });
        assert!(engine.post(&format!("/sessions/{id}/signal"), stop).await.0);
    }

    // Stopped, in the next engine, and resumed.
    engine.stop().await;
    has(&engine, &wanted).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has(&engine, &wanted).await;
    engine.launch(agent, home, true, "please 6").await;
    wanted.extend(turn(6));
    has(&engine, &wanted).await;
    assert_eq!(latest(&engine).await, last);
    let file = std::fs::read_to_string(&last).unwrap();
    assert!(file.contains("please 6") && !file.contains("please 3"));
    engine.stop().await;

    // Read from its files, and nothing of them again.
    engine.kill();
    without_chats(home);
    let mut engine = Engine::start(home, &shim).await;
    for _ in 0..2 {
        has(&engine, &wanted).await;
        engine.kill();
        engine = Engine::start(home, &shim).await;
    }
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_goes_on_where_it_was_after_a_clear() {
    a_clear(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_goes_on_where_it_was_after_a_clear() {
    a_clear(TERMINAL).await;
}

/// A backup knows which conversation a session was in last, also where the
/// account's folder is another one by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_from_a_backup_goes_on_behind_its_clear() {
    for agent in [CLAUDE, TERMINAL] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, false, "please 1").await;
        shows(&engine, "t1-a2").await;
        sends(&engine, "/clear").await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        sends(&engine, "please 2").await;
        shows(&engine, "t2-a2").await;
        let rests = async |e: &Engine| e.mode().await == "input";
        engine.until("it rests", rests).await;
        engine.stop().await;
        let before = engine.chat().await;
        let row = engine.get(&format!("/sessions/{SESSION}")).await;
        let last = PathBuf::from(row["transcript_path"].as_str().unwrap());
        assert!(!last.ends_with(format!("{SESSION}.jsonl")));

        let backups = home.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let idle = async |e: &Engine| e.get("/chats/retention").await["work"].is_null();
        let (ok, why) = engine
            .post("/chats/backup", json!({ "folder": backups }))
            .await;
        assert!(ok, "{why}");
        let file = || {
            let mut files = std::fs::read_dir(&backups).unwrap().flatten();
            let file = files.find(|file| file.path().extension().is_some_and(|it| it == "db"));
            file.map(|file| file.path())
        };
        let is_there = async |_: &Engine| file().is_some();
        engine.until("it is backed up", is_there).await;
        engine.until("that is over", idle).await;
        let forget = format!("/sessions/{SESSION}/forget");
        assert!(engine.post(&forget, json!({})).await.0);
        engine.kill();

        let engine = Engine::start(home, &shim).await;
        let import = json!({ "path": file().unwrap() });
        let (ok, why) = engine.post("/chats/backup/import", import).await;
        assert!(ok, "{why}");
        let is_back = async |e: &Engine| !e.chat().await.is_empty();
        engine.until("it is back", is_back).await;
        engine.until("that is over", idle).await;
        assert_eq!(engine.chat().await, before);
        engine.launch(agent, home, true, "please 3").await;
        shows(&engine, "t3-a2").await;
        let said = std::fs::read_to_string(&last).unwrap();
        assert!(said.contains("please 3"), "it went on before the /clear");
        let said = |chat: &[(String, String)], text: &str| {
            chat.iter().filter(|(_, said)| said == text).count()
        };
        let chat = engine.chat().await;
        for n in 1..=3 {
            assert_eq!(said(&chat, &format!("please {n}")), 1, "{chat:?}");
        }
        engine.stop().await;
        engine.kill();
    }
}

/// What a chat of `ask <n>` has, without what the agent knew of.
async fn asks_in(engine: &Engine) -> Vec<String> {
    let chat = engine.chat().await.into_iter();
    let words = chat.filter(|(kind, _)| kind == "user_message" || kind == "assistant_text");
    let words = words.filter(|(_, text)| text != "/clear" && !text.starts_with("/resume"));
    let brief = |text: String| match text.contains("overloaded") {
        true => "overloaded".to_owned(),
        false => text.split(' ').take(2).collect::<Vec<_>>().join(" "),
    };
    words.map(|(_, text)| brief(text)).collect()
}

async fn turn_is_over(engine: &Engine) {
    let over = async |e: &Engine| {
        let row = e.get(&format!("/sessions/{SESSION}")).await;
        row["last_turn"]["outcome"] == "finished"
    };
    engine.until("the turn is finished", over).await;
}

async fn has_asked(engine: &Engine, wanted: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while asks_in(engine).await != wanted && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(asks_in(engine).await, wanted);
    if engine.mode().await != "stopped" {
        engine.at_its_prompt().await;
    }
}

/// Send a command that a terminal goes on in another transcript with.
async fn moves_on(engine: &Engine, command: &str) -> String {
    engine.at_its_prompt().await;
    let path = async |e: &Engine| {
        let row = e.get(&format!("/sessions/{SESSION}")).await;
        row["transcript_path"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let began = async |e: &Engine| !path(e).await.is_empty();
    engine.until("its first hook came", began).await;
    let before = path(engine).await;
    sends(engine, command).await;
    let moved = async |e: &Engine| path(e).await != before;
    engine.until("it goes on in another", moved).await;
    engine.at_its_prompt().await;
    before
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_that_begins_with_a_clear_or_a_resume_has_its_chat() {
    for command in ["/clear", "/resume 0a1b2c3d-0000-4000-8000-0000000000d1"] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        let mut wanted = Vec::new();
        if let Some(earlier) = command.strip_prefix("/resume ") {
            let agent = std::process::Command::new(home.join("agent"))
                .args(["--outside", "ask 1", "--session-id", earlier])
                .env("HOME", home)
                .current_dir(home)
                .status();
            assert!(agent.unwrap().success());
            wanted.extend(["ask 1", "said 1"]);
        }
        engine.open_terminal(SESSION, home, false, "").await;
        moves_on(&engine, command).await;
        sends(&engine, "ask 2").await;
        // Nobody looks until it is there.
        turn_is_over(&engine).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        wanted.extend(["ask 2", "said 2"]);
        has_asked(&engine, &wanted).await;
        engine.kill();
        let engine = Engine::start(home, &shim).await;
        has_asked(&engine, &wanted).await;
        sends(&engine, "ask 3").await;
        wanted.extend(["ask 3", "said 3"]);
        has_asked(&engine, &wanted).await;
        engine.stop().await;
        assert_eq!(asks_in(&engine).await, wanted);
        engine.kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_goes_back_and_forth_between_its_conversations() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    let mut wanted = vec!["ask 1", "said 1"];
    has_asked(&engine, &wanted).await;
    sends(&engine, "fail").await;
    wanted.extend(["fail", "overloaded"]);
    has_asked(&engine, &wanted).await;
    moves_on(&engine, "/clear").await;
    sends(&engine, "ask 2").await;
    wanted.extend(["ask 2", "said 2"]);
    has_asked(&engine, &wanted).await;
    let second = moves_on(&engine, &format!("/resume {SESSION}")).await;
    has_asked(&engine, &wanted).await;
    sends(&engine, "ask 3").await;
    wanted.extend(["ask 3", "said 3"]);
    has_asked(&engine, &wanted).await;
    shows(&engine, "said 3 after 1").await;
    let second = Path::new(&second).file_stem().unwrap().to_str().unwrap();
    moves_on(&engine, &format!("/resume {second}")).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_asked(&engine, &wanted).await;
    sends(&engine, "ask 4").await;
    shows(&engine, "said 4 after 2").await;
    wanted.extend(["ask 4", "said 4"]);
    has_asked(&engine, &wanted).await;
    engine.stop().await;
    engine.launch(TERMINAL, home, true, "ask 5").await;
    shows(&engine, "said 5 after 2 4").await;
    wanted.extend(["ask 5", "said 5"]);
    has_asked(&engine, &wanted).await;
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_behind_a_clear_reaches_a_terminal_at_work() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    sends(&engine, "/clear").await;
    sends(&engine, "ask 2").await;
    shows(&engine, "said 2 after").await;
    engine.kill();
}

/// The `/clear` was not typed yet when the engine was killed.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_behind_a_clear_reaches_a_terminal_after_a_kill() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    sends(&engine, "/clear").await;
    sends(&engine, "ask 2").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "said 2 after").await;
    let chat = engine.chat().await;
    let asked = chat.iter().filter(|item| item.1 == "ask 2");
    assert_eq!(asked.count(), 1, "{:?}", brief(&chat));
    assert!(!chat.iter().any(|item| item.1.contains("the last message")));
    engine.kill();
}

/// Its import was the end of engines. A resume tries it once more, as its old
/// words would come behind the new ones later; if that is no good either, the
/// chat says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_has_what_an_import_left_out_or_says_that_it_is_missing() {
    for (agent, ended_engines, is_read) in [
        (CLAUDE, 2, true),
        (CLAUDE, 3, false),
        (TERMINAL, 2, true),
        (TERMINAL, 3, true),
    ] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, false, "ask 1").await;
        shows(&engine, "said 1").await;
        turn_is_over(&engine).await;
        // It is known by then that the agent has the message.
        tokio::time::sleep(Duration::from_millis(700)).await;
        engine.kill();
        all_die(home);
        let chats = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
        chats.execute("DELETE FROM items", []).unwrap();
        chats.execute("DELETE FROM chats", []).unwrap();
        let times = "INSERT INTO reading (chat, times, far) VALUES (?1, ?2, 1 << 40)";
        chats
            .execute(times, rusqlite::params![SESSION, ended_engines])
            .unwrap();
        drop(chats);
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, true, "ask 2").await;
        shows(&engine, "said 2 after 1").await;
        let (first, old) = match is_read {
            true => (None, &["ask 1", "said 1"][..]),
            false => (Some("Some of"), &[][..]),
        };
        let want: Vec<_> = first
            .iter()
            .chain(old)
            .chain(&["ask 2", "said 2"])
            .collect();
        for _ in 0..2 {
            assert_eq!(
                asks_in(&engine).await.iter().collect::<Vec<_>>(),
                want,
                "{agent:?}"
            );
            engine.kill();
            engine = Engine::start(home, &shim).await;
            shows(&engine, "said 2 after 1").await;
        }
        engine.kill();
    }
}

/// Its chat is not imported yet. What it did not get comes behind the old words,
/// and the chat is there after a restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_claude_that_ended_at_once_is_behind_the_old_words() {
    for agent in [CLAUDE, TERMINAL] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, false, "ask 1").await;
        shows(&engine, "said 1").await;
        turn_is_over(&engine).await;
        engine.stop().await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        engine.kill();
        let chats = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
        chats.execute("DELETE FROM items", []).unwrap();
        chats.execute("DELETE FROM chats", []).unwrap();
        drop(chats);
        starts(home, "not");
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, true, "ask 2").await;
        for _ in 0..3 {
            shows(&engine, "said 1").await;
            shows(&engine, "ask 2").await;
            // A pipe may have taken it already.
            shows(&engine, " got the last message.").await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let chat = asks_in(&engine).await;
            assert_eq!(chat.len(), 4, "{agent:?}: {chat:?}");
            assert_eq!(chat[..3], ["ask 1", "said 1", "ask 2"], "{agent:?}");
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        engine.kill();
        let chats = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
        let of = "SELECT provider FROM chats WHERE agent_id = ''";
        let provider: Option<String> = chats.query_row(of, [], |row| row.get(0)).unwrap();
        assert_eq!(provider.as_deref(), Some("claude"));
    }
}

/// It left no transcript, so nothing of the session runs or is kept in memory
/// when the chat is told.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_message_to_a_claude_that_ended_at_once_is_there_after_a_restart() {
    for agent in [CLAUDE, TERMINAL] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        starts(home, "not");
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, false, "ask 1").await;
        for _ in 0..3 {
            shows(&engine, " got the last message.").await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let chat = asks_in(&engine).await;
            assert_eq!(chat.len(), 2, "{agent:?}: {chat:?}");
            assert_eq!(chat[0], "ask 1", "{agent:?}");
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        engine.kill();
    }
}

/// Until `text` is in a file of a folder in `parent`.
async fn is_written(parent: &Path, text: &str) {
    let has_it = |file: &Path| {
        let bytes = std::fs::read(file).unwrap_or_default();
        bytes.windows(text.len()).any(|at| at == text.as_bytes())
    };
    let files = |folder: PathBuf| {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path())
    };
    let deadline = Instant::now() + Duration::from_secs(40);
    while !files(parent.into())
        .flat_map(files)
        .any(|file| has_it(&file))
    {
        assert!(Instant::now() < deadline, "{text:?} is never written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Cleared while no engine listened, by an agent that is gone as well when the
/// next one starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_that_died_after_a_clear_nobody_saw_goes_on_behind_it() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CLAUDE, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    for text in ["/clear", "ask 2"] {
        sends(&engine, text).await;
    }
    is_written(&home.join("data/agent-shims"), "ask 2").await;
    engine.kill();
    is_written(&home.join(".claude/projects"), "said 2 after").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    all_die(home);
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "said 2").await;
    engine.launch(CLAUDE, home, true, "ask 3").await;
    shows(&engine, "said 3 after 2").await;
    let words = asks_in(&engine).await;
    assert_eq!(
        words[words.len() - 4..],
        ["ask 2", "said 2", "ask 3", "said 3"]
    );
    engine.kill();
}

/// Claude writes that a call was cut off as it is resumed, and only in its
/// transcript.
async fn a_death_in_a_call(agent: Agent) {
    for with_its_engine in [false, true] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(agent, home, false, "ask 1").await;
        shows(&engine, "said 1").await;
        turn_is_over(&engine).await;
        std::fs::write(home.join("hold"), "").unwrap();
        sends(&engine, "ask 2 calls").await;
        shows(&engine, "out of toolu_2_a").await;
        if with_its_engine {
            engine.kill();
            all_die(home);
            engine = Engine::start(home, &shim).await;
        } else {
            all_die(home);
        }
        let gone = async |e: &Engine| e.mode().await == "stopped";
        engine.until("the agent is gone", gone).await;
        std::fs::remove_file(home.join("hold")).unwrap();
        engine.launch(agent, home, true, "ask 3").await;
        shows(&engine, "said 3 after 1 2").await;
        turn_is_over(&engine).await;
        engine.stop().await;
        shows(&engine, "interrupted").await;
        let wanted = [
            "user_message: ask 1",
            "assistant_text: said 1 after",
            "user_message: ask 2 calls",
            "tool_use: call_1 Bash",
            "tool_use: call_2 Bash",
            "tool_result: call_1 out of toolu_2_a",
            "tool_result: call_2 [Tool call interrupted]",
            "user_message: ask 3",
            "assistant_text: said .. 2 (5)",
        ];
        // What the engine said of the death is its own.
        let chat = async |e: &Engine| {
            let mut chat = e.chat().await;
            chat.retain(|(kind, text)| kind != "assistant_text" || text.starts_with("said"));
            brief(&chat)
        };
        assert_eq!(chat(&engine).await, wanted);
        engine.kill();
        without_chats(home);
        let engine = Engine::start(home, &shim).await;
        let same = async |e: &Engine| chat(e).await == wanted;
        engine.until("its transcript says the same", same).await;
        engine.kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_that_died_in_a_call_has_its_result_behind_it() {
    a_death_in_a_call(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_that_died_in_a_call_has_its_result_behind_it() {
    a_death_in_a_call(TERMINAL).await;
}

async fn a_death_right_behind_an_error(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "ask 1").await;
    let mut wanted = vec!["ask 1", "said 1"];
    has_asked(&engine, &wanted).await;
    sends(&engine, "fail").await;
    wanted.extend(["fail", "overloaded"]);
    has_asked(&engine, &wanted).await;
    if agent == CLAUDE {
        // Saved a moment after the message, so it may be missing beside it.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    engine.kill();
    all_die(home);
    if agent == CLAUDE {
        let chats = rusqlite::Connection::open(home.join("data/chats.db")).unwrap();
        let error = "DELETE FROM items WHERE kind = 'assistant_text' AND body LIKE '%overloaded%'";
        assert_eq!(chats.execute(error, []).unwrap(), 1);
    }
    let engine = Engine::start(home, &shim).await;
    has_asked(&engine, &wanted).await;
    engine.launch(agent, home, true, "ask 2").await;
    wanted.extend(["ask 2", "said 2"]);
    has_asked(&engine, &wanted).await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_asked(&engine, &wanted).await;
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_is_in_the_chat_of_a_claude_that_was_killed_behind_it() {
    a_death_right_behind_an_error(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_is_in_the_chat_of_a_claude_terminal_that_was_killed_behind_it() {
    a_death_right_behind_an_error(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rewind_in_one_conversation_of_a_terminal_leaves_the_others_alone() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    has_asked(&engine, &["ask 1", "said 1"]).await;
    sends(&engine, "ask 2").await;
    has_asked(&engine, &["ask 1", "said 1", "ask 2", "said 2"]).await;
    moves_on(&engine, "/clear").await;
    sends(&engine, "ask 3").await;
    shows(&engine, "said 3").await;
    moves_on(&engine, &format!("/resume {SESSION}")).await;
    sends(&engine, "/rewind ask 2").await;
    sends(&engine, "ask 4").await;
    let wanted = ["ask 1", "said 1", "ask 3", "said 3", "ask 4", "said 4"];
    has_asked(&engine, &wanted).await;
    shows(&engine, "said 4 after 1").await;
    engine.stop().await;
    engine.kill();
    without_chats(home);
    let engine = Engine::start(home, &shim).await;
    // One transcript after the other then.
    has_asked(
        &engine,
        &["ask 3", "said 3", "ask 1", "said 1", "ask 4", "said 4"],
    )
    .await;
    engine.kill();
}

/// As an engine from before it kept chats and the list of transcripts left
/// it. `row`: the transcript its row names.
fn by_an_older_engine(home: &Path, row: &str) {
    without_chats(home);
    let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    let set = "UPDATE sessions SET earlier_transcripts = NULL, transcript_path = ?1 WHERE id = ?2";
    db.execute(set, [row, SESSION]).unwrap();
    // The one before was not killed right behind a message.
    db.execute("DELETE FROM unsent", []).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_goes_on_where_it_was_under_an_older_engine() {
    for (runs_on, command) in [
        (false, "/clear"),
        (true, "/clear"),
        (false, "/branch"),
        (true, "/branch"),
    ] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        engine.launch(TERMINAL, home, false, "ask 1").await;
        let mut wanted = vec!["ask 1", "said 1"];
        has_asked(&engine, &wanted).await;
        moves_on(&engine, command).await;
        sends(&engine, "ask 2").await;
        wanted.extend(["ask 2", "said 2"]);
        has_asked(&engine, &wanted).await;
        let row = engine.get(&format!("/sessions/{SESSION}")).await;
        let latest = row["transcript_path"].as_str().unwrap();
        if !runs_on {
            engine.stop().await;
        }
        engine.kill();
        by_an_older_engine(home, latest);

        let engine = Engine::start(home, &shim).await;
        has_asked(&engine, &wanted).await;
        if runs_on {
            moves_on(&engine, command).await;
            sends(&engine, "ask 4").await;
            wanted.extend(["ask 4", "said 4"]);
            has_asked(&engine, &wanted).await;
            engine.stop().await;
        }
        engine.launch(TERMINAL, home, true, "ask 5").await;
        wanted.extend(["ask 5", "said 5"]);
        let knows = match (runs_on, command) {
            (true, "/clear") => "said 5 after 4",
            (false, "/clear") => "said 5 after 2",
            (true, _) => "said 5 after 1 2 4",
            (false, _) => "said 5 after 1 2",
        };
        shows(&engine, knows).await;
        has_asked(&engine, &wanted).await;
        engine.stop().await;
        engine.kill();
        without_chats(home);
        let engine = Engine::start(home, &shim).await;
        has_asked(&engine, &wanted).await;
        engine.kill();
    }
}

/// Such an engine, started again meanwhile, made a session of it and left the
/// terminal there as well. Its chat has both until it goes on, as there.
#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_that_may_be_in_anothers_transcript_goes_on_in_its_first() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    has_asked(&engine, &["ask 1", "said 1"]).await;
    moves_on(&engine, "/clear").await;
    sends(&engine, "ask 2").await;
    has_asked(&engine, &["ask 1", "said 1", "ask 2", "said 2"]).await;
    let row = engine.get(&format!("/sessions/{SESSION}")).await;
    let other = PathBuf::from(row["transcript_path"].as_str().unwrap());
    let id = other.file_stem().unwrap().to_str().unwrap().to_owned();
    engine.stop().await;
    engine.kill();
    by_an_older_engine(home, other.to_str().unwrap());
    let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    let made = "INSERT INTO sessions (id, name, project, cwd, worktree_path, state, created_at, last_event_at, transcript_path)
                SELECT ?1, name, project, cwd, worktree_path, state, created_at, last_event_at, ?2 FROM sessions";
    db.execute(made, [&id, other.to_str().unwrap()]).unwrap();
    drop(db);

    let engine = Engine::start(home, &shim).await;
    has_asked(&engine, &["ask 1", "said 1", "ask 2", "said 2"]).await;
    engine.launch(TERMINAL, home, true, "ask 3").await;
    let mut wanted = vec!["ask 1", "said 1", "ask 3", "said 3"];
    shows(&engine, "said 3 after 1").await;
    has_asked(&engine, &wanted).await;
    engine.stop().await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_asked(&engine, &wanted).await;
    engine.launch(TERMINAL, home, true, "ask 4").await;
    wanted.extend(["ask 4", "said 4"]);
    shows(&engine, "said 4 after 1 3").await;
    has_asked(&engine, &wanted).await;
    let there = engine.get(&format!("/sessions/{id}/conversation")).await;
    assert!(there.to_string().contains("said 2"), "{there}");
    engine.kill();
}

/// An engine that kept no list filed the `/clear` of one under the other that
/// was opened last in the folder. Both stay open through the update.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_terminal_keeps_its_own_words_and_loses_anothers() {
    const OTHER: &str = "0a1b2c3d-0000-4000-8000-0000000000c2";
    for (cleared_itself, cut_off, is_silent) in [
        (false, false, false),
        (false, true, false),
        (false, true, true),
        (true, false, false),
    ] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        let other = format!("/sessions/{OTHER}/message");
        let other_replies = async |engine: &Engine, reply: &str| {
            let replied = async |e: &Engine| {
                let mut chat = e.chat_of(OTHER).await.into_iter();
                chat.any(|item| item.1.contains(reply))
            };
            engine.until("the other one replies", replied).await;
        };
        let other_says = async |engine: &Engine, text: &str| {
            engine.post(&other, json!({ "text": text })).await;
            other_replies(engine, &text.replace("ask", "said")).await;
        };
        engine.open_terminal(OTHER, home, false, "ask 11").await;
        other_replies(&engine, "said 11").await;
        other_says(&engine, "ask 12").await;
        engine.launch(TERMINAL, home, false, "ask 1").await;
        has_asked(&engine, &["ask 1", "said 1"]).await;
        if cleared_itself {
            moves_on(&engine, "/clear").await;
            sends(&engine, "ask 2").await;
            has_asked(&engine, &["ask 1", "said 1", "ask 2", "said 2"]).await;
        } else {
            engine.post(&other, json!({ "text": "/clear" })).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            other_says(&engine, "ask 13").await;
        }
        let of = if cleared_itself { SESSION } else { OTHER };
        let row = engine.get(&format!("/sessions/{of}")).await;
        let cleared = row["transcript_path"].as_str().unwrap().to_owned();
        // The hooks are on record a moment later.
        tokio::time::sleep(Duration::from_millis(500)).await;
        engine.kill();
        by_an_older_engine(home, &cleared);
        let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
        db.execute("UPDATE sessions SET earlier_transcripts = NULL", [])
            .unwrap();
        if !cleared_itself {
            let first = cleared.replace(
                Path::new(&cleared).file_stem().unwrap().to_str().unwrap(),
                OTHER,
            );
            db.execute(
                "UPDATE sessions SET transcript_path = ?1 WHERE id = ?2",
                [&first, OTHER],
            )
            .unwrap();
            db.execute(
                "UPDATE events SET session_id = ?1 WHERE (?3 OR event_type = 'SessionStart')
                    AND json_extract(payload_json, '$.transcript_path') = ?2",
                rusqlite::params![SESSION, &cleared, is_silent],
            )
            .unwrap();
        }
        drop(db);

        let mut engine = Engine::start(home, &shim).await;
        let mut wanted = vec!["ask 1", "said 1"];
        wanted.extend(match cleared_itself {
            true => ["ask 2", "said 2"],
            false => ["ask 13", "said 13"],
        });
        has_asked(&engine, &wanted).await;
        if !is_silent {
            other_says(&engine, "ask 14").await;
        }
        // Until it says something itself, it may be in there.
        if !cleared_itself && !is_silent {
            wanted.extend(["ask 14", "said 14"]);
        }
        has_asked(&engine, &wanted).await;
        if cut_off {
            // The engine is gone when the hook is on record that proves whose
            // those are, and they are still in the chat.
            tokio::time::sleep(Duration::from_millis(500)).await;
            engine.kill();
            let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
            let first = cleared.replace(
                Path::new(&cleared).file_stem().unwrap().to_str().unwrap(),
                SESSION,
            );
            db.execute(
                "UPDATE sessions SET transcript_path = ?1, earlier_transcripts = json_array(?1)
                  WHERE id = ?2",
                [&first, SESSION],
            )
            .unwrap();
            let hook = json!({ "transcript_path": first });
            db.execute(
                "INSERT INTO events (session_id, event_type, timestamp, payload_json)
                 VALUES (?1, 'Stop', unixepoch(), ?2)",
                [SESSION, &hook.to_string()],
            )
            .unwrap();
            drop(db);
            engine = Engine::start(home, &shim).await;
            if is_silent {
                // Nothing tells yet whose those are.
                has_asked(&engine, &wanted).await;
                // The user types there: the last that is on record is its end.
                let keys = json!({ "text": "\x1b[200~ask 14\x1b[201~\r", "newline": false });
                engine.post(&format!("/sessions/{OTHER}/input"), keys).await;
            }
            has_asked(&engine, &wanted[..2]).await;
        }
        sends(&engine, "ask 3").await;
        if !cleared_itself {
            wanted.truncate(2);
        }
        wanted.extend(["ask 3", "said 3"]);
        has_asked(&engine, &wanted).await;
        engine.stop().await;
        engine.launch(TERMINAL, home, true, "ask 4").await;
        wanted.extend(["ask 4", "said 4"]);
        has_asked(&engine, &wanted).await;
        engine.stop().await;
        engine.kill();
        without_chats(home);
        let engine = Engine::start(home, &shim).await;
        has_asked(&engine, &wanted).await;
        engine.kill();
    }
}

/// The conversation a subagent had is kept with its session's, also of one
/// that worked before a `/clear`.
async fn subagents_through_a_clear(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let has_both = async |engine: &Engine| {
        for n in 2..=3 {
            let chat = format!("/sessions/{SESSION}/subagents/a{n}/conversation");
            let did = json!(format!("did {n}"));
            let says = async |e: &Engine| e.get(&chat).await["items"][1]["text"] == did;
            engine.until("a subagent's chat is there", says).await;
        }
    };
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "ask 1").await;
    shows(&engine, "said 1").await;
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    sends(&engine, "ask 2 kid").await;
    shows(&engine, "said 2").await;
    sends(&engine, "/clear").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    sends(&engine, "ask 3 kid").await;
    shows(&engine, "said 3").await;
    has_both(&engine).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_both(&engine).await;
    engine.stop().await;
    has_both(&engine).await;
    engine.kill();
    std::fs::remove_dir_all(home.join(".claude/projects")).unwrap();
    let engine = Engine::start(home, &shim).await;
    has_both(&engine).await;
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_keeps_its_subagents_chats_through_a_clear() {
    subagents_through_a_clear(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_keeps_its_subagents_chats_through_a_clear() {
    subagents_through_a_clear(TERMINAL).await;
}

/// The agents of a workflow run work on beside their session's turns, and are
/// none of its own subagents.
async fn agents_of_a_workflow_run(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let in_run = async |engine: &Engine, all: &[(&str, &str, &[&str])]| {
        let wanted: Vec<_> = { all.iter() }
            .map(|(id, status, _)| json!([id, status]))
            .collect();
        let listed = async |e: &Engine| {
            let mut row = e.get(&format!("/sessions/{SESSION}")).await;
            let rows = row["workflow_agents"].take();
            let mut rows = rows.as_array().cloned().unwrap_or_default();
            rows.sort_by_key(|row| row["id"].as_str().map(str::to_owned));
            rows
        };
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let rows = listed(engine).await;
            let is: Vec<_> = { rows.iter() }
                .map(|row| json!([row["id"], row["status"]]))
                .collect();
            if is == wanted {
                for row in rows {
                    let id = row["id"].as_str().unwrap();
                    assert_eq!(row["workflowRun"], format!("wf_{}-run", &id[1..2]));
                    assert_eq!(row["workflowPhase"], "Look");
                    assert_eq!(row["description"], format!("look:{}", &id[2..]));
                    assert_eq!(row["completedAt"].is_null(), row["status"] == "running");
                }
                break;
            }
            assert!(Instant::now() < deadline, "{is:?} is not {wanted:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for (id, _, chat) in all {
            let has = async |e: &Engine| {
                let read = e.chat_of(&format!("{SESSION}/subagents/{id}")).await;
                read.iter()
                    .map(|(_, text)| text.as_str())
                    .eq(chat.iter().copied())
            };
            engine.until(&format!("the chat of {id}"), has).await;
        }
        let row = engine.get(&format!("/sessions/{SESSION}")).await;
        assert!(row["subagents"].is_null(), "{}", row["subagents"]);
    };
    const A: &[&str] = &["look a", "call_1 StructuredOutput"];
    const B: &[&str] = &["look b", "first b"];
    const MORE_OF_B: &[&str] = &["look b", "first b", "go on"];
    const ALL_OF_B: &[&str] = &["look b", "first b", "go on", "then b"];

    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "ask 1").await;
    shows(&engine, "said 1").await;
    engine.at_its_prompt().await;
    std::fs::write(home.join("hold"), "").unwrap();
    sends(&engine, "ask 2 flow").await;
    shows(&engine, "said 2").await;
    let at_work = [("f2a", "complete", A), ("f2b", "running", B)];
    in_run(&engine, &at_work).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    in_run(&engine, &at_work).await;

    // Its session ends under it.
    engine.stop().await;
    in_run(&engine, &[("f2a", "complete", A), ("f2b", "complete", B)]).await;
    engine.kill();

    // One that no engine ever saw.
    let transcript = transcript(home);
    let runs = transcript.with_extension("").join("subagents/workflows");
    std::fs::create_dir(runs.join("wf_4-run")).unwrap();
    for end in [".jsonl", ".meta.json"] {
        let from = runs.join("wf_2-run/agent-f2b").display().to_string() + end;
        let to = runs.join("wf_4-run/agent-f4b").display().to_string() + end;
        std::fs::copy(from, to).unwrap();
    }
    let engine = Engine::start(home, &shim).await;
    engine.chat().await;
    let cut = [
        ("f2a", "complete", A),
        ("f2b", "complete", B),
        ("f4b", "complete", B),
    ];
    in_run(&engine, &cut).await;

    // The run is resumed with its session, and goes on in its files.
    engine.launch(agent, home, true, "ask 3 reflow 2").await;
    shows(&engine, "said 3").await;
    in_run(
        &engine,
        &[
            ("f2a", "complete", A),
            ("f2b", "running", MORE_OF_B),
            ("f4b", "complete", B),
        ],
    )
    .await;
    std::fs::remove_file(home.join("hold")).unwrap();
    let done = [
        ("f2a", "complete", A),
        ("f2b", "complete", ALL_OF_B),
        ("f4b", "complete", B),
    ];
    in_run(&engine, &done).await;
    engine.stop().await;
    in_run(&engine, &done).await;
    engine.kill();

    // Claude deletes its files after a month.
    std::fs::remove_dir_all(home.join(".claude/projects")).unwrap();
    let engine = Engine::start(home, &shim).await;
    in_run(&engine, &done).await;
    assert!(in_the_files(home, "then b"));
    engine.session("/forget", json!({})).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    for id in ["f2a", "f2b", "f4b"] {
        let chat = engine.chat_of(&format!("{SESSION}/subagents/{id}")).await;
        assert!(chat.is_empty(), "{chat:?}");
    }
    assert!(!in_the_files(home, "then b"));
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_keeps_the_chats_of_a_workflow_runs_agents() {
    agents_of_a_workflow_run(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_keeps_the_chats_of_a_workflow_runs_agents() {
    agents_of_a_workflow_run(TERMINAL).await;
}

/// A fork has what its source had up to there, once, and is on its own then.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_fork_begins_with_the_part_of_its_source() {
    a_fork_begins_with_the_part_of_its_source(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_fork_begins_with_the_part_of_its_source() {
    a_fork_begins_with_the_part_of_its_source(CODEX).await;
}

async fn message_id(engine: &Engine, text: &str) -> Value {
    let rows = engine
        .get(&format!("/sessions/{SESSION}/conversation"))
        .await;
    let mut items = rows["items"].as_array().unwrap().iter().rev();
    items.find(|item| item["text"] == text).unwrap()["uuid"].clone()
}

async fn a_fork_begins_with_the_part_of_its_source(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    sends(&engine, "please 2").await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    let second = message_id(&engine, "please 2").await;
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
            false => turn_of(agent, 1),
        };
        let (ok, why) = engine
            .post(
                "/sessions/spawn-managed",
                json!({
                    "provider": agent.0, "transport": "stream", "bin": home.join("agent"), "cwd": home,
                    "session_id": id, "resume": SESSION, "fork": true,
                    "fork_before": before, "first_message": format!("please {turn}"),
                }),
            )
            .await;
        assert!(ok, "{why}");
        wanted.extend(turn_of(agent, turn));
        // The calls are told by their number in the chat.
        let (made, number) = (format!("call_{turn} "), if n == 0 { 3 } else { 2 });
        for (_, text) in &mut wanted {
            *text = text.replace(&made, &format!("call_{number} "));
        }
        engine
            .until("the fork answers", async |e| e.chat_of(id).await == wanted)
            .await;
        engine.search_agrees(id, &wanted).await;
    }
    assert_eq!(engine.chat().await, source);
    engine.stop().await;
    engine.session("/forget", json!({})).await;
    let fork = engine.chat_of("0a1b2c3d-0000-4000-8000-0000000000f1").await;
    assert_eq!(fork[..source.len()], source);
    for n in 1..=2 {
        let fork = format!("/sessions/0a1b2c3d-0000-4000-8000-0000000000f{n}");
        let stop = json!({ "signal": "SIGTERM" });
        assert!(engine.post(&format!("{fork}/signal"), stop).await.0);
        engine
            .until("the fork stops", async |e| {
                e.get(&fork).await["mode"] == "stopped"
            })
            .await;
    }
    engine.kill();
}

/// Claude writes a fork with the first message in it, so there is nothing to
/// resume before.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_fork_nothing_was_said_in_goes_on_after_a_stop() {
    const FORK: &str = "0a1b2c3d-0000-4000-8000-0000000000f1";
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(CLAUDE, home, false, "please 1").await;
    comes_to(&engine, &turn_of(CLAUDE, 1)).await;
    let body = |resume: &str, fork: bool, first: Option<&str>| {
        json!({
            "provider": "claude", "bin": home.join("agent"), "cwd": home, "session_id": FORK,
            "resume": resume, "fork": fork, "first_message": first,
        })
    };
    let fork = body(SESSION, true, None);
    let (ok, why) = engine.post("/sessions/spawn-managed", fork).await;
    assert!(ok, "{why}");
    assert_eq!(engine.chat_of(FORK).await, turn_of(CLAUDE, 1));
    // The source goes on without it.
    sends(&engine, "please 2").await;
    let mut said = turn_of(CLAUDE, 1);
    said.extend(turn_of(CLAUDE, 2));
    comes_to(&engine, &said).await;
    let end = json!({ "signal": "SIGTERM" });
    assert!(
        engine
            .post(&format!("/sessions/{FORK}/signal"), end)
            .await
            .0
    );
    let stopped = async |e: &Engine| {
        let row = e.get(&format!("/sessions/{FORK}")).await;
        row["mode"] == "stopped"
    };
    engine.until("the fork stops", stopped).await;
    engine.kill();

    let engine = Engine::start(home, &shim).await;
    let resumed = body(FORK, false, Some("please 3"));
    let (ok, why) = engine.post("/sessions/spawn-managed", resumed).await;
    assert!(ok, "{why}");
    let mut wanted = turn_of(CLAUDE, 1);
    wanted.extend(turn_of(CLAUDE, 3));
    for (_, text) in &mut wanted {
        *text = text.replace("call_3 ", "call_2 ");
    }
    let answers = async |e: &Engine| e.chat_of(FORK).await == wanted;
    engine.until("the fork answers", answers).await;
    let file = transcript(home).with_file_name(format!("{FORK}.jsonl"));
    let file = std::fs::read_to_string(file).unwrap();
    assert!(file.contains("please 1") && !file.contains("please 2"));
    engine.kill();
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
    // The engine waits for somebody to write, and may be gone before it is done.
    let wrote = tokio::task::spawn_blocking(move || std::fs::write(&journal, said));
    if let Err(err) = wrote.await.unwrap() {
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }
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

/// Claude and Codex keep what they said in files of their own.
async fn a_power_cut_with_a_file(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    tells(&engine, agent, "please 2").await;
    shows(&engine, "t2-a1 ").await;
    engine.kill();
    // Into the second half of the turn, at most.
    tokio::time::sleep(Duration::from_millis(700)).await;
    all_die(home);

    let engine = Engine::start(home, &shim).await;
    shows(&engine, "call_2 ").await;
    // Until it has read the transcript to its end.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let chat = engine.chat().await;
    said.extend(turn_of(agent, 2));
    let (all, _) = sorted_out(&said);
    let (heard, asked) = sorted_out(&chat);
    assert!(all.starts_with(&heard), "{heard}");
    assert!(heard.contains(&format!("t2-a{HALF}")), "{heard}");
    assert_eq!(asked, ["please 1", "please 2"]);
    engine.kill();

    let engine = Engine::start(home, &shim).await;
    reads(&engine, &chat).await;
    engine.launch(agent, home, true, "please 3").await;
    let mut said = chat;
    said.extend(turn_of(agent, 3));
    comes_to(&engine, &said).await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_claude_said_before_a_power_cut_is_in_the_chat() {
    a_power_cut_with_a_file(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_claude_terminal_said_before_a_power_cut_is_in_the_chat() {
    a_power_cut_with_a_file(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_codex_said_before_a_power_cut_is_in_the_chat() {
    a_power_cut_with_a_file(CODEX).await;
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

/// It gets its messages on its command line, which takes only so much.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_too_long_for_a_copilot_is_refused_and_the_next_has_the_role() {
    let Some((shim, home)) = agents() else {
        return;
    };
    let engine = Engine::start(home.path(), &shim).await;
    let long = "word ".repeat(260_000);
    let agent = ("copilot", Some("You look after the tests."));
    engine.launch(agent, home.path(), false, &long).await;
    shows(&engine, "too long for Copilot, and was not sent").await;
    engine.at_its_prompt().await;
    sends(&engine, "please 1").await;
    shows(&engine, "over 1").await;
    engine.at_its_prompt().await;
    let chat = engine.chat().await;
    assert_eq!(chat[2..], turn_of(agent, 1), "{:?}", brief(&chat));
    let prompt = std::fs::read_to_string(home.path().join("prompt")).unwrap();
    assert_eq!(prompt, "You look after the tests.\n\nplease 1");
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

/// What the user said is in the chat once each, and the agent was given it once
/// each. Killed in the very moment in which it passes one on, the engine cannot
/// know what came of that, and the next one says so. Returns how many prompts it
/// got: a terminal can take two messages as one.
async fn has_them_all(engine: &Engine, home: &Path, count: usize) -> usize {
    let doubts = |chat: &[(String, String)]| {
        let is_one =
            |item: &&(String, String)| item.1.contains("may not have got the last message");
        chat.iter().filter(is_one).count()
    };
    let all: String = (1..=count).map(|n| format!("please {n}")).collect();
    let prompts = |chat: &[(String, String)]| sorted_out(chat).1.len() - doubts(chat);
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let chat = engine.chat().await;
        let last = format!("t{}-b{HALF}", prompts(&chat));
        let is_last = chat.iter().any(|item| item.1.contains(&last));
        if is_last && sorted_out(&chat).1.concat() == all {
            break;
        }
        assert!(Instant::now() < deadline, "no {last}: {:?}", brief(&chat));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let chat = engine.chat().await;
    assert_eq!(sorted_out(&chat).1.concat(), all);
    let told = chat.iter().filter(|item| item.1.contains("the last "));
    assert_eq!(told.count(), doubts(&chat), "{:?}", brief(&chat));
    let got = prompts(&chat);
    assert_eq!(turns_run(home), got as u64);
    if doubts(&chat) > 0 {
        eprintln!("{} in doubt", doubts(&chat));
    }
    got
}

/// The engine is killed right after it took a message: the next one sees to
/// it that the agent gets it, once.
async fn messages_before_a_kill(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    // While the agent starts.
    starts(home, "2");
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let has_a_shim = || {
        let states = std::fs::read_dir(home.join("data/agent-shims"));
        let mut states = states.into_iter().flatten().flatten();
        states.any(|state| state.path().join("shim.json").exists())
    };
    engine
        .until("an agent is started", async |_| has_a_shim())
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    sends(&engine, "please 2").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_them_all(&engine, home, 2).await;
    engine.at_its_prompt().await;

    // At its prompt.
    sends(&engine, "please 3").await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_them_all(&engine, home, 3).await;
    engine.at_its_prompt().await;
    sends(&engine, "please 4").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    has_them_all(&engine, home, 4).await;
    engine.at_its_prompt().await;
    sends(&engine, "please 5").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    let got = has_them_all(&engine, home, 5).await;
    engine.at_its_prompt().await;

    // During a turn, which ends while there is no engine.
    std::fs::write(home.join("hold"), "").unwrap();
    sends(&engine, "please 6").await;
    shows(&engine, &format!("t{}-a{HALF}", got + 1)).await;
    sends(&engine, "please 7").await;
    engine.kill();
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let engine = Engine::start(home, &shim).await;
    has_them_all(&engine, home, 7).await;
    engine.at_its_prompt().await;
    engine.stop().await;
    assert!(!in_the_files(home, "did not get"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_gets_what_was_sent_before_a_kill_once() {
    messages_before_a_kill(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_gets_what_was_sent_before_a_kill_once() {
    messages_before_a_kill(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_gets_what_was_sent_before_a_kill_once() {
    messages_before_a_kill(CODEX).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_with_a_terminal_gets_what_was_sent_before_a_kill_once() {
    messages_before_a_kill(CODEX_TERMINAL).await;
}

/// No hook tells of an interrupt.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_that_was_interrupted_takes_the_next_message() {
    let long = format!("{LINES}nothing");
    for (how, last) in [
        ("text", "so far"),
        ("call", "call_1 Bash"),
        ("nothing", "wait for nothing"),
        (&long, "nothing"),
    ] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let engine = Engine::start(home, &shim).await;
        let first = format!("wait for {how}");
        engine.launch(TERMINAL, home, false, &first).await;
        shows(&engine, last).await;
        // It is at work for as long as nobody stops it.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(engine.mode().await, "responding", "{how}");
        let interrupt = json!({ "signal": "SIGINT" });
        engine.session("/signal", interrupt).await;
        engine.at_its_prompt().await;
        let row = engine.get(&format!("/sessions/{SESSION}")).await;
        assert_eq!(row["last_turn"]["outcome"], "stopped", "{how}: {row}");
        // It may not read at once what is typed.
        std::fs::write(home.join("hangs"), "").unwrap();
        sends(&engine, "ask 2").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        std::fs::remove_file(home.join("hangs")).unwrap();
        shows(&engine, "said 2 after").await;
        engine.at_its_prompt().await;
        let mut asked = asked(&engine).await;
        asked.retain(|text| !text.starts_with("[Request interrupted"));
        assert_eq!(asked, [&first, "ask 2"]);
        engine.kill();
    }
}

/// What was done right behind messages that waited for a turn to end.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Nothing,
    Kill,
    End,
    ClaudeDies,
}

/// Claude takes them as one prompt. Each is in the chat once: in that, or where
/// Claude wrote none down, by itself and with a notice.
async fn messages_taken_as_one(then: Then) {
    let short = |n: usize| format!("please {n}");
    let long = |n: usize| format!("please {n}: {LINES}that is {n}");
    let mixed = |n: usize| if n == 3 { long(n) } else { short(n) };
    // As it stood in a chat, from where somebody took it.
    let tagged = |n: usize| {
        let tag = format!("please {n}: <pasted_content>x</pasted_content>");
        if n == 3 {
            long(n) + &tag
        } else {
            tag
        }
    };
    let texts: [&dyn Fn(usize) -> String; 4] = [&short, &long, &mixed, &tagged];
    for (count, text) in [(2, texts[0]), (3, texts[1]), (3, texts[2]), (2, texts[3])] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let hold = home.join("hold");
        std::fs::write(&hold, "").unwrap();
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(TERMINAL, home, false, "please 1").await;
        shows(&engine, "t1-a1 ").await;
        let sent: Vec<String> = (2..2 + count).map(text).collect();
        for text in &sent {
            sends(&engine, text).await;
        }
        if then == Then::ClaudeDies {
            std::fs::write(home.join("dies"), "").unwrap();
        }
        std::fs::remove_file(&hold).unwrap();
        if then == Then::ClaudeDies {
            shows(&engine, "Claude may not have got").await;
        } else {
            engine
                .until("Claude has them", async |_| turns_run(home) == 2)
                .await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        match then {
            Then::Kill => {
                engine.kill();
                engine = Engine::start(home, &shim).await;
            }
            Then::End => engine.stop().await,
            Then::Nothing | Then::ClaudeDies => {}
        }
        if let Then::Nothing | Then::Kill = then {
            shows(&engine, &format!("t2-b{HALF}")).await;
        }
        // Longer than it takes to doubt.
        tokio::time::sleep(Duration::from_secs(7)).await;
        let chat = engine.chat().await;
        let asked = sorted_out(&chat).1;
        let told = chat.iter().filter(|item| item.1.contains("have got"));
        let (told, dies) = (told.count(), then == Then::ClaudeDies);
        let prompts = if dies { 1 + count } else { 2 };
        assert_eq!(
            (asked.len(), told),
            (prompts, usize::from(dies)),
            "{asked:?}"
        );
        for text in &sent {
            let said = asked.concat().replace("<\\", "<");
            let times = said.matches(text.as_str()).count();
            assert_eq!(times, 1, "{then:?}: {text:?} in {asked:?}");
        }
        engine.kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_a_claude_terminal_takes_as_one_are_in_the_chat_once() {
    messages_taken_as_one(Then::Nothing).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_a_claude_terminal_took_as_one_are_there_once_after_a_kill() {
    messages_taken_as_one(Then::Kill).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_a_claude_terminal_took_as_one_are_there_once_when_it_is_ended() {
    messages_taken_as_one(Then::End).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_a_claude_terminal_died_with_are_each_told() {
    messages_taken_as_one(Then::ClaudeDies).await;
}

/// What stood in its composer goes out with the message: a person's draft, or a
/// prompt from before the engine that runs, which Claude put back. Killed right
/// after that, the next engine knows the message in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_went_out_behind_something_else_is_in_the_chat_once() {
    for is_draft in [true, false] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(TERMINAL, home, false, "ask 1").await;
        shows(&engine, "said 1 after").await;
        engine.at_its_prompt().await;
        let before = if is_draft {
            let input = json!({ "text": "my draft, ", "newline": false });
            engine.session("/input", input).await;
            "my draft, "
        } else {
            sends(&engine, "wait for nothing").await;
            shows(&engine, "wait for nothing").await;
            engine.kill();
            engine = Engine::start(home, &shim).await;
            engine
                .session("/signal", json!({ "signal": "SIGINT" }))
                .await;
            engine.at_its_prompt().await;
            "wait for nothing"
        };
        sends(&engine, "please 2").await;
        let glued = format!("{before}please 2");
        shows(&engine, &glued).await;
        engine.kill();
        let engine = Engine::start(home, &shim).await;
        if !is_draft {
            engine
                .session("/signal", json!({ "signal": "SIGINT" }))
                .await;
        }
        engine.at_its_prompt().await;
        tokio::time::sleep(Duration::from_secs(7)).await;
        let chat = engine.chat().await;
        let count = |text: &str| chat.iter().filter(|item| item.1.contains(text)).count();
        assert_eq!(count("please 2"), 1, "{:?}", brief(&chat));
        assert_eq!(count("have got"), 0, "{:?}", brief(&chat));
        engine.kill();
    }
}

/// The same with two, which Claude takes as one prompt with the draft or each by
/// itself, and the engine killed at any time from then on.
#[tokio::test(flavor = "multi_thread")]
async fn two_messages_behind_a_draft_are_in_the_chat_once_whenever_the_engine_is_killed() {
    for apart in [true, false] {
        // While Claude works on it, right behind that, and long after it.
        for (at_work, rests) in [(true, 0), (false, 0), (false, 12)] {
            let Some((shim, tmp)) = agents() else { return };
            let home = tmp.path();
            if apart {
                std::fs::write(home.join("apart"), "").unwrap();
            }
            let hold = home.join("hold");
            std::fs::write(&hold, "").unwrap();
            let engine = Engine::start(home, &shim).await;
            engine.launch(TERMINAL, home, false, "please 1").await;
            shows(&engine, "t1-a1 ").await;
            let input = json!({ "text": "my draft, ", "newline": false });
            engine.session("/input", input).await;
            sends(&engine, "please 2").await;
            sends(&engine, "please 3").await;
            std::fs::remove_file(&hold).unwrap();
            let last = if apart { 3 } else { 2 };
            engine
                .until("Claude has them", async |_| turns_run(home) == last)
                .await;
            if at_work {
                tokio::time::sleep(Duration::from_millis(50)).await;
            } else {
                shows(&engine, &format!("t{last}-b{HALF}")).await;
                engine.at_its_prompt().await;
            }
            tokio::time::sleep(Duration::from_secs(rests)).await;
            engine.kill();
            let engine = Engine::start(home, &shim).await;
            shows(&engine, &format!("t{last}-b{HALF}")).await;
            tokio::time::sleep(Duration::from_secs(7)).await;
            let chat = engine.chat().await;
            let count = |text: &str| chat.iter().filter(|item| item.1.contains(text)).count();
            let counts = ["please 2", "please 3", "have got"].map(count);
            assert_eq!(counts, [1, 1, 0], "{apart} {rests}: {:?}", brief(&chat));
            engine.kill();
        }
    }
}

/// Claude begins with the first before it reads the second, and is killed then.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_equal_messages_the_one_that_claude_did_not_come_to_is_told() {
    for waits in [0, 1_500] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let hold = home.join("hold");
        std::fs::write(&hold, "").unwrap();
        std::fs::write(home.join("apart"), "").unwrap();
        let engine = Engine::start(home, &shim).await;
        engine.launch(TERMINAL, home, false, "please 1").await;
        shows(&engine, "t1-a1 ").await;
        sends(&engine, "go on").await;
        sends(&engine, "go on").await;
        std::fs::remove_file(&hold).unwrap();
        shows(&engine, &format!("t1-b{HALF}")).await;
        std::fs::write(&hold, "").unwrap();
        shows(&engine, "t2-a1 ").await;
        tokio::time::sleep(Duration::from_millis(waits)).await;
        engine.stop().await;
        shows(&engine, "may not have got the last message").await;
        assert_eq!(asked(&engine).await, ["please 1", "go on", "go on"]);
        engine.kill();
    }
}

/// A text that Claude changes is known for the message by its turn, unless a
/// person typed there too: that is told as in doubt.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_a_claude_terminal_changed_is_in_the_chat_once() {
    let changed = "ASKED 2: A B";
    let sent = ["please 1", changed];
    for (then, types) in [(Then::Kill, false), (Then::End, false), (Then::Kill, true)] {
        let Some((shim, tmp)) = agents() else { return };
        let home = tmp.path();
        let mut engine = Engine::start(home, &shim).await;
        engine.launch(TERMINAL, home, false, "please 1").await;
        shows(&engine, &format!("t1-b{HALF}")).await;
        engine.at_its_prompt().await;
        std::fs::write(home.join("changes"), "").unwrap();
        if types {
            let input = json!({ "text": "x", "newline": false });
            engine.session("/input", input).await;
        }
        sends(&engine, "please 2: a b").await;
        engine
            .until("Claude has it", async |_| turns_run(home) == 2)
            .await;
        // The hook is heard before the turn, and its row is written behind it.
        if then == Then::Kill {
            engine.kill();
            engine = Engine::start(home, &shim).await;
            shows(&engine, &format!("t2-b{HALF}")).await;
        } else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            engine.stop().await;
        }
        tokio::time::sleep(Duration::from_secs(7)).await;
        let chat = engine.chat().await;
        let told = chat.iter().filter(|item| item.1.contains("have got"));
        let (asked, told) = (sorted_out(&chat).1, told.count());
        if types {
            let all = ["please 1", "XASKED 2: A B", "please 2: a b"];
            assert_eq!((asked, told), (all.map(String::from).to_vec(), 1));
        } else {
            assert_eq!(
                (asked, told),
                (sent.map(String::from).to_vec(), 0),
                "{then:?}"
            );
        }
        engine.kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_claude_took_as_one_and_put_back_are_not_sent_again() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    sends(&engine, "wait for it").await;
    sends(&engine, ", nothing").await;
    std::fs::remove_file(home.join("hold")).unwrap();
    shows(&engine, "wait for it, nothing").await;
    engine
        .session("/signal", json!({ "signal": "SIGINT" }))
        .await;
    engine.at_its_prompt().await;
    sends(&engine, "ask 2").await;
    shows(&engine, "said 2 after").await;
    let all = ["please 1", "wait for it, nothing", "ask 2"];
    assert_eq!(asked(&engine).await, all);
    engine.kill();
}

/// Claude marks it as a paste, in its hook and its transcript, where the next
/// engine finds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_message_is_in_a_claude_terminals_chat_once_and_as_it_was_sent() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    let long = |n: u32| format!("please {n}: {LINES}that is all");
    engine.launch(TERMINAL, home, false, &long(1)).await;
    shows(&engine, &format!("t1-b{HALF}")).await;
    engine.at_its_prompt().await;
    assert_eq!(asked(&engine).await, [long(1)]);
    sends(&engine, &long(2)).await;
    engine
        .until("Claude has it", async |_| turns_run(home) == 2)
        .await;
    engine.kill();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, &format!("t2-b{HALF}")).await;
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let chat = engine.chat().await;
    assert_eq!(sorted_out(&chat).1, [long(1), long(2)]);
    let told = chat.iter().any(|item| item.1.contains("the last message"));
    assert!(!told, "{:?}", brief(&chat));
    engine.kill();
}

/// Its subagents are at work when its answer is over, and say so to the engine
/// that did not hear the end of that.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_is_at_work_for_as_long_as_its_subagents_are() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    for file in ["hold", "subagents"] {
        std::fs::write(home.join(file), "").unwrap();
    }
    let row = async |e: &Engine| e.get(&format!("/sessions/{SESSION}")).await;
    let hands_on = async |e: &Engine| row(e).await["background_tasks"] == 2;
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "hand it on").await;
    engine.until("its subagents are at work", hands_on).await;
    engine.kill();
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "handed on").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(engine.mode().await, "responding");
    assert!(hands_on(&engine).await, "{}", row(&engine).await);
    std::fs::remove_file(home.join("subagents")).unwrap();
    engine.at_its_prompt().await;
    let row = row(&engine).await;
    assert_eq!(row["background_tasks"], 0);
    assert_eq!(row["last_turn"]["reply"], "handed on", "{row}");
    engine.kill();
}

/// Claude puts the prompt back into its composer; a person writes on there.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_person_typed_into_a_claude_terminal_after_an_interrupt_is_not_lost() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine
        .launch(TERMINAL, home, false, "wait for nothing")
        .await;
    shows(&engine, "wait for nothing").await;
    for typed in ["\x03", ", or this: "] {
        let input = json!({ "text": typed, "newline": false });
        engine.session("/input", input).await;
        engine.at_its_prompt().await;
    }
    sends(&engine, "ask 2").await;
    shows(&engine, "wait for nothing, or this: ask 2").await;
    engine.kill();
}

/// Nor is there a row in the transcript of a `/compact` that is.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_whose_compact_was_interrupted_takes_the_next_message() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    shows(&engine, "said 1 after").await;
    engine.at_its_prompt().await;
    sends(&engine, "/compact until interrupted").await;
    let row = async |e: &Engine| e.get(&format!("/sessions/{SESSION}")).await;
    let compacts = async |e: &Engine| row(e).await["compacting"] == true;
    engine.until("it compacts", compacts).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(compacts(&engine).await);
    engine
        .session("/signal", json!({ "signal": "SIGINT" }))
        .await;
    engine.at_its_prompt().await;
    let row = row(&engine).await;
    assert_eq!(row["last_turn"]["outcome"], "stopped", "{row}");
    assert_eq!(row["compacting"], false);
    sends(&engine, "ask 2").await;
    shows(&engine, "said 2 after").await;
    engine.kill();
}

/// What they typed is only the command, which Claude puts back too.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_after_a_compact_that_a_person_cancelled_is_not_its_instructions() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    shows(&engine, "said 1 after").await;
    engine.at_its_prompt().await;
    std::fs::write(home.join("hold"), "").unwrap();
    for typed in ["/comp", "act", "\r"] {
        let input = json!({ "text": typed, "newline": false });
        engine.session("/input", input).await;
    }
    let compacts =
        async |e: &Engine| e.get(&format!("/sessions/{SESSION}")).await["compacting"] == true;
    engine.until("it compacts", compacts).await;
    engine
        .session("/input", json!({ "text": "\u{3}", "newline": false }))
        .await;
    engine.at_its_prompt().await;
    sends(&engine, "ask 2").await;
    shows(&engine, "said 2 after").await;
    engine.kill();
}

/// Nor of a compaction that fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_whose_compact_failed_takes_the_next_message() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let row = async |e: &Engine| e.get(&format!("/sessions/{SESSION}")).await;
    let compacts = async |e: &Engine| {
        let row = row(e).await;
        row["compacting"] == true && row["mode"] == "responding"
    };
    let mut engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "ask 1").await;
    shows(&engine, "said 1 after").await;
    // Also by an engine that learned of it from the one before.
    for (next, is_killed) in [("ask 2", false), ("ask 3", true)] {
        engine.at_its_prompt().await;
        std::fs::write(home.join("hold"), "").unwrap();
        sends(&engine, "/compact API Error: 400").await;
        engine.until("it compacts", compacts).await;
        if is_killed {
            tokio::time::sleep(Duration::from_millis(300)).await;
            engine.kill();
            engine = Engine::start(home, &shim).await;
        }
        // It is at work for as long as it takes.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(compacts(&engine).await, "{}", row(&engine).await);
        std::fs::remove_file(home.join("hold")).unwrap();
        engine.at_its_prompt().await;
        let row = row(&engine).await;
        assert_eq!(row["last_turn"]["outcome"], "failed", "{row}");
        assert_eq!(row["compacting"], false);
        sends(&engine, next).await;
        shows(&engine, &next.replace("ask", "said")).await;
    }
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_terminal_whose_turn_ended_without_an_engine_takes_the_next_message() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "call_1 bash").await;
    engine.kill();
    std::fs::remove_file(home.join("hold")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // Also by an engine that had learned of it from the one before.
    for asks in [None, Some("ask 2")] {
        let engine = Engine::start(home, &shim).await;
        let end = engine.end_of_its_turn().await;
        assert!(
            end["reply"].as_str().unwrap().starts_with("t1-b1 "),
            "{end}"
        );
        engine.at_its_prompt().await;
        if let Some(asks) = asks {
            sends(&engine, asks).await;
            shows(&engine, "said 2 after").await;
        }
        engine.kill();
    }
}

/// The user stops an agent that is still starting, and says more to the next
/// one.
async fn stopped_while_it_starts(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    has_them_all(&engine, home, 1).await;
    engine.at_its_prompt().await;
    engine.stop().await;
    starts(home, "30");
    engine.launch(agent, home, true, "please 2").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.stop().await;
    shows(&engine, "the last message").await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(turns_run(home), 1);
    starts(home, "0");
    engine.launch(agent, home, true, "please 3").await;
    shows(&engine, &format!("t2-b{HALF}")).await;
    engine.at_its_prompt().await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2", "please 3"]);
    let chat = engine.chat().await;
    let told = chat.iter().filter(|item| item.1.contains("the last "));
    assert_eq!(told.count(), 1, "{:?}", brief(&chat));
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_claude_that_starts_is_sent_is_told_when_it_is_stopped() {
    stopped_while_it_starts(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_claude_terminal_that_starts_is_sent_is_told_when_it_is_stopped() {
    stopped_while_it_starts(TERMINAL).await;
}

/// Everything stops while a message waits behind a turn: the next engine says
/// so once, and nothing is left of it when the session is deleted.
async fn waiting_at_a_power_cut(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    shows(&engine, &format!("t1-a{HALF}")).await;
    sends(&engine, "please 2").await;
    engine.kill();
    all_die(home);
    std::fs::remove_file(home.join("hold")).unwrap();
    for _ in 0..2 {
        let engine = Engine::start(home, &shim).await;
        shows(&engine, "the last message").await;
        assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
        let chat = engine.chat().await;
        let told = chat.iter().filter(|item| item.1.contains("the last "));
        assert_eq!(told.count(), 1, "{:?}", brief(&chat));
        engine.kill();
    }
    assert_eq!(turns_run(home), 1);

    // As the next engine finds it, if this one is not there to tell.
    let engine = Engine::start(home, &shim).await;
    let row = "INSERT INTO unsent (session_id, id, sent_at, text, step) VALUES (?1, 'u', 1, 'please 3', 0)";
    let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    db.execute(row, [SESSION]).unwrap();
    engine.session("/forget", json!({})).await;
    let left = "SELECT count(*) FROM unsent";
    let left: i64 = db.query_row(left, [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_claude_at_a_power_cut_is_told() {
    waiting_at_a_power_cut(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_claude_terminal_at_a_power_cut_is_told() {
    waiting_at_a_power_cut(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_codex_at_a_power_cut_is_told() {
    waiting_at_a_power_cut(CODEX).await;
}

/// An engine that knew nothing of what waits ran the terminal meanwhile, and
/// the user may have said it again there.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_earlier_engine_had_for_a_claude_terminal_is_shown_and_never_sent() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, &format!("t1-a{HALF}")).await;
    sends(&engine, "please 2").await;
    engine.kill();
    let db = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    db.execute("UPDATE unsent SET stint = 'another'", [])
        .unwrap();
    std::fs::remove_file(home.join("hold")).unwrap();
    let engine = Engine::start(home, &shim).await;
    shows(&engine, "Claude did not get the last message").await;
    assert_eq!(asked(&engine).await, ["please 1", "please 2"]);
    assert_eq!(turns_run(home), 1);
    engine.stop().await;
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

/// It is gone before all it wrote is read.
#[tokio::test(flavor = "multi_thread")]
async fn a_pi_that_exits_behind_a_long_answer_leaves_all_of_it() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("leaves"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    let agent = ("pi", Some("Be brief."));
    engine.launch(agent, home, false, "please 1").await;
    engine
        .until("it stops", async |e| e.mode().await == "stopped")
        .await;
    let said: String = (0..20_000).map(|n| format!("{n} ")).collect();
    let chat = engine.chat().await;
    assert_eq!(chat.len(), 2, "{:?}", brief(&chat));
    let end = &chat[1].1[chat[1].1.len().saturating_sub(40)..];
    assert!(chat[1].1 == said, "ends with {end:?}");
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
    if agent == CLAUDE {
        // It is known to have them both from what it says.
        engine
            .until("they are queued", async |e| {
                let row = e.get(&format!("/sessions/{SESSION}")).await;
                let receipts = row["message_receipts"].as_array();
                let queued = |receipts: &Vec<Value>| {
                    let states = receipts.iter().filter(|r| r["state"] == "queued");
                    states.count() == 2
                };
                receipts.is_some_and(queued)
            })
            .await;
    }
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
async fn what_waits_for_a_stopped_claude_is_told() {
    waiting_at_a_stop(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_claude_terminal_is_told() {
    waiting_at_a_stop(TERMINAL).await;
}

/// Two messages are typed together. Claude begins with the first before it reads
/// the other, and it ends in that turn.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_claude_terminal_did_not_come_to_is_told() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let hold = home.join("hold");
    std::fs::write(&hold, "").unwrap();
    std::fs::write(home.join("apart"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    let second = format!("please 2: {LINES}");
    sends(&engine, second.trim_end()).await;
    sends(&engine, "please 3").await;
    std::fs::remove_file(&hold).unwrap();
    shows(&engine, "t1-b1 ").await;
    std::fs::write(&hold, "").unwrap();
    shows(&engine, "t2-a1 ").await;
    engine.stop().await;
    shows(&engine, "Claude may not have got the last message").await;
    let all = ["please 1", second.trim_end(), "please 3"];
    assert_eq!(asked(&engine).await, all);
    assert_eq!(turns_run(home), 2);
    engine.kill();
}

/// More messages wait than are kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_gave_its_place_to_a_later_one_is_told() {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    std::fs::write(home.join("hold"), "").unwrap();
    let engine = Engine::start(home, &shim).await;
    engine.launch(TERMINAL, home, false, "please 1").await;
    shows(&engine, "t1-a1 ").await;
    for n in 0..33 {
        sends(&engine, &format!("more {n}")).await;
    }
    shows(&engine, "Claude did not get the last message").await;
    assert_eq!(asked(&engine).await, ["please 1", "more 0"]);
    engine.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_stopped_codex_is_told() {
    waiting_at_a_stop(CODEX).await;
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
    shows(engine, &format!("t3-b{HALF}")).await;
    engine.at_its_prompt().await;
    let chat = engine.chat().await;
    let shown_early = engine.chat_of(SESSION).await;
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

/// The conversation is from a version that saved no chats, and its file, in
/// `folder`, takes a while to read.
async fn an_unsaved_chat_goes_on(agent: Agent, folder: &str) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let mut said = turn_of(agent, 1);
    comes_to(&engine, &said).await;
    tells(&engine, agent, "please 2").await;
    said.extend(turn_of(agent, 2));
    comes_to(&engine, &said).await;
    engine.stop().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.kill();
    without_chats(home);
    let mut files = Vec::new();
    files_under(&home.join(folder), &mut files);
    assert_eq!(files.len(), 1, "{files:?}");
    let conversation = std::fs::read_to_string(&files[0]).unwrap();
    let (header, rest) = conversation.split_once('\n').unwrap();
    let nothing = "{\"type\":\"label\"}\n".repeat(50_000);
    std::fs::write(&files[0], format!("{header}\n{nothing}{rest}")).unwrap();
    let engine = Engine::start(home, &shim).await;
    goes_on_behind_them(&engine, agent, home).await;
    engine.stop().await;
}

fn files_under(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        match entry.path() {
            path if path.is_dir() => files_under(&path, into),
            path => into.push(path),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_resumed_pi_terminal_comes_after_its_file() {
    an_unsaved_chat_goes_on(("pi", None), ".pi/agent/sessions").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_resumed_claude_comes_after_its_file() {
    an_unsaved_chat_goes_on(CLAUDE, ".claude/projects").await;
    an_unsaved_chat_goes_on(TERMINAL, ".claude/projects").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_a_resumed_codex_comes_after_its_file() {
    an_unsaved_chat_goes_on(CODEX, ".codex/sessions").await;
}

/// Stopped in the middle of turn 2, and resumed as `next` at once.
async fn stopped_and_resumed(agent: Agent, next: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let home = tmp.path();
    let engine = Engine::start(home, &shim).await;
    engine.launch(agent, home, false, "please 1").await;
    comes_to(&engine, &turn_of(agent, 1)).await;
    tells(&engine, agent, "please 2").await;
    shows(&engine, "call_2 ").await;
    engine.stop().await;
    engine.launch(next, home, true, "please 3").await;
    shows(&engine, "please 3").await;
    engine
        .until("it answers", async |e| {
            let chat = e.chat().await;
            let at = chat.iter().position(|item| item.1 == "please 3");
            let last = format!("-b{HALF}");
            chat[at.unwrap()..]
                .iter()
                .any(|item| item.1.contains(&last))
        })
        .await;
    engine.at_its_prompt().await;
    tokio::time::sleep(Duration::from_millis(700)).await;

    let chat = engine.chat().await;
    let at = chat.iter().position(|item| item.1 == "please 3").unwrap();
    let begins = turn_of(agent, 1).len();
    assert_eq!(chat[..begins], turn_of(agent, 1));
    let second = &chat[begins..at];
    assert_eq!(second[..3], turn_of(agent, 2)[..3], "{:#?}", brief(&chat));
    let said = |kind: &str| second.iter().filter(|item| item.0 == kind).count();
    assert_eq!((said("user_message"), said("tool_use")), (1, 1));
    assert!(said("assistant_text") <= 2, "{:#?}", brief(&chat));
    let kinds: Vec<&str> = chat[at..].iter().map(|item| item.0.as_str()).collect();
    let turn = turn_of(next, 3);
    let whole: Vec<&str> = turn.iter().map(|item| item.0.as_str()).collect();
    assert_eq!(kinds, whole, "{:#?}", brief(&chat));
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_resumed_right_after_its_stop_has_everything_once() {
    stopped_and_resumed(CLAUDE, CLAUDE).await;
    stopped_and_resumed(TERMINAL, TERMINAL).await;
    stopped_and_resumed(TERMINAL, CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_resumed_right_after_its_stop_has_everything_once() {
    stopped_and_resumed(CODEX, CODEX).await;
    stopped_and_resumed(CODEX_ALONE, CODEX).await;
    stopped_and_resumed(CODEX_ALONE, CODEX_ALONE).await;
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
