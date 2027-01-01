//! `POST /sessions/:id/account`: a Claude session goes on on another of the
//! user's accounts. Its own step, never part of a resume, so only the hub's
//! `sessions.endAndResume {profileId}` (a press) moves one.
use axum::{extract::Path, Json};
use serde::Deserialize;
use serde_json::json;

use super::*;
use crate::session::account_usage::{default_config_root, normalize_root};
use crate::session::state::transcript_id;
use crate::session::{account_move, claude_subagents, transcript, SessionMode};

#[derive(Debug, Deserialize)]
pub(super) struct AccountPayload {
    /// The account's config folder; empty for the default login.
    #[serde(default)]
    config_dir: String,
    /// Record that the session is there now. Without it the conversation is
    /// only copied, which a session may still be running for.
    #[serde(default)]
    settle: bool,
}

pub(super) async fn post_account(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Json(payload): Json<AccountPayload>,
) -> impl IntoResponse {
    match move_account(&store, &db, &id, &payload.config_dir, payload.settle).await {
        Ok(from) => Json(json!({ "ok": true, "from": from })).into_response(),
        Err(problem) => (StatusCode::CONFLICT, problem).into_response(),
    }
}

/// Copy session `id`'s conversation to the config folder `to`, where the CLI
/// looks for it, and with `settle` go on from that copy. Answers the folder it
/// was in. Refused, changing nothing, when it cannot come along: the CLI would
/// start without it.
async fn move_account(
    store: &SessionStore,
    db: &Db,
    id: &str,
    to: &str,
    settle: bool,
) -> Result<String, String> {
    let row = db.history_row(id).ok().flatten();
    let state = store.get(id);
    let provider = state.as_ref().map(|state| state.provider.is_claude());
    if provider == Some(false) || (state.is_none() && row.is_none()) {
        return Err("only a Claude session this engine knows changes account".into());
    }
    let live = |state: &crate::session::SessionState| state.mode != SessionMode::Stopped;
    if settle && state.as_ref().is_some_and(live) {
        return Err("the session is still running on its account; end it first".into());
    }
    let next = normalize_root(to);
    let folder = |root: &str| match root {
        "" => default_config_root(),
        root => root.to_owned(),
    };
    let last = state
        .as_ref()
        .and_then(|state| state.config_root.clone())
        .or_else(|| row.as_ref()?.config_root.clone())
        .map(|root| normalize_root(&root));
    if last.as_ref() == Some(&next) {
        return Ok(folder(&next));
    }
    // After a `/clear` in another than its own, which a resume goes on from.
    let goes_on = crate::daemon::spawn::claude_transcripts(store, db, id).await;
    let goes_on = goes_on.into_iter().next();
    let recorded = [
        state.as_ref().and_then(|s| s.transcript_path.clone()),
        row.and_then(|row| row.transcript_path),
    ]
    .into_iter()
    .flatten()
    .find(|path| {
        let path = std::path::Path::new(path);
        // Any other is not known to follow its own, and a resume reads that.
        path.file_stem().is_some_and(|stem| stem == id)
            && transcript::path_is_allowed(path)
            && path.is_file()
    });
    let found = match (goes_on.or(recorded), &state) {
        (Some(path), _) => Some(path),
        (None, Some(state)) => claude_subagents::discover_parent(state).await,
        (None, None) => None,
    };
    let Some(found) = found else {
        if state.is_some_and(|state| !state.conversation_recorded()) {
            // Never used: there is nothing to bring.
            return Ok(folder(last.as_deref().unwrap_or_default()));
        }
        return Err("its conversation was not found, so it cannot go on elsewhere".into());
    };
    let from = match last {
        Some(root) => folder(&root),
        None => std::path::Path::new(&found)
            .ancestors()
            .nth(3)
            .map(|root| root.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let to = std::path::PathBuf::from(folder(&next));
    transcript::allow_root(to.join("projects"));
    let (moved, root, history) = (id.to_owned(), next.clone(), db.clone());
    let path = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let conversation = transcript_id(&found).unwrap_or(&moved);
        let path = account_move::copy_session(found.as_ref(), conversation, &to)?;
        let text = path.to_string_lossy().into_owned();
        if settle {
            history.move_account(&moved, &root, &text)?;
            // The history's own copy follows it, or it would serve the old one.
            if let Err(error) =
                crate::store::history::copy_transcript(&history, &moved, "claude", &path)
            {
                tracing::warn!(session = %moved, %error, "history copy not updated");
            }
        }
        Ok(text)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("its conversation could not be copied: {error:#}"))?;
    if settle {
        store.set_account(id, &next, &path);
        tracing::info!(session = %id, %path, "session goes on on another account");
    }
    Ok(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::*;
    use serde_json::Value;

    /// Copied while it runs, settled once it ended, and back again; refused
    /// when its conversation is nowhere.
    #[tokio::test]
    async fn a_session_takes_its_conversation_to_another_account_and_back() {
        let app = test_state();
        let dir = tempfile::tempdir().unwrap();
        let (home, work) = (dir.path().join("home"), dir.path().join("work"));
        let own = home.join("projects/-w/fid.jsonl");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(&own, "{\"type\":\"user\"}\n").unwrap();
        // What `/clear` in its terminal went on with is not its own.
        let cleared = own.with_file_name("other.jsonl");
        std::fs::write(&cleared, "{}\n").unwrap();
        app.store.register_managed("fid", "/w", "claude");
        app.store
            .set_account("fid", &home.to_string_lossy(), &cleared.to_string_lossy());
        let there = work.join("projects/-w/fid.jsonl");
        let go = |root: &std::path::Path, settle: bool| {
            let body = json!({"config_dir": root, "settle": settle});
            request(app.clone(), post_json("/sessions/fid/account", body))
        };
        let (status, body) = go(&work, false).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let answer: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(answer["from"], json!(home));
        assert!(there.is_file());
        let state = app.store.get("fid").unwrap();
        assert_eq!(state.config_root.as_deref(), home.to_str(), "only copied");

        assert_eq!(go(&work, true).await.0, StatusCode::CONFLICT, "still runs");
        let generation = app.store.spawn_generation("fid");
        assert!(app.store.deregister_managed("fid", generation));
        assert_eq!(go(&work, true).await.0, StatusCode::OK);
        let state = app.store.get("fid").unwrap();
        assert_eq!(state.config_root.as_deref(), work.to_str());
        assert_eq!(state.transcript_path.as_deref(), there.to_str());

        std::fs::write(&there, "{\"type\":\"user\"}\n{}\n").unwrap();
        assert_eq!(go(&home, true).await.0, StatusCode::OK);
        assert_eq!(std::fs::read(&own).unwrap(), std::fs::read(&there).unwrap());

        std::fs::remove_file(&own).unwrap();
        std::fs::remove_file(&there).unwrap();
        app.store.note_conversation_on_record("fid");
        assert_eq!(go(&work, true).await.0, StatusCode::CONFLICT);
        let state = app.store.get("fid").unwrap();
        assert_eq!(state.config_root.as_deref(), home.to_str());
    }
}
