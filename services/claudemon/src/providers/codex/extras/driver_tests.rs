use crate::providers::codex::{run_session, DriverEvidence};
use crate::providers::{Facade, SpawnExtras};
use crate::session::codex_controls::{CodexControl, CodexOp};
use crate::session::conversation::ConversationItem;
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};
use serde_json::{json, Value};
use workspacer_kernel::CodexAccess;

const FAKE: &str = r#"#!/usr/bin/env python3
import base64, hashlib, http.server, json, os, struct, sys, time
script = json.load(open(os.environ['WKS_FAKE_SCRIPT']))
port = int(sys.argv[sys.argv.index('--listen') + 1].rsplit(':', 1)[1])
class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == '/readyz':
            self.send_response(200); self.send_header('Content-Length', '0'); self.end_headers(); return
        key = self.headers['Sec-WebSocket-Key']
        digest = hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()
        self.send_response(101)
        self.send_header('Upgrade', 'websocket')
        self.send_header('Connection', 'Upgrade')
        self.send_header('Sec-WebSocket-Accept', base64.b64encode(digest).decode())
        self.end_headers()
        def send(value):
            body = json.dumps(value).encode()
            if len(body) < 126: length = bytes([len(body)])
            elif len(body) < 65536: length = b'\x7e' + struct.pack('!H', len(body))
            else: length = b'\x7f' + struct.pack('!Q', len(body))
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
        log = open(os.environ['WKS_FAKE_DIR'] + '/requests', 'a')
        turns = 0
        while True:
            text = recv()
            if text is None: return
            for line in text.split('\n'):
                if not line.strip(): continue
                msg = json.loads(line)
                log.write(line + '\n'); log.flush()
                method = msg.get('method')
                if 'id' not in msg or method is None: continue
                if method in script.get('unsupported', []):
                    known = ', '.join('`m/%d`' % i for i in range(300))
                    send({'id': msg['id'], 'error': {'code': -32600, 'message': 'Invalid request: unknown variant `%s`, expected one of %s' % (method, known)}})
                    continue
                if method == 'turn/start':
                    turns += 1
                    turn = {'id': 'turn-%d' % turns, 'items': [], 'status': 'inProgress'}
                    send({'id': msg['id'], 'result': {'turn': turn}})
                    send({'method': 'turn/started', 'params': {'threadId': 'fixture-thread', 'turn': turn}})
                    for n in script.get('turn', []): send(n)
                    send({'method': 'turn/completed', 'params': {'threadId': 'fixture-thread', 'turn': dict(turn, status='completed')}})
                    continue
                send({'id': msg['id'], 'result': script.get('results', {}).get(method, {})})
                for n in script.get('after', {}).get(method, []): send(n)
http.server.HTTPServer(('127.0.0.1', port), Server).serve_forever()
"#;

struct Fake {
    dir: std::path::PathBuf,
    bin: String,
    extras: SpawnExtras,
}

impl Fake {
    fn new(script: Value, experimental: bool) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("codex-extras-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-codex");
        std::fs::write(&bin, FAKE).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let script_path = dir.join("script.json");
        std::fs::write(&script_path, script.to_string()).unwrap();
        let mut extras = SpawnExtras {
            codex_experimental: experimental,
            ..SpawnExtras::default()
        };
        for (k, v) in [
            (
                "WKS_FAKE_SCRIPT",
                script_path.to_string_lossy().into_owned(),
            ),
            ("WKS_FAKE_DIR", dir.to_string_lossy().into_owned()),
        ] {
            extras.env.insert(k.into(), v);
        }
        Self {
            bin: bin.to_string_lossy().into_owned(),
            dir,
            extras,
        }
    }

    fn sent(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("requests"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn calls(&self, method: &str) -> Vec<Value> {
        self.sent()
            .into_iter()
            .filter(|v| v["method"] == method)
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..600 {
        if done() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    done()
}

fn start(
    fake: &Fake,
    sid: &'static str,
) -> (SessionStore, ConversationStore, tokio::task::JoinHandle<()>) {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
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
            Some("gpt-5.5".into()),
            Some("high".into()),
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
    (store, conv, task)
}

async fn control(store: &SessionStore, sid: &str, op: CodexOp) -> Result<Value, String> {
    let (reply, verdict) = tokio::sync::oneshot::channel();
    store
        .codex_control(sid)
        .expect("codex control registered")
        .tx
        .send(CodexControl { op, reply })
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), verdict)
        .await
        .expect("the driver answered")
        .expect("reply sent")
}

fn assistant_text(conv: &ConversationStore, sid: &str) -> String {
    conv.snapshot(sid)
        .map(|(_, items)| items)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i {
            ConversationItem::AssistantText { text, .. } => Some(text),
            ConversationItem::AssistantNotice { text, .. } => Some(format!("[{text}]")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("|")
}

#[tokio::test]
async fn experimental_codex_runs_plan_mode_review_and_goals_through_the_driver() {
    let fake = Fake::new(
        json!({
            "results": {
                "collaborationMode/list": {"data": [
                    {"name":"Default","mode":"default","model":null,"reasoning_effort":null},
                    {"name":"Plan","mode":"plan","model":null,"reasoning_effort":"medium"}]},
                "thread/goal/get": {"goal": {"threadId":"fixture-thread","objective":"Ship v2","status":"active","tokenBudget":null,"tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":1}},
                "review/start": {"turn": {"id":"review-1","status":"inProgress","items":[]}, "reviewThreadId":"fixture-thread"},
                "thread/goal/clear": {"cleared": true}
            },
            "after": {
                "review/start": [
                    {"method":"turn/started","params":{"threadId":"fixture-thread","turn":{"id":"review-1"}}},
                    {"method":"item/started","params":{"threadId":"fixture-thread","item":{"type":"enteredReviewMode","id":"review-1","review":"current changes"}}},
                    {"method":"item/completed","params":{"threadId":"fixture-thread","item":{"type":"exitedReviewMode","id":"review-1","review":"No issues found."}}},
                    {"method":"item/completed","params":{"threadId":"fixture-thread","turnId":"review-1","item":{"type":"agentMessage","id":"review_rollout_assistant","text":"No issues found."}}},
                    {"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":"review-1","status":"completed"}}}
                ],
                "thread/goal/clear": [
                    {"method":"thread/goal/cleared","params":{"threadId":"fixture-thread"}}
                ]
            },
            "turn": [
                {"method":"item/completed","params":{"threadId":"fixture-thread","item":{"type":"plan","id":"p1","text":"1. Read the code"}}}
            ]
        }),
        true,
    );
    let sid = "extras-experimental";
    let (store, conv, task) = start(&fake, sid);
    assert!(until(|| !fake.calls("initialize").is_empty()).await);
    assert_eq!(
        fake.calls("initialize")[0]["params"]["capabilities"],
        json!({"experimentalApi": true})
    );
    assert!(
        until(|| store.get(sid).unwrap().collaboration_mode.as_deref() == Some("default")).await
    );
    assert!(until(|| store.get(sid).unwrap().goal.is_some()).await);
    assert_eq!(store.get(sid).unwrap().goal.unwrap().objective, "Ship v2");

    assert_eq!(store.set_managed_permission_mode(sid, "plan"), Ok("ask"));
    assert_eq!(
        store.get(sid).unwrap().collaboration_mode.as_deref(),
        Some("plan")
    );
    assert!(
        until(|| matches!(
            store.submit_message(sid, "plan it".into()),
            crate::session::store::MessageOutcome::Sent
        ))
        .await
    );
    assert!(until(|| !fake.calls("turn/start").is_empty()).await);
    assert_eq!(
        fake.calls("turn/start")[0]["params"]["collaborationMode"],
        json!({"mode":"plan","settings":{"model":"gpt-5.5","reasoning_effort":"medium","developer_instructions":null}})
    );
    assert!(until(|| assistant_text(&conv, sid).contains("1. Read the code")).await);
    assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Input).await);

    let review = control(
        &store,
        sid,
        CodexOp::Review {
            target: json!({"type":"uncommittedChanges"}),
            delivery: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(review["reviewThreadId"], "fixture-thread");
    assert!(until(|| assistant_text(&conv, sid).contains("No issues found.")).await);
    let text = assistant_text(&conv, sid);
    assert!(
        text.contains("[Codex review started: current changes]"),
        "{text}"
    );
    assert!(text.contains("[Codex review finished]"), "{text}");

    assert_eq!(
        control(&store, sid, CodexOp::ClearGoal).await.unwrap(),
        json!({"cleared": true})
    );
    assert!(until(|| store.get(sid).unwrap().goal.is_none()).await);
    store.terminate_managed(sid);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
}

/// A switch is on the row and on disk as it is answered, is told to codex at
/// once where codex takes settings from us, and rides on the next turn.
#[tokio::test]
async fn an_access_switch_reaches_the_row_the_record_and_codex() {
    use crate::providers::codex_rollout;
    let fake = Fake::new(json!({}), true);
    let sid = "access-switch-driver-test";
    codex_rollout::forget_thread(sid);
    let (store, _conv, task) = start(&fake, sid);
    let mode = || store.get(sid).unwrap().permission_mode;
    assert!(until(|| mode().as_deref() == Some("ask")).await);
    // The thread is joined once the extras ask after it.
    assert!(until(|| !fake.calls("thread/goal/get").is_empty()).await);
    let resume = &fake.calls("thread/resume")[0]["params"];
    assert!(resume.get("sandbox").is_none(), "ask states nothing");

    assert_eq!(
        store.set_managed_permission_mode(sid, "workspace"),
        Ok("workspace")
    );
    assert_eq!(mode().as_deref(), Some("workspace"));
    assert_eq!(codex_rollout::access_for(sid), Some(CodexAccess::Workspace));
    assert!(until(|| !fake.calls("thread/settings/update").is_empty()).await);
    let told = &fake.calls("thread/settings/update")[0]["params"];
    assert_eq!(told["threadId"], "fixture-thread");
    assert_eq!(told["sandboxPolicy"], json!({"type":"workspaceWrite"}));
    assert_eq!(told["approvalPolicy"], "never");

    store.submit_message(sid, "go".into());
    assert!(until(|| !fake.calls("turn/start").is_empty()).await);
    let turn = &fake.calls("turn/start")[0]["params"];
    assert_eq!(turn["sandboxPolicy"], json!({"type":"workspaceWrite"}));
    assert_eq!(turn["approvalPolicy"], "never");
    assert!(
        store
            .set_managed_permission_mode(sid, "acceptEdits")
            .is_ok()
            && mode().as_deref() == Some("ask"),
        "a Claude mode means `ask` here, as it does on a launch"
    );
    store.terminate_managed(sid);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
    codex_rollout::forget_thread(sid);
}

#[tokio::test]
async fn a_server_without_the_extras_still_chats_and_answers_why() {
    let fake = Fake::new(
        json!({
            "unsupported": [
                "collaborationMode/list", "thread/goal/get", "thread/goal/set",
                "thread/goal/clear", "review/start", "thread/name/set",
                "windowsSandbox/readiness", "thread/backgroundTerminals/list",
                "thread/backgroundTerminals/terminate"
            ],
            "turn": [
                {"method":"item/agentMessage/delta","params":{"threadId":"fixture-thread","itemId":"m","delta":"hello"}}
            ]
        }),
        false,
    );
    let sid = "extras-missing";
    let (store, conv, task) = start(&fake, sid);
    assert!(until(|| !fake.calls("thread/goal/get").is_empty()).await);
    assert!(fake.calls("initialize")[0]["params"]
        .get("capabilities")
        .is_none());
    assert!(
        fake.calls("collaborationMode/list").is_empty(),
        "no opt-in, no probe"
    );
    assert_eq!(
        store.set_managed_permission_mode(sid, "plan"),
        Err(crate::session::PermissionSwitchError::PlanUnavailable)
    );
    assert!(
        until(|| matches!(
            store.submit_message(sid, "hi".into()),
            crate::session::store::MessageOutcome::Sent
        ))
        .await
    );
    assert!(until(|| assistant_text(&conv, sid).contains("hello")).await);
    assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Input).await);
    assert!(fake.calls("turn/start")[0]["params"]
        .get("collaborationMode")
        .is_none());
    for (op, method) in [
        (
            CodexOp::Review {
                target: json!({"type":"uncommittedChanges"}),
                delivery: None,
            },
            "review/start",
        ),
        (
            CodexOp::SetGoal {
                objective: Some("x".into()),
                status: None,
                token_budget: None,
            },
            "thread/goal/set",
        ),
        (
            CodexOp::SetThreadName { name: "n".into() },
            "thread/name/set",
        ),
    ] {
        assert_eq!(
            control(&store, sid, op).await,
            Err(format!("this Codex build does not support {method}"))
        );
    }
    let row = store.get(sid).unwrap();
    assert!(row.goal.is_none() && row.collaboration_mode.is_none() && row.thread_name.is_none());
    assert_eq!(
        row.mode,
        SessionMode::Input,
        "nothing left the session stuck"
    );
    store.terminate_managed(sid);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
}
