//! `/handoff`: a handoff brief built from the conversation.

use super::*;
use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Default, Deserialize)]
pub(super) struct HandoffPayload {
    /// Skip writing the brief under `~/.workspacer/handoffs/` (default writes).
    #[serde(default)]
    pub(super) no_persist: bool,
}

/// Build a cross-provider handoff brief from the session's conversation —
/// the markdown a successor agent (any harness) reads to take the work over.
/// Persists to `~/.workspacer/handoffs/` unless `no_persist`; the response
/// carries both the markdown and the file path. Works for stopped sessions
/// too, as long as their conversation is still tailed/cached.
pub(super) async fn post_handoff(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(payload): Json<HandoffPayload>,
) -> impl IntoResponse {
    // `id` becomes part of the persisted brief's filename under
    // `~/.workspacer/handoffs/` — reject traversal-shaped ids up front.
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    // A paused/stopped session hands off from what its transcript retains:
    // all of it, where a view would read only the end.
    let source = whole_conversation(&store, &conv, &db, &id).await;
    let (_, items) = source.snapshot(&id).unwrap_or((0, Vec::new()));
    if items.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no conversation recorded for that session" })),
        )
            .into_response();
    }
    let state = store.get(&id);
    let markdown = crate::session::handoff::build_brief(&id, state.as_ref(), &items);
    let path = if payload.no_persist {
        None
    } else {
        match crate::session::handoff::persist_brief(&id, &markdown) {
            Ok(p) => Some(p.to_string_lossy().into_owned()),
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": format!("could not write handoff brief: {err}") })),
                )
                    .into_response();
            }
        }
    };
    Json(json!({ "ok": true, "markdown": markdown, "path": path })).into_response()
}

#[cfg(test)]
mod tests {

    use axum::http::StatusCode;

    use serde_json::{json, Value};

    use crate::session::conversation::ConversationItem;

    // for `oneshot`
    use crate::daemon::api::test_support::{post_json, request, test_state};

    // --- /handoff -----------------------------------------------------------

    #[tokio::test]
    async fn post_handoff_with_no_conversation_is_404() {
        let req = post_json("/sessions/nope/handoff", json!({ "no_persist": true }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], false);
    }

    #[tokio::test]
    async fn post_handoff_builds_a_brief_from_the_conversation() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.conv.push(
            "sess-1",
            vec![
                ConversationItem::UserMessage {
                    text: "add a test".into(),
                    uuid: None,
                    receipt_uuid: None,
                    timestamp: None,
                },
                ConversationItem::AssistantText {
                    text: "done".into(),
                    timestamp: None,
                },
            ],
        );
        // no_persist keeps the test off disk (~/.workspacer/handoffs).
        let req = post_json("/sessions/sess-1/handoff", json!({ "no_persist": true }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["markdown"].as_str().unwrap().contains("add a test"));
        assert_eq!(v["path"], Value::Null);
    }
}
