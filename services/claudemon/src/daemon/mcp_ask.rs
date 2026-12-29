//! Minimal MCP (Model Context Protocol) streamable-HTTP endpoint exposing one
//! tool: `AskUserQuestion`.
//!
//! Why this exists: Claude Code has a native AskUserQuestion tool whose
//! PreToolUse hook the daemon already turns into `Pending::Question` (the GUI
//! renders a picker and answers via `POST /sessions/:id/answer`). Other
//! agents — Codex in particular — have no such tool, so their questions arrive
//! as plain prose the user has to answer by typing. Registering this endpoint
//! as an MCP server in the agent's config gives any MCP-speaking provider the
//! same structured question channel: the tool call lands here, we park the
//! session in `SessionMode::Question` (which the GUI already knows how to
//! render), block until `/answer` resolves it through the store's managed
//! answer channel, and hand the chosen options back as the tool result.
//!
//! Ownership note (this endpoint is a SECOND writer of the session's pending
//! slot): the driver task for codex/opencode/pi parks approval cards on the
//! same slot, holds the request id in its own FIFO, and re-surfaces a queued
//! card only from its `/approve` decision arm. So this shim must never destroy
//! what it did not raise — it parks and releases as
//! [`PendingOwner::Ask`](crate::session::state::PendingOwner::Ask), which makes
//! the store displace a driver's card rather than overwrite it and restore it
//! when the question ends. Until 2026-08-23 both writes here were unattributed:
//! a question raised beside a parked approval overwrote the card and then
//! cleared the slot, leaving the agent blocked on an approval nothing could
//! answer. The `PendingWrite` intent is the fence; do not reach past it.
//!
//! The answer channel is the shim's own (`register_ask_answer`), apart from
//! the driver's: a codex driver parks questions of its own
//! (`item/tool/requestUserInput`) and `/answer` routes by whichever feed owns
//! the displayed card. Sharing one last-writer-wins slot used to let this
//! shim's unregister strip the driver's channel for the rest of the session.
//!
//! Concurrent asks on one session take turns: each waits for the session's
//! Ask turn before parking and gives it back once its card is released (see
//! [`QuestionGuard`]), so the one channel and the one card are never shared.
//!
//! Transport notes: this is the "streamable HTTP" MCP transport in its
//! simplest legal form — one JSON-RPC request per POST, one JSON response, no
//! SSE stream (we never need server-initiated messages). The session identity
//! rides in the URL (`/mcp/ask/:session_id`) rather than an MCP header so a
//! spawner can point each agent at its own session with nothing but a URL.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::session::state::{Pending, PendingOwner, PendingQuestion, PendingWrite};
use crate::session::{ManagedAnswer, SessionMode, SessionStore};

/// How long a question may sit unanswered before we give up and unblock the
/// agent. Deliberately generous — the whole point is that the user may be
/// away; a real answer hours later still beats the agent guessing. The drop
/// guard keeps a timeout from wedging the session in `Question`.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Fallback protocol version when the client doesn't state one. Matches the
/// MCP revision this endpoint was written against.
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// JSON-RPC 2.0 error codes (the only ones we emit).
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// `POST /mcp/ask/:session_id` — the whole MCP server. One JSON-RPC message
/// in, one out; notifications get an empty 202 per the streamable-HTTP spec.
pub async fn handle(
    State(store): State<SessionStore>,
    Path(session_id): Path<String>,
    Json(req): Json<Value>,
) -> Response {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned().filter(|v| !v.is_null());

    // Notifications (no id) never get a JSON-RPC response — the transport
    // acknowledges them with an empty 202. `notifications/initialized` is the
    // one we expect, but any id-less message takes this path.
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };

    match method {
        "initialize" => rpc_result(id, initialize_result(&req)),
        "tools/list" => rpc_result(id, json!({ "tools": [ask_user_question_tool()] })),
        "tools/call" => tools_call(&store, &session_id, id, &req).await,
        _ => rpc_error(id, METHOD_NOT_FOUND, &format!("method not found: {method}")),
    }
}

/// The `initialize` result. We echo whatever protocol version the client
/// asked for — this endpoint's surface (tools only, single-response POSTs) is
/// valid under every published revision, so agreeing is always safe.
fn initialize_result(req: &Value) -> Value {
    let version = req
        .pointer("/params/protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": {
            "name": "workspacer-ask",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

/// The one tool we serve. The input schema mirrors Claude Code's native
/// AskUserQuestion exactly, so questions parse straight into
/// [`PendingQuestion`] and render in the GUI identically to Claude's.
fn ask_user_question_tool() -> Value {
    json!({
        "name": "AskUserQuestion",
        // Asking changes nothing. Codex refuses an unmarked tool outright at the
        // access level that never asks.
        "annotations": { "readOnlyHint": true },
        "description": "Ask the user one or more multiple-choice questions through the workspacer GUI and wait for their answer. The call blocks until the user responds, so use it whenever a decision is genuinely the user's to make (ambiguous requirements, destructive actions, a fork in the road you should not pick alone) rather than guessing. Each question offers a short list of options; the result reports the option the user chose (or their free-form text) per question.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string" },
                            "header": { "type": "string" },
                            "multiSelect": { "type": "boolean" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "description": { "type": "string" }
                                    },
                                    "required": ["label"]
                                }
                            }
                        },
                        "required": ["question", "options"]
                    }
                }
            },
            "required": ["questions"]
        }
    })
}

/// Why a parked question ended without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// The answer channel closed: the session ended or restarted under the
    /// question (`SessionStore::wake_held_asks`), or was torn down.
    Closed,
    /// Nobody answered before the caller's deadline (which also covers time
    /// spent queued behind an earlier question on the same session).
    TimedOut,
}

/// One [`PendingOwner::Ask`] question on the session's card, from park to
/// release, and the session's Ask turn for that whole span.
///
/// The await on the answer can end four ways: answered, timed out, channel
/// closed, or the HTTP request dropped mid-flight (agent killed, connection
/// reset). The first three run code we control, but the fourth just drops the
/// future — so the release lives in `Drop`, and the completed paths call
/// [`finish`](Self::finish) which releases once and defuses the drop arm.
/// Without this, an aborted ask would wedge the session in `Question` with a
/// picker no one can satisfy.
///
/// Concurrency: the Ask feed has one card and one answer channel per session,
/// so its callers take turns (`SessionStore::ask_turn`, FIFO). Two MCP tools
/// eliciting in parallel on one PTY session used to clobber each other: the
/// second park dropped the first card and replaced its channel, the first
/// caller then waited out its hold with no card and no route, and its late
/// release cleared whatever Ask card was up by then. Now the second waits for
/// the first to be released, and a release names its own card
/// ([`PendingWrite::Release`]), so it can never clear another — nor revive a
/// session that ended under it.
pub(crate) struct QuestionGuard {
    store: SessionStore,
    session_id: String,
    /// This card's `raw.pending_id`.
    card_id: String,
    /// Weak, so the store's registration is the channel's only strong
    /// sender and removing it wakes [`Self::answer`] with `Closed`.
    tx: mpsc::WeakUnboundedSender<ManagedAnswer>,
    rx: mpsc::UnboundedReceiver<ManagedAnswer>,
    defused: bool,
    /// Held until this guard is dropped — after `finish` has released the
    /// card (fields drop after `Drop::drop` runs).
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

impl QuestionGuard {
    /// Wait for the session's Ask turn (until `deadline`), then park `card`
    /// as an [`PendingOwner::Ask`] question and return the guard that
    /// releases it. The answer channel is registered first so an instant
    /// `/answer` (racing the mode broadcast) can't miss it, then the mode
    /// flips — the broadcast is what makes the GUI render the picker.
    ///
    /// A card without a `raw.pending_id` is given one, so `/answer` can bind
    /// to it and the release can name it.
    ///
    /// Also used by the hook router for a PTY Claude session's MCP
    /// elicitation (`daemon::hook`), which is the same shape of thing: a
    /// question raised beside the session's own feed, answered through
    /// `/answer`, over when its caller stops waiting.
    pub(crate) async fn park(
        store: &SessionStore,
        session_id: &str,
        mut card: Pending,
        deadline: tokio::time::Instant,
    ) -> Result<Self, Unanswered> {
        let turn = store.ask_turn(session_id);
        let Ok(turn) = tokio::time::timeout_at(deadline, turn.lock_owned()).await else {
            return Err(Unanswered::TimedOut);
        };
        // The session may have ended while this caller waited its turn.
        if store
            .get(session_id)
            .is_none_or(|s| s.mode == SessionMode::Stopped)
        {
            return Err(Unanswered::Closed);
        }
        let card_id = stamp_card_id(&mut card);
        let (tx, rx) = mpsc::unbounded_channel::<ManagedAnswer>();
        let weak = tx.downgrade();
        store.register_ask_answer(session_id, tx);
        let guard = QuestionGuard {
            store: store.clone(),
            session_id: session_id.to_string(),
            card_id,
            tx: weak,
            rx,
            defused: false,
            _turn: turn,
        };
        store.set_managed_mode(
            session_id,
            SessionMode::Question,
            PendingWrite::Park(PendingOwner::Ask, card),
        );
        Ok(guard)
    }

    /// Wait for the user's answer to this card until `deadline`. An answer
    /// naming another card (`requestId`) is not this one's and is skipped —
    /// `/answer` without a `requestId` is bound to the card on screen, the
    /// same rule the stream driver applies to its head.
    pub(crate) async fn answer(
        &mut self,
        deadline: tokio::time::Instant,
    ) -> Result<ManagedAnswer, Unanswered> {
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Err(_) => return Err(Unanswered::TimedOut),
                Ok(None) => return Err(Unanswered::Closed),
                Ok(Some(answer))
                    if answer
                        .request_id
                        .as_deref()
                        .is_some_and(|id| id != self.card_id) =>
                {
                    tracing::debug!(session = %self.session_id, card = %self.card_id, "ask: answer for another card — skipped");
                }
                Ok(Some(answer)) => return Ok(answer),
            }
        }
    }

    /// Release this card (only this card — see [`PendingWrite::Release`]) and
    /// drop our answer channel if it is still ours, then defuse.
    pub(crate) fn finish(&mut self) {
        if self.defused {
            return;
        }
        self.defused = true;
        // `Release(Ask, id)`: this guard owns ONE card — it parked it, and it
        // is the one thing that knows the question is over (answered, or timed
        // out with the tool call already returning an error to the agent). It
        // owns nothing else. Naming the feed keeps this from clearing a
        // driver's approval card that the question merely displaced (the store
        // restores that card instead); naming the card keeps it from clearing
        // a later Ask card, or adopting `Responding` on a session whose slot
        // a session end already wiped.
        self.store.set_managed_mode(
            &self.session_id,
            SessionMode::Responding,
            PendingWrite::Release(PendingOwner::Ask, self.card_id.clone()),
        );
        // Unregister only AFTER the card is released: until then an answer is
        // routed to this (Ask) feed by the card's owner, and must find it.
        if let Some(tx) = self.tx.upgrade() {
            self.store.unregister_ask_answer_if(&self.session_id, &tx);
        }
    }
}

impl Drop for QuestionGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The card's `raw.pending_id`, minting one (`ask-<uuid>`) when it has none.
fn stamp_card_id(card: &mut Pending) -> String {
    let raw = match card {
        Pending::Approval { raw, .. } | Pending::Question { raw, .. } => raw,
    };
    if let Some(id) = raw.get("pending_id").and_then(Value::as_str) {
        return id.to_owned();
    }
    let id = format!("ask-{}", uuid::Uuid::new_v4());
    if !raw.is_object() {
        *raw = json!({ "value": raw.take() });
    }
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("pending_id".into(), json!(id));
    }
    id
}

/// `tools/call` — parse the questions, park the session in `Question`, block
/// until the GUI answers (or we give up), and report the choices.
async fn tools_call(store: &SessionStore, session_id: &str, id: Value, req: &Value) -> Response {
    let tool = req.pointer("/params/name").and_then(Value::as_str);
    if tool != Some("AskUserQuestion") {
        return rpc_error(
            id,
            INVALID_PARAMS,
            &format!("unknown tool: {}", tool.unwrap_or("(none)")),
        );
    }
    let arguments = req
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or(Value::Null);
    // The wire spells `multiSelect`; PendingQuestion's serde alias absorbs it.
    let questions: Vec<PendingQuestion> = match arguments
        .get("questions")
        .cloned()
        .ok_or_else(|| "missing required argument: questions".to_string())
        .and_then(|q| serde_json::from_value(q).map_err(|e| format!("invalid questions: {e}")))
    {
        Ok(q) => q,
        Err(msg) => return rpc_error(id, INVALID_PARAMS, &msg),
    };
    if questions.is_empty() {
        return rpc_error(id, INVALID_PARAMS, "questions must not be empty");
    }
    if store.get(session_id).is_none() {
        return rpc_error(
            id,
            INVALID_PARAMS,
            &format!("unknown session: {session_id}"),
        );
    }

    // Park the question (see `QuestionGuard::park` for the ordering), after
    // any earlier question on this session has been released.
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    let answer = match QuestionGuard::park(
        store,
        session_id,
        Pending::Question {
            questions: questions.clone(),
            raw: arguments,
        },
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
        Ok(answer) => rpc_result(
            id,
            json!({
                "content": [{ "type": "text", "text": summarize(&questions, &answer) }],
                "isError": false,
            }),
        ),
        // Channel closed (session torn down mid-question) or nobody answered
        // in time. Tool-level failures are MCP *results* with isError, not
        // JSON-RPC errors — the agent should read and react, not crash.
        Err(Unanswered::Closed) => {
            tool_error(id, "the session was closed before the user answered")
        }
        Err(Unanswered::TimedOut) => tool_error(id, "timed out waiting for the user to answer"),
    }
}

/// Render the user's answer as one line per question, resolving option
/// numbers to their labels so the agent reads the choice, not an index.
///
/// `ManagedAnswer` carries either `answers` (one entry per question: an
/// option number as a string, or free text) or a single `option`/`text` for
/// the one-question case — the same vocabulary `/answer` accepts.
fn summarize(questions: &[PendingQuestion], answer: &ManagedAnswer) -> String {
    let mut lines = Vec::with_capacity(questions.len());
    for (i, q) in questions.iter().enumerate() {
        let raw = match &answer.answers {
            Some(answers) => answers.get(i).cloned(),
            // Single-answer shape only addresses the first question.
            None if i == 0 => answer
                .option
                .map(|o| o.to_string())
                .or_else(|| answer.text.clone()),
            None => None,
        };
        let chosen = match raw {
            // An option number in range means "that option's label";
            // anything else is free text and passes through verbatim.
            Some(r) => match r.trim().parse::<usize>() {
                Ok(n) if (1..=q.options.len()).contains(&n) => q.options[n - 1].label.clone(),
                _ => r,
            },
            None => "(no answer)".to_string(),
        };
        lines.push(format!("{}: {}", q.question, chosen));
    }
    lines.join("\n")
}

/// A tool-level failure: JSON-RPC success carrying `isError: true` content.
fn tool_error(id: Value, message: &str) -> Response {
    rpc_result(
        id,
        json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    )
}

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::{router, ApiState};
    use crate::session::ConversationStore;
    use crate::store::Db;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt; // for `oneshot`

    /// Mirror of `api::test_support::test_state`: a throwaway on-disk db + fresh stores.
    fn test_state() -> ApiState {
        let db_path = crate::testtmp::db_path("mcp-ask-test");
        ApiState {
            store: SessionStore::new(),
            db: Db::open(&db_path).expect("open test db"),
            conv: ConversationStore::new(),
        }
    }

    async fn request(state: ApiState, req: Request<Body>) -> (StatusCode, Vec<u8>) {
        let resp = router(state).oneshot(req).await.expect("router responds");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("collect body");
        (status, bytes.to_vec())
    }

    fn post_rpc(session_id: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(format!("/mcp/ask/{session_id}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn rpc(state: ApiState, session_id: &str, body: Value) -> Value {
        let (status, bytes) = request(state, post_rpc(session_id, body)).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&bytes).expect("json-rpc response body")
    }

    #[tokio::test]
    async fn get_is_method_not_allowed() {
        let req = Request::builder()
            .uri("/mcp/ask/sess-1")
            .body(Body::empty())
            .unwrap();
        let (status, _) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn initialize_echoes_version_and_names_the_server() {
        let v = rpc(
            test_state(),
            "sess-1",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2024-11-05", "capabilities": {} },
            }),
        )
        .await;
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(v["result"]["serverInfo"]["name"], "workspacer-ask");
        assert!(v["result"]["capabilities"]["tools"].is_object());
    }

    #[tokio::test]
    async fn initialize_without_version_uses_the_default() {
        let v = rpc(
            test_state(),
            "sess-1",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
        )
        .await;
        assert_eq!(v["result"]["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
    }

    #[tokio::test]
    async fn initialized_notification_is_202() {
        let req = post_rpc(
            "sess-1",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn tools_list_offers_ask_user_question() {
        let v = rpc(
            test_state(),
            "sess-1",
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;
        let tools = v["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "AskUserQuestion");
        assert_eq!(
            tools[0]["inputSchema"]["required"],
            json!(["questions"]),
            "schema requires questions"
        );
    }

    #[tokio::test]
    async fn unknown_method_is_method_not_found() {
        let v = rpc(
            test_state(),
            "sess-1",
            json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }),
        )
        .await;
        assert_eq!(v["error"]["code"], METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn tools_call_missing_questions_is_invalid_params() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let v = rpc(
            state,
            "sess-1",
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "AskUserQuestion", "arguments": {} },
            }),
        )
        .await;
        assert_eq!(v["error"]["code"], INVALID_PARAMS);
        assert!(v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("questions"));
    }

    #[tokio::test]
    async fn tools_call_unknown_session_is_an_error() {
        let v = rpc(
            test_state(),
            "nope",
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "AskUserQuestion", "arguments": {
                    "questions": [{ "question": "?", "options": [{ "label": "a" }] }],
                }},
            }),
        )
        .await;
        assert_eq!(v["error"]["code"], INVALID_PARAMS);
        assert!(v["error"]["message"].as_str().unwrap().contains("nope"));
    }

    #[tokio::test]
    async fn tools_call_blocks_until_answered_then_reports_the_choice() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");

        // The call blocks on the answer channel, so dispatch it as a task…
        let call_state = state.clone();
        let call = tokio::spawn(async move {
            rpc(
                call_state,
                "sess-1",
                json!({
                    "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                    "params": { "name": "AskUserQuestion", "arguments": {
                        "questions": [{
                            "question": "Which db?",
                            "header": "Database",
                            "multiSelect": false,
                            "options": [
                                { "label": "sqlite", "description": "file-backed" },
                                { "label": "postgres" }
                            ],
                        }],
                    }},
                }),
            )
            .await
        });

        // …wait for it to park the session in Question…
        let mode = |s: &ApiState| s.store.get("sess-1").map(|st| st.mode);
        for _ in 0..200 {
            if mode(&state) == Some(SessionMode::Question) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let pending = state.store.get("sess-1").unwrap();
        assert_eq!(pending.mode, SessionMode::Question, "question is parked");

        // …answer through the same store path `POST /sessions/:id/answer` uses.
        assert!(state.store.submit_managed_answer(
            "sess-1",
            ManagedAnswer {
                option: Some(2),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        ));

        let v = call.await.expect("call task");
        assert_eq!(v["result"]["isError"], false);
        assert_eq!(
            v["result"]["content"][0]["text"], "Which db?: postgres",
            "option 2 resolves to its label"
        );
        // The ask must leave the session out of Question — back to Responding.
        assert_eq!(mode(&state), Some(SessionMode::Responding));
    }

    #[tokio::test]
    async fn aborted_ask_restores_mode_and_channel_via_drop_guard() {
        // The restore lives ONLY in QuestionGuard::drop: when the HTTP request
        // is dropped mid-question (agent killed, connection reset) the future
        // runs no code after its await, so Drop is the one place that can put
        // the session back. Aborting the in-flight tools/call task simulates
        // exactly that.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");

        let call_state = state.clone();
        let call = tokio::spawn(async move {
            rpc(
                call_state,
                "sess-1",
                json!({
                    "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                    "params": { "name": "AskUserQuestion", "arguments": {
                        "questions": [{
                            "question": "Which db?",
                            "options": [{ "label": "sqlite" }, { "label": "postgres" }],
                        }],
                    }},
                }),
            )
            .await
        });

        // Wait for the question to park…
        let mode = |s: &ApiState| s.store.get("sess-1").map(|st| st.mode);
        for _ in 0..200 {
            if mode(&state) == Some(SessionMode::Question) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(mode(&state), Some(SessionMode::Question), "question parked");

        // …then kill the request mid-question.
        call.abort();
        let err = call.await.expect_err("the aborted call never completes");
        assert!(err.is_cancelled());

        // Drop must have restored the session: back to Responding, no pending
        // question left for the GUI to render.
        let restored = state.store.get("sess-1").unwrap();
        assert_eq!(restored.mode, SessionMode::Responding);
        assert!(restored.pending().is_none(), "no orphaned question card");
        // And the answer channel was unregistered, not leaked: /answer falls
        // through (false) instead of feeding a dead question.
        assert!(!state.store.submit_managed_answer(
            "sess-1",
            ManagedAnswer {
                option: Some(1),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        ));
    }

    /// A driver-owned approval card, exactly as `codex::surface_approval` /
    /// `opencode::surface_permission` / `pi::surface_dialog` park it.
    fn park_driver_approval(store: &SessionStore, session_id: &str, tool: &str) {
        store.set_managed_mode(
            session_id,
            SessionMode::Approval,
            PendingWrite::Park(
                PendingOwner::Primary,
                Pending::Approval {
                    tool: Some(tool.to_string()),
                    summary: Some(format!("run {tool}")),
                    raw: json!({ "tool": tool }),
                },
            ),
        );
    }

    /// Spawn a `tools/call` and wait until it has parked the question.
    async fn ask_and_wait(state: &ApiState, id: i64) -> tokio::task::JoinHandle<Value> {
        let call_state = state.clone();
        let call = tokio::spawn(async move {
            rpc(
                call_state,
                "sess-1",
                json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": "AskUserQuestion", "arguments": {
                        "questions": [{
                            "question": "Which db?",
                            "options": [{ "label": "sqlite" }, { "label": "postgres" }],
                        }],
                    }},
                }),
            )
            .await
        });
        for _ in 0..200 {
            if state.store.get("sess-1").map(|s| s.mode) == Some(SessionMode::Question) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(
            state.store.get("sess-1").map(|s| s.mode),
            Some(SessionMode::Question),
            "the ask must have parked its question"
        );
        call
    }

    /// This shim is a SECOND writer on a managed session's single pending slot:
    /// the driver (codex/opencode/pi) parks approval cards there, and the ask
    /// parks questions. The driver holds the approval's JSON-RPC id in its own
    /// FIFO and only re-surfaces the card from its `/approve` decision arm — so
    /// an ask that clears a slot it never parked destroys the only record the
    /// user could act on, while the CLI stays blocked on the approval forever.
    /// That is the unresolvable-approval shape, reached across two feeds.
    #[tokio::test]
    async fn an_answered_ask_leaves_a_driver_approval_it_did_not_park_intact() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        park_driver_approval(&state.store, "sess-1", "Bash");

        let call = ask_and_wait(&state, 8).await;
        assert!(state.store.submit_managed_answer(
            "sess-1",
            ManagedAnswer {
                option: Some(1),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        ));
        let v = call.await.expect("call task");
        assert_eq!(v["result"]["isError"], false, "the ask itself succeeds");

        let row = state.store.get("sess-1").expect("session state");
        match row.pending() {
            Some(Pending::Approval { ref tool, .. }) => assert_eq!(
                tool.as_deref(),
                Some("Bash"),
                "the driver's approval card must come back once the ask is over"
            ),
            ref other => panic!(
                "the ask cleared an approval it never parked: pending is {other:?} — \
                 the driver's FIFO still holds that request and only re-surfaces it \
                 from its own decision arm, so nothing can answer it now"
            ),
        }
        assert_eq!(
            row.mode,
            SessionMode::Approval,
            "and the session must report the block it is actually under"
        );
    }

    /// The same across `QuestionGuard::drop` — the arm that runs when the agent
    /// dies mid-ask. A previous pass flagged "a non-question request is parked
    /// when the guard drops" as not-reachable-today; it is reachable the moment
    /// a driver parks an approval beside a live ask.
    #[tokio::test]
    async fn an_aborted_ask_leaves_a_driver_approval_it_did_not_park_intact() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        park_driver_approval(&state.store, "sess-1", "Write");

        let call = ask_and_wait(&state, 9).await;
        call.abort();
        let err = call.await.expect_err("the aborted call never completes");
        assert!(err.is_cancelled());

        let row = state.store.get("sess-1").expect("session state");
        match row.pending() {
            Some(Pending::Approval { ref tool, .. }) => {
                assert_eq!(tool.as_deref(), Some("Write"))
            }
            ref other => panic!("the drop guard cleared a foreign approval: pending is {other:?}"),
        }
        assert_eq!(row.mode, SessionMode::Approval);
    }

    #[test]
    fn summarize_maps_multi_answers_and_free_text() {
        let questions: Vec<PendingQuestion> = serde_json::from_value(json!([
            { "question": "Which db?", "options": [{ "label": "sqlite" }, { "label": "postgres" }] },
            { "question": "Name?", "options": [{ "label": "auto" }] },
        ]))
        .unwrap();
        let answer = ManagedAnswer {
            option: None,
            text: None,
            answers: Some(vec!["1".into(), "call it claudemon".into()]),
            answer_kinds: None,
            request_id: None,
        };
        assert_eq!(
            summarize(&questions, &answer),
            "Which db?: sqlite\nName?: call it claudemon"
        );
    }

    #[test]
    fn summarize_answer_index_mapping_edge_cases() {
        // This string is the ONLY thing the agent reads back from
        // AskUserQuestion — an off-by-one in the 1-based window or the n-1
        // index reports the WRONG choice, which is worse than failing.
        let questions: Vec<PendingQuestion> = serde_json::from_value(json!([
            { "question": "Which db?", "options": [{ "label": "sqlite" }, { "label": "postgres" }] },
            { "question": "Region?", "options": [{ "label": "us" }, { "label": "eu" }] },
        ]))
        .unwrap();
        let multi = |answers: Vec<&str>| ManagedAnswer {
            option: None,
            text: None,
            answers: Some(answers.into_iter().map(str::to_owned).collect()),
            answer_kinds: None,
            request_id: None,
        };

        // Out-of-range numbers must pass through verbatim as free text —
        // never index (or panic). "3" is one past the end; "0" one before.
        assert_eq!(
            summarize(&questions, &multi(vec!["3", "0"])),
            "Which db?: 3\nRegion?: 0"
        );

        // An in-range number resolves 1-based, tolerant of whitespace.
        assert_eq!(
            summarize(&questions, &multi(vec![" 2 ", "1"])),
            "Which db?: postgres\nRegion?: us"
        );

        // The single-answer shape addresses only question 0; every other
        // question reports "(no answer)" rather than repeating the choice.
        let single = ManagedAnswer {
            option: Some(1),
            text: None,
            answers: None,
            answer_kinds: None,
            request_id: None,
        };
        assert_eq!(
            summarize(&questions, &single),
            "Which db?: sqlite\nRegion?: (no answer)"
        );

        // Answers shorter than the question list leave the tail unanswered.
        assert_eq!(
            summarize(&questions, &multi(vec!["1"])),
            "Which db?: sqlite\nRegion?: (no answer)"
        );
    }
}
