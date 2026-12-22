//! A terminal Claude launched with a first message has it typed once it is
//! at its prompt. Its `SessionStart` hook says when that is, and the CLI runs
//! only command hooks for that event, whatever its version.
//!
//! Unix: the CLI runs hook commands in `sh` there (on Windows in the Git Bash
//! it finds itself, which a runner need not have). Needs the shim crate's
//! `test_agent` example built, as `agent_shim_portable` does.
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

use claudemon::daemon::{
    embedded::{EmbeddedDaemon, Options},
    ServeConfig,
};
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_agents_first_message_is_typed_once_it_has_started() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    let built = ["debug", "release"].map(|p| target.join(p).join("examples/test_agent"));
    let Some(agent) = built.iter().find(|path| path.is_file()) else {
        eprintln!("skipping: build crates/workspacer-shim with --bins --examples first");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // The engine knows a Claude launch by its name.
    let claude = dir.join("claude");
    std::os::unix::fs::symlink(agent, &claude).unwrap();
    let mut daemon = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: dir.join("state.db"),
        },
        Options {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    let base = format!("http://{}", daemon.ready().await.unwrap().api_addr);
    let session = "0a1b2c3d-0000-4000-8000-00000000000c";
    let reply = reqwest::Client::new()
        .post(format!("{base}/sessions/spawn"))
        .json(&json!({
            "argv": [claude, "--session-id", session],
            "cwd": dir,
            "session_id": session,
            "first_message": "look at the build",
            "env": {
                "TEST_AGENT_CLAUDE": dir,
                "TEST_AGENT_SESSION": session,
                "CLAUDE_CONFIG_DIR": dir.join("config"),
            },
        }))
        .send()
        .await
        .unwrap();
    assert!(
        reply.status().is_success(),
        "{}",
        reply.text().await.unwrap()
    );
    let heard = dir.join("heard");
    let typed = async {
        while !std::fs::read_to_string(&heard).is_ok_and(|text| text.contains("look at the build"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let typed = tokio::time::timeout(Duration::from_secs(20), typed).await;
    let row = reqwest::get(format!("{base}/sessions/{session}")).await;
    let row: Value = row.unwrap().json().await.unwrap();
    assert!(typed.is_ok(), "never typed: {row}");
    assert_ne!(row["mode"], "unknown", "{row}");
    daemon.shutdown().await.unwrap();
}
