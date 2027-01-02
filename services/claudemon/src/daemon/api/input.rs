//! Input routes: raw PTY `/input` and `/message` (text, delivery, images).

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
use crate::session::{MessageOutcome, SessionStore};

#[derive(Debug, Deserialize)]
pub(super) struct InputPayload {
    /// Plain text (will be sent verbatim).
    pub(super) text: Option<String>,
    /// base64-encoded bytes (alternative to `text`).
    pub(super) bytes_b64: Option<String>,
    /// If true and `text` is set, append `\n`.
    #[serde(default = "default_true")]
    pub(super) newline: bool,
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) async fn post_input(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<InputPayload>,
) -> impl IntoResponse {
    let Some(handle) = store.wrapper(&id) else {
        return (StatusCode::NOT_FOUND, "no wrapper attached to that session").into_response();
    };

    let raw = if let Some(b64) = payload.bytes_b64 {
        match B64.decode(b64.as_bytes()) {
            Ok(v) => v,
            Err(_) => return (StatusCode::BAD_REQUEST, "bad base64").into_response(),
        }
    } else if let Some(mut text) = payload.text {
        if payload.newline && !text.ends_with('\n') {
            text.push('\n');
        }
        text.into_bytes()
    } else {
        return (StatusCode::BAD_REQUEST, "expected `text` or `bytes_b64`").into_response();
    };

    // Raw keystrokes mean the composer is no longer exclusively ours — any
    // in-flight submit-verify ladder must stand down (see `note_client_input`),
    // and nothing may be rubbed out behind them.
    store.note_client_input(&id, &raw);
    if handle
        .tx
        .send(WrapperMessage::Input {
            bytes: B64.encode(&raw),
        })
        .is_err()
    {
        return (StatusCode::GONE, "wrapper disconnected").into_response();
    }
    Json(json!({ "ok": true, "bytes": raw.len() })).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct MessagePayload {
    pub(super) text: String,
    /// How the message lands on a running managed session (`"steer"` |
    /// `"now"`); absent is `"steer"`. An unknown value is a 422 from the
    /// extractor rather than a silent downgrade.
    #[serde(default)]
    pub(super) delivery: crate::session::Delivery,
    /// `"human"` (default) or `"agent"`: only a human's `now` may claim
    /// `origin: {kind: "human"}` on Claude stream.
    #[serde(default)]
    pub(super) sender: crate::session::MessageSender,
    /// The uuid to stamp on the message's provider frame, so a caller that
    /// loses this reply still knows which delivery receipt
    /// (`message_receipts`) is its message. Must be a UUID; absent, one is
    /// minted. Reported back as `message_uuid` for Claude stream sessions,
    /// the only driver that stamps it.
    #[serde(default)]
    pub(super) uuid: Option<String>,
    /// Uploads (`files.upload` paths) to show the agent ahead of `text`;
    /// confined and capped by [`crate::session::images`].
    #[serde(default)]
    pub(super) images: Vec<ImageRef>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ImageRef {
    pub(super) path: String,
}

/// How long a message waits for the driver of a session that was just
/// started. Well inside the embedded client's command timeout, after which a
/// sender could no longer tell whether its message was delivered.
const DRIVER_START: std::time::Duration = std::time::Duration::from_secs(10);

pub(super) async fn post_message(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<MessagePayload>,
) -> impl IntoResponse {
    // The store owns the policy: every live mode accepts the message — sent
    // through the settle+verify pipeline when the prompt is up, queued and
    // flushed on the next `Input` transition otherwise (cold start, mid-turn,
    // or an open approval/question dialog). Only a stopped session rejects.
    // See `SessionStore::submit_message`.
    let uuid = match payload.uuid.as_deref().map(uuid::Uuid::parse_str) {
        None => uuid::Uuid::new_v4(),
        Some(Ok(uuid)) => uuid,
        Some(Err(_)) => {
            return (StatusCode::BAD_REQUEST, "uuid must be a UUID").into_response();
        }
    }
    .hyphenated()
    .to_string();
    // Before anything below asks how this session takes messages.
    store.driver_started(&id, DRIVER_START).await;
    // Only the Claude stream driver stamps the uuid on its frame; reporting
    // one for any other session would name a message no receipt will name.
    let stamped = store.get(&id).is_some_and(|state| {
        crate::providers::adapter::session_adapter(&state).stamps_message_uuids()
    });
    use crate::session::images::{self, ImageUse};
    let paths: Vec<String> = payload.images.into_iter().map(|i| i.path).collect();
    let usage = store.image_use(&id);
    // Confining, reading, sniffing and copying are file I/O: off the workers.
    let images = if paths.is_empty() {
        Vec::new()
    } else {
        let dir = images::upload_dir();
        match tokio::task::spawn_blocking(move || images::prepare_in(&paths, usage, &dir)).await {
            Ok(Ok(images)) => images,
            Ok(Err(error)) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": error })),
                )
                    .into_response()
            }
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "image preparation failed",
                )
                    .into_response()
            }
        }
    };
    // The client asked for images; say when they went as path markers.
    let markers = !images.is_empty() && usage == ImageUse::Markers;
    let copies = images.clone();
    let outcome = store.submit_message_full(
        &id,
        payload.text,
        payload.delivery,
        payload.sender,
        Some(uuid.clone()),
        images,
    );
    if !matches!(outcome, MessageOutcome::Sent | MessageOutcome::Queued) {
        images::discard(&copies);
    }
    let accepted = |mut body: Value| {
        if stamped {
            body["message_uuid"] = json!(uuid);
        }
        if markers {
            body["imagesAsMarkers"] = json!(true);
        }
        Json(body).into_response()
    };
    match outcome {
        MessageOutcome::Sent => accepted(json!({ "ok": true })),
        MessageOutcome::Queued => accepted(json!({ "ok": true, "queued": true })),
        MessageOutcome::Rejected(mode) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "session has ended and cannot accept chat input",
                "mode": mode,
                "expected": "input",
            })),
        )
            .into_response(),
        MessageOutcome::NoSession => (StatusCode::NOT_FOUND, "session not found").into_response(),
        MessageOutcome::NoWrapper => {
            (StatusCode::NOT_FOUND, "no wrapper attached to that session").into_response()
        }
        MessageOutcome::WrapperGone => (StatusCode::GONE, "wrapper disconnected").into_response(),
        MessageOutcome::QueueFull => (
            StatusCode::SERVICE_UNAVAILABLE,
            "session input queue is full",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {

    use axum::http::StatusCode;

    use serde_json::{json, Value};

    use tokio::sync::mpsc;
    // for `oneshot`
    use crate::daemon::api::test_support::{next_input, post_json, request, test_state, wrapper};

    // --- /message right after a spawn -----------------------------------------

    /// The spawn has answered and the driver is not up yet: the message waits
    /// for it instead of being refused.
    #[tokio::test]
    async fn a_message_sent_before_the_driver_is_up_waits_for_it() {
        let state = test_state();
        state.store.register_managed("new", "/w", "claude");
        let sending = tokio::spawn(request(
            state.clone(),
            post_json("/sessions/new/message", json!({ "text": "hi" })),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!sending.is_finished(), "waits for the driver");
        let (tx, mut rx) = mpsc::unbounded_channel();
        state.store.register_managed_input("new", tx);
        let (status, _) = sending.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rx.try_recv().unwrap(), "hi");
        assert!(rx.try_recv().is_err(), "delivered once");
    }

    /// A driver that never came up: refused as any stopped session, at once.
    #[tokio::test]
    async fn a_message_to_a_session_that_failed_to_start_is_refused() {
        let state = test_state();
        let generation = state.store.claim_generation("new");
        state.store.register_managed("new", "/w", "claude");
        let sending = tokio::spawn(request(
            state.clone(),
            post_json("/sessions/new/message", json!({ "text": "hi" })),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(state.store.deregister_managed("new", generation));
        let (status, _) = tokio::time::timeout(std::time::Duration::from_secs(5), sending)
            .await
            .expect("no longer waits")
            .unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
    }

    // --- /input -------------------------------------------------------------

    #[tokio::test]
    async fn post_input_without_wrapper_is_404() {
        let req = post_json("/sessions/nope/input", json!({ "text": "hi" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"no wrapper attached to that session");
    }

    #[tokio::test]
    async fn post_input_with_neither_text_nor_bytes_is_400() {
        let state = test_state();
        let (h, _rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json("/sessions/sess-1/input", json!({ "newline": true }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"expected `text` or `bytes_b64`");
    }

    #[tokio::test]
    async fn post_input_bad_base64_is_400() {
        let state = test_state();
        let (h, _rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/input",
            json!({ "bytes_b64": "not!base64!" }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"bad base64");
    }

    #[tokio::test]
    async fn post_input_text_forwards_a_frame() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/input",
            json!({ "text": "hi", "newline": false }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["bytes"], 2);
        assert_eq!(next_input(&mut rx), b"hi");
    }

    // --- /message -----------------------------------------------------------

    #[tokio::test]
    async fn post_message_unknown_session_is_404() {
        let req = post_json("/sessions/nope/message", json!({ "text": "hi" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    #[tokio::test]
    async fn post_message_on_stopped_session_conflicts() {
        // register + deregister leaves a resumable but Stopped session (no managed
        // input channel), which is the only mode that rejects a chat message.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let _ = state.store.deregister_managed("sess-1", 1);
        let req = post_json("/sessions/sess-1/message", json!({ "text": "hi" }));
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["error"].is_string());
        assert_eq!(v["mode"], "stopped");
        assert_eq!(v["expected"], "input");
    }

    #[tokio::test]
    async fn post_message_on_managed_session_forwards_prompt() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        state.store.register_managed_input("sess-1", tx);
        let req = post_json(
            "/sessions/sess-1/message",
            json!({ "text": "do the thing" }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["ok"], true);
        assert_eq!(rx.try_recv().unwrap(), "do the thing");
    }

    #[tokio::test]
    async fn post_message_carries_delivery_to_a_delivery_aware_driver() {
        use crate::session::{Delivery, ManagedPrompt};
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        state.store.register_managed_prompt("sess-1", tx);
        for (body, delivery) in [
            (json!({ "text": "a" }), Delivery::Steer),
            (json!({ "text": "b", "delivery": "steer" }), Delivery::Steer),
            (json!({ "text": "c", "delivery": "now" }), Delivery::Now),
        ] {
            let text = body["text"].as_str().unwrap().to_string();
            let (status, _) =
                request(state.clone(), post_json("/sessions/sess-1/message", body)).await;
            assert_eq!(status, StatusCode::OK);
            let prompt = rx.try_recv().unwrap();
            assert!(prompt.uuid.is_some(), "every send names its frame uuid");
            assert_eq!(
                prompt,
                ManagedPrompt {
                    text,
                    delivery,
                    sender: crate::session::MessageSender::Human,
                    uuid: prompt.uuid.clone(),
                    images: Vec::new(),
                }
            );
        }
        // An unknown delivery is refused, never downgraded to a plain send.
        let (status, _) = request(
            state,
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "d", "delivery": "later" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn post_message_attaches_confined_uploads_and_refuses_any_other_path() {
        use crate::session::ManagedPrompt;
        let uploads = crate::session::images::tests::UploadDir::new();
        let dir = uploads.path.clone();
        let upload = dir.join("m-1-abcdef01.png");
        std::fs::write(&upload, crate::session::images::tests::png(2, 2)).unwrap();
        let path = upload.to_string_lossy().into_owned();

        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        state.store.register_managed_prompt("sess-1", tx);
        let (status, _) = request(
            state.clone(),
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "look", "images": [{ "path": path }] }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let prompt = rx.try_recv().unwrap();
        assert_eq!(prompt.text, "look");
        assert_eq!(prompt.images.len(), 1);
        assert_eq!(prompt.images[0].media_type, "image/png");
        assert_eq!(prompt.images[0].path, upload);
        assert!(
            !prompt.images[0].data.is_empty(),
            "Claude reads the bytes inline"
        );

        // Any path that is not an upload is refused before the driver sees it.
        for refused in [
            json!([{ "path": "/etc/passwd" }]),
            json!([{ "path": dir.join("notes.png") }]),
            json!([{ "path": path, "extra": true }]),
            json!(["bare-string"]),
        ] {
            let (status, _) = request(
                state.clone(),
                post_json(
                    "/sessions/sess-1/message",
                    json!({ "text": "x", "images": refused }),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        }
        assert!(rx.try_recv().is_err());

        // Codex reads a daemon-owned copy, never the client's file.
        state.store.register_managed("sess-3", "/tmp/proj", "codex");
        let (tx, mut codex_rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        state.store.register_managed_prompt("sess-3", tx);
        let (status, body) = request(
            state.clone(),
            post_json(
                "/sessions/sess-3/message",
                json!({ "text": "look", "images": [{ "path": path }] }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(serde_json::from_slice::<Value>(&body)
            .unwrap()
            .get("imagesAsMarkers")
            .is_none());
        let codex = codex_rx.try_recv().unwrap();
        assert!(codex.images[0].owned_copy());
        assert!(codex.images[0].data.is_empty());
        assert_eq!(codex.images[0].source, upload);
        crate::session::images::discard(&codex.images);

        // A text-only driver is told where the file is instead, and the
        // reply says the images went as markers.
        state.store.register_managed("sess-2", "/tmp/proj", "pi");
        let (tx, mut text_rx) = mpsc::unbounded_channel::<String>();
        state.store.register_managed_input("sess-2", tx);
        let (status, body) = request(
            state,
            post_json(
                "/sessions/sess-2/message",
                json!({ "text": "look", "images": [{ "path": path }] }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["imagesAsMarkers"],
            true
        );
        assert_eq!(
            text_rx.try_recv().unwrap(),
            format!("[Image: {}]\nlook", upload.display())
        );
    }

    #[tokio::test]
    async fn post_message_names_an_agent_sender() {
        use crate::session::{Delivery, ManagedPrompt, MessageSender};
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        state.store.register_managed_prompt("sess-1", tx);
        let (status, _) = request(
            state,
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "x", "delivery": "now", "sender": "agent" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let prompt = rx.try_recv().unwrap();
        assert_eq!(
            prompt,
            ManagedPrompt {
                text: "x".into(),
                delivery: Delivery::Now,
                sender: MessageSender::Agent,
                uuid: prompt.uuid.clone(),
                images: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn post_message_stamps_the_callers_uuid_and_reports_it_for_claude_stream() {
        use crate::session::ManagedPrompt;
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        state.store.register_managed_prompt("sess-1", tx);
        let uuid = "0A1B2C3D-0000-4000-8000-00000000000F";
        // Not yet a stream row: the uuid reaches the driver, but is not
        // reported — no receipt will ever name it.
        let (status, body) = request(
            state.clone(),
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "x", "uuid": uuid }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("message_uuid").is_none(), "{body}");
        assert_eq!(
            rx.try_recv().unwrap().uuid.as_deref(),
            Some("0a1b2c3d-0000-4000-8000-00000000000f")
        );
        state
            .store
            .set_transport("sess-1", crate::session::state::Transport::Stream);
        let (status, body) = request(
            state.clone(),
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "y", "uuid": uuid }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["message_uuid"], "0a1b2c3d-0000-4000-8000-00000000000f");
        // Minted when absent, and the minted one is what the driver got.
        let (_, body) = request(
            state.clone(),
            post_json("/sessions/sess-1/message", json!({ "text": "z" })),
        )
        .await;
        rx.try_recv().unwrap();
        let minted = rx.try_recv().unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["message_uuid"].as_str(), minted.uuid.as_deref());
        // Not a UUID: refused, nothing sent.
        let (status, _) = request(
            state,
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "w", "uuid": "../x" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_text_only_driver_still_takes_a_now_delivery_as_a_send() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "opencode");
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        state.store.register_managed_input("sess-1", tx);
        let (status, _) = request(
            state,
            post_json(
                "/sessions/sess-1/message",
                json!({ "text": "hi", "delivery": "now" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rx.try_recv().unwrap(), "hi");
    }
}
