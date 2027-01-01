//! The session service's bus methods: one typed handler per method, each with
//! its parameters as a `Deserialize` struct.
//!
//! Every call runs `params::validate` on the raw parameters first (its
//! messages are the bus contract), then parses them leniently (see
//! `runtime::params`): a missing or wrongly typed optional field reads as
//! absent, exactly as the old `params["x"].as_str()` indexing did.
use super::{Sessions, params, segment, send, sent, snapshots};
use crate::Registrar;
use crate::runtime::params::{lenient, parse};
use crate::services::sessions::whole_chat;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
use workspacer_kernel::{SessionId, methods};

/// Register one session-service method.
#[track_caller]
fn route<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Sessions>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Sessions>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.handler(method, move |_, mut raw: Value| {
        let call = params::validate(method, &mut raw)
            .and_then(|()| parse::<P>(raw))
            .map(|params| handler(service.clone(), params));
        async move { call?.await }
    });
}

pub(super) fn install(registrar: &mut Registrar, service: &Arc<Sessions>) {
    let closes = service.clone();
    registrar.handler(
        methods::SESSIONS_CLOSE,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_CLOSE, &mut raw)
                .and_then(|()| parse::<Target>(raw))
                .map(|params| closes.clone().close(caller, params));
            async move { call?.await }
        },
    );
    route(
        registrar,
        methods::SESSIONS_ORPHANS,
        service,
        Sessions::orphans,
    );
    route(
        registrar,
        methods::SESSIONS_REPARENT,
        service,
        Sessions::reparent_to,
    );
    route(
        registrar,
        methods::SESSIONS_SNAPSHOTS,
        service,
        Sessions::list,
    );
    route(
        registrar,
        methods::SESSIONS_SNAPSHOT,
        service,
        Sessions::snapshot,
    );
    route(
        registrar,
        methods::SESSIONS_TRANSCRIPT,
        service,
        Sessions::transcript,
    );
    route(
        registrar,
        methods::SESSIONS_CONVERSATION,
        service,
        Sessions::conversation,
    );
    route(
        registrar,
        methods::SESSIONS_SUBAGENT_CONVERSATION,
        service,
        Sessions::subagent_conversation,
    );
    route(
        registrar,
        methods::SESSIONS_TASK_OUTPUT,
        service,
        Sessions::task_output,
    );
    route(
        registrar,
        methods::SESSIONS_TASK_STOP,
        service,
        Sessions::task_stop,
    );
    // A Peer hub's send is never the user's own words here, whatever its
    // params say: the caller's identity says where it came from.
    let sends = service.clone();
    registrar.handler(
        methods::SESSIONS_SEND_MESSAGE,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_SEND_MESSAGE, &mut raw)
                .and_then(|()| parse::<SendMessage>(raw))
                .map(|params| sends.clone().send(params, caller.federated));
            async move { call?.await }
        },
    );
    let reacts = service.clone();
    registrar.handler(
        methods::SESSIONS_REACT,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_REACT, &mut raw)
                .and_then(|()| parse::<React>(raw))
                .map(|params| {
                    let user = !caller.federated && !caller.hub_service;
                    reacts.clone().react(params, user)
                });
            async move { call?.await }
        },
    );
    let approves = service.clone();
    registrar.handler(
        methods::SESSIONS_APPROVE,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_APPROVE, &mut raw)
                .and_then(|()| parse::<Approve>(raw))
                .map(|params| approves.clone().approve(caller, params));
            async move { call?.await }
        },
    );
    let answers = service.clone();
    registrar.handler(
        methods::SESSIONS_ANSWER,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_ANSWER, &mut raw)
                .map(|()| answers.clone().answer(caller, raw));
            async move { call?.await }
        },
    );
    let signals = service.clone();
    registrar.handler(
        methods::SESSIONS_SIGNAL,
        move |caller: crate::runtime::Caller, mut raw: Value| {
            let call = params::validate(methods::SESSIONS_SIGNAL, &mut raw)
                .and_then(|()| parse::<Signal>(raw))
                .map(|params| signals.clone().signal(caller, params));
            async move { call?.await }
        },
    );
    route(registrar, methods::SESSIONS_GATE, service, Sessions::gate);
    route(
        registrar,
        methods::SESSIONS_COMPACT,
        service,
        Sessions::compact,
    );
    route(
        registrar,
        methods::SESSIONS_REWIND_FILES,
        service,
        Sessions::rewind_files,
    );
    route(
        registrar,
        methods::SESSIONS_REVERT,
        service,
        Sessions::revert,
    );
    // Turn checkpoints (the engine's `session::checkpoints`).
    route(
        registrar,
        methods::SESSIONS_CHECKPOINTS,
        service,
        Sessions::checkpoints,
    );
    route(
        registrar,
        methods::SESSIONS_TURN_DIFF,
        service,
        Sessions::turn_diff,
    );
    route(
        registrar,
        methods::SESSIONS_RESTORE_CHECKPOINT,
        service,
        Sessions::restore_checkpoint,
    );
    route(
        registrar,
        methods::SESSIONS_MCP_STATUS,
        service,
        Sessions::mcp_status,
    );
    route(
        registrar,
        methods::SESSIONS_MCP_RECONNECT,
        service,
        Sessions::mcp_reconnect,
    );
    route(
        registrar,
        methods::SESSIONS_SET_FAST_MODE,
        service,
        Sessions::set_fast_mode,
    );
    // Codex extras (`codex`).
    route(
        registrar,
        methods::SESSIONS_REVIEW,
        service,
        Sessions::review,
    );
    route(
        registrar,
        methods::SESSIONS_SET_GOAL,
        service,
        Sessions::set_goal,
    );
    route(
        registrar,
        methods::SESSIONS_CLEAR_GOAL,
        service,
        Sessions::clear_goal,
    );
    route(
        registrar,
        methods::SESSIONS_WINDOWS_SANDBOX_SETUP,
        service,
        Sessions::windows_sandbox_setup,
    );
    route(
        registrar,
        methods::SESSIONS_RENAME,
        service,
        Sessions::rename,
    );
    // Pull request links (`pull_requests`).
    route(
        registrar,
        methods::SESSIONS_LINK_PULL_REQUEST,
        service,
        Sessions::link_pull_request,
    );
    route(
        registrar,
        methods::SESSIONS_UNLINK_PULL_REQUEST,
        service,
        Sessions::unlink_pull_request,
    );
    route(
        registrar,
        methods::SESSIONS_PULL_REQUEST,
        service,
        Sessions::pull_request_link,
    );
    // Attached tickets, pull requests and links (`references`).
    route(
        registrar,
        methods::SESSIONS_REFERENCES,
        service,
        Sessions::references,
    );
    let attach = service.clone();
    registrar.typed(
        methods::SESSIONS_ATTACH_REFERENCE,
        move |caller: crate::Caller, params| {
            attach.clone().attach_reference(
                params,
                crate::services::workspace::tickets::write::in_person(&caller),
            )
        },
    );
    let notify = service.clone();
    registrar.typed(
        methods::SESSIONS_SET_REFERENCE_NOTIFY,
        move |caller: crate::Caller, params| notify.clone().set_reference_notify(caller, params),
    );
    route(
        registrar,
        methods::SESSIONS_DETACH_REFERENCE,
        service,
        Sessions::detach_reference,
    );
    // The message queue (`queue`).
    route(
        registrar,
        methods::SESSIONS_QUEUE_ADD,
        service,
        Sessions::queue_add,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_UPDATE,
        service,
        Sessions::queue_update,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_REMOVE,
        service,
        Sessions::queue_remove,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_MOVE,
        service,
        Sessions::queue_move,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_SEND_NOW,
        service,
        Sessions::queue_send_now,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_CLEAR,
        service,
        Sessions::queue_clear,
    );
    route(
        registrar,
        methods::SESSIONS_QUEUE_RESUME,
        service,
        Sessions::queue_resume,
    );
    route(
        registrar,
        methods::SESSIONS_CONTINUE_AT_RESET,
        service,
        Sessions::continue_at_reset,
    );
    route(
        registrar,
        methods::SESSIONS_APPROVE_SAME,
        service,
        Sessions::approve_same,
    );
    route(
        registrar,
        methods::SESSIONS_END_AND_RESUME,
        service,
        Sessions::end_and_resume,
    );
}

/// The session id a method names, as one safe URL path segment.
pub(super) fn session(id: &Option<SessionId>) -> Result<&str> {
    segment(id.as_ref().map_or("", SessionId::as_str))
}

/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
pub(super) struct NoParams {}

/// `sessions.snapshots` options (see `fleet_list`): with neither, the reply
/// is the plain row array.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ListParams {
    /// `"fleet"`: leave out per-session detail a fleet client never reads.
    #[serde(deserialize_with = "lenient")]
    view: Option<String>,
    /// sessionId -> the row hash the caller holds: rows still current are
    /// named in `same` instead of being sent again.
    #[serde(deserialize_with = "lenient")]
    known: Option<std::collections::BTreeMap<String, String>>,
}

/// `{ sessionId }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Target {
    #[serde(deserialize_with = "lenient")]
    pub(super) session_id: Option<SessionId>,
}

/// `sessions.reparent { fromSessionId, toSessionId }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Reparent {
    #[serde(deserialize_with = "lenient")]
    pub(super) from_session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    pub(super) to_session_id: Option<SessionId>,
}

/// `sessions.transcript { sessionId, cwd?, view?, known? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Transcript {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    cwd: Option<String>,
    /// `"chat"`: only what a chat page draws (see [`chat_view`]), with a
    /// `hash` of it.
    #[serde(deserialize_with = "lenient")]
    view: Option<String>,
    /// The `hash` of the chat view the caller holds: a transcript that still
    /// has it answers `{same: true, hash}` instead of itself.
    #[serde(deserialize_with = "lenient")]
    known: Option<String>,
}

/// A chat as the messages of a Claude file, one for each of its items.
fn chat_as_transcript(mut chat: Value) -> Value {
    let Value::Array(items) = chat["items"].take() else {
        return json!({ "messages": [] });
    };
    let messages: Vec<Value> = items
        .into_iter()
        .filter_map(|mut item| {
            let kind = item["kind"].as_str()?.to_owned();
            let timestamp = item["timestamp"].take();
            let mut take = |key: &str| item[key].take();
            let (role, block) = match kind.as_str() {
                "user_message" => ("user", json!({"type": "text", "text": take("text")})),
                "assistant_text" => ("assistant", json!({"type": "text", "text": take("text")})),
                "reasoning" => (
                    "assistant",
                    json!({"type": "thinking", "thinking": take("text")}),
                ),
                "tool_use" => (
                    "assistant",
                    json!({"type": "tool_use", "id": take("id"), "name": take("name"),
                        "input": take("input")}),
                ),
                "tool_result" => (
                    "user",
                    json!({"type": "tool_result", "tool_use_id": take("tool_use_id"),
                        "content": take("content"), "is_error": take("is_error")}),
                ),
                _ => return None,
            };
            let mut message = json!({"role": role, "content": [block]});
            if !timestamp.is_null() {
                message["raw"] = json!({ "timestamp": timestamp });
            }
            Some(message)
        })
        .collect();
    json!({ "messages": messages })
}

/// How much of a tool call's input the chat view keeps, per string.
const CHAT_INPUT_CHARS: usize = 200;

/// A transcript as `/remote` draws it: who said what, and which tools ran.
/// Left out are the raw transcript rows (a second copy of everything), tool
/// results, thinking and images; a tool's input keeps the head of its strings.
fn chat_view(transcript: Value, known: Option<&str>) -> Value {
    let Value::Object(mut transcript) = transcript else {
        return transcript;
    };
    if let Some(Value::Array(messages)) = transcript.get_mut("messages") {
        for message in messages.iter_mut().filter_map(Value::as_object_mut) {
            message.remove("raw");
            let Some(Value::Array(blocks)) = message.get_mut("content") else {
                continue;
            };
            blocks.retain(|block| block["type"] == "text" || block["type"] == "tool_use");
            for block in blocks {
                let Some(Value::Object(input)) = block.get_mut("input") else {
                    continue;
                };
                input.retain(|_, value| value.is_string());
                for value in input.values_mut() {
                    if let Some(text) = value.as_str()
                        && let Some((end, _)) = text.char_indices().nth(CHAT_INPUT_CHARS)
                    {
                        *value = text[..end].into();
                    }
                }
            }
        }
        messages.retain(|message| message["content"].as_array().is_none_or(|b| !b.is_empty()));
    }
    let hash = super::fleet_list::row_hash(&Value::Object(transcript.clone()));
    if known == Some(hash.as_str()) {
        return json!({ "same": true, "hash": hash });
    }
    transcript.insert("hash".into(), hash.into());
    Value::Object(transcript)
}

/// `sessions.conversation { sessionId, sinceSeq?, limit?, beforeSeq?, resultChars?, inputChars?, clip?, messageUuid?, reactions? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Conversation {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    since_seq: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    limit: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    before_seq: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    result_chars: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    input_chars: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    clip: Option<String>,
    #[serde(deserialize_with = "lenient")]
    message_uuid: Option<String>,
    #[serde(deserialize_with = "lenient")]
    reactions: Option<String>,
}

impl Conversation {
    /// claudemon `/conversation` query for `sinceSeq` / `limit`. `limit` asks
    /// for the newest N items; the reply's `window_first_seq` says whether
    /// older retained items remain. `beforeSeq` pages back: the `limit` items
    /// older than that sequence. `resultChars` clips each tool result and
    /// command output in the reply, for a client that would only discard the
    /// rest; `inputChars` likewise clips the strings in each tool call's
    /// input (an engine that predates it sends them whole). `clip` (`"end"`
    /// or `"start"`) picks which end of a clipped result is kept and makes
    /// the reply list what was cut (`clipped`); any other value is ignored.
    /// `messageUuid` (a UUID) asks whether the provider's own transcript
    /// holds that message: the reply's `message_recorded`, absent when that
    /// cannot be said. `reactions` is the version of the reactions the caller
    /// holds: the reply carries them (`reactions: {version, items}`) only
    /// when they are others.
    fn query(&self) -> String {
        query([
            self.since_seq.map(|since| format!("since={since}")),
            self.limit
                .filter(|limit| *limit > 0)
                .map(|limit| format!("limit={limit}")),
            self.before_seq.map(|before| format!("before={before}")),
            self.result_chars
                .filter(|chars| *chars > 0)
                .map(|chars| format!("result_chars={chars}")),
            self.input_chars
                .filter(|chars| *chars > 0)
                .map(|chars| format!("input_chars={chars}")),
            self.clip
                .as_deref()
                .filter(|clip| matches!(*clip, "end" | "start"))
                .map(|clip| format!("clip={clip}")),
            self.message_uuid
                .as_deref()
                .and_then(|uuid| uuid::Uuid::parse_str(uuid).ok())
                .map(|uuid| format!("message={}", uuid.hyphenated())),
            // A version is hex digits; anything else names none.
            self.reactions
                .as_deref()
                .filter(|held| held.bytes().all(|b| b.is_ascii_hexdigit()) && !held.is_empty())
                .map(|held| format!("reactions={held}")),
        ])
    }
}

/// `sessions.subagentConversation { sessionId, agentId, sinceSeq?, resultChars?, known? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SubagentConversation {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    agent_id: Option<String>,
    /// Only the items after this sequence, for a caller that holds the rest.
    /// The reply echoes it as `since`; one without that (an engine that
    /// predates it, or a transcript it cannot continue) is whole.
    #[serde(deserialize_with = "lenient")]
    since_seq: Option<u64>,
    /// Clip each tool result and command output to this many characters.
    #[serde(deserialize_with = "lenient")]
    result_chars: Option<u64>,
    /// The `hash` of the reply the caller holds (`""` for none yet): a
    /// transcript that still reads the same is answered `{same: true, hash}`.
    /// Absent: a plain reply, without a hash.
    #[serde(deserialize_with = "lenient")]
    known: Option<String>,
}

/// A sub-agent's conversation for a caller on a slow link, which reads it
/// every second or two while the agent works.
fn child_view(mut reply: Value, chars: Option<u64>, known: Option<&str>) -> Value {
    if let Some(chars) = chars.filter(|n| *n > 0)
        && let Some(items) = reply.get_mut("items").and_then(Value::as_array_mut)
    {
        for item in items {
            for key in ["content", "output"] {
                if let Some(Value::String(text)) = item.get_mut(key)
                    && let Some((at, _)) = text.char_indices().nth(chars as usize)
                {
                    text.truncate(at);
                }
            }
        }
    }
    if let Some(known) = known {
        let hash = super::fleet_list::row_hash(&reply);
        if hash == known {
            return json!({"same":true,"hash":hash});
        }
        if let Some(object) = reply.as_object_mut() {
            object.insert("hash".into(), hash.into());
        }
    }
    reply
}

/// `sessions.taskOutput { sessionId, taskId, offset?, maxBytes?, source? }`
/// and `sessions.taskStop { sessionId, taskId }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Task {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    task_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    source: Option<String>,
    #[serde(deserialize_with = "lenient")]
    offset: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    max_bytes: Option<u64>,
}

impl Task {
    /// A background-task id as claudemon mints them (short alphanumerics). It
    /// becomes one URL path segment, so anything else is refused here.
    fn segment(&self) -> Result<&str> {
        let id = self.task_id.as_deref().unwrap_or("");
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            bail!("invalid task identifier");
        }
        Ok(id)
    }

    /// claudemon task-output query for `offset` (resume a follow) / `maxBytes`
    /// / `source` (`redirect`: the file the command redirects into).
    fn output_query(&self) -> String {
        query([
            self.source
                .as_deref()
                .filter(|s| *s == "redirect")
                .map(|s| format!("source={s}")),
            self.offset.map(|o| format!("offset={o}")),
            self.max_bytes
                .filter(|m| *m > 0)
                .map(|m| format!("max={m}")),
        ])
    }
}

fn query<const N: usize>(parts: [Option<String>; N]) -> String {
    let query: Vec<String> = parts.into_iter().flatten().collect();
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    }
}

/// What a `sessions.sendMessage` may spend besides a Lookout route that
/// starts (or waits for) a fresh conversation: the base budget every send
/// had before a send could start one.
const DELIVERY_BUDGET: std::time::Duration = crate::protocol::CALL_BUDGET;

/// How long a Lookout route may take (it starts, or waits for, a fresh
/// conversation): the method's broker budget less [`DELIVERY_BUDGET`], so
/// a route that used all of it still leaves the delivery its whole budget
/// before the broker gives up on the call.
fn route_budget() -> std::time::Duration {
    crate::protocol::provider_timeout(methods::SESSIONS_SEND_MESSAGE, crate::protocol::CALL_BUDGET)
        .saturating_sub(DELIVERY_BUDGET)
}

/// The longest a delivery keeps the Lookout's conversation held (see
/// [`deliver_holding`]): past everything a delivery may do to learn its
/// outcome, a resume behind another's included, each step of which has its
/// own timeout ([`send::send_budget`]), and as much again as any call gets
/// for the digest before it and the record after it. Only a wedged delivery
/// reaches this, and then a reset may go ahead rather than wait on it for
/// good.
fn delivery_hold_cap() -> std::time::Duration {
    send::send_budget() + DELIVERY_BUDGET
}

/// `work`, cut at `deadline` with the broker's own timeout error. Only for
/// work that has no effect to lose when cut (checking a send's images).
async fn within<T>(
    deadline: tokio::time::Instant,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout_at(deadline, work)
        .await
        .unwrap_or_else(|_| Err(anyhow!(crate::protocol::CALL_TIMED_OUT)))
}

/// Runs a send's delivery as a task of its own that is never cancelled,
/// and waits for it only until `deadline`.
///
/// The delivery (the Lookout's digest, the engine send, an idle-stopped
/// target's resume, the Lookout's bookkeeping once it went through) has
/// effects that must not stop halfway: cut mid-flight, a resume that
/// launched would go unrecorded and a delivered Lookout message would be
/// shown its digest again. So the caller's budget only stops the caller
/// waiting: past `deadline` it is told the broker's own timeout error
/// (the outcome is unknown) while the delivery carries on.
///
/// The task owns `hold` (the Lookout route's hold on its conversation):
/// a send holds the conversation until its delivery is done, so a reset
/// never ends the conversation a message is still going into, whether or
/// not the caller still waits. A wedged delivery lets go of it after
/// `hold_cap` (and still runs on).
async fn deliver_holding<T: Send + 'static>(
    deadline: tokio::time::Instant,
    hold: Option<Box<dyn std::any::Any + Send + Sync>>,
    hold_cap: std::time::Duration,
    work: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let task = tokio::spawn(async move {
        let mut hold = hold;
        let mut work = std::pin::pin!(work);
        match tokio::time::timeout(hold_cap, &mut work).await {
            Ok(done) => done,
            Err(_) => {
                if hold.take().is_some() {
                    eprintln!(
                        "lookout: a delivery to the assistant took over {}s; letting its conversation go",
                        hold_cap.as_secs()
                    );
                }
                work.await
            }
        }
        // `hold` is let go here, once the delivery is done.
    });
    match tokio::time::timeout_at(deadline, task).await {
        Ok(Ok(done)) => done,
        // It panicked (or the runtime is going away) somewhere in the
        // delivery: whether the message went out is not known.
        Ok(Err(error)) => Err(anyhow!(
            "sessions.sendMessage: the delivery failed ({error}); outcome is unknown, do not automatically retry"
        )),
        Err(_) => Err(anyhow!(crate::protocol::CALL_TIMED_OUT)),
    }
}

/// A send's answer, saying where it went when its route sent it to the
/// assistant's `fresh` conversation, so the client follows it there. An
/// error frame carries text only: when the outcome is unknown (the caller
/// stopped waiting, the message may still arrive), the text keeps the
/// hub's wording, which clients detect ("outcome is unknown"), and names
/// the fresh conversation to check. A definite failure sent nothing there.
fn where_it_went(result: Result<Value>, fresh: Option<&str>) -> Result<Value> {
    let Some(fresh) = fresh else {
        return result;
    };
    match result {
        Ok(mut sent) => {
            if sent.is_object() {
                sent["sessionId"] = json!(fresh);
                sent["redirected"] = json!(true);
            }
            Ok(sent)
        }
        Err(error) if error.to_string().contains("outcome is unknown") => Err(anyhow!(
            "{error}; it went to the assistant's fresh conversation {fresh}"
        )),
        Err(error) => Err(error),
    }
}

/// Whether a `sessions.sendMessage` is the user's own: no agent sender and
/// no caller session. `callerSessionId` survives admission only from the
/// hub's own connections and the facade's delegated one, which stamp it on
/// an agent's send and on the hub's deliveries.
/// The agent session the facade stamped as a send's caller, if it is one:
/// not blank, and not a hub delivery marker (a Peer's tell is labelled
/// already).
fn agent_caller(caller_session_id: Option<&str>) -> Option<&str> {
    caller_session_id
        .map(str::trim)
        .filter(|caller| !caller.is_empty() && !caller.contains('.') && segment(caller).is_ok())
}

/// The session that wrote a message: the one the facade stamped, before one
/// the sender names itself.
fn author<'a>(named: Option<&'a SessionId>, caller: Option<&'a str>) -> Option<&'a str> {
    agent_caller(caller).or(named.map(SessionId::as_str))
}

/// A send is the user's own words: no Peer hub sent it (`peer`, from the
/// caller's identity, never from params) and no session sent or is stamped
/// as sending it.
fn users_own(params: &SendMessage, peer: bool) -> bool {
    !peer
        && from_user(
            params.from_session_id.as_ref(),
            params.caller_session_id.as_deref(),
        )
}

fn from_user(from_session_id: Option<&SessionId>, caller_session_id: Option<&str>) -> bool {
    from_session_id.is_none() && caller_session_id.is_none_or(|caller| caller.trim().is_empty())
}

/// `sessions.sendMessage { sessionId, text, delivery?, images?, fromSessionId? }`.
/// `callerSessionId` is stamped by the MCP facade on an agent's send (and by
/// the hub on its own deliveries): it only says the user did not write it.
/// `resumePaused: true` is a client saying the user typed this: a session the
/// closing app paused resumes with it. Counts only on the user's own send.
/// `messageUuid` is the caller's own UUID for the message; the reply names
/// it back (`messageUuid`) when the session's driver stamps it, resumed by
/// the message or not, and says nothing when it does not. Sent again under
/// it, the message is not delivered twice (see `sent`).
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SendMessage {
    #[serde(deserialize_with = "lenient")]
    resume_paused: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    caller_session_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    text: Option<String>,
    #[serde(deserialize_with = "lenient")]
    message_uuid: Option<String>,
    #[serde(deserialize_with = "lenient")]
    delivery: Option<String>,
    images: Value,
    #[serde(deserialize_with = "lenient")]
    from_session_id: Option<SessionId>,
}

/// `sessions.approve { sessionId, decision, reason?, alwaysOption?, requestId? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Approve {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    decision: Option<String>,
    #[serde(deserialize_with = "lenient")]
    reason: Option<String>,
    #[serde(deserialize_with = "lenient")]
    always_option: Option<String>,
    #[serde(deserialize_with = "lenient")]
    request_id: Option<String>,
}

/// `sessions.react { sessionId, messageId, emoji }`: `emoji: null` takes the
/// reaction back. `callerSessionId` is stamped on an agent's call.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct React {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    message_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    emoji: Option<String>,
    #[serde(deserialize_with = "lenient")]
    caller_session_id: Option<String>,
}

/// `sessions.answer { sessionId, option? | text? | answers? , … }`. The rest of
/// the parameters are forwarded to a structural answer as they came.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Answer {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    option: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    text: Option<String>,
    #[serde(deserialize_with = "lenient")]
    answers: Option<Vec<Value>>,
    #[serde(deserialize_with = "lenient")]
    request_id: Option<String>,
}

/// `sessions.signal { sessionId, signal, requestId?, processes? }`.
/// `requestId`: the card (`pendingRequestId`) the signal declines; the engine
/// refuses it once that card is no longer the one shown. `processes`: with
/// SIGTERM or SIGKILL, also end the builds and servers the agent leaves
/// running.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Signal {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    signal: Option<String>,
    #[serde(deserialize_with = "lenient")]
    request_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    processes: Option<bool>,
}

/// `sessions.gate { sessionId, on? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Gate {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    on: Option<bool>,
}

/// `sessions.compact { sessionId, instructions? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Compact {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    instructions: Option<String>,
}

/// `sessions.rewindFiles { sessionId, userMessageId, preview? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RewindFiles {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// Forwarded as sent (validated as non-empty text).
    user_message_id: Value,
    #[serde(deserialize_with = "lenient")]
    preview: Option<bool>,
}

/// `sessions.revert { sessionId, userMessageId | beforeTurnId }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Revert {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    user_message_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    before_turn_id: Option<String>,
}

/// `sessions.turnDiff { sessionId, turn }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct TurnDiff {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    turn: Option<u64>,
}

/// `sessions.restoreCheckpoint { sessionId, turn | undo, preview?,
/// previewTree? }`: a preview returns `previewTree`; applying
/// (`preview: false`) names it back.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RestoreCheckpoint {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    turn: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    undo: Option<String>,
    #[serde(deserialize_with = "lenient")]
    preview: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    preview_tree: Option<String>,
}

/// `sessions.mcpReconnect { sessionId, server }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct McpReconnect {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    server: Option<String>,
}

/// `sessions.setFastMode { sessionId, enabled }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SetFastMode {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    enabled: Option<bool>,
}

fn non_empty(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|s| !s.is_empty())
}

fn root(id: &str) -> String {
    format!("/sessions/{id}")
}

impl Sessions {
    async fn orphans(self: Arc<Self>, _: NoParams) -> Result<Value> {
        let mut rows: Vec<_> = self
            .rows
            .read()
            .unwrap()
            .values()
            .cloned()
            .map(|r| self.enrich(r))
            .collect();
        rows.extend(self.dismissals.tombstones());
        Ok(crate::services::sessions::agent_ops::orphans(&rows))
    }

    async fn close(
        self: Arc<Self>,
        caller: crate::runtime::Caller,
        params: Target,
    ) -> Result<Value> {
        let by_user = !caller.hub_service && !self.is_agent(caller.token_id).await;
        self.close_agent(&params, by_user).await
    }

    async fn reparent_to(self: Arc<Self>, params: Reparent) -> Result<Value> {
        self.reparent(&params).await
    }

    pub(super) async fn list(self: Arc<Self>, params: ListParams) -> Result<Value> {
        // Until the sidebar is read once, the rows are not the whole list.
        if self.roster.open.is_some() {
            self.evicted.wait_filled().await;
        }
        self.evicted.set_answered();
        let rows = self.listed_rows();
        let fleet = params.view.as_deref() == Some("fleet");
        if !fleet && params.known.is_none() {
            return Ok(rows);
        }
        let rows = match rows {
            Value::Array(rows) => rows,
            other => vec![other],
        };
        Ok(super::fleet_list::delta(
            rows,
            fleet,
            &params.known.unwrap_or_default(),
        ))
    }

    async fn snapshot(self: Arc<Self>, params: Target) -> Result<Value> {
        // A remote proxy row answers for its id as sent, before validation.
        let raw = params.session_id.as_ref().map_or("", SessionId::as_str);
        if let Some(row) = self.remote_proxies.read().unwrap().get(raw).cloned() {
            return Ok(row);
        }
        let id = session(&params.session_id)?;
        if let Some(row) = self.rows.read().unwrap().get(id).cloned() {
            return Ok(self.enrich(row));
        }
        Ok(self.enrich(snapshots::compat(
            self.request("GET", root(id), None).await?,
        )))
    }

    async fn transcript(self: Arc<Self>, params: Transcript) -> Result<Value> {
        let mut path = format!("{}/transcript", root(session(&params.session_id)?));
        if let Some(cwd) = non_empty(&params.cwd) {
            path.push('?');
            path.push_str(
                &url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("cwd", cwd)
                    .finish(),
            );
        }
        let transcript = self.transcript_or_chat(path, &params).await?;
        if params.view.as_deref() != Some("chat") {
            return Ok(transcript);
        }
        Ok(
            tokio::task::spawn_blocking(move || chat_view(transcript, params.known.as_deref()))
                .await?,
        )
    }

    /// The session's Claude file, or its chat in the same shape: only Claude
    /// writes such a file.
    async fn transcript_or_chat(&self, path: String, params: &Transcript) -> Result<Value> {
        let transcript = self.request("GET", path, None).await;
        let written = |t: &Value| t["messages"].as_array().is_some_and(|m| !m.is_empty());
        if transcript.as_ref().is_ok_and(written) {
            return transcript;
        }
        let path = format!("{}/conversation", root(session(&params.session_id)?));
        // The chat may be there: that it cannot be read is the answer.
        let mut chat = self.request("GET", path.clone(), None).await?;
        if chat["seq"].as_u64().unwrap_or(0) == 0 {
            return transcript;
        }
        while let Some(before) = whole_chat::before(&chat) {
            let older = format!("{path}?before={before}");
            whole_chat::put_before(&mut chat, self.request("GET", older, None).await?)?;
        }
        Ok(chat_as_transcript(chat))
    }

    async fn conversation(self: Arc<Self>, params: Conversation) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let path = format!("{root}/conversation{}", params.query());
        self.request("GET", path, None).await
    }

    async fn subagent_conversation(self: Arc<Self>, params: SubagentConversation) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let agent = segment(params.agent_id.as_deref().unwrap_or(""))?;
        let query = query([params.since_seq.map(|since| format!("since={since}"))]);
        let path = format!("{root}/subagents/{agent}/conversation{query}");
        let reply = self.request("GET", path, None).await?;
        if params.result_chars.is_none() && params.known.is_none() {
            return Ok(reply);
        }
        let known = params.known;
        Ok(tokio::task::spawn_blocking(move || {
            child_view(reply, params.result_chars, known.as_deref())
        })
        .await?)
    }

    /// A background task's log, read by claudemon from the CLI-named output
    /// file of THAT task on THAT session. The caller names ids only;
    /// claudemon resolves (and confines) the path.
    async fn task_output(self: Arc<Self>, params: Task) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let task = params.segment()?;
        self.request(
            "GET",
            format!("{root}/tasks/{task}/output{}", params.output_query()),
            None,
        )
        .await
    }

    /// Stop one background task through the CLI's own `stop_task` control
    /// request; claudemon returns the CLI's verdict.
    async fn task_stop(self: Arc<Self>, params: Task) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let task = params.segment()?;
        self.request("POST", format!("{root}/tasks/{task}/stop"), Some(json!({})))
            .await
    }

    /// `sessions.sendMessage`. `peer`: a Peer hub sent it (federated).
    ///
    /// The broker allows the method as long as a launch
    /// ([`crate::protocol::provider_timeout`]) only so that the user's
    /// message to the Lookout can first start its fresh conversation (or
    /// wait for one being started), within [`route_budget`]. The caller
    /// waits for the rest of the send, the delivery above all, no longer
    /// than [`DELIVERY_BUDGET`] past the route; the delivery itself is
    /// never cut short (see [`deliver_holding`]): like a local handler
    /// the broker stopped waiting for, it finishes, bookkeeping included.
    async fn send(self: Arc<Self>, params: SendMessage, peer: bool) -> Result<Value> {
        let started = tokio::time::Instant::now();
        let mut deadline = started + DELIVERY_BUDGET;
        let id = session(&params.session_id)?;
        // Before anything is confined, routed or delivered: a Peer reaches
        // the Lookout only through `lookout.tell` (see `peer_lookout`; the
        // broker refused this already, and this send path is checked again
        // where it acts).
        let lookout = self.fleet.lookout();
        crate::services::sessions::peer_lookout::refuse(
            peer,
            methods::SESSIONS_SEND_MESSAGE,
            id,
            lookout.as_deref(),
            || {
                crate::services::sessions::peer_lookout::Reader {
                    lookup: snapshots::local_lookup(self.rows.clone(), self.enrichers.clone()),
                    lifecycle: self.lifecycle.clone(),
                }
                .marked(id)
            },
        )?;
        // Validated in `params`; absent (or null) is a plain steer.
        let delivery = params
            .delivery
            .as_deref()
            .and_then(claudemon::session::Delivery::from_wire)
            .unwrap_or_default();
        // Uploads only: anything else is refused before a send (and before
        // a route could start a fresh conversation for it). Checking has
        // no effect to lose, so it is simply cut at the budget.
        let images = within(deadline, send::confined_images_off_thread(&params.images)).await?;
        // One this hub was sent before is answered, not delivered again.
        let mut claim = None;
        if let Some(uuid) = params.message_uuid.as_deref() {
            match self.sent.admit(id, uuid, deadline).await? {
                sent::Admission::Delivered(reply) => return Ok(reply),
                sent::Admission::Send(taken) => claim = Some(taken),
            }
        }
        // The user's own message to the Lookout carries what happened since
        // it last looked (see `LookoutObserver::user_message`); what it was
        // shown is marked read only once the send succeeded.
        let user = users_own(&params, peer);
        let resume_paused = params.resume_paused == Some(true);
        let mut text = params.text;
        // The user's message to a Lookout conversation that a reset ended,
        // or to one that must start afresh now (it was idle too long, or
        // its folder changed), goes to the fresh conversation: never lost.
        let mut id = id.to_owned();
        let mut fresh = None;

        // An agent's message to the assistant is a report, told when it is
        // free to hear, and only from an agent it started. Who that is says
        // the facade's stamp, not the `fromSessionId` the agent may write.
        if let Some(author) = author(
            params.from_session_id.as_ref(),
            params.caller_session_id.as_deref(),
        ) && let Some(lookout) = lookout
            .filter(|lookout| lookout.is_conversation(&id) && !lookout.is_conversation(author))
        {
            let row = self.local_row(author);
            let text = text.unwrap_or_default();
            tokio::task::spawn_blocking(move || lookout.agent_message(&row, &text)).await??;
            return Ok(json!({"ok": true, "queued": true}));
        }

        // An agent's message names who wrote it, whether the facade stamped
        // its session (`callerSessionId`) or it named one (`fromSessionId`):
        // never read as the user's own words.
        if params.from_session_id.is_none()
            && let Some(caller) = agent_caller(params.caller_session_id.as_deref())
            && let Some(written) = text.as_deref()
        {
            let label = self.sender_label(caller);
            text = Some(format!(
                "{}{written}",
                self.fleet
                    .sender_header(caller, label.as_deref().unwrap_or(""))
            ));
        }
        // Held until the delivery is done: a Lookout reset waits for it.
        let mut hold = None;
        if user
            && text.as_deref().is_some_and(|t| !t.is_empty())
            && let Some(lookout) = self.fleet.lookout()
        {
            // The one part of a send that may outlast the delivery budget: a
            // route that starts the fresh conversation, or waits for one
            // being started. Given up on, nothing was sent; the route's own
            // task (a reset it started included) still finishes, and lets
            // go of what it holds.
            let routing = tokio::time::Instant::now();
            let route = tokio::time::timeout(route_budget(), lookout.route_user_message(&id))
                .await
                .map_err(|_| {
                    anyhow!(
                        "sessions.sendMessage: the assistant's fresh conversation took too long to start; the message was not sent, send it again"
                    )
                })??;
            deadline += routing.elapsed();
            if let Some(target) = route.target {
                id = target.clone();
                fresh = Some(target);
            }
            hold = route.hold;
        }
        let wake_paused = user && resume_paused;
        // A delivery that may first resume a session takes as long as a
        // launch, and the user waits for it as for one.
        if wake_paused && !self.running(&id) {
            deadline = started + route_budget() + DELIVERY_BUDGET;
        }
        let from = params.from_session_id;
        let result = deliver_holding(
            deadline,
            hold,
            delivery_hold_cap(),
            self.deliver_send(
                id,
                text,
                delivery,
                from,
                params.message_uuid,
                images,
                user,
                wake_paused,
                claim.map(|claim| (claim, fresh.clone())),
            ),
        )
        .await;
        where_it_went(result, fresh.as_deref())
    }

    /// This hub lists the session a message to `id` reaches as not stopped.
    fn running(&self, id: &str) -> bool {
        let rows = self.rows.read().unwrap();
        self.routed(id)
            .and_then(|target| rows.get(target.as_str()).cloned())
            .is_some_and(|row| !crate::services::sessions::roster::ended(&row))
    }

    /// The delivery of a `sessions.sendMessage` to `id` (after its route):
    /// the Lookout's digest for the user's own message, the send, and once
    /// it went through, the Lookout's record of what it was shown. Runs to
    /// the end whether or not its caller still waits ([`deliver_holding`]).
    #[allow(clippy::too_many_arguments)]
    async fn deliver_send(
        self: Arc<Self>,
        id: String,
        mut text: Option<String>,
        delivery: claudemon::session::Delivery,
        from: Option<SessionId>,
        uuid: Option<String>,
        images: Vec<String>,
        user: bool,
        wake_paused: bool,
        mut claim: Option<(sent::Claim, Option<String>)>,
    ) -> Result<Value> {
        if user {
            self.user_wrote(&id).await;
        }
        let mut delivered = None;
        if user
            && let Some(lookout) = self.fleet.lookout()
            && let Some(written) = text.clone().filter(|t| !t.is_empty())
        {
            let target = id.clone();
            let observer = lookout.clone();
            let own = written.clone();
            if let Some(delivery) =
                tokio::task::spawn_blocking(move || observer.user_message(&target, &own)).await?
            {
                text = Some(delivery.text);
                delivered = Some((lookout, delivery.seq, written));
            }
        }
        // A parent the closing app stopped first reads what became of its
        // children. A command stays one: it is told by a wake instead.
        let mut children = None;
        if user
            && let Some(wakes) = &self.wakes
            && let Some(written) = text
                .as_mut()
                .filter(|t| !t.is_empty() && !t.starts_with('/'))
            && let Some(parent) = self.routed(&id)
            && let Some(note) = wakes.children_note(&parent)
        {
            written.insert_str(0, &note);
            children = Some((wakes.clone(), parent));
        }
        if let Some((claim, _)) = &mut claim {
            claim.sending();
        }
        let result = self
            .send_message(
                &id,
                text.as_deref(),
                delivery,
                from.as_ref().map(SessionId::as_str),
                uuid.as_deref(),
                &images,
                wake_paused,
            )
            .await;
        if let Some((claim, fresh)) = claim {
            match &result {
                send::MessageOutcome::Delivered(wire) => {
                    let reply = where_it_went(Ok(wire.clone()), fresh.as_deref())?;
                    claim.settle(Some(reply)).await;
                }
                send::MessageOutcome::Rejected(_) => claim.settle(None).await,
                send::MessageOutcome::Uncertain(_) => drop(claim),
            }
        }
        if let Some((wakes, parent)) = children {
            // One that may have arrived is not told twice.
            let refused = matches!(result, send::MessageOutcome::Rejected(_));
            wakes.children_told(&parent, !refused);
        }
        let result = result.into_result();
        if result.is_ok()
            && let Some((lookout, seq, written)) = delivered
        {
            tokio::task::spawn_blocking(move || lookout.delivered(&id, seq, &written)).await?;
        }
        result
    }

    /// `sessions.react`: the user's reaction to one of the agent's messages.
    /// The engine keeps and shows it; no turn starts, and nothing pending is
    /// answered. The agent is told with the user's next message
    /// (`LookoutObserver::reacted`). `user`: the user's own client calls.
    async fn react(self: Arc<Self>, params: React, user: bool) -> Result<Value> {
        /// One at a time, so what the agent is told last is what was left
        /// last.
        static REACTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let id = session(&params.session_id)?;
        if !user || agent_caller(params.caller_session_id.as_deref()).is_some() {
            bail!("sessions.react is the user's own: an agent can't react in their name");
        }
        let message = non_empty(&params.message_id).ok_or_else(|| {
            anyhow!("sessions.react requires {{ sessionId, messageId, emoji: string|null }}")
        })?;
        let Some(lookout) = self
            .fleet
            .lookout()
            .filter(|lookout| lookout.takes_reactions(id))
        else {
            bail!("sessions.react: this session's messages don't take reactions yet");
        };
        let _one = REACTING.lock().await;
        let reply = self
            .request(
                "POST",
                format!("{}/react", root(id)),
                Some(json!({"by":"user","messageId":message,"emoji":params.emoji})),
            )
            .await?;
        if reply["changed"] == true {
            let reaction = crate::services::sessions::fleet_hooks::UserReaction {
                message_id: message.to_owned(),
                text: reply["message"]["text"].as_str().unwrap_or("").to_owned(),
                at: reply["message"]["at"]
                    .as_str()
                    .and_then(|at| {
                        time::OffsetDateTime::parse(
                            at,
                            &time::format_description::well_known::Rfc3339,
                        )
                        .ok()
                    })
                    .map(|at| (at.unix_timestamp_nanos() / 1_000_000) as i64),
                emoji: params.emoji.clone(),
                previous: reply["previous"].as_str().map(str::to_owned),
            };
            tokio::task::spawn_blocking(move || lookout.reacted(reaction)).await?;
        }
        Ok(json!({"ok":true,"emoji":reply["emoji"],"previous":reply["previous"]}))
    }

    async fn approve(
        self: Arc<Self>,
        caller: crate::runtime::Caller,
        params: Approve,
    ) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let decision = non_empty(&params.decision).ok_or_else(|| {
            anyhow!("sessions.approve requires {{ sessionId, decision: 'yes'|'no'|'always' }}")
        })?;
        let mut payload = json!({"decision":decision});
        if let Some(reason) = non_empty(&params.reason) {
            payload["reason"] = reason.into();
        }
        // `alwaysOption`: the `pendingApproval.alwaysOptions[].id` the user
        // picked — only with `decision:"yes"`, so the legacy `"always"` can
        // never be widened into a session grant. `requestId`: the card the
        // user saw (`pendingRequestId`). claudemon refuses either when the
        // card on screen differs.
        if let Some(option) = non_empty(&params.always_option) {
            if decision != "yes" {
                bail!("sessions.approve alwaysOption requires decision 'yes'");
            }
            payload["alwaysOption"] = option.into();
        }
        if let Some(request) = non_empty(&params.request_id) {
            payload["requestId"] = request.into();
        }
        self.request("POST", format!("{root}/approve"), Some(payload))
            .await?;
        // A bare yes or no says nothing; what comes with one does.
        if non_empty(&params.reason).is_some() {
            self.answered(caller, session(&params.session_id)?).await;
        }
        Ok(json!({"ok":true}))
    }

    async fn signal(
        self: Arc<Self>,
        caller: crate::runtime::Caller,
        params: Signal,
    ) -> Result<Value> {
        let id = session(&params.session_id)?;
        let root = root(id);
        let signal = non_empty(&params.signal)
            .ok_or_else(|| anyhow!("sessions.signal requires {{ sessionId, signal }}"))?;
        let processes = params.processes == Some(true);
        if signal == "SIGTERM" && self.end_paused(id, processes).await? {
            return Ok(json!({"ok":true}));
        }
        // Whoever waits for this session is told who ended it.
        if matches!(signal, "SIGTERM" | "SIGKILL" | "SIGHUP")
            && let Some(wakes) = &self.wakes
        {
            let by_user = !caller.hub_service && !self.is_agent(caller.token_id).await;
            wakes.stopping(id, by_user);
        }
        let mut payload = json!({"signal":signal});
        if let Some(request) = non_empty(&params.request_id) {
            payload["requestId"] = request.into();
        }
        if processes {
            payload["processes"] = true.into();
        }
        let reply = self
            .request("POST", format!("{root}/signal"), Some(payload))
            .await?;
        Ok(signal_result(&reply))
    }

    /// Whether the credential `token_id` names is one agents act with: a
    /// session's own, or the tool facade's.
    async fn is_agent(&self, token_id: String) -> bool {
        let Some(tokens) = self.tokens.clone().filter(|_| !token_id.is_empty()) else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            crate::auth::load(&tokens).is_ok_and(|records| {
                records.iter().any(|record| {
                    (record.label.starts_with("session:") || record.facade_authority)
                        && crate::auth::fingerprint(&record.token) == token_id
                })
            })
        })
        .await
        .unwrap_or(false)
    }

    /// Refresh the session's MCP server list from the provider (Claude
    /// `mcp_status`, Codex `mcpServerStatus/list`); the snapshot's
    /// `mcpServers` follows.
    async fn mcp_status(self: Arc<Self>, params: Target) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let reply = self
            .request("POST", format!("{root}/mcp-status"), Some(json!({})))
            .await?;
        Ok(json!({"ok":true,"mcpServers":reply["mcp_servers"]}))
    }

    async fn mcp_reconnect(self: Arc<Self>, params: McpReconnect) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let server = non_empty(&params.server)
            .ok_or_else(|| anyhow!("sessions.mcpReconnect requires {{ sessionId, server }}"))?;
        self.request(
            "POST",
            format!("{root}/mcp-reconnect"),
            Some(json!({"server":server})),
        )
        .await?;
        Ok(json!({"ok":true,"server":server}))
    }

    /// `ok` is the CLI accepting the setting; whether fast mode is ON is the
    /// snapshot's `fastMode`, as the CLI reports it.
    async fn set_fast_mode(self: Arc<Self>, params: SetFastMode) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let enabled = params
            .enabled
            .ok_or_else(|| anyhow!("sessions.setFastMode requires {{ sessionId, enabled }}"))?;
        self.request(
            "POST",
            format!("{root}/fast-mode"),
            Some(json!({"enabled":enabled})),
        )
        .await?;
        Ok(json!({"ok":true,"enabled":enabled}))
    }

    async fn gate(self: Arc<Self>, params: Gate) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        self.request(
            "POST",
            format!("{root}/gate"),
            Some(json!({"on":params.on.unwrap_or(false)})),
        )
        .await
    }

    // Conversation-history controls, carried out by the session's own driver
    // through its provider's protocol; claudemon answers `{ok, result}` with
    // the provider's own result object. The two "go back" actions are
    // distinct on purpose: rewindFiles restores FILES to a user message
    // (Claude), revert drops TURNS (Codex).

    async fn compact(self: Arc<Self>, params: Compact) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let mut payload = json!({});
        if let Some(text) = non_empty(&params.instructions) {
            payload["instructions"] = json!(text);
        }
        self.request("POST", format!("{root}/compact"), Some(payload))
            .await
    }

    async fn rewind_files(self: Arc<Self>, params: RewindFiles) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        self.request(
            "POST",
            format!("{root}/rewind-files"),
            Some(json!({
                "user_message_id": params.user_message_id,
                "dry_run": params.preview.unwrap_or(false),
            })),
        )
        .await
    }

    // Turn checkpoints, for every provider: the engine snapshots each turn's
    // work tree into git refs. The two reads change nothing; a restore
    // previews unless `preview: false`.

    async fn checkpoints(self: Arc<Self>, params: Target) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        self.request("GET", format!("{root}/checkpoints"), None)
            .await
            .map_err(checkpoint_error)
    }

    async fn turn_diff(self: Arc<Self>, params: TurnDiff) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let turn = params
            .turn
            .ok_or_else(|| anyhow!("sessions.turnDiff requires {{ sessionId, turn }}"))?;
        self.request("GET", format!("{root}/checkpoints/{turn}/diff"), None)
            .await
            .map_err(checkpoint_error)
    }

    async fn restore_checkpoint(self: Arc<Self>, params: RestoreCheckpoint) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let mut payload = json!({"apply": !params.preview.unwrap_or(true)});
        if let Some(tree) = non_empty(&params.preview_tree) {
            payload["previewTree"] = json!(tree);
        }
        match (params.turn, non_empty(&params.undo)) {
            (Some(turn), None) => payload["turn"] = json!(turn),
            (None, Some(undo)) => payload["undo"] = json!(undo),
            _ => bail!("sessions.restoreCheckpoint requires {{ sessionId, turn | undo }}"),
        }
        self.request("POST", format!("{root}/checkpoints/restore"), Some(payload))
            .await
            .map_err(checkpoint_error)
    }

    async fn revert(self: Arc<Self>, params: Revert) -> Result<Value> {
        let root = root(session(&params.session_id)?);
        let mut payload = json!({});
        for (wire, id) in [
            ("user_message_id", &params.user_message_id),
            ("before_turn_id", &params.before_turn_id),
        ] {
            if let Some(id) = non_empty(id) {
                payload[wire] = json!(id);
            }
        }
        self.request("POST", format!("{root}/revert"), Some(payload))
            .await
    }

    /// `caller` put words of their own into `id` with an answer: the user's,
    /// unless an agent or the hub gave it.
    async fn answered(&self, caller: crate::runtime::Caller, id: &str) {
        if !caller.hub_service && !self.is_agent(caller.token_id).await {
            self.user_wrote(id).await;
        }
    }

    async fn answer(self: Arc<Self>, caller: crate::runtime::Caller, raw: Value) -> Result<Value> {
        let params: Answer = parse(raw.clone())?;
        let root = root(session(&params.session_id)?);
        let answers = params.answers.as_ref();
        if params.option.is_none() && params.text.is_none() && answers.is_none_or(Vec::is_empty) {
            bail!("sessions.answer requires one of {{ option, text, answers }}");
        }
        let row = self.request("GET", root.clone(), None).await?;
        // An MCP server's question on a PTY session is parked by the engine
        // itself (it holds the CLI's `Elicitation` hook open and answers
        // through it), so it is answered structurally like a stream card.
        // Typing the answers into the terminal instead submitted them as
        // prompts and left the MCP server waiting. Only the engine sets the
        // per-question mark.
        let elicitation = row["pending"]["questions"]
            .as_array()
            .is_some_and(|questions| {
                !questions.is_empty()
                    && questions
                        .iter()
                        .all(|q| q["elicitation"].as_str().is_some_and(|s| !s.is_empty()))
            });
        if row["transport"] == "stream" || elicitation {
            let mut payload = raw;
            if let Some(payload) = payload.as_object_mut() {
                payload.remove("sessionId");
            }
            self.request("POST", format!("{root}/answer"), Some(payload))
                .await?;
        } else {
            // Typed into the terminal, where the engine cannot check the card.
            if let Some(request) = non_empty(&params.request_id)
                && row["pending"]["raw"]["pending_id"].as_str() != Some(request)
            {
                bail!("sessions.answer: that question is no longer the one awaiting the user");
            }
            let texts = if let Some(option) = params.option {
                vec![option.to_string()]
            } else if let Some(text) = params.text {
                vec![text]
            } else {
                answers
                    .unwrap()
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| anyhow!("answer must be text"))
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            for text in texts {
                self.request(
                    "POST",
                    format!("{root}/input"),
                    Some(json!({"text":format!("{text}\r"), "newline": false})),
                )
                .await?;
            }
        }
        self.answered(caller, session(&params.session_id)?).await;
        Ok(json!({"ok":true}))
    }
}

/// The engine's own words for a refused checkpoint call (`{"error": ...}`)
/// rather than the transport's "daemon returned 409 ..." wrapping. A restore
/// that stopped part way keeps its `undo` id in the message.
fn checkpoint_error(error: anyhow::Error) -> anyhow::Error {
    let Some(rejected) = error.downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
    else {
        return error;
    };
    let body = rejected
        .message
        .find('{')
        .and_then(|at| serde_json::from_str::<Value>(&rejected.message[at..]).ok());
    match body.as_ref().and_then(|b| b["error"].as_str()) {
        Some(text) => match body.as_ref().and_then(|b| b["undo"].as_str()) {
            Some(undo) => anyhow!("{text} (undo: {undo})"),
            None => anyhow!("{text}"),
        },
        None => error,
    }
}

/// `sessions.signal`'s result: `{ok}`, plus the interrupt receipt a Claude
/// stream SIGINT reports — `interrupt: {supported, stillQueued, cancelled}`
/// (uuids of OUR messages; `stillQueued` ones run after the interrupt and must
/// never be resent), or `interrupt: null` when the CLI sent none in time.
fn signal_result(reply: &Value) -> Value {
    let mut result = json!({"ok":true});
    match reply.get("interrupt") {
        Some(Value::Object(receipt)) => {
            result["interrupt"] = json!({
                "supported": receipt.get("supported").cloned().unwrap_or(json!(false)),
                "stillQueued": receipt.get("still_queued").cloned().unwrap_or(json!([])),
                "cancelled": receipt.get("cancelled").cloned().unwrap_or(json!([])),
            });
        }
        Some(Value::Null) => result["interrupt"] = Value::Null,
        _ => {}
    }
    if let Some(error) = reply.get("interrupt_error").filter(|e| !e.is_null()) {
        result["interruptError"] = error.clone();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(params: Value) -> Task {
        parse(params).unwrap()
    }

    /// An agent cannot write to the assistant under another's name.
    #[test]
    fn the_facades_stamp_says_who_wrote_a_message() {
        let named = SessionId::new("lookout");
        assert_eq!(author(Some(&named), Some("me")), Some("me"));
        assert_eq!(author(Some(&named), None), Some("lookout"));
        assert_eq!(author(None, Some("me")), Some("me"));
    }
    #[test]
    fn a_child_conversation_is_clipped_and_not_sent_twice() {
        let reply = json!({"seq":2,"items":[
            {"kind":"assistant_text","text":"a long answer stays whole"},
            {"kind":"tool_result","tool_use_id":"t","content":"\u{e9}".repeat(50)},
        ]});
        let sent = child_view(reply.clone(), Some(4), Some(""));
        assert_eq!(sent["items"][0], reply["items"][0]);
        assert_eq!(sent["items"][1]["content"], "\u{e9}".repeat(4));
        let hash = sent["hash"].as_str().unwrap();
        assert_eq!(
            child_view(reply.clone(), Some(4), Some(hash)),
            json!({"same":true,"hash":hash})
        );
        let mut longer = reply.clone();
        longer["seq"] = json!(3);
        assert_eq!(child_view(longer, Some(4), Some(hash))["seq"], 3);
        // Without `known` the reply keeps its old shape.
        assert_eq!(child_view(reply.clone(), Some(0), None), reply);
    }

    #[test]
    fn a_chat_reads_as_the_messages_of_a_claude_file() {
        let chat = json!({"seq":6,"items":[
            {"kind":"user_message","text":"fix it","timestamp":"2026-01-01T00:00:00Z"},
            {"kind":"reasoning","item_id":"r","text":"hm"},
            {"kind":"tool_use","id":"t","name":"Read","input":{"file_path":"/a"}},
            {"kind":"tool_result","tool_use_id":"t","content":"text","is_error":false},
            {"kind":"assistant_text","text":"fixed"},
            {"kind":"system","text":"not said by anyone"},
        ]});
        let read = chat_as_transcript(chat);
        assert_eq!(
            read["messages"],
            json!([
                {"role":"user","content":[{"type":"text","text":"fix it"}],"raw":{"timestamp":"2026-01-01T00:00:00Z"}},
                {"role":"assistant","content":[{"type":"thinking","thinking":"hm"}]},
                {"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Read","input":{"file_path":"/a"}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"text","is_error":false}]},
                {"role":"assistant","content":[{"type":"text","text":"fixed"}]},
            ])
        );
        // The chat view leaves out thinking and results, as of a Claude file.
        let view = chat_view(read, None);
        assert_eq!(view["messages"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn chat_view_keeps_what_was_said_and_which_tools_ran() {
        let transcript = json!({"path":"/t.jsonl","messages":[
            {"role":"user","content":"hello","raw":{"big":"copy"}},
            {"role":"assistant","raw":{},"content":[
                {"type":"thinking","thinking":"hm"},
                {"type":"text","text":"reading"},
                {"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"/a","new_string":"é".repeat(500),"edits":[1]}},
            ]},
            {"role":"user","raw":{},"content":[{"type":"tool_result","tool_use_id":"t","content":"a whole file"}]},
        ]});
        let view = chat_view(transcript.clone(), None);
        assert_eq!(
            view["messages"],
            json!([
                {"role":"user","content":"hello"},
                {"role":"assistant","content":[
                    {"type":"text","text":"reading"},
                    {"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"/a","new_string":"é".repeat(200)}},
                ]},
            ])
        );
        let hash = view["hash"].as_str().unwrap();
        assert_eq!(
            chat_view(transcript.clone(), Some(hash)),
            json!({"same":true,"hash":hash})
        );
        assert!(chat_view(transcript, Some("stale"))["messages"].is_array());
    }

    #[test]
    fn only_the_users_own_message_gets_the_lookout_digest() {
        let send = |params: Value| -> SendMessage { parse(params).unwrap() };
        let gated = |params: Value| {
            let params = send(params);
            from_user(
                params.from_session_id.as_ref(),
                params.caller_session_id.as_deref(),
            )
        };
        assert!(gated(json!({"sessionId": "lookout-1", "text": "hi"})));
        assert!(gated(
            json!({"sessionId": "lookout-1", "text": "hi", "callerSessionId": " "})
        ));
        // An agent's send (fromSessionId) and a stamped caller never do.
        assert!(!gated(
            json!({"sessionId": "lookout-1", "text": "hi", "fromSessionId": "worker"})
        ));
        assert!(!gated(
            json!({"sessionId": "lookout-1", "text": "hi", "callerSessionId": "worker"})
        ));
        assert!(!gated(
            json!({"sessionId": "lookout-1", "text": "hi", "callerSessionId": "lookout.tell"})
        ));
        // A Peer hub's send (its stamps stripped by admission) is never the
        // user's, whatever its params look like.
        let plain = send(json!({"sessionId": "lookout-1", "text": "hi"}));
        assert!(users_own(&plain, false));
        assert!(!users_own(&plain, true));
    }

    #[tokio::test(start_paused = true)]
    async fn checking_a_sends_images_is_cut_at_the_base_budget() {
        let started = tokio::time::Instant::now();
        let deadline = started + DELIVERY_BUDGET;
        let error = within(deadline, std::future::pending::<Result<()>>())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), crate::protocol::CALL_TIMED_OUT);
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(30));
        // What finishes in time is answered as it is.
        assert_eq!(
            within(tokio::time::Instant::now() + DELIVERY_BUDGET, async {
                Ok(7)
            })
            .await
            .unwrap(),
            7
        );
    }

    #[test]
    fn the_route_and_the_delivery_share_the_methods_budget() {
        let method =
            crate::protocol::provider_timeout("sessions.sendMessage", crate::protocol::CALL_BUDGET);
        // The broker allows the method longer only for the Lookout's route,
        // and a route that used all of its budget leaves the delivery its
        // own before the broker gives up.
        assert!(route_budget() > DELIVERY_BUDGET);
        assert_eq!(route_budget() + DELIVERY_BUDGET, method);
        // The hold outlasts any caller, and whatever a delivery may still
        // do once its caller gave up: wait for a launch, twice.
        let launch =
            crate::protocol::provider_timeout("launch.spawn", crate::protocol::CALL_BUDGET);
        assert!(delivery_hold_cap() > method);
        assert!(delivery_hold_cap() > launch * 2 + DELIVERY_BUDGET);
    }

    /// Waits (in paused time) until only `owners` hold `hold`.
    async fn let_go(hold: &Arc<()>, owners: usize) {
        while Arc::strong_count(hold) > owners {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_delivery_stops_the_wait_not_the_delivery() {
        let hold = Arc::new(());
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = done.clone();
        let started = tokio::time::Instant::now();
        let error = deliver_holding(
            started + DELIVERY_BUDGET,
            Some(Box::new(hold.clone())),
            delivery_hold_cap(),
            async move {
                let _ = released.await;
                finished.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), crate::protocol::CALL_TIMED_OUT);
        assert_eq!(started.elapsed(), DELIVERY_BUDGET);
        // Still delivering, and still holding the conversation.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        assert!(!done.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(Arc::strong_count(&hold), 2);
        release.send(()).unwrap();
        let_go(&hold, 1).await;
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        // What finishes in time is answered as it is.
        let answer = deliver_holding(
            tokio::time::Instant::now() + DELIVERY_BUDGET,
            None,
            delivery_hold_cap(),
            async { Ok(7) },
        )
        .await
        .unwrap();
        assert_eq!(answer, 7);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wedged_delivery_lets_the_conversation_go_at_the_cap() {
        let hold = Arc::new(());
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let (finished, done) = tokio::sync::oneshot::channel::<()>();
        let started = tokio::time::Instant::now();
        deliver_holding(
            started + DELIVERY_BUDGET,
            Some(Box::new(hold.clone())),
            delivery_hold_cap(),
            async move {
                let _ = released.await;
                let _ = finished.send(());
                Ok(())
            },
        )
        .await
        .unwrap_err();
        tokio::time::sleep_until(started + delivery_hold_cap() - std::time::Duration::from_secs(1))
            .await;
        assert_eq!(Arc::strong_count(&hold), 2, "held up to the cap");
        let_go(&hold, 1).await;
        assert!(started.elapsed() >= delivery_hold_cap());
        // The delivery itself still runs to its end.
        release.send(()).unwrap();
        done.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_delivery_that_fails_is_an_unknown_outcome() {
        let hold = Arc::new(());
        let error = deliver_holding::<()>(
            tokio::time::Instant::now() + DELIVERY_BUDGET,
            Some(Box::new(hold.clone())),
            delivery_hold_cap(),
            async { panic!("delivery panicked") },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("outcome is unknown"), "{error}");
        assert_eq!(Arc::strong_count(&hold), 1, "a crash lets go at once");
        // A caller that goes away leaves the delivery, and its hold, to
        // finish.
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let caller = tokio::spawn(deliver_holding(
            tokio::time::Instant::now() + DELIVERY_BUDGET,
            Some(Box::new(hold.clone())),
            delivery_hold_cap(),
            async move { Ok(released.await?) },
        ));
        tokio::task::yield_now().await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert_eq!(Arc::strong_count(&hold), 2);
        release.send(()).unwrap();
        let_go(&hold, 1).await;
    }

    /// The Lookout as `send` sees it: one conversation, `lookout-1`, whose
    /// route holds `hold`; what it was told it saw is recorded.
    struct FakeLookout {
        hold: Arc<()>,
        delivered: std::sync::Mutex<Vec<(String, i64, String)>>,
        reacted: std::sync::Mutex<Vec<crate::services::sessions::fleet_hooks::UserReaction>>,
    }

    impl crate::services::sessions::fleet_hooks::LookoutObserver for FakeLookout {
        fn observe(&self, _: &Value, _: &str) {}
        fn is_former(&self, id: &str) -> bool {
            id == "former"
        }
        fn takes_reactions(&self, id: &str) -> bool {
            matches!(id, "lookout-1" | "former")
        }
        fn reacted(&self, reaction: crate::services::sessions::fleet_hooks::UserReaction) {
            self.reacted.lock().unwrap().push(reaction);
        }
        fn learn(&self, _: &Value) {}
        fn triaged(&self, _: &str, _: &str, _: &str, _: bool, _: Option<&str>, _: Option<&str>) {}
        fn forget(&self, _: &[String]) {}
        fn user_message(
            &self,
            target: &str,
            text: &str,
        ) -> Option<crate::services::sessions::fleet_hooks::LookoutDelivery> {
            (target == "lookout-1").then(|| {
                crate::services::sessions::fleet_hooks::LookoutDelivery {
                    text: format!("[digest]\n{text}"),
                    seq: 7,
                }
            })
        }
        fn delivered(&self, target: &str, seq: i64, text: &str) {
            self.delivered
                .lock()
                .unwrap()
                .push((target.to_owned(), seq, text.to_owned()));
        }
        fn route_user_message(
            &self,
            _: &str,
        ) -> futures_util::future::BoxFuture<
            'static,
            Result<crate::services::sessions::fleet_hooks::LookoutRoute>,
        > {
            let hold = self.hold.clone();
            Box::pin(async move {
                Ok(crate::services::sessions::fleet_hooks::LookoutRoute {
                    target: None,
                    hold: Some(Box::new(hold)),
                })
            })
        }
    }

    struct FakeFleet(Arc<FakeLookout>);

    impl crate::services::sessions::fleet_hooks::FleetHooks for FakeFleet {
        fn task_history(
            &self,
        ) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::TaskHistory>> {
            None
        }
        fn wakes(&self) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::WakeObserver>> {
            None
        }
        fn lineage(
            &self,
        ) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::ManagerLineage>> {
            None
        }
        fn workflow_artifacts(
            &self,
        ) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::WorkflowRows>> {
            None
        }
        fn sender_header(&self, _: &str, _: &str) -> String {
            String::new()
        }
        fn lookout(
            &self,
        ) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::LookoutObserver>> {
            Some(self.0.clone())
        }
    }

    /// The engine send, through the replacement tracker's port: it stalls
    /// until released, then accepts.
    struct StalledSend {
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        sent: std::sync::Mutex<Vec<(String, String)>>,
        /// Who replaced `replaced`.
        successor: std::sync::Mutex<String>,
    }

    impl crate::services::sessions::fleet_hooks::ManagerLineage for StalledSend {
        fn manual_admission(
            &self,
            _: &[&str],
        ) -> Result<crate::services::sessions::fleet_hooks::LineageGuard> {
            Ok(Box::new(()))
        }
        fn note_manual_reparent(&self, _: &str, _: &str, _: &[String], _: Value) -> Result<()> {
            Ok(())
        }
        fn wake_target(&self, id: &str) -> Result<String> {
            Ok(match id {
                "replaced" => self.successor.lock().unwrap().clone(),
                id => id.to_owned(),
            })
        }
        fn send<'a>(
            &'a self,
            _: &'a claudemon::daemon::embedded::EmbeddedClient,
            target: &'a str,
            text: &'a str,
            _: claudemon::session::Delivery,
            _: claudemon::session::MessageSender,
            _: Option<&'a str>,
            _: &'a [String],
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<crate::services::sessions::fleet_hooks::TrackedSend>,
        > {
            Box::pin(async move {
                self.entered.notify_one();
                let _ = self.release.acquire().await?;
                self.sent
                    .lock()
                    .unwrap()
                    .push((target.to_owned(), text.to_owned()));
                Ok(
                    crate::services::sessions::fleet_hooks::TrackedSend::Accepted(
                        json!({"ok": true}),
                    ),
                )
            })
        }
    }

    /// The service around fakes, with an empty sidebar.
    fn sessions(
        engine: claudemon::daemon::embedded::EmbeddedClient,
        hub: crate::Handle,
        lookout: Arc<FakeLookout>,
        lineage: Option<Arc<StalledSend>>,
    ) -> Arc<Sessions> {
        Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
            engine,
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: crate::services::sessions::roster::Sources {
                open: Some(Arc::new(
                    crate::services::sessions::session_open::SessionOpen::open(
                        None, None, None, None,
                    ),
                )),
                ..Default::default()
            },
            hub,
            lifecycle: None,
            fleet: Arc::new(FakeFleet(lookout)),
            history: None,
            lineage: lineage.map(|lineage| lineage as _),
            wakes: None,
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
        })
    }

    /// A reaction is kept by the engine and told to the Lookout once per
    /// change; it sends nothing, and is refused from anyone but the user.
    #[tokio::test]
    async fn a_reaction_is_kept_and_starts_no_turn() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        // The engine reads transcripts under an account's own folder only.
        let projects = dir.path().join("account/projects");
        std::fs::create_dir_all(projects.join("p"))?;
        claudemon::session::transcript::allow_root(projects.clone());
        let transcript = projects.join("p/lookout-1.jsonl");
        let rows = [
            json!({"type":"user","uuid":"6f0c1f0e-0000-4000-8000-000000000001","timestamp":"2026-12-24T10:00:00Z",
                "message":{"role":"user","content":"Is the build green?"}}),
            json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-24T10:00:04Z",
                "message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Yes, all green."}]}}),
        ];
        std::fs::write(&transcript, "")?;
        let mut opened = engine.client().subscribe_conversations()?;
        reqwest::Client::new()
            .post(format!("http://{}/hook", ready.hook_addr))
            .json(&json!({"event":"SessionStart","session_id":"lookout-1","cwd":dir.path(),"transcript_path":transcript}))
            .send()
            .await?
            .error_for_status()?;
        // The tail opens an empty log, then reads what is written.
        tokio::time::timeout(std::time::Duration::from_secs(5), opened.recv()).await??;
        std::fs::write(&transcript, rows.map(|row| format!("{row}\n")).concat())?;
        let hub = crate::Hub::start(crate::Options::default())?;
        hub.ready().await?;
        let lookout = Arc::new(FakeLookout {
            hold: Arc::new(()),
            delivered: Default::default(),
            reacted: Default::default(),
        });
        let service = sessions(engine.client(), hub.handle(), lookout.clone(), None);
        let (mut read, uri) = (Value::Null, "/sessions/lookout-1/conversation".to_owned());
        for _ in 0..200 {
            read = service.request("GET", uri.clone(), None).await?;
            if read["items"]
                .as_array()
                .is_some_and(|items| items.len() == 2)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(read["items"][1]["message_id"], "msg_1", "{read}");
        let mode = service
            .request("GET", "/sessions/lookout-1".into(), None)
            .await?["mode"]
            .clone();
        let react = |over: Value, user: bool| {
            let mut raw = json!({"sessionId":"lookout-1","messageId":"msg_1","emoji":"👍"});
            for (key, value) in over.as_object().unwrap() {
                raw[key] = value.clone();
            }
            let service = service.clone();
            async move { service.react(parse(raw)?, user).await }
        };
        for (over, user) in [
            (json!({}), false),
            (json!({"callerSessionId":"worker"}), true),
            (json!({"sessionId":"worker"}), true),
            (json!({"messageId":"msg_2"}), true),
            (json!({"messageId":""}), true),
            (json!({"emoji":"🚀"}), true),
            // One's own message.
            (
                json!({"messageId":"6f0c1f0e-0000-4000-8000-000000000001"}),
                true,
            ),
        ] {
            react(over.clone(), user)
                .await
                .expect_err(&over.to_string());
        }
        assert!(lookout.reacted.lock().unwrap().is_empty());
        for (emoji, previous) in [
            (json!("👍"), Value::Null),
            // The same again tells nobody.
            (json!("👍"), json!("👍")),
            (json!("🎉"), json!("👍")),
            (Value::Null, json!("🎉")),
        ] {
            let reply = react(json!({"emoji":emoji}), true).await?;
            assert_eq!(reply, json!({"ok":true,"emoji":emoji,"previous":previous}));
        }
        let told = lookout.reacted.lock().unwrap().clone();
        let changes: Vec<_> = told
            .iter()
            .map(|r| (r.previous.as_deref(), r.emoji.as_deref()))
            .collect();
        assert_eq!(
            changes,
            [
                (None, Some("👍")),
                (Some("👍"), Some("🎉")),
                (Some("🎉"), None)
            ]
        );
        assert_eq!(
            (told[0].text.as_str(), told[0].at),
            ("Yes, all green.", Some(1_798_106_404_000))
        );
        // Nothing was sent, and the session stands as it did.
        assert!(lookout.delivered.lock().unwrap().is_empty());
        let after = service
            .request("GET", "/sessions/lookout-1".into(), None)
            .await?;
        assert_eq!(after["mode"], mode);
        let read = service.request("GET", uri, None).await?;
        assert_eq!(read["items"].as_array().unwrap().len(), 2);
        drop(service);
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_stalled_send_times_out_its_caller_and_still_finishes_its_bookkeeping() -> Result<()>
    {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        // `Sessions` needs an engine client and a hub handle; this send
        // goes through the tracker port (`lineage`), so neither is used.
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        engine.ready().await?;
        let hub = crate::Hub::start(crate::Options::default())?;
        hub.ready().await?;
        let hold = Arc::new(());
        let lookout = Arc::new(FakeLookout {
            hold: hold.clone(),
            delivered: Default::default(),
            reacted: Default::default(),
        });
        let lineage = Arc::new(StalledSend {
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
            sent: Default::default(),
            successor: Default::default(),
        });
        let service = sessions(
            engine.client(),
            hub.handle(),
            lookout.clone(),
            Some(lineage.clone()),
        );
        // The engine and the hub run on threads of their own: only this
        // test's clock stops.
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let params: SendMessage = parse(json!({"sessionId": "lookout-1", "text": "hello"}))?;
        let call = tokio::spawn(service.clone().send(params, false));
        lineage.entered.notified().await;
        let error = call.await?.unwrap_err();
        assert_eq!(error.to_string(), crate::protocol::CALL_TIMED_OUT);
        // (The timer wheel rounds up to the next millisecond.)
        let waited = started.elapsed();
        assert!(
            waited >= DELIVERY_BUDGET
                && waited < DELIVERY_BUDGET + std::time::Duration::from_millis(50),
            "{waited:?}"
        );
        // The caller stopped waiting; the delivery did not stop, and still
        // holds the conversation (a reset waits for it): the test, the fake
        // Lookout and the route each hold one.
        assert!(lookout.delivered.lock().unwrap().is_empty());
        assert_eq!(Arc::strong_count(&hold), 3);
        lineage.release.add_permits(1);
        let_go(&hold, 2).await;
        assert_eq!(
            *lineage.sent.lock().unwrap(),
            vec![("lookout-1".to_owned(), "[digest]\nhello".to_owned())]
        );
        // Marked as seen only now that it went through: the next message
        // is not shown the same digest again.
        assert_eq!(
            *lookout.delivered.lock().unwrap(),
            vec![("lookout-1".to_owned(), 7, "hello".to_owned())]
        );
        // The user's message to a session that does not run may resume it
        // first: its caller waits as long as for a launch.
        lineage.release.forget_permits(1);
        let started = tokio::time::Instant::now();
        let params: SendMessage =
            parse(json!({"sessionId": "lookout-1", "text": "again", "resumePaused": true}))?;
        let call = tokio::spawn(service.clone().send(params, false));
        lineage.entered.notified().await;
        let error = call.await?.unwrap_err();
        assert_eq!(error.to_string(), crate::protocol::CALL_TIMED_OUT);
        assert!(started.elapsed() >= route_budget() + DELIVERY_BUDGET);
        lineage.release.add_permits(1);
        let_go(&hold, 2).await;
        tokio::time::resume();
        // The answer names the session the message went to, not the one a
        // replacement that finished meanwhile would send the next one to.
        lineage.release.forget_permits(1);
        *lineage.successor.lock().unwrap() = "second".into();
        let params: SendMessage =
            parse(json!({"sessionId": "replaced", "text": "hi", "resumePaused": true}))?;
        let call = tokio::spawn(service.clone().send(params, false));
        lineage.entered.notified().await;
        *lineage.successor.lock().unwrap() = "third".into();
        lineage.release.add_permits(1);
        let sent = call.await??;
        assert_eq!(sent["sessionId"], "second", "{sent}");
        assert_eq!(sent["redirected"], true);
        assert_eq!(lineage.sent.lock().unwrap().last().unwrap().0, "second");
        drop(service);
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    /// A session stopped for idleness and since evicted from the engine's
    /// memory is resumed by whoever could wake it before, for as long as the
    /// app runs, from its history row alone; one that was ended, closed while
    /// paused, or a former Lookout conversation by nobody. The resume is
    /// waited for, and the Lookout's conversation held, for as long as the
    /// launch may take.
    #[tokio::test]
    async fn an_evicted_idle_stop_resumes_and_is_held_until_its_launch_is_known() -> Result<()> {
        use crate::services::sessions::service::send::MessageOutcome;
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("state.db");
        let db = claudemon::store::Db::open(&db_path)?;
        let stopped = |id: &str, reason: Option<&str>| {
            let mut state =
                claudemon::session::SessionState::new(id.into(), Some("/work/project".into()));
            state.mode = claudemon::session::SessionMode::Stopped;
            state.stop_reason = reason.map(str::to_owned);
            if id == "opencode" {
                state.provider = workspacer_kernel::Provider::OpenCode;
            }
            let days = if id == "last-run" { 9 } else { 8 };
            state.updated_at -= std::time::Duration::from_secs(days * 24 * 60 * 60);
            let facts = claudemon::store::history::HistoryFacts::from_state(&state);
            db.record_history(&[(facts, true)])
        };
        // Older than the sessions the engine restores: only its row is left.
        stopped("last-run", Some("idle"))?;
        for n in 0..100 {
            stopped(&format!("newer-{n}"), None)?;
        }
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path,
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        let hook = format!("http://{}/hook", ready.hook_addr);
        let (launches, mut launched) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let release = Arc::new(tokio::sync::Notify::new());
        let gate = release.clone();
        // The launches another process on the bus provides.
        let mut options = crate::Options::default();
        options.control_plane_only = true;
        let hub = crate::Hub::start(options)?;
        hub.ready().await?;
        let mut provider = hub.handle().connect().await?;
        provider.recv().await.unwrap();
        provider.send(crate::protocol::Frame {
            methods: vec![methods::LAUNCH_SPAWN.into()],
            ..crate::protocol::Frame::op("register")
        })?;
        provider.recv().await.unwrap();
        tokio::spawn(async move {
            while let Some(call) = provider.recv().await {
                let params = call.params.unwrap_or_default();
                let slow = params["resumeSessionId"] == "lookout-1";
                if params["resumeSessionId"] == "manager" {
                    // This one really runs again.
                    let start = json!({"hook_event_name": "SessionStart",
                        "session_id": "manager", "cwd": "/work/project"});
                    let started = reqwest::Client::new().post(&hook).json(&start).send();
                    started.await.unwrap().error_for_status().unwrap();
                }
                let _ = launches.send(params);
                if slow {
                    gate.notified().await;
                }
                let _ = provider.send(crate::protocol::Frame {
                    id: call.id,
                    result: Some(json!({"messageQueued": true})),
                    ..crate::protocol::Frame::op("result")
                });
            }
        });
        let hold = Arc::new(());
        let lookout = Arc::new(FakeLookout {
            hold: hold.clone(),
            delivered: Default::default(),
            reacted: Default::default(),
        });
        let service = sessions(engine.client(), hub.handle(), lookout.clone(), None);
        let open = service.roster.open.clone().unwrap();
        open.set(json!({"sessionId": "last-run", "open": true}))?;
        for (id, reason) in [
            ("lookout-1", Some("idle")),
            ("manager", Some("idle")),
            ("worker", Some("idle")),
            ("opencode", Some("idle")),
            ("closed", Some("idle")),
            ("former", Some("idle")),
            ("ended", None),
        ] {
            // Seen live by this hub, then stopped, then evicted.
            open.observe(
                &json!({"session_id": id, "mode": "input"}),
                &Default::default(),
            );
            stopped(id, reason)?;
        }
        let send = async |id: &str, from: Option<&str>, typed: bool| {
            service
                .send_message(
                    id,
                    Some("carry on"),
                    Default::default(),
                    from,
                    None,
                    &[],
                    typed,
                )
                .await
        };
        // What the hub last heard of the manager: it stopped.
        service.rows.write().unwrap().insert(
            "manager".into(),
            json!({"sessionId": "manager", "mode": "stopped", "status": "ended"}),
        );
        // The user's own message, an agent's, and the hub's (the queue's).
        for (id, from, typed) in [
            ("manager", None, true),
            ("worker", Some("manager"), false),
            ("worker", None, false),
        ] {
            let sent = send(id, from, typed)
                .await
                .into_result()
                .unwrap_or_else(|error| panic!("{id} was not resumed: {error:#}"));
            assert_eq!(sent, json!({"ok": true, "resumed": true}));
            let launch = launched.recv().await.unwrap();
            assert_eq!(launch["resumeSessionId"], id);
            assert_eq!(launch["cwd"], "/work/project");
            assert_eq!(launch["provider"], "claude");
            assert!(launch["message"].as_str().unwrap().ends_with("carry on"));
        }
        // One the hub cannot start was refused, not perhaps sent.
        let refused = send("opencode", None, true).await;
        let MessageOutcome::Rejected(why) = refused else {
            panic!("{refused:?}");
        };
        assert!(why.to_string().contains("OpenCode is not supported"));
        assert!(launched.try_recv().is_err());
        // Once its resume is answered the session reads as running, without
        // waiting for the engine's update: nothing here listens for it.
        let row = service
            .clone()
            .snapshot(parse(json!({"sessionId": "manager"}))?)
            .await?;
        assert_ne!(row["mode"], "stopped", "{row}");
        service
            .close_agent(&parse(json!({"sessionId": "closed"}))?, true)
            .await?;
        for id in ["ended", "closed", "former"] {
            for (from, typed) in [(None, true), (Some("manager"), false), (None, false)] {
                let MessageOutcome::Rejected(error) = send(id, from, typed).await else {
                    panic!("{id} was not refused")
                };
                assert_eq!(
                    workspacer_kernel::Refusal::of(error.as_ref()).map(|r| r.code.as_str()),
                    Some(workspacer_kernel::refusal::GONE)
                );
            }
        }
        // One stopped before this engine started, however: only the user's.
        assert!(matches!(
            send("last-run", Some("manager"), false).await,
            MessageOutcome::Rejected(_)
        ));
        assert!(launched.try_recv().is_err(), "nothing else was launched");
        assert!(matches!(
            send("last-run", None, true).await,
            MessageOutcome::Delivered(_)
        ));
        assert_eq!(
            launched.recv().await.unwrap()["resumeSessionId"],
            "last-run"
        );

        // The paused Lookout, whose launch takes nearly all it may.
        let params: SendMessage =
            parse(json!({"sessionId": "lookout-1", "text": "hello", "resumePaused": true}))?;
        let call = tokio::spawn(service.clone().send(params, false));
        launched.recv().await.unwrap();
        tokio::time::pause();
        tokio::time::sleep(std::time::Duration::from_secs(350)).await;
        assert!(!call.is_finished(), "gave up on the launch");
        assert_eq!(Arc::strong_count(&hold), 3, "still held");
        assert!(lookout.delivered.lock().unwrap().is_empty());
        tokio::time::resume();
        release.notify_one();
        let sent = call.await??;
        assert_eq!(sent["resumed"], true, "{sent}");
        let_go(&hold, 2).await;
        assert_eq!(lookout.delivered.lock().unwrap().len(), 1);
        drop(service);
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    #[test]
    fn a_redirected_send_names_its_fresh_conversation_even_when_its_outcome_is_unknown() {
        // Answered: the client follows the fresh conversation.
        let sent = where_it_went(Ok(json!({"ok": true})), Some("lookout-2")).unwrap();
        assert_eq!(
            sent,
            json!({"ok": true, "sessionId": "lookout-2", "redirected": true})
        );
        // Not redirected: the answer as it came.
        assert_eq!(
            where_it_went(Ok(json!({"ok": true})), None).unwrap(),
            json!({"ok": true})
        );
        // Timed out after the route: still the hub's wording (clients read
        // "outcome is unknown" as "may have been sent"), and where to look.
        let timed_out = where_it_went(
            Err(anyhow!(crate::protocol::CALL_TIMED_OUT)),
            Some("lookout-2"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            timed_out.starts_with(crate::protocol::CALL_TIMED_OUT),
            "{timed_out}"
        );
        assert!(timed_out.contains("outcome is unknown"), "{timed_out}");
        assert!(
            timed_out.ends_with("fresh conversation lookout-2"),
            "{timed_out}"
        );
        // A definite failure sent nothing there; and an unknown outcome
        // without a route has nothing to add.
        assert_eq!(
            where_it_went(Err(anyhow!("session not found")), Some("lookout-2"))
                .unwrap_err()
                .to_string(),
            "session not found"
        );
        assert_eq!(
            where_it_went(Err(anyhow!(crate::protocol::CALL_TIMED_OUT)), None)
                .unwrap_err()
                .to_string(),
            crate::protocol::CALL_TIMED_OUT
        );
    }

    #[test]
    fn a_stamped_agent_caller_is_named_in_its_message() {
        // The facade stamps the agent's session: its message carries a
        // sender header even without fromSessionId.
        assert_eq!(agent_caller(Some("worker-1")), Some("worker-1"));
        assert_eq!(agent_caller(Some("  worker-1 ")), Some("worker-1"));
        // Blank, a hub delivery marker (a Peer's tell is labelled already)
        // or something that is not a session id: no header.
        for none in [
            None,
            Some(""),
            Some("  "),
            Some("lookout.tell"),
            Some("a/b"),
        ] {
            assert_eq!(agent_caller(none), None, "{none:?}");
        }
    }

    #[test]
    fn signal_results_carry_the_interrupt_receipt_in_camel_case() {
        assert_eq!(
            signal_result(&json!({"ok":true,"signal":"SIGTERM"})),
            json!({"ok":true})
        );
        assert_eq!(
            signal_result(
                &json!({"ok":true,"interrupt":{"supported":true,"still_queued":["u1"],"cancelled":[]}})
            ),
            json!({"ok":true,"interrupt":{"supported":true,"stillQueued":["u1"],"cancelled":[]}})
        );
        assert_eq!(
            signal_result(&json!({"ok":true,"interrupt":null,"interrupt_error":"no"})),
            json!({"ok":true,"interrupt":null,"interruptError":"no"})
        );
    }

    #[test]
    fn task_ids_are_one_plain_segment() {
        assert_eq!(
            task(json!({"taskId":"bgznz35pp"})).segment().unwrap(),
            "bgznz35pp"
        );
        for bad in [
            json!({}),
            json!({"taskId":""}),
            json!({"taskId":"../x"}),
            json!({"taskId":"a/b"}),
            json!({"taskId":"a.b"}),
            json!({"taskId":7}),
            json!({"taskId":"a".repeat(65)}),
        ] {
            assert!(task(bad.clone()).segment().is_err(), "{bad}");
        }
    }

    #[test]
    fn forwards_offset_and_max() {
        let query = |params| task(params).output_query();
        assert_eq!(query(json!({})), "");
        assert_eq!(query(json!({"offset":0})), "?offset=0");
        assert_eq!(
            query(json!({"offset":9,"maxBytes":4096})),
            "?offset=9&max=4096"
        );
        assert_eq!(query(json!({"maxBytes":0})), "");
        assert_eq!(
            query(json!({"source":"redirect","offset":4})),
            "?source=redirect&offset=4"
        );
        assert_eq!(query(json!({"source":"task"})), "");
    }

    #[test]
    fn forwards_since_and_limit() {
        let conversation_query =
            |params: &Value| parse::<Conversation>(params.clone()).unwrap().query();
        assert_eq!(conversation_query(&json!({})), "");
        assert_eq!(conversation_query(&json!({"sinceSeq":4})), "?since=4");
        assert_eq!(conversation_query(&json!({"limit":200})), "?limit=200");
        assert_eq!(
            conversation_query(&json!({"sinceSeq":4,"limit":200})),
            "?since=4&limit=200"
        );
        assert_eq!(conversation_query(&json!({"limit":0})), "");
        assert_eq!(
            conversation_query(&json!({"limit":200,"resultChars":4000})),
            "?limit=200&result_chars=4000"
        );
        assert_eq!(conversation_query(&json!({"resultChars":0})), "");
        assert_eq!(
            conversation_query(&json!({"beforeSeq":41,"limit":200,"resultChars":4000})),
            "?limit=200&before=41&result_chars=4000"
        );
        assert_eq!(
            conversation_query(&json!({"limit":200,"resultChars":1,"inputChars":300})),
            "?limit=200&result_chars=1&input_chars=300"
        );
        assert_eq!(
            conversation_query(&json!({"resultChars":32768,"clip":"end"})),
            "?result_chars=32768&clip=end"
        );
        assert_eq!(conversation_query(&json!({"clip":"start"})), "?clip=start");
        // Only the two spellings reach the engine's query string.
        assert_eq!(conversation_query(&json!({"clip":"end&limit=1"})), "");
        assert_eq!(conversation_query(&json!({"clip":7})), "");
        let uuid = "0a1b2c3d-0000-4000-8000-00000000000f";
        assert_eq!(
            conversation_query(&json!({"limit":5,"messageUuid":uuid})),
            format!("?limit=5&message={uuid}")
        );
        assert_eq!(conversation_query(&json!({"messageUuid":"a&limit=1"})), "");
    }
}
