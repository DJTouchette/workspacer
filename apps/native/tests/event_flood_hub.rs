#![cfg(all(unix, feature = "rust-hub"))]
//! Forty agents streaming at full speed through the owned Rust hub, faster
//! than this app's view can follow. The backend and the agents must carry on,
//! and the view must end up right. Fake `claude` CLIs; no model is called.
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use wks_native::{
    controller::{Command, Controller, NewSession, View},
    embedded::{EmbeddedBackend, Mode, RustOptions, Status},
};

const AGENTS: usize = 40;
const STEPS: u64 = 1500;

/// Writes a whole turn of 1,500 steps ahead of time, waits for the gate file,
/// then pours it down the pipe. Leaves a file behind when it is all taken.
const AGENT: &str = r#"
import json, os, sys, time
args = sys.argv[1:]
session = args[args.index("--session-id") + 1]
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
def say(*values):
    sys.stdout.write("".join(json.dumps(value) + "\n" for value in values))
    sys.stdout.flush()
def stream(event):
    return {"type": "stream_event", "event": event}
def step(n, text):
    return [
        stream({"type": "message_start", "message": {"id": "m%d" % n}}),
        stream({"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}}),
        {"type": "assistant", "message": {"id": "m%d" % n, "role": "assistant", "model": "claude-sonnet-4-6",
         "content": [{"type": "text", "text": text}, {"type": "tool_use", "id": "t%d" % n, "name": "Bash", "input": {"command": "echo %d" % n}}],
         "usage": {"input_tokens": n, "output_tokens": n}}},
        {"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t%d" % n, "content": "ok"}]}},
    ]
turn = [value for n in range(STEPS) for value in step(n, "step %d " % n + "x" * 200)]
turn += [
    stream({"type": "message_start", "message": {"id": "last"}}),
    stream({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "the last word"}}),
    {"type": "result", "subtype": "success", "is_error": False, "total_cost_usd": 0,
     "usage": {"input_tokens": 1, "output_tokens": 1}, "modelUsage": {"claude-sonnet-4-6": {"contextWindow": 200000}}},
]
turn = "".join(json.dumps(value) + "\n" for value in turn)
say({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6", "tools": [], "mcp_servers": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        say({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})
    if frame.get("type") != "user":
        continue
    while not os.path.exists(os.path.join(root, "gate")):
        time.sleep(0.02)
    sys.stdout.write(turn)
    sys.stdout.flush()
    open(os.path.join(root, "finished", session), "w").close()
"#;

async fn until(
    controller: &Controller,
    status: &tokio::sync::watch::Receiver<Status>,
    phase: &str,
    within: Duration,
    mut done: impl FnMut(&View) -> bool,
) -> Arc<View> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let view: Arc<View> = controller.views.borrow().clone();
        assert!(
            matches!(*status.borrow(), Status::Ready(_)),
            "the backend stopped ({phase}): {:?}; notice: {}",
            *status.borrow(),
            view.shell.notice
        );
        if done(&view) {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out: {phase}; notice: {}; sessions (busy, tools): {:?}; last row {:?}",
            view.shell.notice,
            view.sessions
                .roster
                .iter()
                .map(|s| (s.busy(), s.telemetry.tool_calls))
                .collect::<Vec<_>>(),
            view.conversation.transcript.rows.back(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn fake(path: &Path, source: &str) {
    use std::os::unix::fs::PermissionsExt;
    let python = std::process::Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap();
    std::fs::write(path, format!("#!{}\n{source}", python.trim())).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forty_streaming_agents_never_stop_the_backend_and_the_view_ends_up_right() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-flood-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for dir in ["bin", "project", "home", "finished", "state/config"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    fake(
        &root.join("bin/claude"),
        &AGENT.replace("STEPS", &STEPS.to_string()),
    );
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    options.usage_poll_on_boot = Some(false);
    std::fs::write(
        options.config_dir.join("config.yaml"),
        json!({"agents": {"binaries": {"claude": root.join("bin/claude")},
                          "autoTitle": {"enabled": false}},
               "claude": {"transport": "stream"}})
        .to_string(),
    )
    .unwrap();
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(60), host.ready())
        .await
        .unwrap()
        .unwrap();
    let (controller, status) = (host.controller(), host.status());
    let short = Duration::from_secs(60);
    until(&controller, &status, "connected", short, |v| {
        v.shell.connected
    })
    .await;

    let mut agents = BTreeSet::new();
    for n in 0..AGENTS {
        controller
            .command(Command::Create(NewSession {
                provider: "claude".into(),
                cwd: root.join("project").display().to_string(),
                label: format!("agent {n}"),
                message: "go".into(),
                ..Default::default()
            }))
            .unwrap();
        let view = until(&controller, &status, "a launch", short, |v| {
            v.launch
                .spawn_receipt
                .as_ref()
                .is_some_and(|r| r.session.as_ref().is_none_or(|id| !agents.contains(id)))
        })
        .await;
        let receipt = view.launch.spawn_receipt.clone().unwrap();
        assert!(receipt.error.is_none(), "{:?}", receipt.error);
        agents.insert(receipt.session.unwrap());
    }
    // A machine as busy as forty real agents and a window drawing them make
    // it: with the processors to itself the hub keeps up, and nothing is lost.
    let busy = Arc::new(AtomicBool::new(true));
    let threads = 3 * std::thread::available_parallelism().map_or(4, |n| n.get());
    for _ in 0..threads {
        let busy = busy.clone();
        std::thread::spawn(move || {
            while busy.load(Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        });
    }
    std::fs::write(root.join("gate"), "").unwrap();

    // Every agent gets to its end, with the backend up all along.
    let long = Duration::from_secs(240);
    until(&controller, &status, "the agents finishing", long, |_| {
        // Someone is using the app meanwhile: it asks the busy hub things.
        let _ = controller.command(Command::Refresh);
        std::fs::read_dir(root.join("finished")).unwrap().count() == AGENTS
    })
    .await;
    busy.store(false, Ordering::Relaxed);
    // And the view catches up with what they came to.
    let started = std::time::Instant::now();
    until(&controller, &status, "the view catching up", short, |v| {
        v.shell.connected
            && agents.iter().all(|id| {
                v.sessions
                    .roster
                    .iter()
                    .any(|s| s.id == *id && !s.busy() && s.telemetry.tool_calls == Some(STEPS))
            })
            && v.conversation
                .transcript
                .rows
                .iter()
                .any(|row| format!("{row:?}").contains("the last word"))
    })
    .await;
    eprintln!("caught up {:?} after the last agent", started.elapsed());
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
