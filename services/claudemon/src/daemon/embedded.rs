//! An owned, in-process daemon. No signals, stdin, or process-wide job objects
//! are installed here; the host explicitly owns its lifetime.
#[cfg(test)]
#[path = "../../tests/support/embedded_control.rs"]
mod control_tests;
use super::{DaemonLease, ServeConfig};
use anyhow::{anyhow, Context, Result};
use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use serde_json::{json, Value};
use std::{net::SocketAddr, thread::JoinHandle};
use tokio::sync::{mpsc, oneshot, watch};
use tower::ServiceExt;

const COMMAND_QUEUE: usize = 64;
const COMMAND_CONCURRENCY: usize = 8;
/// MCP status reads and reconnects wait on the provider (seconds), so they run
/// in their own small pool and can never occupy the command slots a message
/// send's acknowledgement waits for. Beyond the pool they wait in a bounded
/// backlog, outside both.
const STATUS_CONCURRENCY: usize = 2;

/// Whether `command` is a provider-status read/repair (see
/// [`STATUS_CONCURRENCY`]).
fn is_status_command(command: &Command) -> bool {
    // An account usage refresh waits on CLI probes too, so it rides here.
    matches!(command, Command::Request { method, path, .. }
        if method == "POST"
            && (path == "/usage/refresh"
                || (path.starts_with("/sessions/")
                    && (path.ends_with("/mcp-status") || path.ends_with("/mcp-reconnect")))))
}
/// Requests that start a provider CLI and wait for its answer (tens of
/// seconds). They get as many slots as they had among the commands, but their
/// own: a few title or model calls must not hold back every message, approval
/// and snapshot read.
const PROVIDER_CONCURRENCY: usize = 8;

/// Whether `command` runs a provider CLI (see [`PROVIDER_CONCURRENCY`]).
fn is_provider_command(command: &Command) -> bool {
    matches!(command, Command::Request { method, path, .. } if match method.as_str() {
        "POST" => path == "/oneshot" || is_ask(path),
        "GET" => {
            let path = path.split('?').next().unwrap_or_default();
            path.starts_with("/providers/") && path.ends_with("/models")
        }
        _ => false,
    })
}

/// Why an envelope beyond a lane's backlog is refused.
fn lane_full(envelope: Envelope, message: &str) {
    let _ = envelope.reply.send(Err(anyhow!(CommandRejected {
        status: 503,
        message: message.into(),
    })));
}
/// The longest one [`EmbeddedClient::request`] takes to answer, but for an
/// ask of a fork and a one-shot ([`command_timeout`]).
pub const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether `path` asks a read-only fork of a session a question.
fn is_ask(path: &str) -> bool {
    path.starts_with("/sessions/") && path.ends_with("/ask-fork")
}

/// How long `command` may take: a fork reads a whole conversation and may
/// look at files before it answers, and bounds itself (with time to start
/// and stop its CLI).
fn command_timeout(command: &Command) -> std::time::Duration {
    match command {
        Command::Request { path, .. } if is_ask(path) => {
            crate::providers::claude_stream::ask::ASK_TIMEOUT + COMMAND_TIMEOUT
        }
        // A test of an ACP agent gives it as long to start as a session.
        Command::Request { path, .. }
            if path.starts_with("/providers/acp/models?") && path.contains("test=true") =>
        {
            crate::providers::acp::driver::HANDSHAKE_TIMEOUT + COMMAND_TIMEOUT
        }
        // Copies a whole conversation.
        Command::Request { path, .. }
            if path.starts_with("/sessions/") && path.ends_with("/account") =>
        {
            COMMAND_TIMEOUT * 4
        }
        // Bounds itself by the `timeout_secs` it was asked with.
        Command::Request { path, .. } if path == "/oneshot" => {
            super::oneshot::MAX_TIMEOUT + COMMAND_TIMEOUT
        }
        _ => COMMAND_TIMEOUT,
    }
}

#[derive(Debug, Clone)]
pub struct ReadyInfo {
    pub hook_addr: SocketAddr,
    pub api_addr: SocketAddr,
}
/// A completed engine response that explicitly refused the command. Transport
/// loss/timeouts are different: their execution outcome can be unknown.
#[derive(Debug, Clone)]
pub struct CommandRejected {
    pub status: u16,
    pub message: String,
}
impl std::fmt::Display for CommandRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CommandRejected {}
#[derive(Debug, Clone)]
pub enum Status {
    Starting,
    Ready(ReadyInfo),
    Stopped,
    Failed(String),
}
/// Host-owned settings that must not require changing process-global state.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// None preserves the standalone environment/default behavior.
    pub usage_poll_on_boot: Option<bool>,
}
/// Host-owned daemon operations. Workspacer launch setup belongs to the hub's
/// launch.spawn service even when that service and this engine share a process.
#[derive(Debug)]
pub enum Command {
    Sessions,
    Conversation {
        id: String,
        since: Option<u64>,
    },
    Message {
        id: String,
        text: String,
        /// `"steer"` (default) or `"now"`; see [`crate::session::Delivery`].
        delivery: crate::session::Delivery,
        /// Who wrote it; see [`crate::session::MessageSender`].
        sender: crate::session::MessageSender,
        /// `files.upload` paths to attach as images; the daemon confines and
        /// loads them ([`crate::session::images`]). Empty for plain text.
        images: Vec<String>,
    },
    /// [`Command::Message`] naming the uuid the driver stamps on the
    /// message's provider frame (Claude stream), so a caller that never sees
    /// the reply still knows which delivery receipt is its message. Must be
    /// a UUID. The reply carries `message_uuid` when the driver stamps it.
    IdentifiedMessage {
        id: String,
        text: String,
        delivery: crate::session::Delivery,
        sender: crate::session::MessageSender,
        uuid: String,
        /// As on [`Command::Message`].
        images: Vec<String>,
    },
    Approve {
        id: String,
        decision: String,
    },
    Answer {
        id: String,
        answer: Value,
    },
    Interrupt {
        id: String,
    },
    /// Adapter for the Rust backend's daemon services. Dispatches through the
    /// same router/body limits/shutdown fence as the standalone API, without a
    /// socket. Do not expose this as a caller-controlled bus capability.
    Request {
        method: String,
        path: String,
        payload: Option<Value>,
    },
}
struct Envelope {
    command: Command,
    reply: oneshot::Sender<Result<Value>>,
}
#[derive(Clone)]
pub struct EmbeddedClient {
    commands: mpsc::Sender<Envelope>,
    status: watch::Receiver<Status>,
    store: std::sync::Arc<std::sync::Mutex<Option<crate::session::SessionStore>>>,
    conversations: std::sync::Arc<std::sync::Mutex<Option<crate::session::ConversationStore>>>,
}
impl EmbeddedClient {
    /// Install the host's trusted harness-launcher lookup (the hub owner's
    /// `agents.binaries.<provider>`), consulted by every probe the daemon runs
    /// on its own: `/providers/:provider/models`, account usage. The resolver
    /// is called on every probe, so a host that reads its live config makes an
    /// edited override take effect without a restart. Pass `None` to remove it.
    ///
    /// Host-only by construction: this is a Rust call on the owner's client,
    /// never reachable from the daemon's HTTP API or a hub bus request. It is
    /// cleared when this daemon stops.
    pub fn set_provider_binaries(
        &self,
        resolver: Option<super::ProviderBinaryResolver>,
    ) -> Result<()> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        *super::PROVIDER_BINARIES.write().unwrap() = resolver;
        Ok(())
    }
    /// Install the host's trusted lookup of a launch profile's config folder,
    /// which `/providers/claude/models?profile=<id>` asks. Host-only, as
    /// [`Self::set_provider_binaries`].
    pub fn set_profile_roots(&self, resolver: Option<super::ProfileRootResolver>) -> Result<()> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        *super::PROFILE_ROOTS.write().unwrap() = resolver;
        Ok(())
    }
    /// Install the host's trusted lookup of configured ACP agents (the hub
    /// owner's `acp.agents`), which `/providers/acp/models?agent=<id>` runs:
    /// that route is a plain `GET`, so it takes an agent id and never a
    /// command, argv or env from the request. Called on every probe, so a
    /// host that reads its live config sees edits at once. Pass `None` to
    /// remove it; it is cleared when this daemon stops.
    pub fn set_acp_agents(
        &self,
        resolver: Option<crate::providers::acp_agent::AcpAgentResolver>,
    ) -> Result<()> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        *super::ACP_AGENTS.write().unwrap() = resolver;
        Ok(())
    }
    /// Subscribe before seeding snapshots so state changes during the seed are
    /// retained. Lagged receivers must re-read authoritative session state.
    pub fn subscribe(
        &self,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::session::store::SessionUpdate>> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        self.store
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.subscribe())
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Subscribe to the engine's one retained conversation producer. This is a
    /// read-only broadcast handle; snapshot/resync still uses the normal API.
    pub fn subscribe_conversations(
        &self,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::session::conversation::ConversationDelta>>
    {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.subscribe())
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Why chats are not being saved right now, for people; `None` when they
    /// are.
    pub fn chats_problem(&self) -> Result<Option<String>> {
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.chats_problem())
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Where `session`'s live conversation log stands: the sequence of its
    /// last item, 0 with no live log. A subscriber that asks after
    /// [`Self::subscribe_conversations`] is sent every item past it.
    pub fn conversation_seq(&self, session: &str) -> Result<u64> {
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.seq(session))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// [`Self::conversation_seq`] with the epoch that sequence counts in
    /// (see `ConversationWindow::epoch`); `None` with no live log.
    pub fn conversation_position(&self, session: &str) -> Result<Option<(u64, u64)>> {
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.position(session))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// The reactions on `session`'s messages, with or without a live log. A
    /// subscriber that asks after [`Self::subscribe_conversations`] is sent
    /// every later change.
    pub fn conversation_reactions(
        &self,
        session: &str,
    ) -> Result<crate::session::conversation::ReactionList> {
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.reactions(session))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// The name of what a conversation read of `session` would serve now with
    /// no live log, `None` while it has one or when the engine cannot say
    /// (see `ConversationStore::idle_epoch`).
    pub fn conversation_idle_epoch(&self, session: &str) -> Result<Option<u64>> {
        self.conversations
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.idle_epoch(session))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Leave agents running under shims when this engine next shuts down in
    /// an orderly way (an update restart); a later engine reattaches to them.
    /// Without shims (see [`crate::agent_shim`]) agents stop as always.
    /// Returns whether shims are on, i.e. whether anything will survive.
    pub fn set_detach_on_shutdown(&self, detach: bool) -> bool {
        crate::agent_shim::set_detach_on_shutdown(detach);
        crate::agent_shim::settings().is_some()
    }

    /// Set the idle shutdown threshold (`None` turns it off): managed Claude
    /// stream and Codex sessions quiet for this long have their provider
    /// process stopped and read Paused, resumable on their next message. See
    /// [`crate::session::SessionStore::stop_idle_sessions`]. Live: the next
    /// sweep (at most a minute away) applies it.
    pub fn set_idle_shutdown(&self, after: Option<std::time::Duration>) -> Result<()> {
        self.store
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.set_idle_shutdown(after))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Pause every quiet managed session now (and, with `include_waiting`,
    /// those blocked on the user): their provider processes stop and the
    /// sessions read Paused, resumable on their next message. For a cloud
    /// host going to sleep. See
    /// [`crate::session::SessionStore::quiesce_sessions`].
    pub fn quiesce_sessions(&self, include_waiting: bool) -> Result<Vec<String>> {
        let store = self
            .store
            .lock()
            .unwrap()
            .as_ref()
            .cloned()
            .ok_or_else(|| anyhow!("embedded daemon stopped"))?;
        Ok(store.quiesce_sessions(include_waiting))
    }
    /// Sessions a quiesce could not pause; see `SessionStore::held_sessions`.
    pub fn held_sessions(&self) -> Result<Vec<String>> {
        let store = self
            .store
            .lock()
            .unwrap()
            .as_ref()
            .cloned()
            .ok_or_else(|| anyhow!("embedded daemon stopped"))?;
        Ok(store.held_sessions())
    }
    /// [`Self::set_idle_shutdown`] read live: `source` is asked for the
    /// threshold on every idle sweep, so a host can hand over its config
    /// lookup once instead of pushing each change.
    pub fn set_idle_shutdown_source(
        &self,
        source: crate::session::store::IdleShutdownSource,
    ) -> Result<()> {
        self.store
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.set_idle_shutdown_source(source))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Who says how long chats are kept and deletes the ones that expire. Without
    /// one, the engine does both by itself.
    pub fn set_retention_host(
        &self,
        host: std::sync::Arc<dyn crate::session::conversation::retention::Host>,
    ) -> Result<()> {
        let conversations = self.conversations.lock().unwrap();
        let conv = conversations.as_ref();
        let conv = conv.ok_or_else(|| anyhow!("embedded daemon stopped"))?;
        conv.keeper().set_host(host);
        Ok(())
    }
    /// Where turn checkpoints read `sessions.checkpoints.*`: asked at every
    /// capture, so a config edit applies to the next turn.
    pub fn set_checkpoint_settings_source(
        &self,
        source: crate::session::checkpoints::CheckpointSettingsSource,
    ) -> Result<()> {
        self.store
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.checkpoints().set_settings_source(source))
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// High-frequency status lines are distinct from durable hook events.
    pub fn subscribe_status_lines(
        &self,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::session::store::StatusLineUpdate>> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        self.store
            .lock()
            .unwrap()
            .as_ref()
            .map(|store| store.subscribe_status_lines())
            .ok_or_else(|| anyhow!("embedded daemon stopped"))
    }
    /// Atomically replay retained PTY output and subscribe to future raw bytes.
    /// A caller must re-acquire this pair after broadcast lag; a snapshot-only
    /// repaint with the old receiver can replay overlapping chunks twice.
    pub async fn subscribe_terminal(
        &self,
        session: &str,
    ) -> Result<(Vec<u8>, tokio::sync::broadcast::Receiver<Vec<u8>>)> {
        anyhow::ensure!(
            matches!(*self.status.borrow(), Status::Ready(_)),
            "embedded daemon is not ready"
        );
        let store = self
            .store
            .lock()
            .unwrap()
            .as_ref()
            .cloned()
            .ok_or_else(|| anyhow!("embedded daemon stopped"))?;
        store
            .snapshot_and_subscribe(session)
            .await
            .ok_or_else(|| anyhow!("no PTY buffer for that session"))
    }
    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }
    pub async fn request(&self, command: Command) -> Result<Value> {
        let limit = command_timeout(&command);
        let (reply, result) = oneshot::channel();
        self.commands
            .try_send(Envelope { command, reply })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    anyhow!("embedded daemon command queue is full; command was not submitted")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    anyhow!("embedded daemon has stopped; command was not submitted")
                }
            })?;
        tokio::time::timeout(limit, result)
            .await
            .context(
                "embedded daemon reply timed out; outcome is unknown, do not automatically retry",
            )?
            .context("embedded daemon stopped before replying; outcome is unknown")?
    }
}
pub struct EmbeddedDaemon {
    client: EmbeddedClient,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<()>>>,
}
impl EmbeddedDaemon {
    /// Returns immediately; await `ready` before connecting the local hub.
    pub fn start(cfg: ServeConfig) -> Result<Self> {
        Self::start_with_options(cfg, Options::default())
    }
    pub fn start_with_options(cfg: ServeConfig, options: Options) -> Result<Self> {
        let lease = DaemonLease::acquire()?;
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let (status_tx, status) = watch::channel(Status::Starting);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let cleanup =
            std::sync::Arc::new(std::sync::Mutex::new(None::<crate::session::SessionStore>));
        let client_store = cleanup.clone();
        let conversations = std::sync::Arc::new(std::sync::Mutex::new(
            None::<crate::session::ConversationStore>,
        ));
        let client_conversations = conversations.clone();
        let thread = std::thread::Builder::new()
            .name("claudemon-backend".into())
            .spawn(move || {
                // The lease outlives runtime destruction, including provider tasks.
                let mut cleanup_timed_out = false;
                let result = (|| {
                    let runtime = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .thread_name("claudemon-worker")
                        .enable_all()
                        .build()?;
                    let result = runtime.block_on(super::run_controlled(
                        cfg,
                        async {
                            let _ = shutdown_rx.await;
                        },
                        Some(Control {
                            receiver,
                            status: status_tx.clone(),
                            cleanup: cleanup.clone(),
                            conversations: conversations.clone(),
                            options,
                        }),
                    ));
                    let cleanup_store = cleanup.lock().unwrap().take();
                    if let Some(store) = cleanup_store {
                        // Adapter startup runs after HTTP admission returns.
                        // Sweep while cancelling async tasks: a late hybrid PTY
                        // must die even if a blocking writer delays runtime drop.
                        std::thread::scope(|scope| {
                            let (finished, stopping) = std::sync::mpsc::channel::<()>();
                            let reaper = scope.spawn(move || {
                                loop {
                                    store.kill_all_ptys();
                                    if !matches!(
                                        stopping.recv_timeout(std::time::Duration::from_millis(25)),
                                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                                    ) {
                                        break;
                                    }
                                }
                                // Runtime cancellation has stopped normal async startup;
                                // sweep again for its final registrations.
                                store.reap_shutdown_ptys();
                            });
                            let began = std::time::Instant::now();
                            let limit = std::time::Duration::from_secs(5);
                            runtime.shutdown_timeout(limit);
                            drop(finished);
                            reaper.join().expect("embedded PTY reaper panicked");
                            cleanup_timed_out = began.elapsed() >= limit;
                            anyhow::ensure!(!cleanup_timed_out, "embedded runtime shutdown reached its five-second limit; blocking work may still be finishing; restart the application before starting another backend");
                            Ok::<(), anyhow::Error>(())
                        })?;
                    } else {
                        runtime.shutdown_timeout(std::time::Duration::from_secs(5));
                    }
                    result
                })();
                conversations.lock().unwrap().take();
                if cleanup_timed_out {
                    // Never let a replacement runtime reuse provider callbacks
                    // while timed-out blocking work might still reference them.
                    std::mem::forget(lease);
                }
                status_tx.send_replace(match &result {
                    Ok(()) => Status::Stopped,
                    Err(error) => Status::Failed(format!("{error:#}")),
                });
                result
            })
            .context("starting claudemon backend thread")?;
        Ok(Self {
            client: EmbeddedClient {
                commands,
                status,
                store: client_store,
                conversations: client_conversations,
            },
            shutdown: Some(shutdown),
            thread: Some(thread),
        })
    }
    pub fn client(&self) -> EmbeddedClient {
        self.client.clone()
    }
    pub async fn ready(&mut self) -> Result<ReadyInfo> {
        loop {
            let status = self.client.status.borrow().clone();
            match status {
                Status::Ready(info) => return Ok(info),
                Status::Failed(error) => return Err(anyhow!(error)),
                Status::Stopped => return Err(anyhow!("embedded daemon stopped before readiness")),
                Status::Starting => {}
            }
            self.client
                .status
                .changed()
                .await
                .context("backend readiness channel closed")?;
        }
    }
    pub fn request_shutdown(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
    /// Joins off the caller's executor thread. UI destruction may instead drop
    /// this owner, which requests shutdown without blocking the UI.
    pub async fn shutdown(mut self) -> Result<()> {
        self.request_shutdown();
        let thread = self.thread.take().expect("backend thread present");
        tokio::task::spawn_blocking(move || {
            thread
                .join()
                .map_err(|_| anyhow!("claudemon backend thread panicked"))?
        })
        .await
        .context("joining claudemon backend")?
    }
}
impl Drop for EmbeddedDaemon {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}
pub(super) struct Control {
    receiver: mpsc::Receiver<Envelope>,
    status: watch::Sender<Status>,
    pub(super) cleanup: std::sync::Arc<std::sync::Mutex<Option<crate::session::SessionStore>>>,
    pub(super) options: Options,
    pub(super) conversations:
        std::sync::Arc<std::sync::Mutex<Option<crate::session::ConversationStore>>>,
}
pub(super) fn serve_commands(
    mut control: Control,
    router: Router,
    hook_addr: SocketAddr,
    api_addr: SocketAddr,
) -> tokio::task::JoinHandle<()> {
    control.status.send_replace(Status::Ready(ReadyInfo {
        hook_addr,
        api_addr,
    }));
    tokio::spawn(async move {
        // These futures are polled by this owner, not detached tasks. Aborting
        // and joining it drops every active dispatch and queued reply. A normal
        // sender close instead drains requests that were already admitted.
        let mut pending = FuturesUnordered::new();
        let mut status = FuturesUnordered::new();
        let mut status_backlog = std::collections::VecDeque::<Envelope>::new();
        let mut provider = FuturesUnordered::new();
        let mut provider_backlog = std::collections::VecDeque::<Envelope>::new();
        let run = |router: Router, envelope: Envelope| async move {
            // Once started, caller cancellation does not undo a
            // possible effect. Keep the existing unknown-outcome
            // semantics and finish under the same dispatch bound.
            let limit = command_timeout(&envelope.command);
            let result = tokio::time::timeout(limit, dispatch(router, envelope.command))
                .await
                .unwrap_or_else(|_| Err(anyhow!("embedded command timed out; outcome is unknown, do not automatically retry")));
            let _ = envelope.reply.send(result);
        };
        let mut receiving = true;
        loop {
            if !receiving
                && pending.is_empty()
                && status.is_empty()
                && status_backlog.is_empty()
                && provider.is_empty()
                && provider_backlog.is_empty()
            {
                break;
            }
            while status.len() < STATUS_CONCURRENCY {
                let Some(envelope) = status_backlog.pop_front() else {
                    break;
                };
                if !envelope.reply.is_closed() {
                    status.push(run(router.clone(), envelope));
                }
            }
            while provider.len() < PROVIDER_CONCURRENCY {
                let Some(envelope) = provider_backlog.pop_front() else {
                    break;
                };
                if !envelope.reply.is_closed() {
                    provider.push(run(router.clone(), envelope));
                }
            }
            tokio::select! {
                biased;
                _ = pending.next(), if !pending.is_empty() => {},
                _ = status.next(), if !status.is_empty() => {},
                _ = provider.next(), if !provider.is_empty() => {},
                envelope = control.receiver.recv(), if receiving && pending.len() < COMMAND_CONCURRENCY => {
                    let Some(envelope) = envelope else {
                        receiving = false;
                        continue;
                    };
                    if envelope.reply.is_closed() {
                        continue;
                    }
                    if is_status_command(&envelope.command) {
                        if status_backlog.len() >= COMMAND_QUEUE {
                            lane_full(envelope, "too many MCP status requests are waiting");
                        } else {
                            status_backlog.push_back(envelope);
                        }
                        continue;
                    }
                    if is_provider_command(&envelope.command) {
                        if provider_backlog.len() >= COMMAND_QUEUE {
                            lane_full(envelope, "too many provider requests are waiting");
                        } else {
                            provider_backlog.push_back(envelope);
                        }
                        continue;
                    }
                    pending.push(run(router.clone(), envelope));
                }
            }
        }
    })
}
/// The `POST /sessions/:id/message` body: the caller's uuid when it chose one,
/// and `images` only when there are any.
fn message_payload(
    text: String,
    delivery: crate::session::Delivery,
    sender: crate::session::MessageSender,
    uuid: Option<String>,
    images: &[String],
) -> Value {
    let mut payload = json!({"text": text, "delivery": delivery, "sender": sender});
    if let Some(uuid) = uuid {
        payload["uuid"] = json!(uuid);
    }
    if !images.is_empty() {
        payload["images"] = images.iter().map(|path| json!({"path": path})).collect();
    }
    payload
}
async fn dispatch(router: Router, command: Command) -> Result<Value> {
    if let Command::Request {
        method,
        path,
        payload,
    } = command
    {
        anyhow::ensure!(
            matches!(method.as_str(), "GET" | "POST" | "DELETE"),
            "unsupported embedded API method"
        );
        anyhow::ensure!(
            path.starts_with('/') && !path.starts_with("//") && !path.chars().any(char::is_control),
            "invalid embedded API path"
        );
        return dispatch_request(router, &method, path, payload).await;
    }
    let session_path = |id: &str, suffix: &str| -> Result<String> {
        anyhow::ensure!(
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && id != "."
                && id != "..",
            "invalid session id"
        );
        Ok(format!("/sessions/{id}/{suffix}"))
    };
    let (path, payload) = match command {
        Command::Sessions => ("/sessions".to_owned(), None),
        Command::Conversation { id, since } => {
            let mut path = session_path(&id, "conversation")?;
            if let Some(seq) = since {
                path.push_str(&format!("?since={seq}"));
            }
            (path, None)
        }
        Command::Message {
            id,
            text,
            delivery,
            sender,
            images,
        } => (
            session_path(&id, "message")?,
            Some(message_payload(text, delivery, sender, None, &images)),
        ),
        Command::IdentifiedMessage {
            id,
            text,
            delivery,
            sender,
            uuid,
            images,
        } => (
            session_path(&id, "message")?,
            Some(message_payload(text, delivery, sender, Some(uuid), &images)),
        ),
        Command::Approve { id, decision } => (
            session_path(&id, "approve")?,
            Some(json!({"decision": decision})),
        ),
        Command::Answer { id, answer } => (session_path(&id, "answer")?, Some(answer)),
        Command::Interrupt { id } => (
            session_path(&id, "signal")?,
            Some(json!({"signal": "SIGINT"})),
        ),
        Command::Request { .. } => unreachable!(),
    };
    dispatch_request(
        router,
        if payload.is_some() { "POST" } else { "GET" },
        path,
        payload,
    )
    .await
}
/// Marks a request the host itself made in this process. One that comes over
/// HTTP, from any local program, cannot carry it.
#[derive(Clone, Copy, Debug)]
pub struct HostCommand;

async fn dispatch_request(
    router: Router,
    method: &str,
    path: String,
    payload: Option<Value>,
) -> Result<Value> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .extension(HostCommand)
        .header("content-type", "application/json")
        .body(Body::from(
            payload.map(|p| p.to_string()).unwrap_or_default(),
        ))?;
    let response = router.oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 32 * 1024 * 1024).await?;
    if !status.is_success() {
        let said = String::from_utf8_lossy(&body);
        // A 422 is worded for the person who asked; the rest are for a log.
        let message = if status.as_u16() == 422 {
            said.into_owned()
        } else {
            format!("daemon returned {status}: {said}")
        };
        // A completed HTTP exchange is not necessarily a rejected operation:
        // a server error can follow an accepted write or provider dispatch.
        // Keep the same definitive-refusal boundary as the existing delivery
        // outbox so callers retain uncertain reservations instead of replaying.
        if matches!(
            status.as_u16(),
            400 | 401 | 403 | 404 | 409 | 410 | 413 | 422 | 429
        ) || (status.as_u16() == 503 && body.as_ref() == b"session input queue is full")
        {
            return Err(CommandRejected {
                status: status.as_u16(),
                message,
            }
            .into());
        }
        // A read changed nothing, whatever became of it.
        if method == "GET" {
            return Err(anyhow!(message));
        }
        return Err(anyhow!("{message}; execution outcome is unknown"));
    }
    let value: Value = serde_json::from_slice(&body)?;
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(CommandRejected {
            status: status.as_u16(),
            message: format!("daemon rejected command: {value}"),
        }
        .into());
    }
    Ok(value)
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use axum::{http::StatusCode, routing::post};

    #[tokio::test]
    async fn definitive_refusals_are_distinct_from_ambiguous_server_failures() {
        for (status, body, rejected) in [
            (400, "bad request", true),
            (401, "unauthorized", true),
            (403, "forbidden", true),
            (404, "missing", true),
            (409, "conflict", true),
            (410, "gone", true),
            (413, "large", true),
            (422, "invalid", true),
            (429, "busy", true),
            (503, "session input queue is full", true),
            (503, "session input queue is full\n", false),
            (503, "service unavailable", false),
            (500, "late failure", false),
            (502, "gateway failure", false),
            (504, "deadline", false),
            (418, "unknown response", false),
            (302, "redirect", false),
        ] {
            let router = Router::new().route(
                "/fixture",
                post(move || async move { (StatusCode::from_u16(status).unwrap(), body) }),
            );
            let error = dispatch_request(router, "POST", "/fixture".into(), Some(json!({})))
                .await
                .unwrap_err();
            assert_eq!(
                error.downcast_ref::<CommandRejected>().is_some(),
                rejected,
                "{status} {body:?}: {error}"
            );
            if !rejected {
                assert!(error.to_string().contains("outcome is unknown"));
            }
        }
    }

    #[tokio::test]
    async fn a_read_that_fails_says_why_and_leaves_nothing_in_doubt() {
        let refuse = || async { (StatusCode::SERVICE_UNAVAILABLE, "the disk is full") };
        let router = Router::new().route("/fixture", axum::routing::get(refuse));
        let error = dispatch_request(router, "GET", "/fixture".into(), None).await;
        let error = error.unwrap_err().to_string();
        assert!(error.ends_with("the disk is full"), "{error}");
    }

    #[tokio::test]
    async fn an_effect_before_a_server_error_is_never_classified_as_rejected() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let effects = Arc::new(AtomicUsize::new(0));
        let captured = effects.clone();
        let router = Router::new().route(
            "/fixture",
            post(move || {
                let effects = captured.clone();
                async move {
                    effects.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "acknowledgement failed after acceptance",
                    )
                }
            }),
        );
        let error = dispatch_request(router, "POST", "/fixture".into(), Some(json!({})))
            .await
            .unwrap_err();
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert!(error.downcast_ref::<CommandRejected>().is_none());
        assert!(error.to_string().contains("outcome is unknown"));
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    /// A one-shot is not cut off before the time it was given.
    #[test]
    fn a_one_shot_outlasts_its_own_limit() {
        let post = |path: &str| {
            command_timeout(&Command::Request {
                method: "POST".into(),
                path: path.into(),
                payload: None,
            })
        };
        assert!(post("/oneshot") > crate::daemon::oneshot::MAX_TIMEOUT);
        assert_eq!(post("/sessions/s/message"), COMMAND_TIMEOUT);
    }
}
