//! `POST /sessions/:id/items {items}`: what the Hub knows of a chat and nobody
//! said in it. A board was published, a pull request or a ticket attached,
//! another agent started. They go to the chat's end, or behind the message that
//! is being written; one the chat has already is left out.

use std::time::Duration;

use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use super::*;
use crate::session::conversation::{ConversationItem, Opens, Via};
use crate::session::SessionMode;

/// The most of them at once, and how long one may be (bytes of JSON).
const MOST: usize = 100;
const LONGEST: usize = 16 * 1024;
/// How long the answer waits for them to be on the disk.
const SAVED_WITHIN: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
pub(super) struct ItemsPayload {
    /// As `contracts/schemas/chat-item.schema.json` has them.
    items: Vec<Value>,
}

/// The item that `value` is, or what is wrong with it.
fn item_of(value: Value) -> Result<ConversationItem, String> {
    if value.to_string().len() > LONGEST {
        return Err("an item is too long".into());
    }
    let item: ConversationItem =
        serde_json::from_value(value).map_err(|err| format!("not an item: {err}"))?;
    let opens = match &item {
        ConversationItem::Board { .. } => Opens::Board,
        ConversationItem::PullRequest { .. } | ConversationItem::Ticket { .. } => Opens::Url,
        ConversationItem::Agent { .. } => Opens::Session,
        _ => return Err("only a board, pull_request, ticket or agent can be added".into()),
    };
    let linked = item.linked().ok_or("it links to nothing")?;
    if linked.via != Via::Hub {
        return Err("`via` has to be \"hub\"".into());
    }
    if linked.id.trim().is_empty() {
        return Err("`id` is empty".into());
    }
    let target = linked.link.target.as_str();
    let is_web = target.starts_with("https://") || target.starts_with("http://");
    if linked.link.open != opens || target.is_empty() || (opens == Opens::Url && !is_web) {
        return Err("`link` is not one for its kind".into());
    }
    let is_time = |at: &String| {
        use time::format_description::well_known::Rfc3339;
        time::OffsetDateTime::parse(at, &Rfc3339).is_ok()
    };
    if !linked.timestamp.as_ref().is_none_or(is_time) {
        return Err("`timestamp` is not RFC 3339".into());
    }
    Ok(item)
}

/// `200 {ok}`; `400` for an item that cannot be one, and then none is added;
/// `404` for a session without a chat; `503` for a chat that cannot be read
/// whole now.
pub(super) async fn post_items(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<ItemsPayload>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, Json(json!({ "ok": false, "error": error }))).into_response()
    };
    if !valid_session_id(&id) {
        return refuse(StatusCode::BAD_REQUEST, "invalid session id");
    }
    if body.items.is_empty() || body.items.len() > MOST {
        return refuse(StatusCode::BAD_REQUEST, "between 1 and 100 items at once");
    }
    let items: Result<Vec<_>, _> = body.items.into_iter().map(item_of).collect();
    let items = match items {
        Ok(items) => items,
        Err(wrong) => return refuse(StatusCode::BAD_REQUEST, &wrong),
    };
    // A chat from before chats were saved is read from its file first: a log
    // that begins with this would stand in for all of it.
    retained_conversation(&store, &conv, &db, &id).await;
    let runs = { store.get(&id) }.is_some_and(|state| state.mode != SessionMode::Stopped);
    if !runs && conv.is_part(&id) {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "this chat cannot be read whole now",
        );
    }
    if !runs && !conv.has_chat(&id) {
        return refuse(StatusCode::NOT_FOUND, "no chat of that session");
    }
    // It may read what the chat names from the disk.
    let added = tokio::task::spawn_blocking(move || {
        conv.put_beside(&id, items);
        // The Hub says it once, and no agent says it again.
        if !conv.save_now(&id, SAVED_WITHIN) {
            tracing::debug!(%id, "what the hub added to a chat is not saved yet");
        }
    })
    .await;
    match added {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => {
            tracing::error!(?err, "adding items to a chat panicked");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the items could not be added",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::{get, request, test_state};

    async fn post(state: &ApiState, id: &str, body: Value) -> StatusCode {
        let request_ = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/sessions/{id}/items"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        request(state.clone(), request_).await.0
    }

    fn board() -> Value {
        json!({
            "kind": "board", "id": "b1", "title": "Load", "revision": 1, "via": "hub",
            "by": {"who": "agent"}, "link": {"open": "board", "target": "b1"},
        })
    }

    #[tokio::test]
    async fn what_the_hub_knows_goes_into_the_chat() {
        let state = test_state();
        state.store.register_managed("s", "/repo", "claude");
        for _ in 0..2 {
            assert_eq!(
                post(&state, "s", json!({"items": [board()]})).await,
                StatusCode::OK
            );
        }
        let (_, read) = request(state.clone(), get("/sessions/s/conversation")).await;
        let read: Value = serde_json::from_slice(&read).unwrap();
        assert_eq!(read["items"].as_array().unwrap().len(), 1, "{read}");
        assert_eq!(read["items"][0]["title"], "Load");
        assert!(read["items"][0]["timestamp"].is_string());
    }

    /// The Hub says it once.
    #[tokio::test]
    async fn what_was_taken_in_is_on_the_disk() {
        let path = crate::testtmp::db_path("api-test-items");
        let engine = || {
            let mut state = test_state();
            state.conv = crate::session::conversation::ConversationStore::new();
            state.conv.save_chats_in(&path, &state.db);
            state
        };
        let state = engine();
        state.store.register_managed("s", "/repo", "claude");
        state.conv.open_chat("s", "claude", Some("/repo"), None);
        let added = post(&state, "s", json!({"items": [board()]})).await;
        assert_eq!(added, StatusCode::OK);
        state.conv.close_chats_as_killed();
        drop(state);

        let state = engine();
        let chat = state.conv.whole_chat("s").unwrap();
        assert_eq!(chat.map(|chat| chat.items.len()), Some(1));
    }

    #[tokio::test]
    async fn nothing_else_goes_in() {
        let state = test_state();
        state.store.register_managed("s", "/repo", "claude");
        let with = |name: &str, value: Value| {
            let mut item = board();
            item[name] = value;
            item
        };
        let link = |open: &str, target: &str| json!({"open": open, "target": target});
        for wrong in [
            json!({"kind": "user_message", "text": "do it"}),
            with("id", json!("")),
            with("via", json!("text")),
            with("timestamp", json!("yesterday")),
            with("title", json!("x".repeat(LONGEST))),
            with("link", link("url", "https://x.org")),
            with("link", link("board", "")),
            json!({
                "kind": "ticket", "id": "x/A-1", "key": "A-1", "action": "attached", "via": "hub",
                "by": {"who": "user"}, "link": link("url", "javascript:alert(1)"),
            }),
        ] {
            let body = json!({"items": [board(), wrong]});
            let status = post(&state, "s", body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}");
        }
        let none = post(&state, "s", json!({"items": []})).await;
        assert_eq!(none, StatusCode::BAD_REQUEST);
        assert!(!state.conv.has_chat("s"));
        let unknown = post(&state, "nobody", json!({"items": [board()]})).await;
        assert_eq!(unknown, StatusCode::NOT_FOUND);
    }
}
