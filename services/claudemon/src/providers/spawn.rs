//! Managed-spawn helpers: [`SpawnExtras`] and the PTY half of a hybrid agent.

use std::collections::HashMap;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use portable_pty::PtySize;
use tokio::sync::mpsc;

use crate::protocol::{Signal, WrapperMessage};
use crate::session::store::WrapperHandle;
use crate::session::SessionStore;
use crate::wrapper::pty;

/// The profile half of a managed spawn: the harness's config-root environment
/// and the extra argv that go with it.
///
/// One type for every harness because it IS one primitive wearing three names.
/// `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `COPILOT_HOME` all say "read your
/// config from here", and `codex -p <preset>` rides the same argv channel as
/// Claude's `--settings`. The caller (the hub's profile store) resolves which
/// name applies and sends the resolved pair; the daemon does not need to know which harness it is
/// looking at in order to pass it on.
///
/// It exists because passing it on is exactly what the daemon was NOT doing.
/// `/sessions/spawn-managed` forwarded `env`/`extra_args` into the claude_stream
/// arm only, so a Codex or Copilot profile changed the Settings form, the spawn
/// picker and the payload on the wire — and nothing about the process that
/// actually ran. Threading one value through every arm is what makes a dropped
/// field a compile error instead of a silent no-op.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SpawnExtras {
    /// Merged on top of the daemon's own environment, never replacing it.
    pub env: HashMap<String, String>,
    /// Appended verbatim after the argv the daemon builds.
    pub extra_args: Vec<String>,
    /// Extra skill directories for this session only (Workspacer's role
    /// skills). Codex applies them to the session's own app-server with
    /// `skills/extraRoots/set`; adapters without a per-session skills channel
    /// ignore them (the launcher's instruction line names the files instead).
    pub skill_roots: Vec<String>,
    /// Codex only: the `codex.experimentalApi` opt-in. Sends
    /// `capabilities.experimentalApi` on `initialize` and enables the
    /// experimental extras (background-terminal stop/list, plan mode).
    pub codex_experimental: bool,
}

/// Spawn a PTY child and wire it into an already-registered session's byte
/// stream + input channel — the **Term half** of a hybrid managed agent. Output
/// is pumped through `record_output` (onto the session's byte broadcast); input
/// arrives via the `WrapperHandle` registered with `attach_pty`. Returns the
/// handle so the caller can kill the child when the session ends.
///
/// Shared by the hybrid adapters (OpenCode `attach`, Codex `resume --remote`):
/// each drives a structured GUI from its own machine interface *and* runs the
/// agent's native TUI in a PTY attached to the same live session, so the GUI and
/// Term are two views of one conversation.
#[cfg(test)]
pub(crate) fn spawn_attach_pty(
    store: &SessionStore,
    session_id: &str,
    argv: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
) -> anyhow::Result<Arc<pty::PtyHandle>> {
    spawn_attach_pty_with(store, session_id, argv, cwd, env, None, None)
}

/// [`spawn_attach_pty`] owned by a driver generation (the token also guards
/// the delayed output pump), and under an agent shim when shims are on and
/// `record` is given, so the TUI can outlive this engine.
pub(crate) fn spawn_attach_pty_with(
    store: &SessionStore,
    session_id: &str,
    argv: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
    generation: Option<u64>,
    record: Option<&crate::agent_shim::EngineRecord>,
) -> anyhow::Result<Arc<pty::PtyHandle>> {
    let (cols, rows) = (120, 32);
    store.note_term_size(session_id, cols, rows);
    let handle = Arc::new(pty::spawn_agent(
        argv,
        cwd,
        PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        },
        env,
        record,
    )?);
    // Without a record `spawn_agent` does not know whose it is.
    if let Some(pid) = handle.child_pid() {
        crate::session_load::note_agent(session_id, pid);
    }
    wire_attach_pty(store, session_id, handle.clone(), generation, Vec::new())?;
    Ok(handle)
}

/// A TUI a previous engine left running under a shim, and the end of what
/// it has drawn so far.
pub(crate) async fn reattach_pty(
    found: &crate::agent_shim::Found,
) -> anyhow::Result<(Arc<pty::PtyHandle>, Vec<u8>)> {
    let (agent, records) = crate::agent_shim::attach(found).await?;
    let shim = agent
        .into_shim()
        .ok_or_else(|| anyhow::anyhow!("not a shim"))?;
    let output: Vec<u8> = records
        .into_iter()
        .filter(|record| record.stream == crate::agent_shim::Stream::Stdout)
        .flat_map(|record| record.data)
        .collect();
    let handle = Arc::new(pty::PtyHandle::from_shim(shim)?);
    Ok((handle, pty::replay_tail(&output)))
}

/// Wire a TUI into an already-registered session's byte stream and input
/// channel. `replay` (a reattached TUI's earlier output) is recorded first.
pub(crate) fn wire_attach_pty(
    store: &SessionStore,
    session_id: &str,
    handle: Arc<pty::PtyHandle>,
    generation: Option<u64>,
    replay: Vec<u8>,
) -> anyhow::Result<()> {
    // input pump: WrapperMessage (from POST /sessions/:id/input) -> PTY
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<WrapperMessage>();
    let pty_in = handle.clone();
    tokio::spawn(async move {
        while let Some(msg) = input_rx.recv().await {
            match msg {
                WrapperMessage::Input { bytes } => {
                    if let Ok(decoded) = B64.decode(bytes.as_bytes()) {
                        let _ = pty::write_bytes(&pty_in, &decoded).await;
                    }
                }
                WrapperMessage::Signal { signal } => match signal {
                    Signal::Sigint => {
                        let _ = pty::write_bytes(&pty_in, b"\x03").await;
                    }
                    other => {
                        let _ = pty::signal_child(&pty_in, other);
                    }
                },
                WrapperMessage::Resize { cols, rows } => {
                    let _ = pty::resize(&pty_in, cols, rows).await;
                }
                _ => {}
            }
        }
    });

    // output pump: PTY -> record_output -> byte broadcast (the Term view)
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    if !replay.is_empty() {
        let _ = out_tx.send(replay);
    }
    pty::start_reader(&handle, out_tx)?;
    let store_out = store.clone();
    let sid = session_id.to_string();
    let handle_for_reader = handle.clone();
    tokio::spawn(async move {
        while let Some(chunk) = out_rx.recv().await {
            match generation {
                Some(generation) => {
                    store_out
                        .record_output_owned(&sid, &chunk, generation)
                        .await
                }
                None => store_out.record_output(&sid, &chunk).await,
            }
        }
        // TUI exited (reader EOF) — reap it so it isn't left a zombie, but only
        // clear the registry slot if it still holds *this* TUI: a restart on the
        // same session id may already have attached its own.
        store_out.reap_pty_owned(&sid, &handle_for_reader);
    });

    // Register the TUI child so daemon shutdown kills it too (it's a portable-pty
    // child with no kill-on-drop, like the in-daemon PTY path).
    store.register_pty(session_id, handle.clone());
    store.attach_pty(session_id, WrapperHandle { tx: input_tx });
    Ok(())
}
