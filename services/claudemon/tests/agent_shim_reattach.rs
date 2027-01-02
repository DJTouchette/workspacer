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
        outside: None,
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

type Spawn<'a> = &'a dyn Fn(SessionStore, ConversationStore);
type Reattach =
    fn(SessionStore, ConversationStore, agent_shim::Found) -> tokio::sync::oneshot::Receiver<()>;

/// Engine one: spawn the session and leave it blocked on an approval.
fn first_engine_blocks(sid: &str, provider: &str, cwd: &Path, spawn: Spawn) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &cwd.to_string_lossy(), provider);
        store.set_transport(sid, Transport::Stream);
        spawn(store.clone(), conv);
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(
            agent_shim::is_shimmed(sid),
            "the agent should run under a shim"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "list the root".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await,
            "the stub's permission request should park an approval, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
    });
    // The engine goes away without tearing anything down, as a crash or
    // an update restart does.
    drop(runtime);
}

/// Engine two: find the shim, reattach, and answer the approval engine one
/// left parked; then stop the session normally.
/// Returns the conversation as it stood before the stop, for inspection.
fn second_engine_answers(settings: &Settings, sid: &str, reattach: Reattach) -> String {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(settings);
        assert_eq!(found.len(), 1, "the shim and its agent outlived the engine");
        assert_eq!(found[0].record.session_id, sid);

        // A fresh engine: nothing in memory about this session.
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = reattach(store.clone(), conv.clone(), found[0].clone());
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("replay finished in time")
            .expect("reattach succeeded");

        let row = store.get(sid).expect("the session is live again");
        assert_eq!(row.mode, SessionMode::Approval, "rebuilt from the journal");
        assert!(row.pending().is_some(), "the approval card is back");
        assert!(store.is_managed(sid));

        // The card is real: answering it reaches the same agent process.
        assert!(store.submit_managed_decision(sid, true));
        assert!(
            settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
            "the agent finished its turn, got {:?}",
            store.get(sid).map(|s| s.mode)
        );

        let pane = format!("{:?}", conv.snapshot(sid));
        // An ordinary stop still stops it, and the shim cleans up.
        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover(settings).is_empty()
                && std::fs::read_dir(&settings.state_root)
                    .map(|entries| entries.flatten().all(|e| e.file_name() == "bin"))
                    .unwrap_or(true))
            .await,
            "the shim removed its state once released"
        );
        pane
    })
}

#[test]
fn a_new_engine_reattaches_and_the_parked_approval_is_still_answerable() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let sid = "reattach-1";
    first_engine_blocks(sid, "claude", &fx.dir, &|store, conv| {
        spawn_session(store, conv, config(sid, &fx.dir, &fx.stub))
    });
    second_engine_answers(&settings, sid, reattach_session);
    agent_shim::reset();
}

/// A stream session's use is counted across a restart: once each, with what
/// the agent did while no engine was running, on top of its earlier lives.
#[test]
fn a_reattached_stream_session_counts_its_use_once() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let sid = "reattach-use";
    // One tool call per message; a second one once `go` appears.
    let (stub, go, went) = (
        fx.dir.join("stub-counted"),
        fx.dir.join("go"),
        fx.dir.join("went"),
    );
    std::fs::write(
        &stub,
        format!(
            r#"#!/bin/sh
n=0
call() {{ n=$((n+1)); printf '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"tu-%s","name":"Bash","input":{{}}}}]}}}}\n' "$n"; }}
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      call
      case "$line" in *'second'*)
        while [ ! -e '{go}' ]; do sleep 0.02; done
        call; : > '{went}' ;;
      esac
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{{"input_tokens":1,"output_tokens":1}},"total_cost_usd":0.01}}' ;;
  esac
done
"#,
            go = go.display(),
            went = went.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let counted = |store: &SessionStore| {
        let used = store.session_use(sid);
        (used.prompts, used.tool_calls)
    };

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let row = runtime.block_on(async {
        let store = SessionStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "claude");
        store.set_transport(sid, Transport::Stream);
        // An earlier life.
        store.raise_use(
            sid,
            &claudemon::session::evidence::SessionUse {
                prompts: 5,
                tool_calls: 7,
                first_prompt: None,
            },
        );
        spawn_session(
            store.clone(),
            ConversationStore::new(),
            config(sid, &fx.dir, &stub),
        );
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(store.submit_message(sid, "first".into()) == MessageOutcome::Sent);
        assert!(
            settles(|| counted(&store) == (6, 8)).await,
            "{:?}",
            counted(&store)
        );
        assert!(settles(|| store.get(sid).unwrap().mode == SessionMode::Input).await);
        assert!(store.submit_message(sid, "second".into()) == MessageOutcome::Sent);
        assert!(
            settles(|| counted(&store) == (7, 9)).await,
            "{:?}",
            counted(&store)
        );
        store.session_use(sid)
    });
    drop(runtime);
    // No engine: the agent makes one more call.
    std::fs::write(&go, "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !went.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(went.exists());

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1);
        let store = SessionStore::new();
        // What the last engine had written down.
        store.register_managed(sid, &fx.dir.to_string_lossy(), "claude");
        store.raise_use(sid, &row);
        let replayed = reattach_session(store.clone(), ConversationStore::new(), found[0].clone());
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("replay finished in time")
            .expect("reattach succeeded");
        assert!(
            settles(|| counted(&store) == (7, 10)).await,
            "{:?}",
            counted(&store)
        );
        assert!(settles(|| store.get(sid).unwrap().mode == SessionMode::Input).await);
        // And it counts on from there.
        assert!(store.submit_message(sid, "third".into()) == MessageOutcome::Sent);
        assert!(
            settles(|| counted(&store) == (8, 11)).await,
            "{:?}",
            counted(&store)
        );
        store.terminate_managed(sid);
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
    });
    agent_shim::reset();
}

/// An ACP agent: hands out a session, asks permission for the first
/// prompt, and finishes the turn once that is answered.
fn write_acp_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-agy");
    std::fs::write(
        &path,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      prompt=$id
      printf '%s\n' '{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{"sessionId":"acp-1","toolCall":{"toolCallId":"t1","title":"Run ls /","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}' ;;
    *'"perm-1"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"listed it"}}}}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$prompt" ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn an_antigravity_agent_is_reattached_mid_approval() {
    use claudemon::providers::antigravity;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_acp_stub(&fx.dir);
    let sid = "reattach-agy";
    let cfg = antigravity::SpawnConfig {
        session_id: sid.into(),
        cwd: fx.dir.to_string_lossy().into(),
        bin: stub.to_string_lossy().into(),
        model: None,
        effort: None,
        permission_mode: None,
        resume: None,
        require_resume: false,
        extra_args: vec![],
        skill_roots: vec![],
        env: HashMap::new(),
        yolo: false,
        facade: Facade::default(),
        used: Default::default(),
    };
    first_engine_blocks(sid, "antigravity", &fx.dir, &|store, conv| {
        antigravity::spawn_session(store, conv, cfg.clone())
    });
    let text = second_engine_answers(&settings, sid, antigravity::reattach_session);
    assert!(
        text.contains("list the root"),
        "the prompt is back in the pane: {text}"
    );
    assert!(
        text.contains("listed it"),
        "and the live reply follows it: {text}"
    );
    agent_shim::reset();
}

/// A configured ACP agent whose `session/new` answers with `modes` (JSON
/// text after `"sessionId"`, or empty): asks permission for every prompt and
/// finishes the turn once that is answered.
fn write_acp_agent_stub(dir: &Path, modes: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-acp-agent");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"MODES}}\n' "$id" ;;
    *'"method":"session/set_mode"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      prompt=$id
      printf '%s\n' '{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{"sessionId":"acp-1","toolCall":{"toolCallId":"t1","title":"Run ls /","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}' ;;
    *'"perm-1"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"listed it"}}}}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$prompt" ;;
  esac
done
"#
    .replace("MODES", modes);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Full access at launch, Ask before the engine goes away: the engine that
/// reattaches must keep asking, not approve on the agent's behalf because
/// the launch once said so.
fn ask_survives_a_restart(sid: &str, modes: &str) {
    use claudemon::providers::acp_agent;
    use claudemon::session::store::ManagedPermissionSwitch;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    // The ACP sidecar (which records the approval handling) lives under `~`.
    let home = std::env::var_os("HOME");
    std::env::set_var("HOME", &fx.dir);
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_acp_agent_stub(&fx.dir, modes);
    let cfg = acp_agent::SpawnConfig {
        session_id: sid.into(),
        cwd: fx.dir.to_string_lossy().into(),
        agent: "stub".into(),
        name: "Stub Agent".into(),
        command: stub.to_string_lossy().into(),
        args: vec![],
        env: HashMap::new(),
        model: None,
        effort: None,
        permission_mode: None,
        resume: None,
        require_resume: false,
        yolo: true,
        facade: Facade::default(),
        used: Default::default(),
        handshake_timeout_ms: None,
    };

    // Engine one: launched with Full access, switched to Ask, then gone.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "acp");
        store.set_transport(sid, Transport::Stream);
        acp_agent::spawn_session(store.clone(), conv, cfg.clone());
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(agent_shim::is_shimmed(sid));
        assert!(
            settles(|| store.get(sid).and_then(|s| s.permission_mode).as_deref()
                == Some("bypassPermissions"))
            .await
        );
        let mut verdict = Err(String::new());
        for _ in 0..100 {
            let (reply, answer) = tokio::sync::oneshot::channel();
            assert!(store.submit_managed_permission_mode(
                sid,
                ManagedPermissionSwitch {
                    mode: "default".into(),
                    reply,
                }
            ));
            verdict = answer.await.expect("driver alive");
            if verdict.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(verdict.as_deref(), Ok("default"));
    });
    drop(runtime);

    // Engine two: reattach, then the next approval is a card.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the shim and its agent outlived the engine");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = acp_agent::reattach_session(store.clone(), conv.clone(), found[0].clone());
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("replay finished in time")
            .expect("reattach succeeded");
        assert_eq!(
            store.get(sid).and_then(|s| s.permission_mode).as_deref(),
            Some("default"),
            "Ask is restored, not the launch's Full access"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "list the root".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval && s.pending().is_some()))
            .await,
            "the permission request is a card, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
        assert!(
            !format!("{:?}", conv.snapshot(sid)).contains("listed it"),
            "nothing answered it on the user's behalf"
        );
        assert!(store.submit_managed_decision(sid, true));
        assert!(
            settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
            "the agent finished its turn, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
        store.terminate_managed(sid);
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
    });
    drop(runtime);
    match home {
        Some(home) => std::env::set_var("HOME", home),
        None => std::env::remove_var("HOME"),
    }
    agent_shim::reset();
}

#[test]
fn ask_with_no_agent_mode_to_switch_survives_a_restart() {
    ask_survives_a_restart("reattach-acp-ask", "");
}

#[test]
fn ask_back_to_the_starting_mode_survives_a_restart() {
    ask_survives_a_restart(
        "reattach-acp-ask-mode",
        r#","modes":{"currentModeId":"auto","availableModes":[{"id":"read-only","name":"Read Only"},{"id":"auto","name":"Auto"},{"id":"full-access","name":"Full Access"}]}"#,
    );
}

/// An ACP agent that asks permission on its own, three seconds after its
/// session starts, whoever is attached then. `modes` goes into its
/// `session/new` result (`,"modes":{...}`, or empty for none).
fn write_acp_unprompted_stub(dir: &Path, modes: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-acp-unprompted");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"MODES}}\n' "$id"
      ( sleep 3
        printf '%s\n' '{"jsonrpc":"2.0","id":"perm-0","method":"session/request_permission","params":{"sessionId":"acp-1","toolCall":{"toolCallId":"t0","title":"Run rm -rf build","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}'
      ) & ;;
    *'"method":"session/set_mode"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"perm-0"'*)
      case "$line" in
        *'"cancelled"'*) ;;
        *) printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"approved it"}}}}' ;;
      esac ;;
  esac
done
"#
    .replace("MODES", modes);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// What a reattach with a lost record must show: the agent's `modes`, the
/// mode Workspacer then reports, and the notice it posts.
struct LostRecord {
    modes: &'static str,
    mode: &'static str,
    notice: &'static str,
}

/// An agent without modes: Workspacer asks.
const ASKS: LostRecord = LostRecord {
    modes: "",
    mode: "default",
    notice: "so it asks before each tool call",
};

/// Launched with Full access, and the record of the approval handling is
/// gone (`lose` deletes or mangles it) before another engine reattaches:
/// that engine answers nothing itself, it does not fall back to the
/// launch's Full access, a request that arrived while no engine was
/// attached is a card, and the notice says what the session does now.
fn a_lost_record_reattaches_asking(sid: &str, want: LostRecord, lose: fn(&Path)) {
    use claudemon::providers::acp_agent;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let home = std::env::var_os("HOME");
    std::env::set_var("HOME", &fx.dir);
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_acp_unprompted_stub(&fx.dir, want.modes);
    let cfg = acp_agent::SpawnConfig {
        session_id: sid.into(),
        cwd: fx.dir.to_string_lossy().into(),
        agent: "stub".into(),
        name: "Stub Agent".into(),
        command: stub.to_string_lossy().into(),
        args: vec![],
        env: HashMap::new(),
        model: None,
        effort: None,
        permission_mode: None,
        resume: None,
        require_resume: false,
        yolo: true,
        facade: Facade::default(),
        used: Default::default(),
        handshake_timeout_ms: None,
    };
    let record = fx
        .dir
        .join(".workspacer/acp-sessions")
        .join(format!("{sid}.json"));

    // Engine one: Full access, recorded, then gone before the agent asks.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "acp");
        store.set_transport(sid, Transport::Stream);
        acp_agent::spawn_session(store.clone(), conv, cfg.clone());
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(agent_shim::is_shimmed(sid));
        assert!(
            settles(|| store.get(sid).and_then(|s| s.permission_mode).as_deref()
                == Some("bypassPermissions"))
            .await
        );
        assert!(
            settles(|| std::fs::read_to_string(&record)
                .is_ok_and(|t| t.contains(r#""yolo":true"#)))
            .await,
            "Full access was recorded"
        );
    });
    drop(runtime);
    lose(&record);
    // The agent asks while no engine is attached: the shim journals it.
    std::thread::sleep(Duration::from_secs(5));

    // Engine two: reattach. The journalled request must not be approved.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the shim and its agent outlived the engine");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = acp_agent::reattach_session(store.clone(), conv.clone(), found[0].clone());
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("replay finished in time")
            .expect("reattach succeeded");
        assert_eq!(
            store.get(sid).and_then(|s| s.permission_mode).as_deref(),
            Some(want.mode),
            "the agent's own mode, never the launch's Full access"
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval && s.pending().is_some()))
            .await,
            "the journalled request is a card, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let pane = format!("{:?}", conv.snapshot(sid));
        assert!(
            !pane.contains("approved it"),
            "approved on the user's behalf: {pane}"
        );
        assert!(
            pane.contains("could not restore") && pane.contains(want.notice),
            "the user is told {:?}: {pane}",
            want.notice
        );
        if want.mode == "bypassPermissions" {
            assert!(
                !pane.contains("asks before each tool call"),
                "no promise to ask in a mode that does not: {pane}"
            );
        }
        assert!(
            std::fs::read_to_string(&record).is_ok_and(|t| t.contains(r#""yolo":false"#)),
            "Ask is recorded for the next engine"
        );
        assert!(store.submit_managed_decision(sid, true));
        assert!(
            settles(|| format!("{:?}", conv.snapshot(sid)).contains("approved it")).await,
            "the user's approval reaches the agent"
        );
        store.terminate_managed(sid);
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
    });
    drop(runtime);
    match home {
        Some(home) => std::env::set_var("HOME", home),
        None => std::env::remove_var("HOME"),
    }
    agent_shim::reset();
}

#[test]
fn a_deleted_approval_record_reattaches_asking() {
    a_lost_record_reattaches_asking("reattach-acp-lost", ASKS, |record| {
        std::fs::remove_file(record).unwrap();
    });
}

#[test]
fn a_cut_short_approval_record_reattaches_asking() {
    a_lost_record_reattaches_asking("reattach-acp-cut", ASKS, |record| {
        let text = std::fs::read_to_string(record).unwrap();
        let cut = text
            .find(r#""yolo""#)
            .expect("the record holds the handling");
        std::fs::write(record, &text[..cut]).unwrap();
    });
}

/// The agent sits in its own full-access mode: Workspacer still answers
/// nothing itself, but the notice names that mode instead of promising to
/// ask, since the agent will not ask.
#[test]
fn a_lost_record_in_the_agents_own_full_access_mode_says_so() {
    a_lost_record_reattaches_asking(
        "reattach-acp-lost-full",
        LostRecord {
            modes: r#","modes":{"currentModeId":"full-access","availableModes":[{"id":"read-only","name":"Read Only"},{"id":"auto","name":"Auto"},{"id":"full-access","name":"Full Access"}]}"#,
            mode: "bypassPermissions",
            notice: r#"Stub Agent is in its own \"full-access\" mode, which runs tool calls without asking"#,
        },
        |record| std::fs::remove_file(record).unwrap(),
    );
}

#[test]
fn without_detach_an_orderly_engine_exit_still_stops_the_agent() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), false);
    let sid = "no-detach-1";
    first_engine_blocks(sid, "claude", &fx.dir, &|store, conv| {
        spawn_session(store, conv, config(sid, &fx.dir, &fx.stub))
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "a dropped driver told its shim to stop the agent"
        );
    });
    agent_shim::reset();
}

/// Pi in RPC mode: a dialog for the first prompt, the turn ends once it is
/// answered.
fn write_pi_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-pi");
    std::fs::write(
        &path,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      printf '%s\n' '{"type":"agent_start"}'
      printf '%s\n' '{"type":"extension_ui_request","id":"ui-1","method":"confirm","title":"Run ls /?"}' ;;
    *'"extension_ui_response"'*'"ui-1"'*|*'"ui-1"'*'"extension_ui_response"'*)
      printf '%s\n' '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"listed it"}}'
      printf '%s\n' '{"type":"agent_end"}' ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn a_headless_pi_is_reattached_mid_dialog() {
    use claudemon::providers::pi;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_pi_stub(&fx.dir);
    let sid = "reattach-pi";
    let facade = Facade {
        instructions: Some("You supervise.".into()),
        ..Facade::default()
    };
    first_engine_blocks(sid, "pi", &fx.dir, &|store, conv| {
        pi::spawn_session(
            store,
            conv,
            sid.into(),
            fx.dir.to_string_lossy().into(),
            None,
            stub.to_string_lossy().into(),
            false,
            facade.clone(),
            Default::default(),
        )
    });
    let text = second_engine_answers(&settings, sid, pi::reattach_session);
    assert!(text.contains("list the root"), "the prompt is back: {text}");
    assert!(
        !text.contains("You supervise."),
        "without the role brief the engine prepended: {text}"
    );
    assert!(
        text.contains("listed it"),
        "and the live reply follows: {text}"
    );
    agent_shim::reset();
}

/// `copilot -p`: one process per turn. The turn for "first" waits for a
/// go-ahead file, so an engine can be swapped out while it runs.
fn write_copilot_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-copilot");
    std::fs::write(
        &path,
        r#"#!/bin/sh
prompt="$2"
printf '%s\n' '{"type":"assistant.turn_start","data":{}}'
case "$prompt" in
  *first*) while [ ! -e "$GO_FILE" ]; do sleep 0.05; done ;;
esac
printf '{"type":"assistant.message_delta","data":{"messageId":"m-%s","deltaContent":"answered %s"}}\n' "$prompt" "$prompt"
printf '%s\n' '{"type":"result","exitCode":0}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn a_copilot_session_survives_restarts_mid_turn_and_between_turns() {
    use claudemon::providers::copilot;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_copilot_stub(&fx.dir);
    let go = fx.dir.join("go");
    let sid = "reattach-copilot";
    let config = copilot::SpawnConfig {
        session_id: sid.into(),
        cwd: fx.dir.to_string_lossy().into(),
        bin: stub.to_string_lossy().into(),
        model: None,
        effort: None,
        yolo: false,
        facade: Facade::default(),
        used: Default::default(),
        extras: claudemon::providers::SpawnExtras {
            env: HashMap::from([("GO_FILE".to_string(), go.to_string_lossy().into_owned())]),
            ..Default::default()
        },
    };
    let mode = |store: &SessionStore| store.get(sid).map(|s| s.mode);

    // Engine one starts a turn that blocks, then goes away.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "copilot");
        store.set_transport(sid, Transport::Stream);
        copilot::spawn_session(store.clone(), ConversationStore::new(), config.clone());
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(matches!(
            store.submit_message(sid, "first".into()),
            MessageOutcome::Sent
        ));
        assert!(
            settles(|| agent_shim::discover(&settings).len() == 1).await,
            "the turn runs under a shim"
        );
    });
    drop(runtime);

    // Engine two picks up the session and its running turn.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let dormant = agent_shim::discover_dormant(&settings);
        assert_eq!(dormant.len(), 1, "the session was recorded");
        let turn = agent_shim::discover(&settings);
        assert_eq!(turn.len(), 1, "the turn outlived the engine");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = copilot::revive_session(
            store.clone(),
            conv.clone(),
            dormant[0].clone(),
            Some(turn[0].clone()),
        );
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mode(&store), Some(SessionMode::Responding), "mid-turn");
        std::fs::write(&go, "").unwrap();
        assert!(
            settles(|| mode(&store) == Some(SessionMode::Input)).await,
            "the turn finished, got {:?}",
            mode(&store)
        );
        assert!(matches!(
            store.submit_message(sid, "second".into()),
            MessageOutcome::Sent
        ));
        assert!(
            settles(
                || format!("{:?}", conv.snapshot(sid)).contains("answered second")
                    && mode(&store) == Some(SessionMode::Input)
            )
            .await
        );
    });
    drop(runtime);

    // Engine three: between turns, only the record and its history.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "no turn running"
        );
        let dormant = agent_shim::discover_dormant(&settings);
        assert_eq!(dormant.len(), 1);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed =
            copilot::revive_session(store.clone(), conv.clone(), dormant[0].clone(), None);
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .unwrap()
            .unwrap();
        assert!(store.is_managed(sid));
        assert_eq!(mode(&store), Some(SessionMode::Input));
        let pane = format!("{:?}", conv.snapshot(sid));
        for text in ["first", "answered first", "second", "answered second"] {
            assert!(pane.contains(text), "{text:?} is back in the pane: {pane}");
        }
        assert_eq!(
            pane.matches("answered first").count(),
            1,
            "the reattached turn shows once: {pane}"
        );
        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover_dormant(&settings).is_empty()).await,
            "an ended session leaves no record"
        );
    });
    agent_shim::reset();
}

/// A terminal agent: turns on bracketed paste, says it is ready, and echoes
/// each line it reads back with a marker.
fn write_tui_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-tui");
    std::fs::write(
        &path,
        r#"#!/bin/sh
printf '\033[?2004h\033]0;stub\007READY\n'
while IFS= read -r line; do
  printf 'got:%s\n' "$line"
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn hook(sid: &str, event: &str) -> claudemon::session::HookEvent {
    serde_json::from_value(serde_json::json!({
        "hook_event_name": event,
        "session_id": sid,
    }))
    .unwrap()
}

async fn output(store: &SessionStore, sid: &str) -> String {
    String::from_utf8_lossy(&store.output_snapshot(sid).await.unwrap_or_default()).into_owned()
}

async fn type_line(store: &SessionStore, sid: &str, line: &str) {
    use base64::Engine as _;
    let wrapper = store.wrapper(sid).expect("the terminal takes input");
    let bytes = base64::engine::general_purpose::STANDARD.encode(format!("{line}\r"));
    wrapper
        .tx
        .send(claudemon::protocol::WrapperMessage::Input { bytes })
        .unwrap();
}

async fn eventually(
    mut cond: impl FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
) -> bool {
    for _ in 0..1000 {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[test]
fn a_terminal_agent_is_reattached_with_its_screen_and_state() {
    use claudemon::daemon::spawn::{reattach_native_pty, start_native_pty, SpawnPayload};
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_tui_stub(&fx.dir);
    let db = claudemon::store::Db::open(fx.dir.join("db.sqlite")).unwrap();
    let sid = "reattach-tui";
    let payload: SpawnPayload = serde_json::from_value(serde_json::json!({
        "argv": [stub.to_string_lossy()],
        "cwd": fx.dir.to_string_lossy(),
        "cols": 100,
        "rows": 30,
    }))
    .unwrap();

    // Engine one: the agent starts, reaches its prompt, and takes a line.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let response = start_native_pty(&store, &conv, &db, sid, payload, None);
        assert!(response.status().is_success());
        assert!(
            agent_shim::is_shimmed(sid),
            "the agent should run under a shim"
        );
        for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
            let event = hook(sid, event);
            db.record_event(&event).unwrap();
            store.ingest(event);
        }
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("READY") })
            })
            .await
        );
        type_line(&store, sid, "first").await;
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("got:first") })
            })
            .await
        );
    });
    drop(runtime);

    // Engine two: the same agent, its screen, and its idle prompt are back.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the shim and its agent outlived the engine");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let hooks = db.hooks_since_start(sid, 100).unwrap();
        assert_eq!(hooks.len(), 3);
        let replayed = reattach_native_pty(store.clone(), conv, found[0].clone(), hooks);
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("reattach finished in time")
            .expect("reattach succeeded");
        assert_eq!(
            store.get(sid).map(|s| s.mode),
            Some(SessionMode::Input),
            "the agent was idle at its prompt"
        );
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("got:first") })
            })
            .await,
            "the earlier screen is replayed"
        );
        type_line(&store, sid, "second").await;
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("got:second") })
            })
            .await,
            "input reaches the same agent, got {:?}",
            output(&store, sid).await
        );

        // An ordinary stop still stops it, and the shim cleans up.
        store
            .wrapper(sid)
            .unwrap()
            .tx
            .send(claudemon::protocol::WrapperMessage::Signal {
                signal: claudemon::protocol::Signal::Sigterm,
            })
            .unwrap();
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "the shim exited with its agent"
        );
    });
    agent_shim::reset();
}

/// Drops nothing of a journal.
#[derive(Default)]
struct Whole(Vec<agent_shim::Record>);

impl agent_shim::Condense for Whole {
    fn push(&mut self, record: agent_shim::Record) {
        self.0.push(record);
    }
    fn finish(self) -> Vec<agent_shim::Record> {
        self.0
    }
}

/// The journal is read from its file while the agent goes on writing: what
/// came from the file, then through the shim, then live is every byte once.
#[test]
fn a_journal_read_from_its_file_while_it_grows_loses_and_repeats_nothing() {
    use tokio::io::AsyncReadExt;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let record = agent_shim::EngineRecord {
        session_id: "reattach-growing".into(),
        provider: "claude".into(),
        transport: "stream".into(),
        config: serde_json::Value::Null,
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        // Lines in uneven pieces, for longer than the reattaches take: the
        // pauses make that two seconds on a machine of any speed.
        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg("n=0; while [ $n -lt 20000 ]; do [ $((n%1000)) -ne 0 ] || sleep 0.1; printf 'line %s' $n; echo ' end'; n=$((n+1)); done; cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let agent = agent_shim::AgentProcess::spawn(&mut command, Some(&record))
            .await
            .unwrap();
        assert!(agent.is_shim());
        drop(agent);
        let expected: String = (0..20000).map(|n| format!("line {n} end\n")).collect();
        let found = agent_shim::discover(&settings);
        let mut live_seen = false;
        for _ in 0..5 {
            let (mut agent, records) = agent_shim::attach_condensed::<Whole>(&found[0])
                .await
                .unwrap();
            let mut read: Vec<u8> = records.into_iter().flat_map(|r| r.data).collect();
            live_seen |= read.len() < expected.len();
            // Up to a point in the live output, then once to the end of it.
            let mut stdout = agent.take_io().unwrap().stdout;
            let mut buf = vec![0; 4096];
            let enough = if live_seen { expected.len() } else { read.len() };
            while read.len() < enough {
                let n = tokio::time::timeout(Duration::from_secs(20), stdout.read(&mut buf))
                    .await
                    .expect("the agent goes on writing")
                    .unwrap();
                assert!(n > 0, "the agent is still there");
                read.extend_from_slice(&buf[..n]);
            }
            assert!(expected.as_bytes().starts_with(&read), "out of step");
            drop(agent);
        }
        assert!(live_seen, "the agent was still writing at a reattach");
        let (mut agent, _) = agent_shim::attach(&found[0]).await.unwrap();
        agent.shutdown(Duration::from_secs(1)).await;
    });
    agent_shim::reset();
}

/// A terminal that has printed more than its shim keeps: the next engine
/// still gets the end of its output, the paste mode it set at the start,
/// and a terminal that works.
#[test]
fn a_terminal_that_printed_a_lot_is_reattached() {
    use claudemon::daemon::spawn::{reattach_native_pty, start_native_pty, SpawnPayload};
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = fx.dir.join("stub-flood");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
printf '\033[?2004h'
seq -f %098.0f 200000
echo PRINTED
exec cat
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let db = claudemon::store::Db::open(fx.dir.join("db.sqlite")).unwrap();
    let sid = "reattach-flood";
    let payload: SpawnPayload = serde_json::from_value(serde_json::json!({
        "argv": [stub.to_string_lossy()],
        "cwd": fx.dir.to_string_lossy(),
        "cols": 100,
        "rows": 30,
    }))
    .unwrap();

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let response = start_native_pty(&store, &conv, &db, sid, payload, None);
        assert!(response.status().is_success());
        assert!(agent_shim::is_shimmed(sid));
        for _ in 0..6000 {
            if output(&store, sid).await.contains("PRINTED") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(output(&store, sid).await.contains("PRINTED"));
    });
    drop(runtime);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1);
        let (agent, records) = agent_shim::attach(&found[0]).await.unwrap();
        drop(agent);
        // Its file no longer starts where the shim's offsets do.
        let (agent, same) = agent_shim::attach_condensed::<Whole>(&found[0])
            .await
            .unwrap();
        drop(agent);
        assert!(same == records, "a trimmed journal is replayed by its shim");
        let printed: Vec<u8> = records.into_iter().flat_map(|r| r.data).collect();
        assert!(
            (1 << 20..15 << 20).contains(&printed.len()),
            "{} bytes left of 20 MB",
            printed.len()
        );
        let replay = claudemon::wrapper::pty::replay_tail(&printed);
        assert!(replay.starts_with(b"\x1b[?2004h"));

        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = reattach_native_pty(store.clone(), conv, found[0].clone(), Vec::new());
        tokio::time::timeout(Duration::from_secs(20), replayed)
            .await
            .expect("reattach finished in time")
            .expect("reattach succeeded");
        type_line(&store, sid, "still here").await;
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move {
                    let output = output(&s, sid).await;
                    output.contains(&format!("{:098}\r\nPRINTED", 200_000))
                        && output.matches("still here").count() == 2
                })
            })
            .await,
            "its last lines, then its answer"
        );
        store
            .wrapper(sid)
            .unwrap()
            .tx
            .send(claudemon::protocol::WrapperMessage::Signal {
                signal: claudemon::protocol::Signal::Sigkill,
            })
            .unwrap();
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
    });
    agent_shim::reset();
}

/// A Codex app-server: hands out a thread, rejoins it on `thread/resume`,
/// and answers each turn with a numbered reply. Logs every request.
fn write_codex_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-codex");
    std::fs::write(
        &path,
        r#"#!/usr/bin/env python3
import base64, hashlib, http.server, json, os, struct, sys
port = int(sys.argv[sys.argv.index('--listen') + 1].rsplit(':', 1)[1])
log_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'codex-requests')
turns = [0]
class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == '/readyz':
            self.send_response(200); self.send_header('Content-Length', '0'); self.end_headers(); return
        key = self.headers['Sec-WebSocket-Key']
        digest = hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()
        self.send_response(101)
        self.send_header('Upgrade', 'websocket'); self.send_header('Connection', 'Upgrade')
        self.send_header('Sec-WebSocket-Accept', base64.b64encode(digest).decode())
        self.end_headers()
        def send(value):
            body = json.dumps(value).encode()
            length = bytes([len(body)]) if len(body) < 126 else b'\x7e' + struct.pack('!H', len(body))
            self.connection.sendall(b'\x81' + length + body)
        def recv():
            head = self.rfile.read(2)
            if len(head) < 2: return None
            size = head[1] & 0x7f
            if size == 126: size = struct.unpack('!H', self.rfile.read(2))[0]
            elif size == 127: size = struct.unpack('!Q', self.rfile.read(8))[0]
            mask = self.rfile.read(4) if head[1] & 0x80 else b'\0\0\0\0'
            data = bytearray(self.rfile.read(size))
            for i in range(size): data[i] ^= mask[i % 4]
            if head[0] & 0x0f == 8: return None
            return data.decode() if head[0] & 0x0f == 1 else ''
        log = open(log_path, 'a')
        while True:
            text = recv()
            if text is None: return
            for line in text.split('\n'):
                if not line.strip(): continue
                msg = json.loads(line)
                log.write(line + '\n'); log.flush()
                method = msg.get('method')
                if 'id' not in msg or method is None: continue
                if method == 'thread/start':
                    send({'id': msg['id'], 'result': {'thread': {'id': 'th-1'}}})
                elif method == 'thread/resume':
                    if os.path.exists(os.path.join(os.path.dirname(log_path), 'refuses')):
                        send({'id': msg['id'], 'error': {'code': -32600, 'message': 'missing source rollout'}})
                    else:
                        send({'id': msg['id'], 'result': {'thread': {'id': msg['params']['threadId']}}})
                elif method == 'turn/start':
                    turns[0] += 1
                    turn = {'id': 'turn-%d' % turns[0], 'items': [], 'status': 'inProgress'}
                    send({'id': msg['id'], 'result': {'turn': turn}})
                    send({'method': 'turn/started', 'params': {'threadId': 'th-1', 'turn': turn}})
                    send({'method': 'item/agentMessage/delta', 'params': {'threadId': 'th-1', 'turnId': turn['id'], 'itemId': 'm%d' % turns[0], 'delta': 'pong %d' % turns[0]}})
                    send({'method': 'turn/completed', 'params': {'threadId': 'th-1', 'turn': dict(turn, status='completed')}})
                else:
                    send({'id': msg['id'], 'result': {}})
http.server.ThreadingHTTPServer(('127.0.0.1', port), Server).serve_forever()
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn a_codex_app_server_is_reattached_and_its_thread_rejoined() {
    use claudemon::providers::{codex, codex_rollout, Facade, SpawnExtras};
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    if std::process::Command::new("python3")
        .arg("-V")
        .output()
        .is_err()
    {
        eprintln!("skipped: no python3 for the Codex stand-in");
        return;
    }
    // The thread sidecar lives under the home directory.
    std::env::set_var("HOME", &fx.dir);
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_codex_stub(&fx.dir);
    let sid = "reattach-codex";
    let pane = |conv: &ConversationStore| format!("{:?}", conv.snapshot(sid));

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "codex");
        store.set_transport(sid, Transport::Stream);
        let generation = store.claim_generation(sid);
        codex::spawn_session(
            store.clone(),
            conv.clone(),
            sid.into(),
            generation,
            fx.dir.to_string_lossy().into(),
            None,
            None,
            None,
            stub.to_string_lossy().into(),
            workspacer_kernel::CodexAccess::Full,
            true,
            None,
            None,
            Facade::default(),
            SpawnExtras::default(),
        );
        assert!(
            settles(|| codex_rollout::thread_for(sid).as_deref() == Some("th-1")).await,
            "the session started its thread"
        );
        assert!(
            agent_shim::is_shimmed(sid),
            "the app-server should run under a shim"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "ping".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| pane(&conv).contains("pong 1")).await,
            "got {}",
            pane(&conv)
        );
        // Started with full access, then cut down while it ran.
        assert_eq!(
            store.set_managed_permission_mode(sid, "read-only"),
            Ok("read-only")
        );
    });
    drop(runtime);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the app-server outlived the engine");
        std::fs::write(fx.dir.join("refuses"), "").unwrap();
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = claudemon::providers::reattach_session(
            store.clone(),
            conv.clone(),
            found[0].clone(),
            None,
        )
        .expect("a Codex app-server can be reattached");
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("reattach finished in time")
            .expect("reattach succeeded");
        let sends = |text: &'static str| {
            let store = store.clone();
            settles(move || {
                let sent = store.submit_message(sid, text.into());
                matches!(sent, MessageOutcome::Sent)
            })
        };
        // A file of the thread is away: the message waits, and the chat says so.
        assert!(sends("again").await);
        let is_told = || pane(&conv).contains("cannot go on with this conversation now: missing");
        assert!(settles(is_told).await, "got {}", pane(&conv));
        let waits = || store.get(sid).unwrap().mode == SessionMode::Input;
        assert!(settles(waits).await, "nothing runs");
        std::fs::remove_file(fx.dir.join("refuses")).unwrap();
        assert!(sends("more").await);
        assert!(
            settles(|| pane(&conv).contains("pong 2")).await,
            "got {}",
            pane(&conv)
        );
        let requests = std::fs::read_to_string(fx.dir.join("codex-requests")).unwrap();
        assert!(
            requests.contains(r#""method":"thread/resume""#)
                && requests.contains(r#""threadId":"th-1""#),
            "the new engine rejoined the same thread"
        );
        assert_eq!(
            requests.matches(r#""method":"thread/start""#).count(),
            1,
            "and did not start another"
        );
        assert_eq!(
            store.get(sid).unwrap().permission_mode.as_deref(),
            Some("read-only"),
            "the new engine knows the access it was cut down to"
        );
        let turns: Vec<&str> = requests
            .lines()
            .filter(|line| line.contains(r#""method":"turn/start""#))
            .collect();
        assert!(turns[0].contains("dangerFullAccess"), "{}", turns[0]);
        assert!(
            turns[1].contains("again")
                && turns[1].contains("readOnly")
                && turns[1].contains("on-request"),
            "{}",
            turns[1]
        );

        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "an ordinary stop still stops the app-server"
        );
    });
    agent_shim::reset();
}

/// `opencode serve`: one session, an SSE event stream, a numbered reply to
/// each message and the history behind them. Run as `attach`, it is a TUI
/// that says so and echoes.
fn write_opencode_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-opencode");
    std::fs::write(
        &path,
        r#"#!/usr/bin/env python3
import http.server, json, queue, sys, threading
if sys.argv[1:] == ['debug', 'config']:
    print('{}')
    sys.exit(0)
if sys.argv[1] == 'attach':
    print('ATTACHED ' + sys.argv[sys.argv.index('--session') + 1], flush=True)
    for line in sys.stdin: print('tui:' + line.strip(), flush=True)
    sys.exit(0)
port = int(sys.argv[sys.argv.index('--port') + 1])
subscribers, history, lock = [], [], threading.Lock()
def publish(event):
    with lock:
        for q in subscribers: q.put(event)
class Server(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, value):
        body = json.dumps(value).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path == '/event':
            # Before the headers, which let the client send its first message.
            q = queue.Queue()
            with lock: subscribers.append(q)
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            try:
                while True:
                    self.wfile.write(('data: ' + json.dumps(q.get()) + '\n\n').encode())
                    self.wfile.flush()
            except OSError:
                with lock: subscribers.remove(q)
            return
        if self.path == '/session/oc-1/message':
            with lock: return self.reply(list(history))
        self.reply({})
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get('Content-Length') or 0))
        if self.path == '/session':
            return self.reply({'id': 'oc-1'})
        if self.path == '/session/oc-1/message':
            text = json.loads(body)['parts'][0]['text']
            with lock:
                n = len(history) // 2 + 1
                history.append({'info': {'role': 'user'}, 'parts': [{'type': 'text', 'text': text}]})
                history.append({'info': {'role': 'assistant'}, 'parts': [{'type': 'text', 'text': 'pong %d' % n}]})
            self.reply({})
            publish({'type': 'message.part.updated', 'properties': {'part': {'type': 'text', 'text': 'pong %d' % n, 'sessionID': 'oc-1'}}})
            publish({'type': 'session.idle', 'properties': {'sessionID': 'oc-1'}})
            return
        self.reply({})
http.server.ThreadingHTTPServer(('127.0.0.1', port), Server).serve_forever()
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn an_opencode_server_and_its_attach_tui_are_reattached() {
    use claudemon::providers::{opencode, Facade};
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    if std::process::Command::new("python3")
        .arg("-V")
        .output()
        .is_err()
    {
        eprintln!("skipped: no python3 for the OpenCode stand-in");
        return;
    }
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_opencode_stub(&fx.dir);
    let sid = "reattach-opencode";
    let pane = |conv: &ConversationStore| format!("{:?}", conv.snapshot(sid));

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "opencode");
        opencode::spawn_session(
            store.clone(),
            conv.clone(),
            sid.into(),
            fx.dir.to_string_lossy().into(),
            None,
            stub.to_string_lossy().into(),
            false,
            Facade::default(),
            false,
        );
        assert!(
            settles(|| agent_shim::discover(&settings).len() == 2).await,
            "the server and its TUI run under shims"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "ping".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| pane(&conv).contains("pong 1")).await,
            "got {}",
            pane(&conv)
        );
    });
    drop(runtime);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        let serve = found
            .iter()
            .find(|f| f.record.transport == "serve")
            .expect("the server survived");
        let attach = found
            .iter()
            .find(|f| f.record.transport == "attach")
            .expect("the TUI survived");
        assert!(
            serve.record.config["oc_id"] == "oc-1",
            "the record names the server's session"
        );
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed = claudemon::providers::reattach_session(
            store.clone(),
            conv.clone(),
            serve.clone(),
            Some(attach.clone()),
        )
        .expect("an OpenCode server can be reattached");
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("reattach finished in time")
            .expect("reattach succeeded");
        assert!(
            pane(&conv).contains("ping") && pane(&conv).contains("pong 1"),
            "history is back: {}",
            pane(&conv)
        );
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("ATTACHED oc-1") })
            })
            .await,
            "the TUI's screen is replayed"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "again".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| pane(&conv).contains("pong 2")).await,
            "got {}",
            pane(&conv)
        );

        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "an ordinary stop still stops the server and its TUI: {:?}",
            agent_shim::discover(&settings)
                .iter()
                .map(|f| f.record.transport.clone())
                .collect::<Vec<_>>()
        );
    });
    agent_shim::reset();
}

#[test]
fn a_hybrid_pi_tui_is_reattached_and_still_takes_prompts() {
    use claudemon::providers::{pi, Facade};
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_tui_stub(&fx.dir);
    let sid = "reattach-pi-tui";

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &fx.dir.to_string_lossy(), "pi");
        pi::spawn_session(
            store.clone(),
            conv,
            sid.into(),
            fx.dir.to_string_lossy().into(),
            None,
            stub.to_string_lossy().into(),
            false,
            Facade::default(),
            Default::default(),
        );
        assert!(
            settles(|| agent_shim::is_shimmed(sid)).await,
            "the TUI runs under a shim"
        );
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("READY") })
            })
            .await
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "first".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("first") })
            })
            .await
        );
    });
    drop(runtime);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "the TUI outlived the engine");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let replayed =
            claudemon::providers::reattach_session(store.clone(), conv, found[0].clone(), None)
                .expect("a Pi TUI can be reattached");
        tokio::time::timeout(Duration::from_secs(10), replayed)
            .await
            .expect("reattach finished in time")
            .expect("reattach succeeded");
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("first") })
            })
            .await,
            "the earlier screen is replayed"
        );
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "second".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        let s = store.clone();
        assert!(
            eventually(|| {
                let s = s.clone();
                Box::pin(async move { output(&s, sid).await.contains("second") })
            })
            .await,
            "a GUI prompt reaches the same TUI, got {:?}",
            output(&store, sid).await
        );
        store.terminate_managed(sid);
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "an ordinary stop still stops the TUI"
        );
    });
    agent_shim::reset();
}

/// [`write_stub`] that also answers `--version` and records each start's
/// pid in `starts`, and `graceful` when it winds down on its own (as the
/// real CLI appends to its transcript).
fn write_counting_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("counting-claude");
    let d = dir.display();
    std::fs::write(
        &path,
        format!(
            r#"#!/bin/sh
case "$1" in --version) echo "2.1.300 (Claude Code)"; exit 0;; esac
echo $$ >> "{d}/starts"
trap 'echo $$ >> "{d}/graceful"; exit 0' TERM
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' '{{"type":"control_request","request_id":"cli-1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"ls /"}},"tool_use_id":"tu-1"}}}}'
      ;;
    *'"subtype":"success"'*'"cli-1"'*|*'"cli-1"'*'"subtype":"success"'*)
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{{"input_tokens":1,"output_tokens":1}},"total_cost_usd":0.01}}'
      ;;
  esac
done
echo $$ >> "{d}/graceful"
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A pre-warm runs under a shim exactly as a cold resume would, marked as
/// not yet adopted. The spawn that claims it drives that same CLI (no
/// second one), the mark goes, and the session then survives its engine
/// like any launched one: a new engine reattaches it mid-approval.
#[test]
fn a_shimmed_prewarm_is_adopted_and_survives_a_restart() {
    use claudemon::providers::claude_stream::warm;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let sid = "prewarm-adopt-1";
    let stub = write_counting_stub(&fx.dir);
    let mut cfg = config(sid, &fx.dir, &stub);
    cfg.resume = Some(sid.into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let answer = warm::prewarm(store.prewarms(), "t1", cfg.clone(), warm::WARM_TTL, None)
            .await
            .unwrap();
        assert_eq!(answer, None, "held");
        assert!(settles(|| lines(&fx.dir.join("starts")).len() == 1).await);
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1, "under a shim");
        assert!(found[0].record.is_prewarm(), "recorded as a pre-warm");
        assert!(found[0].dir.join(workspacer_shim::PREWARM_FILE).exists());

        assert!(store.prewarms().claim(sid, Some("t1")));
        store.register_managed(sid, &fx.dir.to_string_lossy(), "claude");
        store.set_transport(sid, Transport::Stream);
        spawn_session(store.clone(), conv, cfg.clone());
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "list the root".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await
        );
        assert_eq!(
            lines(&fx.dir.join("starts")).len(),
            1,
            "the pre-warmed CLI answered; no second one started"
        );
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1);
        assert!(!found[0].record.is_prewarm(), "recorded as the session's");
        assert_eq!(found[0].record.transport, "stream");
        assert!(!found[0].dir.join(workspacer_shim::PREWARM_FILE).exists());
    });
    // An update restart: the engine goes, detaching.
    drop(runtime);
    second_engine_answers(&settings, sid, reattach_session);
    agent_shim::reset();
}

/// Dropping the store (with it the held pre-warm's entry) kills an
/// unadopted pre-warm outright, though the engine detaches: it never winds
/// down and writes on its way out. (This is the engine's own end; a crash,
/// where nothing is dropped, is
/// [`an_unadopted_prewarm_is_killed_by_its_shim_when_its_engine_crashes`].)
#[test]
fn dropping_the_store_kills_an_unadopted_shimmed_prewarm() {
    use claudemon::providers::claude_stream::warm;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let sid = "prewarm-drop-1";
    let stub = write_counting_stub(&fx.dir);
    let mut cfg = config(sid, &fx.dir, &stub);
    cfg.resume = Some(sid.into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let pid = runtime.block_on(async {
        let store = SessionStore::new();
        warm::prewarm(store.prewarms(), "t1", cfg.clone(), warm::WARM_TTL, None)
            .await
            .unwrap();
        assert!(settles(|| lines(&fx.dir.join("starts")).len() == 1).await);
        assert_eq!(agent_shim::discover(&settings).len(), 1);
        lines(&fx.dir.join("starts"))[0].clone()
    });
    // The store (and with it the held pre-warm) goes with the runtime.
    drop(runtime);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(
            settles(|| agent_shim::discover(&settings).is_empty()).await,
            "the shim and its CLI are gone"
        );
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !lines(&fx.dir.join("graceful")).contains(&pid),
        "killed outright, nothing written on the way out"
    );
    agent_shim::reset();
}

/// Set in a copy of this test binary run as a pre-warming engine that then
/// dies: the fixture directory to use.
const CRASH_DIR: &str = "WKS_PREWARM_CRASH_DIR";
/// With [`CRASH_DIR`]: remove the pre-warm mark before dying, as a shim
/// that never saw it would behave.
const CRASH_UNMARK: &str = "WKS_PREWARM_CRASH_UNMARK";

/// The settings of the fixture at `dir` (as [`fixture`] makes them).
fn settings_at(dir: &Path) -> Settings {
    Settings {
        bin: shim_bin().expect("the parent found a shim binary"),
        state_root: dir.join("state"),
        socket_root: dir.join("s"),
        orphan: Duration::from_secs(60),
    }
}

/// In the child: pre-warm `sid` under a shim, then die without dropping or
/// sending anything, as a crashed engine does (every descriptor closes).
fn crash_after_prewarm(dir: &Path, sid: &str) -> ! {
    use claudemon::providers::claude_stream::warm;
    let settings = agent_shim::install(settings_at(dir), true);
    let mut cfg = config(sid, dir, &dir.join("counting-claude"));
    cfg.resume = Some(sid.into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let answer = warm::prewarm(store.prewarms(), "t1", cfg, warm::WARM_TTL, None)
            .await
            .unwrap();
        assert_eq!(answer, None, "held");
        assert!(settles(|| lines(&dir.join("starts")).len() == 1).await);
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1);
        if std::env::var_os(CRASH_UNMARK).is_some() {
            std::fs::remove_file(found[0].dir.join(workspacer_shim::PREWARM_FILE)).unwrap();
        }
        std::mem::forget(store);
    });
    std::process::exit(0)
}

/// Run `test` of this binary as a child engine that pre-warms in `dir` and
/// crashes; returns the pre-warmed CLI's pid.
fn crashed_engine(test: &str, dir: &Path, unmark: bool) -> String {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(CRASH_DIR, dir);
    if unmark {
        child.env(CRASH_UNMARK, "1");
    }
    let status = child.status().unwrap();
    assert!(status.success(), "the child engine pre-warmed: {status}");
    lines(&dir.join("starts"))[0].clone()
}

fn pid_alive(pid: &str) -> bool {
    let pid: i32 = pid.parse().unwrap();
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| state != 'Z' && state != 'X')
        })
        .unwrap_or(false)
}

/// The engine crashes with a pre-warm held: nothing is dropped, its
/// connection to the shim just goes. The shim finds the mark and kills the
/// CLI outright at once, long before its orphan timeout (60 s here).
#[test]
fn an_unadopted_prewarm_is_killed_by_its_shim_when_its_engine_crashes() {
    if let Some(dir) = std::env::var_os(CRASH_DIR) {
        crash_after_prewarm(Path::new(&dir), "prewarm-crash-1");
    }
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    write_counting_stub(&fx.dir);
    let began = std::time::Instant::now();
    let pid = crashed_engine(
        "an_unadopted_prewarm_is_killed_by_its_shim_when_its_engine_crashes",
        &fx.dir,
        false,
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(
            settles(|| !pid_alive(&pid) && agent_shim::discover(&fx.settings).is_empty()).await,
            "the shim killed its CLI and cleaned up"
        );
    });
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "not the orphan timeout"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !lines(&fx.dir.join("graceful")).contains(&pid),
        "killed outright, nothing written on the way out"
    );
}

/// A pre-warm whose shim did not kill it when its engine crashed (here its
/// mark is gone, as under a shim that never knew it) is still recorded as
/// a pre-warm: the next engine kills it outright instead of reattaching it.
#[test]
fn a_restarted_engine_kills_a_prewarm_its_shim_left_running() {
    if let Some(dir) = std::env::var_os(CRASH_DIR) {
        crash_after_prewarm(Path::new(&dir), "prewarm-stray-1");
    }
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    write_counting_stub(&fx.dir);
    let pid = crashed_engine(
        "a_restarted_engine_kills_a_prewarm_its_shim_left_running",
        &fx.dir,
        true,
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(pid_alive(&pid), "the shim left it running");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let found = agent_shim::discover(&fx.settings);
        assert_eq!(found.len(), 1);
        assert!(found[0].record.is_prewarm());
        // What a restarted engine's `reattach_shims` does first.
        assert!(
            agent_shim::discover_killing_prewarms(&fx.settings).is_empty(),
            "nothing to reattach"
        );
        assert!(
            settles(|| !pid_alive(&pid) && agent_shim::discover(&fx.settings).is_empty()).await,
            "killed, and its shim cleaned up"
        );
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !lines(&fx.dir.join("graceful")).contains(&pid),
        "killed outright, nothing written on the way out"
    );
}

/// Adoption that cannot be completed (`sabotage` breaks one of its two
/// steps) kills the pre-warmed CLI and the spawn starts its own: a driven
/// session is never left with a pre-warm record a later engine would kill,
/// or a mark its shim would kill it for.
fn a_failed_adoption_starts_cold(sid: &str, sabotage: fn(&Path)) {
    use claudemon::providers::claude_stream::warm;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    let settings = agent_shim::install(fx.settings.clone(), true);
    let stub = write_counting_stub(&fx.dir);
    let mut cfg = config(sid, &fx.dir, &stub);
    cfg.resume = Some(sid.into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let answer = warm::prewarm(store.prewarms(), "t1", cfg.clone(), warm::WARM_TTL, None)
            .await
            .unwrap();
        assert_eq!(answer, None);
        assert!(settles(|| lines(&fx.dir.join("starts")).len() == 1).await);
        let warmed = lines(&fx.dir.join("starts"))[0].clone();
        let found = agent_shim::discover(&settings);
        assert_eq!(found.len(), 1);
        sabotage(&found[0].dir);

        assert!(store.prewarms().claim(sid, Some("t1")));
        store.register_managed(sid, &fx.dir.to_string_lossy(), "claude");
        store.set_transport(sid, Transport::Stream);
        spawn_session(store.clone(), conv, cfg.clone());
        assert!(
            settles(|| matches!(
                store.submit_message(sid, "list the root".into()),
                MessageOutcome::Sent
            ))
            .await
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await
        );
        let starts = lines(&fx.dir.join("starts"));
        assert_eq!(starts.len(), 2, "a cold start answered");
        assert!(
            settles(|| !pid_alive(&warmed)).await,
            "the pre-warm was killed"
        );
        assert!(
            !lines(&fx.dir.join("graceful")).contains(&warmed),
            "killed outright"
        );
        // The shim outlives its CLI for as long as its cleanup takes.
        assert!(
            settles(|| agent_shim::discover(&settings).len() == 1).await,
            "only the cold start's shim"
        );
        let found = agent_shim::discover(&settings);
        assert!(!found[0].record.is_prewarm());
        assert!(!found[0].dir.join(workspacer_shim::PREWARM_FILE).exists());
        store.terminate_managed(sid);
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
    });
    agent_shim::reset();
}

#[test]
fn an_adoption_that_cannot_rewrite_the_record_kills_the_prewarm_and_starts_cold() {
    // The record is written through a temporary file; a directory there
    // makes the write fail (whoever the test runs as).
    a_failed_adoption_starts_cold("prewarm-norecord-1", |dir| {
        std::fs::create_dir(dir.join(format!("{}.tmp", workspacer_shim::ENGINE_FILE))).unwrap();
    });
}

#[test]
fn an_adoption_that_cannot_remove_the_mark_kills_the_prewarm_and_starts_cold() {
    // A mark that cannot be unlinked: a directory with something in it.
    a_failed_adoption_starts_cold("prewarm-nounmark-1", |dir| {
        let mark = dir.join(workspacer_shim::PREWARM_FILE);
        std::fs::remove_file(&mark).unwrap();
        std::fs::create_dir(&mark).unwrap();
        std::fs::write(mark.join("keep"), b"").unwrap();
    });
}

/// A shim too old to know the pre-warm mark would wind an unadopted CLI
/// down when its engine goes: a pre-warm under one is killed and refused.
#[test]
fn a_prewarm_under_a_shim_without_mark_support_is_refused() {
    use claudemon::providers::claude_stream::warm;
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(fx) = fixture() else { return };
    // The real shim, its info rewritten as an older one wrote it.
    let old = fx.dir.join("old-shim");
    std::fs::write(
        &old,
        format!(
            r#"#!/bin/sh
"{real}" "$@"; status=$?
while [ "$1" != "--dir" ]; do shift; done
sed -i 's/"prewarm": true/"prewarm": false/' "$2/shim.json"
exit $status
"#,
            real = fx.settings.bin.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut settings = fx.settings.clone();
    settings.bin = old;
    let settings = agent_shim::install(settings, true);
    let sid = "prewarm-oldshim-1";
    let stub = write_counting_stub(&fx.dir);
    let mut cfg = config(sid, &fx.dir, &stub);
    cfg.resume = Some(sid.into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = SessionStore::new();
        let answer = warm::prewarm(store.prewarms(), "t1", cfg, warm::WARM_TTL, None)
            .await
            .unwrap();
        assert_eq!(answer, Some("old-shim"));
        assert!(store.prewarms().sessions().is_empty());
        assert!(settles(|| agent_shim::discover(&settings).is_empty()).await);
        for pid in lines(&fx.dir.join("starts")) {
            assert!(settles(|| !pid_alive(&pid)).await);
            assert!(!lines(&fx.dir.join("graceful")).contains(&pid));
        }
    });
    agent_shim::reset();
}
