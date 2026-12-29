//! Live session controls: signals (with interrupt receipts), MCP status and
//! reconnect, fast mode, permission mode and model switches.

use std::time::Duration;

use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use workspacer_kernel::CodexAccess;

use super::*;
use crate::protocol::WrapperMessage;
use crate::providers::adapter::session_adapter;
use crate::session::{MessageOutcome, PermissionMode, PermissionSwitchError};

#[derive(Debug, Deserialize)]
pub(super) struct SignalPayload {
    pub(super) signal: crate::protocol::Signal,
    /// The `raw.pending_id` of the card this interrupt declines. Refused (409)
    /// when another card, or none, is on screen now: a decline must not stop
    /// whatever the session went on to.
    #[serde(default, rename = "requestId")]
    pub(super) request_id: Option<String>,
    /// With SIGTERM or SIGKILL: also end what the agent started and leaves
    /// running (builds, servers), a few seconds later. Then a session that
    /// ended before and left something running can be told to end as well.
    #[serde(default)]
    pub(super) processes: bool,
    /// With `processes`: nothing but that. For a session that has no agent
    /// (the hub paused it): it is not signalled, nor marked as ended.
    #[serde(default)]
    pub(super) only_processes: bool,
}

pub(super) async fn post_signal(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(payload): Json<SignalPayload>,
) -> Response {
    let ends = matches!(
        payload.signal,
        crate::protocol::Signal::Sigterm | crate::protocol::Signal::Sigkill
    );
    if !(payload.processes && ends) {
        return signal_session(store, db, id, payload).await;
    }
    // A CLI warmed up for this session is nobody's work yet. It is discarded
    // now, or continuing the session would take on one that is listed below.
    store.warm.discard(Some(&id), None);
    // Named before the agent ends: after that, nothing says whose a process
    // it leaves behind is.
    let session = id.clone();
    let leftovers =
        tokio::task::spawn_blocking(move || crate::session_load::Leftovers::of(&session)).await;
    let signal = payload.signal;
    if payload.only_processes {
        // Continued this moment: its new agent may be listed.
        if store.is_managed(&id) || store.wrapper(&id).is_some() {
            return (StatusCode::CONFLICT, "the session is running again").into_response();
        }
        return match leftovers {
            Ok(leftovers) => {
                tokio::spawn(leftovers.end());
                Json(json!({ "ok": true, "signal": signal })).into_response()
            }
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    let response = signal_session(store, db, id, payload).await;
    let gone = matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE);
    match leftovers {
        Ok(leftovers) if !leftovers.is_empty() && (gone || response.status().is_success()) => {
            tokio::spawn(leftovers.end());
            Json(json!({ "ok": true, "signal": signal })).into_response()
        }
        _ => response,
    }
}

async fn signal_session(
    store: SessionStore,
    db: Db,
    id: String,
    payload: SignalPayload,
) -> Response {
    if let Some(got) = payload.request_id.as_deref() {
        let Some(state) = store.get(&id) else {
            return (StatusCode::NOT_FOUND, "session not found").into_response();
        };
        let shown = super::pending::pending_id_of(state.pending());
        if shown != Some(got) {
            return super::pending::stale_card(shown, got);
        }
    }
    store.note_stop_asked(&id);
    if matches!(payload.signal, crate::protocol::Signal::Sigint) {
        store.watch_interrupt(&id);
    }
    // Managed (adapter-driven) sessions have no Claude-style PTY lifecycle: a
    // terminate/kill must stop the driver loop (which then kills the provider
    // server + TUI), not just poke the attached TUI. SIGINT still forwards to the
    // TUI below as an interactive interrupt.
    if store.is_managed(&id)
        && matches!(
            payload.signal,
            crate::protocol::Signal::Sigterm | crate::protocol::Signal::Sigkill
        )
    {
        return if store.terminate_managed(&id) {
            Json(json!({ "ok": true, "signal": payload.signal })).into_response()
        } else {
            (StatusCode::NOT_FOUND, "no managed session").into_response()
        };
    }
    // SIGINT on a Claude stream session: the interrupt control request, with
    // its receipt (`interrupt_receipt_v1`) in the reply.
    if matches!(payload.signal, crate::protocol::Signal::Sigint) {
        if let Some(response) = interrupt_with_receipt(&store, &id).await {
            return response;
        }
    }
    // SIGINT on a driver with a structural interrupt (the stream transport's
    // `interrupt` control request) — the Ctrl-C equivalent: stop the current
    // turn, keep the session alive.
    if matches!(payload.signal, crate::protocol::Signal::Sigint) && store.interrupt_managed(&id) {
        return Json(json!({ "ok": true, "signal": payload.signal })).into_response();
    }
    if let Some(engine) = store.engines.bound(&id) {
        return if engine.signal(&store, &id, payload.signal) {
            Json(json!({ "ok": true, "signal": payload.signal })).into_response()
        } else {
            (StatusCode::GONE, "execution handle disconnected").into_response()
        };
    }
    let Some(handle) = store.wrapper(&id) else {
        // Nothing runs, but one paused by the idle shutdown would come back
        // with its next message: ending it is what stops that, also when
        // only its history row is left.
        if matches!(
            payload.signal,
            crate::protocol::Signal::Sigterm | crate::protocol::Signal::Sigkill
        ) && valid_session_id(&id)
        {
            let resident = store.end_idle_stopped(&id);
            let row = id.clone();
            let recorded = tokio::task::spawn_blocking(move || db.end_idle_stopped(&row)).await;
            match recorded {
                Ok(Ok(recorded)) if resident || recorded => {
                    return Json(json!({ "ok": true, "signal": payload.signal })).into_response();
                }
                Ok(Ok(_)) => {}
                failed => {
                    tracing::warn!(session = %id, ?failed, "recording a paused session's end failed");
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "the session's end could not be recorded",
                    )
                        .into_response();
                }
            }
        }
        return (StatusCode::NOT_FOUND, "no wrapper attached").into_response();
    };
    if handle
        .tx
        .send(WrapperMessage::Signal {
            signal: payload.signal,
        })
        .is_err()
    {
        return (StatusCode::GONE, "wrapper disconnected").into_response();
    }
    Json(json!({ "ok": true, "signal": payload.signal })).into_response()
}

/// How long an interrupt waits for its receipt before answering without one.
pub(super) const INTERRUPT_RECEIPT_TIMEOUT: Duration = Duration::from_secs(5);

/// Interrupt a Claude stream session through its status channel and answer
/// with the CLI's receipt: `interrupt: {supported, still_queued, cancelled}`
/// naming OUR messages by uuid. `still_queued` messages run after the
/// interrupt — callers must never resend them. `None` when the session has no
/// such driver; the caller then takes the plain interrupt path.
pub(super) async fn interrupt_with_receipt(store: &SessionStore, id: &str) -> Option<Response> {
    use crate::session::provider_status::StatusControl;
    let receipts = store
        .get(id)
        .is_some_and(|state| session_adapter(&state).interrupt_receipts());
    if !receipts || !store.has_status_control(id) {
        return None;
    }
    let (reply, receipt) = tokio::sync::oneshot::channel();
    store
        .submit_status_control(id, StatusControl::Interrupt { reply })
        .ok()?;
    let signal = crate::protocol::Signal::Sigint;
    Some(
        match tokio::time::timeout(INTERRUPT_RECEIPT_TIMEOUT, receipt).await {
            Ok(Ok(Ok(receipt))) => {
                Json(json!({ "ok": true, "signal": signal, "interrupt": receipt })).into_response()
            }
            // The interrupt was sent; the CLI refused it. Same `ok` as the
            // receipt-less path always gave, with the refusal beside it.
            Ok(Ok(Err(error))) => Json(json!({
                "ok": true, "signal": signal, "interrupt": null, "interrupt_error": error,
            }))
            .into_response(),
            // Sent, but no receipt in time (or the driver ended): unknown.
            _ => Json(json!({ "ok": true, "signal": signal, "interrupt": null })).into_response(),
        },
    )
}

/// How long an MCP status read waits for the provider (Codex's list waits on
/// servers still starting); the snapshot keeps updating regardless.
pub(super) const MCP_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Wait for a driver's verdict on a [`StatusControl`] request.
pub(super) async fn status_verdict<T>(
    store: &SessionStore,
    id: &str,
    make: impl FnOnce(
        tokio::sync::oneshot::Sender<Result<T, String>>,
    ) -> crate::session::provider_status::StatusControl,
    ok: impl FnOnce(T) -> Value,
    wait: Duration,
) -> Response {
    if !valid_session_id(id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    if store.get(id).is_none() {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    }
    let (reply, verdict) = tokio::sync::oneshot::channel();
    if store.submit_status_control(id, make(reply)).is_err() {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "ok": false, "error": "this needs a live Claude stream or Codex app-server session" })),
        )
            .into_response();
    }
    match tokio::time::timeout(wait, verdict).await {
        Ok(Ok(Ok(value))) => Json(ok(value)).into_response(),
        Ok(Ok(Err(error))) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
        _ => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({ "ok": false, "error": "the agent did not answer" })),
        )
            .into_response(),
    }
}

/// Ask the provider for its MCP servers now (Claude `mcp_status`, Codex
/// `mcpServerStatus/list`). The answer also refreshes the snapshot's
/// `mcp_servers`.
pub(super) async fn post_mcp_status(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
) -> Response {
    status_verdict(
        &store,
        &id,
        |reply| crate::session::provider_status::StatusControl::McpStatus { reply },
        |servers| json!({ "ok": true, "mcp_servers": servers }),
        // A read: short, so it never holds an engine command slot for long.
        MCP_STATUS_TIMEOUT,
    )
    .await
}

#[derive(Debug, Deserialize)]
pub(super) struct McpReconnectPayload {
    pub(super) server: String,
}

/// Reconnect one MCP server (Claude `mcp_reconnect`; Codex reloads its MCP
/// configuration, `config/mcpServer/reload`, since it has no per-server
/// reconnect). `server` must be a name the snapshot lists.
pub(super) async fn post_mcp_reconnect(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<McpReconnectPayload>,
) -> Response {
    let known = store.get(&id).is_some_and(|state| {
        state
            .provider_status
            .mcp_servers
            .iter()
            .flatten()
            .any(|server| server.name == payload.server)
    });
    if !known {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no MCP server by that name on this session" })),
        )
            .into_response();
    }
    let server = payload.server;
    status_verdict(
        &store,
        &id,
        |reply| crate::session::provider_status::StatusControl::McpReconnect {
            server: server.clone(),
            reply,
        },
        |()| json!({ "ok": true, "server": server }),
        Duration::from_secs(10),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub(super) struct FastModePayload {
    pub(super) enabled: bool,
}

/// Turn Claude fast mode on or off (`apply_flag_settings {fastMode}`, applied
/// from the next turn). `ok` means the CLI accepted the setting; whether fast
/// mode is actually ON is the snapshot's `fast_mode`, which changes only when
/// the CLI reports it (`system/init` / `result` `fast_mode_state`).
pub(super) async fn post_fast_mode(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<FastModePayload>,
) -> Response {
    let enabled = payload.enabled;
    status_verdict(
        &store,
        &id,
        |reply| crate::session::provider_status::StatusControl::FastMode { enabled, reply },
        |()| json!({ "ok": true, "enabled": enabled }),
        Duration::from_secs(10),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub(super) struct PermissionModePayload {
    pub(super) mode: String,
}

/// Live permission-mode switch, no restart, conversation untouched.
///
/// PTY (claude) sessions: the daemon presses Shift+Tab (the TUI's own mode
/// cycle) and verifies each step against the reconstructed screen until the
/// target mode's footer marker shows (`SessionStore::set_permission_mode`).
/// Managed sessions (codex over the app-server ws): flips the adapter's
/// auto-approve flag — modes are `ask`/`yolo`, and yolo→ask is only possible
/// when the provider wasn't spawned in bypass mode
/// (`SessionStore::set_managed_permission_mode`).
pub(super) async fn post_permission_mode(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<PermissionModePayload>,
) -> impl IntoResponse {
    // Stream-transport sessions speak Claude's own mode vocabulary through the
    // control protocol (`set_permission_mode`), so the switch is structural and
    // confirmed by the CLI — no ask/yolo indirection, no keystrokes.
    if store.has_managed_permission_mode(&id) {
        if !stream_permission_mode_valid(&payload.mode) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("unknown permission mode '{}'", payload.mode) })),
            )
                .into_response();
        }
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if !store.submit_managed_permission_mode(
            &id,
            crate::session::ManagedPermissionSwitch {
                mode: payload.mode.clone(),
                reply: reply_tx,
            },
        ) {
            return (StatusCode::GONE, "session driver disconnected").into_response();
        }
        return match tokio::time::timeout(Duration::from_secs(10), reply_rx).await {
            Ok(Ok(Ok(mode))) => Json(json!({ "ok": true, "mode": mode })).into_response(),
            Ok(Ok(Err(err))) => (
                StatusCode::CONFLICT,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response(),
            // Driver died or the CLI never answered — unverified.
            _ => (
                StatusCode::CONFLICT,
                Json(json!({ "ok": false, "error": "the agent did not confirm the mode switch" })),
            )
                .into_response(),
        };
    }
    let result = if store.is_managed(&id) {
        // `plan` is Codex plan mode, offered only by a live Codex ws driver;
        // every other managed session keeps the plain ask/yolo vocabulary.
        let plan_ok = store.codex_control(&id).is_some();
        let sandboxed = store.has_codex_access(&id);
        let known = match payload.mode.as_str() {
            "ask" | "yolo" => true,
            "plan" => plan_ok,
            mode => sandboxed && CodexAccess::ALL.iter().any(|level| level.as_str() == mode),
        };
        if !known {
            let expected = match (sandboxed, plan_ok) {
                (true, _) => "'read-only', 'workspace', 'ask', 'yolo' or 'plan'",
                (false, true) => "'ask', 'yolo' or 'plan'",
                (false, false) => "'ask' or 'yolo'",
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("unknown managed permission mode '{}' (expected {expected})", payload.mode) })),
            )
                .into_response();
        }
        store
            .set_managed_permission_mode(&id, &payload.mode)
            .map(str::to_string)
    } else {
        let Some(target) = PermissionMode::parse(&payload.mode) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("unknown permission mode '{}'", payload.mode) })),
            )
                .into_response();
        };
        store
            .set_permission_mode(&id, target)
            .await
            .map(|m| m.as_str().to_string())
    };
    match result {
        Ok(mode) => {
            let mut body = json!({ "ok": true, "mode": mode });
            // Codex: the plan half rides beside the approval posture.
            if let Some(collaboration) = store
                .codex_control(&id)
                .and_then(|_| store.get(&id))
                .and_then(|s| s.collaboration_mode)
            {
                body["collaborationMode"] = json!(collaboration);
            }
            Json(body).into_response()
        }
        Err(err) => {
            let (status, msg, current) = match err {
                PermissionSwitchError::NoSession => {
                    (StatusCode::NOT_FOUND, "session not found".to_string(), None)
                }
                PermissionSwitchError::NoWrapper => (
                    StatusCode::NOT_FOUND,
                    "no wrapper attached to that session".to_string(),
                    None,
                ),
                PermissionSwitchError::Managed => (
                    StatusCode::CONFLICT,
                    "this session's permission policy is frozen at spawn — restart to change it"
                        .to_string(),
                    None,
                ),
                PermissionSwitchError::Busy(mode) => (
                    StatusCode::CONFLICT,
                    format!("session is busy ({mode:?}) — try again when the dialog is resolved"),
                    None,
                ),
                PermissionSwitchError::Unavailable(current) => (
                    StatusCode::CONFLICT,
                    format!(
                        "mode '{}' is not in this session's shift+tab cycle",
                        payload.mode
                    ),
                    Some(current.as_str().to_string()),
                ),
                PermissionSwitchError::Unverified(current) => (
                    StatusCode::CONFLICT,
                    "the TUI did not acknowledge the mode cycle keystroke".to_string(),
                    Some(current.as_str().to_string()),
                ),
                PermissionSwitchError::PlanUnavailable => (
                    StatusCode::CONFLICT,
                    "plan mode needs the codex.experimentalApi opt-in and a Codex build with collaboration modes"
                        .to_string(),
                    None,
                ),
                PermissionSwitchError::TerminalAccess { current } => (
                    StatusCode::CONFLICT,
                    "Codex runs in its own terminal here, which keeps the access it was started \
                     with — restart the session to change it"
                        .to_string(),
                    Some(current.to_string()),
                ),
                PermissionSwitchError::ManagedUnavailable { current } => (
                    StatusCode::CONFLICT,
                    "the agent was started with approvals bypassed — restart to re-enable them"
                        .to_string(),
                    Some(current.to_string()),
                ),
            };
            let mut body = json!({ "ok": false, "error": msg });
            if let Some(current) = current {
                body["mode"] = json!(current);
            }
            (status, Json(body)).into_response()
        }
    }
}

/// The permission modes a stream-transport session accepts: Claude's four
/// canonical modes plus the newer CLI spellings (`--permission-mode` choices
/// in 2.1.x). Validated here so an obvious typo 400s instead of riding to the
/// CLI; the CLI still gets the final say via its control response.
pub(super) fn stream_permission_mode_valid(mode: &str) -> bool {
    PermissionMode::parse(mode).is_some()
        || matches!(mode, "auto" | "manual" | "dontAsk" | "accept-edits")
}

#[derive(Debug, Deserialize)]
pub(super) struct ModelSwitchPayload {
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) model_identity: Option<String>,
    #[serde(default)]
    pub(super) context_window: Option<u64>,
    #[serde(default)]
    pub(super) effort: Option<String>,
}

/// Live model/effort switch, no restart and no conversation mutation. Managed
/// drivers receive a structural switch. A Claude PTY receives the legacy
/// `/model <marker>` command only here, at its control boundary. In both cases
/// the canonical pair is committed only after the destination accepts it.
pub(super) async fn post_model(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    State(conv): State<ConversationStore>,
    Path(id): Path<String>,
    Json(payload): Json<ModelSwitchPayload>,
) -> impl IntoResponse {
    if payload.model.is_none()
        && payload.model_identity.is_none()
        && payload.context_window.is_none()
        && payload.effort.is_none()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "provide `model` and/or `effort`" })),
        )
            .into_response();
    }
    // Blank effort is the wire spelling of absence, not an effort request.
    // Normalize once before transport branching so Claude PTY accepts a model
    // paired with `"   "`, while any substantive effort remains a hard refusal
    // because `/model` cannot apply it.
    let effort = payload
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let Some(state) = store.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "session not found" })),
        )
            .into_response();
    };
    let persisted_selection = match crate::session::windows::normalize_model_input(
        state.provider.as_str(),
        payload.model.as_deref(),
        payload.model_identity.as_deref(),
        payload.context_window,
    ) {
        Ok(selection) => selection,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err.code() })),
            )
                .into_response();
        }
    };
    if persisted_selection.is_none() && effort.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "empty-model" })),
        )
            .into_response();
    }
    let provider_model = persisted_selection
        .as_ref()
        .map(|selection| selection.legacy_model.clone());
    let switch = crate::session::ModelSwitch {
        model: provider_model.clone(),
        effort: effort.clone(),
    };
    let managed = store.is_managed(&id);
    let confirmed = if managed {
        // A confirming driver (Claude stream) answers with the provider's own
        // verdict, so a refused or unanswered switch is an error here rather
        // than an "accepted" the caller would record as live.
        store
            .set_managed_model_confirmed(
                &id,
                switch.clone(),
                crate::session::MODEL_SWITCH_CONFIRM_TIMEOUT,
            )
            .await
    } else {
        None
    };
    let accepted = if let Some(verdict) = confirmed {
        verdict
            .map(|()| false)
            .map_err(|err| (StatusCode::CONFLICT, err))
    } else if store.is_managed(&id) {
        store
            .set_managed_model(&id, switch)
            .map(|()| false)
            .map_err(|err| (StatusCode::CONFLICT, err.to_string()))
    } else if !session_adapter(&state).pty_model_command() {
        Err((
            StatusCode::CONFLICT,
            "only Claude PTY sessions support compatibility model switching".to_string(),
        ))
    } else if effort.is_some() {
        Err((
            StatusCode::CONFLICT,
            "claude-pty-effort-unsupported: the PTY model command cannot deliver effort"
                .to_string(),
        ))
    } else {
        let command = format!(
            "/model {}",
            persisted_selection
                .as_ref()
                .expect("PTY model presence validated")
                .legacy_model
        );
        match store.submit_pty_control_message(&id, command) {
            MessageOutcome::Sent => Ok(false),
            MessageOutcome::Queued => Ok(true),
            MessageOutcome::NoSession => Err((StatusCode::NOT_FOUND, "session not found".into())),
            MessageOutcome::NoWrapper => Err((
                StatusCode::NOT_FOUND,
                "no wrapper attached to that session".into(),
            )),
            MessageOutcome::WrapperGone => Err((StatusCode::GONE, "wrapper disconnected".into())),
            MessageOutcome::QueueFull => Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "session input queue is full".into(),
            )),
            MessageOutcome::Rejected(_) => Err((
                StatusCode::CONFLICT,
                "session cannot accept a PTY model switch".into(),
            )),
        }
    };

    match accepted {
        Ok(queued) => {
            if let Some(selection) = &persisted_selection {
                store.accept_requested_model_selection(&id, selection);
                db.note_requested_model_selection(&id, selection);
            }
            // The chat's divider at the switch. A Claude PTY needs none: its
            // `/model` command lands in the transcript as a command card.
            if managed {
                conv.push(
                    &id,
                    vec![
                        crate::session::conversation::ConversationItem::ModelSwitch {
                            model: persisted_selection
                                .as_ref()
                                .map(|selection| selection.selection.model.clone()),
                            context_window: persisted_selection
                                .as_ref()
                                .and_then(|selection| selection.selection.context_window),
                            effort: effort.clone(),
                            timestamp: time::OffsetDateTime::now_utc()
                                .format(&time::format_description::well_known::Rfc3339)
                                .ok(),
                        },
                    ],
                );
            }
            Json(json!({
                "ok": true,
                "queued": queued,
                "disposition": if queued { "queued" } else { "accepted" },
                "model": provider_model,
                "effort": effort,
                "requested_selection": persisted_selection.map(|selection| selection.selection),
            }))
            .into_response()
        }
        Err((status, err)) => (status, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::session::conversation::ConversationItem;
    use crate::session::ModelSwitch;

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;
    // for `oneshot`
    use crate::daemon::api::test_support::{next_input, post_json, request, test_state, wrapper};

    #[tokio::test]
    async fn post_model_on_unswitchable_session_conflicts() {
        // A managed session with no model-switch channel registered (opencode/pi
        // or the codex rollout fallback) can't switch live: the route surfaces
        // the store's refusal as 409 rather than a silent success.
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "opencode");
        let req = post_json("/sessions/sess-1/model", json!({ "model": "gpt-5.5" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].is_string());
    }

    #[tokio::test]
    async fn post_model_answers_with_a_confirming_drivers_verdict() {
        use crate::session::ConfirmedModelSwitch;
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        // A live managed driver (the prompt channel is what makes it managed).
        let (input, _input_rx) = mpsc::unbounded_channel::<crate::session::ManagedPrompt>();
        state.store.register_managed_prompt("sess-1", input);
        let (tx, mut rx) = mpsc::unbounded_channel::<ConfirmedModelSwitch>();
        state
            .store
            .register_managed_confirmed_model_switch("sess-1", tx);
        tokio::spawn(async move {
            while let Some(ConfirmedModelSwitch { switch, reply }) = rx.recv().await {
                let _ = reply.send(match switch.effort.as_deref() {
                    Some("bogus") => Err("effort switch to 'bogus' failed: invalid".into()),
                    _ => Ok(()),
                });
            }
        });
        let (status, body) = request(
            state.clone(),
            post_json("/sessions/sess-1/model", json!({ "effort": "low" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(
            (v["ok"].clone(), v["queued"].clone()),
            (json!(true), json!(false))
        );
        // The accepted switch leaves its divider in the conversation.
        let switches = |state: &ApiState| {
            state
                .conv
                .snapshot("sess-1")
                .map(|(_, items)| {
                    items
                        .into_iter()
                        .filter(|i| matches!(i, ConversationItem::ModelSwitch { .. }))
                        .map(|i| serde_json::to_value(i).unwrap())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let marked = switches(&state);
        assert_eq!(marked.len(), 1);
        assert_eq!(marked[0]["kind"], "model_switch");
        assert_eq!(marked[0]["effort"], "low");
        assert!(
            marked[0].get("model").is_none(),
            "the model was left as it was"
        );
        let (status, body) = request(
            state.clone(),
            post_json("/sessions/sess-1/model", json!({ "effort": "bogus" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("bogus"));
        assert_eq!(switches(&state).len(), 1, "a refused switch marks nothing");
    }

    // --- /signal ------------------------------------------------------------

    #[tokio::test]
    async fn post_signal_without_wrapper_is_404() {
        let req = post_json("/sessions/nope/signal", json!({ "signal": "SIGINT" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"no wrapper attached");
    }

    /// A session that ended leaves a build running: with `processes` it can
    /// still be stopped, and without that nothing of it is touched.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn post_signal_ends_what_an_ended_session_left_running() {
        let mut build = std::process::Command::new("/bin/sleep")
            .arg("120")
            .spawn()
            .unwrap();
        crate::session_load::note_agent("left-running", build.id());
        let signal = |body| {
            request(
                test_state(),
                post_json("/sessions/left-running/signal", body),
            )
        };
        let (status, _) = signal(json!({ "signal": "SIGTERM" })).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = signal(json!({ "signal": "SIGINT", "processes": true })).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(build.try_wait().unwrap().is_none());
        let (status, _) = signal(json!({ "signal": "SIGTERM", "processes": true })).await;
        assert_eq!(status, StatusCode::OK);
        let nothing = json!({ "signal": "SIGTERM", "processes": true, "only_processes": true });
        let request_nothing = post_json("/sessions/left-nothing/signal", nothing);
        assert_eq!(
            request(test_state(), request_nothing).await.0,
            StatusCode::OK
        );
        let mut ended = false;
        for _ in 0..200 {
            ended = build.try_wait().unwrap().is_some();
            if ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = build.kill();
        let _ = build.wait();
        assert!(ended);
    }

    #[tokio::test]
    async fn post_signal_forwards_to_wrapper() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json("/sessions/sess-1/signal", json!({ "signal": "SIGINT" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["ok"], true);
        match rx.try_recv().expect("a signal frame") {
            WrapperMessage::Signal { signal } => {
                assert_eq!(signal, crate::protocol::Signal::Sigint)
            }
            other => panic!("expected Signal frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn post_signal_terminate_stops_managed_session() {
        // A managed SIGTERM tears down the driver loop instead of poking a TUI.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (tx, _rx) = mpsc::unbounded_channel::<String>();
        state.store.register_managed_input("sess-1", tx);
        let req = post_json("/sessions/sess-1/signal", json!({ "signal": "SIGTERM" }));
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["ok"], true);
        // The prompt channel was dropped, so the session is no longer managed.
        assert!(!state.store.is_managed("sess-1"));
    }

    // --- /permission-mode ---------------------------------------------------

    /// Mark an already-registered session as managed (adapter-driven) by giving
    /// it a prompt channel — `is_managed` keys off this map, not `register_managed`.
    /// The receiver is returned so the caller keeps it alive if it matters.
    fn mark_managed(store: &SessionStore, id: &str) -> mpsc::UnboundedReceiver<String> {
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        store.register_managed_input(id, tx);
        rx
    }

    #[tokio::test]
    async fn post_permission_mode_unknown_session_is_404() {
        // Non-managed path: a valid mode string on an unknown session → NoSession,
        // which the handler renders as a JSON error body (not plain text).
        let req = post_json(
            "/sessions/nope/permission-mode",
            json!({ "mode": "default" }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("session not found"));
    }

    #[tokio::test]
    async fn post_permission_mode_unknown_mode_is_400() {
        let req = post_json("/sessions/nope/permission-mode", json!({ "mode": "bogus" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("bogus"));
    }

    #[tokio::test]
    async fn post_permission_mode_managed_unknown_mode_is_400() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let _rx = mark_managed(&state.store, "sess-1");
        let req = post_json(
            "/sessions/sess-1/permission-mode",
            json!({ "mode": "acceptEdits" }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["error"].as_str().unwrap().contains("ask"));
        // `plan` is Codex plan mode: a managed session without a Codex ws
        // driver keeps the old ask/yolo 400 …
        state.store.register_managed_yolo(
            "sess-1",
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            false,
        );
        let plan = || {
            post_json(
                "/sessions/sess-1/permission-mode",
                json!({ "mode": "plan" }),
            )
        };
        let (status, body) = request(state.clone(), plan()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["error"]
            .as_str()
            .unwrap()
            .contains("expected 'ask' or 'yolo'"));
        // … a Codex driver without collaboration modes refuses it (409) …
        let collaboration =
            std::sync::Arc::new(crate::session::codex_controls::CollaborationShared::default());
        let (tx, _ctl) = tokio::sync::mpsc::unbounded_channel();
        state.store.register_codex_control(
            "sess-1",
            crate::session::codex_controls::CodexControlHandle {
                tx,
                collaboration: collaboration.clone(),
            },
        );
        let (status, body) = request(state.clone(), plan()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["error"]
            .as_str()
            .unwrap()
            .contains("codex.experimentalApi"));
        // … and with them, plan rides beside the posture it kept (yolo).
        collaboration
            .available
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let (status, body) = request(state.clone(), plan()).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["mode"], "yolo");
        assert_eq!(v["collaborationMode"], "plan");
        assert!(collaboration.is_plan());
    }

    #[tokio::test]
    async fn post_permission_mode_managed_yolo_flips_live_flag() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let _rx = mark_managed(&state.store, "sess-1");
        let live = Arc::new(AtomicBool::new(false));
        state
            .store
            .register_managed_yolo("sess-1", live.clone(), false);
        let req = post_json(
            "/sessions/sess-1/permission-mode",
            json!({ "mode": "yolo" }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["mode"], "yolo");
        assert!(live.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn post_permission_mode_managed_ask_conflicts_when_spawned_yolo() {
        // Spawned in bypass mode: yolo→ask can't work, surfaced as 409.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let _rx = mark_managed(&state.store, "sess-1");
        let live = Arc::new(AtomicBool::new(true));
        state.store.register_managed_yolo("sess-1", live, true);
        let req = post_json("/sessions/sess-1/permission-mode", json!({ "mode": "ask" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
    }

    #[tokio::test]
    async fn post_permission_mode_takes_every_codex_access_level() {
        use crate::session::codex_access::{CodexAccessHandle, LiveCodexAccess};
        let sid = "access-levels-http-test";
        let state = test_state();
        state.store.register_managed(sid, "/tmp/proj", "codex");
        let _rx = mark_managed(&state.store, sid);
        let register = |level, terminal| {
            state.store.register_codex_access(
                sid,
                CodexAccessHandle {
                    live: LiveCodexAccess::new(level),
                    terminal,
                },
            )
        };
        let switch = |mode: &str| {
            let req = post_json(
                &format!("/sessions/{sid}/permission-mode"),
                json!({ "mode": mode }),
            );
            let state = state.clone();
            async move {
                let (status, body) = request(state, req).await;
                (status, serde_json::from_slice::<Value>(&body).unwrap())
            }
        };
        register(CodexAccess::Ask, None);
        for level in ["read-only", "workspace", "yolo", "ask"] {
            let (status, body) = switch(level).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["mode"], level);
            assert_eq!(
                state.store.get(sid).unwrap().permission_mode.as_deref(),
                Some(level)
            );
        }
        let (status, body) = switch("acceptEdits").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("'workspace'"));
        // Codex's own terminal keeps what it was started with.
        register(CodexAccess::Workspace, Some(CodexAccess::Workspace));
        let (status, body) = switch("yolo").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["mode"], "workspace");
        assert!(body["error"].as_str().unwrap().contains("restart"));
        crate::providers::codex_rollout::forget_thread(sid);
    }

    // --- /model -------------------------------------------------------------

    #[tokio::test]
    async fn post_model_without_fields_is_400() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let req = post_json("/sessions/sess-1/model", json!({}));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
    }

    #[tokio::test]
    async fn post_model_rejects_whitespace_without_queue_or_persistence_mutation() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);

        let req = post_json("/sessions/sess-1/model", json!({ "model": " \t " }));
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["error"], "empty-model");
        assert!(
            rx.try_recv().is_err(),
            "invalid input reached the PTY queue"
        );
        assert!(state
            .store
            .get("sess-1")
            .unwrap()
            .requested_selection
            .is_none());
        assert!(state.db.load_recent_sessions(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_model_rejects_control_bytes_before_pty_construction_without_mutation() {
        for model in [
            "opus\n/help",
            "opus\u{1b}[201~/help",
            "opus\u{2028}/help",
            "opus\u{2029}/help",
        ] {
            let state = test_state();
            let (h, mut rx) = wrapper();
            state.store.register_wrapper("sess-1", "/w", h);
            let req = post_json("/sessions/sess-1/model", json!({ "model": model }));
            let (status, body) = request(state.clone(), req).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "model {model:?}");
            let value = serde_json::from_slice::<Value>(&body).unwrap();
            assert_eq!(value["error"], "invalid-model-identity");
            assert!(
                rx.try_recv().is_err(),
                "control input reached the PTY queue"
            );
            assert!(state
                .store
                .get("sess-1")
                .unwrap()
                .requested_selection
                .is_none());
            assert!(state.db.load_recent_sessions(10).unwrap().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn post_model_treats_blank_effort_as_absent_for_claude_pty() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({ "model": "opus", "effort": "  \t " }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["effort"], Value::Null);
        assert_eq!(
            state
                .store
                .get("sess-1")
                .unwrap()
                .requested_selection
                .unwrap()
                .model,
            "opus"
        );
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert_eq!(
            next_input(&mut rx),
            b"\x1b[200~/model opus\x1b[201~\r".to_vec()
        );
    }

    #[tokio::test]
    async fn post_model_rejects_unapplied_claude_pty_effort_without_claim_or_mutation() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({ "model": "opus[1m]", "effort": "high" }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(
            value["error"],
            "claude-pty-effort-unsupported: the PTY model command cannot deliver effort"
        );
        assert!(value.get("effort").is_none());
        assert!(rx.try_recv().is_err(), "refused pair reached the PTY queue");
        assert!(state
            .store
            .get("sess-1")
            .unwrap()
            .requested_selection
            .is_none());
        assert!(state.db.load_recent_sessions(10).unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn post_model_on_claude_pty_enqueues_then_persists_and_hydrates() {
        let state = test_state();
        state
            .db
            .record_event(&crate::session::HookEvent {
                event: "SessionStart".into(),
                session_id: "sess-1".into(),
                cwd: Some("/w".into()),
                timestamp: None,
                payload: serde_json::Map::new(),
            })
            .unwrap();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({
                "model": "opus[1m]",
                "model_identity": "opus",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["model"], "opus[1m]");
        assert_eq!(v["requested_selection"]["model"], "opus");
        assert_eq!(v["requested_selection"]["context_window"], 1_000_000);

        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert_eq!(
            next_input(&mut rx),
            b"\x1b[200~/model opus[1m]\x1b[201~\r".to_vec(),
            "the marker exists only in the PTY compatibility command",
        );

        let restored_rows = state.db.load_recent_sessions(10).unwrap();
        assert_eq!(
            restored_rows[0].requested_model.as_deref(),
            Some("opus[1m]")
        );
        let restored_store = SessionStore::new();
        restored_store.hydrate(restored_rows);
        let restored = restored_store.get("sess-1").unwrap();
        assert_eq!(restored.requested_model.as_deref(), Some("opus[1m]"));
        assert_eq!(
            restored.requested_selection,
            Some(crate::session::windows::ModelSelection {
                model: "opus".into(),
                context_window: Some(1_000_000),
            })
        );
    }

    #[tokio::test]
    async fn post_model_on_claude_pty_refuses_closed_queue_without_mutation() {
        let state = test_state();
        let initial =
            crate::session::windows::normalize_persisted_model_selection("sonnet").unwrap();
        state
            .db
            .record_event_with_spawn_facts(
                &crate::session::HookEvent {
                    event: "SessionStart".into(),
                    session_id: "sess-1".into(),
                    cwd: Some("/w".into()),
                    timestamp: None,
                    payload: serde_json::Map::new(),
                },
                crate::store::SpawnFacts {
                    requested_selection: Some(&initial),
                    ..Default::default()
                },
            )
            .unwrap();
        let (h, rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        state
            .store
            .set_requested_model_selection("sess-1", &initial);
        drop(rx);

        let req = post_json("/sessions/sess-1/model", json!({ "model": "opus[1m]" }));
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::GONE);
        assert_eq!(
            state.store.get("sess-1").unwrap().requested_selection,
            Some(initial.selection.clone())
        );
        let restored = state.db.load_recent_sessions(10).unwrap();
        assert_eq!(restored[0].requested_selection, Some(initial.selection));
    }

    #[tokio::test]
    async fn post_model_on_claude_pty_refuses_full_queue_without_mutation() {
        let state = test_state();
        let initial =
            crate::session::windows::normalize_persisted_model_selection("sonnet").unwrap();
        let (h, _rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        state
            .store
            .set_requested_model_selection("sess-1", &initial);
        state.store.ingest(crate::session::HookEvent {
            event: "UserPromptSubmit".into(),
            session_id: "sess-1".into(),
            cwd: Some("/w".into()),
            timestamp: None,
            payload: serde_json::Map::new(),
        });
        for index in 0..32 {
            assert_eq!(
                state
                    .store
                    .submit_pty_control_message("sess-1", format!("already accepted {index}"),),
                MessageOutcome::Queued,
            );
        }

        let req = post_json("/sessions/sess-1/model", json!({ "model": "opus" }));
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            state.store.get("sess-1").unwrap().requested_selection,
            Some(initial.selection)
        );
        assert!(
            state.db.load_recent_sessions(10).unwrap().is_empty(),
            "a caller-visible capacity refusal happens before persistence",
        );
    }

    #[tokio::test]
    async fn post_model_on_non_claude_pty_is_unsupported_without_mutation() {
        let state = test_state();
        state.store.register_managed("sess-1", "/w", "codex");
        let _ = state.store.deregister_managed("sess-1", 0);
        let (h, _rx) = wrapper();
        state.store.attach_pty("sess-1", h);
        let req = post_json("/sessions/sess-1/model", json!({ "model": "gpt-5.5" }));
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(state
            .store
            .get("sess-1")
            .unwrap()
            .requested_selection
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn post_model_on_claude_pty_keeps_native_one_million_model_bare() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({
                "model": "fable",
                "model_identity": "fable",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["model"], "fable");
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert_eq!(
            next_input(&mut rx),
            b"\x1b[200~/model fable\x1b[201~\r".to_vec()
        );
    }

    #[tokio::test]
    async fn accepted_pty_selection_uses_a_bounded_evidence_fence_through_restart() {
        let state = test_state();
        state
            .db
            .record_event(&crate::session::HookEvent {
                event: "SessionStart".into(),
                session_id: "sess-1".into(),
                cwd: Some("/w".into()),
                timestamp: None,
                payload: serde_json::Map::new(),
            })
            .unwrap();
        let (h, _rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        state.store.apply_status_line(
            "sess-1",
            crate::session::StatusLine {
                model_display: Some("Sonnet".into()),
                context_window_size: Some(200_000),
                context_used_pct: Some(75.0),
                cost_usd: Some(1.25),
                ..Default::default()
            },
        );
        let req = post_json("/sessions/sess-1/model", json!({ "model": "opus[1m]" }));
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        for cost in [2.0, 3.0] {
            state.store.apply_status_line(
                "sess-1",
                crate::session::StatusLine {
                    model_display: Some("Sonnet".into()),
                    context_window_size: Some(200_000),
                    context_used_pct: Some(80.0),
                    cost_usd: Some(cost),
                    ..Default::default()
                },
            );
            let snapshot = state.store.get("sess-1").unwrap();
            let line = snapshot.status_line.as_ref().unwrap();
            assert_eq!(line.model_display, None);
            assert_eq!(line.context_window_size, None);
            assert_eq!(line.context_used_pct, None);
            assert_eq!(line.cost_usd, Some(cost), "unrelated telemetry still flows");
            assert_eq!(
                snapshot
                    .requested_selection
                    .as_ref()
                    .unwrap()
                    .context_window,
                Some(1_000_000)
            );
        }

        let snapshot = crate::session::snapshot::SessionSnapshot::from_state(
            &state.store.get("sess-1").unwrap(),
            None,
        )
        .to_value();
        assert_eq!(snapshot["requested_selection"]["context_window"], 1_000_000);
        assert!(snapshot["status_line"].get("context_window_size").is_none());

        // A compatible provider frame clears early; no need to spend the full
        // mismatch budget when the new epoch can be proved directly.
        state.store.apply_status_line(
            "sess-1",
            crate::session::StatusLine {
                model_display: Some("Opus".into()),
                context_window_size: Some(1_000_000),
                context_used_pct: Some(10.0),
                ..Default::default()
            },
        );
        let confirmed = state.store.get("sess-1").unwrap();
        assert_eq!(
            confirmed.status_line.as_ref().unwrap().context_window_size,
            Some(1_000_000)
        );
        assert!(confirmed.pending_model_confirmation.is_none());
        assert_eq!(
            confirmed.model_telemetry_epoch,
            confirmed.model_selection_epoch
        );

        state.store.apply_status_line(
            "sess-1",
            crate::session::StatusLine {
                model_display: Some("Sonnet".into()),
                context_window_size: Some(200_000),
                ..Default::default()
            },
        );
        assert_eq!(
            state
                .store
                .get("sess-1")
                .unwrap()
                .status_line
                .unwrap()
                .context_window_size,
            Some(200_000),
            "after compatible confirmation, later provider truth is visible",
        );

        let rows = state.db.load_recent_sessions(10).unwrap();
        let restored_store = SessionStore::new();
        restored_store.hydrate(rows);
        // Rehydration may conservatively re-arm, but only for the same three
        // incompatible status frames. A Haiku-style concrete display name can
        // never match the persisted Opus alias; this is the reproduced shape
        // that used to hide truthful telemetry forever.
        for frame in 1..=3 {
            restored_store.apply_status_line(
                "sess-1",
                crate::session::StatusLine {
                    model_display: Some("Claude 3.5 Haiku".into()),
                    context_window_size: Some(200_000),
                    context_used_pct: Some(25.0),
                    cost_usd: Some(3.0 + f64::from(frame)),
                    ..Default::default()
                },
            );
            let restored = restored_store.get("sess-1").unwrap();
            assert_eq!(
                restored
                    .requested_selection
                    .as_ref()
                    .unwrap()
                    .context_window,
                Some(1_000_000)
            );
            assert_eq!(restored.status_line.as_ref().unwrap().model_display, None);
            assert_eq!(
                restored.status_line.as_ref().unwrap().cost_usd,
                Some(3.0 + f64::from(frame)),
                "unrelated telemetry flows while restart fence frame {frame} is suppressed",
            );
        }
        assert!(
            restored_store
                .get("sess-1")
                .unwrap()
                .pending_model_confirmation
                .is_none(),
            "the finite fence releases after exactly three incompatible frames",
        );

        restored_store.apply_status_line(
            "sess-1",
            crate::session::StatusLine {
                model_display: Some("Claude 3.5 Haiku".into()),
                context_window_size: Some(200_000),
                context_used_pct: Some(30.0),
                ..Default::default()
            },
        );
        let released = restored_store.get("sess-1").unwrap();
        assert_eq!(
            released
                .status_line
                .as_ref()
                .unwrap()
                .model_display
                .as_deref(),
            Some("Claude 3.5 Haiku")
        );
        assert_eq!(
            released.status_line.as_ref().unwrap().context_window_size,
            Some(200_000),
            "the first frame after the documented bound is visible",
        );
    }

    #[tokio::test]
    async fn post_model_routes_to_switch_channel() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let initial =
            crate::session::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        state
            .store
            .set_requested_model_selection("sess-1", &initial);
        state
            .db
            .record_event_with_spawn_facts(
                &crate::session::HookEvent {
                    event: "SessionStart".into(),
                    session_id: "sess-1".into(),
                    cwd: Some("/tmp/proj".into()),
                    timestamp: None,
                    payload: serde_json::Map::new(),
                },
                crate::store::SpawnFacts {
                    requested_selection: Some(&initial),
                    ..Default::default()
                },
            )
            .unwrap();
        let _in = mark_managed(&state.store, "sess-1");
        let (tx, mut rx) = mpsc::unbounded_channel::<ModelSwitch>();
        state.store.register_managed_model_switch("sess-1", tx);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({ "model": "gpt-5.5", "effort": "high" }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["model"], "gpt-5.5");
        let switch = rx.try_recv().unwrap();
        assert_eq!(switch.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(switch.effort.as_deref(), Some("high"));
        let restored = state.db.load_recent_sessions(10).unwrap();
        assert_eq!(restored[0].requested_model.as_deref(), Some("gpt-5.5"));
        assert_eq!(
            restored[0].requested_selection,
            Some(crate::session::windows::ModelSelection {
                model: "gpt-5.5".into(),
                context_window: None,
            }),
            "the accepted live switch updates the durable canonical pair",
        );
    }

    #[tokio::test]
    async fn post_model_prefers_a_valid_claude_pair_and_persists_it() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        state
            .db
            .record_event(&crate::session::HookEvent {
                event: "SessionStart".into(),
                session_id: "sess-1".into(),
                cwd: Some("/tmp/proj".into()),
                timestamp: None,
                payload: serde_json::Map::new(),
            })
            .unwrap();
        let _in = mark_managed(&state.store, "sess-1");
        let (tx, mut rx) = mpsc::unbounded_channel::<ModelSwitch>();
        state.store.register_managed_model_switch("sess-1", tx);

        let req = post_json(
            "/sessions/sess-1/model",
            json!({
                "model": "opus[1m]",
                "model_identity": "opus",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::OK);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["model"], "opus[1m]");
        assert_eq!(value["requested_selection"]["model"], "opus");
        assert_eq!(value["requested_selection"]["context_window"], 1_000_000);

        let switch = rx.try_recv().unwrap();
        assert_eq!(switch.model.as_deref(), Some("opus[1m]"));
        let restored = state.db.load_recent_sessions(10).unwrap();
        assert_eq!(restored[0].requested_model.as_deref(), Some("opus[1m]"));
        assert_eq!(
            restored[0].requested_selection,
            Some(crate::session::windows::ModelSelection {
                model: "opus".into(),
                context_window: Some(1_000_000),
            })
        );
    }

    #[tokio::test]
    async fn post_model_refuses_conflicting_generations_before_the_driver() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let _in = mark_managed(&state.store, "sess-1");
        let (tx, mut rx) = mpsc::unbounded_channel::<ModelSwitch>();
        state.store.register_managed_model_switch("sess-1", tx);

        let req = post_json(
            "/sessions/sess-1/model",
            json!({
                "model": "opus[1m]",
                "model_identity": "sonnet",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["error"], "conflicting-model-identity");
        assert!(
            rx.try_recv().is_err(),
            "invalid input reached the live driver"
        );
    }

    #[tokio::test]
    async fn post_model_refuses_conflicting_pty_pair_before_enqueue() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/model",
            json!({
                "model": "opus[1m]",
                "model_identity": "sonnet",
                "context_window": 1_000_000,
            }),
        );
        let (status, _) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(rx.try_recv().is_err());
        assert!(state
            .store
            .get("sess-1")
            .unwrap()
            .requested_selection
            .is_none());
    }

    /// A stand-in driver answering every status request the way the Claude
    /// stream driver would.
    fn fake_status_driver(state: &ApiState, id: &str) {
        use crate::session::provider_status::{InterruptReceipt, McpServer, StatusControl};
        let (tx, mut rx) = mpsc::unbounded_channel::<StatusControl>();
        state.store.register_managed_status_control(id, tx);
        tokio::spawn(async move {
            while let Some(control) = rx.recv().await {
                match control {
                    StatusControl::McpStatus { reply } => {
                        let _ = reply.send(Ok(vec![McpServer {
                            name: "w".into(),
                            status: "connected".into(),
                            error: None,
                        }]));
                    }
                    StatusControl::McpReconnect { reply, .. } => {
                        let _ = reply.send(Err("Server not found: w".into()));
                    }
                    StatusControl::FastMode { reply, .. } => {
                        let _ = reply.send(Ok(()));
                    }
                    StatusControl::Interrupt { reply } => {
                        let _ = reply.send(Ok(InterruptReceipt {
                            supported: true,
                            still_queued: vec!["u1".into()],
                            cancelled: vec![],
                        }));
                    }
                }
            }
        });
    }

    #[tokio::test]
    async fn sigint_on_claude_stream_answers_with_the_interrupt_receipt() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        state
            .store
            .set_transport("sess-1", crate::session::state::Transport::Stream);
        fake_status_driver(&state, "sess-1");
        let (status, body) = request(
            state,
            post_json("/sessions/sess-1/signal", json!({ "signal": "SIGINT" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["interrupt"],
            json!({ "supported": true, "still_queued": ["u1"], "cancelled": [] })
        );
    }

    #[tokio::test]
    async fn sigint_without_a_status_driver_keeps_the_plain_interrupt() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (itx, mut irx) = mpsc::unbounded_channel::<()>();
        state.store.register_managed_interrupt("sess-1", itx);
        let (status, body) = request(
            state,
            post_json("/sessions/sess-1/signal", json!({ "signal": "SIGINT" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("interrupt").is_none(), "{body}");
        assert!(irx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn status_routes_answer_with_the_drivers_verdict() {
        let state = test_state();
        // No such session / no driver.
        let (status, _) = request(
            state.clone(),
            post_json("/sessions/nope/mcp-status", json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, _) = request(
            state.clone(),
            post_json("/sessions/sess-1/fast-mode", json!({ "enabled": true })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);

        fake_status_driver(&state, "sess-1");
        let (status, body) = request(
            state.clone(),
            post_json("/sessions/sess-1/mcp-status", json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["mcp_servers"],
            json!([{ "name": "w", "status": "connected" }])
        );

        let (status, body) = request(
            state.clone(),
            post_json("/sessions/sess-1/fast-mode", json!({ "enabled": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "ok": true, "enabled": true }));
        let (status, _) = request(
            state.clone(),
            post_json("/sessions/sess-1/fast-mode", json!({ "enabled": "yes" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        // Reconnect: only a server the row lists; the CLI's refusal is a 502.
        let (status, _) = request(
            state.clone(),
            post_json("/sessions/sess-1/mcp-reconnect", json!({ "server": "w" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "w is not on the row yet");
        state.store.update_provider_status("sess-1", |s| {
            s.set_mcp_servers(vec![crate::session::provider_status::McpServer {
                name: "w".into(),
                status: "failed".into(),
                error: None,
            }])
        });
        let (status, body) = request(
            state,
            post_json("/sessions/sess-1/mcp-reconnect", json!({ "server": "w" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"], "Server not found: w");
    }
}
