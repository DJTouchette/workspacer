//! Conversations started outside Workspacer, with plain `claude` or `codex`
//! in a terminal, and continued here in a copy.
//!
//! Resuming one in place would have the CLI append to a transcript that is
//! not ours, so the only way in is a fork: Claude's `--fork-session` under
//! our own session id, Codex's `thread/fork`. Nothing here opens the
//! original for writing, and a fork that cannot be made is refused rather
//! than turned into a resume.
//!
//! Claude writes the copy with its first message. A session closed before
//! that has nothing of its own to resume, so its next launch copies again.

use std::collections::HashSet;
use std::path::Path;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::spawn::{ForkPlan, SpawnManagedPayload};
use crate::providers::codex_rollout;
use crate::session::{Provider, SessionState, SessionStore};
use crate::store::Db;

/// Where the original is. The hub finds the file itself; no client names one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Claude's session id, or Codex's thread id.
    pub session: String,
    pub transcript: String,
}

/// Turn the resume of a session whose copy was never written back into the
/// fork it began as.
pub(super) async fn copy_again_if_unwritten(
    store: &SessionStore,
    payload: &mut SpawnManagedPayload,
    session_id: &str,
) {
    if payload.fork || payload.resume.as_deref() != Some(session_id) {
        return;
    }
    let Some(source) = payload.outside.clone() else {
        return;
    };
    if copy_written(store, payload, session_id).await {
        return;
    }
    tracing::info!(session = %session_id, "nothing was said in this copy yet; copying the original again");
    payload.resume = Some(source.session);
    payload.fork = true;
    // It still carries on that conversation, which is what this asks for.
    payload.require_resume = false;
}

/// Whether session `id` has a conversation of its own to resume.
pub(super) async fn copy_written(
    store: &SessionStore,
    payload: &SpawnManagedPayload,
    id: &str,
) -> bool {
    if payload.provider != Provider::Claude {
        return codex_rollout::thread_for(id).is_some();
    }
    let known = store.get(id);
    // Something was said, unless all there is is a message its failed start
    // never read. The history can put a deleted transcript back.
    if known
        .as_ref()
        .is_some_and(SessionState::conversation_recorded)
        && !store.start_failed(id)
    {
        return true;
    }
    let mut state =
        known.unwrap_or_else(|| SessionState::new(id.to_owned(), Some(payload.cwd.clone())));
    state.provider = Provider::Claude;
    crate::session::claude_subagents::discover_parent(&state)
        .await
        .is_some()
}

/// The fork of `source`, read from the file the hub found it in.
pub(super) async fn fork_plan(
    provider: &Provider,
    source: &str,
    outside: &Source,
) -> Result<ForkPlan, (StatusCode, String)> {
    let refuse = |problem: &str| (StatusCode::CONFLICT, problem.to_string());
    let path = Path::new(&outside.transcript);
    let named = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem == source || stem.ends_with(&format!("-{source}")));
    if outside.session != source || !named {
        return Err((
            StatusCode::BAD_REQUEST,
            "the transcript is not that conversation's".into(),
        ));
    }
    let seed = match provider {
        Provider::Claude => {
            crate::session::conversation::replay_transcript(&outside.transcript).await
        }
        Provider::Codex => {
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                std::fs::metadata(&path).map(|_| codex_rollout::replay_conversation(&path))
            })
            .await
            .unwrap_or_else(|err| Err(std::io::Error::other(err)))
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "only Claude and Codex conversations can be continued in a copy".into(),
            ))
        }
    };
    let seed = seed.map_err(|err| {
        tracing::warn!(?err, transcript = %outside.transcript, "an outside conversation could not be read");
        refuse("the original conversation could not be read; it may have been deleted")
    })?;
    if seed.is_empty() {
        return Err(refuse("the original conversation has nothing to continue"));
    }
    Ok(ForkPlan {
        thread: (*provider == Provider::Codex).then(|| source.to_owned()),
        seed,
        ..ForkPlan::default()
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct Asked {
    ids: Vec<String>,
}

/// `POST /history/known {ids}`: which of these provider conversation ids are
/// already sessions here, `{known: [id…]}`: a live or stopped session's own
/// id, the transcript a hook named for one, or a Codex session's thread. A
/// Claude session proven never used is left out: it has nothing to show.
pub(super) async fn post_known(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Json(asked): Json<Asked>,
) -> impl IntoResponse {
    let found = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
        let live = store.list();
        let unused: HashSet<&str> = live
            .iter()
            .filter(|state| state.is_empty_stopped())
            .map(|state| state.session_id.as_str())
            .collect();
        let mut known = db.history_ids()?;
        known.extend(codex_rollout::recorded_threads());
        for state in &live {
            known.insert(state.session_id.clone());
            known.extend(
                state
                    .transcript_path
                    .as_deref()
                    .and_then(|path| Path::new(path).file_stem()?.to_str().map(str::to_owned)),
            );
        }
        Ok(asked
            .ids
            .into_iter()
            .filter(|id| known.contains(id) && !unused.contains(id.as_str()))
            .collect())
    })
    .await;
    match found {
        Ok(Ok(known)) => Json(json!({ "known": known })).into_response(),
        Ok(Err(err)) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(provider: &str, id: &str, source: &str, transcript: &Path) -> SpawnManagedPayload {
        serde_json::from_value(json!({
            "provider": provider, "cwd": "/work", "session_id": id, "resume": id,
            "outside": {"session": source, "transcript": transcript},
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_claude_conversation_is_read_from_the_file_it_was_found_in() {
        let (dir, path) = crate::session::conversation::tests::transcript_fixture(&[
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"hello"}}),
            json!({"type":"assistant","uuid":"a1","message":{"id":"m","role":"assistant","content":[{"type":"text","text":"hi"}]}}),
        ]);
        let id = "resumable".to_owned();
        let source = Source {
            session: id.clone(),
            transcript: path.clone(),
        };
        let plan = fork_plan(&Provider::Claude, &id, &source).await.unwrap();
        assert_eq!(plan.seed.len(), 2);
        assert_eq!(plan.thread, None);
        // Another conversation's file, one that has gone, one with nothing in it.
        assert_eq!(
            fork_plan(&Provider::Claude, "other", &source)
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        std::fs::write(&path, "").unwrap();
        assert!(fork_plan(&Provider::Claude, &id, &source)
            .await
            .unwrap_err()
            .1
            .contains("nothing to continue"));
        drop(dir);
        assert!(fork_plan(&Provider::Claude, &id, &source)
            .await
            .unwrap_err()
            .1
            .contains("could not be read"));
    }

    #[tokio::test]
    async fn a_codex_thread_is_forked_by_its_own_id() {
        let dir = tempfile::tempdir().unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let path = dir
            .path()
            .join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(
            &path,
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}).to_string() + "\n",
        )
        .unwrap();
        let source = Source {
            session: thread.clone(),
            transcript: path.to_string_lossy().into(),
        };
        let plan = fork_plan(&Provider::Codex, &thread, &source).await.unwrap();
        assert_eq!(plan.thread.as_deref(), Some(thread.as_str()));
        assert_eq!(plan.seed.len(), 1);
    }

    /// A copy nothing was said in has no transcript: resuming it copies the
    /// original again instead of starting an empty conversation.
    #[tokio::test]
    async fn an_unwritten_copy_is_made_again_on_resume() {
        let store = SessionStore::new();
        let id = uuid::Uuid::new_v4().to_string();
        for provider in ["claude", "codex"] {
            let mut launch = payload(provider, &id, "src", Path::new("/x/src.jsonl"));
            copy_again_if_unwritten(&store, &mut launch, &id).await;
            assert!(launch.fork, "{provider}");
            assert_eq!(launch.resume.as_deref(), Some("src"));
            // An ordinary session's resume is left alone.
            let mut ordinary = payload(provider, &id, "src", Path::new("/x/src.jsonl"));
            ordinary.outside = None;
            copy_again_if_unwritten(&store, &mut ordinary, &id).await;
            assert!(!ordinary.fork);
        }
    }
}
