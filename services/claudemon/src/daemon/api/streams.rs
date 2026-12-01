//! SSE streams: conversation, events, hooks and status line.

use std::{convert::Infallible, time::Duration};

use super::*;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

/// Global SSE feed of conversation deltas across all sessions — the content
/// counterpart to `/hooks/stream`. Each frame is a `ConversationDelta`.
pub(super) async fn conversation_stream(
    State(conv): State<ConversationStore>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = conv.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|res| match res {
        Ok(delta) => match serde_json::to_string(&delta) {
            Ok(json) => Some(Ok(Event::default().event("conversation.delta").data(json))),
            Err(err) => {
                tracing::warn!(?err, "failed to serialize conversation delta");
                None
            }
        },
        Err(err) => {
            tracing::warn!(?err, "conversation sse subscriber lagged");
            None
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

pub(super) async fn event_stream(
    State(store): State<SessionStore>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = store.subscribe();
    let stream = BroadcastStream::new(rx)
        .then(|res| async move {
            match res {
                Ok(update) => {
                    match tokio::task::spawn_blocking(move || serialize_session_update(update))
                        .await
                    {
                        Ok(Ok(json)) => {
                            Some(Ok(Event::default().event("session.update").data(json)))
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(?err, "failed to serialize session update");
                            None
                        }
                        Err(err) => {
                            tracing::warn!(?err, "session update serialization task panicked");
                            None
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(?err, "sse subscriber lagged");
                    // State transitions (especially SessionEnd) may have no
                    // later event to expose a gap. Tell consumers to reconcile
                    // authoritative session state instead of staying stale.
                    Some(Ok(Event::default()
                        .event("session.resync")
                        .data(r#"{"event":"Resync","reason":"lagged"}"#)))
                }
            }
        })
        .filter_map(|event| event);
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

pub(super) async fn hook_stream(
    State(store): State<SessionStore>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = store.subscribe_hooks();
    let stream = BroadcastStream::new(rx).filter_map(|res| match res {
        Ok(hook) => match serde_json::to_string(&hook) {
            Ok(json) => Some(Ok(Event::default().event("hook").data(json))),
            Err(err) => {
                tracing::warn!(?err, "failed to serialize hook event");
                None
            }
        },
        Err(err) => {
            tracing::warn!(?err, "hook sse subscriber lagged");
            None
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

pub(super) async fn status_line_stream(
    State(store): State<SessionStore>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = store.subscribe_status_lines();
    let stream = BroadcastStream::new(rx).filter_map(|res| match res {
        Ok(update) => match serde_json::to_string(&update) {
            Ok(json) => Some(Ok(Event::default().event("statusline").data(json))),
            Err(err) => {
                tracing::warn!(?err, "failed to serialize statusline update");
                None
            }
        },
        Err(err) => {
            tracing::warn!(?err, "statusline sse subscriber lagged");
            None
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::Value;

    use crate::daemon::api::test_support::{get, request, test_state};
    use tower::ServiceExt; // for `oneshot`

    #[tokio::test]
    async fn state_stream_signals_lag_instead_of_silently_losing_a_terminal_event() {
        let state = test_state();
        let response = router(state.clone()).oneshot(get("/events")).await.unwrap();
        // Don't poll the response body until the subscription has overflowed.
        state
            .store
            .register_managed("lost-exit", "/tmp/proj", "codex");
        assert!(state.store.deregister_managed("lost-exit", 1));
        for i in 0..300 {
            state
                .store
                .register_managed(&format!("other-{i}"), "/tmp/proj", "codex");
        }
        let mut stream = response.into_body().into_data_stream();
        let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame = std::str::from_utf8(&frame).unwrap();
        assert!(frame.contains("session.resync"), "{frame}");
        assert!(frame.contains(r#""event":"Resync""#), "{frame}");
        // Reconciliation can see even an unused, stopped session.
        let (_, body) = request(
            state,
            get("/sessions?include_archived=true&include_empty=true"),
        )
        .await;
        let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
        assert!(rows
            .iter()
            .any(|row| row["session_id"] == "lost-exit" && row["mode"] == "stopped"));
    }
}
