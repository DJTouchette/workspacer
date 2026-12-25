//! The control protocol: parking `can_use_tool` requests (approvals,
//! questions, elicitations) and building the answers the CLI expects.

use std::collections::VecDeque;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::*;
use crate::providers::elicitation::{self, ElicitationForm, ElicitationReply};
use crate::providers::{apply_updates, set_mode, AgentUpdate, UsageAcc};
use crate::session::conversation::ConversationItem;
use crate::session::state::{Pending, PendingOwner, PendingQuestion, PendingWrite, SessionMode};
use crate::session::store::{
    ManagedAnswer, ManagedDecision, ManagedPermissionSwitch, ManagedTaskStop,
};
use crate::session::{ConversationStore, SessionStore};

// ── Control protocol ─────────────────────────────────────────────────────────

/// What a parked control request is: it picks the card and the answer.
#[derive(Debug)]
pub(super) enum ParkedKind {
    /// A `can_use_tool` permission request: answered by `/approve`.
    Approval,
    /// `can_use_tool` for AskUserQuestion: answered by `/answer` as an
    /// `allow` whose `updatedInput` carries the chosen `answers`.
    Question,
    /// An MCP elicitation (`control_request {subtype:"elicitation"}`) on the
    /// question card: answered by `/answer` as `{action, content}`.
    Elicitation(ElicitationForm),
}

/// A control request the CLI is blocked on while the user decides. ONE FIFO
/// holds approvals, questions and elicitations, as the CLI's own UI queues
/// its dialogs: the store's pending slot is a single card, so only the head
/// is ever shown, an answer applies only to the head (and only when it names
/// the head's `pending_id`, if it names one), and nothing is answered
/// behind the user's back — answering the head surfaces the next.
#[derive(Debug)]
pub(super) struct ParkedCanUse {
    pub(super) request_id: Value,
    /// The tool's input (an allow must echo `updatedInput`; an
    /// AskUserQuestion answer is the input plus the chosen `answers`).
    pub(super) input: Value,
    /// The card shown while this request is the head. Its `raw.pending_id`
    /// is [`pending_id`] of `request_id`.
    pub(super) card: Pending,
    pub(super) kind: ParkedKind,
}

impl ParkedCanUse {
    pub(super) fn raw(&self) -> &Value {
        match &self.card {
            Pending::Approval { raw, .. } | Pending::Question { raw, .. } => raw,
        }
    }
}

/// The card id clients echo back (`requestId` on `/approve` and `/answer`):
/// the CLI's control `request_id` as a string.
pub(super) fn pending_id(request_id: &Value) -> String {
    request_id
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| request_id.to_string())
}

/// When this driver life's CLI started, for the `provider_initialized`
/// spawn-timing line: a pre-warmed CLI (see [`super::warm`]) started when it
/// was pre-warmed, before any message, so its span runs from the pre-warm.
#[derive(Debug, Clone, Copy)]
pub(super) struct Startup {
    pub(super) started: std::time::Instant,
    pub(super) prewarmed: bool,
}

impl From<std::time::Instant> for Startup {
    fn from(started: std::time::Instant) -> Self {
        Self {
            started,
            prewarmed: false,
        }
    }
}

/// What we're waiting on for a control request *we* sent to the CLI.
#[derive(Debug)]
pub(super) enum PendingControl {
    Initialize(Startup),
    Interrupt,
    SetModel {
        model: String,
        ack: Option<SwitchAck>,
    },
    /// `apply_flag_settings {effortLevel}` — the live effort switch.
    SetEffort {
        effort: String,
        ack: Option<SwitchAck>,
    },
    SetPermissionMode(ManagedPermissionSwitch),
    /// `stop_task` — the CLI's own per-task stop (the control its task UI's
    /// `x` sends). Verified on CLI 2.1.286: the task's `task_updated
    /// {status: killed}` + `task_notification {status: stopped}` land before
    /// the empty success response.
    StopTask(ManagedTaskStop),
    /// `rewind_files` — answered with the CLI's `RewindFilesResult`, or its
    /// error (observed live on CLI 2.1.299: a dry run with no checkpoint is a
    /// SUCCESS `{canRewind: false, error}`, a real one is a control error).
    RewindFiles(tokio::sync::oneshot::Sender<Result<Value, String>>),
}

/// `{"type":"control_response","response":{"subtype":"success","request_id":…,
/// "response":{…}}}` — the answer shape the CLI expects for its
/// `control_request`s (verified on the wire).
pub(super) fn control_success(request_id: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response }
    })
}

pub(super) fn control_error(request_id: &Value, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": error }
    })
}

/// Answer a parked `AskUserQuestion` the way the CLI's own picker does
/// (verified: allow with `updatedInput = {…input, answers: {question →
/// chosen label}}` yields the `Your questions have been answered: …`
/// tool_result). Numeric answers are 1-indexed option picks (mapped to the
/// option's label); anything else passes through as free text — the tool
/// accepts custom answers ("Other").
pub(super) fn answered_input(input: &Value, ans: &ManagedAnswer) -> Value {
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Numeric-guess resolution: a 1-indexed option number maps to its label;
    // anything else passes through as free text. This is the legacy behavior
    // the TUI and older clients depend on (they only send bare `answers`).
    let resolve = |q: &Value, raw: &str| -> String {
        if let Ok(n) = raw.trim().parse::<usize>() {
            if let Some(label) = q
                .get("options")
                .and_then(Value::as_array)
                .filter(|opts| n >= 1 && n <= opts.len())
                .and_then(|opts| opts[n - 1].get("label"))
                .and_then(Value::as_str)
            {
                return label.to_string();
            }
        }
        raw.to_string()
    };
    let mut answers = serde_json::Map::new();
    let mut record = |q: &Value, value: String| {
        if let Some(question) = q.get("question").and_then(Value::as_str) {
            answers.insert(question.to_string(), Value::String(value));
        }
    };
    if let Some(list) = &ans.answers {
        // When the client tags each answer's kind (index-aligned with
        // `answers`), honor it exactly: `"text"` is a literal free-text answer
        // that must NOT be numerically remapped even if it parses as an option
        // index (e.g. a user literally typing "3"); `"option"` keeps the
        // digit→label mapping. A missing/short/empty kinds array falls back to
        // the numeric-guess heuristic per entry, so bare `answers` from the TUI
        // behave exactly as before.
        let kinds = ans.answer_kinds.as_ref();
        for (i, (q, raw)) in questions.iter().zip(list).enumerate() {
            let value = match kinds.and_then(|k| k.get(i)).map(String::as_str) {
                Some("text") => raw.clone(),
                _ => resolve(q, raw),
            };
            record(q, value);
        }
    } else if let Some(first) = questions.first() {
        // Single-question fast-path keeps distinct `option`/`text` fields, so
        // it never needs kind tags.
        if let Some(opt) = ans.option {
            let s = opt.to_string();
            record(first, resolve(first, &s));
        } else if let Some(text) = &ans.text {
            record(first, resolve(first, text));
        }
    }
    let mut out = input.clone();
    out["answers"] = Value::Object(answers);
    out
}

/// The questions inside an AskUserQuestion input, parsed with the same serde
/// shape the hook path uses (`SessionState::apply`), so both transports
/// surface an identical `Pending::Question`.
pub(super) fn questions_from(input: &Value) -> Vec<PendingQuestion> {
    input
        .get("questions")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<PendingQuestion>>(v).ok())
        .unwrap_or_default()
}

/// A `Pending::Approval` raw payload in the same shape hook approvals carry
/// (`tool_name` / `tool_input` / …) so the GUI's existing approval card
/// renders stream approvals identically, plus the card id (`pending_id`) and
/// the "Always allow" choices (`always_options`, see [`always_options`]).
pub(super) fn approval_raw(request: &Value, pending_id: &str) -> Value {
    json!({
        "tool_name": request.get("tool_name").cloned().unwrap_or(Value::Null),
        "tool_input": request.get("input").cloned().unwrap_or(Value::Null),
        "tool_use_id": request.get("tool_use_id").cloned().unwrap_or(Value::Null),
        "description": request.get("description").cloned().unwrap_or(Value::Null),
        "permission_suggestions": request.get("permission_suggestions").cloned().unwrap_or(Value::Null),
        "suppress_always_allow_rule": request.get("suppress_always_allow_rule").cloned().unwrap_or(Value::Null),
        "pending_id": pending_id,
        "always_options": always_options(request, pending_id),
    })
}

/// The `permission_suggestions` (CLI `PermissionUpdate`s) an "Always allow"
/// may offer, each rewritten to `destination:"session"` so it never writes a
/// settings file behind the user's back. An allow-list:
///
/// * `addRules` with `behavior:"allow"` and at least one rule;
/// * `setMode` to `acceptEdits` only — never `auto`, `dontAsk`,
///   `bypassPermissions` or `plan`;
/// * `addDirectories` with at least one directory.
///
/// `replaceRules` is dropped (it can wipe earlier session grants under an
/// innocent "Always allow X" label), as are removals and deny/ask rules. A
/// request flagged `suppress_always_allow_rule` (the CLI: "hosts … should
/// omit any persistent-rule affordance") offers nothing.
pub(super) fn session_permission_updates(request: &Value) -> Vec<Value> {
    if request
        .get("suppress_always_allow_rule")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Vec::new();
    }
    request
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|u| match u.get("type").and_then(Value::as_str) {
            Some("addRules") => {
                u.get("behavior").and_then(Value::as_str) == Some("allow")
                    && u.get("rules")
                        .and_then(Value::as_array)
                        .is_some_and(|r| !r.is_empty())
            }
            Some("setMode") => u.get("mode").and_then(Value::as_str) == Some("acceptEdits"),
            Some("addDirectories") => u
                .get("directories")
                .and_then(Value::as_array)
                .is_some_and(|d| !d.is_empty()),
            _ => false,
        })
        .map(|u| {
            let mut u = u.clone();
            u["destination"] = json!("session");
            u
        })
        .collect()
}

/// The card's "Always allow" choices: one `{id, label, scope:"session",
/// kind}` per [`session_permission_updates`] entry, index-aligned with it.
/// `id` is `<pending_id>:<index>` — unique to this request, so a stale card
/// can never name another request's option. `kind` is the update's `type`.
pub(super) fn always_options(request: &Value, pending_id: &str) -> Value {
    let options: Vec<Value> = session_permission_updates(request)
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let kind = u.get("type").and_then(Value::as_str).unwrap_or("");
            let label = match kind {
                "setMode" => "Allow all edits this session".to_string(),
                "addDirectories" => format!(
                    "Always allow access to {} this session",
                    u["directories"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => format!(
                    "Always allow {} this session",
                    u["rules"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| {
                            let tool = r.get("toolName").and_then(Value::as_str)?;
                            Some(match r.get("ruleContent").and_then(Value::as_str) {
                                Some(content) if !content.is_empty() => {
                                    format!("{tool}({content})")
                                }
                                _ => tool.to_string(),
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            json!({ "id": format!("{pending_id}:{i}"), "label": label, "scope": "session", "kind": kind })
        })
        .collect();
    Value::Array(options)
}

/// The `can_use_tool` answer for the parked approval at the queue head, or
/// `None` when the decision names an always option this card does not offer
/// (a stale card — the decision is dropped, never widened or narrowed).
///
/// A plain yes (including the legacy `decision:"always"`) is a plain allow.
/// An always option adds exactly that ONE session-scoped update as
/// `updatedPermissions` and classifies the decision `user_permanent` (the
/// CLI's telemetry vocabulary for an always-allow).
pub(super) fn approval_response(
    parked: &ParkedCanUse,
    decision: &ManagedDecision,
) -> Option<Value> {
    if !decision.approve {
        return Some(
            json!({ "behavior": "deny", "message": deny_message(decision.note.clone()), "interrupt": false }),
        );
    }
    let mut response = json!({ "behavior": "allow", "updatedInput": parked.input });
    if let Some(option) = &decision.always_option {
        let raw = parked.raw();
        let index = raw["always_options"]
            .as_array()?
            .iter()
            .position(|o| o.get("id").and_then(Value::as_str) == Some(option.as_str()))?;
        let request = json!({
            "permission_suggestions": raw["permission_suggestions"],
            "suppress_always_allow_rule": raw["suppress_always_allow_rule"],
        });
        let update = session_permission_updates(&request)
            .into_iter()
            .nth(index)?;
        response["updatedPermissions"] = json!([update]);
        response["decisionClassification"] = json!("user_permanent");
    }
    Some(response)
}

/// Show the queue head as the session's card, or — when nothing is parked —
/// release the card (the turn resumes).
pub(super) fn surface_head(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &VecDeque<ParkedCanUse>,
) {
    match parked.front() {
        Some(head) => {
            let mode = match head.card {
                Pending::Approval { .. } => SessionMode::Approval,
                Pending::Question { .. } => SessionMode::Question,
            };
            set_mode(
                store,
                session_id,
                mode,
                PendingWrite::Park(PendingOwner::Primary, head.card.clone()),
                cur_mode,
            );
        }
        None => set_mode(
            store,
            session_id,
            SessionMode::Responding,
            PendingWrite::Resolve(PendingOwner::Primary),
            cur_mode,
        ),
    }
}

/// Queue a control request; it is shown at once only when it is the head.
pub(super) fn park(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &mut VecDeque<ParkedCanUse>,
    request: ParkedCanUse,
) {
    parked.push_back(request);
    if parked.len() == 1 {
        surface_head(store, session_id, cur_mode, parked);
    }
}

/// Whether an answer naming `named` (a `pending_id`) may answer `head`.
pub(super) fn names_head(named: Option<&str>, head: &ParkedCanUse) -> bool {
    named.is_none_or(|n| n == pending_id(&head.request_id))
}

/// Answer the head approval with the user's decision, then surface the next
/// parked request (of any kind) or release the card. A decision is dropped
/// when the head is not an approval, names another card, or names an always
/// option the head does not offer.
pub(super) fn resolve_approval(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    parked: &mut VecDeque<ParkedCanUse>,
    decision: &ManagedDecision,
) -> bool {
    let Some(head) = parked.front() else {
        tracing::debug!(session = %session_id, "claude stream: decision with nothing parked — dropped");
        return false;
    };
    if !matches!(head.kind, ParkedKind::Approval)
        || !names_head(decision.request_id.as_deref(), head)
    {
        tracing::debug!(session = %session_id, "claude stream: decision for a card that is not the head — dropped");
        return false;
    }
    let Some(response) = approval_response(head, decision) else {
        tracing::debug!(session = %session_id, "claude stream: always option the head does not offer — dropped");
        return false;
    };
    let _ = out_tx.send(control_success(&head.request_id, response));
    parked.pop_front();
    surface_head(store, session_id, cur_mode, parked);
    true
}

/// Answer the head question / elicitation with the user's choices, then
/// surface the next parked request or release the card. Dropped when the head
/// is not a question or the answer names another card.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_question(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    parked: &mut VecDeque<ParkedCanUse>,
    ans: &ManagedAnswer,
) -> bool {
    let Some(head) = parked.front() else {
        return false;
    };
    if matches!(head.kind, ParkedKind::Approval) || !names_head(ans.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "claude stream: answer for a card that is not the head — dropped");
        return false;
    }
    let mut notice = None;
    let response = match &head.kind {
        ParkedKind::Elicitation(form) => {
            let reply = elicitation::reply(form, ans);
            if let ElicitationReply::Invalid(why) = &reply {
                notice = Some(elicitation::invalid_answer_notice(why));
            }
            reply.result()
        }
        _ => json!({ "behavior": "allow", "updatedInput": answered_input(&head.input, ans) }),
    };
    let _ = out_tx.send(control_success(&head.request_id, response));
    parked.pop_front();
    surface_head(store, session_id, cur_mode, parked);
    if let Some(notice) = notice {
        apply_updates(
            store,
            conv,
            session_id,
            vec![AgentUpdate::Notice(notice)],
            cur_mode,
            acc,
        );
    }
    true
}

/// If the user's sent text invokes a slash command the CLI reported at init
/// (`/name [args…]`), build the `SlashCommand` conversation item — the same
/// one the transcript tailer emits for the CLI's echo row (clients dedup the
/// pair). Text naming no known command is literal prose to the CLI, so it
/// stays a plain user message. Before init reports capabilities the CLI's
/// command catalog decides; with neither we can't tell, and conservatively
/// treat everything as prose.
pub(super) fn slash_command_send_item(text: &str, acc: &UsageAcc) -> Option<ConversationItem> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    if name.is_empty() {
        return None;
    }
    // The init frame's names, else (before the first turn's init) the
    // command catalog's.
    let known = match acc.capabilities.as_ref().and_then(|c| c.inventory.as_ref()) {
        Some(inventory) => inventory
            .slash_commands
            .iter()
            .any(|c| c.trim_start_matches('/') == name),
        None => acc.command_catalog.iter().any(|c| c.name == name),
    };
    known.then(|| ConversationItem::SlashCommand {
        name: name.to_string(),
        args: (!args.is_empty()).then(|| args.to_string()),
        timestamp: crate::providers::updates::now_rfc3339(),
    })
}

/// Short human summary for an approval card (command text for Bash, the
/// tool's own description otherwise).
pub(super) fn approval_summary(request: &Value) -> Option<String> {
    let input = request.get("input");
    input
        .and_then(|i| i.get("command"))
        .and_then(Value::as_str)
        .or_else(|| request.get("description").and_then(Value::as_str))
        .or_else(|| {
            input
                .and_then(|i| i.get("file_path"))
                .and_then(Value::as_str)
        })
        // Code Mode's script tool (`REPL {code, description}`).
        .or_else(|| {
            input
                .and_then(|i| i.get("description"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    #[test]
    fn answered_input_maps_options_and_free_text() {
        let input = json!({ "questions": [
            { "question": "Pick a color", "options": [ { "label": "Red" }, { "label": "Blue" } ] },
            { "question": "Name it", "options": [] }
        ]});
        // 1-indexed option pick resolves to the option label; free text
        // passes through (verified answered shape: `answers: {question → label}`).
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: None,
                answers: Some(vec!["2".into(), "sparkles".into()]),
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Blue");
        assert_eq!(out["answers"]["Name it"], "sparkles");
        // The original questions are preserved (updatedInput must satisfy the
        // tool's input schema).
        assert_eq!(out["questions"], input["questions"]);

        // Single `option` answers the first (or only) question.
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: Some(1),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Red");

        // Free `text` likewise.
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: Some("Chartreuse".into()),
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Chartreuse");
    }

    #[test]
    fn answered_input_honors_answer_kinds_for_numeric_free_text() {
        // A multi-question set where q1 has ≥3 options, so the free-text answer
        // "3" is ALSO a valid option index. With `answer_kinds = [text, option]`
        // the literal "3" must stay "3" (kind=text, no remap) while q2's "2"
        // still resolves to its label (kind=option).
        let input = json!({ "questions": [
            { "question": "Lucky number?",
              "options": [ { "label": "One" }, { "label": "Two" }, { "label": "Three" } ] },
            { "question": "Pick a color",
              "options": [ { "label": "Red" }, { "label": "Blue" } ] }
        ]});
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: None,
                answers: Some(vec!["3".into(), "2".into()]),
                answer_kinds: Some(vec!["text".into(), "option".into()]),
                request_id: None,
            },
        );
        // kind=text → literal, NOT options[2].label ("Three").
        assert_eq!(out["answers"]["Lucky number?"], "3");
        // kind=option → digit→label mapping still applies.
        assert_eq!(out["answers"]["Pick a color"], "Blue");
    }

    #[test]
    fn approval_raw_matches_hook_shape() {
        let request = json!({ "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "rm -rf build" }, "tool_use_id": "tu1",
            "permission_suggestions": [ { "type": "setMode", "mode": "acceptEdits" } ] });
        let raw = approval_raw(&request, "cli-1");
        assert_eq!(raw["tool_name"], "Bash");
        assert_eq!(raw["tool_input"]["command"], "rm -rf build");
        assert_eq!(raw["pending_id"], "cli-1");
        assert_eq!(approval_summary(&request).as_deref(), Some("rm -rf build"));
        // A Code Mode script (`ask` on REPL) shows its own description.
        let script = json!({ "subtype": "can_use_tool", "tool_name": "REPL",
            "input": { "code": "await edit(f, a, b)", "description": "Bump the retry limit" } });
        assert_eq!(
            approval_summary(&script).as_deref(),
            Some("Bump the retry limit")
        );
    }

    #[test]
    fn always_options_are_an_allow_list_one_per_suggestion() {
        let raw = approval_raw(&bash_request(), "cli-1");
        // replaceRules, deny rules, removals and every mode but acceptEdits
        // (auto, dontAsk, bypassPermissions, plan) are never offered.
        assert_eq!(
            raw["always_options"],
            json!([
                { "id": "cli-1:0", "label": "Always allow Bash(npm test:*) this session", "scope": "session", "kind": "addRules" },
                { "id": "cli-1:1", "label": "Allow all edits this session", "scope": "session", "kind": "setMode" },
                { "id": "cli-1:2", "label": "Always allow access to /tmp/x this session", "scope": "session", "kind": "addDirectories" }
            ])
        );
        // No suggestions → no options (the card shows no "always" choice).
        let bare = approval_raw(&json!({ "tool_name": "Bash", "input": {} }), "cli-2");
        assert_eq!(bare["always_options"], json!([]));
        // The CLI says this ask must not offer a persistent rule: nothing.
        let mut suppressed = bash_request();
        suppressed["suppress_always_allow_rule"] = json!(true);
        assert_eq!(
            approval_raw(&suppressed, "cli-3")["always_options"],
            json!([])
        );
    }

    fn parked_approval(request: &Value, id: &str) -> ParkedCanUse {
        ParkedCanUse {
            request_id: json!(id),
            input: request["input"].clone(),
            card: Pending::Approval {
                tool: Some("Bash".into()),
                summary: None,
                raw: approval_raw(request, id),
            },
            kind: ParkedKind::Approval,
        }
    }

    #[test]
    fn an_always_option_grants_exactly_that_one_update() {
        let parked = parked_approval(&bash_request(), "cli-1");
        assert_eq!(
            approval_response(&parked, &decide(true, Some("cli-1:0"))),
            Some(json!({
                "behavior": "allow",
                "updatedInput": { "command": "npm test" },
                "updatedPermissions": [
                    { "type": "addRules", "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
                      "behavior": "allow", "destination": "session" }
                ],
                "decisionClassification": "user_permanent"
            }))
        );
        assert_eq!(
            approval_response(&parked, &decide(true, Some("cli-1:1"))).unwrap()
                ["updatedPermissions"],
            json!([{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }])
        );
        // A plain yes — and so the legacy `decision:"always"` — is a plain allow.
        assert_eq!(
            approval_response(&parked, &decide(true, None)),
            Some(json!({ "behavior": "allow", "updatedInput": { "command": "npm test" } }))
        );
        // An option this card does not offer (another request's, an index
        // past the end) is refused outright, never widened or narrowed.
        for stale in ["cli-0:0", "cli-1:3", "cli-1", ""] {
            assert_eq!(
                approval_response(&parked, &decide(true, Some(stale))),
                None,
                "{stale:?}"
            );
        }
        // Deny keeps its note.
        let deny = ManagedDecision {
            note: Some("not now".into()),
            ..decide(false, None)
        };
        assert_eq!(
            approval_response(&parked, &deny).unwrap()["message"],
            "The user denied this tool use and said: not now"
        );
    }
}
