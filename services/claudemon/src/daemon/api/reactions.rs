//! `POST /sessions/:id/react {by, messageId, emoji}`: leave a reaction on a
//! message, change it, or take it back (`emoji: null`). It is kept and shown,
//! nothing more: no turn starts, and no pending card is answered (a card has
//! no message id).

use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

use super::*;
use crate::session::conversation::{ConversationItem, Message, Reactor, Refused};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReactPayload {
    by: Reactor,
    message_id: String,
    emoji: Option<String>,
}

/// `200 {ok, changed, emoji, previous, message: {id, text, at}}`; `400` for an
/// emoji outside the set or one's own message, `404` for a message this
/// conversation does not have.
pub(super) async fn post_react(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(body): Json<ReactPayload>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, Json(json!({ "ok": false, "error": error }))).into_response()
    };
    if !valid_session_id(&id) {
        return refuse(StatusCode::BAD_REQUEST, "invalid session id");
    }
    let source = retained_conversation(&store, &conv, &db, &id).await;
    settle_reactions(&conv, &db, &id).await;
    let named = |items: &[ConversationItem]| {
        items
            .iter()
            .rev()
            .filter(|item| item.message_id() == Some(body.message_id.as_str()))
            .find_map(ConversationItem::message)
    };
    let mut found = match source.snapshot(&id).await {
        Ok(items) => items.and_then(|items| named(&items)),
        Err(err) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err:#}")),
    };
    if found.is_none() && source.truncated(&id) {
        // It may be in the part of a long transcript only a page reads.
        let window = source.snapshot_window(&id, None, None, None).await;
        found = window
            .ok()
            .flatten()
            .and_then(|window| named(&window.items));
    }
    // A message no longer read (a long log let go of it) can still lose the
    // reaction it has.
    let held = || {
        let kept = conv.reaction(&id, &body.message_id, body.by)?;
        Some(Message {
            id: kept.message_id,
            author: match body.by {
                Reactor::User => Reactor::Agent,
                Reactor::Agent => Reactor::User,
            },
            text: kept.text,
            at: kept.message_at,
        })
    };
    let Some(message) = found.or_else(held) else {
        return refuse(
            StatusCode::NOT_FOUND,
            "that message is not in this conversation",
        );
    };
    let reacted = match conv.react(&id, &message, body.by, body.emoji.as_deref()) {
        Ok(reacted) => reacted,
        Err(Refused::Emoji) => {
            return refuse(StatusCode::BAD_REQUEST, "that is not one of the reactions")
        }
        Err(Refused::OwnMessage) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "a reaction goes on the other side's message",
            )
        }
    };
    if reacted.changed {
        let (owned, change) = (id.clone(), reacted.clone());
        let (by, message_id) = (body.by, message.id.clone());
        let kept = tokio::task::spawn_blocking(move || {
            for old in &change.dropped {
                db.remove_reaction(&owned, &old.message_id, old.by)?;
            }
            match &change.now {
                Some(now) => db.set_reaction(&owned, now),
                None => db.remove_reaction(&owned, &message_id, by),
            }
        })
        .await;
        if !matches!(kept, Ok(Ok(()))) {
            tracing::warn!(session = %id, ?kept, "keeping a reaction failed");
            // Shown now and gone after a restart would be worse than refused.
            let _ = conv.react(&id, &message, body.by, reacted.previous.as_deref());
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the reaction could not be saved",
            );
        }
    }
    Json(json!({
        "ok": true,
        "changed": reacted.changed,
        "emoji": body.emoji,
        "previous": reacted.previous,
        "message": { "id": message.id, "text": message.text, "at": message.at },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::session::conversation::tests::{transcript_fixture, two_turn_rows};
    use crate::session::SessionMode;

    fn state(db: &std::path::Path) -> ApiState {
        let db = Db::open(db).unwrap();
        let conv = ConversationStore::new();
        conv.save_chats_in(&crate::testtmp::db_path("reactions-chats"), &db);
        conv.restore_reactions(db.reactions());
        ApiState {
            store: SessionStore::new(),
            db,
            conv,
        }
    }

    async fn call(state: &ApiState, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = axum::http::Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(uri)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                body.map(|body| body.to_string()).unwrap_or_default(),
            ))
            .unwrap();
        let reply = router(state.clone()).oneshot(request).await.unwrap();
        let status = reply.status();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// A stopped Claude session with its transcript, as after a restart.
    fn stopped(state: &ApiState, transcript: &str) {
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: "s1".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(transcript.into()),
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        }]);
        assert_eq!(state.store.get("s1").unwrap().mode, SessionMode::Stopped);
    }

    #[tokio::test]
    async fn a_reaction_survives_a_restart_and_a_session_with_no_live_log() {
        let path = crate::testtmp::db_path("reactions");
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        let first = state(&path);
        stopped(&first, &transcript);
        let (_, read) = call(&first, "/sessions/s1/conversation", None).await;
        assert!(read["reactions"].is_null(), "{read}");
        assert_eq!(read["items"][1]["message_id"], "m1");
        let mine = read["items"][0]["message_id"].as_str().unwrap().to_owned();

        let react =
            |by: &str, id: &str, emoji: Value| json!({"by": by, "messageId": id, "emoji": emoji});
        let uri = "/sessions/s1/react";
        let (status, reply) = call(&first, uri, Some(react("user", "m1", json!("🎉")))).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["changed"], true);
        assert_eq!(reply["message"]["text"], "Noted where we left off.");
        assert_eq!(reply["message"]["at"], "2026-10-07T10:00:05Z");
        let (status, _) = call(&first, uri, Some(react("agent", &mine, json!("👍")))).await;
        assert_eq!(status, StatusCode::OK);
        for (refused, body) in [
            (StatusCode::BAD_REQUEST, react("user", "m1", json!("🚀"))),
            (StatusCode::BAD_REQUEST, react("user", &mine, json!("👍"))),
            (StatusCode::NOT_FOUND, react("user", "m2", json!("👍"))),
        ] {
            assert_eq!(call(&first, uri, Some(body)).await.0, refused);
        }

        // Another engine on the same store.
        let second = state(&path);
        stopped(&second, &transcript);
        let (_, read) = call(&second, "/sessions/s1/conversation", None).await;
        assert_eq!(
            read["reactions"]["items"],
            json!([
                {"message_id": "m1", "by": "user", "emoji": "🎉"},
                {"message_id": mine, "by": "agent", "emoji": "👍"},
            ])
        );
        // A reader that holds them is not sent them again.
        let version = read["reactions"]["version"].as_str().unwrap();
        let held = format!("/sessions/s1/conversation?since=2&reactions={version}");
        assert!(call(&second, &held, None).await.1["reactions"].is_null());
        // Changed, then taken back: one reaction, then none.
        call(&second, uri, Some(react("user", "m1", json!("👍")))).await;
        let (_, read) = call(&second, &held, None).await;
        assert_eq!(read["reactions"]["items"].as_array().unwrap().len(), 2);
        let (_, reply) = call(&second, uri, Some(react("user", "m1", Value::Null))).await;
        assert_eq!(reply["previous"], "👍");
        let kept = second.db.reactions();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].1.len(), 1, "only the agent's is left");
        // Taking the last one back still tells a reader that held it.
        call(&second, uri, Some(react("agent", &mine, Value::Null))).await;
        let (_, read) = call(&second, &held, None).await;
        assert_eq!(read["reactions"], json!({"version": "", "items": []}));
        // It started nothing and answered nothing.
        assert_eq!(second.store.get("s1").unwrap().mode, SessionMode::Stopped);
    }

    #[tokio::test]
    async fn forgetting_a_session_forgets_its_reactions() {
        let state = state(&crate::testtmp::db_path("reactions-forgotten"));
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        stopped(&state, &transcript);
        let body = json!({"by": "user", "messageId": "m1", "emoji": "👍"});
        call(&state, "/sessions/s1/react", Some(body)).await;
        let row = state.store.get("s1").unwrap();
        let facts = crate::store::history::HistoryFacts::from_state(&row);
        state.db.record_history(&[(facts, true)]).unwrap();
        let (status, _) = call(&state, "/sessions/s1/forget", Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(state.db.reactions().is_empty());
        assert!(state.conv.reactions("s1").is_empty());
    }
}
