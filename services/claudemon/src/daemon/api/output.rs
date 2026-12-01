//! Terminal surface: output buffer, raw byte stream and resize.

use std::{convert::Infallible, time::Duration};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::json;

use crate::protocol::WrapperMessage;
use crate::session::SessionStore;

#[derive(Debug, Deserialize)]
pub(super) struct ResizePayload {
    pub(super) cols: u16,
    pub(super) rows: u16,
}

pub(super) async fn post_resize(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
    Json(payload): Json<ResizePayload>,
) -> impl IntoResponse {
    let Some(handle) = store.wrapper(&id) else {
        return (StatusCode::NOT_FOUND, "no wrapper attached").into_response();
    };
    if handle
        .tx
        .send(WrapperMessage::Resize {
            cols: payload.cols,
            rows: payload.rows,
        })
        .is_err()
    {
        return (StatusCode::GONE, "wrapper disconnected").into_response();
    }
    store.note_term_size(&id, payload.cols, payload.rows);
    Json(json!({ "ok": true, "cols": payload.cols, "rows": payload.rows })).into_response()
}

pub(super) async fn get_output(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store.output_snapshot(&id).await {
        Some(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Json(json!({ "bytes": bytes.len(), "text": text })).into_response()
        }
        None => (StatusCode::NOT_FOUND, "no buffer for that session").into_response(),
    }
}

pub(super) async fn stream_bytes(
    State(store): State<SessionStore>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some((snapshot, rx)) = store.snapshot_and_subscribe(&id).await else {
        return (StatusCode::NOT_FOUND, "no buffer for that session").into_response();
    };

    // Drive the receiver directly (not via BroadcastStream) so a lag can `await`
    // a fresh snapshot to repaint from. First event replays the ring buffer so
    // reconnecting/attaching clients see prior terminal output.
    let mut rx = rx;
    let stream = async_stream::stream! {
        if !snapshot.is_empty() {
            yield Ok::<_, Infallible>(Event::default().event("pty.bytes").data(B64.encode(&snapshot)));
        }
        loop {
            match rx.recv().await {
                Ok(chunk) => {
                    yield Ok(Event::default().event("pty.bytes").data(B64.encode(&chunk)));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // The client fell behind and the ring dropped `n` chunks. Raw
                    // bytes have no seq to resync, and a dropped mid-escape chunk
                    // corrupts the terminal silently. Recover client-transparently:
                    // full terminal reset (RIS, `\x1bc`) + the current buffer, so
                    // the terminal clears and repaints instead of rendering a hole.
                    tracing::warn!(session = %id, dropped = n, "byte stream lagged; repainting from snapshot");
                    let repaint = store.output_snapshot(&id).await.unwrap_or_default();
                    let mut bytes = b"\x1bc".to_vec();
                    bytes.extend_from_slice(&repaint);
                    yield Ok(Event::default().event("pty.bytes").data(B64.encode(&bytes)));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };

    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

#[cfg(test)]
mod tests {

    use axum::http::StatusCode;

    use serde_json::{json, Value};

    use crate::protocol::WrapperMessage;

    // for `oneshot`
    use crate::daemon::api::test_support::{get, post_json, request, test_state, wrapper};

    #[tokio::test]
    async fn get_output_unknown_session_is_404() {
        let (status, body) = request(test_state(), get("/sessions/nope/output")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"no buffer for that session");
    }

    #[tokio::test]
    async fn get_output_registered_session_is_empty_buffer() {
        // A managed session gets an (empty) output buffer at registration, so the
        // viewer-attach path works uniformly even though it never emits bytes.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, body) = request(state, get("/sessions/sess-1/output")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["bytes"], 0);
        assert_eq!(v["text"], "");
    }

    // --- /resize ------------------------------------------------------------

    #[tokio::test]
    async fn post_resize_without_wrapper_is_404() {
        let req = post_json("/sessions/nope/resize", json!({ "cols": 80, "rows": 24 }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"no wrapper attached");
    }

    #[tokio::test]
    async fn post_resize_forwards_and_records_size() {
        let state = test_state();
        let (h, mut rx) = wrapper();
        state.store.register_wrapper("sess-1", "/w", h);
        let req = post_json(
            "/sessions/sess-1/resize",
            json!({ "cols": 120, "rows": 40 }),
        );
        let (status, body) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["cols"], 120);
        assert_eq!(v["rows"], 40);
        match rx.try_recv().expect("a resize frame") {
            WrapperMessage::Resize { cols, rows } => {
                assert_eq!((cols, rows), (120, 40))
            }
            other => panic!("expected Resize frame, got {other:?}"),
        }
    }
}
