//! An agent under a real `wks-shim` survives its engine going away, and a new
//! engine picks it up where it was: blocked on an approval it can still
//! answer.
//!
//! Needs the shim binary: `WKS_SHIM_TEST_BIN`, or a build of
//! `crates/workspacer-shim` (`cargo build` there). Without one the tests say
//! so and pass, so a plain `cargo test` here still works; CI builds it.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use claudemon::agent_shim::{self, Settings};
use claudemon::providers::claude_stream::{reattach_session, spawn_session, SpawnConfig};
use claudemon::providers::Facade;
use claudemon::session::state::{SessionMode, Transport};
use claudemon::session::{ConversationStore, MessageOutcome, SessionStore};

/// Shim settings are process-wide: one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn shim_bin() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WKS_SHIM_TEST_BIN") {
        return Some(PathBuf::from(path));
    }
    let crate_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/workspacer-shim/target");
    ["debug", "release"]
        .iter()
        .map(|profile| crate_dir.join(profile).join("wks-shim"))
        .find(|path| path.is_file())
}

/// Blocks on a permission request for the first message and finishes the
/// turn once it is answered, like the driver's own end-to-end stub.
fn write_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-claude");
    std::fs::write(
        &path,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' '{"type":"control_request","request_id":"cli-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls /"},"tool_use_id":"tu-1"}}'
      ;;
    *'"subtype":"success"'*'"cli-1"'*|*'"cli-1"'*'"subtype":"success"'*)
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn config(sid: &str, dir: &Path, bin: &Path) -> SpawnConfig {
    SpawnConfig {
        session_id: sid.into(),
        cwd: dir.to_string_lossy().into(),
        bin: bin.to_string_lossy().into(),
        model: None,
        effort: None,
        permission_mode: None,
        resume: None,
        fork_session: false,
        resume_at: None,
        extra_args: vec![],
        env: HashMap::new(),
        yolo: false,
        facade: Facade::default(),
    }
}

async fn settles(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..1000 {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cond()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    stub: PathBuf,
    settings: Settings,
}

fn fixture() -> Option<Fixture> {
    let Some(bin) = shim_bin() else {
        eprintln!(
            "skipped: no wks-shim binary (build crates/workspacer-shim or set WKS_SHIM_TEST_BIN)"
        );
        return None;
    };
    let tmp = tempfile::Builder::new()
        .prefix("shim")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = tmp.path().to_path_buf();
    let stub = write_stub(&dir);
    let settings = Settings {
        bin,
        state_root: dir.join("state"),
        socket_root: dir.join("s"),
        orphan: Duration::from_secs(60),
    };
    Some(Fixture {
        _tmp: tmp,
        dir,
        stub,
        settings,
    })
}

/// Engine one: spawn the session and leave it blocked on an approval.
fn first_engine_blocks(fx: &Fixture, sid: &str) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "claude");
        store.set_transport(sid, Transport::Stream);
        spawn_session(store.clone(), conv, config(sid, &fx.dir, &fx.stub));
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(
            agent_shim::is_shimmed(sid),
            "the CLI should run under a shim"
        );
        assert!(matches!(
            store.submit_message(sid, "list the root".into()),
            MessageOutcome::Sent
        ));
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await,
            "the stub's permission request should park an approval"
        );
    });
    // The engine goes away without tearing anything down, as a crash or
    // an update restart does.
    drop(runtime);
}

#[test]
fn a_new_engine_reattaches_and_the_parked_approval_is_still_answerable() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let sid = "reattach-1";
    first_engine_blocks(&fx, sid);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the shim and its agent outlived the engine");
        assert_eq!(found[0].record.session_id, sid);

        // A fresh engine: nothing in memory about this session.
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = reattach_session(store.clone(), conv.clone(), found[0].clone());
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("replay finished in time")
            .expect("reattach succeeded");

        let row = store.get(sid).expect("the session is live again");
        assert_eq!(row.mode, SessionMode::Approval, "rebuilt from the journal");
        assert!(row.pending().is_some(), "the approval card is back");
        assert!(store.is_managed(sid));

        // The card is real: answering it reaches the same CLI process.
        assert!(store.submit_managed_decision(sid, true));
        assert!(
            settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
            "the CLI finished its turn, got {:?}",
            store.get(sid).map(|s| s.mode)
        );

        // An ordinary stop still stops it, and the shim cleans up.
        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()
                && std::fs::read_dir(&settings.state_root)
                    .map(|entries| entries.flatten().all(|e| e.file_name() == "bin"))
                    .unwrap_or(true))
            .await,
            "the shim removed its state once released"
        );
    });
    agent_shim::reset();
}

#[test]
fn without_detach_an_orderly_engine_exit_still_stops_the_agent() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), false);
    first_engine_blocks(&fx, "no-detach-1");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "a dropped driver told its shim to stop the agent"
        );
    });
    agent_shim::reset();
}
