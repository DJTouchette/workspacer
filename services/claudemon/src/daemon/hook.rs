use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};

use crate::session::{ConversationStore, HookEvent, SessionStore, Transport};
use crate::store::Db;

/// How long we hold a PreToolUse hook open waiting for a decision when the
/// session has its gate enabled. Claude Code's own hook timeout is 60s by
/// default, so anything under that is safe — but long values can stall a
/// session if no client is listening, hence the per-session opt-in.
const DECISION_TIMEOUT: Duration = Duration::from_secs(30);

/// The hook router's state: the session store everything lands in, the
/// conversation store a held hook writes its notices to (a PTY session's
/// conversation is otherwise the transcript tailer's), and what is on record
/// of a transcript that may be another session's.
#[derive(Clone)]
pub struct HookState {
    store: SessionStore,
    conv: ConversationStore,
    db: Db,
}

impl axum::extract::FromRef<HookState> for SessionStore {
    fn from_ref(state: &HookState) -> Self {
        state.store.clone()
    }
}

impl axum::extract::FromRef<HookState> for ConversationStore {
    fn from_ref(state: &HookState) -> Self {
        state.conv.clone()
    }
}

impl axum::extract::FromRef<HookState> for Db {
    fn from_ref(state: &HookState) -> Self {
        state.db.clone()
    }
}

/// Build the hook ingress router with the same `Host` allowlist the API router
/// enforces. The hook port is a write surface — everything posted here lands in
/// the session state machine, the broadcast fanout and SQLite — so it needs the
/// DNS-rebinding guard just as much: without it a malicious page can rebind its
/// own hostname to 127.0.0.1 and POST forged hook events at port 7890 while the
/// API port refuses the identical request.
pub fn router_with_host(
    store: SessionStore,
    conv: ConversationStore,
    db: Db,
    bind_host: Option<String>,
) -> Router {
    let allowed_hosts = crate::daemon::api::AllowedHosts::new(bind_host);
    Router::new()
        .route("/hook", post(receive))
        .route("/hook/:kind", post(receive_named))
        .route("/statusline", post(receive_status_line))
        .route("/health", axum::routing::get(health))
        // Cap hook/statusline payloads: they're cloned, broadcast to every
        // subscriber, and persisted to SQLite, so an unbounded body is a DoS seam.
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        // A cross-site page cannot be allowed to POST forged hook events any
        // more than it can be allowed to rebind: same policy, same router, see
        // `api::origin_guard`. This port has no CORS layer at all, which makes
        // the request-side check the only one there is.
        .layer(axum::middleware::from_fn(crate::daemon::api::origin_guard))
        .layer(axum::middleware::from_fn_with_state(
            allowed_hosts,
            crate::daemon::api::host_guard,
        ))
        .with_state(HookState { store, conv, db })
}

async fn health() -> &'static str {
    "ok"
}

/// Which launch a hook or statusline is of; see [`super::init::launch_settings`].
#[derive(serde::Deserialize)]
struct Launch {
    terminal: Option<String>,
}

async fn receive(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Query(launch): Query<Launch>,
    Json(mut event): Json<HookEvent>,
) -> impl IntoResponse {
    if let Some(terminal) = launch.terminal {
        let source = event.payload.get("source").and_then(Value::as_str);
        let started = (event.event == "SessionStart").then_some(source.unwrap_or_default());
        event.session_id = store.session_in(&terminal, &event.session_id, started);
    }
    process(&store, &conv, &db, event).await
}

/// `POST /hook/:kind` — per-event subroutes from v2 spec §13. Kind comes from
/// the URL path (`session_start`, `pre_tool`, …) and overrides any `event`
/// field in the body, so callers don't need to repeat the event name. The
/// rest of the body is the same `HookEvent` shape `/hook` accepts.
async fn receive_named(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(kind): Path<String>,
    Json(mut body): Json<Value>,
) -> impl IntoResponse {
    let Some(event_name) = subroute_to_event(&kind) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "unknown hook kind", "kind": kind})),
        )
            .into_response();
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("event".to_string(), Value::String(event_name.to_string()));
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "body must be a JSON object"})),
        )
            .into_response();
    }
    match serde_json::from_value::<HookEvent>(body) {
        Ok(event) => process(&store, &conv, &db, event).await,
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid hook event", "detail": err.to_string()})),
        )
            .into_response(),
    }
}

/// `POST /statusline` — receives the JSON Claude Code pipes to its `statusLine`
/// command (forwarded by claudemon's wrapper command, see `init.rs`). This is a
/// separate channel from hooks: it's the only source of context-window %,
/// cumulative cost, and the 5h/7d rate-limit windows. We attach it to the
/// session and return an empty body — Claude ignores the forwarder's output
/// (the user's own statusLine script still renders the terminal line).
async fn receive_status_line(
    State(store): State<SessionStore>,
    Query(launch): Query<Launch>,
    Json(mut body): Json<Value>,
) -> impl IntoResponse {
    if let (Some(terminal), Some(id)) = (launch.terminal, body["session_id"].as_str()) {
        body["session_id"] = json!(store.session_in(&terminal, id, None));
    }
    let matched = store.ingest_status_line(&body).is_some();
    tracing::debug!(matched, "statusline received");
    (StatusCode::OK, Json(json!({})))
}

/// The session's hook is about to tell where it is. If that is not in the
/// transcript which may be another's, its chat has to know whether it is.
async fn look_whose_it_is(store: &SessionStore, db: &Db, session_id: &str) {
    let in_doubt = store.get(session_id).filter(|state| state.may_be_anothers);
    let Some(path) = in_doubt.and_then(|state| state.transcript_path) else {
        return;
    };
    let (db, id) = (db.clone(), session_id.to_owned());
    let look = tokio::task::spawn_blocking(move || db.is_anothers(&id, &path));
    match look.await {
        Ok(Ok(true)) => store.is_in_anothers(session_id),
        Ok(Ok(false)) => {}
        Ok(Err(err)) => tracing::warn!(?err, "looking whose a transcript is failed"),
        Err(err) => tracing::warn!(?err, "looking whose a transcript is failed"),
    }
}

async fn process(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    event: HookEvent,
) -> axum::response::Response {
    tracing::debug!(event = %event.event, session = %event.session_id, "hook received");
    let event_kind = event.event.clone();
    let payload_snapshot = event.payload.clone();
    let tool = payload_snapshot
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    look_whose_it_is(store, db, &event.session_id).await;
    // ingest() may resolve an alias; use the canonical session_id it returns
    // for everything below (gate lookup, park_decision).
    let state = store.ingest(event);
    let session_id = state.session_id.clone();
    // The end of a Claude may name one that it was not in.
    let named = payload_snapshot.get("transcript_path");
    let named = named.and_then(Value::as_str);
    if let Some(path) = named.filter(|_| event_kind != "SessionEnd") {
        store.is_named_by(&session_id, path);
    }

    // Park PreToolUse responses if the session has the gate enabled. Claude
    // Code reads our stdout for the decision and uses it to allow/block the
    // tool call. Other event types don't take a decision — we return an
    // empty object so Claude doesn't trip on unexpected JSON keys.
    //
    // AskUserQuestion is a tool that asks the user something; the hook
    // response can't supply the answer, only allow/block the tool's
    // invocation. Don't park it — let it pass through so Claude's UI
    // shows the picker, and a client can call /answer to inject the
    // user's choice. Approval gating is for "should this tool run at all"
    // events (Bash, Edit, Write, …).
    let is_ask_question = tool.as_deref() == Some("AskUserQuestion");
    // Managed (adapter-driven) sessions — including claude's stream transport,
    // whose headless CLI still runs the user's hooks — own approvals in their
    // driver (`can_use_tool` control requests), and `ingest` above already kept
    // this hook enrichment-only. Parking here would force-flip the mode behind
    // the driver's back and block the CLI on a decision `/approve` can never
    // route back to this parked hook (it goes to the driver's decision channel
    // instead) — so the gate applies to PTY sessions only.
    let driver_owned = state.transport == Transport::Stream || store.is_managed(&session_id);
    // An MCP server asking a PTY session's user for input. A stream session's
    // driver gets the same request as a control request and answers it
    // there; here only a Workspacer-launched terminal (one with a wrapper,
    // so a client is showing it) is answered from the app.
    if event_kind == "Elicitation" && !driver_owned && store.wrapper(&session_id).is_some() {
        let payload = Value::Object(payload_snapshot);
        return Json(
            answer_elicitation(store, conv, &session_id, &payload, ELICITATION_HOLD).await,
        )
        .into_response();
    }
    if event_kind == "PreToolUse"
        && !driver_owned
        && store.gate_enabled(&session_id)
        && !is_ask_question
    {
        let raw = Value::Object(payload_snapshot);
        let rx = store.park_decision(&session_id, tool, raw);
        match tokio::time::timeout(DECISION_TIMEOUT, rx).await {
            Ok(Ok(decision)) => {
                tracing::info!(session = %session_id, ?decision, "decision resolved");
                return (StatusCode::OK, Json(decision)).into_response();
            }
            Ok(Err(_)) => {
                tracing::debug!(session = %session_id, "decision channel dropped; passthrough");
            }
            Err(_) => {
                tracing::debug!(session = %session_id, "decision timed out; passthrough");
            }
        }
        store.clear_pending_decision(&session_id);
    }

    (StatusCode::OK, Json(json!({}))).into_response()
}

/// How long the router holds a PTY session's `Elicitation` hook waiting for
/// the card's answer. Past it the hook returns no answer and Claude Code
/// opens its own dialog in the terminal instead. The hook's `timeout` in the
/// launch settings is set just above this (`init::ELICITATION_HOOK_TIMEOUT_SECS`).
pub(crate) const ELICITATION_HOLD: Duration = Duration::from_secs(9 * 60);

/// Answer an MCP elicitation a PTY Claude session reported through its
/// `Elicitation` hook (`{mcp_server_name, message, mode, url?,
/// elicitation_id?, requested_schema?}`, CLI 2.1.332).
///
/// Without this the CLI only drew its own dialog inside the terminal and
/// fired a `Notification {notification_type:"elicitation_dialog"}`, which
/// the state machine ignores — the session sat in "working" and the app
/// showed nothing. Now the request becomes the same question card a stream
/// session shows (`providers::elicitation`), parked as an `Ask` question so
/// `/answer` reaches it, and the answer goes back as the hook's
/// `hookSpecificOutput` — the CLI then sends it to the MCP server and never
/// opens its dialog. A form the card cannot express, no answer within
/// `hold`, or the session closing returns `{}`: the CLI falls back to its
/// own dialog, so the user can still answer in the terminal.
///
/// Elicitations on one session take turns (`QuestionGuard`): a second MCP
/// tool eliciting while the first card is up waits for it, inside the same
/// `hold`, so its hook still returns before the CLI's hook timeout. A session
/// ending while the hook is held wakes it at once (`{}`), and its release
/// leaves the ended session alone.
pub(crate) async fn answer_elicitation(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    payload: &Value,
    hold: Duration,
) -> Value {
    use crate::providers::elicitation::{self, ElicitationReply};
    use crate::session::state::Pending;
    let (server, card) = elicitation::claude_card(payload);
    let (form, questions) = match card {
        Ok(card) => card,
        Err(elicitation::FormError::Unsupported(why)) => {
            tracing::info!(session = %session_id, server = %server, why = %why, "PTY elicitation left to the terminal dialog");
            return json!({});
        }
    };
    let mut raw = payload.clone();
    if let Some(obj) = raw.as_object_mut() {
        // Never echo the hook's own bookkeeping into the card.
        obj.remove("transcript_path");
        obj.insert(
            "pending_id".into(),
            json!(format!("elicitation-{}", uuid::Uuid::new_v4())),
        );
    }
    let deadline = tokio::time::Instant::now() + hold;
    let answer = match crate::daemon::mcp_ask::QuestionGuard::park(
        store,
        session_id,
        Pending::Question { questions, raw },
        deadline,
    )
    .await
    {
        Ok(mut guard) => {
            let answer = guard.answer(deadline).await;
            guard.finish();
            answer
        }
        Err(why) => Err(why),
    };
    match answer {
        Ok(answer) => {
            let reply = elicitation::reply(&form, &answer);
            if let ElicitationReply::Invalid(why) = &reply {
                tracing::warn!(session = %session_id, server = %server, why = %why, "PTY elicitation answer did not fit its schema — declined");
                // Same notice the stream driver posts: without it the card
                // just vanished and the user never learned why.
                conv.push(
                    session_id,
                    vec![
                        crate::session::conversation::ConversationItem::AssistantNotice {
                            text: elicitation::invalid_answer_notice(why),
                            notice: true,
                            timestamp: None,
                        },
                    ],
                );
            }
            reply.hook_output()
        }
        Err(why) => {
            tracing::info!(session = %session_id, server = %server, ?why, "PTY elicitation unanswered — left to the terminal dialog");
            json!({})
        }
    }
}

/// Map a v2-spec hook subroute slug to the Claude Code event name it stands
/// for. Returning `None` produces a 404 so typos don't silently land an
/// event with an unrecognized kind.
fn subroute_to_event(kind: &str) -> Option<&'static str> {
    match kind {
        "session_start" => Some("SessionStart"),
        "session_end" => Some("SessionEnd"),
        "pre_tool" => Some("PreToolUse"),
        "post_tool" => Some("PostToolUse"),
        "tool_fail" => Some("PostToolUseFailure"),
        "permission" => Some("PermissionRequest"),
        "notification" => Some("Notification"),
        "stop" => Some("Stop"),
        "stop_fail" => Some("StopFailure"),
        "subagent_stop" => Some("SubagentStop"),
        "user_prompt_submit" => Some("UserPromptSubmit"),
        _ => None,
    }
}

/// Decision payload returned to Claude Code in the hook response body.
/// Shape: `{"decision":"approve"|"block","reason":"..."}`. Empty object
/// means "no decision, fall through to Claude's normal flow."
pub type HookDecision = Value;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request};
    use tower::ServiceExt; // for `oneshot`

    fn router(store: SessionStore) -> Router {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        router_with_host(store, ConversationStore::new(), db, None)
    }

    /// Dispatch one request through the hook router (layers included) and return
    /// the status plus body bytes.
    async fn request(req: Request<Body>) -> (StatusCode, Vec<u8>) {
        let resp = router(SessionStore::new())
            .oneshot(req)
            .await
            .expect("router responds");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("collect body");
        (status, bytes.to_vec())
    }

    /// The hook port forges the facts behind `sessions.snapshot` for free —
    /// on the bus, a non-trusted connection may not publish that topic (it is
    /// host-owned). A cross-site page must not be the exception
    /// that walks in through the ingress port, so the same origin door is on
    /// this router too, and this test is what notices if the layer is dropped.
    #[tokio::test]
    async fn cross_site_origin_is_refused() {
        let req = Request::builder()
            .method("POST")
            .uri("/hook")
            .header(header::ORIGIN, "http://evil.example.com")
            .header(header::HOST, "127.0.0.1:7890")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let (status, body) = request(req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, b"origin not allowed");
    }

    #[tokio::test]
    async fn host_guard_rejects_non_loopback_host() {
        // Same DNS-rebinding defense the API router has: the hook port ingests
        // straight into the session state machine, so a rebound page must not be
        // able to post forged events at it.
        let req = Request::builder()
            .method("POST")
            .uri("/hook")
            .header("content-type", "application/json")
            .header(header::HOST, "evil.example.com")
            .body(Body::from(
                json!({ "event": "SessionStart", "session_id": "s1" }).to_string(),
            ))
            .unwrap();
        let (status, body) = request(req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, b"host not allowed");
    }

    #[tokio::test]
    async fn host_guard_allows_loopback_host() {
        let req = Request::builder()
            .uri("/health")
            .header(header::HOST, "127.0.0.1:7890")
            .body(Body::empty())
            .unwrap();
        let (status, body) = request(req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"ok");
    }

    #[test]
    fn known_subroutes_map_to_event_names() {
        assert_eq!(subroute_to_event("session_start"), Some("SessionStart"));
        assert_eq!(subroute_to_event("pre_tool"), Some("PreToolUse"));
        assert_eq!(subroute_to_event("tool_fail"), Some("PostToolUseFailure"));
        assert_eq!(subroute_to_event("permission"), Some("PermissionRequest"));
    }

    #[test]
    fn unknown_subroute_is_none() {
        assert_eq!(subroute_to_event("not_a_hook"), None);
        assert_eq!(subroute_to_event(""), None);
    }

    /// The `Elicitation` hook payload the real `claude` 2.1.332 TUI posted
    /// (in a PTY) when a stdio MCP server sent a form `elicitation/create`.
    /// Verbatim except the session id and paths.
    const REAL_PTY_FORM_HOOK: &str = r#"{"session_id":"pty-1","transcript_path":"/home/u/.claude/projects/p/pty-1.jsonl","cwd":"/w","prompt_id":"2d3f47c4","hook_event_name":"Elicitation","mcp_server_name":"demo","message":"Pick deployment settings","mode":"form","requested_schema":{"type":"object","properties":{"env":{"type":"string","title":"Environment","enum":["staging","prod"]},"replicas":{"type":"integer","title":"Replicas","minimum":1,"maximum":9},"dry_run":{"type":"boolean","title":"Dry run"},"note":{"type":"string","title":"Note"}},"required":["env","replicas"]}}"#;

    fn hook_post(body: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/hook")
            .header(header::HOST, "127.0.0.1:7890")
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    /// A Workspacer-launched PTY session: one with a wrapper attached. The
    /// receiver is returned so the wrapper stays live for the test.
    fn pty_session(
        store: &SessionStore,
        id: &str,
    ) -> tokio::sync::mpsc::UnboundedReceiver<crate::protocol::WrapperMessage> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        store
            .register_wrapper(id, "/w", crate::session::store::WrapperHandle { tx })
            .expect("wrapper registers");
        rx
    }

    /// A PTY Claude session's MCP question used to reach claudemon only as a
    /// `Notification {notification_type:"elicitation_dialog"}` the state
    /// machine ignored: no card, the session stayed "working", and the app
    /// showed nothing. Now the `Elicitation` hook parks the same marked card a
    /// stream session shows, `/answer` resolves it, and the answer goes back
    /// as the hook output the CLI forwards to the MCP server.
    #[tokio::test]
    async fn a_pty_elicitation_hook_parks_the_card_and_returns_the_answer() {
        let store = SessionStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let app = router(store.clone());
        let call = tokio::spawn(app.oneshot(hook_post(REAL_PTY_FORM_HOOK)));
        let state = loop {
            let state = store.get("pty-1").unwrap();
            if state.mode == crate::session::SessionMode::Question {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let Some(crate::session::state::Pending::Question { questions, raw }) = state.pending()
        else {
            panic!("expected a question card, got {:?}", state.pending());
        };
        assert_eq!(questions.len(), 5, "four fields, then consent");
        assert!(
            questions
                .iter()
                .all(|q| q.elicitation.as_deref() == Some("demo")),
            "marked, so clients show it as the MCP server's request"
        );
        // The hook carries no `property_order`: required fields lead, in the
        // server's `required` order, then the rest.
        let headers: Vec<_> = questions
            .iter()
            .filter_map(|q| q.header.as_deref())
            .collect();
        assert_eq!(
            headers,
            ["Environment", "Replicas", "Dry run", "Note", "demo asks"]
        );
        assert!(raw.get("transcript_path").is_none());
        let card = raw["pending_id"].as_str().unwrap().to_owned();
        // The terminal keeps firing hooks while this one is held (seen live:
        // a queued prompt's `UserPromptSubmit` landed mid-question and wiped
        // the card, so the answer was refused). They leave the card alone.
        for event in ["UserPromptSubmit", "PostToolUse", "PreToolUse"] {
            store.ingest(
                serde_json::from_value(json!({
                    "hook_event_name": event, "session_id": "pty-1", "cwd": "/w",
                    "tool_name": "Bash", "prompt": "queued"
                }))
                .unwrap(),
            );
            let now = store.get("pty-1").unwrap();
            assert_eq!(now.mode, crate::session::SessionMode::Question, "{event}");
            assert!(now.pending().is_some(), "{event} kept the card");
        }
        assert!(store.submit_managed_answer(
            "pty-1",
            crate::session::ManagedAnswer {
                answers: Some(vec![
                    "prod".into(),
                    "3".into(),
                    "Yes".into(),
                    String::new(),
                    "Submit".into(),
                ]),
                request_id: Some(card),
                ..Default::default()
            },
        ));
        let resp = call.await.unwrap().unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let out: Value = serde_json::from_slice(&body).unwrap();
        // The exact shape the CLI forwards (verified: a hook answering this
        // way reached the MCP server as this accept, and no dialog opened).
        assert_eq!(
            out,
            json!({ "hookSpecificOutput": { "hookEventName": "Elicitation", "action": "accept",
                "content": { "env": "prod", "replicas": 3, "dry_run": true } } })
        );
        let after = store.get("pty-1").unwrap();
        assert!(after.pending().is_none(), "the card is released");
        assert_ne!(after.mode, crate::session::SessionMode::Question);
    }

    /// No answer in time, a form the card cannot express, or a terminal
    /// Workspacer does not show (no wrapper: the user's own `claude`): the
    /// hook returns no answer, and the CLI opens its own dialog instead.
    #[tokio::test]
    async fn a_pty_elicitation_falls_back_to_the_terminal_dialog() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let payload: Value = serde_json::from_str(REAL_PTY_FORM_HOOK).unwrap();
        let out =
            answer_elicitation(&store, &conv, "pty-1", &payload, Duration::from_millis(20)).await;
        assert_eq!(out, json!({}));
        assert!(store.get("pty-1").unwrap().pending().is_none());

        let mut nested = payload.clone();
        nested["requested_schema"]["properties"]["who"] = json!({ "type": "object" });
        let out = answer_elicitation(&store, &conv, "pty-1", &nested, Duration::from_secs(5)).await;
        assert_eq!(out, json!({}));
        assert!(store.get("pty-1").unwrap().pending().is_none());

        // A declined url card answers `decline` with no `content` key.
        let url = json!({ "session_id": "pty-1", "hook_event_name": "Elicitation",
            "mcp_server_name": "demo", "message": "Sign in to Demo", "mode": "url",
            "url": "https://example.com/login", "elicitation_id": "el-42" });
        let waiting = {
            let store = store.clone();
            let conv = conv.clone();
            tokio::spawn(async move {
                answer_elicitation(&store, &conv, "pty-1", &url, Duration::from_secs(5)).await
            })
        };
        while store.get("pty-1").unwrap().pending().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(store.submit_managed_answer(
            "pty-1",
            crate::session::ManagedAnswer {
                option: Some(2),
                ..Default::default()
            },
        ));
        assert_eq!(
            waiting.await.unwrap(),
            json!({ "hookSpecificOutput": { "hookEventName": "Elicitation", "action": "decline" } })
        );

        // No wrapper: a terminal Workspacer does not show is never held.
        let bare = SessionStore::new();
        let resp = router(bare.clone())
            .oneshot(hook_post(REAL_PTY_FORM_HOOK))
            .await
            .unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({}));
        assert!(bare.get("pty-1").is_none_or(|s| s.pending().is_none()));
    }

    /// A url-mode elicitation from `server`, as the PTY hook posts it.
    fn url_hook(server: &str) -> Value {
        json!({ "session_id": "pty-1", "hook_event_name": "Elicitation",
            "mcp_server_name": server, "message": format!("Sign in to {server}"), "mode": "url",
            "url": format!("https://{server}.example.com/login"), "elicitation_id": format!("el-{server}") })
    }

    /// Hold one elicitation hook open on a task, as the router does.
    fn hold(
        store: &SessionStore,
        conv: &ConversationStore,
        payload: Value,
        hold: Duration,
    ) -> tokio::task::JoinHandle<Value> {
        let (store, conv) = (store.clone(), conv.clone());
        tokio::spawn(
            async move { answer_elicitation(&store, &conv, "pty-1", &payload, hold).await },
        )
    }

    /// The card on screen, once it is the one `server` raised.
    async fn card_from(store: &SessionStore, server: &str) -> String {
        for _ in 0..400 {
            if let Some(crate::session::state::Pending::Question { questions, raw }) =
                store.get("pty-1").unwrap().pending()
            {
                if questions[0].elicitation.as_deref() == Some(server) {
                    return raw["pending_id"].as_str().unwrap().to_owned();
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "{server}'s card never surfaced: {:?}",
            store.get("pty-1").unwrap().pending()
        );
    }

    fn pick(option: u8, card: &str) -> crate::session::ManagedAnswer {
        crate::session::ManagedAnswer {
            option: Some(option),
            request_id: Some(card.to_owned()),
            ..Default::default()
        }
    }

    const DECLINE: fn() -> Value =
        || json!({ "hookSpecificOutput": { "hookEventName": "Elicitation", "action": "decline" } });
    const ACCEPT: fn() -> Value =
        || json!({ "hookSpecificOutput": { "hookEventName": "Elicitation", "action": "accept" } });

    /// Two MCP tools eliciting in parallel on one PTY session. The second
    /// park used to drop the first card and replace its answer channel: the
    /// first hook then sat out its whole hold with no card and no route, and
    /// its late release cleared whatever Ask card was up by then. Now they
    /// take turns, each answer reaches the hook whose card it answered, and
    /// neither card leaks.
    #[tokio::test]
    async fn concurrent_pty_elicitations_take_turns_and_each_gets_its_own_answer() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let a = hold(&store, &conv, url_hook("alpha"), Duration::from_secs(10));
        let a_card = card_from(&store, "alpha").await;
        let b = hold(&store, &conv, url_hook("beta"), Duration::from_secs(10));
        // B waits its turn: A's card stays up, and B is still held.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            card_from(&store, "alpha").await,
            a_card,
            "B did not clobber A's card"
        );
        assert!(!b.is_finished());

        assert!(store.submit_managed_answer("pty-1", pick(2, &a_card)));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), a)
                .await
                .unwrap()
                .unwrap(),
            DECLINE()
        );

        let b_card = card_from(&store, "beta").await;
        assert_ne!(a_card, b_card);
        // A stale answer naming A's card does not answer B.
        store.submit_managed_answer("pty-1", pick(2, &a_card));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!b.is_finished(), "an answer for A's card must not answer B");
        assert_eq!(card_from(&store, "beta").await, b_card);
        // An answer without a requestId binds to the card on screen (`/answer`
        // fills it in from the shown card, as the stream path does).
        assert!(store.submit_managed_answer(
            "pty-1",
            crate::session::ManagedAnswer {
                option: Some(1),
                ..Default::default()
            },
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), b)
                .await
                .unwrap()
                .unwrap(),
            ACCEPT()
        );

        let after = store.get("pty-1").unwrap();
        assert!(
            after.pending().is_none(),
            "no card leaked: {:?}",
            after.pending()
        );
        assert_ne!(after.mode, crate::session::SessionMode::Question);
        assert!(
            !store.submit_managed_answer("pty-1", pick(1, &b_card)),
            "no answer channel leaked"
        );
    }

    /// A late release names its own card: an earlier hook whose card is
    /// already gone must not clear the Ask card up now.
    #[test]
    fn an_ask_release_clears_only_its_own_card() {
        use crate::session::state::{Pending, PendingOwner, PendingWrite};
        use crate::session::SessionMode;
        let store = SessionStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let card = |id: &str| Pending::Question {
            questions: vec![],
            raw: json!({ "pending_id": id }),
        };
        store.set_managed_mode(
            "pty-1",
            SessionMode::Question,
            PendingWrite::Park(PendingOwner::Ask, card("c")),
        );
        let after = store
            .set_managed_mode(
                "pty-1",
                SessionMode::Responding,
                PendingWrite::Release(PendingOwner::Ask, "a".into()),
            )
            .unwrap();
        assert_eq!(after.mode, SessionMode::Question);
        assert_eq!(after.pending().and_then(Pending::pending_id), Some("c"));
        let after = store
            .set_managed_mode(
                "pty-1",
                SessionMode::Responding,
                PendingWrite::Release(PendingOwner::Ask, "c".into()),
            )
            .unwrap();
        assert!(after.pending().is_none());
        assert_eq!(after.mode, SessionMode::Responding);
    }

    /// The session ends while an elicitation hook is held (and a second one
    /// is queued behind it). `SessionEnd` wipes the slot; the held hook's
    /// release used to land on the empty slot and adopt `Responding`, so a
    /// Stopped session came back as "working". Now the end wakes the held
    /// hook at once, the queued one does not park on a dead session, and the
    /// row stays Stopped.
    #[tokio::test]
    async fn a_session_ending_under_a_held_elicitation_stays_stopped_and_wakes_the_hook() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let a = hold(&store, &conv, url_hook("alpha"), Duration::from_secs(60));
        card_from(&store, "alpha").await;
        let b = hold(&store, &conv, url_hook("beta"), Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(20)).await;
        store.ingest(
            serde_json::from_value(json!({
                "hook_event_name": "SessionEnd", "session_id": "pty-1", "cwd": "/w"
            }))
            .unwrap(),
        );
        let woke = tokio::time::timeout(Duration::from_secs(2), a).await;
        assert_eq!(
            woke.expect("the held hook returns promptly").unwrap(),
            json!({})
        );
        let queued = tokio::time::timeout(Duration::from_secs(2), b).await;
        assert_eq!(
            queued.expect("the queued hook returns promptly").unwrap(),
            json!({})
        );
        let row = store.get("pty-1").unwrap();
        assert_eq!(row.mode, crate::session::SessionMode::Stopped);
        assert!(row.pending().is_none());
    }

    /// An answer the form cannot take ("abc" for an integer) is declined —
    /// and, like the stream path, says so in the conversation instead of the
    /// card silently going away.
    #[tokio::test]
    async fn an_invalid_pty_elicitation_answer_is_declined_with_a_notice() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let _wrapper = pty_session(&store, "pty-1");
        let payload: Value = serde_json::from_str(REAL_PTY_FORM_HOOK).unwrap();
        let held = hold(&store, &conv, payload, Duration::from_secs(10));
        let card = card_from(&store, "demo").await;
        assert!(store.submit_managed_answer(
            "pty-1",
            crate::session::ManagedAnswer {
                answers: Some(vec![
                    "prod".into(),
                    "abc".into(),
                    "Yes".into(),
                    String::new(),
                    "Submit".into()
                ]),
                request_id: Some(card),
                ..Default::default()
            },
        ));
        assert_eq!(held.await.unwrap(), DECLINE());
        let (_, items) = conv.snapshot("pty-1").expect("a notice was pushed");
        assert!(
            items.iter().any(|i| matches!(i,
                crate::session::conversation::ConversationItem::AssistantNotice { text, .. }
                    if text.contains("couldn't be sent to the MCP server"))),
            "{items:?}"
        );
    }
}
