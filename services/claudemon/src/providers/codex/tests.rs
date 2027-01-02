use super::*;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use workspacer_kernel::CodexAccess;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::protocol::Signal;
use crate::providers::SpawnExtras;
use crate::providers::{AgentUpdate, Facade, UsageAcc};
use crate::session::conversation::ConversationItem;
use crate::session::state::{Pending, SessionMode, SubagentStatus};
use crate::session::{ConversationStore, Delivery, ManagedAnswer, ManagedDecision, SessionStore};
use crate::wrapper::pty;

// This subprocess alone becomes a subreaper. Never alter the daemon or the
// parallel test runner's process adoption policy, and never select live PIDs.
#[cfg(target_os = "linux")]
#[test]
fn direct_child_cleanup_gap_fixture() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "providers::codex::tests::owned_process_fixture_worker",
            "--nocapture",
        ])
        .env("WKS_CODEX_FIXTURE", "baseline")
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn owned_group_cleanup_fixture() {
    for mode in [
        "group",
        "child_exit",
        "unreaped_descendant",
        "driver_child_exit",
        "driver_cleanup_failure",
    ] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::codex::tests::owned_process_fixture_worker",
                "--nocapture",
            ])
            .env("WKS_CODEX_FIXTURE", mode)
            .status()
            .unwrap();
        assert!(status.success(), "fixture mode {mode}");
    }
}

#[cfg(target_os = "linux")]
async fn reap_fixture_descendant(pid: i32) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut status = 0;
        let result = unsafe { nix::libc::waitpid(pid, &mut status, nix::libc::WNOHANG) };
        if result == pid {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "fixture descendant not reaped"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[cfg(target_os = "linux")]
async fn fake_process_tree() -> (OwnedAppServer, i32) {
    let mut command = Command::new("python3");
    command.args([
        "-c",
        r#"
import os, signal, time
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(r)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.write(w, b'ready')
    os.close(w)
    while True: time.sleep(60)
os.close(w)
os.read(r, 5)
os.close(r)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
print(pid, flush=True)
while True: time.sleep(60)
"#,
    ]);
    command
        .process_group(0)
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child =
        OwnedAppServer::spawn(&mut command, &DriverEvidence::new("fixture", 1)).unwrap();
    let mut lines = BufReader::new(child.child.stdout.take().unwrap()).lines();
    let pid = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    (child, pid)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn owned_process_fixture_worker() {
    let Ok(mode) = std::env::var("WKS_CODEX_FIXTURE") else {
        return;
    };
    use nix::{
        libc,
        sys::signal::{kill, Signal},
        unistd::Pid,
    };
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    if mode == "driver_child_exit" {
        fake_driver_case("child_exit", DriverExit::ChildExited).await;
        return;
    }
    if mode == "driver_cleanup_failure" {
        fake_driver_case("cleanup_failure", DriverExit::WebsocketClose).await;
        return;
    }
    let (mut child, descendant) = fake_process_tree().await;
    if mode != "baseline" {
        let (mut successor, successor_descendant) = fake_process_tree().await;
        let (mut idle, idle_descendant) = fake_process_tree().await;
        let store = SessionStore::new();
        store.register_managed("fixture", "/fixture", "codex");
        let first = store.claim_generation("fixture");
        let second = store.claim_generation("fixture");
        assert!(second > first);
        if mode == "child_exit" {
            child.child.start_kill().unwrap();
            child.exited().await.unwrap(); // WNOWAIT must keep the group anchor reserved.
        }
        let expected_cleanup = if mode == "unreaped_descendant" {
            // A zombie is still a group member: do not report tree success
            // until the OS/adopting parent actually reaps it.
            let outcome = child.cleanup().await;
            assert_eq!(outcome, CleanupOutcome::GroupStillPresent);
            assert!(outcome.failed());
            reap_fixture_descendant(descendant).await;
            outcome
        } else {
            let reaper = tokio::spawn(reap_fixture_descendant(descendant));
            let outcome = child.cleanup().await;
            reaper.await.unwrap();
            assert_eq!(outcome, CleanupOutcome::GroupGone);
            outcome
        };
        assert_eq!(
            child.cleanup().await,
            expected_cleanup,
            "idempotent cleanup"
        );
        let mut evidence = DriverEvidence::new("fixture", first);
        let conv = ConversationStore::new();
        let mut events = store.subscribe();
        finish_driver(&store, &conv, &mut evidence);
        assert!(
            events.try_recv().is_err(),
            "old generation cannot end successor"
        );
        assert_eq!(store.get("fixture").unwrap().mode, SessionMode::Input);
        assert!(
            !successor.has_exited().unwrap(),
            "successor process must survive"
        );
        assert!(
            !idle.has_exited().unwrap(),
            "healthy idle process must survive"
        );
        for (owner, pid) in [
            (&mut successor, successor_descendant),
            (&mut idle, idle_descendant),
        ] {
            let reaper = tokio::spawn(reap_fixture_descendant(pid));
            assert_eq!(owner.cleanup().await, CleanupOutcome::GroupGone);
            reaper.await.unwrap();
        }
        eprintln!(
                "{mode}: owned child and descendant reaped; successor and idle survived; repeated cleanup harmless"
            );
        return;
    }
    child.child.start_kill().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), child.child.wait())
        .await
        .unwrap()
        .unwrap();
    child.signal_pending = false; // baseline deliberately released its PID already
    let survived = kill(Pid::from_raw(descendant), None).is_ok();
    // Always clean and reap the exact fixture descendant, even if the proof fails.
    kill(Pid::from_raw(descendant), Signal::SIGKILL).unwrap();
    let mut status = 0;
    assert_eq!(
        unsafe { libc::waitpid(descendant, &mut status, 0) },
        descendant
    );
    assert!(
        survived,
        "direct-child kill must demonstrate the existing descendant gap"
    );
    eprintln!(
            "baseline: direct child reaped; owned descendant survived; fixture descendant then killed and reaped"
        );
}

#[cfg(unix)]
struct FakeAppServer {
    dir: std::path::PathBuf,
    bin: String,
    extras: SpawnExtras,
}

#[cfg(unix)]
impl FakeAppServer {
    fn new(mode: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        // Ignored worktree directory, never the real Codex home or /tmp.
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("codex-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-codex");
        std::fs::write(&bin, r#"#!/usr/bin/env python3
import base64, hashlib, http.server, json, os, struct, sys, time
mode = os.environ['WKS_FAKE_MODE']
port = int(sys.argv[sys.argv.index('--listen') + 1].rsplit(':', 1)[1])
if mode == 'startup_exit': sys.exit(7)
class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == '/readyz':
            if mode == 'readiness': time.sleep(30)
            self.send_response(200)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if mode == 'connect':
            self.send_response(403)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        key = self.headers['Sec-WebSocket-Key']
        digest = hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()
        self.send_response(101)
        self.send_header('Upgrade', 'websocket')
        self.send_header('Connection', 'Upgrade')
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
        if mode == 'steer_turn':
            # Steering, a blocking question, and delivery "now" — the
            # turn/steer precondition is checked like the real app-server.
            send({'id': 2, 'result': {}})
            log = open(os.environ['WKS_FAKE_DIR'] + '/requests', 'a')
            n = 0
            active = None
            while True:
                text = recv()
                if text is None: return
                for line in text.split('\n'):
                    if not line.strip(): continue
                    msg = json.loads(line)
                    log.write(line + '\n'); log.flush()
                    method = msg.get('method')
                    if method == 'turn/start':
                        n += 1
                        active = {'id': 'turn-%d' % n, 'items': [], 'status': 'inProgress'}
                        send({'id': msg['id'], 'result': {'turn': active}})
                        send({'method': 'turn/started', 'params': {'threadId': 'fixture-thread', 'turn': active}})
                        if n == 1:
                            send({'id': 900, 'method': 'item/tool/requestUserInput', 'params': {
                                'threadId': 'fixture-thread', 'turnId': active['id'], 'itemId': 'q', 'isBlocking': True,
                                'questions': [{'id': 'pick', 'header': 'Pick', 'question': 'Which?', 'isOther': False,
                                               'isSecret': False, 'options': [{'label': 'A', 'description': ''}, {'label': 'B', 'description': ''}]}]}})
                    elif method == 'turn/steer':
                        p = msg.get('params') or {}
                        if active and p.get('expectedTurnId') == active['id']:
                            send({'id': msg['id'], 'result': {'turnId': active['id']}})
                        else:
                            send({'id': msg['id'], 'error': {'code': -32600, 'message': 'no active turn to steer'}})
                    elif method == 'turn/interrupt':
                        send({'id': msg['id'], 'result': {}})
                        send({'method': 'turn/completed', 'params': {'threadId': 'fixture-thread', 'turn': dict(active, status='interrupted')}})
                        active = None
                    elif msg.get('id') == 900 and 'result' in msg:
                        send({'method': 'serverRequest/resolved', 'params': {'threadId': 'fixture-thread', 'requestId': 900}})
        if mode in ('interrupt_turn', 'interrupt_held'):
            # Codex 0.159's TurnInterruptParams require threadId AND turnId;
            # anything else is refused exactly like the real app-server.
            send({'id': 2, 'result': {}})
            log = open(os.environ['WKS_FAKE_DIR'] + '/requests', 'a')
            turn = {'id': 'turn-7', 'items': [], 'status': 'inProgress'}
            while True:
                text = recv()
                if text is None: return
                for line in text.split('\n'):
                    if not line.strip(): continue
                    msg = json.loads(line)
                    log.write(line + '\n'); log.flush()
                    method = msg.get('method')
                    if method == 'turn/start':
                        if mode == 'interrupt_turn':
                            send({'id': msg['id'], 'result': {'turn': turn}})
                        else:
                            # The turn's id arrives late: the test interrupts
                            # inside this gap, so the driver has to hold it.
                            send({'id': msg['id'], 'result': {}})
                            time.sleep(.6)
                        send({'method': 'turn/started', 'params': {'threadId': 'fixture-thread', 'turn': turn}})
                    elif method == 'turn/interrupt':
                        params = msg.get('params') or {}
                        if params.get('threadId') != 'fixture-thread' or params.get('turnId') != 'turn-7':
                            send({'id': msg['id'], 'error': {'code': -32602, 'message': 'Invalid request: missing field `turnId`'}})
                            continue
                        send({'id': msg['id'], 'result': {}})
                        send({'method': 'turn/completed', 'params': {'threadId': 'fixture-thread', 'turn': dict(turn, status='interrupted')}})
        # Resume id is preseeded by the test: no real thread sidecar is written.
        send({'id': 2, 'result': {}})
        send({'method': 'turn/started', 'params': {}})
        send({'method': 'thread/started', 'params': {'thread': {'id': 'child', 'parentThreadId': 'fixture-thread'}}})
        send({'method': 'item/completed', 'params': {'item': {'id': 'activity', 'type': 'subAgentActivity', 'agentThreadId': 'child', 'kind': 'completed'}}})
        send({'method': 'turn/completed', 'params': {'turn': {'status': 'completed'}}})
        # Give the client's writer time to drain handshake traffic so the
        # close/error fixture tests the read arm, not a competing write failure.
        time.sleep(.15)
        if mode in ('child_exit', 'cleanup_failure'):
            pid = os.fork()
            if pid == 0:
                while True: time.sleep(60)
            with open(os.environ['WKS_FAKE_DIR'] + '/descendant', 'w') as f: f.write(str(pid))
            if mode == 'child_exit': os._exit(7)
        if mode in ('close', 'cleanup_failure'): self.connection.sendall(b'\x88\x00'); time.sleep(30)
        if mode == 'read_error': self.connection.sendall(b'\x83\x00'); time.sleep(30)
        while True:
            if not self.connection.recv(4096): return
http.server.HTTPServer(('127.0.0.1', port), Server).serve_forever()
"#).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut extras = SpawnExtras::default();
        extras.env.insert("WKS_FAKE_MODE".into(), mode.into());
        extras
            .env
            .insert("WKS_FAKE_DIR".into(), dir.to_string_lossy().into_owned());
        Self {
            dir,
            bin: bin.to_string_lossy().into_owned(),
            extras,
        }
    }
}

#[cfg(unix)]
impl Drop for FakeAppServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fake_appserver_startup_reasons_and_cleanup() {
    for (mode, reason) in [
        ("startup_exit", DriverExit::ChildExited),
        ("readiness", DriverExit::ReadinessFailed),
        ("connect", DriverExit::ConnectFailed),
        ("missing", DriverExit::SpawnFailed),
    ] {
        let fake = FakeAppServer::new(mode);
        let mut evidence = DriverEvidence::new("startup-fixture", 42);
        let bin = if mode == "missing" {
            "/no-such-codex-fixture"
        } else {
            &fake.bin
        };
        let result = start_appserver(
            "startup-fixture",
            fake.dir.to_str().unwrap(),
            bin,
            &Facade::default(),
            None,
            &fake.extras,
            None,
            &mut evidence,
        )
        .await;
        assert!(result.is_err(), "{mode}");
        assert_eq!(evidence.reason, reason, "{mode}");
        assert_eq!(
            evidence.cleanup,
            if mode == "missing" {
                CleanupOutcome::NotSpawned
            } else {
                CleanupOutcome::GroupGone
            }
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fake_appserver_driver_reasons_idle_and_single_end() {
    for (mode, expected) in [
        ("close", DriverExit::WebsocketClose),
        ("read_error", DriverExit::WebsocketReadFailed),
        ("input", DriverExit::InputClosed),
        ("decision", DriverExit::DecisionClosed),
        ("interrupt", DriverExit::InterruptClosed),
        ("model", DriverExit::ModelClosed),
        ("successor", DriverExit::InputClosed),
    ] {
        fake_driver_case(mode, expected).await;
    }
}

/// End to end through `run_session`: a blocking `requestUserInput` is
/// answered through the store's `/answer` route, a send during the turn
/// steers it (never a second `turn/start`), and a `delivery: "now"` send
/// interrupts the turn and becomes the next one.
#[cfg(unix)]
#[tokio::test]
async fn codex_turn_steers_answers_questions_and_delivers_now() {
    let fake = FakeAppServer::new("steer_turn");
    let log = fake.dir.join("requests");
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "steer-fixture";
    store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
    let generation = store.claim_generation(sid);
    let (task_store, task_conv) = (store.clone(), conv.clone());
    let dir = fake.dir.to_str().unwrap().to_owned();
    let (bin, extras) = (fake.bin.clone(), fake.extras.clone());
    let task = tokio::spawn(async move {
        let mut evidence = DriverEvidence::new(sid, generation);
        let _ = run_session(
            &task_store,
            &task_conv,
            sid,
            &dir,
            None,
            None,
            None,
            &bin,
            CodexAccess::Ask,
            true,
            Some("fixture-thread".into()),
            None,
            &Facade::default(),
            &extras,
            &mut evidence,
            None,
        )
        .await;
    });
    let sent = || -> Vec<Value> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    };
    let calls = |method: &str| -> Vec<Value> {
        sent()
            .into_iter()
            .filter(|v| v["method"] == method)
            .collect()
    };
    async fn until(mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..500 {
            if done() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        done()
    }
    assert!(
        until(|| matches!(
            store.submit_message(sid, "first".into()),
            crate::session::store::MessageOutcome::Sent
        ))
        .await
    );
    assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Question).await);
    assert!(store.submit_managed_answer(
        sid,
        ManagedAnswer {
            option: None,
            text: None,
            answers: Some(vec!["2".into()]),
            answer_kinds: None,
            request_id: None,
        },
    ));
    assert!(until(|| sent().iter().any(|v| v["id"] == json!(900))).await);
    let reply = sent().into_iter().find(|v| v["id"] == json!(900)).unwrap();
    assert_eq!(
        reply["result"],
        json!({ "answers": { "pick": { "answers": ["B"] } } })
    );
    assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Responding).await);

    store.submit_message(sid, "also this".into());
    assert!(until(|| !calls("turn/steer").is_empty()).await);
    let steer = &calls("turn/steer")[0];
    assert_eq!(steer["params"]["expectedTurnId"], "turn-1");
    assert_eq!(steer["params"]["input"][0]["text"], "also this");
    assert_eq!(calls("turn/start").len(), 1, "a steer, not a second turn");

    store.submit_message_with(sid, "now!".into(), Delivery::Now);
    assert!(until(|| calls("turn/start").len() == 2).await);
    assert_eq!(calls("turn/interrupt")[0]["params"]["turnId"], "turn-1");
    assert_eq!(calls("turn/start")[1]["params"]["input"][0]["text"], "now!");
    // Every message landed in the conversation, in order.
    let users: Vec<String> = conv
        .snapshot(sid)
        .unwrap()
        .1
        .into_iter()
        .filter_map(|i| match i {
            ConversationItem::UserMessage {
                text, timestamp, ..
            } => {
                assert!(timestamp.is_some(), "{text:?} says when it was sent");
                Some(text)
            }
            _ => None,
        })
        .collect();
    assert_eq!(users, ["first", "also this", "now!"]);
    store.terminate_managed(sid);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
}

/// Stop on a running Codex turn reaches the app-server as a
/// `turn/interrupt` naming the turn, and the turn actually ends. The fake
/// refuses a request without `turnId`, as Codex 0.159 does.
#[cfg(unix)]
#[tokio::test]
async fn interrupt_stops_the_running_codex_turn() {
    for mode in ["interrupt_turn", "interrupt_held"] {
        let fake = FakeAppServer::new(mode);
        let log = fake.dir.join("requests");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "interrupt-fixture";
        store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
        let generation = store.claim_generation(sid);
        let (task_store, task_conv) = (store.clone(), conv.clone());
        let dir = fake.dir.to_str().unwrap().to_owned();
        let (bin, extras) = (fake.bin.clone(), fake.extras.clone());
        let task = tokio::spawn(async move {
            let mut evidence = DriverEvidence::new(sid, generation);
            let _ = run_session(
                &task_store,
                &task_conv,
                sid,
                &dir,
                None,
                None,
                None,
                &bin,
                CodexAccess::Ask,
                true,
                Some("fixture-thread".into()),
                None,
                &Facade::default(),
                &extras,
                &mut evidence,
                None,
            )
            .await;
        });
        let requests = || std::fs::read_to_string(&log).unwrap_or_default();
        // Sendable once the driver registers its channels.
        let mut sent = false;
        for _ in 0..500 {
            if matches!(
                store.submit_message(sid, "long task".into()),
                crate::session::store::MessageOutcome::Sent
            ) {
                sent = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(sent, "{mode}: message accepted");
        let started_turn = || requests().contains("\"turn/start\"");
        for _ in 0..500 {
            if started_turn() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(started_turn(), "{mode}: turn/start sent");
        if mode == "interrupt_turn" {
            for _ in 0..500 {
                if store.get(sid).unwrap().mode == SessionMode::Responding {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
        assert!(store.interrupt_managed(sid), "{mode}: interrupt routed");
        for _ in 0..500 {
            if requests().contains("\"turn/interrupt\"")
                && store.get(sid).unwrap().mode == SessionMode::Input
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let sent: Vec<Value> = requests()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["method"] == "turn/interrupt")
            .collect();
        assert_eq!(sent.len(), 1, "{mode}: one interrupt, {sent:?}");
        assert_eq!(
            sent[0]["params"],
            json!({"threadId":"fixture-thread","turnId":"turn-7"}),
            "{mode}"
        );
        assert_eq!(
            store.get(sid).unwrap().mode,
            SessionMode::Input,
            "{mode}: the interrupted turn ended"
        );
        store.terminate_managed(sid);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
    }
}

#[cfg(unix)]
async fn fake_driver_case(mode: &str, expected: DriverExit) {
    let fake = FakeAppServer::new(mode);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "driver-fixture";
    store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
    let generation = store.claim_generation(sid);
    let mut events = store.subscribe();
    let task_store = store.clone();
    let task_conv = conv.clone();
    #[cfg(target_os = "linux")]
    let descendant_path = fake.dir.join("descendant");
    let task = tokio::spawn(async move {
        let mut evidence = DriverEvidence::new(sid, generation);
        let result = run_session(
            &task_store,
            &task_conv,
            sid,
            fake.dir.to_str().unwrap(),
            None,
            None,
            None,
            &fake.bin,
            CodexAccess::Ask,
            true,
            Some("fixture-thread".into()),
            None,
            &Facade::default(),
            &fake.extras,
            &mut evidence,
            None,
        )
        .await;
        finish_driver(&task_store, &task_conv, &mut evidence);
        (result, evidence)
    });
    #[cfg(target_os = "linux")]
    let reaper = if matches!(mode, "child_exit" | "cleanup_failure") {
        let path = descendant_path;
        let delayed = mode == "cleanup_failure";
        Some(tokio::spawn(async move {
            let pid = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        if let Ok(pid) = raw.parse::<i32>() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            if delayed {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
            reap_fixture_descendant(pid).await;
        }))
    } else {
        None
    };
    if matches!(
        mode,
        "input" | "decision" | "interrupt" | "model" | "successor"
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let state = store.get(sid).unwrap();
                if state.mode == SessionMode::Input
                    && state
                        .subagents
                        .iter()
                        .any(|s| s.status == SubagentStatus::Complete)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fake completion notifications applied");
        assert!(
            !task.is_finished(),
            "turn and child completion keep app-server idle"
        );
        while let Ok(event) = events.try_recv() {
            assert_ne!(
                event.event, "SessionEnd",
                "completion is not root termination"
            );
        }
        // Replace ONE sender; the old receiver must report precisely
        // that channel. Retain successor senders in the store.
        if mode == "successor" {
            store.claim_generation(sid);
            store.register_managed(sid, "/fixture-successor", "codex");
        }
        match mode {
            "input" | "successor" => {
                let (tx, _rx) = mpsc::unbounded_channel();
                store.register_managed_input(sid, tx);
            }
            "decision" => {
                let (tx, _rx) = mpsc::unbounded_channel();
                store.register_managed_decision(sid, tx);
            }
            "interrupt" => {
                let (tx, _rx) = mpsc::unbounded_channel();
                store.register_managed_interrupt(sid, tx);
            }
            "model" => {
                let (tx, _rx) = mpsc::unbounded_channel();
                store.register_managed_model_switch(sid, tx);
            }
            _ => unreachable!(),
        }
    }
    let (result, evidence) = tokio::time::timeout(std::time::Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.reason, expected, "{mode}");
    if mode == "child_exit" {
        assert_eq!(evidence.exit_status.unwrap().code(), Some(7));
    }
    assert_eq!(evidence.session, sid);
    assert_eq!(evidence.generation, generation);
    assert!(evidence.pid.is_some());
    #[cfg(target_os = "linux")]
    if let Some(reaper) = reaper {
        reaper.await.unwrap();
    }
    assert_eq!(
        evidence.cleanup,
        if mode == "cleanup_failure" {
            CleanupOutcome::GroupStillPresent
        } else {
            CleanupOutcome::GroupGone
        }
    );
    assert_eq!(
        result.is_err(),
        matches!(mode, "read_error" | "cleanup_failure" | "child_exit")
    );
    assert_eq!(
        evidence.records,
        ["appserver_started", "appserver_terminal", "driver_terminal"]
    );
    assert!(!store.deregister_managed(sid, generation));
    let mut ends = 0;
    while let Ok(event) = events.try_recv() {
        if event.event == "SessionEnd" {
            ends += 1;
        }
    }
    assert_eq!(
        ends,
        usize::from(mode != "successor"),
        "owned end only for {mode}"
    );
    if mode == "successor" {
        assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
        assert!(store.is_managed(sid));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn superseded_startup_cleans_its_child_before_registering_channels() {
    let fake = FakeAppServer::new("idle");
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "superseded-startup";
    store.register_managed(sid, "/fixture", "codex");
    let first = store.claim_generation(sid);
    let second = store.claim_generation(sid);
    let (tx, mut rx) = mpsc::unbounded_channel();
    store.register_managed_input(sid, tx);
    conv.push(
        sid,
        vec![ConversationItem::AssistantText {
            text: "successor".into(),
            message_id: None,
            timestamp: None,
            error: None,
        }],
    );
    let mut events = store.subscribe();
    let mut evidence = DriverEvidence::new(sid, first);
    run_session(
        &store,
        &conv,
        sid,
        fake.dir.to_str().unwrap(),
        None,
        None,
        None,
        &fake.bin,
        CodexAccess::Ask,
        true,
        Some("fixture-thread".into()),
        None,
        &Facade::default(),
        &fake.extras,
        &mut evidence,
        None,
    )
    .await
    .unwrap();
    finish_driver(&store, &conv, &mut evidence);
    assert_eq!(evidence.reason, DriverExit::Superseded);
    assert_eq!(evidence.cleanup, CleanupOutcome::GroupGone);
    assert!(store.owns_generation(sid, second));
    assert!(events.try_recv().is_err());
    store.submit_message(sid, "successor message".into());
    assert_eq!(rx.try_recv().unwrap(), "successor message");
    assert!(
        conv.snapshot(sid).is_some(),
        "successor conversation survives"
    );
    assert_eq!(
        evidence.records,
        ["appserver_started", "appserver_terminal", "driver_terminal"]
    );
}

// Supersede at the old check/registration boundary, after app-server
// startup (or failure), rather than before run_session even starts.
#[cfg(unix)]
#[tokio::test]
async fn generation_registration_race_preserves_successor() {
    for (fallback, headless) in [(false, true), (false, false), (true, true), (true, false)] {
        let fake = FakeAppServer::new("idle");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "registration-race";
        let first = store.claim_generation_with(sid, |_| {
            store.register_managed(sid, "/fixture", "codex");
            1
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (dtx, mut drx) = mpsc::unbounded_channel();
        let (mtx, mut mrx) = mpsc::unbounded_channel();
        let (itx, mut irx) = mpsc::unbounded_channel();
        let yolo = Arc::new(AtomicBool::new(false));
        let successor_pty = super::super::spawn_attach_pty(
            &store,
            sid,
            &["/bin/sleep".into(), "60".into()],
            "/",
            &Default::default(),
        )
        .unwrap();
        let hook_store = store.clone();
        let hook_conv = conv.clone();
        let hook_yolo = yolo.clone();
        let hook_pty = successor_pty.clone();
        let mut evidence = DriverEvidence::new(sid, first);
        evidence.registration_hook = Some(Box::new(move || {
            assert!(
                hook_store.owns_generation(sid, first),
                "old precheck passes"
            );
            hook_store.claim_generation_with(sid, |_| {
                hook_store.register_managed(sid, "/successor", "codex");
                hook_store.set_transport(sid, crate::session::state::Transport::Stream);
                hook_store.register_managed_input(sid, tx);
                hook_store.register_managed_decision(sid, dtx);
                hook_store.register_managed_model_switch(sid, mtx);
                hook_store.register_managed_interrupt(sid, itx);
                hook_store.register_managed_yolo(sid, hook_yolo, false);
                hook_store.register_pty(sid, hook_pty);
                hook_conv.push(
                    sid,
                    vec![ConversationItem::AssistantText {
                        text: "successor history".into(),
                        message_id: None,
                        timestamp: None,
                        error: None,
                    }],
                );
            });
        }));
        let mut events = store.subscribe();
        run_session(
            &store,
            &conv,
            sid,
            fake.dir.to_str().unwrap(),
            None,
            None,
            None,
            if fallback {
                "/missing-codex-fixture"
            } else {
                &fake.bin
            },
            CodexAccess::Ask,
            headless,
            Some("fixture-thread".into()),
            None,
            &Facade::default(),
            &fake.extras,
            &mut evidence,
            None,
        )
        .await
        .unwrap();
        assert!(
            evidence.registration_hook.is_none(),
            "race boundary exercised"
        );
        finish_driver(&store, &conv, &mut evidence);
        finish_driver(&store, &conv, &mut evidence);
        assert_eq!(
            evidence.cleanup,
            if fallback {
                CleanupOutcome::NotSpawned
            } else {
                CleanupOutcome::GroupGone
            }
        );
        assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
        assert_eq!(
            store.get(sid).unwrap().transport,
            crate::session::state::Transport::Stream
        );
        assert!(Arc::ptr_eq(&store.pty_handle(sid).unwrap(), &successor_pty));
        assert!(store.wrapper(sid).is_some());
        assert!(
            !pty::has_exited(&successor_pty),
            "old cleanup spares successor PTY"
        );
        store.submit_message(sid, "successor input".into());
        assert_eq!(rx.try_recv().unwrap(), "successor input");
        assert!(store.submit_managed_decision(sid, true));
        assert!(drx.try_recv().unwrap().approve);
        store
            .set_managed_model(
                sid,
                crate::session::ModelSwitch {
                    model: Some("fixture-model".into()),
                    effort: None,
                },
            )
            .unwrap();
        assert_eq!(
            mrx.try_recv().unwrap().model.as_deref(),
            Some("fixture-model")
        );
        assert!(store.interrupt_managed(sid));
        irx.try_recv().unwrap();
        store.set_managed_permission_mode(sid, "yolo").unwrap();
        assert!(yolo.load(Ordering::Relaxed));
        assert_eq!(
            conv.snapshot(sid).unwrap().1.len(),
            1,
            "no stale notice/history deletion"
        );
        while let Ok(event) = events.try_recv() {
            assert_ne!(event.event, "SessionEnd");
        }
        let _ = pty::signal_child(&successor_pty, Signal::Sigkill);
        store.reap_pty_owned(sid, &successor_pty);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn generation_owned_fallback_still_registers_and_ends_once() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "owned-fallback";
    store.register_managed(sid, "/", "codex");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    let generation = store.claim_generation(sid);
    let mut evidence = DriverEvidence::new(sid, generation);
    let mut events = store.subscribe();
    // The fixture executable exits normally even with Codex config args.
    run_rollout_fallback(
        &store,
        &conv,
        sid,
        "/",
        None,
        None,
        None,
        "/bin/true",
        CodexAccess::Ask,
        &Facade::default(),
        &SpawnExtras::default(),
        None,
        Vec::new(),
        true,
        &mut evidence,
        None,
    )
    .await
    .unwrap();
    assert_eq!(evidence.reason, DriverExit::TuiExited);
    assert_eq!(
        store.get(sid).unwrap().transport,
        crate::session::state::Transport::Pty
    );
    assert!(store.is_managed(sid));
    assert!(store.wrapper(sid).is_some());
    assert_eq!(conv.snapshot(sid).unwrap().1.len(), 1);
    finish_driver(&store, &conv, &mut evidence);
    finish_driver(&store, &conv, &mut evidence);
    let mut ends = 0;
    while let Ok(event) = events.try_recv() {
        ends += usize::from(event.event == "SessionEnd");
    }
    assert_eq!(ends, 1);
}

#[tokio::test]
async fn websocket_writer_failure_is_observable_without_a_read_event() {
    let sink = futures_util::sink::unfold((), |(), _message: Message| async {
        Err::<(), _>(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "fixture",
        ))
    });
    let (tx, rx) = mpsc::unbounded_channel();
    tx.send(json!({"method": "initialize"})).unwrap();
    let reason = write_rpc(Box::pin(sink), rx, Default::default()).await;
    assert_eq!(reason, DriverExit::WebsocketWriteFailed);
    // Retaining the producer proves a write failure alone wakes the owner.
    assert!(tx.is_closed());

    let sink = futures_util::sink::drain::<Message>();
    let (tx, rx) = mpsc::unbounded_channel();
    drop(tx);
    assert_eq!(
        write_rpc(sink, rx, Default::default()).await,
        DriverExit::OutboundClosed
    );
}

#[test]
fn pending_switch_is_flushed_once_subscribed() {
    use crate::session::ModelSwitch;
    // Emulate the queue-and-apply path: a switch stashed before join is sent
    // as a thread/settings/update the moment we subscribe.
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let mut pending: Option<ModelSwitch> = Some(ModelSwitch {
        model: Some("gpt-5.5-codex".into()),
        effort: Some("high".into()),
    });
    let mut req_id: u64 = 5;
    let thread_id = Some("t1".to_string());
    if let (Some(sw), Some(tid)) = (pending.take(), thread_id.as_deref()) {
        send_model_switch(&tx, &mut req_id, tid, &sw, &mut TurnInput::default());
    }
    assert!(pending.is_none());
    let sent = rx
        .try_recv()
        .expect("a settings update should have been queued");
    assert_eq!(sent["method"], "thread/settings/update");
    assert_eq!(sent["id"], json!(6));
    assert_eq!(sent["params"]["threadId"], "t1");
    assert_eq!(sent["params"]["model"], "gpt-5.5-codex");
    assert_eq!(sent["params"]["effort"], "high");
}

/// The store's pending approval summary, for asserting which card is shown.
fn pending_summary(store: &SessionStore, session_id: &str) -> Option<String> {
    match store.get(session_id).unwrap().pending() {
        Some(Pending::Approval { summary, .. }) => summary.clone(),
        _ => None,
    }
}

fn texts(prompts: &[Prompt]) -> Vec<&str> {
    prompts.iter().map(|prompt| prompt.text.as_str()).collect()
}

#[test]
fn headless_thread_start_response_bootstraps_and_flushes_prompts() {
    let store = SessionStore::new();
    store.register_managed("s", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut thread_id: Option<String> = None;
    let mut subscribed = false;
    // A prompt sent before the thread existed must flush on bootstrap.
    let mut pending_prompts = vec![Prompt::from("hello")];
    let mut req_id = 2u64;
    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let policy = policy_for(true, false);
    let mut pending_approvals = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;

    handle_message(
        &json!({ "jsonrpc": "2.0", "id": 101, "result": { "thread": { "id": "th-9" } } }),
        &store,
        &conv,
        "s",
        &out_tx,
        &mut thread_id,
        &mut subscribed,
        &mut pending_prompts,
        &mut req_id,
        &mut cur_mode,
        &mut acc,
        &policy,
        &mut pending_approvals,
        &mut input,
        &mut pending_switch,
        true,
    );
    assert_eq!(thread_id.as_deref(), Some("th-9"));
    assert!(subscribed);
    assert!(pending_prompts.is_empty());
    let sent = out_rx.try_recv().expect("flushed turn/start");
    assert_eq!(sent["method"], "turn/start");
    assert_eq!(sent["params"]["threadId"], "th-9");
    assert_eq!(sent["params"]["input"][0]["text"], "hello");
}

#[test]
fn skills_list_response_fills_the_composer_menu_and_nothing_else() {
    use crate::session::slash_commands::CODEX_SKILLS_RPC_ID;
    let store = SessionStore::new();
    store.register_managed("s", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut thread_id: Option<String> = None;
    let mut subscribed = false;
    let mut pending_prompts = Vec::new();
    let mut req_id = 2u64;
    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let policy = policy_for(false, false);
    let mut requests = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;
    input.skills_asked = 2;
    let stale = json!({ "jsonrpc": "2.0", "id": format!("{CODEX_SKILLS_RPC_ID}-1"),
            "result": { "data": [ { "cwd": "/w", "errors": [], "skills": [
                { "name": "old", "description": "stale", "enabled": true } ] } ] } });
    let reply = json!({ "jsonrpc": "2.0", "id": format!("{CODEX_SKILLS_RPC_ID}-2"), "result": { "data": [
            { "cwd": "/w", "errors": [], "skills": [
                { "name": "review-pr", "description": "Review a PR", "enabled": true }
            ] }
        ] } });
    // A `skills/changed` notification asks again, reloading.
    let changed = json!({ "jsonrpc": "2.0", "method": "skills/changed", "params": {} });
    for message in [&changed, &reply, &stale] {
        handle_message(
            message,
            &store,
            &conv,
            "s",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut requests,
            &mut input,
            &mut pending_switch,
            false,
        );
    }
    assert!(thread_id.is_none());
    let ask = out_rx.try_recv().unwrap();
    assert_eq!(ask["method"], "skills/list");
    assert_eq!(ask["params"]["forceReload"], true);
    assert_eq!(input.skills_asked, 3);
    assert!(out_rx.try_recv().is_err());
    // The answer to ask 2 arrived after ask 3 went out: stale too, so
    // only a fresh answer would change the menu. Feed ask 3's answer.
    assert!(store.get("s").unwrap().slash_commands.is_empty());
    let mut fresh = reply.clone();
    fresh["id"] = json!(format!("{CODEX_SKILLS_RPC_ID}-3"));
    handle_message(
        &fresh,
        &store,
        &conv,
        "s",
        &out_tx,
        &mut thread_id,
        &mut subscribed,
        &mut pending_prompts,
        &mut req_id,
        &mut cur_mode,
        &mut acc,
        &policy,
        &mut requests,
        &mut input,
        &mut pending_switch,
        false,
    );
    let commands = store.get("s").unwrap().slash_commands;
    assert_eq!(commands.len(), 2);
    // `/persistent` is intercepted by the driver (Persistent mode), so it
    // leads the menu beside the skills.
    assert_eq!(commands[0].insert, "/persistent");
    assert_eq!(commands[1].insert, "$review-pr");
}

/// A model may count its calls from `call_0` in every turn. Only what the
/// rollout told of is not taken in again.
#[test]
fn a_call_with_an_id_of_an_earlier_turn_is_in_the_chat() {
    use crate::session::conversation::call_key;
    let (store, conv) = (SessionStore::new(), ConversationStore::new());
    store.register_managed("s", "/w", "codex");
    let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
    let (mut thread_id, mut subscribed) = (Some("th".to_string()), true);
    let (mut acc, policy) = (UsageAcc::new(), policy_for(false, false));
    let (mut input, mut requests) = (TurnInput::default(), ServerRequests::default());
    let mut cur_mode = SessionMode::Input;
    let mut calls = |turn: &str, told: bool, ends: bool| {
        if told {
            let mut known = crate::session::conversation::Settled::default();
            known.told.begun.insert(call_key(turn, "call_0"));
            known.told.over.insert(call_key(turn, "call_0"));
            input.settling.settled(&known);
        }
        let item = json!({ "type": "commandExecution", "id": "call_0", "command": "ls",
            "aggregatedOutput": turn, "exitCode": 0, "status": "completed" });
        for (method, params) in [
            ("turn/started", json!({ "turn": { "id": turn } })),
            ("item/started", json!({ "turnId": turn, "item": item })),
            ("item/completed", json!({ "turnId": turn, "item": item })),
            (
                "turn/completed",
                json!({ "turn": { "id": turn, "status": "completed" } }),
            ),
        ]
        .into_iter()
        .take(if ends { 4 } else { 3 })
        {
            handle_message(
                &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
                &store,
                &conv,
                "s",
                &out_tx,
                &mut thread_id,
                &mut subscribed,
                &mut Vec::new(),
                &mut 2,
                &mut cur_mode,
                &mut acc,
                &policy,
                &mut requests,
                &mut input,
                &mut None,
                true,
            );
        }
        let (_, items) = conv.snapshot("s").unwrap();
        let of = |kind: fn(&ConversationItem) -> bool| items.iter().filter(|i| kind(i)).count();
        (
            of(|item| matches!(item, ConversationItem::ToolUse { .. })),
            of(|item| matches!(item, ConversationItem::ToolResult { .. })),
        )
    };
    assert_eq!(calls("one", false, true), (1, 1));
    assert_eq!(calls("two", false, true), (2, 2));
    assert_eq!(calls("two", true, true), (2, 2));
    assert_eq!(calls("three", false, true), (3, 3));
    // A terminal's thread was joined as its turn ended.
    assert_eq!(calls("three", true, false), (3, 3));
    assert_eq!(calls("four", false, true), (4, 4));
}

#[test]
fn skill_roots_response_is_consumed_without_touching_thread_discovery() {
    // A hybrid session discovers its TUI thread from the first response that
    // carries `result.data`; the skill-roots reply must never be mistaken
    // for it, whether it succeeds or (older Codex) fails.
    for reply in [
        json!({ "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID, "result": { "data": ["th-x"] } }),
        json!({ "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID,
                    "error": { "code": -32601, "message": "method not found" } }),
    ] {
        let store = SessionStore::new();
        store.register_managed("s", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id: Option<String> = None;
        let mut subscribed = false;
        let mut pending_prompts = vec![Prompt::from("hello")];
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let policy = policy_for(false, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;
        handle_message(
            &reply,
            &store,
            &conv,
            "s",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            false,
        );
        assert!(thread_id.is_none());
        assert!(!subscribed);
        assert_eq!(texts(&pending_prompts), ["hello"]);
        // Only the skill list is asked for again, now the roots landed.
        let ask = out_rx.try_recv().unwrap();
        assert_eq!(ask["method"], "skills/list");
        assert_eq!(ask["params"]["forceReload"], true);
        assert!(out_rx.try_recv().is_err(), "nothing else is sent in reply");
    }
}

#[test]
fn thread_started_notification_bootstraps_headless_but_never_hybrid() {
    // The `headless &&` gate is load-bearing: in hybrid mode this
    // notification only means the TUI's thread exists — we are NOT
    // subscribed to its stream until thread/resume succeeds. Dropping the
    // gate would mark hybrid subscribed with a silent, empty GUI pane.
    for headless in [true, false] {
        // Throwaway uuid id: the headless arm records a real sidecar under
        // ~/.workspacer/codex-threads (cleaned up via forget_thread).
        let sid = format!("wks-codex-test-{}", uuid::Uuid::new_v4());
        let store = SessionStore::new();
        store.register_managed(&sid, "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id: Option<String> = None;
        let mut subscribed = false;
        let mut pending_prompts = vec![Prompt::from("hi")];
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let policy = policy_for(headless, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        handle_message(
            &json!({ "jsonrpc": "2.0", "method": "thread/started",
                    "params": { "threadId": "th-n" } }),
            &store,
            &conv,
            &sid,
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            headless,
        );

        if headless {
            // Wire-drift fallback: the id-101 response didn't carry the
            // thread id, so the notification bootstraps the session.
            assert_eq!(thread_id.as_deref(), Some("th-n"));
            assert!(subscribed);
            assert!(pending_prompts.is_empty(), "early prompt flushed");
            let sent = out_rx.try_recv().expect("flushed turn/start");
            assert_eq!(sent["method"], "turn/start");
            assert_eq!(sent["params"]["threadId"], "th-n");
            assert_eq!(sent["params"]["input"][0]["text"], "hi");
            super::super::codex_rollout::forget_thread(&sid);
        } else {
            // Hybrid must go through the id-100 discover → thread/resume
            // path; the notification alone changes nothing.
            assert_eq!(thread_id, None, "hybrid must not adopt the thread");
            assert!(!subscribed, "hybrid is not subscribed by notification");
            assert_eq!(texts(&pending_prompts), ["hi"]);
            assert!(out_rx.try_recv().is_err(), "nothing sent in hybrid");
        }
    }
}

#[test]
fn headless_thread_start_error_surfaces_and_does_not_subscribe() {
    // Headless has no rollout fallback by design, so the id-101 error arm
    // is the pane's only death rattle: the failure must land in the
    // conversation, and the early `return` must keep the generic
    // thread_id-discovery block from misreading the error response.
    use crate::session::conversation::ConversationItem;
    let store = SessionStore::new();
    store.register_managed("s-err", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut thread_id: Option<String> = None;
    let mut subscribed = false;
    let mut pending_prompts = vec![Prompt::from("hi")];
    let mut req_id = 2u64;
    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let policy = policy_for(true, false);
    let mut pending_approvals = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;

    handle_message(
        &json!({ "jsonrpc": "2.0", "id": 101,
                "error": { "code": -1, "message": "boom" } }),
        &store,
        &conv,
        "s-err",
        &out_tx,
        &mut thread_id,
        &mut subscribed,
        &mut pending_prompts,
        &mut req_id,
        &mut cur_mode,
        &mut acc,
        &policy,
        &mut pending_approvals,
        &mut input,
        &mut pending_switch,
        true,
    );

    // The failure is surfaced in the conversation (rides as marked
    // assistant text — see apply_updates' Error arm)…
    let (_seq, items) = conv.snapshot("s-err").expect("error item recorded");
    assert!(
        items.iter().any(|i| matches!(
            i,
            ConversationItem::AssistantText { text, .. } if text.contains("thread/start failed")
        )),
        "conversation carries the thread/start failure: {items:?}"
    );
    // …and nothing pretends the session has a thread.
    assert_eq!(thread_id, None);
    assert!(!subscribed);
    assert_eq!(
        texts(&pending_prompts),
        ["hi"],
        "prompts are not flushed into a dead thread"
    );
    assert!(out_rx.try_recv().is_err(), "nothing emitted on the wire");
}

#[test]
fn id_101_after_thread_started_is_not_treated_as_thread_start() {
    // `req_id` (user turns + live model/effort switches) only ever increments,
    // so a long-lived headless session eventually hands a turn the id 101 — the
    // very id used ONCE at bootstrap for `thread/start`. That turn's JSON-RPC
    // response must NOT be misrouted through the id-101 thread/start handler,
    // which would surface a spurious "thread/start failed" into the conversation.
    use crate::session::conversation::ConversationItem;
    let store = SessionStore::new();
    store.register_managed("s-101", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    // Thread already established and subscribed — bootstrap is long done.
    let mut thread_id = Some("t-live".to_string());
    let mut subscribed = true;
    let mut pending_prompts: Vec<Prompt> = Vec::new();
    // The counter has climbed to 101 across ~98 prior turns/switches.
    let mut req_id = 101u64;
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::new();
    let policy = policy_for(true, false);
    let mut pending_approvals = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;

    // A turn sent with id 101 fails; Codex replies with an error at id 101.
    handle_message(
        &json!({ "jsonrpc": "2.0", "id": 101,
                "error": { "code": -1, "message": "turn boom" } }),
        &store,
        &conv,
        "s-101",
        &out_tx,
        &mut thread_id,
        &mut subscribed,
        &mut pending_prompts,
        &mut req_id,
        &mut cur_mode,
        &mut acc,
        &policy,
        &mut pending_approvals,
        &mut input,
        &mut pending_switch,
        true,
    );

    // The live thread must be left intact…
    assert_eq!(thread_id.as_deref(), Some("t-live"));
    assert!(subscribed);
    // …and NO spurious "thread/start failed" may land in the conversation.
    if let Some((_seq, items)) = conv.snapshot("s-101") {
        assert!(
            !items.iter().any(|i| matches!(
                i,
                ConversationItem::AssistantText { text, .. } if text.contains("thread/start failed")
            )),
            "id-101 turn response must not surface a thread/start failure: {items:?}"
        );
    }
    assert!(out_rx.try_recv().is_err(), "nothing emitted on the wire");
}

#[test]
fn concurrent_approvals_surface_fifo_head_and_answer_it() {
    let store = SessionStore::new();
    store.register_managed("s", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut thread_id = Some("t".to_string());
    let mut subscribed = true;
    let mut pending_prompts: Vec<Prompt> = Vec::new();
    let mut req_id = 2u64;
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::new();
    let policy = policy_for(false, false);
    let mut pending_approvals = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;

    let approval_req = |id: u64, cmd: &str| {
        json!({
            "jsonrpc": "2.0", "id": id,
            "method": "item/commandExecution/requestApproval",
            "params": { "command": cmd }
        })
    };
    let mut handle =
        |v: &Value, cur_mode: &mut SessionMode, pending_approvals: &mut ServerRequests| {
            handle_message(
                v,
                &store,
                &conv,
                "s",
                &out_tx,
                &mut thread_id,
                &mut subscribed,
                &mut pending_prompts,
                &mut req_id,
                cur_mode,
                &mut acc,
                &policy,
                pending_approvals,
                &mut input,
                &mut pending_switch,
                false,
            );
        };

    // Two approval requests arrive before the user answers either.
    handle(
        &approval_req(7, "rm -rf /tmp/x"),
        &mut cur_mode,
        &mut pending_approvals,
    );
    handle(
        &approval_req(8, "echo hi"),
        &mut cur_mode,
        &mut pending_approvals,
    );
    assert_eq!(pending_approvals.queue.len(), 2);
    assert_eq!(cur_mode, SessionMode::Approval);
    // The DISPLAYED card is the FIFO head (first request) — a later request
    // must not overwrite it while the head is what a decision answers.
    assert_eq!(
        pending_summary(&store, "s").as_deref(),
        Some("rm -rf /tmp/x")
    );

    // Decision 1 (deny): answers the surfaced (first) request…
    resolve_approval(
        &store,
        "s",
        &out_tx,
        &mut pending_approvals,
        &mut cur_mode,
        &ManagedDecision::from(false),
        true,
    );
    let sent = out_rx.try_recv().expect("first decision forwarded");
    assert_eq!(sent["id"], json!(7));
    assert_eq!(sent["result"]["decision"], "decline");
    // …and the second parked request re-surfaces instead of being dropped.
    assert_eq!(cur_mode, SessionMode::Approval);
    assert_eq!(pending_summary(&store, "s").as_deref(), Some("echo hi"));

    // Decision 2 (approve): answers the second request and resumes the turn.
    resolve_approval(
        &store,
        "s",
        &out_tx,
        &mut pending_approvals,
        &mut cur_mode,
        &ManagedDecision::from(true),
        true,
    );
    let sent = out_rx.try_recv().expect("second decision forwarded");
    assert_eq!(sent["id"], json!(8));
    assert_eq!(sent["result"]["decision"], "accept");
    assert_eq!(cur_mode, SessionMode::Responding);
    assert!(pending_summary(&store, "s").is_none());
    assert!(pending_approvals.queue.is_empty());

    // A stray decision with nothing parked is a no-op, not a panic.
    resolve_approval(
        &store,
        "s",
        &out_tx,
        &mut pending_approvals,
        &mut cur_mode,
        &ManagedDecision::from(true),
        true,
    );
    assert!(out_rx.try_recv().is_err());
}

#[test]
fn yolo_approval_is_answered_inline_and_never_parked() {
    let store = SessionStore::new();
    store.register_managed("s2", "/w", "codex");
    let conv = ConversationStore::new();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut thread_id = Some("t".to_string());
    let mut subscribed = true;
    let mut pending_prompts: Vec<Prompt> = Vec::new();
    let mut req_id = 2u64;
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::new();
    let policy = policy_for(false, true);
    let mut pending_approvals = ServerRequests::default();
    let mut input = TurnInput::default();
    let mut pending_switch = None;

    handle_message(
        &json!({
            "jsonrpc": "2.0", "id": 9,
            "method": "item/commandExecution/requestApproval",
            "params": { "command": "ls" }
        }),
        &store,
        &conv,
        "s2",
        &out_tx,
        &mut thread_id,
        &mut subscribed,
        &mut pending_prompts,
        &mut req_id,
        &mut cur_mode,
        &mut acc,
        &policy,
        &mut pending_approvals,
        &mut input,
        &mut pending_switch,
        false,
    );
    let sent = out_rx.try_recv().expect("yolo auto-accept");
    assert_eq!(sent["id"], json!(9));
    assert_eq!(sent["result"]["decision"], "accept");
    assert!(pending_approvals.queue.is_empty());
    // The stripped PermissionPending must not have flipped the mode either.
    assert_eq!(cur_mode, SessionMode::Responding);
    assert!(pending_summary(&store, "s2").is_none());
}

/// The driver's per-message state, so a test can feed app-server messages
/// through `handle_message` exactly as `run_session` does and read back
/// what went out on the wire.
struct Driver {
    sid: &'static str,
    store: SessionStore,
    conv: ConversationStore,
    out_tx: mpsc::UnboundedSender<Value>,
    out_rx: mpsc::UnboundedReceiver<Value>,
    thread_id: Option<String>,
    subscribed: bool,
    pending_prompts: Vec<Prompt>,
    req_id: u64,
    cur_mode: SessionMode,
    acc: UsageAcc,
    policy: TurnPolicy,
    requests: ServerRequests,
    input: TurnInput,
    pending_switch: Option<crate::session::ModelSwitch>,
    headless: bool,
}

impl Driver {
    fn new(yolo: bool) -> Self {
        let sid = "drv";
        let store = SessionStore::new();
        store.register_managed(sid, "/w", "codex");
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Value>();
        Self {
            sid,
            store,
            conv: ConversationStore::new(),
            out_tx,
            out_rx,
            thread_id: Some("th".into()),
            subscribed: true,
            pending_prompts: Vec::new(),
            req_id: 2,
            cur_mode: SessionMode::Responding,
            acc: UsageAcc::new(),
            policy: policy_for(true, yolo),
            requests: ServerRequests::default(),
            input: TurnInput::default(),
            pending_switch: None,
            headless: true,
        }
    }

    fn feed(&mut self, value: Value) {
        handle_message(
            &value,
            &self.store,
            &self.conv,
            self.sid,
            &self.out_tx,
            &mut self.thread_id,
            &mut self.subscribed,
            &mut self.pending_prompts,
            &mut self.req_id,
            &mut self.cur_mode,
            &mut self.acc,
            &self.policy,
            &mut self.requests,
            &mut self.input,
            &mut self.pending_switch,
            self.headless,
        );
    }

    fn send(&mut self, text: &str, delivery: Delivery) {
        let tid = self.thread_id.clone().unwrap();
        self.input.submit(
            &self.out_tx,
            &mut self.req_id,
            &tid,
            text.into(),
            delivery,
            &self.policy,
        );
    }

    fn answer(&mut self, answer: ManagedAnswer) -> Option<String> {
        resolve_question(
            &self.store,
            self.sid,
            &self.out_tx,
            &mut self.requests,
            &mut self.cur_mode,
            &answer,
            self.input.turns.running(),
        )
    }

    fn decide(&mut self, approve: bool) {
        self.decide_with(ManagedDecision::from(approve));
    }

    fn decide_with(&mut self, decision: ManagedDecision) -> Option<String> {
        resolve_approval(
            &self.store,
            self.sid,
            &self.out_tx,
            &mut self.requests,
            &mut self.cur_mode,
            &decision,
            self.input.turns.running(),
        )
    }

    fn sent(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.out_rx.try_recv().ok()).collect()
    }

    fn pending(&self) -> Option<Pending> {
        self.store.get(self.sid).unwrap().pending().cloned()
    }

    fn conversation_text(&self) -> String {
        self.conv
            .snapshot(self.sid)
            .map(|(_, items)| serde_json::to_string(&items).unwrap())
            .unwrap_or_default()
    }

    fn started(&mut self, turn: &str) {
        self.feed(json!({"method":"turn/started","params":{"threadId":"th","turn":{"id":turn,"status":"inProgress"}}}));
    }

    fn completed(&mut self, turn: &str, status: &str) {
        self.feed(json!({"method":"turn/completed","params":{"threadId":"th","turn":{"id":turn,"status":status}}}));
    }
}

/// A subagent's thread is on the same connection, and has a chat of its own.
#[test]
fn what_a_subagent_says_is_not_in_its_parents_chat() {
    let mut d = Driver::new(true);
    d.started("u1");
    for (thread, words) in [("child", "the child"), ("th", "the parent")] {
        let part = |more: Value| {
            let mut params = json!({"threadId": thread, "turnId": "t", "itemId": thread});
            params
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            params
        };
        let call = json!({"type": "commandExecution", "id": format!("call-{thread}"),
            "command": format!("echo {words}"), "status": "completed", "exitCode": 0,
            "aggregatedOutput": format!("{words} ran")});
        d.feed(json!({"method": "item/started", "params": part(json!({"item": call}))}));
        d.feed(json!({"method": "item/completed", "params": part(json!({"item": call}))}));
        d.feed(
            json!({"method": "item/agentMessage/delta", "params": part(json!({"delta": words}))}),
        );
        let message = json!({"type": "agentMessage", "id": thread, "text": words});
        d.feed(json!({"method": "item/completed", "params": part(json!({"item": message}))}));
    }
    let chat = d.conversation_text();
    assert!(!chat.contains("the child"), "{chat}");
    assert!(chat.contains("the parent ran"), "{chat}");
    assert_eq!(d.cur_mode, SessionMode::Responding);
}

/// Nor does one that writes cut the parent's answer in two.
#[test]
fn an_answer_goes_on_past_a_command_while_a_subagent_writes() {
    let mut d = Driver::new(true);
    d.started("u1");
    let says = |thread: &str, words: &str| {
        let params = json!({ "threadId": thread, "turnId": "t", "itemId": format!("m-{thread}"), "delta": words });
        json!({ "method": "item/agentMessage/delta", "params": params })
    };
    d.feed(says("th", "one "));
    d.feed(says("child", "of a child"));
    let call = json!({ "type": "commandExecution", "id": "c1", "command": "ls", "status": "completed",
        "exitCode": 0, "aggregatedOutput": "files" });
    let params = json!({ "threadId": "th", "turnId": "t", "item": call });
    d.feed(json!({ "method": "item/completed", "params": params }));
    d.feed(says("th", "two"));
    let chat = d.conversation_text();
    assert!(chat.contains("one two"), "{chat}");
}

#[test]
fn a_terminal_that_goes_on_to_another_conversation_says_so_in_the_chat_it_leaves() {
    let started = |thread: Value| json!({"method": "thread/started", "params": {"thread": thread}});
    let works = |thread: &str| {
        json!({"method": "thread/status/changed",
            "params": {"threadId": thread, "status": {"type": "active", "activeFlags": []}}})
    };
    let mut d = Driver::new(true);
    d.headless = false;
    let notices = |d: &Driver| {
        d.conversation_text()
            .matches("another Codex conversation")
            .count()
    };
    // Its own turns, and a subagent's, named only after it began to work.
    d.feed(works("th"));
    d.started("u1");
    d.feed(works("child"));
    d.feed(started(json!({"id": "child", "parentThreadId": "th"})));
    d.completed("u1", "completed");
    d.feed(works("child"));
    assert_eq!(notices(&d), 0, "{}", d.conversation_text());
    // `/new`, and all that is said there.
    d.feed(started(json!({"id": "other", "parentThreadId": null})));
    assert_eq!(notices(&d), 1);
    d.feed(works("other"));
    d.feed(works("other"));
    assert_eq!(notices(&d), 1);
}

#[test]
fn a_failed_turn_says_why_once() {
    let mut d = Driver::new(true);
    d.cur_mode = SessionMode::Input;
    d.started("u1");
    let error = json!({"message": "the model broke"});
    d.feed(
        json!({"method": "error", "params": {"threadId": "th", "turnId": "u1",
        "willRetry": false, "error": error}}),
    );
    d.feed(
        json!({"method": "turn/completed", "params": {"threadId": "th",
        "turn": {"id": "u1", "status": "failed", "error": error}}}),
    );
    let text = d.conversation_text();
    assert_eq!(text.matches("Error: the model broke").count(), 1, "{text}");
    let end = d.store.get(d.sid).unwrap().last_turn.unwrap();
    assert_eq!(
        serde_json::to_value(&end).unwrap()["reason"],
        "the model broke"
    );
}

fn user_input_request(id: u64, turn: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "item/tool/requestUserInput",
        "params": {
            "threadId": "th", "turnId": turn, "itemId": "call-1", "isBlocking": true,
            "questions": [
                {
                    "id": "scope", "header": "Scope", "question": "How wide should the change go?",
                    "isOther": true, "isSecret": false,
                    "options": [
                        { "label": "Narrow", "description": "Only the driver" },
                        { "label": "Wide", "description": "" }
                    ]
                },
                {
                    "id": "token", "header": "Token", "question": "Paste the deploy token",
                    "isOther": false, "isSecret": true, "options": null
                }
            ]
        }
    })
}

fn answers(list: &[&str], kinds: &[&str]) -> ManagedAnswer {
    ManagedAnswer {
        option: None,
        text: None,
        answers: Some(list.iter().map(|s| s.to_string()).collect()),
        answer_kinds: Some(kinds.iter().map(|s| s.to_string()).collect()),
        request_id: None,
    }
}

#[test]
fn request_user_input_parks_a_question_card_and_answers_in_codex_shape() {
    let mut d = Driver::new(true);
    d.started("u1");
    d.feed(user_input_request(40, "u1"));
    // Parked even under YOLO, and nothing answered yet.
    assert!(d.sent().is_empty());
    assert_eq!(d.cur_mode, SessionMode::Question);
    let Some(Pending::Question { questions, raw }) = d.pending() else {
        panic!("expected a question card, got {:?}", d.pending());
    };
    assert_eq!(raw["itemId"], "call-1");
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0].question, "How wide should the change go?");
    assert_eq!(questions[0].header.as_deref(), Some("Scope"));
    assert!(!questions[0].multi_select);
    assert_eq!(questions[0].options[0].label, "Narrow");
    assert_eq!(
        questions[0].options[0].description.as_deref(),
        Some("Only the driver")
    );
    assert_eq!(questions[0].options[1].description, None);
    assert!(!questions[0].secret);
    assert!(questions[1].options.is_empty());
    assert!(questions[1].secret);
    // The card serializes like Claude's, plus `secret` only where set.
    let card = serde_json::to_value(&questions).unwrap();
    assert!(card[0].get("secret").is_none());
    assert_eq!(card[1]["secret"], true);

    // An option number picks its label; free text rides as a user note.
    d.answer(answers(&["2", "s3cr3t"], &["option", "text"]));
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["id"], json!(40));
    assert_eq!(
        sent[0]["result"],
        json!({ "answers": {
            "scope": { "answers": ["Wide"] },
            "token": { "answers": ["user_note: s3cr3t"] }
        }})
    );
    assert_eq!(d.cur_mode, SessionMode::Responding);
    assert!(d.pending().is_none());
}

#[test]
fn user_input_free_text_and_labels_follow_codex_encoding() {
    let questions = user_input_request(1, "u")["params"]["questions"]
        .as_array()
        .unwrap()
        .clone();
    // An exact label is that option, even when sent as text.
    let r = user_input_response(&questions, &answers(&["Narrow", ""], &["text", "text"]));
    assert_eq!(r["answers"]["scope"]["answers"], json!(["Narrow"]));
    // Unanswered: an empty list, not a missing key.
    assert_eq!(r["answers"]["token"]["answers"], json!([]));
    // Free text on an `isOther` question goes behind "None of the above".
    let r = user_input_response(&questions, &answers(&["Somewhere else"], &[]));
    assert_eq!(
        r["answers"]["scope"]["answers"],
        json!(["None of the above", "user_note: Somewhere else"])
    );
    // A "text"-tagged digit is literal, never option 2.
    let r = user_input_response(&questions, &answers(&["2"], &["text"]));
    assert_eq!(
        r["answers"]["scope"]["answers"],
        json!(["None of the above", "user_note: 2"])
    );
    // The single-answer shape addresses the first question.
    let r = user_input_response(
        &questions,
        &ManagedAnswer {
            option: Some(1),
            text: None,
            answers: None,
            answer_kinds: None,
            request_id: None,
        },
    );
    assert_eq!(r["answers"]["scope"]["answers"], json!(["Narrow"]));
}

#[test]
fn a_question_waits_behind_a_parked_approval_and_answers_route_by_kind() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(json!({
        "jsonrpc": "2.0", "id": 7, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "command": "rm -rf build" }
    }));
    d.feed(user_input_request(8, "u1"));
    // The approval keeps the card; the question queues behind it.
    assert_eq!(d.cur_mode, SessionMode::Approval);
    assert!(matches!(d.pending(), Some(Pending::Approval { .. })));
    // An answer cannot be for the approval on screen: dropped.
    d.answer(answers(&["1"], &[]));
    assert!(d.sent().is_empty());
    d.decide(true);
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(7));
    assert_eq!(sent[0]["result"]["decision"], "accept");
    // Now the question is up, and a stray decision cannot answer it.
    assert_eq!(d.cur_mode, SessionMode::Question);
    d.decide(false);
    assert!(d.sent().is_empty());
    d.answer(answers(&["1"], &[]));
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(8));
    assert_eq!(
        sent[0]["result"]["answers"]["scope"]["answers"],
        json!(["Narrow"])
    );
    assert_eq!(d.cur_mode, SessionMode::Responding);
}

#[test]
fn server_request_resolved_and_turn_end_clear_parked_requests() {
    let mut d = Driver::new(false);
    d.feed(user_input_request(9, "u1"));
    d.feed(json!({
        "jsonrpc": "2.0", "id": 10, "method": "item/fileChange/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "path": "a.rs" }
    }));
    assert_eq!(d.cur_mode, SessionMode::Question);
    // The head is cleared by the server: the queued approval surfaces.
    d.feed(json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":9}}));
    assert_eq!(d.cur_mode, SessionMode::Approval);
    assert_eq!(d.requests.queue.len(), 1);
    // A late answer for the cleared question goes nowhere.
    d.answer(answers(&["1"], &[]));
    assert!(d.sent().is_empty());
    // An unknown id changes nothing.
    d.feed(json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":99}}));
    assert_eq!(d.requests.queue.len(), 1);
    // The turn ending voids its requests even without a resolved notice.
    d.completed("u1", "interrupted");
    assert!(d.requests.queue.is_empty());
    assert!(d.pending().is_none());
    assert_eq!(d.cur_mode, SessionMode::Input);
}

#[test]
fn a_request_from_another_thread_survives_a_turn_end() {
    let mut d = Driver::new(false);
    let mut child = user_input_request(9, "c1");
    child["params"]["threadId"] = json!("child");
    d.feed(child);
    d.completed("u1", "completed");
    // The `Idle` released the card; the still-live request is back on it.
    assert_eq!(d.requests.queue.len(), 1);
    assert!(matches!(d.pending(), Some(Pending::Question { .. })));
    assert_eq!(d.cur_mode, SessionMode::Question);
}

#[test]
fn permissions_approval_answers_with_a_granted_profile_not_a_decision() {
    let request = |id: u64| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "item/permissions/requestApproval",
            "params": {
                "threadId": "th", "turnId": "u1", "itemId": "i", "startedAtMs": 1,
                "cwd": "/w", "reason": "needs the network",
                "permissions": { "network": { "enabled": true }, "fileSystem": null }
            }
        })
    };
    let mut d = Driver::new(false);
    d.feed(request(20));
    let Some(Pending::Approval { tool, summary, .. }) = d.pending() else {
        panic!("expected an approval card");
    };
    assert_eq!(tool.as_deref(), Some("permissions"));
    assert_eq!(summary.as_deref(), Some("needs the network"));
    d.decide(true);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
    );
    d.feed(request(21));
    d.decide(false);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "permissions": {}, "scope": "turn" })
    );
    // YOLO grants inline, in the same shape.
    let mut d = Driver::new(true);
    d.feed(request(22));
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(22));
    assert_eq!(sent[0]["result"]["permissions"]["network"]["enabled"], true);
    assert!(d.requests.queue.is_empty());
}

#[test]
fn an_unsupported_mcp_elicitation_is_declined_at_once_with_a_visible_notice() {
    let mut d = Driver::new(false);
    // A nested object is not a flat MCP form: the card cannot carry it.
    d.feed(json!({
        "jsonrpc": "2.0", "id": 30, "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "th", "turnId": "u1", "serverName": "github",
            "mode": "form", "message": "Which repository?", "_meta": null,
            "requestedSchema": { "type": "object", "properties": {
                "repo": { "type": "object", "properties": {} } } }
        }
    }));
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["id"], json!(30));
    assert_eq!(sent[0]["result"]["action"], "decline");
    assert!(d.requests.queue.is_empty());
    let text = d.conversation_text();
    assert!(text.contains("`github` asked for input"), "{text}");
    assert!(text.contains("Which repository?"), "{text}");
    // A driver notice: its own `assistant_text`, flagged so no client
    // glues it onto the agent's reply.
    assert!(text.contains(r#""kind":"assistant_text""#), "{text}");
    assert!(text.contains(r#""notice":true"#), "{text}");
}

#[test]
fn unknown_server_requests_get_method_not_found_immediately() {
    let mut d = Driver::new(false);
    for (id, method) in [
        (31, "item/tool/call"),
        (32, "account/chatgptAuthTokens/refresh"),
        (33, "currentTime/read"),
        (34, "item/tool/call"),
    ] {
        d.feed(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {} }));
        let sent = d.sent();
        assert_eq!(sent.len(), 1, "{method}");
        assert_eq!(sent[0]["id"], json!(id));
        assert_eq!(sent[0]["error"]["code"], json!(-32601));
        assert_eq!(
            sent[0]["error"]["message"],
            format!("workspacer does not support {method}")
        );
    }
    // Logged once per method, not once per request.
    assert_eq!(d.requests.unsupported_logged.len(), 3);
    // A notification (no id) is never answered.
    d.feed(json!({ "method": "some/notification", "params": {} }));
    assert!(d.sent().is_empty());
}

#[test]
fn a_send_starts_a_turn_when_idle_and_steers_a_running_one() {
    let mut d = Driver::new(false);
    d.send("first", Delivery::Steer);
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "turn/start");
    // Sent between our turn/start and the turn's id: held, not a second start.
    d.send("second", Delivery::Steer);
    assert!(d.sent().is_empty());
    d.started("u1");
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["expectedTurnId"], "u1");
    assert_eq!(sent[0]["params"]["threadId"], "th");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "second");
    assert!(sent[0]["params"]["clientUserMessageId"].is_string());
    // While it runs, a send steers too — but only once the steer before
    // it is acknowledged, so the two can never land out of order.
    d.send("third", Delivery::Steer);
    assert!(d.sent().is_empty(), "held behind the unacknowledged steer");
    d.feed(json!({ "id": sent[0]["id"], "result": { "turnId": "u1" } }));
    let third = d.sent();
    assert_eq!(third[0]["method"], "turn/steer");
    assert_ne!(
        third[0]["params"]["clientUserMessageId"],
        sent[0]["params"]["clientUserMessageId"]
    );
    // Once it ends, the next send is a fresh turn again.
    d.feed(json!({ "id": third[0]["id"], "result": { "turnId": "u1" } }));
    d.completed("u1", "completed");
    d.send("fourth", Delivery::Steer);
    assert_eq!(d.sent()[0]["method"], "turn/start");
}

#[test]
fn a_refused_steer_is_redelivered_never_lost() {
    // The turn ended under the steer: it becomes the next turn.
    let mut d = Driver::new(false);
    d.started("u1");
    d.send("late", Delivery::Steer);
    let steer = d.sent().remove(0);
    d.completed("u1", "completed");
    d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "late");
    // A refusal is recovered, not shown as an error.
    assert!(!d.conversation_text().contains("Error"));

    // The turn is still running but cannot be steered (a review turn): the
    // message waits for it to end, then starts the next turn.
    let mut d = Driver::new(false);
    d.started("r1");
    d.send("after review", Delivery::Steer);
    let steer = d.sent().remove(0);
    d.feed(json!({ "id": steer["id"], "error": {
        "code": -32600, "message": "cannot steer a review turn",
        "data": { "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "review" } } }
    }}));
    assert!(d.sent().is_empty(), "no retry into the unsteerable turn");
    d.completed("r1", "completed");
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "after review");

    // Another turn replaced the expected one: steer into the new one.
    let mut d = Driver::new(false);
    d.started("a1");
    d.send("moving target", Delivery::Steer);
    let steer = d.sent().remove(0);
    d.completed("a1", "completed");
    d.started("a2");
    d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "expected active turn id `a1` but found `a2`" } }));
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["expectedTurnId"], "a2");
}

#[test]
fn attached_images_ride_turn_start_and_steer_as_local_image_items() {
    use crate::session::images::{self, tests as fixture, ImageUse};
    let dir = fixture::dir();
    let upload = fixture::put(&dir, "m-1-abcdef01.png", &fixture::png(2, 2));
    let copy = || images::prepare_in(std::slice::from_ref(&upload), ImageUse::Copy, &dir).unwrap();
    let mut d = Driver::new(false);
    let tid = d.thread_id.clone().unwrap();
    let first = copy();
    d.input.submit_images(
        &d.out_tx,
        &mut d.req_id,
        &tid,
        "what is this".into(),
        first.clone(),
        Delivery::Steer,
        &d.policy,
    );
    let start = d.sent().remove(0);
    assert_eq!(start["method"], "turn/start");
    assert_eq!(
        start["params"]["input"],
        json!([
            { "type": "localImage", "path": first[0].path },
            { "type": "text", "text": "what is this" }
        ])
    );
    assert_ne!(
        first[0].path.to_string_lossy(),
        upload,
        "codex reads a copy"
    );
    // Mid-turn the same message steers, and a refused steer re-sends the
    // image with it.
    d.started("u1");
    let second = copy();
    d.input.submit_images(
        &d.out_tx,
        &mut d.req_id,
        &tid,
        "and this".into(),
        second.clone(),
        Delivery::Steer,
        &d.policy,
    );
    let steer = d.sent().remove(0);
    assert_eq!(steer["method"], "turn/steer");
    assert_eq!(steer["params"]["input"][0]["type"], "localImage");
    // The turn that read the first copy ends: it goes; the steer still
    // waiting on its answer keeps its copy.
    d.completed("u1", "completed");
    assert!(!first[0].path.exists());
    assert!(second[0].path.exists());
    d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
    let retry = d.sent().remove(0);
    assert_eq!(retry["method"], "turn/start");
    assert_eq!(retry["params"]["input"][0]["path"], json!(second[0].path));
    assert_eq!(retry["params"]["input"][1]["text"], "and this");
    assert!(second[0].path.exists());
    d.started("u2");
    d.completed("u2", "completed");
    assert!(!second[0].path.exists(), "deleted once its turn ended");
    assert!(std::path::Path::new(&upload).exists(), "the upload stays");
    // A session that ends deletes whatever copies it still holds.
    let third = copy();
    d.input.held.push_back(Held {
        prompt: "later".into(),
        images: third.clone(),
        after_turn: true,
        attempts: 0,
        since: std::time::Instant::now(),
    });
    d.input.discard_images();
    assert!(!third[0].path.exists());
}

#[test]
fn delivery_now_interrupts_the_turn_then_sends_it_as_the_next_one() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.send("stop and do this", Delivery::Now);
    let sent = d.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["method"], "turn/interrupt");
    assert_eq!(sent[0]["params"]["turnId"], "u1");
    // An ordinary send behind it keeps its place in line.
    d.send("then this", Delivery::Steer);
    assert!(d.sent().is_empty());
    d.feed(json!({ "id": sent[0]["id"], "result": {} }));
    d.completed("u1", "interrupted");
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "stop and do this");
    d.started("u2");
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "then this");
    assert_eq!(sent[0]["params"]["expectedTurnId"], "u2");

    // With nothing running, `now` is just a send.
    let mut d = Driver::new(false);
    d.send("idle now", Delivery::Now);
    assert_eq!(d.sent()[0]["method"], "turn/start");
}

/// Codex refuses `thread/settings/update` from a session without the
/// experimental API, so the switch rides on the next `turn/start`.
#[test]
fn a_switch_without_the_experimental_api_goes_with_the_next_turn() {
    let switch = |model: Option<&str>, effort: Option<&str>| crate::session::ModelSwitch {
        model: model.map(Into::into),
        effort: effort.map(Into::into),
    };
    let make = |d: &mut Driver, sw| {
        switch_model(&d.out_tx, &mut d.req_id, "th", sw, &mut d.input);
    };
    let effort = |d: &Driver| d.store.get(d.sid).unwrap().status_line?.effort;
    let mut d = Driver::new(false);
    make(&mut d, switch(Some("gpt-5.5"), None));
    make(&mut d, switch(None, Some("high")));
    assert!(d.sent().is_empty(), "nothing codex would refuse");

    d.send("go", Delivery::Steer);
    let start = d.sent().remove(0);
    assert_eq!(start["method"], "turn/start");
    assert_eq!(start["params"]["model"], "gpt-5.5");
    assert_eq!(start["params"]["effort"], "high");
    assert_ne!(effort(&d).as_deref(), Some("high"), "not taken yet");

    // Refused: nothing changed, and the next turn asks again.
    d.feed(json!({"id": start["id"], "error": {"code": -32600, "message": "busy"}}));
    make(&mut d, switch(None, Some("low")));
    d.send("again", Delivery::Steer);
    let start = d.sent().remove(0);
    assert_eq!(start["params"]["model"], "gpt-5.5");
    assert_eq!(start["params"]["effort"], "low", "the later choice wins");

    // Taken: the row says so, and codex keeps it for the turns that follow.
    d.feed(json!({"id": start["id"], "result": {"turn": {"id": "u1", "status": "inProgress"}}}));
    assert_eq!(effort(&d).as_deref(), Some("low"));
    d.started("u1");
    d.completed("u1", "completed");
    d.sent();
    d.send("next", Delivery::Steer);
    let start = d.sent().remove(0);
    assert!(start["params"].get("model").is_none(), "{start}");

    // With the experimental API it applies at once.
    let mut d = Driver::new(false);
    d.input.settings_update = true;
    make(&mut d, switch(Some("gpt-5.5"), None));
    assert_eq!(d.sent()[0]["method"], "thread/settings/update");
}

#[test]
fn error_responses_to_our_requests_are_surfaced() {
    let mut d = Driver::new(false);
    d.send("hello", Delivery::Steer);
    let start = d.sent().remove(0);
    d.feed(json!({ "id": start["id"], "error": { "code": -32600, "message": "model `gpt-x` not found" } }));
    let text = d.conversation_text();
    assert!(
        text.contains("codex turn/start failed: model `gpt-x` not found"),
        "{text}"
    );
    // No turn is coming, so the session must not sit in Responding.
    assert_eq!(d.cur_mode, SessionMode::Input);
    // The tracker let go too: the next send is a fresh start.
    d.send("again", Delivery::Steer);
    let start = d.sent().remove(0);
    assert_eq!(start["method"], "turn/start");
    d.feed(json!({ "id": start["id"], "error": { "code": -32600, "message": "thread not found: th" } }));
    assert!(d
        .conversation_text()
        .contains("Codex no longer has this conversation"));

    let mut d = Driver::new(false);
    send_model_switch(
        &d.out_tx,
        &mut d.req_id,
        "th",
        &crate::session::ModelSwitch {
            model: Some("nope".into()),
            effort: None,
        },
        &mut d.input,
    );
    let switch = d.sent().remove(0);
    d.feed(json!({ "id": switch["id"], "error": { "code": -32602, "message": "unknown model" } }));
    assert!(d
        .conversation_text()
        .contains("codex thread/settings/update failed: unknown model"));
    // The turn is none the worse for it.
    assert!(d.conversation_text().contains(r#""scope":"session""#));

    // A success is consumed quietly.
    let mut d = Driver::new(false);
    d.send("ok", Delivery::Steer);
    let start = d.sent().remove(0);
    d.feed(
        json!({ "id": start["id"], "result": { "turn": { "id": "u9", "status": "inProgress" } } }),
    );
    assert!(!d.conversation_text().contains("Error"));
    assert!(d.input.inflight.is_empty());
}

#[test]
fn async_questions_become_a_structured_assistant_item() {
    let item = json!({
        "id": "call-9", "type": "agentMessage", "phase": "finalAnswer", "delivery": "async",
        "text": "Which database?\n- Postgres\n- SQLite\n\nAnything else?",
        "questions": [
            { "title": "Which database?", "options": ["Postgres", "SQLite"] },
            { "title": "Anything else?", "options": null }
        ]
    });
    // Only the completed item carries it (no deltas ever stream).
    assert!(translate("item/started", &json!({ "item": item })).is_empty());
    let mut d = Driver::new(false);
    d.feed(json!({ "method": "item/completed", "params": { "item": item } }));
    // Non-blocking: nothing parked, no mode change.
    assert!(d.pending().is_none());
    assert_eq!(d.cur_mode, SessionMode::Responding);
    let (_, items) = d.conv.snapshot(d.sid).unwrap();
    let wire = serde_json::to_value(&items).unwrap();
    let mut wire = wire[0].clone();
    assert!(wire["timestamp"].is_string());
    wire.as_object_mut().unwrap().remove("timestamp");
    assert_eq!(
        wire,
        json!({
            "kind": "assistant_text",
            "text": "Which database?\n- Postgres\n- SQLite\n\nAnything else?",
            "questions": [
                { "title": "Which database?", "options": ["Postgres", "SQLite"] },
                { "title": "Anything else?", "options": [] }
            ],
            "async": true,
            "item_id": "call-9"
        })
    );
    // Streamed text after it starts a new item rather than folding in.
    d.feed(json!({ "method": "item/agentMessage/delta", "params": { "delta": "Working." } }));
    let (_, items) = d.conv.snapshot(d.sid).unwrap();
    assert_eq!(items.len(), 2);

    // send_message_to_user_async: plain assistant text.
    let message = json!({ "id": "m", "type": "agentMessage", "delivery": "async", "text": "FYI: tests pass" });
    assert!(matches!(
        translate("item/completed", &json!({ "item": message })).as_slice(),
        [AgentUpdate::Message(id), AgentUpdate::AssistantText(t)] if id == "m" && t == "FYI: tests pass"
    ));
    // An ordinary streamed message is still not re-emitted on completion.
    let streamed = json!({ "id": "m2", "type": "agentMessage", "text": "streamed" });
    assert!(translate("item/completed", &json!({ "item": streamed })).is_empty());
}

fn mcp_tool_approval(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
        "params": {
            // The app-server's real, FLATTENED shape (codex 0.159
            // `McpServerElicitationRequestParams`, `#[serde(flatten)]`).
            "threadId": "th", "turnId": "u1", "serverName": "workspacer_ask",
            "mode": "form",
            "message": "Allow the workspacer_ask MCP server to run tool \"AskUserQuestion\"?",
            "requestedSchema": { "type": "object", "properties": {} },
            "_meta": { "codex_approval_kind": "mcp_tool_call", "persist": ["session", "always"] }
        }
    })
}

#[test]
fn an_mcp_tool_call_approval_elicitation_parks_as_an_approval() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(mcp_tool_approval(50));
    // Never declined behind the user's back: it waits for a decision.
    assert!(d.sent().is_empty());
    assert_eq!(d.cur_mode, SessionMode::Approval);
    let Some(Pending::Approval { tool, summary, .. }) = d.pending() else {
        panic!("expected an approval card, got {:?}", d.pending());
    };
    assert_eq!(tool.as_deref(), Some("mcp workspacer_ask"));
    assert!(summary.unwrap().contains("AskUserQuestion"));
    // No "cannot show" notice: this one is shown.
    assert!(!d.conversation_text().contains("cannot show"));
    d.decide(true);
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(50));
    assert_eq!(
        sent[0]["result"],
        json!({ "action": "accept", "content": {}, "_meta": null })
    );
    assert_eq!(d.cur_mode, SessionMode::Responding);

    d.feed(mcp_tool_approval(51));
    d.decide(false);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "decline", "content": null, "_meta": null })
    );

    // YOLO allows it inline.
    let mut d = Driver::new(true);
    d.feed(mcp_tool_approval(52));
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(52));
    assert_eq!(sent[0]["result"]["action"], "accept");
    assert!(d.requests.queue.is_empty());
}

/// Approve request `id` with its card's (only) always option.
fn always(id: u64) -> ManagedDecision {
    ManagedDecision {
        approve: true,
        always_option: Some(format!("{id}:0")),
        request_id: Some(id.to_string()),
        note: None,
    }
}

fn command_approval(id: u64, available: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "itemId": "c1", "startedAtMs": 1,
                    "command": "cargo test", "cwd": "/w", "availableDecisions": available }
    })
}

fn always_options_of(d: &Driver) -> Value {
    match d.pending() {
        Some(Pending::Approval { raw, .. }) => raw["always_options"].clone(),
        other => panic!("expected an approval card, got {other:?}"),
    }
}

#[test]
fn an_always_option_is_accept_for_session_when_the_command_offers_it() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(command_approval(
        80,
        json!(["accept", "acceptForSession", "decline", "cancel"]),
    ));
    let Some(Pending::Approval { raw, .. }) = d.pending() else {
        panic!("expected an approval card");
    };
    assert_eq!(raw["pending_id"], "80");
    assert_eq!(
        always_options_of(&d),
        json!([{ "id": "80:0", "label": "Always allow this command for this session",
                     "scope": "session", "kind": "acceptForSession" }])
    );
    assert_eq!(d.decide_with(always(80)), None);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "decision": "acceptForSession" })
    );

    // codex's own default list often has no session option (just accept,
    // an execpolicy amendment, cancel): nothing is offered, and an option
    // id naming one is refused — never the persistent amendment.
    d.feed(command_approval(81, json!(["accept",
            { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": ["cargo", "test"] } }, "cancel"])));
    assert_eq!(always_options_of(&d), json!([]));
    d.decide_with(always(81));
    assert!(d.sent().is_empty(), "an option the card lacks is dropped");
    d.decide(true);
    assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
    // A plain yes — which is what the legacy `decision:"always"` becomes —
    // stays a plain accept even when the session option exists.
    d.feed(command_approval(82, json!(["accept", "acceptForSession"])));
    d.decide(true);
    assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
    // A deny is a deny.
    d.feed(command_approval(83, json!(["accept", "acceptForSession"])));
    d.decide(false);
    assert_eq!(d.sent()[0]["result"], json!({ "decision": "decline" }));
}

#[test]
fn a_stale_always_option_or_card_id_never_reaches_the_next_request() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(command_approval(70, json!(["accept", "acceptForSession"])));
    d.feed(command_approval(71, json!(["accept", "acceptForSession"])));
    // Two clients answer the shown card at once with its always option.
    assert_eq!(d.decide_with(always(70)), None);
    assert_eq!(d.decide_with(always(70)), None);
    let sent = d.sent();
    assert_eq!(
        sent.len(),
        1,
        "the second decision named a card no longer shown"
    );
    assert_eq!(sent[0]["id"], json!(70));
    assert_eq!(sent[0]["result"], json!({ "decision": "acceptForSession" }));
    // 70's option id cannot grant 71, even without a card id.
    d.decide_with(ManagedDecision {
        request_id: None,
        ..always(70)
    });
    assert!(d.sent().is_empty());
    d.decide(true);
    assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
}

#[test]
fn always_options_scope_file_changes_permissions_and_mcp_tools_to_the_session() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(json!({
        "jsonrpc": "2.0", "id": 84, "method": "item/fileChange/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "itemId": "f1", "startedAtMs": 1 }
    }));
    assert_eq!(
        always_options_of(&d)[0]["label"],
        "Always allow changes to these files for this session"
    );
    d.decide_with(always(84));
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "decision": "acceptForSession" })
    );
    // A write-access request under a root says so.
    d.feed(json!({
        "jsonrpc": "2.0", "id": 89, "method": "item/fileChange/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "itemId": "f2", "startedAtMs": 1,
                    "grantRoot": "/w/out" }
    }));
    assert_eq!(
        always_options_of(&d)[0]["label"],
        "Always allow writes under /w/out for this session"
    );
    d.decide(true);
    assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));

    d.feed(json!({
        "jsonrpc": "2.0", "id": 85, "method": "item/permissions/requestApproval",
        "params": { "threadId": "th", "turnId": "u1", "itemId": "p", "startedAtMs": 1,
                    "permissions": { "network": { "enabled": true } } }
    }));
    d.decide_with(always(85));
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "permissions": { "network": { "enabled": true } }, "scope": "session" })
    );

    d.feed(mcp_tool_approval(86));
    assert_eq!(
        always_options_of(&d),
        json!([{ "id": "86:0", "label": "Always allow this tool for this session",
                     "scope": "session", "kind": "mcpPersistSession" }])
    );
    d.decide_with(always(86));
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
    );
    // A plain yes on the same card never persists.
    d.feed(mcp_tool_approval(90));
    d.decide(true);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "accept", "content": {}, "_meta": null })
    );
    // No session persistence offered → no option.
    let mut request = mcp_tool_approval(87);
    request["params"]["_meta"]["persist"] = json!("always");
    d.feed(request);
    assert_eq!(always_options_of(&d), json!([]));
    d.decide(true);
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "accept", "content": {}, "_meta": null })
    );
    // A nested `request` object (not what 0.159 sends) still reads.
    let mut nested = mcp_tool_approval(88);
    let params = nested["params"].as_object_mut().unwrap();
    let body: serde_json::Map<String, Value> = ["mode", "message", "requestedSchema", "_meta"]
        .iter()
        .filter_map(|k| params.remove(*k).map(|v| (k.to_string(), v)))
        .collect();
    params.insert("request".into(), Value::Object(body));
    d.feed(nested);
    assert_eq!(d.cur_mode, SessionMode::Approval);
    d.decide_with(always(88));
    assert_eq!(
        d.sent()[0]["result"]["_meta"],
        json!({ "persist": "session" })
    );
}

#[test]
fn a_deny_with_a_note_declines_then_steers_the_note() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(command_approval(90, json!(["accept", "decline"])));
    // A second approval is queued behind the denied one.
    d.feed(command_approval(93, json!(["accept", "decline"])));
    let steer = d.decide_with(ManagedDecision {
        approve: false,
        note: Some("  use the fixture instead ".into()),
        ..ManagedDecision::default()
    });
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["id"], json!(90));
    assert_eq!(sent[0]["result"], json!({ "decision": "decline" }));
    let text = steer.expect("a note to steer");
    assert!(text.starts_with("Denied "), "{text}");
    assert!(text.ends_with(": use the fixture instead"), "{text}");
    // The queued approval is the card now, untouched by the note.
    assert_eq!(d.cur_mode, SessionMode::Approval);
    assert_eq!(d.requests.queue.len(), 1);
    assert_eq!(d.requests.queue[0].id, json!(93));
    // The run loop sends the note through the ordinary steer path.
    d.send(&text, Delivery::Steer);
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["input"][0]["text"], text);
    // No note, or an approve, steers nothing.
    assert_eq!(d.decide_with(ManagedDecision::default()), None);
    d.feed(command_approval(92, json!(["accept", "decline"])));
    let approved = d.decide_with(ManagedDecision {
        approve: true,
        note: Some("ignored".into()),
        ..ManagedDecision::default()
    });
    assert_eq!(approved, None);
}

fn form_elicitation(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "th", "turnId": "u1", "serverName": "jira",
            "mode": "form", "message": "New ticket", "_meta": null,
            "requestedSchema": { "type": "object", "properties": {
                "title": { "type": "string", "title": "Title" },
                "points": { "type": "integer" },
                "kind": { "type": "string", "enum": ["bug", "task"], "enumNames": ["Bug", "Task"] },
                "urgent": { "type": "boolean" }
            }, "required": ["title"] }
        }
    })
}

#[test]
fn a_form_elicitation_parks_as_questions_and_answers_typed_content() {
    // YOLO does not auto-accept it: it needs the user's data.
    let mut d = Driver::new(true);
    d.started("u1");
    d.feed(form_elicitation(93));
    assert!(d.sent().is_empty(), "parked, never auto-answered");
    assert_eq!(d.cur_mode, SessionMode::Question);
    let Some(Pending::Question { questions, raw }) = d.pending() else {
        panic!("expected a question card, got {:?}", d.pending());
    };
    assert_eq!(raw["serverName"], "jira");
    assert_eq!(raw["pending_id"], "93");
    // serde_json's map is sorted: kind, points, title, urgent, then consent.
    let headers: Vec<_> = questions
        .iter()
        .map(|q| q.header.clone().unwrap())
        .collect();
    assert_eq!(headers, ["kind", "points", "Title", "urgent", "jira asks"]);
    assert_eq!(questions[0].options[1].label, "Task");
    assert_eq!(
        d.answer(answers(
            &["2", "5", "Login fails", "Yes", "Submit"],
            &["option", "text", "text", "option", "option"]
        )),
        None
    );
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "accept", "_meta": null,
                    "content": { "kind": "task", "points": 5, "title": "Login fails", "urgent": true } })
    );
    assert_eq!(d.cur_mode, SessionMode::Responding);

    // Declining the consent question declines the form.
    d.feed(form_elicitation(94));
    d.answer(answers(&["", "", "x", "", "Decline"], &[]));
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "decline", "content": null, "_meta": null })
    );
    // An answer the schema rejects is declined, with a notice to show.
    d.feed(form_elicitation(95));
    let notice = d.answer(answers(&["", "lots", "x", "", "1"], &[]));
    assert_eq!(d.sent()[0]["result"]["action"], "decline");
    assert!(notice.expect("a notice").contains("whole number"));
    // An approval decision while the form is the head is dropped, and so
    // is an answer naming another card.
    d.feed(form_elicitation(96));
    d.decide(true);
    let mut stale = answers(&["", "", "x", "", "1"], &[]);
    stale.request_id = Some("95".into());
    assert_eq!(d.answer(stale), None);
    assert!(d.sent().is_empty());
    assert_eq!(d.requests.queue.len(), 1);
    // Free text on the consent question is not a Submit.
    d.answer(answers(&["", "", "x", "", "send it"], &[]));
    assert_eq!(d.sent()[0]["result"]["action"], "decline");
}

#[test]
fn a_url_elicitation_is_open_or_decline() {
    let mut d = Driver::new(false);
    d.started("u1");
    let url = |id: u64| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
            "params": { "threadId": "th", "turnId": "u1", "serverName": "auth",
                        "mode": "url", "message": "Sign in", "_meta": null,
                        "url": "https://example.test/login", "elicitationId": "el-1" }
        })
    };
    d.feed(url(97));
    let Some(Pending::Question { questions, .. }) = d.pending() else {
        panic!("expected a question card");
    };
    assert!(questions[0].question.contains("https://example.test/login"));
    assert_eq!(questions[0].options[0].label, "Open");
    d.answer(ManagedAnswer {
        option: Some(1),
        ..Default::default()
    });
    assert_eq!(
        d.sent()[0]["result"],
        json!({ "action": "accept", "content": null, "_meta": null })
    );
    d.feed(url(98));
    d.answer(ManagedAnswer {
        option: Some(2),
        ..Default::default()
    });
    assert_eq!(d.sent()[0]["result"]["action"], "decline");
    // Only http(s) is ever offered: anything else is declined at once.
    let mut bad = url(99);
    bad["params"]["url"] = json!("javascript:alert(1)");
    d.feed(bad);
    let sent = d.sent();
    assert_eq!(sent[0]["id"], json!(99));
    assert_eq!(sent[0]["result"]["action"], "decline");
    assert!(d.requests.queue.is_empty());
    assert!(d.conversation_text().contains("asked for input"));
}

#[test]
fn a_hybrid_session_never_pre_empts_the_tui() {
    let mut d = Driver::new(false);
    d.headless = false;
    // codex sends a thread's requests to every connection and takes the
    // first reply: what we cannot show is left for the TUI.
    d.feed(json!({ "jsonrpc": "2.0", "id": 60, "method": "item/tool/call", "params": {} }));
    d.feed(json!({
        "jsonrpc": "2.0", "id": 61, "method": "mcpServer/elicitation/request",
        "params": { "threadId": "th", "serverName": "github",
                    "mode": "openai/form", "message": "Which repo?", "_meta": null,
                    "requestedSchema": {} }
    }));
    assert!(d.sent().is_empty(), "nothing answered for the TUI to lose");
    assert!(d
        .conversation_text()
        .contains("answer it in the Terminal view"));
    // What we can show still parks (parking is not a reply)…
    d.feed(user_input_request(62, "u1"));
    assert_eq!(d.cur_mode, SessionMode::Question);
    assert!(d.sent().is_empty());
    // …and an answer given in the TUI clears our card.
    d.feed(json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":62}}));
    assert!(d.pending().is_none());
}

#[test]
fn a_non_blocking_question_is_answered_empty_when_it_lapses() {
    let mut d = Driver::new(false);
    d.started("u1");
    let mut request = user_input_request(70, "u1");
    request["params"]["isBlocking"] = json!(false);
    d.feed(request);
    d.feed(user_input_request(71, "u1"));
    assert_eq!(d.cur_mode, SessionMode::Question);
    let expire = |d: &mut Driver, after: std::time::Duration| {
        let running = d.input.turns.running();
        expire_parked(
            &d.store,
            d.sid,
            &d.out_tx,
            &mut d.requests,
            &mut d.cur_mode,
            std::time::Instant::now() + after,
            running,
        );
    };
    expire(&mut d, std::time::Duration::from_secs(60));
    assert!(d.sent().is_empty(), "still inside its window");
    expire(
        &mut d,
        NON_BLOCKING_QUESTION_TIMEOUT + std::time::Duration::from_secs(1),
    );
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["id"], json!(70));
    assert_eq!(sent[0]["result"], json!({ "answers": {} }));
    // The blocking one behind it never lapses; it is on the card now.
    assert_eq!(d.requests.queue.len(), 1);
    assert_eq!(d.requests.queue[0].id, json!(71));
    assert_eq!(d.cur_mode, SessionMode::Question);
    expire(&mut d, std::time::Duration::from_secs(24 * 3600));
    assert!(d.sent().is_empty());
}

#[test]
fn a_refused_steer_keeps_its_place_ahead_of_later_messages() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.send("M1", Delivery::Steer);
    let m1 = d.sent().remove(0);
    assert_eq!(m1["method"], "turn/steer");
    // u1 ends before M1's steer is answered; M2 is sent meanwhile.
    d.completed("u1", "completed");
    d.send("M2", Delivery::Steer);
    assert!(d.sent().is_empty(), "M2 waits behind M1's unanswered steer");
    d.feed(json!({ "id": m1["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
    let sent = d.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "M1");
    d.started("u2");
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "M2");
}

#[test]
fn a_stale_turn_never_black_holes_a_message() {
    // A completion for a turn other than the tracked one still means our
    // thread is idle (one turn at a time): the next send starts a turn.
    let mut d = Driver::new(false);
    d.started("u1");
    d.completed("u0", "completed");
    d.send("after", Delivery::Steer);
    assert_eq!(d.sent()[0]["method"], "turn/start");

    // u1's end was missed entirely: the server's "no active turn" makes
    // the message a fresh turn rather than a retry into a ghost.
    let mut d = Driver::new(false);
    d.started("u1");
    d.send("ghost", Delivery::Steer);
    let steer = d.sent().remove(0);
    d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "ghost");
    assert!(d.input.turns.starting);

    // Waiting on a turn that went silent is bounded by the watchdog.
    let mut d = Driver::new(false);
    d.started("r1");
    d.send("after review", Delivery::Steer);
    let steer = d.sent().remove(0);
    d.feed(json!({ "id": steer["id"], "error": {
        "code": -32600, "message": "cannot steer a review turn",
        "data": { "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "review" } } }
    }}));
    let tid = d.thread_id.clone().unwrap();
    let now = std::time::Instant::now();
    assert!(!d
        .input
        .watchdog(now, &d.out_tx, &mut d.req_id, &tid, &d.policy));
    assert!(d.sent().is_empty());
    assert!(d.input.watchdog(
        now + STALLED_TURN + std::time::Duration::from_secs(1),
        &d.out_tx,
        &mut d.req_id,
        &tid,
        &d.policy
    ));
    let sent = d.sent();
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "after review");
}

#[test]
fn another_threads_turns_are_not_ours_to_steer() {
    let mut d = Driver::new(false);
    d.feed(json!({"method":"turn/started","params":{"threadId":"child","turn":{"id":"c1","status":"inProgress"}}}));
    assert!(d.input.turns.active.is_none());
    d.send("hello", Delivery::Steer);
    assert_eq!(d.sent()[0]["method"], "turn/start");
    d.started("u1");
    // A sub-agent's turn ending does not end ours.
    d.feed(json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"c1","status":"completed"}}}));
    assert_eq!(d.input.turns.active.as_deref(), Some("u1"));
}

#[test]
fn releasing_the_card_after_a_turn_ends_reports_input_not_streaming() {
    let mut d = Driver::new(false);
    d.started("u1");
    let mut child = user_input_request(80, "c1");
    child["params"]["threadId"] = json!("child");
    d.feed(child);
    d.completed("u1", "completed");
    assert_eq!(d.cur_mode, SessionMode::Question, "re-parked after Idle");
    d.answer(answers(&["1"], &[]));
    assert_eq!(d.sent()[0]["id"], json!(80));
    // Nothing of ours is running: Input, not Responding.
    assert_eq!(d.cur_mode, SessionMode::Input);
    assert!(d.pending().is_none());
}

#[test]
fn legacy_turn_failed_and_stale_heads_prune_parked_requests() {
    let mut d = Driver::new(false);
    d.started("u1");
    d.feed(user_input_request(90, "u1"));
    d.feed(json!({"method":"turn/failed","params":{"threadId":"th","turnId":"u1","error":{"message":"boom"}}}));
    assert!(d.requests.queue.is_empty());
    assert!(d.pending().is_none());

    // A head left over from an earlier turn of the same thread (its end
    // never seen) cannot block a new turn's request from the card.
    let mut d = Driver::new(false);
    d.feed(user_input_request(91, "old"));
    d.feed(json!({
        "jsonrpc": "2.0", "id": 92, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th", "turnId": "new", "command": "ls" }
    }));
    assert_eq!(d.requests.queue.len(), 1);
    assert_eq!(d.cur_mode, SessionMode::Approval);
    assert_eq!(pending_summary(&d.store, d.sid).as_deref(), Some("ls"));
}

/// Codex offers files and skills for the word at the cursor, and an Enter would
/// take one of them instead of sending the message.
#[test]
fn a_message_that_ends_in_the_beginning_of_a_name_is_sent_all_the_same() {
    for (text, is_one) in [
        ("look at @R", true),
        ("use\n$skill", true),
        ("@", true),
        ("@file is it", false),
        ("mail me@example.com", false),
        ("it costs 5$", false),
        ("", false),
    ] {
        assert_eq!(prompt::begins_a_name(text), is_one, "{text:?}");
    }
}
