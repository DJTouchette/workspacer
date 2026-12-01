//! Server→client requests: parking approvals, questions and MCP
//! elicitations as cards, and answering them in Codex's wire shape.

use std::collections::{HashSet, VecDeque};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::*;
use crate::providers::elicitation::{self, ElicitationForm, ElicitationReply, FormError};
use crate::providers::{apply_updates, set_mode, AgentUpdate, UsageAcc};
use crate::session::state::{
    Pending, PendingOption, PendingOwner, PendingQuestion, PendingWrite, SessionMode,
};
use crate::session::{ConversationStore, ManagedAnswer, ManagedDecision, SessionStore};

/// A server→client request parked while the user decides: the JSON-RPC request
/// id (what the answer must name), the thread and turn it belongs to, and what
/// to show, so a request queued *behind* the surfaced one can be re-surfaced
/// when it reaches the head of the FIFO. Mirrors `claude_stream::ParkedCanUse`.
#[derive(Debug)]
pub(super) struct ParkedRequest {
    pub(super) id: Value,
    /// `threadId` / `turnId` from the request params: a turn that ends voids
    /// its requests, and a thread runs one turn at a time.
    pub(super) thread_id: Option<String>,
    pub(super) turn_id: Option<String>,
    /// Answer it automatically with nothing at this moment — a non-blocking
    /// `requestUserInput` (`isBlocking: false`), as codex's own TUI does.
    pub(super) deadline: Option<std::time::Instant>,
    pub(super) kind: ParkedKind,
}

#[derive(Debug)]
pub(super) enum ParkedKind {
    /// A `*/requestApproval`, or an MCP tool-call approval elicitation.
    /// `method` picks the answer shape (see [`approval_result`]).
    Approval {
        method: String,
        tool: Option<String>,
        summary: Option<String>,
        raw: Value,
    },
    /// `item/tool/requestUserInput` (Plan mode's questions). `wire` keeps
    /// Codex's questions, whose ids key the answer; `card` is the same
    /// questions in the shape Claude's AskUserQuestion parks, so every client
    /// renders them with the card it already has.
    Question {
        wire: Vec<Value>,
        card: Vec<PendingQuestion>,
        raw: Value,
    },
    /// A form- or url-mode `mcpServer/elicitation/request`, shown on the
    /// same question card (see `providers::elicitation`): `form` is the
    /// answer key that turns the `/answer` into `{action, content}`.
    Form {
        form: ElicitationForm,
        card: Vec<PendingQuestion>,
        raw: Value,
    },
}

/// The driver's server→client request state: the FIFO of requests waiting on
/// the user, plus the unsupported methods already logged (each is logged once,
/// then answered quietly).
///
/// ONE queue for approvals and questions, because the store's pending slot is
/// one card: whatever is at the head is what the user sees, and an answer of
/// the wrong kind for the head (an `/approve` while a question shows) is
/// dropped rather than aimed at a request the user cannot see.
#[derive(Debug, Default)]
pub(super) struct ServerRequests {
    pub(super) queue: VecDeque<ParkedRequest>,
    pub(super) unsupported_logged: HashSet<String>,
}

/// How long a non-blocking `requestUserInput` waits before it is answered with
/// nothing — codex's TUI gives it a 60s hidden grace plus a 60s visible
/// countdown (`tui/src/bottom_pane/request_user_input`), then submits empty
/// answers. A blocking one waits for the user however long that takes.
pub(super) const NON_BLOCKING_QUESTION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(120);

/// Surface a parked request as the session's pending card. The store's pending
/// is a single slot, so only the FIFO *head* is ever displayed — later requests
/// wait parked and are re-surfaced by [`surface_next`] when the head is
/// answered, keeping the displayed card and the answered request in sync.
pub(super) fn surface_parked(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &ParkedRequest,
) {
    let (mode, pending) = match &parked.kind {
        ParkedKind::Approval {
            tool, summary, raw, ..
        } => (
            SessionMode::Approval,
            Pending::Approval {
                tool: tool.clone(),
                summary: summary.clone(),
                raw: raw.clone(),
            },
        ),
        ParkedKind::Question { card, raw, .. } | ParkedKind::Form { card, raw, .. } => (
            SessionMode::Question,
            Pending::Question {
                questions: card.clone(),
                raw: raw.clone(),
            },
        ),
    };
    set_mode(
        store,
        session_id,
        mode,
        PendingWrite::Park(PendingOwner::Primary, pending),
        cur_mode,
    );
}

/// Show the new FIFO head, or — when the queue is empty — release the card.
/// The mode released to follows the turn: `Responding` while one runs,
/// `Input` when none does (a request outlived its turn, or the server cleared
/// it after the turn ended), never "streaming" for a session that is idle.
pub(super) fn surface_next(
    store: &SessionStore,
    session_id: &str,
    requests: &ServerRequests,
    cur_mode: &mut SessionMode,
    turn_running: bool,
) {
    match requests.queue.front() {
        Some(next) => surface_parked(store, session_id, cur_mode, next),
        None => set_mode(
            store,
            session_id,
            if turn_running {
                SessionMode::Responding
            } else {
                SessionMode::Input
            },
            PendingWrite::Resolve(PendingOwner::Primary),
            cur_mode,
        ),
    }
}

/// Park a request at the back of the FIFO and make sure the head is on the
/// card. A request from an earlier turn of the SAME thread is stale by
/// definition (a thread runs one turn at a time — we missed that turn's end),
/// so it is dropped rather than left blocking the head forever.
pub(super) fn park_request(
    store: &SessionStore,
    session_id: &str,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    parked: ParkedRequest,
) {
    if let (Some(thread), Some(turn)) = (parked.thread_id.clone(), parked.turn_id.clone()) {
        requests.queue.retain(|r| {
            let stale = r.thread_id.as_deref() == Some(thread.as_str())
                && r.turn_id.as_deref().is_some_and(|t| t != turn);
            if stale {
                tracing::debug!(session = %session_id, request = %r.id, "codex: dropped a request from an ended turn");
            }
            !stale
        });
    }
    let mut parked = parked;
    let pid = pending_id(&parked.id);
    let raw = match &mut parked.kind {
        ParkedKind::Approval { raw, .. }
        | ParkedKind::Question { raw, .. }
        | ParkedKind::Form { raw, .. } => raw,
    };
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("pending_id".into(), json!(pid));
    }
    requests.queue.push_back(parked);
    let shown = matches!(*cur_mode, SessionMode::Approval | SessionMode::Question);
    if requests.queue.len() == 1 || !shown {
        surface_parked(store, session_id, cur_mode, &requests.queue[0]);
    }
}

/// The answer to an approval request:
/// - command and file-change approvals take a `{decision}`;
/// - `item/permissions/requestApproval` takes the GRANTED subset of the
///   requested profile (`{permissions, scope}`), so allowing grants exactly
///   what was asked for this turn and denying grants nothing;
/// - an MCP tool-call approval (an elicitation) takes an elicitation result:
///   `accept` with empty content is a plain "Allow" (codex's
///   `parse_mcp_tool_approval_elicitation_response`), `decline` a rejection.
///
/// `session` (the user picked the card's "Always allow" option, `/approve
/// {decision:"yes", alwaysOption}`) sends the session-scoped form of the
/// approve the request offers (see [`always_options`]). The legacy
/// `decision:"always"` is a plain approve and never reaches here as session:
/// - a command approval: `acceptForSession` when its `availableDecisions`
///   lists it (codex's own default list often does not — never the
///   persistent `acceptWithExecpolicyAmendment`, which writes a rule file);
/// - a file change: `acceptForSession` (always in its decision vocabulary);
/// - a permissions request: `scope:"session"`;
/// - an MCP tool call: `_meta:{persist:"session"}` when `_meta.persist`
///   offers `"session"` (codex 0.159 `mcp_tool_call.rs`, read as
///   `ReviewDecision::ApprovedForSession`) — never `"always"`, which
///   persists the approval into config.
pub(super) fn approval_result(method: &str, params: &Value, approve: bool, session: bool) -> Value {
    let session = session && approve && session_grant(method, params).is_some();
    match method {
        "item/permissions/requestApproval" => {
            let mut granted = serde_json::Map::new();
            if approve {
                if let Some(requested) = params.get("permissions").and_then(Value::as_object) {
                    for (key, value) in requested {
                        if !value.is_null() {
                            granted.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            json!({ "permissions": granted, "scope": if session { "session" } else { "turn" } })
        }
        "mcpServer/elicitation/request" if approve => {
            let meta = if session {
                json!({ "persist": "session" })
            } else {
                Value::Null
            };
            json!({ "action": "accept", "content": {}, "_meta": meta })
        }
        "mcpServer/elicitation/request" => {
            json!({ "action": "decline", "content": null, "_meta": null })
        }
        _ => json!({ "decision": match (approve, session) {
            (true, true) => "acceptForSession",
            (true, false) => "accept",
            (false, _) => "decline",
        } }),
    }
}

/// The session-scoped grant this approval request offers, as
/// `(kind, label)` — `None` when it offers none (an "always" is then a plain
/// approve). `kind` is the wire decision it maps to.
pub(super) fn session_grant(method: &str, params: &Value) -> Option<(&'static str, String)> {
    match method {
        "item/commandExecution/requestApproval" => params
            .get("availableDecisions")
            .and_then(Value::as_array)?
            .iter()
            .any(|d| d.as_str() == Some("acceptForSession"))
            .then(|| {
                (
                    "acceptForSession",
                    "Always allow this command for this session".to_string(),
                )
            }),
        // A request for write access under a root (`grantRoot`) says so: the
        // session grant then covers that whole root, not just these files.
        "item/fileChange/requestApproval" => Some((
            "acceptForSession",
            match params
                .get("grantRoot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                Some(root) => format!("Always allow writes under {root} for this session"),
                None => "Always allow changes to these files for this session".to_string(),
            },
        )),
        "item/permissions/requestApproval" => Some((
            "permissionsSession",
            "Grant these permissions for this session".to_string(),
        )),
        "mcpServer/elicitation/request" => {
            let persist = elicitation_body(params).pointer("/_meta/persist")?;
            let offered = match persist {
                Value::String(p) => p == "session",
                Value::Array(list) => list.iter().any(|p| p.as_str() == Some("session")),
                _ => false,
            };
            offered.then(|| {
                (
                    "mcpPersistSession",
                    "Always allow this tool for this session".to_string(),
                )
            })
        }
        _ => None,
    }
}

/// The card's `raw.always_options` (same shape as the Claude stream's):
/// `[{id, label, scope:"session", kind}]` — at most one entry for codex, id
/// `<pending_id>:0` — and empty when the request offers no session grant.
pub(super) fn always_options(method: &str, params: &Value, pending_id: &str) -> Value {
    match session_grant(method, params) {
        Some((kind, label)) => json!([{
            "id": format!("{pending_id}:0"), "label": label, "scope": "session", "kind": kind
        }]),
        None => json!([]),
    }
}

/// The card id clients echo back (`requestId` on `/approve` and `/answer`):
/// the JSON-RPC request id as a string.
pub(super) fn pending_id(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

/// Whether an answer naming `named` (a `pending_id`) may answer `head`.
pub(super) fn names_head(named: Option<&str>, head: &ParkedRequest) -> bool {
    named.is_none_or(|n| n == pending_id(&head.id))
}

/// An `mcpServer/elicitation/request`'s request fields. The app-server
/// FLATTENS `McpServerElicitationRequest` into the params (`mode`, `message`,
/// `requestedSchema`, `url`, `_meta` sit beside `threadId`/`serverName` —
/// codex 0.159 `v2/mcp.rs`, `#[serde(flatten)]`, and its own serialization
/// test); a nested `request` object is accepted too, for safety.
pub(super) fn elicitation_body(params: &Value) -> &Value {
    match params.get("request") {
        Some(body @ Value::Object(_)) => body,
        _ => params,
    }
}

/// Answer the FIFO head with the user's approval decision, then surface the
/// next parked request (parallel tool calls can park several) or release the
/// card. Answering the head (the request `surface_parked` displayed) is what
/// guarantees the user approves the card they actually saw; a decision while
/// a question is the head is dropped.
///
/// A decision naming another card (`request_id`), or an always option the
/// head does not offer, is dropped too — never applied to the wrong request.
///
/// Returns the message to steer into the turn, if any: codex's `decline`
/// carries no reason, so a deny with a note is followed by the note as an
/// ordinary user message — `Denied <tool>: <note>` — for the model to read.
pub(super) fn resolve_approval(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    decision: &ManagedDecision,
    turn_running: bool,
) -> Option<String> {
    let Some(
        head @ ParkedRequest {
            kind: ParkedKind::Approval { raw, .. },
            ..
        },
    ) = requests.queue.front()
    else {
        tracing::debug!(session = %session_id, "codex: decision with no parked approval at the head — dropped");
        return None;
    };
    if !names_head(decision.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "codex: decision for a card that is not the head — dropped");
        return None;
    }
    let session = match &decision.always_option {
        None => false,
        Some(option) => {
            let offered = raw["always_options"].as_array().is_some_and(|o| {
                o.iter()
                    .any(|o| o.get("id").and_then(Value::as_str) == Some(option.as_str()))
            });
            if !offered {
                tracing::debug!(session = %session_id, "codex: always option the head does not offer — dropped");
                return None;
            }
            true
        }
    };
    let Some(ParkedRequest {
        id,
        kind:
            ParkedKind::Approval {
                method,
                raw,
                tool,
                summary,
            },
        ..
    }) = requests.queue.pop_front()
    else {
        return None;
    };
    let result = approval_result(&method, &raw, decision.approve, session);
    let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    surface_next(store, session_id, requests, cur_mode, turn_running);
    let note = decision
        .note
        .clone()
        .filter(|_| !decision.approve)
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())?;
    let what = tool
        .or(summary)
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "that request".into());
    Some(format!("Denied {what}: {note}"))
}

/// Answer the parked `item/tool/requestUserInput` (or form/url elicitation)
/// at the FIFO head with the user's choices, then surface the next request.
/// An answer while an approval is the head is dropped (the user cannot have
/// been answering it). Returns a notice to show when an elicitation answer
/// did not fit its schema and was declined instead.
pub(super) fn resolve_question(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    answer: &ManagedAnswer,
    turn_running: bool,
) -> Option<String> {
    let Some(
        head @ ParkedRequest {
            kind: ParkedKind::Question { .. } | ParkedKind::Form { .. },
            ..
        },
    ) = requests.queue.front()
    else {
        tracing::debug!(session = %session_id, "codex: answer with no parked question at the head — dropped");
        return None;
    };
    if !names_head(answer.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "codex: answer for a card that is not the head — dropped");
        return None;
    }
    let ParkedRequest { id, kind, .. } = requests.queue.pop_front()?;
    // The answers themselves are never logged: a question may be `isSecret`.
    let (result, invalid) = match kind {
        ParkedKind::Question { wire, .. } => (user_input_response(&wire, answer), None),
        ParkedKind::Form { form, .. } => {
            let reply = elicitation::reply(&form, answer);
            // Codex's `McpServerElicitationRequestResponse` spells every
            // field out: `content: null` when there is none (Claude reads a
            // null as malformed, so the shared body omits it).
            let mut result = reply.result();
            if result.get("content").is_none() {
                result["content"] = Value::Null;
            }
            result["_meta"] = Value::Null;
            let invalid = match reply {
                ElicitationReply::Invalid(why) => Some(why),
                _ => None,
            };
            (result, invalid)
        }
        ParkedKind::Approval { .. } => return None,
    };
    let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    surface_next(store, session_id, requests, cur_mode, turn_running);
    invalid.map(|why| crate::providers::elicitation::invalid_answer_notice(&why))
}

/// Answer every non-blocking question whose wait is over with no answers
/// (`{answers: {}}`), clearing its card — codex's TUI auto-resolves them the
/// same way, so the model is never left waiting on a question the user did
/// not have to answer.
pub(super) fn expire_parked(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    now: std::time::Instant,
    turn_running: bool,
) {
    let expired = |r: &ParkedRequest| r.deadline.is_some_and(|d| d <= now);
    if !requests.queue.iter().any(expired) {
        return;
    }
    let head_expired = requests.queue.front().is_some_and(expired);
    requests.queue.retain(|r| {
        if !expired(r) {
            return true;
        }
        tracing::debug!(session = %session_id, request = %r.id, "codex: non-blocking question timed out — answered empty");
        let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": r.id, "result": { "answers": {} } }));
        false
    });
    if head_expired {
        surface_next(store, session_id, requests, cur_mode, turn_running);
    }
}

/// Drop parked requests the server has voided, re-surfacing the head when it
/// was among them. `serverRequest/resolved` names one request (answered —
/// possibly in the hybrid TUI — or cleared by a turn start/complete/interrupt).
pub(super) fn drop_parked(
    store: &SessionStore,
    session_id: &str,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    turn_running: bool,
    void: impl Fn(&ParkedRequest) -> bool,
) {
    let head_voided = requests.queue.front().is_some_and(&void);
    let before = requests.queue.len();
    requests.queue.retain(|r| !void(r));
    if requests.queue.len() != before {
        tracing::debug!(session = %session_id, dropped = before - requests.queue.len(), "codex: server cleared parked requests");
    }
    if head_voided {
        surface_next(store, session_id, requests, cur_mode, turn_running);
    }
}

/// Codex's free-text encoding, matching its own TUI picker: a typed answer
/// rides as a `user_note: …` entry, behind "None of the above" when the
/// question offers that choice (`isOther`).
pub(super) const USER_NOTE_PREFIX: &str = "user_note: ";
pub(super) const OTHER_OPTION_LABEL: &str = "None of the above";

/// Build the `item/tool/requestUserInput` response —
/// `{answers: {<questionId>: {answers: [..]}}}` — from the `/answer` payload,
/// which carries one entry per question in display order (or a lone
/// `option`/`text` for the first). An option number or an exact option label
/// becomes that label; anything else is free text, encoded the way Codex's
/// own picker encodes it. An unanswered question gets an empty list.
pub(super) fn user_input_response(questions: &[Value], answer: &ManagedAnswer) -> Value {
    let mut answers = serde_json::Map::new();
    for (i, q) in questions.iter().enumerate() {
        let Some(qid) = q.get("id").and_then(Value::as_str) else {
            continue;
        };
        let raw = match &answer.answers {
            Some(list) => list.get(i).cloned(),
            None if i == 0 => answer
                .option
                .map(|o| o.to_string())
                .or_else(|| answer.text.clone()),
            None => None,
        };
        // A `"text"` kind is literal: "3" typed by the user is not option 3.
        let literal = answer
            .answer_kinds
            .as_ref()
            .and_then(|k| k.get(i))
            .is_some_and(|k| k == "text");
        let labels: Vec<&str> = q
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|o| o.get("label").and_then(Value::as_str))
            .collect();
        let chosen = raw.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        let list: Vec<String> = match chosen {
            None => Vec::new(),
            Some(r) => {
                let by_number = (!literal)
                    .then(|| r.parse::<usize>().ok())
                    .flatten()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| labels.get(n).copied());
                match by_number.or_else(|| labels.iter().copied().find(|l| *l == r)) {
                    Some(label) => vec![label.to_string()],
                    None => {
                        let is_other = q.get("isOther").and_then(Value::as_bool) == Some(true);
                        let mut list = Vec::new();
                        if is_other && !labels.is_empty() {
                            list.push(OTHER_OPTION_LABEL.to_string());
                        }
                        list.push(format!("{USER_NOTE_PREFIX}{r}"));
                        list
                    }
                }
            }
        };
        answers.insert(qid.to_string(), json!({ "answers": list }));
    }
    json!({ "answers": answers })
}

/// Codex's `ToolRequestUserInputQuestion`s as the card Claude's AskUserQuestion
/// parks. Codex questions are single-choice; `header` is its short label.
pub(super) fn user_input_card(questions: &[Value]) -> Vec<PendingQuestion> {
    questions
        .iter()
        .map(|q| {
            let text = |k: &str| q.get(k).and_then(Value::as_str).map(str::trim);
            let header = text("header").filter(|h| !h.is_empty()).map(str::to_owned);
            PendingQuestion {
                question: text("question")
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
                    .or_else(|| header.clone())
                    .unwrap_or_default(),
                header,
                multi_select: false,
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|o| {
                        Some(PendingOption {
                            label: o.get("label").and_then(Value::as_str)?.to_string(),
                            description: o
                                .get("description")
                                .and_then(Value::as_str)
                                .filter(|d| !d.is_empty())
                                .map(str::to_owned),
                        })
                    })
                    .collect(),
                secret: q.get("isSecret").and_then(Value::as_bool) == Some(true),
                elicitation: None,
            }
        })
        .collect()
}

/// JSON-RPC "method not found", the answer to every server request this
/// client does not implement — so the agent is told at once instead of
/// blocking on a reply that never comes.
pub(super) const METHOD_NOT_FOUND: i64 = -32601;

/// `_meta.codex_approval_kind` on an elicitation that is really codex asking
/// to run an MCP tool (`core/src/mcp_tool_call.rs`). With codex 0.159's
/// default-on `tool_call_mcp_elicitation` feature, EVERY approval of an MCP
/// tool without `readOnlyHint` — our own workspacer facade and AskUserQuestion
/// tools included — arrives this way, not as a `requestApproval`.
pub(super) const MCP_TOOL_CALL_APPROVAL_KIND: &str = "mcp_tool_call";

/// The approval card for an MCP tool-call elicitation: the server (and the
/// tool's title when codex supplied one) as the tool, codex's own rendered
/// question as the summary.
pub(super) fn mcp_tool_approval_card(params: &Value) -> (Option<String>, Option<String>, Value) {
    let server = params
        .get("serverName")
        .and_then(Value::as_str)
        .unwrap_or("mcp");
    let body = elicitation_body(params);
    let title = body
        .pointer("/_meta/tool_title")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty());
    let tool = match title {
        Some(title) => format!("{server}: {title}"),
        None => format!("mcp {server}"),
    };
    let summary = body
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    (Some(tool), summary, params.clone())
}

/// Answer — or deliberately leave — a server→client request (it carries an
/// `id`).
///
/// HEADLESS answers every one: approvals and questions once the user decides,
/// the rest immediately, so no request can leave the turn hanging.
///
/// HYBRID shares the thread with codex's own TUI, and codex sends a thread's
/// requests to EVERY subscribed connection, taking the first reply
/// (`outgoing_message.rs send_request_to_connections`). There an immediate
/// refusal from us would pre-empt a TUI that can actually handle the request,
/// so anything we cannot show is left for the TUI. Parking is never a reply,
/// so approvals and questions still park on both surfaces; whichever answers
/// first wins, and `serverRequest/resolved` clears the other's card.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_server_request(
    value: &Value,
    method: &str,
    params: &Value,
    approval_card: Option<(Option<String>, Option<String>, Value)>,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    headless: bool,
) {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    let text = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_owned);
    let (thread_id, turn_id) = (text("threadId"), text("turnId"));
    let mcp_tool_approval = method == "mcpServer/elicitation/request"
        && elicitation_body(params)
            .pointer("/_meta/codex_approval_kind")
            .and_then(Value::as_str)
            == Some(MCP_TOOL_CALL_APPROVAL_KIND);
    match method {
        // YOLO accepts inline; otherwise park the request id + card and
        // surface the FIFO head, so the user's /approve decision answers the
        // request that's actually on screen (see `resolve_approval`, called
        // from the decision branch in run_session).
        m if m.ends_with("/requestApproval") || mcp_tool_approval => {
            if policy.bypassing() {
                let result = approval_result(method, params, true, false);
                let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                return;
            }
            let (tool, summary, mut raw) = if mcp_tool_approval {
                mcp_tool_approval_card(params)
            } else {
                approval_card.unwrap_or((None, None, params.clone()))
            };
            if let Some(obj) = raw.as_object_mut() {
                obj.insert(
                    "always_options".into(),
                    always_options(method, params, &pending_id(&id)),
                );
            }
            park_request(
                store,
                session_id,
                requests,
                cur_mode,
                ParkedRequest {
                    id,
                    thread_id,
                    turn_id,
                    deadline: None,
                    kind: ParkedKind::Approval {
                        method: method.to_string(),
                        tool,
                        summary,
                        raw,
                    },
                },
            );
        }
        // A question for the human — parked even under YOLO, like Claude's
        // AskUserQuestion: auto-answering it would be nonsense. A non-blocking
        // one is answered empty if the user lets it lapse.
        "item/tool/requestUserInput" => {
            let wire = params
                .get("questions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if wire.is_empty() {
                if headless {
                    let _ = out_tx
                        .send(json!({ "jsonrpc": "2.0", "id": id, "result": { "answers": {} } }));
                }
                return;
            }
            // codex reads a missing `isBlocking` as blocking.
            let blocking = params.get("isBlocking").and_then(Value::as_bool) != Some(false);
            park_request(
                store,
                session_id,
                requests,
                cur_mode,
                ParkedRequest {
                    id,
                    thread_id,
                    turn_id,
                    deadline: (!blocking)
                        .then(|| std::time::Instant::now() + NON_BLOCKING_QUESTION_TIMEOUT),
                    kind: ParkedKind::Question {
                        card: user_input_card(&wire),
                        wire,
                        raw: params.clone(),
                    },
                },
            );
        }
        // Any other elicitation: a form (flat primitive schema) or url request
        // parks on the question card — under YOLO too, since it asks for the
        // user's data, not permission. Anything the card cannot express:
        // headless declines at once (the MCP call fails cleanly instead of
        // hanging the turn); hybrid leaves it to the TUI. Either way the
        // conversation says so.
        "mcpServer/elicitation/request" => {
            let server = params
                .get("serverName")
                .and_then(Value::as_str)
                .unwrap_or("an MCP server");
            let body = elicitation_body(params);
            let message = body.get("message").and_then(Value::as_str).unwrap_or("");
            let card = match body.get("mode").and_then(Value::as_str) {
                Some("url") => elicitation::url_card(
                    server,
                    message,
                    body.get("url").and_then(Value::as_str).unwrap_or(""),
                ),
                None | Some("form") => elicitation::form_card(
                    server,
                    message,
                    body.get("requestedSchema").unwrap_or(&Value::Null),
                    None,
                ),
                Some(other) => Err(FormError::Unsupported(format!("mode `{other}`"))),
            };
            if let Ok((form, card)) = card {
                park_request(
                    store,
                    session_id,
                    requests,
                    cur_mode,
                    ParkedRequest {
                        id,
                        thread_id,
                        turn_id,
                        deadline: None,
                        kind: ParkedKind::Form {
                            form,
                            card,
                            raw: params.clone(),
                        },
                    },
                );
                return;
            }
            let asked = body
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(|m| format!(" It asked: “{m}”"))
                .unwrap_or_default();
            let notice = if headless {
                tracing::warn!(session = %session_id, server = %server, "codex: MCP elicitation declined — no UI for it yet");
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": { "action": "decline", "content": null, "_meta": null }
                }));
                format!("⚠️ The MCP server `{server}` asked for input, which Workspacer cannot show yet, so the request was declined.{asked}")
            } else {
                tracing::info!(session = %session_id, server = %server, "codex: MCP elicitation left for the TUI");
                format!("⚠️ The MCP server `{server}` asked for input, which Workspacer cannot show yet — answer it in the Terminal view.{asked}")
            };
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(notice)],
                cur_mode,
                acc,
            );
        }
        _ => {
            let first = requests.unsupported_logged.insert(method.to_string());
            if !headless {
                if first {
                    tracing::info!(session = %session_id, method = %method, "codex: unsupported server request left for the TUI");
                }
                return;
            }
            if first {
                tracing::warn!(session = %session_id, method = %method, "codex: unsupported server request — answered with method-not-found");
            }
            let _ = out_tx.send(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": METHOD_NOT_FOUND, "message": format!("workspacer does not support {method}") }
            }));
        }
    }
}
