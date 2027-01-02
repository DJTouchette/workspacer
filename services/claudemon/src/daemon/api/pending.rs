//! Pending-card routes: approve / decide / gate / answer, bound to the card
//! on screen (stale-card refusal).

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::protocol::WrapperMessage;
use crate::session::conversation::{ConversationStore, Decision};
use crate::session::{SessionMode, SessionStore};
use crate::store::Db;

/// Keep a decision the engine just accepted: in the live conversation, and in
/// the store so a replayed one shows it too.
fn keep(conv: &ConversationStore, db: &Db, id: &str, decision: Option<Decision>) {
    if let Some(kept) = decision.and_then(|decision| conv.record_decision(id, decision)) {
        db.record_decision(id, &kept);
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ApprovePayload {
    /// `"yes"` → `{decision:"approve"}`, `"no"` → `{decision:"block"}`.
    /// `"always"` is the legacy "Allow all" button shipped clients send for
    /// every approval: it is exactly `"yes"` (hooks have no "remember this"
    /// channel, and a managed session gets a plain approve). It never grants
    /// anything beyond the one request — see `alwaysOption`.
    pub(super) decision: Option<String>,
    /// Optional reason returned to Claude with a block (shows up in the
    /// assistant's context as "the tool was blocked because ...").
    pub(super) reason: Option<String>,
    /// With `decision:"yes"`: the `id` of the `raw.always_options` entry the
    /// user picked ("Always allow …"). The driver grants exactly that option
    /// for the session. Refused (409) unless the card on screen offers it.
    #[serde(default, rename = "alwaysOption")]
    pub(super) always_option: Option<String>,
    /// The `raw.pending_id` of the card the user decided. Refused (409) when
    /// another card is on screen now; omitted by older clients.
    #[serde(default, rename = "requestId")]
    pub(super) request_id: Option<String>,
}

/// The `raw.pending_id` of a pending card (see the drivers' `pending_id`).
pub(super) fn pending_id_of(pending: Option<&crate::session::Pending>) -> Option<&str> {
    match pending? {
        crate::session::Pending::Approval { raw, .. }
        | crate::session::Pending::Question { raw, .. } => {
            raw.get("pending_id").and_then(Value::as_str)
        }
    }
}

/// A 409 for a decision or answer aimed at a card that is no longer shown.
pub(super) fn stale_card(expected: Option<&str>, got: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "that card is no longer the one awaiting the user",
            "requestId": got,
            "current": expected,
        })),
    )
        .into_response()
}

pub(super) async fn post_approve(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(payload): Json<ApprovePayload>,
) -> impl IntoResponse {
    let Some(state) = store.get(&id) else {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    };
    if state.mode != SessionMode::Approval {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "session is not awaiting approval",
                "mode": state.mode,
                "expected": "approval",
            })),
        )
            .into_response();
    }
    let shown = pending_id_of(state.pending());
    if let Some(got) = payload.request_id.as_deref() {
        if shown != Some(got) {
            return stale_card(shown, got);
        }
    }
    if let Some(option) = payload.always_option.as_deref() {
        if payload.decision.as_deref() != Some("yes") {
            return (
                StatusCode::BAD_REQUEST,
                "`alwaysOption` goes with `decision: \"yes\"`",
            )
                .into_response();
        }
        // The explicit grant is new: every client that sends it can send the
        // card it was offered on, so it must.
        if payload.request_id.as_deref().is_none_or(str::is_empty) {
            return (
                StatusCode::BAD_REQUEST,
                "`alwaysOption` requires the card's `requestId`",
            )
                .into_response();
        }
        let offered = match state.pending() {
            Some(crate::session::Pending::Approval { raw, .. }) => raw
                .get("always_options")
                .and_then(Value::as_array)
                .is_some_and(|o| {
                    o.iter()
                        .any(|o| o.get("id").and_then(Value::as_str) == Some(option))
                }),
            _ => false,
        };
        if !offered {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "the card on screen does not offer that always option",
                    "alwaysOption": option,
                    "current": shown,
                })),
            )
                .into_response();
        }
    }
    let hook_decision = match payload.decision.as_deref() {
        Some("yes") | Some("always") => json!({"decision": "approve"}),
        Some("no") => {
            let mut obj = json!({"decision": "block"});
            if let Some(reason) = payload.reason.as_deref() {
                obj["reason"] = json!(reason);
            }
            obj
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "expected `decision` (yes|no|always)",
            )
                .into_response();
        }
    };
    // Managed (adapter-driven) sessions don't use Claude's parked-hook gateway —
    // route the decision to the provider adapter, which forwards it to the
    // agent's own approval API.
    let approve = matches!(payload.decision.as_deref(), Some("yes") | Some("always"));
    // Everything the driver needs rides in the one decision message, bound
    // to the card it answers — no per-session side channel another client's
    // decision could consume.
    let decision = crate::session::ManagedDecision {
        approve,
        always_option: payload.always_option.clone().filter(|_| approve),
        note: payload
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !approve && !r.is_empty())
            .map(|r| r.chars().take(4000).collect()),
        request_id: payload
            .request_id
            .clone()
            .or_else(|| shown.map(str::to_owned)),
    };
    // Read off the card before the driver can take it down.
    let decided = state
        .pending()
        .and_then(|card| Decision::of_approval(card, &decision));
    if store.submit_managed_decision(&id, decision) {
        keep(&conv, &db, &id, decided);
        return Json(json!({ "ok": true, "managed": true, "approve": approve })).into_response();
    }
    if !store.resolve_decision(&id, hook_decision.clone()) {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "no parked decision to resolve",
                "hint": "enable the gate first: POST /sessions/:id/gate {\"on\":true}",
            })),
        )
            .into_response();
    }
    keep(&conv, &db, &id, decided);
    Json(json!({ "ok": true, "decision": hook_decision })).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct DecidePayload {
    /// Raw hook decision body returned to Claude Code verbatim, e.g.
    /// `{"decision":"approve"}` or `{"continue":false,"reason":"..."}`.
    /// Bypasses /approve's opinionated mapping for callers that need
    /// fine-grained control.
    pub(super) body: Value,
}

pub(super) async fn post_decide(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<DecidePayload>,
) -> impl IntoResponse {
    if !store.resolve_decision(&id, payload.body.clone()) {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "no parked decision to resolve",
                "hint": "the gate must be on for this session AND a PreToolUse hook must have arrived",
            })),
        )
            .into_response();
    }
    Json(json!({ "ok": true, "body": payload.body })).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct GatePayload {
    pub(super) on: bool,
}

pub(super) async fn post_gate(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<GatePayload>,
) -> impl IntoResponse {
    if store.get(&id).is_none() {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    }
    store.set_gate(&id, payload.on);
    Json(json!({
        "ok": true,
        "session_id": id,
        "gate_enabled": payload.on,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct AnswerPayload {
    /// 1-indexed option for the current (or only) question.
    pub(super) option: Option<u8>,
    /// Free-form text answer (when the picker has an "Other" / text entry).
    pub(super) text: Option<String>,
    /// For multi-question prompts: one answer per question in order. Each
    /// entry is either an option number (as a string like `"2"`) or
    /// free-form text. Sent back-to-back with `\r` between.
    pub(super) answers: Option<Vec<String>>,
    /// Optional per-answer kind tags, index-aligned with `answers`: `"option"`
    /// (map the digit string to its label) or `"text"` (literal free-text,
    /// never numerically remapped). Lets the GUI disambiguate a free-text
    /// answer that happens to be a number (e.g. typing "3") from an option
    /// pick. Omitted by the TUI and older clients, which rely on the
    /// numeric-guess fallback in `answered_input`.
    #[serde(default, rename = "answerKinds")]
    pub(super) answer_kinds: Option<Vec<String>>,
    /// The `raw.pending_id` of the question card being answered. Refused
    /// (409) when another card is on screen now; omitted by older clients.
    #[serde(default, rename = "requestId")]
    pub(super) request_id: Option<String>,
}

pub(super) async fn post_answer(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(payload): Json<AnswerPayload>,
) -> impl IntoResponse {
    let Some(state) = store.get(&id) else {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    };
    if state.mode != crate::session::SessionMode::Question {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "session is not asking a question",
                "mode": state.mode,
                "expected": "question",
            })),
        )
            .into_response();
    }
    if payload.option.is_none() && payload.text.is_none() && payload.answers.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            "expected `option`, `text`, or `answers`",
        )
            .into_response();
    }
    let shown = pending_id_of(state.pending());
    if let Some(got) = payload.request_id.as_deref() {
        if shown != Some(got) {
            return stale_card(shown, got);
        }
    }
    // Managed stream sessions resolve the parked AskUserQuestion structurally
    // (the driver answers the CLI's `can_use_tool` with the chosen options) —
    // there are no picker keystrokes to type.
    let answer = crate::session::ManagedAnswer {
        option: payload.option,
        text: payload.text.clone(),
        answers: payload.answers.clone(),
        answer_kinds: payload.answer_kinds.clone(),
        request_id: payload
            .request_id
            .clone()
            .or_else(|| shown.map(str::to_owned)),
    };
    let decided = state
        .pending()
        .and_then(|card| Decision::of_answer(card, &answer));
    if store.submit_managed_answer(&id, answer) {
        keep(&conv, &db, &id, decided);
        return Json(json!({ "ok": true, "managed": true })).into_response();
    }
    let Some(handle) = store.wrapper(&id) else {
        return (StatusCode::NOT_FOUND, "no wrapper attached").into_response();
    };

    let mut bytes: Vec<u8> = Vec::new();
    if let Some(answers) = payload.answers {
        for ans in answers {
            bytes.extend_from_slice(ans.as_bytes());
            bytes.push(b'\r');
        }
    } else if let Some(opt) = payload.option {
        if !(1..=9).contains(&opt) {
            return (StatusCode::BAD_REQUEST, "option must be 1-9").into_response();
        }
        bytes.extend_from_slice(opt.to_string().as_bytes());
        bytes.push(b'\r');
    } else if let Some(text) = payload.text {
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(b'\r');
    } else {
        return (
            StatusCode::BAD_REQUEST,
            "expected `option`, `text`, or `answers`",
        )
            .into_response();
    }

    if handle
        .tx
        .send(WrapperMessage::Input {
            bytes: B64.encode(&bytes),
        })
        .is_err()
    {
        return (StatusCode::GONE, "wrapper disconnected").into_response();
    }
    // Picker keystrokes count as client input for the submit-verify ladder.
    store.note_client_input(&id, &bytes);
    keep(&conv, &db, &id, decided);
    Json(json!({ "ok": true, "bytes": bytes.len() })).into_response()
}

#[cfg(test)]
mod tests {
    use crate::daemon::api::*;

    use serde_json::{json, Value};

    use crate::session::SessionMode;

    use crate::session::state::{PendingOwner, PendingWrite};

    use tokio::sync::mpsc;
    // for `oneshot`
    use crate::daemon::api::test_support::{next_input, post_json, request, test_state, wrapper};

    // --- /approve -----------------------------------------------------------

    #[tokio::test]
    async fn post_approve_unknown_session_is_404() {
        let req = post_json("/sessions/nope/approve", json!({ "decision": "yes" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    #[tokio::test]
    async fn post_approve_when_not_awaiting_approval_conflicts() {
        // A live session sitting at the prompt (Input) is not awaiting approval.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let req = post_json("/sessions/sess-1/approve", json!({ "decision": "yes" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["expected"], "approval");
    }

    #[tokio::test]
    async fn post_approve_bad_decision_is_400() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.store.set_managed_mode(
            "sess-1",
            SessionMode::Approval,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        let req = post_json("/sessions/sess-1/approve", json!({ "decision": "maybe" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"expected `decision` (yes|no|always)");
    }

    #[tokio::test]
    async fn post_approve_routes_to_managed_decision_channel() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.store.set_managed_mode(
            "sess-1",
            SessionMode::Approval,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        let (tx, mut rx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
        state.store.register_managed_decision("sess-1", tx);
        let req = post_json("/sessions/sess-1/approve", json!({ "decision": "yes" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["managed"], true);
        assert_eq!(v["approve"], true);
        assert_eq!(rx.try_recv().unwrap(), true.into());
    }

    /// Park a driver approval card carrying a card id and always options.
    fn park_card(store: &SessionStore, id: &str) {
        store.set_managed_mode(
            "sess-1",
            SessionMode::Approval,
            PendingWrite::Park(
                PendingOwner::Primary,
                crate::session::Pending::Approval {
                    tool: Some("Bash".into()),
                    summary: None,
                    raw: json!({
                        "pending_id": id,
                        "always_options": [
                            { "id": format!("{id}:0"), "label": "Always allow Bash(ls) this session",
                              "scope": "session", "kind": "addRules" }
                        ]
                    }),
                },
            ),
        );
    }

    fn managed_session() -> (
        ApiState,
        SessionStore,
        mpsc::UnboundedReceiver<crate::session::ManagedDecision>,
    ) {
        let state = test_state();
        let store = state.store.clone();
        store.register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, rx) = mpsc::unbounded_channel();
        store.register_managed_decision("sess-1", tx);
        (state, store, rx)
    }

    #[tokio::test]
    async fn a_deny_note_rides_in_the_decision_bound_to_the_shown_card() {
        let (state, store, mut rx) = managed_session();
        park_card(&store, "req-1");
        let req = post_json(
            "/sessions/sess-1/approve",
            json!({ "decision": "no", "reason": "  use the test fixture instead " }),
        );
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            rx.try_recv().unwrap(),
            crate::session::ManagedDecision {
                approve: false,
                always_option: None,
                note: Some("use the test fixture instead".into()),
                // An older client sends no requestId: the decision is bound to
                // the card that was on screen when it arrived.
                request_id: Some("req-1".into()),
            }
        );
        // An approve never carries a note.
        let req = post_json(
            "/sessions/sess-1/approve",
            json!({ "decision": "yes", "reason": "ignored" }),
        );
        let (status, _) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rx.try_recv().unwrap().note, None);
    }

    #[tokio::test]
    async fn legacy_always_is_a_plain_approve() {
        let (state, store, mut rx) = managed_session();
        park_card(&store, "req-1");
        let req = post_json("/sessions/sess-1/approve", json!({ "decision": "always" }));
        let (status, _) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let decision = rx.try_recv().unwrap();
        assert!(decision.approve);
        assert_eq!(decision.always_option, None, "never a session grant");
    }

    #[tokio::test]
    async fn an_always_option_must_be_offered_by_the_card_on_screen() {
        let (state, store, mut rx) = managed_session();
        park_card(&store, "req-1");
        // The option on screen: forwarded with the card it belongs to.
        let req = post_json(
            "/sessions/sess-1/approve",
            json!({ "decision": "yes", "alwaysOption": "req-1:0", "requestId": "req-1" }),
        );
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let decision = rx.try_recv().unwrap();
        assert_eq!(decision.always_option.as_deref(), Some("req-1:0"));
        assert_eq!(decision.request_id.as_deref(), Some("req-1"));

        // A newer card is up now: the old card's id and option are refused.
        park_card(&store, "req-2");
        for body in [
            json!({ "decision": "yes", "alwaysOption": "req-1:0", "requestId": "req-2" }),
            json!({ "decision": "yes", "alwaysOption": "req-1:0", "requestId": "req-1" }),
            json!({ "decision": "yes", "requestId": "req-1" }),
            json!({ "decision": "no", "requestId": "req-1" }),
            json!({ "decision": "yes", "alwaysOption": "req-2:9", "requestId": "req-2" }),
        ] {
            let (status, _) = request(
                state.clone(),
                post_json("/sessions/sess-1/approve", body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
        }
        // An option only goes with a plain yes, and always names its card.
        let body = json!({ "decision": "yes", "alwaysOption": "req-2:0" });
        let (status, _) = request(state.clone(), post_json("/sessions/sess-1/approve", body)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "an option without requestId"
        );
        for decision in ["no", "always"] {
            let body =
                json!({ "decision": decision, "alwaysOption": "req-2:0", "requestId": "req-2" });
            let (status, _) = request(
                state.clone(),
                post_json("/sessions/sess-1/approve", body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        assert!(rx.try_recv().is_err(), "nothing refused reached the driver");
    }

    #[tokio::test]
    async fn an_answer_naming_another_card_is_refused() {
        let state = test_state();
        let store = state.store.clone();
        store.register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, mut rx) = mpsc::unbounded_channel();
        store.register_managed_answer("sess-1", tx);
        store.set_managed_mode(
            "sess-1",
            SessionMode::Question,
            PendingWrite::Park(
                PendingOwner::Primary,
                crate::session::Pending::Question {
                    questions: vec![],
                    raw: json!({ "pending_id": "q-2" }),
                },
            ),
        );
        let req = post_json(
            "/sessions/sess-1/answer",
            json!({ "option": 1, "requestId": "q-1" }),
        );
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let req = post_json("/sessions/sess-1/answer", json!({ "option": 1 }));
        let (status, _) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let answer: crate::session::ManagedAnswer = rx.try_recv().unwrap();
        assert_eq!(answer.request_id.as_deref(), Some("q-2"));
    }

    #[tokio::test]
    async fn a_decline_naming_another_card_does_not_interrupt() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        state.store.set_managed_mode(
            "sess-1",
            SessionMode::Question,
            PendingWrite::Park(
                PendingOwner::Primary,
                crate::session::Pending::Question {
                    questions: vec![],
                    raw: json!({ "pending_id": "q-2" }),
                },
            ),
        );
        let decline = |card: &str| {
            post_json(
                "/sessions/sess-1/signal",
                json!({ "signal": "SIGINT", "requestId": card }),
            )
        };
        let (status, body) = request(state.clone(), decline("q-1")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["current"],
            "q-2"
        );
        assert!(rx.try_recv().is_err(), "nothing was interrupted");
        let (status, _) = request(state, decline("q-2")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn an_accepted_decision_is_kept_and_a_refused_one_is_not() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        park_card(&state.store, "req-1");
        let no = |id: &str| {
            post_json(
                "/sessions/sess-1/approve",
                json!({ "decision": "no", "reason": "use a PR", "requestId": id }),
            )
        };
        // No driver to take it: refused, so nothing was decided.
        let (status, _) = request(state.clone(), no("req-1")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(state.db.decisions("sess-1").is_empty());

        let (tx, _rx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
        state.store.register_managed_decision("sess-1", tx);
        let (status, _) = request(state.clone(), no("stale")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        for _ in 0..2 {
            let (status, _) = request(state.clone(), no("req-1")).await;
            assert_eq!(status, StatusCode::OK);
        }
        let kept = state.db.decisions("sess-1");
        assert_eq!(kept.len(), 1, "the same card settled twice is one decision");
        assert_eq!(kept[0].note.as_deref(), Some("use a PR"));
        let (_, items) = state.conv.snapshot("sess-1").unwrap();
        assert_eq!(serde_json::to_value(&items[0]).unwrap()["kind"], "decision");
    }

    // --- /decide ------------------------------------------------------------

    #[tokio::test]
    async fn post_decide_with_no_parked_decision_conflicts() {
        // Nothing parked (no gate, no PreToolUse) → the resolve fails as 409.
        let req = post_json(
            "/sessions/nope/decide",
            json!({ "body": { "decision": "approve" } }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["error"].is_string());
    }

    #[tokio::test]
    async fn post_decide_resolves_a_parked_decision() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        // Park a decision the handler will resolve.
        let mut parked = state
            .store
            .park_decision("sess-1", Some("Bash".into()), json!({}));
        let req = post_json(
            "/sessions/sess-1/decide",
            json!({ "body": { "decision": "approve" } }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["ok"], true);
        // The awaiter received exactly the body we posted.
        assert_eq!(parked.try_recv().unwrap(), json!({ "decision": "approve" }));
    }

    // --- /gate --------------------------------------------------------------

    #[tokio::test]
    async fn post_gate_unknown_session_is_404() {
        let req = post_json("/sessions/nope/gate", json!({ "on": true }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    #[tokio::test]
    async fn post_gate_toggles_the_session_gate() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let req = post_json("/sessions/sess-1/gate", json!({ "on": true }));
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["gate_enabled"], true);
        assert!(state.store.gate_enabled("sess-1"));
    }

    // --- /answer ------------------------------------------------------------

    #[tokio::test]
    async fn post_answer_unknown_session_is_404() {
        let req = post_json("/sessions/nope/answer", json!({ "option": 1 }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    #[tokio::test]
    async fn post_answer_when_not_asking_conflicts() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let req = post_json("/sessions/sess-1/answer", json!({ "option": 1 }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["expected"], "question");
    }

    #[tokio::test]
    async fn post_answer_option_out_of_range_is_400() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.store.set_managed_mode(
            "sess-1",
            SessionMode::Question,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        let (h, _rx) = wrapper();
        state.store.attach_pty("sess-1", h);
        let req = post_json("/sessions/sess-1/answer", json!({ "option": 10 }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"option must be 1-9");
    }

    #[tokio::test]
    async fn post_answer_option_forwards_keystrokes() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.store.set_managed_mode(
            "sess-1",
            SessionMode::Question,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        let (h, mut rx) = wrapper();
        state.store.attach_pty("sess-1", h);
        let req = post_json("/sessions/sess-1/answer", json!({ "option": 2 }));
        let (status, _body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        // Picker answer is the option digit plus a submitting CR.
        assert_eq!(next_input(&mut rx), b"2\r");
    }
}
