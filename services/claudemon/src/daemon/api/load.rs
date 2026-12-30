//! What each session's processes use of this machine.

use super::*;
use axum::Json;
use serde_json::json;

/// `GET /sessions/load`: `{sessions: [Load]}`, heaviest first, for every
/// session this engine knows that has processes here; see
/// [`crate::session_load`]. CPU use is a difference between two calls, so the
/// first after a while says `null`. A held pre-warm is no session yet and is
/// left out.
pub(super) async fn get_load(State(store): State<SessionStore>) -> Response {
    let Ok(mut loads) = tokio::task::spawn_blocking(crate::session_load::sample).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    loads.retain(|load| store.get(&load.id).is_some());
    Json(json!({ "sessions": loads })).into_response()
}

#[cfg(all(test, unix))]
mod tests {
    use super::test_support::{get, request, test_state};
    use serde_json::Value;

    #[tokio::test]
    async fn only_sessions_the_engine_knows_are_listed() {
        let children: Vec<_> = ["load-known", "load-prewarm"]
            .into_iter()
            .map(|session| {
                let child = std::process::Command::new("/bin/sleep")
                    .arg("60")
                    .spawn()
                    .unwrap();
                crate::session_load::note_agent(session, child.id());
                child
            })
            .collect();
        let state = test_state();
        state.store.register_managed("load-known", "/w", "claude");
        // Another test may have asked within the second an answer holds for.
        let mut known = None;
        for _ in 0..30 {
            let (status, body) = request(state.clone(), get("/sessions/load")).await;
            assert_eq!(status, 200);
            let body: Value = serde_json::from_slice(&body).unwrap();
            let sessions = body["sessions"].as_array().unwrap().clone();
            assert!(sessions.iter().all(|s| s["id"] != "load-prewarm"));
            known = sessions.into_iter().find(|s| s["id"] == "load-known");
            if known.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        for mut child in children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let known = known.expect("the known session");
        assert_eq!(known["processes"], 1);
        assert_eq!(known["programs"][0]["name"], "sleep");
    }
}
