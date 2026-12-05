//! Turn checkpoints (see `session::checkpoints`): list, one turn's diff,
//! restore (preview or apply, and Undo) and prune.

use super::*;
use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

use crate::session::checkpoints::{CheckpointError, RestoreRequest};

fn answer(result: Result<serde_json::Value, CheckpointError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(CheckpointError::BadRequest(error)) => {
            (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response()
        }
        Err(CheckpointError::NotFound(error)) => {
            (StatusCode::NOT_FOUND, Json(json!({"error": error}))).into_response()
        }
        Err(CheckpointError::Conflict(error)) => {
            (StatusCode::CONFLICT, Json(json!({"error": error}))).into_response()
        }
        Err(CheckpointError::Failed { message, undo }) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": message, "undo": undo})),
        )
            .into_response(),
    }
}

/// `GET /sessions/:id/checkpoints` — the session's recorded turns (with
/// their file counts), restore snapshots and recent skips.
pub(super) async fn get_checkpoints(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
) -> Response {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    answer(store.checkpoints().list(&store, Some(&db), &id).await)
}

/// `GET /sessions/:id/checkpoints/:turn/diff` — the files one turn changed
/// and its patch (capped at 1 MiB, `truncated` when cut).
pub(super) async fn get_turn_diff(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path((id, turn)): Path<(String, String)>,
) -> Response {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let Ok(turn) = turn.parse::<u64>() else {
        return (StatusCode::BAD_REQUEST, "invalid turn").into_response();
    };
    answer(store.checkpoints().turn_diff(&store, Some(&db), &id, turn).await)
}

/// `POST /sessions/:id/checkpoints/restore {turn | undo, apply?}` — what
/// putting the files back to before `turn` would do (or undoing an earlier
/// restore); with `apply`, do it. 409 while the session works.
pub(super) async fn post_restore_checkpoint(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<RestoreRequest>,
) -> Response {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    answer(store.checkpoints().restore(&store, Some(&db), &id, body).await)
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PrunePayload {
    #[serde(default)]
    all: bool,
}

/// `POST /sessions/:id/checkpoints/prune {all?}` — trim the session's refs to
/// the configured bound, or drop them all.
pub(super) async fn post_prune_checkpoints(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<PrunePayload>,
) -> Response {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    answer(store.checkpoints().prune(&store, Some(&db), &id, body.all).await)
}
