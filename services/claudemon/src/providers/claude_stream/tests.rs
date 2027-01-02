use super::*;
use crate::session::evidence::SessionUse;
use crate::session::state::PlanStatus;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::providers::{note_user_send, Facade, UsageAcc};
use crate::session::conversation::ConversationItem;
use crate::session::state::{Pending, PendingOwner, PendingWrite, SessionMode};
use crate::session::store::{
    Delivery, ManagedAnswer, ManagedDecision, ManagedSessionControl, ManagedTaskStop,
    SessionControlAction,
};
use crate::session::{ConversationStore, SessionStore};

/// A thinking block that did not stream (no partial messages for it) lands
/// whole from the assistant frame; one that streamed is not repeated.
#[test]
fn a_thinking_block_lands_once() {
    let frame = json!({ "type": "assistant", "message": { "id": "msg_9", "content": [
        { "type": "thinking", "thinking": "plan it", "signature": "s" }
    ]}});
    let delta = json!({ "type": "stream_event", "api_message_id": "msg_9", "event": {
        "type": "content_block_delta", "index": 0,
        "delta": { "type": "thinking_delta", "thinking": "plan" }
    }});
    for before in [vec![], vec![delta]] {
        let mut line = Line::new(false);
        before.into_iter().for_each(|delta| line.feed(delta));
        line.feed(frame.clone());
        let (_, items) = line.conv.snapshot("sid-e").unwrap();
        let [ConversationItem::Reasoning { item_id, text, .. }] = &items[..] else {
            panic!("{items:?}");
        };
        assert_eq!((item_id.as_str(), text.as_str()), ("msg_9:0", "plan it"));
    }
}

/// Feed lines through `handle_line` with fresh per-test driver state.
struct Line {
    store: SessionStore,
    conv: ConversationStore,
    out_tx: mpsc::UnboundedSender<Value>,
    out_rx: mpsc::UnboundedReceiver<Value>,
    cur_mode: SessionMode,
    acc: UsageAcc,
    totals: StreamTotals,
    yolo: AtomicBool,
    parked: VecDeque<ParkedCanUse>,
    controls: HashMap<String, PendingControl>,
}

impl Line {
    fn new(yolo: bool) -> Self {
        let store = SessionStore::new();
        store.register_managed("sid-e", "/w", "claude");
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        Self {
            store,
            conv: ConversationStore::new(),
            out_tx,
            out_rx,
            cur_mode: SessionMode::Responding,
            acc: UsageAcc::default(),
            totals: StreamTotals::default(),
            yolo: AtomicBool::new(yolo),
            parked: VecDeque::new(),
            controls: HashMap::new(),
        }
    }
    fn feed(&mut self, value: Value) {
        let (mut bg, mut idle) = (false, false);
        handle_line(
            &value,
            &self.store,
            &self.conv,
            "sid-e",
            &self.out_tx,
            &mut self.cur_mode,
            &mut self.acc,
            &mut self.totals,
            &self.yolo,
            &mut self.parked,
            &mut self.controls,
            &mut bg,
            &mut idle,
        );
    }
    fn decide(&mut self, decision: ManagedDecision) -> bool {
        resolve_approval(
            &self.store,
            "sid-e",
            &self.out_tx,
            &mut self.cur_mode,
            &mut self.parked,
            &decision,
        )
    }
    fn answer(&mut self, answer: ManagedAnswer) -> bool {
        resolve_question(
            &self.store,
            &self.conv,
            "sid-e",
            &self.out_tx,
            &mut self.cur_mode,
            &mut self.acc,
            &mut self.parked,
            &answer,
        )
    }
    fn sent(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.out_rx.try_recv().ok()).collect()
    }
    fn pending(&self) -> Option<Pending> {
        self.store.get("sid-e").unwrap().pending().cloned()
    }
    fn shown_id(&self) -> Option<String> {
        match self.pending()? {
            Pending::Approval { raw, .. } | Pending::Question { raw, .. } => {
                raw["pending_id"].as_str().map(str::to_owned)
            }
        }
    }
}

fn elicitation_request(id: &str, mut request: Value) -> Value {
    request["subtype"] = json!("elicitation");
    json!({ "type": "control_request", "request_id": id, "request": request })
}

fn approval_request(id: &str) -> Value {
    let mut request = bash_request();
    request["tool_use_id"] = json!(format!("tu-{id}"));
    json!({ "type": "control_request", "request_id": id, "request": request })
}

fn url_elicitation(id: &str) -> Value {
    elicitation_request(
        id,
        json!({ "mcp_server_name": "auth", "message": "Sign in", "mode": "url",
                    "url": "https://example.test/login", "elicitation_id": "el-1" }),
    )
}

fn option(n: u8) -> ManagedAnswer {
    ManagedAnswer {
        option: Some(n),
        ..Default::default()
    }
}

/// `control_request` frames captured from the real `claude` 2.1.332 in
/// stream-json mode (claudemon's argv) when a stdio MCP server sent
/// `elicitation/create`. Verbatim except the request ids.
const REAL_FORM_FRAME: &str = r#"{"type":"control_request","request_id":"e69ad6ac-form","request":{"subtype":"elicitation","mcp_server_name":"demo","message":"Pick deployment settings","mode":"form","requested_schema":{"type":"object","properties":{"env":{"type":"string","title":"Environment","enum":["staging","prod"]},"replicas":{"type":"integer","title":"Replicas","minimum":1,"maximum":9},"dry_run":{"type":"boolean","title":"Dry run"},"note":{"type":"string","title":"Note"}},"required":["env","replicas"]},"property_order":["env","replicas","dry_run","note"]}}"#;
const REAL_URL_FRAME: &str = r#"{"type":"control_request","request_id":"6253c245-url","request":{"subtype":"elicitation","mcp_server_name":"demo","message":"Sign in to Demo","mode":"url","url":"https://example.com/login","elicitation_id":"el-42"}}"#;

/// The replies must be in the exact shape the real CLI forwards to the
/// MCP server. Observed against claude 2.1.332: `{"action":"decline"}`
/// reached the server as `decline`, but `{"action":"decline",
/// "content":null}` and `{"action":"accept","content":null}` both reached
/// it as `cancel` — the CLI reads a null `content` as a malformed answer.
/// So a Decline, and a url card's Open, used to tell the server the user
/// had dismissed the dialog.
#[test]
fn real_cli_elicitation_frames_are_answered_in_the_shape_the_cli_forwards() {
    let mut l = Line::new(false);
    l.feed(serde_json::from_str(REAL_FORM_FRAME).unwrap());
    assert_eq!(l.cur_mode, SessionMode::Question);
    assert_eq!(l.shown_id().as_deref(), Some("e69ad6ac-form"));
    let Some(Pending::Question { questions, .. }) = l.pending() else {
        panic!("expected a question card, got {:?}", l.pending());
    };
    assert_eq!(questions.len(), 5, "four fields, then consent");
    assert!(questions
        .iter()
        .all(|q| q.elicitation.as_deref() == Some("demo")));
    // What the native card sends: labels and typed text, kinds tagged,
    // the optional fields left blank.
    assert!(l.answer(ManagedAnswer {
        answers: Some(vec![
            "prod".into(),
            "3".into(),
            String::new(),
            String::new(),
            "Submit".into(),
        ]),
        answer_kinds: Some(vec![
            "option".into(),
            "text".into(),
            "text".into(),
            "text".into(),
            "option".into(),
        ]),
        request_id: Some("e69ad6ac-form".into()),
        ..Default::default()
    }));
    let sent = l.sent();
    assert_eq!(sent[0]["response"]["request_id"], "e69ad6ac-form");
    // Typed per the schema: the integer is a number, not "3".
    assert_eq!(
        sent[0]["response"]["response"],
        json!({ "action": "accept", "content": { "env": "prod", "replicas": 3 } })
    );

    for (choice, reply) in [
        (1, json!({ "action": "accept" })),
        (2, json!({ "action": "decline" })),
    ] {
        l.feed(serde_json::from_str(REAL_URL_FRAME).unwrap());
        assert!(l.answer(option(choice)));
        let response = l.sent()[0]["response"]["response"].clone();
        assert_eq!(response, reply);
        assert!(
            response.get("content").is_none(),
            "no `content` key at all: the CLI reads null as malformed → cancel"
        );
    }
    // A form declined at the consent question: no content either.
    l.feed(serde_json::from_str(REAL_FORM_FRAME).unwrap());
    assert!(l.answer(ManagedAnswer {
        answers: Some(vec![
            "prod".into(),
            "3".into(),
            "".into(),
            "".into(),
            "Decline".into()
        ]),
        ..Default::default()
    }));
    assert_eq!(
        l.sent()[0]["response"]["response"],
        json!({ "action": "decline" })
    );
}

#[test]
fn a_form_elicitation_parks_as_questions_even_under_yolo() {
    let mut l = Line::new(true);
    l.feed(elicitation_request(
        "cli-e1",
        json!({
            "mcp_server_name": "jira", "message": "Which project?", "mode": "form",
            "requested_schema": { "type": "object", "properties": {
                "project_key": { "type": "string", "title": "Project key" },
                "urgent": { "type": "boolean" }
            }, "required": ["project_key"] },
            "property_order": ["urgent", "project_key"]
        }),
    ));
    assert!(l.sent().is_empty(), "never auto-answered, even under yolo");
    assert_eq!(l.cur_mode, SessionMode::Question);
    let Some(Pending::Question { questions, raw }) = l.pending() else {
        panic!("expected a question card, got {:?}", l.pending());
    };
    assert_eq!(raw["mcp_server_name"], "jira");
    assert_eq!(raw["pending_id"], "cli-e1");
    // The server's property order is kept; the consent question closes it.
    let headers: Vec<_> = questions
        .iter()
        .map(|q| q.header.clone().unwrap())
        .collect();
    assert_eq!(headers, ["urgent", "Project key", "jira asks"]);
    assert!(l.answer(ManagedAnswer {
        answers: Some(vec!["2".into(), "DOCS".into(), "Submit".into()]),
        ..Default::default()
    }));
    let sent = l.sent();
    assert_eq!(sent[0]["response"]["request_id"], "cli-e1");
    assert_eq!(
        sent[0]["response"]["response"],
        json!({ "action": "accept", "content": { "urgent": false, "project_key": "DOCS" } })
    );
    assert!(l.pending().is_none());
    assert_eq!(l.cur_mode, SessionMode::Responding);
}

#[test]
fn an_unsupported_elicitation_is_declined_with_a_notice() {
    let mut l = Line::new(false);
    for (id, request) in [
        (
            "cli-e2",
            json!({ "mcp_server_name": "jira", "message": "Nested?",
                    "requested_schema": { "type": "object", "properties": {
                        "who": { "type": "object", "properties": {} } } } }),
        ),
        (
            "cli-e3",
            json!({ "mcp_server_name": "auth", "mode": "url", "message": "x",
                        "url": "file:///etc/passwd" }),
        ),
    ] {
        l.feed(elicitation_request(id, request));
        let sent = l.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["response"]["request_id"], id);
        assert_eq!(sent[0]["response"]["subtype"], "success");
        assert_eq!(
            sent[0]["response"]["response"],
            json!({ "action": "decline" })
        );
        assert!(l.parked.is_empty());
    }
    let text = l
        .conv
        .snapshot("sid-e")
        .map(|(_, i)| serde_json::to_string(&i).unwrap())
        .unwrap();
    assert!(text.contains("can't show"), "{text}");
}

#[test]
fn questions_and_elicitations_queue_behind_each_other_never_cancelled() {
    let mut l = Line::new(false);
    l.feed(url_elicitation("cli-e3"));
    let Some(Pending::Question { questions, .. }) = l.pending() else {
        panic!("expected a question card");
    };
    assert_eq!(questions[0].options[0].label, "Open");
    // An AskUserQuestion arriving now queues: nothing is cancelled.
    l.feed(json!({ "type": "control_request", "request_id": "cli-q", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": { "questions": [ { "question": "Ok?", "options": [ { "label": "Yes" } ] } ] } } }));
    assert!(l.sent().is_empty(), "the elicitation is not superseded");
    assert_eq!(l.parked.len(), 2);
    assert_eq!(l.shown_id().as_deref(), Some("cli-e3"));
    // An answer naming the queued question (not on screen) is dropped.
    let mut early = option(1);
    early.request_id = Some("cli-q".into());
    assert!(!l.answer(early));
    assert!(l.sent().is_empty());
    // Answering the shown head answers it and shows the next.
    let mut open = option(1);
    open.request_id = Some("cli-e3".into());
    assert!(l.answer(open));
    let sent = l.sent();
    assert_eq!(sent[0]["response"]["request_id"], "cli-e3");
    assert_eq!(
        sent[0]["response"]["response"],
        json!({ "action": "accept" })
    );
    assert_eq!(l.shown_id().as_deref(), Some("cli-q"));
    assert!(l.answer(option(1)));
    assert_eq!(l.sent()[0]["response"]["request_id"], "cli-q");
    assert!(l.pending().is_none());
}

#[test]
fn a_turn_end_cancels_a_parked_elicitation_and_drops_the_rest() {
    let mut l = Line::new(false);
    l.feed(url_elicitation("cli-e1"));
    l.feed(json!({ "type": "control_request", "request_id": "cli-q", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": { "questions": [ { "question": "Ok?", "options": [ { "label": "Yes" } ] } ] } } }));
    l.feed(approval_request("cli-a1"));
    assert_eq!(l.parked.len(), 3);
    assert!(l.sent().is_empty());
    l.feed(
        json!({ "type": "result", "subtype": "success", "is_error": false,
                       "result": "done", "usage": { "input_tokens": 1, "output_tokens": 1 } }),
    );
    // The elicitation's MCP server is told nobody answered (`cancel`, the
    // CLI's own value for an abandoned dialog). AskUserQuestion and the
    // approval are dropped silently, as before the queues merged — the
    // CLI has already abandoned them.
    let sent = l.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["response"]["request_id"], "cli-e1");
    assert_eq!(
        sent[0]["response"]["response"],
        json!({ "action": "cancel" })
    );
    assert!(l.parked.is_empty());
    assert!(l.pending().is_none(), "the card is cleared");
    assert_eq!(l.cur_mode, SessionMode::Input);
}

#[test]
fn an_elicitation_queued_behind_an_approval_surfaces_once_it_is_decided() {
    let mut l = Line::new(false);
    l.feed(approval_request("cli-a1"));
    l.feed(url_elicitation("cli-e1"));
    assert_eq!(l.cur_mode, SessionMode::Approval);
    assert_eq!(l.shown_id().as_deref(), Some("cli-a1"));
    // An answer while the approval is shown is dropped.
    assert!(!l.answer(option(1)));
    assert!(l.decide(decide(true, None)));
    let sent = l.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["response"]["request_id"], "cli-a1");
    // The elicitation is the card now — never released to Responding
    // while the CLI is still blocked on it.
    assert_eq!(l.cur_mode, SessionMode::Question);
    assert_eq!(l.shown_id().as_deref(), Some("cli-e1"));
    // A decision now (no approval at the head) is dropped.
    assert!(!l.decide(decide(true, None)));
    assert!(l.sent().is_empty());
    assert!(l.answer(option(2)));
    assert_eq!(
        l.sent()[0]["response"]["response"],
        json!({ "action": "decline" })
    );
    assert!(l.pending().is_none());
}

#[test]
fn a_decision_binds_to_the_card_it_names_and_its_option() {
    let mut l = Line::new(false);
    l.feed(approval_request("cli-a1"));
    l.feed(approval_request("cli-a2"));
    // Two clients decide at once, both with an always option of the shown
    // card: the first applies, the second names a card no longer shown.
    let first = ManagedDecision {
        request_id: Some("cli-a1".into()),
        ..decide(true, Some("cli-a1:0"))
    };
    let second = first.clone();
    assert!(l.decide(first));
    assert!(!l.decide(second), "a stale decision never reaches cli-a2");
    let sent = l.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["response"]["response"]["updatedPermissions"][0]["rules"][0]["ruleContent"],
        "npm test:*"
    );
    assert_eq!(l.shown_id().as_deref(), Some("cli-a2"));
    // cli-a1's option id cannot grant anything on cli-a2.
    assert!(!l.decide(decide(true, Some("cli-a1:0"))));
    assert!(l.sent().is_empty());
    assert!(l.decide(decide(true, None)));
    assert_eq!(
        l.sent()[0]["response"]["response"],
        json!({ "behavior": "allow", "updatedInput": { "command": "npm test" } })
    );
}

#[test]
fn the_cli_reported_permission_mode_is_mirrored_on_the_session() {
    let mut l = Line::new(false);
    let mode = |l: &Line| l.store.get("sid-e").unwrap().permission_mode;
    assert_eq!(mode(&l), None);
    l.feed(
        json!({ "type": "system", "subtype": "init", "session_id": "x",
                       "permissionMode": "default", "tools": [] }),
    );
    assert_eq!(mode(&l).as_deref(), Some("default"));
    // An "Allow all edits this session" grant flips the CLI's mode, which
    // it reports on its next status frame.
    l.feed(
        json!({ "type": "system", "subtype": "status", "status": null,
                       "permissionMode": "acceptEdits" }),
    );
    assert_eq!(mode(&l).as_deref(), Some("acceptEdits"));
    let wire =
        crate::session::snapshot::SessionSnapshot::from_state(&l.store.get("sid-e").unwrap(), None)
            .to_value();
    assert_eq!(wire["permission_mode"], "acceptEdits");
}

/// A message steered into a reply is echoed when it is sent, so its own
/// answer directly follows that reply: a paragraph of its own, in the log
/// and in what clients stream, never glued to it. One reply's text blocks
/// and deltas still run together, and one after anything else starts clean.
#[test]
fn a_reply_right_after_another_starts_its_own_paragraph() {
    let mut line = Line::new(false);
    let mut deltas = line.conv.subscribe();
    let start = |id: &str| json!({"type":"stream_event","event":{"type":"message_start","message":{"id":id}}});
    let text = |text: &str| json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}});
    let result = || json!({"type":"result","subtype":"success","is_error":false});
    line.feed(start("m1"));
    line.feed(text("one\n"));
    // Steered in.
    line.conv.push(
        "sid-e",
        vec![ConversationItem::UserMessage {
            text: "reply ok".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }],
    );
    for frame in [text("two"), text(" three"), result(), start("m2")] {
        line.feed(frame);
    }
    for frame in [text("o"), text("k"), result()] {
        line.feed(frame);
    }
    let texts: Vec<_> = line.conv.snapshot("sid-e").unwrap().1;
    let texts: Vec<_> = texts
        .iter()
        .filter_map(|item| match item {
            ConversationItem::AssistantText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    // Another message is another item; the break stays for a client that runs
    // the two together.
    assert_eq!(texts, ["one\n", "two three", "\n\nok"]);
    let mut streamed = String::new();
    while let Ok(delta) = deltas.try_recv() {
        for item in delta.items {
            if let ConversationItem::AssistantText { text, .. } = item {
                streamed.push_str(&text);
            }
        }
    }
    assert_eq!(streamed, "one\ntwo three\n\nok");
}

#[test]
fn parallel_approval_does_not_clobber_a_live_question() {
    // Regression: the assistant emits AskUserQuestion + Bash in one turn.
    // The CLI sends the AskUserQuestion can_use_tool first (session parks a
    // Question), then the Bash can_use_tool. The Bash approval must NOT
    // overwrite the still-open question — otherwise the picker vanishes, the
    // question is never answered, and the CLI turn (hence the session) wedges.
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "sid-parallel-q";
    store.register_managed(sid, "/w", "claude");

    let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::default();
    let mut totals = StreamTotals::default();
    let yolo = AtomicBool::new(false);
    let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
    let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
    let mut bg_tasks_active = false;
    let mut idle_suppressed = false;

    // 1) AskUserQuestion arrives → session shows the picker.
    handle_line(
        &json!({ "type": "control_request", "request_id": "cli-q1", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": { "questions": [
                { "question": "Pick a color", "options": [ { "label": "Red" }, { "label": "Blue" } ] }
            ]}
        }}),
        &store,
        &conv,
        sid,
        &out_tx,
        &mut cur_mode,
        &mut acc,
        &mut totals,
        &yolo,
        &mut parked,
        &mut pending_controls,
        &mut bg_tasks_active,
        &mut idle_suppressed,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Question,
        "question should be displayed"
    );
    assert_eq!(parked.len(), 1, "question should be parked");

    // 2) A parallel Bash approval arrives while the question is still open.
    handle_line(
        &json!({ "type": "control_request", "request_id": "cli-b1", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "ls" }, "tool_use_id": "tu-b"
        }}),
        &store,
        &conv,
        sid,
        &out_tx,
        &mut cur_mode,
        &mut acc,
        &mut totals,
        &yolo,
        &mut parked,
        &mut pending_controls,
        &mut bg_tasks_active,
        &mut idle_suppressed,
    );

    // The question must survive: the approval parks silently behind it and
    // re-surfaces only once the question is answered (the arx branch).
    assert!(
        matches!(parked[0].kind, ParkedKind::Question),
        "question must stay the head"
    );
    assert_eq!(
        parked.len(),
        2,
        "the Bash approval should be queued behind it, not dropped"
    );
    assert_eq!(
        cur_mode,
        SessionMode::Question,
        "a parallel approval must not overwrite the live question"
    );
    let state = store.get(sid).expect("session state");
    assert_eq!(
        state.mode,
        SessionMode::Question,
        "store's displayed mode must stay Question"
    );
    assert!(
        matches!(state.pending(), Some(Pending::Question { .. })),
        "store's pending slot must still hold the Question, got {:?}",
        state.pending()
    );
}

/// The wedge: a `send_message` arriving mid-turn used to call
/// `set_managed_mode(Responding, None)` unconditionally, wiping the parked
/// approval card while the CLI stayed blocked on the unanswered
/// `can_use_tool`. The session then reported `responding` (clients:
/// "streaming") with `pending: null` forever — the manager could no longer
/// see that there was anything to answer, and the transcript stopped
/// growing. Same invariant as
/// `busy_never_demotes_a_parked_approval_or_question`, fourth site.
#[test]
fn a_user_send_never_wipes_a_parked_approval_or_question() {
    for (tool, input) in [
        ("Bash", json!({ "command": "ls" })),
        (
            "AskUserQuestion",
            json!({ "questions": [
                { "question": "Pick a color", "options": [ { "label": "Red" } ] }
            ]}),
        ),
    ] {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "sid-send-clobber";
        store.register_managed(sid, "/w", "claude");

        let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::default();
        let mut totals = StreamTotals::default();
        let yolo = AtomicBool::new(false);
        let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
        let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
        let mut bg_tasks_active = false;
        let mut idle_suppressed = false;

        // The CLI blocks on a permission handshake.
        handle_line(
            &json!({ "type": "control_request", "request_id": "cli-1", "request": {
                "subtype": "can_use_tool", "tool_name": tool,
                "input": input, "tool_use_id": "tu-1"
            }}),
            &store,
            &conv,
            sid,
            &out_tx,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo,
            &mut parked,
            &mut pending_controls,
            &mut bg_tasks_active,
            &mut idle_suppressed,
        );
        let parked_mode = cur_mode;
        assert!(
            parked_mode == SessionMode::Approval || parked_mode == SessionMode::Question,
            "{tool} should have parked a block, got {parked_mode:?}"
        );

        // The manager nudges the worker while it is parked.
        note_user_send(&store, sid, &mut cur_mode);

        assert_eq!(
            cur_mode, parked_mode,
            "the driver's own mode tracker must still say the agent is blocked"
        );
        let state = store.get(sid).expect("session state");
        assert_eq!(
            state.mode, parked_mode,
            "a user send must not report work while the CLI is blocked on the user"
        );
        assert!(
            state.pending().is_some(),
            "the pending card must survive — the parked request lives only in this \
                 driver, so without the card nothing can answer it and the session wedges"
        );
    }
}

/// The other half of that guard: a send to a genuinely idle session still
/// flips it to working, so the composer doesn't look dead after a nudge.
#[test]
fn a_user_send_to_an_idle_session_still_reports_work() {
    let store = SessionStore::new();
    let sid = "sid-send-idle";
    store.register_managed(sid, "/w", "claude");
    store.set_managed_mode(
        sid,
        SessionMode::Input,
        PendingWrite::Resolve(PendingOwner::Primary),
    );
    let mut cur_mode = SessionMode::Input;

    note_user_send(&store, sid, &mut cur_mode);

    assert_eq!(cur_mode, SessionMode::Responding);
    assert_eq!(
        store.get(sid).expect("session state").mode,
        SessionMode::Responding
    );
}

/// The "agent says working when it's not" latch, end to end through
/// handle_line. A `run_in_background` shell (a dev server, a poll loop)
/// keeps the CLI's background task set non-empty indefinitely; treating
/// that as "subagent running" suppressed the Idle of every later
/// turn-closing `result`, so an idle session claimed Responding for hours
/// (observed live). Ambient tasks must count on the wire and change
/// nothing else; only `local_agent` tasks hold busy — and when they drain
/// with a shell still live (so no trailing `result` ever comes), the
/// swallowed Idle must be paid immediately.
#[test]
fn background_shell_never_latches_responding_and_agent_drain_pays_idle() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "sid-bg-latch";
    store.register_managed(sid, "/w", "claude");

    let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::default();
    let mut totals = StreamTotals::default();
    let yolo = AtomicBool::new(false);
    let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
    let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
    let mut bg_tasks_active = false;
    let mut idle_suppressed = false;
    let run = |value: &Value,
               cur_mode: &mut SessionMode,
               bg: &mut bool,
               sup: &mut bool,
               pa: &mut VecDeque<ParkedCanUse>,
               pc: &mut HashMap<String, PendingControl>,
               acc: &mut UsageAcc,
               totals: &mut StreamTotals| {
        handle_line(
            value, &store, &conv, sid, &out_tx, cur_mode, acc, totals, &yolo, pa, pc, bg, sup,
        );
    };

    // Turn 1: the agent launches a background SHELL mid-turn…
    run(
        &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" }] }),
        &mut cur_mode,
        &mut bg_tasks_active,
        &mut idle_suppressed,
        &mut parked,
        &mut pending_controls,
        &mut acc,
        &mut totals,
    );
    assert!(!bg_tasks_active, "a shell must not hold the session busy");
    assert_eq!(
        store.get(sid).unwrap().background_tasks,
        1,
        "…but it must show on the wire"
    );

    // …and the turn ends while the shell lives on: the session must idle.
    run(
        &json!({ "type": "result", "subtype": "success", "is_error": false }),
        &mut cur_mode,
        &mut bg_tasks_active,
        &mut idle_suppressed,
        &mut parked,
        &mut pending_controls,
        &mut acc,
        &mut totals,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Input,
        "turn end with only a background shell live must idle (the latch)"
    );

    // Turn 2: an async SUBAGENT dispatches (shell still live) — busy holds
    // across the dispatch turn's result…
    run(
        &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" },
                          { "task_id": "ag", "task_type": "local_agent" }] }),
        &mut cur_mode,
        &mut bg_tasks_active,
        &mut idle_suppressed,
        &mut parked,
        &mut pending_controls,
        &mut acc,
        &mut totals,
    );
    assert!(bg_tasks_active, "a live subagent holds the session busy");
    assert_eq!(cur_mode, SessionMode::Responding);
    run(
        &json!({ "type": "result", "subtype": "success", "is_error": false }),
        &mut cur_mode,
        &mut bg_tasks_active,
        &mut idle_suppressed,
        &mut parked,
        &mut pending_controls,
        &mut acc,
        &mut totals,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Responding,
        "dispatch-turn result must stay busy mid-subagent"
    );
    assert!(idle_suppressed, "the swallowed Idle must be remembered");

    // …and when the subagent drains but the shell remains (so the CLI never
    // empties the set and no trailing result comes), the idle debt is paid.
    run(
        &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" }] }),
        &mut cur_mode,
        &mut bg_tasks_active,
        &mut idle_suppressed,
        &mut parked,
        &mut pending_controls,
        &mut acc,
        &mut totals,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Input,
        "subagent drain with a shell still live must pay the suppressed idle"
    );
    assert!(!idle_suppressed);
    assert_eq!(store.get(sid).unwrap().background_tasks, 1);
    assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
}

/// The other half of the flap, end to end through `handle_line`: a parent
/// that has delegated to an in-process TEAMMATE must not report finished
/// on its dispatch turn's `result`. Before `AGENT_TASK_TYPES` this frame
/// classified as ambient, so the parent idled mid-subagent — and on the
/// desktop that idle is the working→idle edge that fires the "worker
/// finished" wake, so the manager was told a still-running worker was done.
#[test]
fn teammate_dispatch_result_does_not_idle_the_parent() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "sid-teammate";
    store.register_managed(sid, "/w", "claude");

    let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::default();
    let mut totals = StreamTotals::default();
    let yolo = AtomicBool::new(false);
    let mut pa: VecDeque<ParkedCanUse> = VecDeque::new();
    let mut pc: HashMap<String, PendingControl> = HashMap::new();
    let mut bg = false;
    let mut sup = false;
    let mut feed = |value: Value,
                    cur_mode: &mut SessionMode,
                    bg: &mut bool,
                    sup: &mut bool,
                    acc: &mut UsageAcc,
                    totals: &mut StreamTotals| {
        handle_line(
            &value, &store, &conv, sid, &out_tx, cur_mode, acc, totals, &yolo, &mut pa, &mut pc,
            bg, sup,
        );
    };

    feed(
        json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "tm", "task_type": "in_process_teammate" }] }),
        &mut cur_mode,
        &mut bg,
        &mut sup,
        &mut acc,
        &mut totals,
    );
    assert!(bg, "a live teammate holds the parent busy");

    feed(
        json!({ "type": "result", "subtype": "success", "is_error": false }),
        &mut cur_mode,
        &mut bg,
        &mut sup,
        &mut acc,
        &mut totals,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Responding,
        "the dispatch result must not idle a parent whose teammate is still working"
    );
    assert!(sup, "the swallowed Idle must be remembered for the drain");

    // The teammate drains: the real idle rides in.
    feed(
        json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }),
        &mut cur_mode,
        &mut bg,
        &mut sup,
        &mut acc,
        &mut totals,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Input,
        "drain pays the suppressed idle"
    );
    assert_eq!(store.get(sid).unwrap().background_tasks, 0);
}

/// A scratch directory that removes itself, so a panicking test leaves
/// nothing behind in /tmp (a per-user-quota tmpfs on this project's
/// machines — see `crate::testtmp`).
#[cfg(unix)]
struct ScratchDir(std::path::PathBuf);

#[cfg(unix)]
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A stand-in `claude` that speaks the exact headless stream-json control
/// protocol `run_session` drives: it blocks on a `can_use_tool` permission
/// handshake for the first user message, acknowledges any later message
/// while still blocked (a real CLI keeps streaming liveness frames), and
/// only closes the turn once it receives the `control_response`.
///
/// A shell script rather than a mock: the point of this test is that the
/// wedge is unreachable through real pipes, a real child process and the
/// real driver loop, not that a hand-fed `handle_line` behaves.
#[cfg(unix)]
fn write_blocking_stub(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-claude");
    std::fs::write(
            &path,
            r#"#!/bin/sh
# Ignores argv (build_argv's flags are exercised by their own tests).
asked=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      if [ "$asked" = 0 ]; then
        asked=1
        # Block on a permission handshake, exactly as the CLI does for a tool
        # call outside the allowed working directories.
        printf '%s\n' '{"type":"control_request","request_id":"cli-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls /"},"tool_use_id":"tu-1"}}'
      else
        # A nudge arriving mid-block. The CLI is still waiting on the
        # unanswered request, but it keeps emitting liveness frames.
        printf '%s\n' '{"type":"system","subtype":"status","status":"requesting"}'
        printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}}}'
        printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"ack-nudge"}}}'
      fi
      ;;
    *'"subtype":"success"'*)
      # The approval came back — the turn can finish.
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#,
        )
        .expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&path)
        .expect("stub metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
    path
}

/// Poll `cond` until it holds or the deadline passes. Returns whether it
/// held, so callers assert with their own message.
#[cfg(unix)]
async fn settles(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..600 {
        if cond() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    cond()
}

/// **The wedge, end to end.** Everything above this is a unit test over
/// `handle_line`; this drives a real child process over real pipes through
/// the real `run_session` loop, and reaches it through the same two public
/// store entry points the daemon's HTTP handlers use (`submit_message` for
/// `POST /message`, `submit_managed_decision` for `POST /approve`). The
/// only stand-in is the `claude` binary itself.
///
/// The sequence that cost this project four worker sessions:
///   1. the CLI blocks on `can_use_tool` — the session parks an approval;
///   2. a manager nudges the worker mid-block (`POST /message`);
///   3. the CLI, still blocked, streams liveness frames.
///
/// Either (2) or (3) used to write `Responding`/`pending: null`. The card
/// only ever existed inside this driver, so once it was gone nothing could
/// answer the CLI: the worker reported "streaming" forever and its
/// transcript stopped growing. The approval must survive both, and must
/// still be answerable afterwards.
#[cfg(unix)]
#[tokio::test]
async fn a_blocked_session_survives_a_nudge_and_is_still_answerable() {
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-e2e-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let bin = write_blocking_stub(&dir.0);

    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "e2e-blocked";
    // Exactly what `daemon::spawn` does before handing over to the driver.
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );

    assert!(
        settles(|| store.is_managed(sid)).await,
        "the driver never registered its input channel"
    );
    assert!(
        matches!(
            store.submit_message(sid, "read something".into()),
            crate::session::MessageOutcome::Sent
        ),
        "the first prompt should reach the driver"
    );

    // 1. The CLI blocks on the permission handshake.
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.mode == SessionMode::Approval))
        .await,
        "the can_use_tool frame should have parked an approval, got {:?}",
        store.get(sid).map(|s| s.mode)
    );
    assert!(
        store.get(sid).is_some_and(|s| s.pending().is_some()),
        "a parked approval must carry the card that answers it"
    );

    // 2. A manager nudges the blocked worker, and 3. the CLI answers with
    // liveness frames while still blocked. The ack is the observable that
    // the driver has fully processed both.
    assert!(
        matches!(
            store.submit_message(sid, "any update?".into()),
            crate::session::MessageOutcome::Sent
        ),
        "the nudge should reach the driver"
    );
    assert!(
        settles(|| conv.snapshot(sid).is_some_and(|(_, items)| items
            .iter()
            .any(|i| format!("{i:?}").contains("ack-nudge"))))
        .await,
        "the driver never processed the nudge + the liveness frames after it"
    );

    let blocked = store.get(sid).expect("session state");
    assert_eq!(
        blocked.mode,
        SessionMode::Approval,
        "the session must still report that it is blocked on the user — reporting \
             `responding` here is the lying-state half of the wedge"
    );
    assert!(
        blocked.pending().is_some(),
        "the approval card must survive the nudge — it lives only inside this driver, \
             so once it is gone nothing can answer the CLI and the worker wedges silently"
    );

    // The card is still real: answering it unblocks the CLI for good.
    assert!(
        store.submit_managed_decision(sid, true),
        "the parked approval should still be answerable"
    );
    assert!(
        settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
        "the CLI should have finished its turn once the approval was answered, got {:?}",
        store.get(sid).map(|s| s.mode)
    );
    assert!(
        store.get(sid).is_some_and(|s| s.pending().is_none()),
        "a finished turn leaves no phantom card"
    );

    store.terminate_managed(sid);
}

/// "Always allow" and an MCP form elicitation through the real driver
/// loop: the stub records the two `control_response`s it receives.
#[cfg(unix)]
#[tokio::test]
async fn always_and_an_elicitation_answer_reach_the_cli_end_to_end() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-e2e-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let log = dir.0.join("responses.log");
    let bin = dir.0.join("stub-claude-always");
    let script = r#"#!/bin/sh
LOG='__LOG__'
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' '{"type":"control_request","request_id":"cli-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"npm test"},"tool_use_id":"tu-1","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}]}}'
      ;;
    *'"request_id":"cli-1"'*)
      printf '%s\n' "$line" >> "$LOG"
      printf '%s\n' '{"type":"control_request","request_id":"cli-2","request":{"subtype":"elicitation","mcp_server_name":"jira","message":"Key?","mode":"form","requested_schema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}}}'
      ;;
    *'"request_id":"cli-2"'*)
      printf '%s\n' "$line" >> "$LOG"
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#
        .replace("__LOG__", &log.to_string_lossy());
    std::fs::write(&bin, script).expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&bin)
        .expect("stub metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).expect("chmod the stub CLI");

    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "e2e-always";
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    assert!(matches!(
        store.submit_message(sid, "run the tests".into()),
        crate::session::MessageOutcome::Sent
    ));
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.mode == SessionMode::Approval))
        .await
    );
    let card = store.get(sid).and_then(|s| s.pending().cloned());
    let Some(Pending::Approval { raw, .. }) = card else {
        panic!("expected an approval card, got {card:?}");
    };
    assert_eq!(
        raw["always_options"][0]["label"],
        "Always allow Bash(npm test:*) this session"
    );
    // What `POST /approve {decision:"yes", alwaysOption}` sends.
    let option = raw["always_options"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(option, "cli-1:0");
    assert!(store.submit_managed_decision(
        sid,
        crate::session::ManagedDecision {
            approve: true,
            always_option: Some(option),
            request_id: Some("cli-1".into()),
            ..Default::default()
        }
    ));
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.mode == SessionMode::Question))
        .await
    );
    assert!(store.submit_managed_answer(
        sid,
        ManagedAnswer {
            answers: Some(vec!["ABC-1".into(), "Submit".into()]),
            ..Default::default()
        }
    ));
    assert!(
        settles(|| std::fs::read_to_string(&log).is_ok_and(|l| l.lines().count() >= 2)).await,
        "the stub never received both answers"
    );
    let lines: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines[0]["response"]["response"],
        json!({
            "behavior": "allow",
            "updatedInput": { "command": "npm test" },
            "updatedPermissions": [ { "type": "addRules",
                "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
                "behavior": "allow", "destination": "session" } ],
            "decisionClassification": "user_permanent"
        })
    );
    assert_eq!(
        lines[1]["response"]["response"],
        json!({ "action": "accept", "content": { "key": "ABC-1" } })
    );
    store.terminate_managed(sid);
}

/// The role instructions reach Claude ONCE, as its system prompt, and the
/// first user message it is sent is exactly what the user typed: the CLI's
/// transcript (what a restored conversation replays) never holds the
/// preamble. Real child, real pipes, real driver loop.
#[cfg(unix)]
#[tokio::test]
async fn instructions_reach_claude_once_as_its_system_prompt() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-e2e-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let argv_log = dir.0.join("argv.log");
    let stdin_log = dir.0.join("stdin.log");
    let bin = dir.0.join("stub-claude-preamble");
    let script = r#"#!/bin/sh
[ "$1" = "--print" ] || exit 0
for arg in "$@"; do printf '%s\0' "$arg" >> '__ARGV__'; done
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' "$line" >> '__STDIN__'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"hi","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#
    .replace("__ARGV__", &argv_log.to_string_lossy())
    .replace("__STDIN__", &stdin_log.to_string_lossy());
    std::fs::write(&bin, script).expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&bin)
        .expect("stub metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).expect("chmod the stub CLI");

    let preamble = "You are running inside Workspacer session e2e-preamble with access to the local workspacer MCP facade.\nDOCTRINE\n\nMORE DOCTRINE";
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "e2e-preamble";
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: None,
            fork_session: false,
            resume_at: None,
            // What the hub sends for a Claude launch: the same text already
            // in the args, and again as `instructions`.
            extra_args: vec!["--append-system-prompt".into(), preamble.into()],
            env: HashMap::new(),
            yolo: false,
            facade: Facade {
                mcp_url: None,
                instructions: Some(preamble.into()),
            },
            outside: None,
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    for text in ["say hi", "and again"] {
        assert!(matches!(
            store.submit_message(sid, text.into()),
            crate::session::MessageOutcome::Sent
        ));
        assert!(settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await);
    }
    assert!(
        settles(|| std::fs::read_to_string(&stdin_log).is_ok_and(|l| l.lines().count() >= 2)).await,
        "the stub never received both messages"
    );
    let sent: Vec<String> = std::fs::read_to_string(&stdin_log)
        .unwrap()
        .lines()
        .map(|line| {
            let frame: Value = serde_json::from_str(line).unwrap();
            let content = &frame["message"]["content"];
            content.as_str().map(str::to_owned).unwrap_or_else(|| {
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect()
            })
        })
        .collect();
    assert_eq!(sent, ["say hi", "and again"]);
    let argv = std::fs::read_to_string(&argv_log).unwrap();
    let argv: Vec<&str> = argv.split('\0').filter(|a| !a.is_empty()).collect();
    let prompts: Vec<&str> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--append-system-prompt")
        .map(|pair| pair[1])
        .collect();
    assert_eq!(
        prompts,
        [preamble],
        "one system prompt, holding the preamble once"
    );
    store.terminate_managed(sid);
}

/// A stand-in `claude` that launches a REAL background shell the way the
/// CLI does (a direct child whose stdout is `<cwd>/<sid>/tasks/t1.output`),
/// reports it with the frame shapes captured from CLI 2.1.286, and answers
/// a `stop_task` control request by killing it and emitting the same
/// `task_updated {killed}` + `task_notification {stopped}` + success the
/// real CLI sent.
#[cfg(unix)]
fn write_task_stub(dir: &std::path::Path, sid: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-claude-tasks");
    let script = r#"#!/bin/sh
SID=__SID__
out="$PWD/$SID/tasks/t1.output"
mkdir -p "$PWD/$SID/tasks"
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      (echo started; exec sleep 30) > "$out" 2>&1 &
      bg=$!
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[{\"task_id\":\"t1\",\"task_type\":\"local_bash\",\"description\":\"sleep 30\"}],\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"t1\",\"tool_use_id\":\"tu-bg\",\"description\":\"sleep 30\",\"is_backgrounded\":true,\"task_type\":\"local_bash\",\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"tool_use_id\":\"tu-bg\",\"type\":\"tool_result\",\"content\":\"Command running in background with ID: t1. Output is being written to: $out. You will be notified when it completes.\",\"is_error\":false}]},\"parent_tool_use_id\":null,\"session_id\":\"$SID\",\"tool_use_result\":{\"backgroundTaskId\":\"t1\"}}"
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
    *'"subtype":"stop_task"'*)
      rid=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      kill "$bg" 2>/dev/null
      # The CLI stamps the real end time; a fixed one ages out of retention.
      ended="$(date +%s)000"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[],\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_updated\",\"task_id\":\"t1\",\"patch\":{\"status\":\"killed\",\"end_time\":$ended},\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_notification\",\"task_id\":\"t1\",\"tool_use_id\":\"tu-bg\",\"status\":\"stopped\",\"output_file\":\"$out\",\"summary\":\"sleep 30\",\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$rid\",\"response\":{}}}"
      ;;
  esac
done
kill "$bg" 2>/dev/null
"#
        .replace("__SID__", sid);
    std::fs::write(&path, script).expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&path)
        .expect("stub metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
    path
}

/// A stub `claude` speaking the history-control shapes observed live on
/// CLI 2.1.299: user frames are replayed (`isReplay`) with their uuid, a
/// turn streams thinking then text, `/compact` brackets a
/// `compact_boundary`, and `rewind_files` answers a dry run with a result
/// and a real one with the CLI's no-checkpoint error. It records its argv
/// and checkpointing env for the test to read.
#[cfg(unix)]
fn write_history_stub(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-claude-history");
    let script = r#"#!/bin/sh
printf '%s\n' "$*" > "$PWD/argv.txt"
printf '%s\n' "$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" > "$PWD/env.txt"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"rewind_files"'*)
      rid=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      case "$line" in
        *'"dry_run":true'*)
          printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$rid\",\"response\":{\"canRewind\":true,\"filesChanged\":[\"a.txt\"],\"insertions\":0,\"deletions\":1}}}" ;;
        *)
          printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"$rid\",\"error\":\"No file checkpoint found for this message.\"}}" ;;
      esac
      ;;
    *'"type":"control_request"'*) ;;
    *'"text":"/compact'*)
      printf '%s\n' '{"type":"system","subtype":"status","status":"compacting"}'
      printf '%s\n' '{"type":"system","subtype":"status","status":null,"compact_result":"success"}'
      printf '%s\n' '{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":25000,"post_tokens":2764}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0},"total_cost_usd":0.01}'
      ;;
    *'"type":"user"'*)
      uuid=$(printf '%s' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')
      printf '%s\n' "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]},\"parent_tool_use_id\":null,\"uuid\":\"$uuid\",\"isReplay\":true}"
      printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1","model":"claude-haiku-5-5"}}}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think."}}}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello"}}}'
      printf '%s\n' '{"type":"assistant","message":{"id":"msg_1","model":"claude-haiku-5-5","content":[{"type":"thinking","thinking":"Let me think.","signature":"s"}]}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Hello","usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#;
    std::fs::write(&path, script).expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&path)
        .expect("stub metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
    path
}

/// A message sent while a turn runs (a steer) is echoed WITHOUT a uuid:
/// the CLI files it under its own, so nothing can rewind or fork at it.
/// A message that starts a turn keeps the uuid it was sent with. The steer
/// names its receipts instead, and only its receipt says the agent holds it
/// behind the turn: the CLI queues the one that starts a turn just the same.
#[cfg(unix)]
#[tokio::test]
async fn a_steered_message_carries_no_uuid() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-steer-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    // The first prompt opens a turn that only the second one closes.
    let bin = dir.0.join("stub-claude-steer");
    std::fs::write(
            &bin,
            r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n+1))
      u=$(printf '%s' "$line" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
      printf '%s\n' "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$u\",\"state\":\"queued\"}"
      if [ "$n" = 1 ]; then
        printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","model":"claude-haiku-5-5"}}}'
      else
        printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0}'
      fi
      ;;
  esac
done
"#,
        )
        .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sid = "e2e-steer";
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    let users = || {
        conv.snapshot(sid)
            .map(|(_, items)| items)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|i| match i {
                ConversationItem::UserMessage {
                    text,
                    uuid,
                    receipt_uuid,
                    ..
                } => Some((text, uuid, receipt_uuid)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    store.submit_message(sid, "first".into());
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.mode == SessionMode::Responding)
            && users().len() == 1)
        .await
    );
    store.submit_message(sid, "steered".into());
    assert!(settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await);
    let users = users();
    assert_eq!(users.len(), 2, "{users:?}");
    assert!(
        users[0].1.is_some(),
        "a turn-starting message keeps its uuid"
    );
    assert_eq!((users[1].0.as_str(), &users[1].1), ("steered", &None));
    assert_eq!(users[0].2, None);
    let receipts = store.get(sid).unwrap().provider_status.message_receipts;
    let mid_turn = |uuid: &Option<String>| {
        let mut named = receipts.iter().filter(|r| Some(&r.uuid) == uuid.as_ref());
        named.next().map(|r| (r.state.as_str(), r.mid_turn))
    };
    assert_eq!(mid_turn(&users[0].1), Some(("queued", false)));
    assert_eq!(mid_turn(&users[1].2), Some(("queued", true)));
    store.terminate_managed(sid);
}

/// History controls end to end through the real driver: the user echo
/// carries the uuid its frame was sent with (and the CLI's replay of it
/// renders nothing twice), thinking lands once as reasoning, `/compact`
/// marks the boundary and counts it, and `rewind_files` answers with the
/// CLI's own verdict.
#[cfg(unix)]
#[tokio::test]
async fn history_controls_round_trip_through_the_driver() {
    let dir = ScratchDir(
        std::env::temp_dir().join(format!("claudemon-history-{}", uuid::Uuid::new_v4())),
    );
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let sid = "e2e-history";
    let bin = write_history_stub(&dir.0);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    assert!(matches!(
        store.submit_message(sid, "hi".into()),
        crate::session::MessageOutcome::Sent
    ));
    let items = || {
        conv.snapshot(sid)
            .map(|(_, items)| items)
            .unwrap_or_default()
    };
    assert!(
        settles(
            || store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)
                && items()
                    .iter()
                    .any(|i| matches!(i, ConversationItem::AssistantText { .. }))
        )
        .await
    );
    let argv = std::fs::read_to_string(dir.0.join("argv.txt")).unwrap();
    assert!(argv.contains("--replay-user-messages"), "{argv}");
    assert_eq!(
        std::fs::read_to_string(dir.0.join("env.txt"))
            .unwrap()
            .trim(),
        "true"
    );
    let snapshot = items();
    let users: Vec<_> = snapshot
        .iter()
        .filter_map(|i| match i {
            ConversationItem::UserMessage { uuid, .. } => Some(uuid.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 1, "the replayed frame is not a second message");
    let uuid = users[0].clone().expect("the echo carries the sent uuid");
    let reasoning: Vec<_> = snapshot
        .iter()
        .filter_map(|i| match i {
            ConversationItem::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning, vec!["Let me think."]);
    assert!(snapshot
        .iter()
        .any(|i| matches!(i, ConversationItem::AssistantText { text, .. } if text == "Hello")));

    let control = store.managed_session_control(sid).expect("history control");
    let ask = |action| {
        let control = control.clone();
        async move {
            let (reply, verdict) = tokio::sync::oneshot::channel();
            control
                .send(ManagedSessionControl { action, reply })
                .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), verdict)
                .await
                .expect("answered")
                .expect("driver replied")
        }
    };
    assert_eq!(
        ask(SessionControlAction::Compact { instructions: None }).await,
        Ok(json!({ "queued": true }))
    );
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.compaction_count == 1 && !s.compacting))
        .await
    );
    assert!(store.get(sid).unwrap().last_compact_at.is_some());
    let snapshot = items();
    assert!(snapshot.iter().any(|i| matches!(i,
            ConversationItem::SlashCommand { name, .. } if name == "compact")));
    assert!(snapshot.iter().any(|i| matches!(i,
            ConversationItem::Compaction { trigger: Some(t), pre_tokens: Some(25000), post_tokens: Some(2764), .. }
                if t == "manual")));

    let preview = ask(SessionControlAction::RewindFiles {
        user_message_id: uuid.clone(),
        dry_run: true,
    })
    .await
    .expect("a dry run succeeds");
    assert_eq!(preview["canRewind"], true);
    assert_eq!(preview["filesChanged"], json!(["a.txt"]));
    assert_eq!(
        ask(SessionControlAction::RewindFiles {
            user_message_id: uuid,
            dry_run: false,
        })
        .await,
        Err("No file checkpoint found for this message.".to_string())
    );
    let refused = ask(SessionControlAction::Revert {
        user_message_id: Some("x".into()),
        before_turn_id: None,
    })
    .await
    .unwrap_err();
    assert!(refused.contains("rewindFiles"), "{refused}");

    store.terminate_managed(sid);
}

/// A resume starts its CLI while the prior tasks are still being read, but
/// the driver takes input only once it has them: a task the first turn touches
/// must be found on the list.
///
/// The read is held here until the CLI is seen running, which is the order
/// a long transcript gives: the driver must wait for it all the same.
#[cfg(unix)]
#[tokio::test]
async fn a_resumed_session_takes_no_message_before_its_tasks_are_read() {
    use crate::session::conversation::tests::transcript_fixture;
    use std::os::unix::fs::PermissionsExt;
    let (_transcript, path) = transcript_fixture(&prior_tasks());
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-seed-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let log = dir.0.join("stdin.jsonl");
    let logging = write_logging_stub(&dir.0, &log);
    // The logging stub behind a wrapper that says when the SESSION's CLI
    // (not the driver's `--version` probe) has started.
    let started = dir.0.join("started");
    let bin = dir.0.join("stub-claude-started");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.0 (Claude Code)'; exit 0 ;; esac\n: > '{}'\nexec '{}' \"$@\"\n",
            started.display(),
            logging.display()
        ),
    )
    .expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).unwrap();
    let sid = "resumed-live";
    let seed = super::driver::seed_hold::hold(sid);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.hydrate(vec![crate::store::RestoredSession {
        id: sid.into(),
        cwd: Some(dir.0.to_string_lossy().into_owned()),
        tool_calls: 0,
        created_at: 1000,
        last_event_at: 2000,
        user_prompt_count: 1,
        model: None,
        requested_model: None,
        requested_selection: None,
        transcript_path: Some(path),
        earlier_transcripts: Vec::new(),
        may_be_anothers: false,
        config_root: None,
        provider: None,
        transport: None,
        conversation_on_record: false,
        surfaced_at: None,
        subagents: Vec::new(),
        last_turn: None,
    }]);
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: Some(sid.to_string()),
            fork_session: false,
            resume_at: None,
            extra_args: vec![],
            env: HashMap::new(),
            yolo: false,
            facade: Facade::default(),
            outside: None,
        },
    );
    // The CLI is up and its tasks are still unread: the driver has told it
    // nothing yet (no handshake, no message) and takes no input.
    assert!(
        settles(|| started.exists()).await,
        "the CLI starts beside the read"
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        logged(&log).is_empty(),
        "nothing reaches the CLI ahead of the tasks: {:?}",
        logged(&log)
    );
    assert!(store.get(sid).unwrap().plan.is_none());
    assert!(
        !matches!(
            store.submit_message(sid, "too early".into()),
            crate::session::MessageOutcome::Sent
        ),
        "no input is taken before the tasks are known"
    );
    seed.add_permits(1);
    // The handshake follows the read.
    assert!(settles(|| !logged(&log).is_empty()).await);
    assert_eq!(store.get(sid).unwrap().plan.unwrap().steps.len(), 1);
    assert!(
        !conv.has_conversation(sid),
        "the list is no part of what is said now"
    );
    assert!(matches!(
        store.submit_message(sid, "carry on from there".into()),
        crate::session::MessageOutcome::Sent
    ));
    assert!(settles(|| conv.has_conversation(sid)).await);
    let (_, items) = conv.snapshot(sid).unwrap();
    assert!(matches!(
        &items[0],
        ConversationItem::UserMessage { text, timestamp: Some(_), .. } if text == "carry on from there"
    ));
    // The CLI was started for a resume of this very session.
    assert!(settles(|| !logged(&log).is_empty()).await);
    store.terminate_managed(sid);
}

/// Idle shutdown end to end through the real driver: the quiet session's
/// CLI is wound down, the row ends Stopped with `stop_reason: "idle"`
/// (Paused, resumable), and a process the CLI started — an MCP server, a
/// background shell — dies with it instead of being orphaned.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn idle_shutdown_stops_the_cli_and_everything_it_started() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-idle-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let pidfile = dir.0.join("server.pid");
    let bin = dir.0.join("stub-claude-idle");
    // Starts a long-lived child (a stand-in MCP server), then reads stdin
    // until EOF like the real CLI. The driver's `--version` probe runs this
    // file too: it answers like the real CLI, starting nothing, so the
    // pidfile only ever names the SESSION's server (the probe's leaked sleep
    // used to win the pidfile under load, and the test watched the wrong pid).
    let script = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nsleep 600 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\nwhile IFS= read -r line; do :; done\n",
            pidfile.display()
        );
    std::fs::write(&bin, script).expect("writing the stub CLI");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sid = "idle-e2e";
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid) && pidfile.exists()).await);
    let server: i32 = settles_value(|| {
        std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|pid| pid.trim().parse().ok())
    })
    .await
    .expect("the stub's server pid");
    let alive = |pid: i32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| state != 'Z' && state != 'X')
        })
    };
    assert!(alive(server));

    assert_eq!(
        store.stop_idle_sessions(std::time::Duration::ZERO),
        vec![sid.to_string()]
    );
    assert!(
        settles(|| store
            .get(sid)
            .is_some_and(|s| s.mode == SessionMode::Stopped))
        .await,
        "the driver winds down and publishes the end"
    );
    assert_eq!(store.get(sid).unwrap().stop_reason.as_deref(), Some("idle"));
    assert!(
        settles(|| !alive(server)).await,
        "the CLI's child must not outlive the session"
    );
}

async fn settles_value<T>(mut value: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..600 {
        if let Some(value) = value() {
            return Some(value);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    value()
}

/// Background tasks end to end through the real driver: the list fills
/// from the frames, the shell's pid is PROVEN (Linux), the log is the
/// task's own file, `stop_task` round-trips through the control protocol,
/// and none of it moves the mode — an ambient shell never holds busy.
#[cfg(unix)]
#[tokio::test]
async fn background_task_list_pid_and_stop_task_round_trip() {
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-tasks-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let sid = "e2e-tasks";
    let bin = write_task_stub(&dir.0, sid);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    assert!(matches!(
        store.submit_message(sid, "start a server".into()),
        crate::session::MessageOutcome::Sent
    ));
    let task = |s: &SessionStore| {
        s.get(sid).and_then(|st| {
            st.background_task_list
                .iter()
                .find(|t| t.id == "t1")
                .cloned()
        })
    };
    assert!(
        settles(|| task(&store).is_some_and(|t| t.has_output)).await,
        "the launch result should name the task's output file: {:?}",
        task(&store)
    );
    // The proof can land after the frames: the shell may reach its redirect
    // only after the driver read them (see `retry_task_proofs`).
    #[cfg(target_os = "linux")]
    assert!(
        settles(|| task(&store).is_some_and(|t| t.pid.is_some())).await,
        "the shell's pid is provable on Linux: {:?}",
        task(&store)
    );
    assert!(
        settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
        "an ambient background shell must not hold the session busy"
    );
    let running = task(&store).unwrap();
    assert!(running.is_running());
    assert_eq!(running.description.as_deref(), Some("sleep 30"));
    let expected = dir.0.join(sid).join("tasks").join("t1.output");
    assert_eq!(running.output_file.as_deref(), Some(expected.as_path()));
    #[cfg(target_os = "linux")]
    {
        let pid = running.pid.expect("the shell's pid is provable on Linux");
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        assert!(
            String::from_utf8_lossy(&cmd).contains("sleep"),
            "the proven pid must be the task's own process"
        );
    }
    let read = crate::session::background_tasks::read_output(&expected, Some(0), 1024)
        .expect("the log is readable");
    assert_eq!(read.text, "started\n");

    // Stop through the CLI's own control request.
    let control = store
        .managed_task_control(sid)
        .expect("stream task control");
    let (reply, verdict) = tokio::sync::oneshot::channel();
    control
        .stop
        .send(ManagedTaskStop {
            task_id: "t1".into(),
            reply,
        })
        .unwrap();
    let verdict = tokio::time::timeout(std::time::Duration::from_secs(5), verdict)
        .await
        .expect("stop_task answered")
        .expect("driver replied");
    assert_eq!(verdict, Ok(()));
    let stopped = task(&store).unwrap();
    assert_eq!(stopped.status, "stopped");
    assert!(stopped.ended_at.is_some());
    assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);

    // A task that is no longer running is refused without asking the CLI.
    let (reply, verdict) = tokio::sync::oneshot::channel();
    control
        .stop
        .send(ManagedTaskStop {
            task_id: "t1".into(),
            reply,
        })
        .unwrap();
    assert!(verdict.await.unwrap().is_err());

    store.terminate_managed(sid);
}

/// A shell that reaches its redirect only after the driver has read the
/// task's frames (what a loaded machine does to a real CLI) is still proven:
/// no later frame names the task, so the proof must not hang on one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_shell_slower_than_its_task_frames_is_still_proven() {
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-tasks-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let sid = "e2e-slow-shell";
    let bin = write_task_stub(&dir.0, sid);
    let script = std::fs::read_to_string(&bin).unwrap();
    let launch = r#"(echo started; exec sleep 30) > "$out" 2>&1 &"#;
    assert!(script.contains(launch));
    std::fs::write(
        &bin,
        script.replace(launch, r#"(sleep 1; exec sleep 30 > "$out" 2>&1) &"#),
    )
    .unwrap();
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
    store.set_transport(sid, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: sid.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    assert!(settles(|| store.is_managed(sid)).await);
    assert!(matches!(
        store.submit_message(sid, "start a server".into()),
        crate::session::MessageOutcome::Sent
    ));
    let task = |s: &SessionStore| {
        s.get(sid).and_then(|st| {
            st.background_task_list
                .iter()
                .find(|t| t.id == "t1")
                .cloned()
        })
    };
    assert!(settles(|| task(&store).is_some_and(|t| t.has_output)).await);
    let pid = settles_value(|| task(&store).and_then(|t| t.pid))
        .await
        .expect("the shell is proven once it reaches its redirect");
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    assert!(String::from_utf8_lossy(&cmd).contains("sleep"));
    store.terminate_managed(sid);
}

/// A transcript's one task, in progress.
fn prior_tasks() -> Vec<Value> {
    vec![
        json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"tc1","name":"TaskCreate",
                 "input":{"subject":"Old task","description":"d","activeForm":"Doing old"}}]}}),
        json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tc1","content":"Task #1 created successfully: Old task"}]},
                "toolUseResult":{"task":{"id":"1","subject":"Old task"}}}),
        json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"tu1","name":"TaskUpdate",
                 "input":{"taskId":"1","status":"in_progress"}}]}}),
    ]
}

#[tokio::test]
async fn resume_continues_the_prior_task_list() {
    use crate::session::conversation::tests::transcript_fixture;
    let (_dir, path) = transcript_fixture(&prior_tasks());
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.hydrate(vec![crate::store::RestoredSession {
        id: "resumed-tasks".into(),
        cwd: Some("/work".into()),
        tool_calls: 0,
        created_at: 1000,
        last_event_at: 2000,
        user_prompt_count: 1,
        model: None,
        requested_model: None,
        requested_selection: None,
        transcript_path: Some(path),
        earlier_transcripts: Vec::new(),
        may_be_anothers: false,
        config_root: None,
        provider: None,
        transport: None,
        conversation_on_record: false,
        surfaced_at: None,
        subagents: Vec::new(),
        last_turn: None,
    }]);
    let tasks = resumed_tasks(&store, &conv, "resumed-tasks").await;
    let plan = store
        .get("resumed-tasks")
        .unwrap()
        .plan
        .expect("plan restored");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].status, PlanStatus::InProgress);

    // The live fold continues it: an update to the OLD id lands, and a new
    // create joins the list instead of replacing it.
    let mut totals = StreamTotals {
        tasks,
        ..StreamTotals::default()
    };
    let updates = translate(&task_update("1", "completed"), &mut totals);
    assert_eq!(plans(&updates)[0].steps[0].status, PlanStatus::Completed);
    translate(&task_create("tc2", "New task"), &mut totals);
    let updates = translate(&task_created("tc2", json!("2")), &mut totals);
    let plan = plans(&updates);
    assert_eq!(plan[0].steps.len(), 2);
    assert_eq!(plan[0].steps[0].content, "Old task");
    assert_eq!(plan[0].steps[1].content, "New task");
}

#[test]
fn the_turn_our_fallback_interrupt_aborted_does_not_flash_idle() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let sid = "sid-fallback";
    store.register_managed(sid, "/w", "claude");
    let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
    let mut cur_mode = SessionMode::Responding;
    let mut acc = UsageAcc::default();
    let mut totals = StreamTotals::default();
    totals.protocol.fallback_interrupt_owed = true;
    let yolo = AtomicBool::new(false);
    let mut pa: VecDeque<ParkedCanUse> = VecDeque::new();
    let mut pc: HashMap<String, PendingControl> = HashMap::new();
    let (mut bg, mut sup) = (false, false);
    let aborted = json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "terminal_reason": "aborted_streaming" });
    handle_line(
        &aborted,
        &store,
        &conv,
        sid,
        &out_tx,
        &mut cur_mode,
        &mut acc,
        &mut totals,
        &yolo,
        &mut pa,
        &mut pc,
        &mut bg,
        &mut sup,
    );
    assert_eq!(
        cur_mode,
        SessionMode::Responding,
        "our message's turn follows"
    );
    assert!(!totals.protocol.fallback_interrupt_owed);
    // That turn's own result idles as usual.
    let done = json!({ "type": "result", "subtype": "success", "is_error": false });
    handle_line(
        &done,
        &store,
        &conv,
        sid,
        &out_tx,
        &mut cur_mode,
        &mut acc,
        &mut totals,
        &yolo,
        &mut pa,
        &mut pc,
        &mut bg,
        &mut sup,
    );
    assert_eq!(cur_mode, SessionMode::Input);
}

/// A stand-in `claude` that appends every stdin line to `log` and answers
/// control requests: an `apply_flag_settings` naming `bogus` is refused,
/// one naming `silent` gets no answer at all, everything else succeeds.
/// It never emits `system/init`.
#[cfg(unix)]
fn write_logging_stub(dir: &std::path::Path, log: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("stub-claude-log");
    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"type":"control_request"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *bogus*) printf '%s\n' "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"error\",\"request_id\":\"$id\",\"error\":\"invalid effort level\"}}}}" ;;
        *silent*) ;;
        *) printf '%s\n' "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"$id\",\"response\":{{}}}}}}" ;;
      esac
      ;;
  esac
done
"#,
        log = log.display()
    );
    std::fs::write(&path, script).expect("writing the stub CLI");
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[cfg(unix)]
fn spawn_logging(
    tag: &str,
) -> (
    ScratchDir,
    SessionStore,
    ConversationStore,
    std::path::PathBuf,
) {
    let dir =
        ScratchDir(std::env::temp_dir().join(format!("claudemon-{tag}-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let log = dir.0.join("stdin.jsonl");
    let bin = write_logging_stub(&dir.0, &log);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(tag, &dir.0.to_string_lossy(), "claude");
    store.set_transport(tag, crate::session::state::Transport::Stream);
    spawn_session(
        store.clone(),
        conv.clone(),
        SpawnConfig {
            session_id: tag.to_string(),
            cwd: dir.0.to_string_lossy().to_string(),
            bin: bin.to_string_lossy().to_string(),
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
        },
    );
    (dir, store, conv, log)
}

#[cfg(unix)]
fn logged(log: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Before the CLI's first `system/init`, a `now` must not become an
/// interrupt: one landing before the first turn starts aborts that turn
/// and neither message is answered.
#[cfg(unix)]
#[tokio::test]
async fn a_now_before_init_is_sent_plain_and_never_interrupts() {
    let (_dir, store, _conv, log) = spawn_logging("pre-init-now");
    let sid = "pre-init-now";
    assert!(settles(|| store.is_managed(sid)).await);
    assert!(matches!(
        store.submit_message(sid, "first".into()),
        crate::session::MessageOutcome::Sent
    ));
    // The session reads as busy now (the first message is in flight)…
    assert!(matches!(
        store.submit_message_with(sid, "actually, stop".into(), Delivery::Now),
        crate::session::MessageOutcome::Sent
    ));
    assert!(
        settles(|| logged(&log).iter().filter(|v| v["type"] == "user").count() == 2).await,
        "both messages reach the CLI"
    );
    let frames = logged(&log);
    assert!(
        !frames
            .iter()
            .any(|v| v["request"]["subtype"] == "interrupt"),
        "no interrupt may be written before init: {frames:?}"
    );
    for user in frames.iter().filter(|v| v["type"] == "user") {
        assert!(user["uuid"].is_string());
        assert!(user.get("priority").is_none() && user.get("origin").is_none());
    }
    store.terminate_managed(sid);
}

/// Attached uploads reach the CLI's stdin as base64 image blocks ahead
/// of the text, in the one user frame.
#[cfg(unix)]
#[tokio::test]
async fn attached_images_reach_the_cli_as_image_blocks_before_the_text() {
    use crate::session::images::{self, tests as fixture, ImageUse};
    let (_dir, store, _conv, log) = spawn_logging("image-blocks");
    let sid = "image-blocks";
    assert!(settles(|| store.is_managed(sid)).await);
    assert_eq!(store.image_use(sid), ImageUse::Inline);
    let uploads = fixture::dir();
    let upload = fixture::put(&uploads, "m-1-abcdef01.png", &fixture::png(3, 4));
    let prepared = images::prepare_in(&[upload], ImageUse::Inline, &uploads).unwrap();
    assert!(matches!(
        store.submit_message_images(
            sid,
            "what is this?".into(),
            Delivery::Steer,
            crate::session::MessageSender::Human,
            prepared.clone(),
        ),
        crate::session::MessageOutcome::Sent
    ));
    assert!(settles(|| logged(&log).iter().any(|v| v["type"] == "user")).await);
    let frames = logged(&log);
    let user = frames.iter().find(|v| v["type"] == "user").unwrap();
    assert_eq!(
        user["message"]["content"],
        json!([
            { "type": "image", "source": { "type": "base64",
                "media_type": "image/png", "data": prepared[0].data } },
            { "type": "text", "text": "what is this?" }
        ])
    );
    store.terminate_managed(sid);
}

/// `/model`'s confirming path: the answer is the CLI's own verdict, and a
/// refusal never becomes a "⚠️ Error:" item in the conversation.
#[cfg(unix)]
#[tokio::test]
async fn live_switches_wait_for_the_clis_verdict() {
    use crate::session::ModelSwitch;
    let (_dir, store, conv, log) = spawn_logging("confirmed-switch");
    let sid = "confirmed-switch";
    assert!(settles(|| store.is_managed(sid)).await);
    let switch = |model: Option<&str>, effort: Option<&str>| ModelSwitch {
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
    };
    let wait = std::time::Duration::from_secs(5);
    assert_eq!(
        store
            .set_managed_model_confirmed(sid, switch(None, Some("low")), wait)
            .await,
        Some(Ok(()))
    );
    assert_eq!(
        store
            .set_managed_model_confirmed(sid, switch(Some("opus"), Some("high")), wait)
            .await,
        Some(Ok(()))
    );
    let refused = store
        .set_managed_model_confirmed(sid, switch(Some("opus"), Some("bogus")), wait)
        .await
        .expect("a confirming driver")
        .expect_err("the CLI refused the effort");
    assert!(refused.contains("bogus") && refused.contains("invalid effort level"));
    let unanswered = store
        .set_managed_model_confirmed(
            sid,
            switch(None, Some("silent")),
            std::time::Duration::from_millis(300),
        )
        .await
        .unwrap()
        .expect_err("no answer is not a success");
    assert!(unanswered.contains("did not confirm"));
    let sent = logged(&log);
    assert!(sent.iter().any(|v| v["request"]
        == json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })));
    // A fork of the session launches with what it runs now: the confirmed
    // switches, not the launch's values and not the refused one.
    let (reply, launch) = tokio::sync::oneshot::channel();
    let control = store.managed_session_control(sid).expect("session control");
    control
        .send(ManagedSessionControl {
            action: SessionControlAction::LaunchConfig,
            reply,
        })
        .unwrap();
    let launch = launch.await.unwrap().expect("a running session has one");
    assert_eq!(launch["session_id"], sid);
    assert_eq!(launch["effort"], "high");
    assert_eq!(launch["model"], "opus");
    let items = serde_json::to_string(&conv.snapshot(sid).map(|s| s.1)).unwrap();
    assert!(!items.contains("Error"), "{items}");
    // A session with no confirming driver falls back to the plain path.
    assert_eq!(
        store
            .set_managed_model_confirmed("nobody", switch(None, Some("low")), wait)
            .await,
        None
    );
    store.terminate_managed(sid);
}

// ── Reattach: replaying a shim journal ──────────────────────────────────────

mod replay {
    use super::*;
    use crate::agent_shim::{Record, Stream};
    use std::sync::Arc;

    fn out(value: Value) -> Record {
        Record {
            stream: Stream::Stdout,
            data: format!("{value}\n").into_bytes(),
        }
    }

    fn sent(value: Value) -> Record {
        Record {
            stream: Stream::Stdin,
            data: format!("{value}\n").into_bytes(),
        }
    }

    fn answer(id: &str) -> Value {
        json!({ "type": "control_response", "response": {
            "subtype": "success", "request_id": id,
            "response": { "behavior": "allow", "updatedInput": {} } } })
    }

    /// Replays into a fresh driver state, as a reattaching engine does.
    struct Replayed {
        line: Line,
        next_ctl: u64,
        sent_now: Vec<Value>,
        initialized: bool,
    }

    fn replay(yolo: bool, records: Vec<Record>) -> Replayed {
        replay_into(Line::new(yolo), yolo, records)
    }

    fn replay_into(mut line: Line, yolo: bool, records: Vec<Record>) -> Replayed {
        line.cur_mode = SessionMode::Input;
        let mut status = crate::providers::claude_status::ClaudeStatus::default();
        let yolo_live = Arc::new(AtomicBool::new(yolo));
        let (mut next_ctl, mut bg, mut idle) = (0, false, false);
        let initialized = replay_journal(
            records,
            &std::collections::HashSet::new(),
            &line.store,
            &line.conv,
            "sid-e",
            &line.out_tx,
            &mut status,
            &mut line.cur_mode,
            &mut line.acc,
            &mut line.totals,
            &yolo_live,
            &mut line.parked,
            &mut line.controls,
            &mut next_ctl,
            &mut bg,
            &mut idle,
        );
        let sent_now = line.sent();
        Replayed {
            line,
            next_ctl,
            sent_now,
            initialized,
        }
    }

    fn event(event: Value) -> Value {
        json!({ "type": "stream_event", "event": event, "parent_tool_use_id": null })
    }

    /// Frames as the CLI writes them: `type` first, `event` next. (`json!`
    /// sorts keys, which here gives another order.)
    fn cli_line(value: &Value) -> String {
        if value["type"] != "stream_event" {
            return format!("{value}\n");
        }
        let kind = &value["event"]["type"];
        let mut event = value["event"].as_object().unwrap().clone();
        event.remove("type");
        let event = Value::from(event).to_string();
        let mut rest = value.as_object().unwrap().clone();
        rest.remove("type");
        rest.remove("event");
        let rest = Value::from(rest).to_string();
        let comma = |s: &str| {
            if s == "{}" {
                "}".into()
            } else {
                format!(",{}", &s[1..])
            }
        };
        format!(
            "{{\"type\":\"stream_event\",\"event\":{{\"type\":{kind}{}{}\n",
            comma(&event),
            comma(&rest)
        )
    }

    /// One reply: thinking and text streamed, then both blocks whole.
    fn reply(id: &str) -> Vec<(Stream, String)> {
        let delta = |delta: Value| {
            event(json!({ "type": "content_block_delta", "index": 0, "delta": delta }))
        };
        let block = |block: Value| {
            json!({ "type": "assistant", "parent_tool_use_id": null, "message": {
                "id": id, "content": [block], "usage": { "input_tokens": 7, "output_tokens": 3 } } })
        };
        [
            event(json!({ "type": "message_start", "message": { "id": id, "model": "claude-opus-5-6" } })),
            delta(json!({ "type": "thinking_delta", "thinking": format!("think {id} ") })),
            delta(json!({ "type": "thinking_delta", "thinking": "more" })),
            block(json!({ "type": "thinking", "thinking": format!("think {id} more") })),
            delta(json!({ "type": "text_delta", "text": format!("text {id} ") })),
            delta(json!({ "type": "text_delta", "text": "and \\ \"on\"" })),
            block(json!({ "type": "text", "text": format!("text {id} and \\ \"on\"") })),
            block(json!({ "type": "tool_use", "id": format!("t-{id}"), "name": "Bash", "input": {} })),
        ]
        .iter()
        .map(|value| (Stream::Stdout, cli_line(value)))
        .collect()
    }

    /// A life with everything a replay rebuilds: turns, a subagent's stream
    /// inside the main one, an approval answered and one still open, control
    /// requests and stderr.
    fn eventful_life() -> Vec<(Stream, String)> {
        let out = |value: Value| (Stream::Stdout, cli_line(&value));
        let sent = |value: Value| (Stream::Stdin, cli_line(&value));
        let result = || {
            out(
                json!({ "type": "result", "subtype": "success", "is_error": false,
                "result": "done", "duration_ms": 1, "total_cost_usd": 0.01,
                "usage": { "input_tokens": 1, "output_tokens": 1 } }),
            )
        };
        let mut child = event(json!({ "type": "message_start", "message": { "id": "m-child" } }));
        child["parent_tool_use_id"] = json!("t-m2");
        let mut child_delta = event(json!({ "type": "content_block_delta", "index": 0,
            "delta": { "type": "text_delta", "text": "child" } }));
        child_delta["parent_tool_use_id"] = json!("t-m2");
        let mut life = vec![
            sent(json!({ "type": "control_request", "request_id": "wks-1",
                "request": { "subtype": "initialize", "hooks": null } })),
            out(json!({ "type": "control_response",
                "response": { "subtype": "success", "request_id": "wks-1", "response": {} } })),
            sent(user("first")),
            out(
                json!({ "type": "system", "subtype": "init", "model": "claude-opus-5-6",
                "permissionMode": "plan", "claude_code_version": "2.1.300" }),
            ),
        ];
        life.extend(reply("m1"));
        life.push((Stream::Stderr, "a warning, no newline".into()));
        life.push(out(approval_request("cli-1")));
        life.push(sent(answer("cli-1")));
        life.extend(reply("m2"));
        life.push(out(child));
        life.push(out(child_delta));
        life.push(result());
        life.push(sent(user("second")));
        life.extend(reply("m3"));
        life.push(out(approval_request("cli-2")));
        life.push(sent(user("steered")));
        life.push(sent(answer("cli-2")));
        life.extend(reply("m4"));
        life.push(result());
        life
    }

    /// What a client or the live loop can tell of a driver, without times
    /// and made-up message names.
    fn outcome(r: &Replayed) -> Value {
        fn timeless(value: &mut Value) {
            match value {
                Value::Object(map) => {
                    map.retain(|key, _| !key.ends_with("_at") && key != "timestamp" && key != "at");
                    // A name the live log made up is its own in every store.
                    if let Some(Value::String(id)) = map.get_mut("message_id") {
                        if id.starts_with("l-") {
                            *id = "made up".into();
                        }
                    }
                    map.values_mut().for_each(timeless);
                }
                Value::Array(items) => items.iter_mut().for_each(timeless),
                _ => {}
            }
        }
        let line = &r.line;
        let mut controls: Vec<_> = line.controls.keys().cloned().collect();
        controls.sort();
        let used = line.store.session_use("sid-e");
        let mut out = json!({
            "state": serde_json::to_value(crate::session::snapshot::SessionSnapshot::from_state(&line.store.get("sid-e").unwrap(), None)).unwrap(),
            "conversation": line.conv.snapshot("sid-e").map(|(_, items)| items),
            "mode": format!("{:?}", line.cur_mode),
            "parked": line.parked.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>(),
            "controls": controls,
            "next": r.next_ctl,
            "sent": r.sent_now,
            "initialized": r.initialized,
            "began": line.totals.message_began,
            "message": line.totals.message_id,
            "model": line.totals.model,
            "context": line.totals.context_tokens,
            "used": [used.prompts, used.tool_calls],
        });
        timeless(&mut out);
        out
    }

    /// Dropping the spent deltas changes nothing a replay leads to, wherever
    /// the engine stopped (between any two records, inside any line) and in
    /// how the rest of the life then reads live.
    #[test]
    fn a_replay_without_spent_deltas_ends_where_the_whole_one_does() {
        use crate::agent_shim::{shim::split_partial_stdout, Condense};
        let life = eventful_life();
        // The shim's records: lines in pieces, and several in one.
        let mut records: Vec<Record> = Vec::new();
        for (n, (stream, line)) in life.iter().enumerate() {
            let cut = if *stream == Stream::Stdout {
                (n * 37) % line.len()
            } else {
                0
            };
            for part in [&line.as_bytes()[..cut], &line.as_bytes()[cut..]] {
                match records.last_mut() {
                    Some(last) if n % 3 == 0 && last.stream == *stream => {
                        last.data.extend_from_slice(part)
                    }
                    _ if part.is_empty() => {}
                    _ => records.push(Record {
                        stream: *stream,
                        data: part.to_vec(),
                    }),
                }
            }
        }
        let mut dropped = 0;
        for stop in 0..=records.len() {
            let (journal, live) = records.split_at(stop);
            let mut condensed = WithoutSpentDeltas::default();
            for record in journal {
                condensed.push(record.clone());
            }
            let ways = [journal.to_vec(), condensed.finish()].map(|mut replayed| {
                let size: usize = replayed.iter().map(|r| r.data.len()).sum();
                let carry = split_partial_stdout(&mut replayed);
                let mut r = replay(false, replayed);
                let at_replay = outcome(&r);
                let rest: Vec<u8> = carry
                    .iter()
                    .copied()
                    .chain(
                        live.iter()
                            .filter(|r| r.stream == Stream::Stdout)
                            .flat_map(|r| r.data.clone()),
                    )
                    .collect();
                for line in rest.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                    r.line.feed(serde_json::from_slice(line).unwrap());
                }
                (size, carry, at_replay, outcome(&r))
            });
            let [(whole, carry, at, end), (less, carry2, at2, end2)] = ways;
            assert_eq!(carry, carry2, "stopped after {stop}");
            assert_eq!(at, at2, "stopped after {stop}");
            assert_eq!(end, end2, "live, stopped after {stop}");
            dropped = whole - less;
        }
        assert!(dropped > 0, "the spent deltas are gone");
    }

    /// Only deltas a later message made moot go, and lines not written the
    /// way the CLI writes them are left alone.
    #[test]
    fn only_deltas_of_earlier_messages_are_dropped() {
        use crate::agent_shim::Condense;
        let lines = |records: Vec<Record>| -> Vec<String> {
            let text = |r: Record| String::from_utf8(r.data).unwrap();
            records.into_iter().map(text).collect()
        };
        let mut filter = WithoutSpentDeltas::default();
        let all: Vec<_> = [reply("m1"), reply("m2")].concat();
        for (stream, line) in &all {
            filter.push(Record {
                stream: *stream,
                data: line.clone().into_bytes(),
            });
        }
        let kept = lines(filter.finish());
        let is_delta = |line: &&String| line.contains("content_block_delta");
        let deltas: Vec<_> = kept.iter().filter(is_delta).collect();
        assert_eq!(deltas.len(), 4, "the last message's");
        let blank = |line: &&String| line.trim().is_empty();
        let lines_of = |kept: &[String]| kept.iter().map(|r| r.lines().count()).sum::<usize>();
        assert_eq!(
            kept.iter().filter(|line| !blank(line)).count(),
            all.len() - 4
        );
        assert_eq!(lines_of(&kept), all.len(), "each still counts as a line");

        let mut filter = WithoutSpentDeltas::default();
        let odd = r#"{"event":{"type":"content_block_delta"},"type":"stream_event"}"#;
        for line in [odd, &all[0].1, "not json", &all[8].1] {
            let data = format!("{}\n", line.trim_end()).into_bytes();
            filter.push(Record {
                stream: Stream::Stdout,
                data,
            });
        }
        assert_eq!(lines(filter.finish()).len(), 4);
    }

    /// A resume starts its CLI while the history is still being read. An
    /// engine that stops in between leaves a CLI under its shim that was
    /// never sent the handshake: the journal is what tells the next engine
    /// to send it, and not to send it twice to a CLI that had it.
    #[test]
    fn the_journal_says_whether_the_cli_was_ever_initialized() {
        let handshake = json!({ "type": "control_request", "request_id": "wks-1",
            "request": { "subtype": "initialize", "hooks": null } });
        let interrupt = json!({ "type": "control_request", "request_id": "wks-2",
            "request": { "subtype": "interrupt" } });
        assert!(!replay(false, vec![]).initialized, "nothing was ever sent");
        assert!(
            !replay(
                false,
                vec![out(approval_request("cli-1")), sent(interrupt.clone())]
            )
            .initialized,
            "another control request is not the handshake"
        );
        let r = replay(false, vec![sent(handshake), sent(interrupt)]);
        assert!(r.initialized);
        assert_eq!(r.next_ctl, 2, "numbering continues past what was sent");
    }

    /// What a reattaching driver writes to a CLI, given the journal the
    /// previous engine left: the driver loop itself is run against a child
    /// that records its stdin and says nothing.
    #[cfg(unix)]
    async fn written_on_reattach(records: Vec<Record>, stdin_unjournaled: bool) -> Vec<Value> {
        let dir = crate::testtmp::dir().join(format!("reattach-init-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sink = dir.join("stdin.jsonl");
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg("cat > \"$1\"")
            .arg("sh")
            .arg(&sink)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let agent = crate::agent_shim::AgentProcess::spawn(&mut cmd, None)
            .await
            .unwrap();
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = SpawnConfig {
            session_id: "sid-reattach".into(),
            cwd: dir.to_string_lossy().to_string(),
            bin: "claude".into(),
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
        };
        let (replayed, done) = tokio::sync::oneshot::channel();
        let driver = tokio::spawn(async move {
            drive(
                &store,
                &conv,
                &cfg,
                agent,
                crate::session::conversation::TaskFold::default(),
                Some(Reattach {
                    records,
                    replayed: Some(replayed),
                    stdin_unjournaled,
                    before: Default::default(),
                }),
                std::time::Instant::now().into(),
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), done)
            .await
            .expect("the replay finishes")
            .expect("the driver reports it");
        // Whatever the driver sends on reattach is queued before it reports
        // the replay done; give the writer and the child time to land it.
        let read = || -> Vec<Value> {
            std::fs::read_to_string(&sink)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut lines = read();
        while lines.is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            lines = read();
        }
        // And longer still, so a second copy would be seen.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let lines = read();
        driver.abort();
        let _ = std::fs::remove_dir_all(&dir);
        lines
    }

    /// The reattaching driver itself, not just the journal's verdict: a CLI
    /// the previous engine never spoke to is sent the handshake once, and a
    /// CLI that had it is not sent another.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reattaching_driver_initializes_only_a_cli_that_never_was_and_only_once() {
        let handshakes = |lines: &[Value]| {
            lines
                .iter()
                .filter(|line| {
                    line["type"] == "control_request" && line["request"]["subtype"] == "initialize"
                })
                .count()
        };
        let untold = written_on_reattach(vec![], false).await;
        assert_eq!(handshakes(&untold), 1, "sent once: {untold:?}");

        let handshake = json!({ "type": "control_request", "request_id": "wks-1",
            "request": { "subtype": "initialize", "hooks": null } });
        let told = written_on_reattach(vec![sent(handshake)], false).await;
        assert_eq!(handshakes(&told), 0, "not sent again: {told:?}");

        // A journal that lost a write to the CLI may have lost the handshake:
        // no stdin records then prove nothing, and none is sent.
        let unreliable = written_on_reattach(vec![], true).await;
        assert_eq!(handshakes(&unreliable), 0, "not risked: {unreliable:?}");
    }

    #[test]
    fn an_answered_request_stays_answered_and_the_open_one_is_the_card() {
        let r = replay(
            false,
            vec![
                out(approval_request("cli-1")),
                sent(answer("cli-1")),
                out(approval_request("cli-2")),
            ],
        );
        assert_eq!(
            r.line.parked.len(),
            1,
            "only the unanswered request is parked"
        );
        assert_eq!(r.line.shown_id().as_deref(), Some("cli-2"));
        assert_eq!(r.line.cur_mode, SessionMode::Approval);
        assert!(r.sent_now.is_empty(), "nothing is re-sent to the CLI");
    }

    #[test]
    fn answering_the_head_surfaces_the_next_card() {
        let r = replay(
            false,
            vec![
                out(approval_request("cli-1")),
                out(approval_request("cli-2")),
                sent(answer("cli-1")),
            ],
        );
        assert_eq!(r.line.shown_id().as_deref(), Some("cli-2"));
        assert_eq!(r.line.parked.len(), 1);
    }

    #[test]
    fn an_answer_the_previous_engine_never_sent_is_sent_now() {
        // Under yolo the driver answers at once; the engine died before the
        // answer reached the CLI, which is still waiting on it.
        let r = replay(true, vec![out(approval_request("cli-3"))]);
        assert_eq!(r.sent_now.len(), 1);
        assert_eq!(r.sent_now[0]["response"]["request_id"], "cli-3");
        assert!(r.line.parked.is_empty());

        // Once the journal shows it was sent, it is not sent twice.
        let r = replay(
            true,
            vec![out(approval_request("cli-3")), sent(answer("cli-3"))],
        );
        assert!(r.sent_now.is_empty());
    }

    #[test]
    fn our_own_requests_keep_their_numbering_and_are_still_understood() {
        let r = replay(
            false,
            vec![
                sent(json!({ "type": "control_request", "request_id": "wks-1",
                    "request": { "subtype": "initialize", "hooks": null } })),
                sent(json!({ "type": "control_request", "request_id": "wks-7",
                    "request": { "subtype": "interrupt" } })),
                sent(
                    json!({ "type": "control_request", "request_id": "wks-status-9",
                    "request": { "subtype": "mcp_status" } }),
                ),
                out(json!({ "type": "control_response",
                    "response": { "subtype": "success", "request_id": "wks-1", "response": {} } })),
            ],
        );
        assert_eq!(r.next_ctl, 7, "new requests continue past the old engine's");
        assert!(
            !r.line.controls.contains_key("wks-1"),
            "its response was matched"
        );
        assert!(
            r.line.controls.contains_key("wks-7"),
            "still owed a response"
        );
    }

    fn user(text: &str) -> Value {
        json!({ "type": "user", "uuid": text, "message": { "role": "user",
            "content": [ { "type": "text", "text": text } ] } })
    }

    fn tool(id: &str) -> Value {
        json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": id, "name": "Bash", "input": {} } ] } })
    }

    /// The driver counts what no hook reports: messages sent, and the main
    /// thread's own tool calls, once each.
    #[test]
    fn a_stream_sessions_prompts_and_tool_calls_are_counted() {
        let mut child = tool("t-child");
        child["parent_tool_use_id"] = json!("t-1");
        // Shown as the plan, not a tool card: a tool call all the same.
        let mut plan = tool("t-2");
        plan["message"]["content"][0]["name"] = json!("TodoWrite");
        let r = replay(
            false,
            vec![
                sent(user("fix the login")),
                out(tool("t-1")),
                out(tool("t-1")),
                out(child),
                sent(user("/compact keep the plan")),
                sent(user("and the logout")),
                out(plan),
                // A turn the CLI began itself: no message of ours.
                out(json!({ "type": "user", "isReplay": true, "message": {
                    "content": "<task-notification>done</task-notification>" } })),
            ],
        );
        let used = r.line.store.session_use("sid-e");
        assert_eq!((used.prompts, used.tool_calls), (2, 2));
    }

    /// A reattach replays the whole life. It starts from what came before
    /// that life, not from the row, which has part of it already: what the
    /// last engine counted is not counted again, and what the CLI did while
    /// no engine ran is counted once.
    #[test]
    fn a_replayed_journal_counts_nothing_twice() {
        // Under an id of its sender's, which the CLI repeats back.
        let named = |replayed: bool| {
            let mut frame = user("one");
            frame["uuid"] = json!("0a1b2c3d-0000-4000-8000-000000000001");
            if replayed {
                frame["isReplay"] = json!(true);
            }
            frame
        };
        let journal = || {
            vec![
                sent(named(false)),
                out(named(true)),
                out(tool("t-1")),
                sent(user("two")),
                // While no engine was there.
                out(tool("t-2")),
            ]
        };
        let count = |row: (u64, u64), before: Option<Value>| {
            let mut line = Line::new(false);
            line.store.raise_use(
                "sid-e",
                &SessionUse {
                    prompts: row.0,
                    tool_calls: row.1,
                    first_prompt: None,
                },
            );
            let mut config = json!({});
            if let Some(before) = before {
                config["use_before"] = before;
            }
            line.totals.used = UseTally::from(recorded_use(&config));
            let r = replay_into(line, false, journal());
            let used = r.line.store.session_use("sid-e");
            (used.prompts, used.tool_calls)
        };
        // Three prompts and four calls in earlier lives, then this one,
        // whose first three frames the last engine had counted.
        assert_eq!(count((5, 5), Some(json!([3, 4]))), (5, 6));
        // A first life.
        assert_eq!(count((2, 1), Some(json!([0, 0]))), (2, 2));
        // A shim an older engine started counted nothing and says nothing.
        assert_eq!(count((0, 0), None), (2, 2));
    }

    /// Refused while no engine looked: only the journal has it.
    #[test]
    fn a_refusal_only_the_journal_has_reaches_the_chat_once_and_is_stored() {
        use crate::session::state::TurnOutcome;
        let journal = |told: &str| {
            let user = json!({ "type": "user", "message": { "role": "user", "content": "push" } });
            let mut steer = user.clone();
            steer["message"]["content"] = json!(told);
            vec![
                sent(user),
                out(
                    json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "id": "m1",
                    "content": [{ "type": "tool_use", "id": "a", "name": "Bash",
                        "input": { "command": "git push" } }] } }),
                ),
                out(
                    json!({ "type": "system", "subtype": "permission_denied", "tool_name": "Bash",
                    "tool_use_id": "a", "decision_reason_type": "classifier", "decision_reason": "No review" }),
                ),
                sent(steer),
                out(
                    json!({ "type": "result", "subtype": "success", "is_error": false, "result": "ok" }),
                ),
            ]
        };
        for (told, outcome) in [
            ("[fleet] Worker finished:", TurnOutcome::Blocked),
            ("leave it", TurnOutcome::Finished),
        ] {
            let kept = Arc::new(std::sync::Mutex::new(0));
            let (line, count) = (Line::new(false), kept.clone());
            line.conv
                .set_decision_store(move |_, _| *count.lock().unwrap() += 1);
            let line = replay_into(line, false, journal(told)).line;
            let line = replay_into(line, false, journal(told)).line;
            let end = line.store.get("sid-e").unwrap().last_turn.unwrap();
            assert_eq!(end.outcome, outcome, "{told}");
            let chat = line.conv.snapshot("sid-e").unwrap().1;
            let rows = chat
                .iter()
                .filter(|item| matches!(item, ConversationItem::Decision(_)));
            assert_eq!((rows.count(), *kept.lock().unwrap()), (1, 1));
        }
    }

    /// The first message is the session's first, on the first engine or a
    /// later one's replay, unless there was a conversation before it.
    #[test]
    fn a_replay_keeps_the_first_prompt() {
        let first = |fresh: bool| {
            let mut line = Line::new(false);
            line.totals.used =
                UseTally::from(recorded_use(&json!({"use_before":[0, 0]}))).first_of(fresh);
            let journal = vec![
                sent(user("/compact")),
                sent(user("fix the login")),
                sent(user("and the logout")),
            ];
            let r = replay_into(line, false, journal);
            r.line.store.session_use("sid-e").first_prompt
        };
        assert_eq!(first(true).as_deref(), Some("fix the login"));
        assert_eq!(first(false), None, "a resumed conversation began earlier");
    }

    #[test]
    fn a_user_message_in_flight_reads_as_working() {
        let r = replay(
            false,
            vec![sent(json!({ "type": "user", "uuid": "u-1",
                "message": { "role": "user", "content": "hi" } }))],
        );
        assert_eq!(r.line.cur_mode, SessionMode::Responding);
    }
}

/// A session's `initialize` reply carries the models its login may run (the
/// CLI's `/model` rows); they become that config root's launch catalog.
#[test]
fn the_initialize_reply_records_the_logins_models() {
    let mut line = Line::new(false);
    line.store.set_config_root("sid-e", "/profiles/work");
    line.controls.insert(
        "wks-1".into(),
        PendingControl::Initialize(std::time::Instant::now().into()),
    );
    line.feed(json!({ "type": "control_response", "response": {
        "subtype": "success", "request_id": "wks-1", "response": {
            "commands": [],
            "models": [
                { "value": "opus", "displayName": "Opus 5.5" },
                { "value": "claude-mythos-1", "displayName": "Mythos [CVE]" }
            ]
        }
    }}));
    let list = line
        .store
        .claude_models_for("/profiles/work")
        .expect("recorded");
    assert_eq!(list.models.len(), 2);
    assert_eq!(list.models[1]["value"], "claude-mythos-1");
    assert!(
        line.store.claude_models_for("").is_none(),
        "only its own login"
    );
}

#[test]
fn suggestions_are_asked_for_only_of_a_cli_that_has_them() {
    let argv: Vec<String> = [
        "--print",
        "--prompt-suggestions",
        "true",
        "--mcp-config",
        "/m.json",
    ]
    .map(str::to_owned)
    .to_vec();
    let on = |version| {
        let mut argv = argv.clone();
        super::driver::drop_unsupported_suggestions(version, &mut argv);
        argv
    };
    assert_eq!(on(Some((2, 1, 321))), argv);
    let without = ["--print", "--mcp-config", "/m.json"];
    assert_eq!(on(Some((2, 1, 320))), without);
    assert_eq!(on(None), without, "an unknown version may refuse the flag");
}

/// The real CLI deletes old transcripts at every start; a copy's launch must
/// not. Needs `claude` on PATH, no login: a throwaway home, a made-up key and
/// an address nothing answers at.
#[cfg(unix)]
#[test]
#[ignore = "runs the real Claude Code"]
fn real_claude_keeps_an_old_original() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime};
    // Whether the original outlived a copy's launch with these extra args.
    let survives = |extra_args: Vec<String>| {
        let home = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(home.path()).unwrap();
        let source = uuid::Uuid::new_v4().to_string();
        let cwd = root.to_string_lossy().into_owned();
        let folder = crate::session::transcript::claude_project_dir_name(&cwd).unwrap();
        let folder = root.join(".claude/projects").join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let original = folder.join(format!("{source}.jsonl"));
        let (user, reply) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let rows = [
            json!({"type":"user","uuid":user,"parentUuid":null,"isSidechain":false,"userType":"external","entrypoint":"cli",
                "timestamp":"2026-01-01T00:00:00.000Z","version":"2.1.0","cwd":cwd,"sessionId":source,
                "message":{"role":"user","content":"hello"}}),
            json!({"type":"assistant","uuid":reply,"parentUuid":user,"isSidechain":false,"userType":"external","entrypoint":"cli",
                "timestamp":"2026-01-01T00:00:01.000Z","version":"2.1.0","cwd":cwd,"sessionId":source,
                "message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-4-5","content":[{"type":"text","text":"hi"}],
                    "usage":{"input_tokens":1,"output_tokens":1}}}),
        ];
        std::fs::write(&original, rows.map(|row| format!("{row}\n")).concat()).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60 * 24 * 60 * 60);
        let file = std::fs::File::options()
            .append(true)
            .open(&original)
            .unwrap();
        file.set_modified(old).unwrap();
        let before = std::fs::read(&original).unwrap();
        let argv = build_argv(&SpawnConfig {
            session_id: uuid::Uuid::new_v4().to_string(),
            cwd,
            bin: "claude".into(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: Some(source),
            fork_session: true,
            resume_at: None,
            extra_args,
            env: HashMap::new(),
            yolo: false,
            facade: Default::default(),
            outside: None,
        });
        let mut cli = Command::new("claude")
            .args(&argv)
            .current_dir(&root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &root)
            .env("ANTHROPIC_API_KEY", "sk-ant-fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until && original.exists() {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(cli.try_wait().unwrap().is_none(), "the CLI took the launch");
        let _ = cli.kill();
        let _ = cli.wait();
        std::fs::read(&original).is_ok_and(|now| {
            now == before && std::fs::metadata(&original).unwrap().modified().unwrap() == old
        })
    };
    assert!(
        !survives(vec![]),
        "this Claude Code no longer deletes old transcripts at start"
    );
    let mut kept = vec!["--settings".into(), r#"{"disableAllHooks":true}"#.into()];
    crate::daemon::init::keep_transcripts(&mut kept, "/", None, false).unwrap();
    assert!(survives(kept));
}

/// Frames of a turn whose push Claude refused, as CLI 2.1.358 sends them.
mod refused {
    use super::*;
    use crate::session::conversation::{Decision, Outcome};
    use crate::session::state::{TurnEnd, TurnOutcome};

    fn call(message: &str, id: &str, command: &str) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "id": message,
            "content": [{ "type": "tool_use", "id": id, "name": "Bash",
                "input": { "command": command, "description": "d" } }] } })
    }

    fn answer(id: &str, is_error: bool) -> Value {
        json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": "x", "is_error": is_error }] } })
    }

    fn refusal(id: &str) -> Value {
        json!({ "type": "system", "subtype": "permission_denied", "tool_name": "Bash", "tool_use_id": id,
            "decision_reason_type": "classifier", "decision_reason": "Pushing to main skips review",
            "message": "Permission for this action has been denied. Find another way." })
    }

    fn done() -> Value {
        json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed",
            "result": "I could not push.", "permission_denials": [{ "tool_name": "Bash", "tool_use_id": "a" }] })
    }

    /// Feeds `frames` through one turn.
    fn turn(line: &mut Line, frames: impl IntoIterator<Item = Value>) -> TurnEnd {
        let mut mode = line.cur_mode;
        crate::providers::note_user_send(&line.store, "sid-e", &mut mode);
        line.store
            .set_managed_mode("sid-e", SessionMode::Responding, PendingWrite::Keep);
        line.cur_mode = SessionMode::Responding;
        for frame in frames {
            line.feed(frame);
        }
        line.store.get("sid-e").unwrap().last_turn.unwrap()
    }

    fn chat(line: &Line) -> Vec<ConversationItem> {
        line.conv.snapshot("sid-e").unwrap().1
    }

    fn decisions(line: &Line) -> Vec<Decision> {
        chat(line)
            .into_iter()
            .filter_map(|item| match item {
                ConversationItem::Decision(decision) => Some(decision),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_long_command_leaves_room_for_why() {
        let mut line = Line::new(false);
        let command = format!("git commit -m {}\nmore\nlines", "x".repeat(300));
        let end = turn(
            &mut line,
            [
                call("m1", "a", &command),
                refusal("a"),
                answer("a", true),
                done(),
            ],
        );
        let reason = end.reason.unwrap();
        assert!(
            reason.ends_with("x… (Pushing to main skips review)"),
            "{reason}"
        );
        assert!(reason.chars().count() < 140, "{reason}");
        assert!(!reason.contains('\n'));
    }

    #[test]
    fn a_turn_that_ends_refused_is_blocked_and_the_chat_says_what_and_why() {
        let mut line = Line::new(false);
        let end = turn(
            &mut line,
            [
                call("m1", "a", "git push origin main"),
                refusal("a"),
                // Made in the same breath, so it says nothing about the push.
                call("m1", "b", "echo hi"),
                answer("a", true),
                answer("b", false),
                done(),
            ],
        );
        assert_eq!(end.outcome, TurnOutcome::Blocked);
        assert_eq!(
            end.reason.as_deref(),
            Some("Auto mode blocked Bash: git push origin main (Pushing to main skips review)")
        );
        let kept = decisions(&line);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].outcome, Outcome::Blocked);
        assert_eq!(kept[0].summary.as_deref(), Some("git push origin main"));
        assert_eq!(
            kept[0].note.as_deref(),
            Some("Auto mode: Pushing to main skips review")
        );
        // Right below the call it refuses.
        let items = chat(&line);
        let at = items
            .iter()
            .position(|item| matches!(item, ConversationItem::Decision(_)))
            .unwrap();
        assert!(matches!(&items[at - 1], ConversationItem::ToolUse { id, .. } if id == "a"));
        // The next turn starts over.
        let next = turn(
            &mut line,
            [call("m2", "c", "ls"), answer("c", false), done()],
        );
        assert_eq!(next.outcome, TurnOutcome::Finished);
    }

    #[test]
    fn a_later_call_that_works_clears_it_and_a_newer_refusal_sets_it_again() {
        let start = || {
            [
                call("m1", "a", "git push"),
                refusal("a"),
                answer("a", true),
                call("m2", "b", "gh pr create"),
            ]
        };
        for (rest, outcome) in [
            (vec![answer("b", false)], TurnOutcome::Finished),
            (vec![answer("b", true)], TurnOutcome::Blocked),
            // It is refused in turn.
            (vec![refusal("b"), answer("b", true)], TurnOutcome::Blocked),
            (
                vec![
                    answer("b", false),
                    call("m3", "c", "git push -f"),
                    refusal("c"),
                    answer("c", true),
                ],
                TurnOutcome::Blocked,
            ),
        ] {
            let mut line = Line::new(false);
            let frames = start().into_iter().chain(rest.clone()).chain([done()]);
            assert_eq!(turn(&mut line, frames).outcome, outcome, "{rest:?}");
        }
    }

    #[test]
    fn a_checklist_update_is_not_getting_past_it() {
        let mut line = Line::new(false);
        let end = turn(
            &mut line,
            [
                call("m1", "a", "git push"),
                refusal("a"),
                task_update("1", "completed"),
                answer("u-1-completed", false),
                done(),
            ],
        );
        assert_eq!(end.outcome, TurnOutcome::Blocked);
    }

    #[test]
    fn a_check_that_never_ran_is_no_error() {
        let mut line = Line::new(false);
        let mut frame = refusal("a");
        frame["decision_reason_code"] = json!("auto_mode_no_check_in_session");
        frame["decision_reason"] = json!("Classifier unavailable");
        let mut result = done();
        result["is_error"] = json!(true);
        result["permission_denials"][0]["auto_mode_unchecked"] = json!("no_check_in_session");
        assert!(!result_is_abort_or_error(&result));
        let frames = [
            call("m1", "a", "git push"),
            frame,
            answer("a", true),
            result.clone(),
        ];
        let end = turn(&mut line, frames);
        assert_eq!(end.outcome, TurnOutcome::Blocked);
        assert!(end.reason.unwrap().contains("safety check does not run"));
        let said = serde_json::to_string(&chat(&line)).unwrap();
        assert!(!said.contains("Error:"), "{said}");
        // An API error that ends such a turn still is one.
        result["terminal_reason"] = json!("api_error");
        assert!(result_is_abort_or_error(&result));
        assert_eq!(turn(&mut line, [result]).outcome, TurnOutcome::Failed);
    }

    #[test]
    fn a_rule_says_its_own_words_and_a_subagents_refusal_does_not_hold_the_turn() {
        let mut line = Line::new(false);
        let mut rule = refusal("a");
        rule["decision_reason_type"] = json!("rule");
        rule["decision_reason"] = Value::Null;
        rule["message"] = json!("Permission to use Bash with command git push has been denied.");
        let mut agents = refusal("s1");
        agents["agent_id"] = json!("agent-1");
        let end = turn(
            &mut line,
            [call("m1", "t", "x"), agents, answer("t", false), done()],
        );
        assert_eq!(end.outcome, TurnOutcome::Finished);
        let note = decisions(&line)[0].note.clone().unwrap();
        assert!(note.starts_with("A subagent’s call. Auto mode: "), "{note}");
        let end = turn(
            &mut line,
            [call("m2", "a", "git push"), rule, answer("a", true), done()],
        );
        assert_eq!(
            end.reason.as_deref(),
            Some("Claude blocked Bash: git push (Permission to use Bash with command git push has been denied)")
        );
    }

    #[test]
    fn it_is_stored_once_and_a_journal_read_again_adds_nothing() {
        let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Decision>::new()));
        let line = |known: Vec<Decision>| {
            let line = Line::new(false);
            let kept = kept.clone();
            line.conv.set_decisions("sid-e", known);
            line.conv
                .set_decision_store(move |_, decision| kept.lock().unwrap().push(decision.clone()));
            line
        };
        let frames = || {
            [
                call("m1", "a", "git push"),
                refusal("a"),
                answer("a", true),
                done(),
            ]
        };
        turn(&mut line(Vec::new()), frames());
        let mut known = kept.lock().unwrap().clone();
        assert_eq!(known.len(), 1);
        // Another engine, an hour on.
        known[0].timestamp = Some("2020-01-01T00:00:00Z".into());
        let mut again = line(known);
        assert_eq!(turn(&mut again, frames()).outcome, TurnOutcome::Blocked);
        assert_eq!(decisions(&again).len(), 1);
        assert_eq!(kept.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_users_word_mid_turn_answers_it_and_the_hubs_does_not() {
        for (text, outcome) in [
            ("skip the push, just sum up", TurnOutcome::Finished),
            ("[ticket 12] skip the push", TurnOutcome::Finished),
            ("[fleet] Worker finished:", TurnOutcome::Blocked),
            ("[ticket] Updates on WEB-7", TurnOutcome::Blocked),
            (
                "[Message from the assistant on the linked hub \"b\"",
                TurnOutcome::Blocked,
            ),
        ] {
            let mut line = Line::new(false);
            line.store
                .set_managed_mode("sid-e", SessionMode::Responding, PendingWrite::Keep);
            line.cur_mode = SessionMode::Responding;
            line.feed(call("m1", "a", "git push"));
            line.feed(refusal("a"));
            line.feed(answer("a", true));
            if line.totals.refusals.told(text) {
                line.store.note_turn_blocked("sid-e", None);
            }
            line.feed(done());
            let end = line.store.get("sid-e").unwrap().last_turn.unwrap();
            assert_eq!(end.outcome, outcome, "{text}");
        }
    }
}

/// An engine from before chats were saved drove the CLI, so the chat was read
/// from the transcript: what of the journal it holds is told by the records.
#[test]
fn a_life_the_chat_never_heard_is_taken_up_after_what_the_transcript_had() {
    use crate::agent_shim::Stream;
    use crate::session::conversation::record_id;
    use std::collections::HashSet;

    let conv = ConversationStore::new();
    conv.push(
        "s",
        vec![
            serde_json::from_value(json!({"kind": "user_message", "text": "one", "uuid": "u1"}))
                .unwrap(),
        ],
    );
    let line = |stream: Stream, value: Value| (stream, value.to_string().into_bytes());
    let lines = [
        line(
            Stream::Stdin,
            json!({"type": "control_request", "uuid": "u1"}),
        ),
        line(Stream::Stdin, json!({"type": "user", "uuid": "u1"})),
        line(Stream::Stdout, json!({"type": "system", "uuid": "x1"})),
        line(Stream::Stdout, json!({"type": "assistant", "uuid": "a1"})),
        // A subagent's record is in another file.
        line(
            Stream::Stdout,
            json!({"type": "assistant", "uuid": "a2", "parent_tool_use_id": "t"}),
        ),
        line(Stream::Stdin, json!({"type": "user", "uuid": "u2"})),
        line(Stream::Stdout, json!({"type": "assistant", "uuid": "a3"})),
    ];
    let records = HashSet::from([record_id("a1"), record_id("a2")]);
    assert_eq!(driver::in_transcript(&lines, &records, &conv, "s"), (2, 1));
    assert_eq!(
        driver::in_transcript(&lines, &HashSet::new(), &ConversationStore::new(), "s"),
        (0, 0)
    );
}
