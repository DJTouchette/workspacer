//! `POST /sessions/:id/ask-fork {question}`: ask a read-only, one-shot fork
//! of a running Claude stream session one question (see
//! [`crate::providers::claude_stream::ask`]). The session itself is neither
//! messaged nor interrupted.

use super::*;
use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

use crate::providers::claude_stream::{ask, SpawnConfig};
use crate::session::store::{ManagedSessionControl, SessionControlAction};

#[derive(Debug, Deserialize)]
pub(super) struct AskForkPayload {
    pub(super) question: String,
}

/// `200 {ok: true, result}`; `400` for a bad question; `409` when the
/// session has no driver to fork from; `422` when the fork gave no answer
/// (nothing was changed, so asking again is safe).
pub(super) async fn post_ask_fork(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<AskForkPayload>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, Json(json!({ "ok": false, "error": error }))).into_response()
    };
    if !valid_session_id(&id) {
        return refuse(StatusCode::BAD_REQUEST, "invalid session id");
    }
    let question = body.question.trim();
    if question.is_empty() || question.len() > ask::MAX_QUESTION {
        return refuse(
            StatusCode::BAD_REQUEST,
            "question must be 1 to 16384 bytes of text",
        );
    }
    const NO_DRIVER: &str = "asking a fork needs a running stream-transport Claude session";
    let Some(control) = store.managed_session_control(&id) else {
        return refuse(StatusCode::CONFLICT, NO_DRIVER);
    };
    let (reply, verdict) = tokio::sync::oneshot::channel();
    let action = SessionControlAction::LaunchConfig;
    if control
        .send(ManagedSessionControl { action, reply })
        .is_err()
    {
        return refuse(StatusCode::CONFLICT, NO_DRIVER);
    }
    let config = match tokio::time::timeout(maintenance::SESSION_CONTROL_TIMEOUT, verdict).await {
        Ok(Ok(Ok(config))) => config,
        Ok(Ok(Err(error))) => return refuse(StatusCode::CONFLICT, &error),
        _ => return refuse(StatusCode::CONFLICT, NO_DRIVER),
    };
    let Ok(mut config) = serde_json::from_value::<SpawnConfig>(config) else {
        return refuse(StatusCode::CONFLICT, NO_DRIVER);
    };
    if let Some(now) = crate::daemon::spawn::claude_conversation(&store, &db, &id).await {
        config.session_id = now;
    }
    let transcript = store
        .get(&id)
        .and_then(|session| session.transcript_path)
        .map(Into::into);
    match ask::ask(&store, config, transcript, question, ask::ASK_TIMEOUT).await {
        Ok(answer) => {
            tracing::info!(
                session = %id,
                requests = answer.requests,
                cache_read = answer.usage.cache_read_tokens,
                cache_write = answer.usage.cache_write_tokens,
                cost_usd = answer.cost_usd,
                elapsed_ms = answer.duration_ms,
                "asked a read-only fork"
            );
            Json(json!({ "ok": true, "result": answer })).into_response()
        }
        Err(error) => refuse(StatusCode::UNPROCESSABLE_ENTITY, &format!("{error:#}")),
    }
}
