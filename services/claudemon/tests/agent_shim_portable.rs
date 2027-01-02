//! The engine's side of a real `wks-shim` on every platform (on Windows:
//! loopback TCP with the shim's token): start an agent under a shim, let
//! the engine go away, and pick the agent up again from what it left.
//!
//! Needs the shim and its `test_agent` example built
//! (`cargo build --examples` in `crates/workspacer-shim`); without them the
//! test says so and passes. CI builds both.

use std::path::{Path, PathBuf};
use std::time::Duration;

use claudemon::agent_shim::{self, AgentProcess, EngineRecord, Settings};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use workspacer_shim::Stream;

fn built(name: &str, examples: bool) -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    ["debug", "release"]
        .iter()
        .map(|profile| {
            let dir = target.join(profile);
            if examples {
                dir.join("examples").join(&file)
            } else {
                dir.join(&file)
            }
        })
        .find(|path| path.is_file())
}

async fn line_with(lines: &mut (impl tokio::io::AsyncBufRead + Unpin), want: &str) -> String {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let mut line = String::new();
            assert!(
                lines.read_line(&mut line).await.unwrap() > 0,
                "EOF before {want:?}"
            );
            if line.contains(want) {
                return line;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {want:?} in time"))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_outlives_its_engine_and_is_picked_up_again() {
    let bin = std::env::var_os("WKS_SHIM_TEST_BIN")
        .map(PathBuf::from)
        .or_else(|| built("wks-shim", false));
    let (Some(bin), Some(agent)) = (bin, built("test_agent", true)) else {
        eprintln!("skipping: build crates/workspacer-shim with --examples first");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let settings = agent_shim::install(
        Settings {
            bin,
            state_root: tmp.path().join("agent-shims"),
            socket_root: tmp.path().join("s"),
            orphan: Duration::from_secs(60),
        },
        false,
    );
    let record = EngineRecord {
        session_id: "portable-1".into(),
        provider: "test".into(),
        transport: "stream".into(),
        config: serde_json::json!({ "note": "kept" }),
    };

    let mut command = tokio::process::Command::new(&agent);
    command
        .arg("echo")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut process = AgentProcess::spawn(&mut command, Some(&record))
        .await
        .unwrap();
    assert!(process.is_shim(), "the agent should run under the shim");
    let mut io = process.take_io().unwrap();
    let mut stdout = BufReader::new(io.stdout);
    line_with(&mut stdout, "agent ready").await;
    io.stdin.write_all(b"hello\n").await.unwrap();
    io.stdin.flush().await.unwrap();
    line_with(&mut stdout, "echo: hello").await;
    let pid = process.id();

    // The engine goes away for an update: the agent stays.
    agent_shim::set_detach_on_shutdown(true);
    drop(io.stdin);
    drop(stdout);
    drop(process);

    let found = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let found = agent_shim::discover(&settings);
            if !found.is_empty() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the shim should still be there");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].record, record);
    assert_eq!(found[0].info.child_pid, pid);
    let left = || agent_shim::left_running(&tmp.path().join("state.db"));
    assert_eq!(left(), [("portable-1".to_owned(), pid)]);

    let (mut process, replay) = agent_shim::attach(&found[0]).await.unwrap();
    let text = |stream| {
        replay
            .iter()
            .filter(|r| r.stream == stream)
            .map(|r| String::from_utf8_lossy(&r.data).into_owned())
            .collect::<String>()
    };
    assert!(text(Stream::Stdout).contains("echo: hello"));
    assert_eq!(text(Stream::Stdin), "hello\n");

    let mut io = process.take_io().unwrap();
    let mut stdout = BufReader::new(io.stdout);
    io.stdin.write_all(b"again\n").await.unwrap();
    io.stdin.flush().await.unwrap();
    line_with(&mut stdout, "echo: again").await;

    agent_shim::set_detach_on_shutdown(false);
    process.shutdown(Duration::from_secs(2)).await;
    let gone = tokio::time::timeout(Duration::from_secs(10), async {
        while !agent_shim::discover(&settings).is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the shim should clean up after a stop");
    assert!(left().is_empty());
    agent_shim::reset();
}
