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
    answer(
        store
            .checkpoints()
            .turn_diff(&store, Some(&db), &id, turn)
            .await,
    )
}

/// `POST /sessions/:id/checkpoints/restore {turn | undo, apply?,
/// previewTree?}` — what putting the files back to before `turn` would do
/// (or undoing an earlier restore), with its `previewTree` confirm token (a
/// hash of the snapshot compared and the files it would delete); with
/// `apply` and that token, do it. 409 while the session works or when the
/// files, or what restoring would delete, changed since the preview.
pub(super) async fn post_restore_checkpoint(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<RestoreRequest>,
) -> Response {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    answer(
        store
            .checkpoints()
            .restore(&store, Some(&db), &id, body)
            .await,
    )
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
    answer(
        store
            .checkpoints()
            .prune(&store, Some(&db), &id, body.all)
            .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::{get, post_json, request, test_state};
    use crate::session::checkpoints::tests_support::{refs_of, Fixture};
    use crate::session::{PendingOwner, PendingWrite, Provider, SessionMode};
    use serde_json::Value;
    use std::time::Duration;

    async fn until_recorded(state: &ApiState, id: &str) -> Value {
        for _ in 0..500 {
            let (status, body) =
                request(state.clone(), get(&format!("/sessions/{id}/checkpoints"))).await;
            assert_eq!(status, StatusCode::OK);
            let list: Value = serde_json::from_slice(&body).unwrap();
            if list["working"] == false && list["turns"].as_array().is_some_and(|t| !t.is_empty()) {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("the turn was never recorded");
    }

    /// One agent turn that rewrites `a.txt`, recorded.
    async fn one_turn(state: &ApiState, fx: &Fixture, id: &str) -> Value {
        state
            .store
            .set_managed_mode(id, SessionMode::Responding, PendingWrite::Keep);
        tokio::time::sleep(Duration::from_millis(300)).await;
        fx.write("a.txt", "agent\n");
        state.store.set_managed_mode(
            id,
            SessionMode::Input,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        until_recorded(state, id).await
    }

    /// The four routes end to end: list, diff, restore preview/apply/undo
    /// (409 while working), prune; bad ids and unknown sessions refused.
    #[tokio::test]
    async fn checkpoint_routes_list_diff_restore_and_prune() {
        let fx = Fixture::new();
        let state = test_state();
        crate::session::checkpoints::spawn(state.store.clone(), state.conv.clone());
        let id = "sess-http";
        state
            .store
            .register_managed(id, fx.top.to_str().unwrap(), Provider::Codex);

        for uri in [
            "/sessions/a..b/checkpoints",
            "/sessions/x/checkpoints/abc/diff",
        ] {
            let (status, _) = request(state.clone(), get(uri)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        }
        let (status, _) = request(state.clone(), get("/sessions/nobody/checkpoints")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        state
            .store
            .set_managed_mode(id, SessionMode::Responding, PendingWrite::Keep);
        let (status, _) = request(
            state.clone(),
            post_json(
                &format!("/sessions/{id}/checkpoints/restore"),
                serde_json::json!({"turn": 1}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "refused while working");

        let list = one_turn(&state, &fx, id).await;
        let turn = list["turns"][0]["turn"].as_u64().unwrap();
        assert_eq!(list["turns"][0]["files"], 1);

        let (status, body) = request(
            state.clone(),
            get(&format!("/sessions/{id}/checkpoints/{turn}/diff")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let diff: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(diff["files"][0]["path"], "a.txt");
        assert!(diff["patch"].as_str().unwrap().contains("+agent"));
        let (status, _) = request(
            state.clone(),
            get(&format!("/sessions/{id}/checkpoints/99/diff")),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let restore = |body: Value| {
            request(
                state.clone(),
                post_json(&format!("/sessions/{id}/checkpoints/restore"), body),
            )
        };
        let (status, body) = restore(serde_json::json!({"turn": turn})).await;
        assert_eq!(status, StatusCode::OK);
        let preview: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(preview["applied"], false);
        assert_eq!(preview["restore"], serde_json::json!(["a.txt"]));
        assert_eq!(fx.read("a.txt").unwrap(), "agent\n");
        let (status, _) = restore(serde_json::json!({"turn": turn, "apply": true})).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "applying names its preview"
        );
        fx.write("a.txt", "agent, then the user\n");
        let (status, _) = restore(serde_json::json!({
            "turn": turn, "apply": true, "previewTree": preview["previewTree"]
        }))
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "changed since the preview");
        assert_eq!(fx.read("a.txt").unwrap(), "agent, then the user\n");
        let (_, body) = restore(serde_json::json!({"turn": turn})).await;
        let preview: Value = serde_json::from_slice(&body).unwrap();
        let (status, body) = restore(serde_json::json!({
            "turn": turn, "apply": true, "previewTree": preview["previewTree"]
        }))
        .await;
        assert_eq!(status, StatusCode::OK);
        let applied: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(fx.read("a.txt").unwrap(), "one\ntwo\nthree\n");
        let (_, body) = restore(serde_json::json!({"undo": applied["undo"]})).await;
        let preview: Value = serde_json::from_slice(&body).unwrap();
        let (status, _) = restore(serde_json::json!({
            "undo": applied["undo"], "apply": true, "previewTree": preview["previewTree"]
        }))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fx.read("a.txt").unwrap(), "agent, then the user\n");
        let (status, _) = restore(serde_json::json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = request(
            state.clone(),
            post_json(
                &format!("/sessions/{id}/checkpoints/prune"),
                serde_json::json!({"all": true}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let pruned: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            pruned["deleted"], 4,
            "two turn refs and two restore snapshots"
        );
        assert!(refs_of(&fx).is_empty());
    }

    /// `/sessions/:id/forget` drops the session's checkpoint refs with it.
    #[tokio::test]
    async fn forgetting_a_session_drops_its_checkpoints() {
        let fx = Fixture::new();
        let state = test_state();
        crate::session::checkpoints::spawn(state.store.clone(), state.conv.clone());
        let id = "sess-forget";
        state
            .store
            .register_managed(id, fx.top.to_str().unwrap(), Provider::Codex);
        one_turn(&state, &fx, id).await;
        assert_eq!(refs_of(&fx).len(), 2);
        state
            .store
            .set_managed_mode(id, SessionMode::Stopped, PendingWrite::Keep);
        let (status, _) = request(
            state.clone(),
            post_json(&format!("/sessions/{id}/forget"), serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        for _ in 0..200 {
            if refs_of(&fx).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("forget left checkpoint refs behind: {:?}", refs_of(&fx));
    }
}
