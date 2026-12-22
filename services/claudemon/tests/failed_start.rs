//! A new Claude session whose CLI exits before it wrote anything: the row
//! says so with the CLI's own error, and the next launch of the session
//! begins its conversation, under the same id, instead of resuming one that
//! was never written. One whose first message was written did start.
//!
//! Needs the shim crate's `test_agent` example built, as
//! `agent_shim_portable` does. On its own: it owns the process's one daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;

use claudemon::daemon::{
    embedded::{EmbeddedDaemon, Options},
    ServeConfig,
};
use serde_json::{json, Value};

fn agent() -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    let file = format!("test_agent{}", std::env::consts::EXE_SUFFIX);
    ["debug", "release"]
        .iter()
        .map(|profile| target.join(profile).join("examples").join(&file))
        .find(|path| path.is_file())
}

async fn row(base: &str, session: &str) -> Value {
    let row = reqwest::get(format!("{base}/sessions/{session}")).await;
    row.unwrap().json().await.unwrap()
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let wait = async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(20), wait).await;
    waited.unwrap_or_else(|_| panic!("{what}"));
}

async fn launch(base: &str, body: &Value) {
    let reply = reqwest::Client::new()
        .post(format!("{base}/sessions/spawn-managed"))
        .json(body)
        .send()
        .await
        .unwrap();
    let ok = reply.status().is_success();
    assert!(ok, "{}", reply.text().await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_failed_says_why_and_the_next_one_begins_anew() {
    let Some(agent) = agent() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins --examples first");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let project = dir.join("claude/projects/-work");
    std::fs::create_dir_all(&project).unwrap();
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
    let new = |session: &str| {
        json!({
            "provider": "claude",
            "transport": "stream",
            "cwd": dir,
            "bin": agent,
            "session_id": session,
            "first_message": "look at the build",
            "first_message_uuid": uuid::Uuid::new_v4(),
            "env": { "TEST_AGENT_CLAUDE": dir, "CLAUDE_CONFIG_DIR": dir.join("claude") },
        })
    };
    let again = |session: &str| {
        let mut body = new(session);
        body.as_object_mut().unwrap().remove("session_id");
        body["resume"] = json!(session);
        body
    };

    let failed = "0a1b2c3d-0000-4000-8000-00000000000a";
    std::fs::write(dir.join("fail"), "").unwrap();
    launch(&base, &new(failed)).await;
    until("it stops", async || {
        row(&base, failed).await["mode"] == "stopped"
    })
    .await;
    let said = row(&base, failed).await;
    assert_eq!(said["start_failed"], "error: cannot start today", "{said}");
    assert_eq!(said["never_written"], true, "{said}");

    // Sent to again, it starts, as the same session.
    std::fs::remove_file(dir.join("fail")).unwrap();
    launch(&base, &again(failed)).await;
    until("it hears the message", async || dir.join("heard").exists()).await;
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    assert!(args.contains(&format!("--session-id\n{failed}")), "{args}");
    assert!(!args.contains("--resume"), "{args}");
    let up = row(&base, failed).await;
    assert!(up.get("start_failed").is_none(), "{up}");

    // One that wrote its first message has a conversation, however soon it
    // went: it is resumed.
    let wrote = "0a1b2c3d-0000-4000-8000-00000000000b";
    let transcript = project.join(format!("{wrote}.jsonl"));
    std::fs::write(dir.join("write"), transcript.to_str().unwrap()).unwrap();
    launch(&base, &new(wrote)).await;
    until("it stops", async || {
        row(&base, wrote).await["mode"] == "stopped"
    })
    .await;
    let said = row(&base, wrote).await;
    assert!(said.get("start_failed").is_none(), "{said}");
    std::fs::remove_file(dir.join("write")).unwrap();
    launch(&base, &again(wrote)).await;
    let resume = format!("--resume\n{wrote}");
    until("it resumes", async || {
        std::fs::read_to_string(dir.join("args")).is_ok_and(|args| args.contains(&resume))
    })
    .await;
    daemon.shutdown().await.unwrap();
}
