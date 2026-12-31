//! Picking up a Codex session an earlier engine left running under agent
//! shims: the app-server (and the hybrid's TUI attached to it), or the
//! rollout fallback's TUI.

use tokio_tungstenite::connect_async;

use super::*;
use crate::providers::codex_rollout;
use crate::session::conversation::ConversationItem;
use crate::session::state::{Provider, Transport};
use crate::session::{ConversationStore, SessionStore};

/// Reattach a shimmed Codex session. `found` is its app-server (or fallback
/// TUI); `tui` the hybrid TUI attached to that app-server, if it survived.
/// The receiver resolves once the session is live again.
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
    tokio::spawn(async move {
        let thread = crate::providers::codex_rollout::thread_for(&session_id);
        // They went with the first message.
        let said = conv.snapshot(&session_id).map(|(_, items)| items);
        let said = said.unwrap_or_default();
        let instructions_sent = fallback
            || conv.history_truncated(&session_id)
            || said
                .iter()
                .any(|item| matches!(item, ConversationItem::UserMessage { .. }));
        drop(said);
        store.register_managed(&session_id, &record.cwd, Provider::Codex);
        store.set_transport(
            &session_id,
            if record.headless && !fallback {
                Transport::Stream
            } else {
                Transport::Pty
            },
        );
        let generation = store.claim_generation(&session_id);
        let mut evidence = DriverEvidence::new(&session_id, generation);
        let result = if fallback {
            match crate::providers::reattach_pty(&found).await {
                Ok(tui) => {
                    let _ = replayed.send(());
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
                        None,
                        Vec::new(),
                        record.headless,
                        &mut evidence,
                        Some(tui),
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        } else {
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
                    let _ = replayed.send(());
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
        finish_driver(&store, &conv, &mut evidence);
    });
    done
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
    let (ws, _) = tokio::time::timeout(std::time::Duration::from_secs(5), connect_async(ws_url))
        .await
        .map_err(|_| anyhow::anyhow!("codex app-server websocket connect timed out"))??;
    Ok((server, ws))
}
