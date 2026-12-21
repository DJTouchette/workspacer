//! `POST /sessions/prewarm` and `/sessions/prewarm/discard` at the router:
//! what is refused, what is skipped, and that a pre-warm publishes nothing.
use axum::http::StatusCode;
use serde_json::{json, Value};

use crate::daemon::api::test_support::{get, post_json, request, test_state};

fn payload(cwd: &std::path::Path, bin: &str) -> Value {
    json!({
        "provider": "claude", "cwd": cwd, "bin": bin, "resume": "paused-1",
        "warm": "tok", "env": {"CLAUDE_CONFIG_DIR": cwd.join("config")},
    })
}

fn scratch() -> std::path::PathBuf {
    let dir = crate::testtmp::dir().join(format!("prewarm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    dir
}

/// A provider stand-in that waits on its stdin and says nothing.
#[cfg(unix)]
fn quiet_bin(dir: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("quiet-claude");
    std::fs::write(
        &path,
        "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.300 (Claude Code)'; exit 0;; esac\nexec cat >/dev/null\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

async fn post(state: &crate::daemon::api::ApiState, uri: &str, body: Value) -> (StatusCode, Value) {
    let (status, body) = request(state.clone(), post_json(uri, body)).await;
    let body =
        serde_json::from_slice(&body).unwrap_or_else(|_| json!(String::from_utf8_lossy(&body)));
    (status, body)
}

#[tokio::test]
async fn a_prewarm_that_is_not_a_plain_claude_resume_is_refused() {
    let state = test_state();
    let dir = scratch();
    for (change, why) in [
        (json!({"provider": "codex"}), "only Claude"),
        (json!({"warm": null}), "warm token"),
        (json!({"resume": null}), "only a resume"),
        (json!({"fork": true}), "only a resume"),
        (json!({"first_message": "hi"}), "no message"),
        (json!({"session_id": "other"}), "its own session"),
    ] {
        let mut body = payload(&dir, "/bin/sh");
        for (key, value) in change.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, answer) = post(&state, "/sessions/prewarm", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{change}");
        assert!(answer.as_str().unwrap().contains(why), "{change}: {answer}");
    }
    assert!(state.store.list().is_empty());
}

#[tokio::test]
async fn a_live_session_or_a_session_start_hook_is_not_prewarmed() {
    let state = test_state();
    let dir = scratch();
    state
        .store
        .register_managed("paused-1", &dir.to_string_lossy(), "claude");
    let (status, answer) = post(&state, "/sessions/prewarm", payload(&dir, "/bin/sh")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, json!({"prewarmed": false, "reason": "live"}));

    let state = test_state();
    std::fs::create_dir_all(dir.join(".claude")).unwrap();
    std::fs::write(
        dir.join(".claude/settings.json"),
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"true"}]}]}}"#,
    )
    .unwrap();
    let (status, answer) = post(&state, "/sessions/prewarm", payload(&dir, "/bin/sh")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answer,
        json!({"prewarmed": false, "reason": "session-start-hook"})
    );
    assert_eq!(state.store.warm.session(), None);

    let state = test_state();
    let reference = crate::execution::EngineRef {
        id: "unknown".into(),
        ..Default::default()
    };
    state
        .db
        .claim_execution_lease("paused-1", None, &reference)
        .unwrap();
    let (_, answer) = post(&state, "/sessions/prewarm", payload(&scratch(), "/bin/sh")).await;
    assert_eq!(answer, json!({"prewarmed": false, "reason": "engine"}));
}

#[cfg(unix)]
#[tokio::test]
async fn a_prewarm_publishes_nothing_and_is_discarded_on_request() {
    let state = test_state();
    let dir = scratch();
    let bin = quiet_bin(&dir);
    let (status, answer) = post(&state, "/sessions/prewarm", payload(&dir, &bin)).await;
    assert_eq!(
        (status, answer),
        (StatusCode::OK, json!({"prewarmed": true}))
    );
    assert_eq!(state.store.warm.session().as_deref(), Some("paused-1"));
    assert!(state.store.list().is_empty(), "no row");
    assert!(
        state.db.execution_lease("paused-1").unwrap().is_none(),
        "no lease"
    );

    let (_, answer) = post(
        &state,
        "/sessions/prewarm/discard",
        json!({"session_id": "other"}),
    )
    .await;
    assert_eq!(
        answer,
        json!({"discarded": false}),
        "only the session named"
    );
    let (_, answer) = post(
        &state,
        "/sessions/prewarm/discard",
        json!({"session_id": "paused-1"}),
    )
    .await;
    assert_eq!(answer, json!({"discarded": true}));
    assert_eq!(state.store.warm.session(), None);
    let (_, answer) = post(&state, "/sessions/prewarm/discard", json!({})).await;
    assert_eq!(answer, json!({"discarded": false}));
}

/// A spawn that presents the pre-warm's token but is refused before it can
/// claim it (here, an unusable cwd) discards that pre-warm at once, rather
/// than leaving its CLI held until the TTL.
#[cfg(unix)]
#[tokio::test]
async fn a_spawn_refused_before_its_claim_discards_the_prewarm_it_names() {
    let state = test_state();
    let dir = scratch();
    let bin = quiet_bin(&dir);
    let (_, answer) = post(&state, "/sessions/prewarm", payload(&dir, &bin)).await;
    assert_eq!(answer, json!({"prewarmed": true}));
    assert_eq!(state.store.warm.sessions(), ["paused-1"]);

    let mut spawn = payload(&dir.join("gone"), &bin);
    spawn["first_message"] = json!("hi");
    let (status, _) = post(&state, "/sessions/spawn-managed", spawn).await;
    assert!(status.is_client_error(), "{status}");
    assert!(state.store.warm.sessions().is_empty(), "discarded");
    assert!(state.store.list().is_empty());
}

/// A discard names the pre-warm by its token: another token leaves it.
#[cfg(unix)]
#[tokio::test]
async fn a_discard_by_token_takes_only_that_prewarm() {
    let state = test_state();
    let dir = scratch();
    let bin = quiet_bin(&dir);
    let (_, answer) = post(&state, "/sessions/prewarm", payload(&dir, &bin)).await;
    assert_eq!(answer, json!({"prewarmed": true}));
    let (_, answer) = post(
        &state,
        "/sessions/prewarm/discard",
        json!({"session_id": "paused-1", "token": "older"}),
    )
    .await;
    assert_eq!(answer, json!({"discarded": false}));
    assert_eq!(state.store.warm.sessions(), ["paused-1"]);
    let (_, answer) = post(
        &state,
        "/sessions/prewarm/discard",
        json!({"session_id": "paused-1", "token": "tok"}),
    )
    .await;
    assert_eq!(answer, json!({"discarded": true}));
    assert!(state.store.warm.sessions().is_empty());
}

/// A linked worktree's layout as the admission fence reads it: `wt/.git`
/// names `gitdirs/wt`. Returns `(worktree, gitdir)`.
fn linked_worktree(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let (worktree, gitdir) = (dir.join("wt"), dir.join("gitdirs").join("wt"));
    std::fs::create_dir_all(worktree.join("config")).unwrap();
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    (worktree, gitdir)
}

/// A held pre-warm does not hold the worktree's maintenance fence (so
/// worktree creation and cleanup are not refused for as long as it is
/// held); instead it is listed, with its directory, for cleanup to treat as
/// in use. While maintenance holds the fence, a pre-warm there is refused.
#[cfg(unix)]
#[tokio::test]
async fn a_held_prewarm_is_listed_for_cleanup_and_never_blocks_maintenance() {
    use crate::daemon::WorktreeMaintenance;
    let state = test_state();
    let dir = scratch();
    let bin = quiet_bin(&dir);
    let (worktree, gitdir) = linked_worktree(&dir);

    let (status, listed) = request(state.clone(), get("/sessions/prewarm/held")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&listed).unwrap(), json!([]));

    let mut body = payload(&worktree, &bin);
    body["env"] = json!({"CLAUDE_CONFIG_DIR": worktree.join("config")});
    let (_, answer) = post(&state, "/sessions/prewarm", body.clone()).await;
    assert_eq!(answer, json!({"prewarmed": true}));
    let (status, listed) = request(state.clone(), get("/sessions/prewarm/held")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&listed).unwrap(),
        json!([{"session_id": "paused-1", "cwd": worktree.to_string_lossy()}])
    );
    let lease = WorktreeMaintenance::acquire_git_dir(&gitdir)
        .expect("a held pre-warm leaves the maintenance fence free");

    // Maintenance holds the fence: a pre-warm there is refused, and the
    // one already held is left alone.
    body["warm"] = json!("tok-2");
    body["resume"] = json!("paused-2");
    let (_, answer) = post(&state, "/sessions/prewarm", body).await;
    assert_eq!(
        answer,
        json!({"prewarmed": false, "reason": "worktree-busy"})
    );
    assert_eq!(state.store.warm.sessions(), ["paused-1"]);
    drop(lease);

    let (_, answer) = post(&state, "/sessions/prewarm/discard", json!({})).await;
    assert_eq!(answer, json!({"discarded": true}));
    let (_, listed) = request(state.clone(), get("/sessions/prewarm/held")).await;
    assert_eq!(serde_json::from_slice::<Value>(&listed).unwrap(), json!([]));
}
