//! Picking up a Codex session an earlier engine left running under agent
//! shims: the app-server (and the hybrid's TUI attached to it), or the
//! rollout fallback's TUI.

use serde_json::{json, Value};
use tokio_tungstenite::connect_async;

use super::*;
use crate::providers::codex_rollout;
use crate::providers::note_user_send;
use crate::session::conversation::ConversationItem;
use crate::session::state::{Provider, SessionMode, Transport};
use crate::session::store::ReadBack;
use crate::session::unsent::{Message, Step as Came};
use crate::session::{ConversationStore, SessionStore};

/// Reattach a shimmed Codex session. `found` is its app-server (or fallback
/// TUI); `tui` the hybrid TUI attached to that app-server, if it survived.
/// The receiver resolves once the session is live again, with what it did
/// while no engine listened.
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
    tui: Option<crate::agent_shim::Found>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let record: ServerRecord = match serde_json::from_value(found.record.config.clone()) {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    let session_id = found.record.session_id.clone();
    let fallback = found.record.transport == SHIM_FALLBACK;
    // A switch made since the start outlives the engine it was made on.
    let access = codex_rollout::access_for(&session_id).unwrap_or_else(|| record.access());
    store.unsent().of(&session_id).begins(false);
    tokio::spawn(async move {
        let thread = crate::providers::codex_rollout::thread_for(&session_id);
        // They went with the first message.
        let said = conv.snapshot(&session_id).map(|(_, items)| items);
        let said = said.unwrap_or_default();
        let way = store.unsent().of(&session_id);
        let waits = |uuid: &Option<String>| uuid.as_ref().is_some_and(|id| way.is_waiting(id));
        // Typed into a terminal, a message is in no chat at first.
        let is_on_its_way = |message: &Message| message.step != Came::Waiting;
        let instructions_sent = conv.history_truncated(&session_id)
            || way.left().iter().any(is_on_its_way)
            || said.iter().any(
                |item| matches!(item, ConversationItem::UserMessage { uuid, .. } if !waits(uuid)),
            );
        drop(said);
        let was_working =
            thread.is_some() && store.get(&session_id).is_some_and(|s| s.turn_continues);
        store.register_managed(&session_id, &record.cwd, Provider::Codex);
        store.set_transport(
            &session_id,
            if record.headless && !fallback {
                Transport::Stream
            } else {
                Transport::Pty
            },
        );
        if was_working && !fallback {
            // Until it says else, as far as it can be asked.
            note_user_send(&store, &session_id, &mut SessionMode::Input);
        }
        let generation = store.claim_generation(&session_id);
        let mut evidence = DriverEvidence::new(&session_id, generation);
        let result = if fallback {
            match crate::providers::reattach_pty(&found).await {
                Ok((tui, output)) => {
                    run_rollout_fallback(
                        &store,
                        &conv,
                        &session_id,
                        &record.cwd,
                        record.model.clone(),
                        record.effort.clone(),
                        record.context_window,
                        &record.bin,
                        access,
                        &record.facade,
                        &record.extras,
                        (record.facade.instructions.clone()).filter(|_| !instructions_sent),
                        Vec::new(),
                        record.headless,
                        &mut evidence,
                        Some(LeftTui {
                            tui,
                            output,
                            replayed,
                        }),
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        } else {
            // With no thread yet there is nothing to ask for, and the server may
            // still be starting.
            let mut replayed = Some(replayed);
            if thread.is_none() {
                let _ = replayed.take().map(|replayed| replayed.send(()));
            }
            match reconnect(&found, &record.ws_url).await {
                Ok((server, ws)) => {
                    let tui = match &tui {
                        Some(tui) if !record.headless => {
                            match crate::providers::reattach_pty(tui).await {
                                Ok(tui) => Some(tui),
                                Err(error) => {
                                    tracing::warn!(session = %session_id, %error, "codex TUI not reattached");
                                    None
                                }
                            }
                        }
                        _ => None,
                    };
                    run_session(
                        &store,
                        &conv,
                        &session_id,
                        &record.cwd,
                        record.model.clone(),
                        record.effort.clone(),
                        record.context_window,
                        &record.bin,
                        access,
                        record.headless,
                        thread,
                        None,
                        &record.facade,
                        &record.extras,
                        &mut evidence,
                        Some(Reattached {
                            server,
                            ws,
                            ws_url: record.ws_url.clone(),
                            tui,
                            instructions_sent,
                            started_at: record.access(),
                            was_working,
                            replayed,
                        }),
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        };
        if let Err(error) = result {
            tracing::warn!(session = %session_id, %error, "codex reattach ended with error");
        }
        settle(&store, &conv, (&session_id, generation)).await;
        finish_driver(&store, &conv, &mut evidence);
    });
    done
}

/// How a thread's last turn stands as a driver joins it: the notifications of
/// it that came when nobody listened, and when it ended (epoch ms).
pub(super) struct LastTurn {
    pub(super) frames: Vec<Value>,
    pub(super) ended_at: Option<i64>,
    error: Option<String>,
}

/// The last turn of `thread`, as `thread/resume` answers with it.
pub(super) fn last_turn(thread: &Value) -> Option<LastTurn> {
    let turn = thread["turns"].as_array()?.last()?;
    let frame = |method: &str| json!({ "method": method, "params": { "threadId": thread["id"], "turn": turn } });
    let mut frames = vec![frame("turn/started")];
    let mut ended_at = None;
    if turn["status"] != "inProgress" {
        frames.push(frame("turn/completed"));
        // Neither is there in an old version.
        let seconds = turn["completedAt"].as_i64();
        let seconds = seconds.or_else(|| thread["updatedAt"].as_i64());
        ended_at = Some(seconds.map_or_else(crate::session::prompt_cache::now_ms, |at| at * 1000));
    }
    Some(LastTurn {
        frames,
        ended_at,
        error: turn_failure(&json!({ "turn": turn })),
    })
}

impl LastTurn {
    /// Until the answer is dropped, what happens is as old as its end.
    pub(super) fn past(&self, store: &SessionStore, session_id: &str) -> Option<ReadBack> {
        let past = self.ended_at.map(|at| (store.reading_back(session_id), at));
        past.map(|(past, at)| {
            past.happened_at(at);
            past
        })
    }

    /// Whether the chat has the error it ended in: the engine heard that, and
    /// was gone before it put the end on record.
    pub(super) fn is_shown(&self, conv: &ConversationStore, session_id: &str) -> bool {
        let error = self.error.as_deref();
        error.is_some_and(|why| conv.ends_in_error(session_id, why))
    }
}

/// The shimmed app-server, and a fresh websocket to it.
async fn reconnect(
    found: &crate::agent_shim::Found,
    ws_url: &str,
) -> anyhow::Result<(AppServer, CodexWs)> {
    let (agent, _) = crate::agent_shim::attach(found).await?;
    let shim = agent
        .into_shim()
        .ok_or_else(|| anyhow::anyhow!("not a shim"))?;
    let server = AppServer::Shim(ShimServer::new(shim)?);
    // The engine before this one may have ended as it was starting.
    let http = ws_url.replacen("ws://", "http://", 1);
    tokio::time::timeout(std::time::Duration::from_secs(10), wait_ready(&http))
        .await
        .map_err(|_| anyhow::anyhow!("codex app-server is not ready"))??;
    let (ws, _) = tokio::time::timeout(std::time::Duration::from_secs(5), connect_async(ws_url))
        .await
        .map_err(|_| anyhow::anyhow!("codex app-server websocket connect timed out"))??;
    Ok((server, ws))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_threads_last_turn_says_how_it_ended_and_when() {
        let thread =
            |turn: Value| json!({ "id": "t", "updatedAt": 90, "turns": [{ "id": "1" }, turn] });
        let methods = |turn: &LastTurn| {
            let method = |frame: &Value| frame["method"].as_str().unwrap().to_owned();
            turn.frames.iter().map(method).collect::<Vec<_>>()
        };
        let runs = last_turn(&thread(json!({ "id": "2", "status": "inProgress" }))).unwrap();
        assert_eq!(methods(&runs), ["turn/started"]);
        assert_eq!(runs.frames[0]["params"]["turn"]["id"], "2");
        assert_eq!(runs.ended_at, None);

        let error = json!({ "message": "out of credits" });
        let failed = json!({ "id": "2", "status": "failed", "error": error, "completedAt": 80 });
        let failed = last_turn(&thread(failed)).unwrap();
        assert_eq!(methods(&failed), ["turn/started", "turn/completed"]);
        assert_eq!(failed.ended_at, Some(80_000));
        let conv = ConversationStore::new();
        assert!(!failed.is_shown(&conv, "s"), "it is told in the chat");
        let shown = ConversationItem::AssistantText {
            text: "⚠️ Error: out of credits\n".into(),
            message_id: None,
            timestamp: None,
            error: None,
        };
        conv.push("s", vec![shown]);
        assert!(failed.is_shown(&conv, "s"));

        let old = last_turn(&thread(json!({ "id": "2", "status": "completed" }))).unwrap();
        assert_eq!(old.ended_at, Some(90_000));
        assert!(last_turn(&json!({ "id": "t", "turns": [] })).is_none());
    }
}
