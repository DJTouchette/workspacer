//! The app is closed and opened again at once: the agents it told to stop
//! are still on their way out when the next engine starts. That engine must
//! not take them for agents left running (the session would come back to
//! life, then end by itself, and read Ended instead of Paused), and a
//! message that continues such a session waits for the last of them.
//!
//! Needs the shim and its `test_agent` example built, like
//! `agent_shim_portable`. On its own: it owns the process's one daemon and
//! its environment.

use std::path::{Path, PathBuf};
use std::time::Duration;

use claudemon::daemon::{
    embedded::{EmbeddedDaemon, Options},
    ServeConfig,
};
use serde_json::{json, Value};

fn built(name: &str) -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    ["debug", "release"]
        .iter()
        .map(|profile| target.join(profile).join(&file))
        .find(|path| path.is_file())
}

struct Engine {
    daemon: EmbeddedDaemon,
    base: String,
}

impl Engine {
    async fn start(db_path: &Path) -> Engine {
        let mut daemon = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: db_path.to_path_buf(),
            },
            Options {
                usage_poll_on_boot: Some(false),
            },
        )
        .unwrap();
        let ready = daemon.ready().await.unwrap();
        let base = format!("http://{}", ready.api_addr);
        Engine { daemon, base }
    }

    async fn mode(&self, session: &str) -> String {
        let row: Value = reqwest::get(format!("{}/sessions/{session}", self.base))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        row["mode"].as_str().unwrap_or_default().to_owned()
    }

    async fn spawn(&self, body: &Value) {
        let reply = reqwest::Client::new()
            .post(format!("{}/sessions/spawn-managed", self.base))
            .json(body)
            .send()
            .await
            .unwrap();
        assert!(
            reply.status().is_success(),
            "{}",
            reply.text().await.unwrap()
        );
    }

    /// `started` agents have run for the session (`starts` counts them), one
    /// under a shim now, and the row is at its prompt.
    async fn at_its_prompt(&self, session: &str, starts: &Path, started: u64) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while std::fs::metadata(starts).map_or(0, |file| file.len()) < started
                || !claudemon::agent_shim::is_shimmed(session)
                || self.mode(session).await != "input"
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the agent reaches its prompt");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_still_stopping_is_not_taken_back_by_the_next_engine() {
    let bin = std::env::var_os("WKS_SHIM_TEST_BIN")
        .map(PathBuf::from)
        .or_else(|| built("wks-shim"));
    let (Some(shim), Some(agent)) = (bin, built("examples/test_agent")) else {
        eprintln!("skipping: build crates/workspacer-shim with --bins --examples first");
        return;
    };
    std::env::set_var(claudemon::agent_shim::BIN_ENV, shim);
    std::env::remove_var(claudemon::agent_shim::MODE_ENV);
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("state.db");
    let [alive, starts] = ["alive", "starts"].map(|name| tmp.path().join(name));
    let session = "0a1b2c3d-0000-4000-8000-000000000001";
    let mut launch = json!({
        "provider": "claude",
        "transport": "stream",
        "cwd": tmp.path(),
        "bin": agent,
        "session_id": session,
        "env": { "TEST_AGENT_CLAUDE": tmp.path() },
    });

    let first = Engine::start(&db_path).await;
    first.spawn(&launch).await;
    first.at_its_prompt(session, &starts, 1).await;
    first.daemon.shutdown().await.unwrap();
    assert!(alive.exists(), "still on its way out");

    let second = Engine::start(&db_path).await;
    assert_eq!(
        second.mode(session).await,
        "stopped",
        "it closed with the app"
    );

    // Sent to at once, it continues only once the last agent is gone.
    launch["resume"] = json!(session);
    second.spawn(&launch).await;
    second.at_its_prompt(session, &starts, 2).await;
    assert!(
        !tmp.path().join("overlapped").exists(),
        "two agents at work on one conversation"
    );
    second.daemon.shutdown().await.unwrap();
}
