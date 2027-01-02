//! Request helpers shared by the handler test suites.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::Value;

use super::*;
use crate::protocol::WrapperMessage;
use crate::session::store::WrapperHandle;
use axum::body::Body;
use axum::http::Request;
use tokio::sync::mpsc;
use tower::ServiceExt; // for `oneshot`

/// A wrapper handle plus the receiver, so a test can assert exactly which
/// input/signal/resize frames a handler forwarded to the child. Mirrors the
/// store-side `handle_with_rx` helper.
pub(super) fn wrapper() -> (WrapperHandle, mpsc::UnboundedReceiver<WrapperMessage>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (WrapperHandle { tx }, rx)
}

/// Decode the next `Input` frame's bytes, asserting one is present.
pub(super) fn next_input(rx: &mut mpsc::UnboundedReceiver<WrapperMessage>) -> Vec<u8> {
    match rx.try_recv().expect("expected a wrapper frame") {
        WrapperMessage::Input { bytes } => B64.decode(bytes).expect("valid base64"),
        other => panic!("expected Input frame, got {other:?}"),
    }
}

/// Build an `ApiState` backed by a throwaway on-disk SQLite db and empty
/// in-memory stores. Each call gets a fresh db file so tests don't share
/// state. This is the seam future handler tests build on: register whatever
/// the handler reads (sessions, conversation) on `state.store`/`state.conv`
/// before dispatching a request.
pub(super) fn test_state() -> ApiState {
    let db_path = crate::testtmp::db_path("api-test");
    let db = Db::open(&db_path).expect("open test db");
    let conv = ConversationStore::new();
    conv.save_chats_in(&crate::testtmp::db_path("api-test-chats"), &db);
    ApiState {
        store: SessionStore::new(),
        db,
        conv,
    }
}

/// Dispatch one request through the full router (layers + routing) and
/// return the status plus the response body as bytes. Uses tower's
/// `oneshot`, the idiomatic axum handler-test path — no socket is bound.
pub(super) async fn request(state: ApiState, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let resp = router(state).oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("collect body");
    (status, bytes.to_vec())
}

pub(super) fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

pub(super) fn post_json(uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}
