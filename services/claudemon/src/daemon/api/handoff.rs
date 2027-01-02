//! `/handoff`: a handoff brief built from the conversation.

use super::*;
use crate::session::{conversation::ConversationItem, handoff};
use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Default, Deserialize)]
pub(super) struct HandoffPayload {
    /// Skip writing the brief under `~/.workspacer/handoffs/` (default writes).
    #[serde(default)]
    pub(super) no_persist: bool,
    /// The sessions this one continues (a conversation that changed provider
    /// before), oldest first: their conversations are handed off with it.
    #[serde(default)]
    pub(super) earlier: Vec<String>,
}

/// One session's conversation, empty when nothing of it is left. An error is
/// a saved chat that cannot be read.
async fn part(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    id: &str,
) -> anyhow::Result<handoff::Part> {
    let source = retained_conversation(store, conv, db, id).await;
    let items = source.snapshot(id).await?.unwrap_or_default();
    let (provider, cwd) = match store.get(id) {
        Some(state) => (Some(state.provider.to_string()), state.cwd),
        None => match db.history_row(id).ok().flatten() {
            Some(row) => (Some(row.provider().to_string()), Some(row.cwd)),
            None => (None, None),
        },
    };
    Ok(handoff::Part {
        session_id: id.to_owned(),
        provider,
        cwd,
        truncated: source.truncated(id),
        items,
    })
}

/// Nothing was written, so nothing is left in doubt.
fn not_read(err: &anyhow::Error) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, format!("{err:#}")).into_response()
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
    if !valid_session_id(&id) || !payload.earlier.iter().all(|e| valid_session_id(e)) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let mut own = match part(&store, &conv, &db, &id).await {
        Ok(own) => own,
        Err(err) => return not_read(&err),
    };
    if own.items.is_empty() {
        // A session that is still starting has not recorded the message it was
        // launched with: its driver does, once it is up.
        own.items.extend(
            store
                .first_message(&id)
                .map(|text| ConversationItem::UserMessage {
                    text,
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                }),
        );
    }
    let mut parts = Vec::with_capacity(payload.earlier.len() + 1);
    for earlier in &payload.earlier {
        match part(&store, &conv, &db, earlier).await {
            Ok(part) => parts.push(part),
            Err(err) => return not_read(&err),
        }
    }
    parts.push(own);
    if parts.iter().all(|part| part.items.is_empty()) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no conversation recorded for that session" })),
        )
            .into_response();
    }
    let state = store.get(&id);
    handoff::strip_takeovers(&mut parts);
    let (markdown, path) = if payload.no_persist {
        let markdown = handoff::build_brief(&id, state.as_ref(), &parts, None);
        (markdown, None)
    } else {
        let written = handoff::handoffs_dir()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no home directory"))
            .and_then(|dir| handoff::persist(&dir, &id, state.as_ref(), &parts));
        match written {
            Ok((markdown, path)) => (markdown, Some(path.to_string_lossy().into_owned())),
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
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::AssistantText {
                    text: "done".into(),
                    message_id: None,
                    timestamp: None,
                    error: None,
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

    /// A session handed off while its agent is still starting: what it was
    /// launched with comes along, and so does what it continues.
    #[tokio::test]
    async fn post_handoff_of_a_starting_session_has_its_first_message() {
        let state = test_state();
        for id in ["first", "second", "third"] {
            state.store.register_managed(id, "/tmp/proj", "codex");
        }
        state.conv.push(
            "first",
            vec![ConversationItem::UserMessage {
                text: "rename the parser".into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
        assert!(state
            .store
            .queue_first_message("second", "now add a test", None));
        let ask = |id: &str| {
            post_json(
                &format!("/sessions/{id}/handoff"),
                json!({ "no_persist": true, "earlier": ["first"] }),
            )
        };
        let brief = async |id: &str| {
            let (status, body) = request(state.clone(), ask(id)).await;
            assert_eq!(status, StatusCode::OK);
            let v = serde_json::from_slice::<Value>(&body).unwrap();
            v["markdown"].as_str().unwrap().to_owned()
        };
        let queued = brief("second").await;
        assert!(queued.contains("rename the parser") && queued.contains("now add a test"));
        // Its driver took the message, but has not recorded it yet.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        state.store.register_managed_input("second", tx);
        assert!(brief("second").await.contains("now add a test"));
        // Once recorded it is there once.
        state.conv.push(
            "second",
            vec![ConversationItem::UserMessage {
                text: "now add a test".into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
        let recorded = brief("second").await;
        assert_eq!(
            recorded.matches("now add a test").count(),
            queued.matches("now add a test").count()
        );
        // Nothing was said to this one, but what it continues still counts.
        assert!(brief("third").await.contains("rename the parser"));
    }

    /// The sessions a conversation continued before this one come with it,
    /// oldest first; one that cannot name a file is refused.
    #[tokio::test]
    async fn post_handoff_includes_the_sessions_this_one_continues() {
        let state = test_state();
        for (id, provider, text) in [
            ("first", "claude", "rename the parser"),
            ("second", "codex", "now add a test"),
        ] {
            state.store.register_managed(id, "/tmp/proj", provider);
            state.conv.push(
                id,
                vec![ConversationItem::UserMessage {
                    text: text.into(),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                }],
            );
        }
        let ask = |earlier: Value| {
            post_json(
                "/sessions/second/handoff",
                json!({ "no_persist": true, "earlier": earlier }),
            )
        };
        let (status, body) = request(state.clone(), ask(json!(["first"]))).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        let brief = v["markdown"].as_str().unwrap();
        assert!(brief.find("rename the parser") < brief.find("now add a test"));
        assert!(brief.contains("`first` (claude)"), "{brief}");
        let (status, _) = request(state, ask(json!(["../first"]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
