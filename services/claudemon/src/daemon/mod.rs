pub mod api;
pub(crate) mod chat_import;
mod codex_extras_api;
pub mod embedded;
pub mod heartbeat;
mod history;
pub mod hook;
pub mod init;
pub mod mcp_ask;
pub mod oneshot;
pub mod outside;
mod retention;
// Test-only: derives contracts/claudemon-routes.json from the two routers above
// and fails when the fixture drifts. See the module doc.
#[cfg(test)]
mod routes_contract;
mod settings_file;
pub mod spawn;
mod worktree_admission;
pub use worktree_admission::{WorktreeAdmission, WorktreeMaintenance};
pub mod wrapper_ws;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

use crate::session::{
    conversation, unsent, ConversationStore, HookEvent, SessionMode, SessionStore,
};
use crate::store::Db;

/// How many recent sessions to restore into the live list on startup. Newest
/// first; the rest stay in the DB. Generous enough to cover any realistic set
/// of open agents without flooding the UI with stale history.
const SESSION_HYDRATE_LIMIT: usize = 100;

/// How often the idle-shutdown sweep checks thresholds. Bounds how far past
/// its threshold a quiet session can run, and how soon a changed setting
/// applies.
const IDLE_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// How often working sessions are looked at for silence.
const QUIET_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// How often the maintenance sweep runs: evict archived sessions from the
/// in-memory map and GC old rows from SQLite. These bound slow growth over days
/// of uptime, not a hot path, so hourly is ample.
const MAINTENANCE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

pub struct ServeConfig {
    pub host: String,
    pub hook_port: u16,
    pub api_port: u16,
    pub db_path: PathBuf,
}

/// Callback address for the single active daemon. Resettable so an embedded
/// daemon can be stopped and restarted without stale provider callbacks.
pub static API_BASE: CallbackBase = CallbackBase(std::sync::RwLock::new(None));
pub struct CallbackBase(std::sync::RwLock<Option<String>>);
impl CallbackBase {
    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap().clone()
    }
    pub fn set(&self, value: String) -> Result<(), String> {
        *self.0.write().unwrap() = Some(value);
        Ok(())
    }
}

/// Where a PTY Claude launch sends its hooks (the bound hook port) and where
/// its per-launch `--settings` files live. Set while a daemon runs.
pub static HOOK_LAUNCH: std::sync::RwLock<Option<(u16, PathBuf)>> = std::sync::RwLock::new(None);

/// Answers "which launcher did the hub owner configure for `<provider>`?" for
/// the probes the daemon runs on its own (model lists, account usage). `None`
/// (or a blank answer) means no override: [`spawn::resolve_provider_bin`]
/// falls through to `WKS_<PROVIDER>_BIN`, then `PATH`, then the bare name, by
/// the shared rule in [`crate::harness_bin`].
///
/// This is a TRUSTED, in-process channel. Only the code that owns the running
/// daemon can install one ([`embedded::EmbeddedClient::set_provider_binaries`]);
/// no HTTP route, query param or request body can reach it. That is what keeps
/// a caller-supplied binary from ever being executed while still honouring the
/// owner's `agents.binaries.<provider>` setting.
pub type ProviderBinaryResolver = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The active daemon's [`ProviderBinaryResolver`]. Lives exactly as long as the
/// daemon lease, like [`API_BASE`] and [`HOOK_LAUNCH`].
pub(crate) static PROVIDER_BINARIES: std::sync::RwLock<Option<ProviderBinaryResolver>> =
    std::sync::RwLock::new(None);

/// Answers "which config folder does the launch profile `<id>` sign in from?"
/// for `/providers/claude/models?profile=<id>`: blank for the default login,
/// `None` for a profile the hub does not have.
pub type ProfileRootResolver = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The active daemon's [`ProfileRootResolver`]. Like [`PROVIDER_BINARIES`],
/// only the daemon's owner installs it
/// ([`embedded::EmbeddedClient::set_profile_roots`]): that route is a plain
/// `GET`, so it takes a profile id and never a folder.
pub(crate) static PROFILE_ROOTS: std::sync::RwLock<Option<ProfileRootResolver>> =
    std::sync::RwLock::new(None);

/// The active daemon's lookup of a configured ACP agent by id
/// ([`crate::providers::acp_agent::AcpAgentResolver`]): what
/// `/providers/acp/models?agent=<id>` runs. Like [`PROVIDER_BINARIES`], only
/// the daemon's owner installs it
/// ([`embedded::EmbeddedClient::set_acp_agents`]); a request names an agent
/// id, never a command.
pub(crate) static ACP_AGENTS: std::sync::RwLock<
    Option<crate::providers::acp_agent::AcpAgentResolver>,
> = std::sync::RwLock::new(None);

static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
struct DaemonLease;
impl DaemonLease {
    fn acquire() -> Result<Self> {
        anyhow::ensure!(
            !RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel),
            "a claudemon runtime is already active in this process"
        );
        Ok(Self)
    }
}
impl Drop for DaemonLease {
    fn drop(&mut self) {
        *API_BASE.0.write().unwrap() = None;
        *HOOK_LAUNCH.write().unwrap() = None;
        *PROVIDER_BINARIES.write().unwrap() = None;
        *PROFILE_ROOTS.write().unwrap() = None;
        *ACP_AGENTS.write().unwrap() = None;
        crate::agent_shim::reset();
        RUNNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub async fn run(cfg: ServeConfig) -> Result<()> {
    let _lease = DaemonLease::acquire()?;
    #[cfg(windows)]
    confine_to_job();
    run_controlled(cfg, process_shutdown(), None).await
}

async fn process_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = sigterm.recv() => {},
            _ = wait_for_parent_exit() => {},
        }
    }
    #[cfg(not(unix))]
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = wait_for_parent_exit() => {},
    }
}

async fn run_controlled(
    cfg: ServeConfig,
    shutdown: impl std::future::Future<Output = ()>,
    control: Option<embedded::Control>,
) -> Result<()> {
    // Bind both ports before starting workers. A partial startup failure drops
    // the first listener and cannot leak background tasks into a host runtime.
    let hook_addr: SocketAddr = format!("{}:{}", cfg.host, cfg.hook_port).parse()?;
    let api_addr: SocketAddr = format!("{}:{}", cfg.host, cfg.api_port).parse()?;
    let hook_listener = TcpListener::bind(hook_addr)
        .await
        .with_context(|| format!("binding hook server to {hook_addr}"))?;
    let api_listener = TcpListener::bind(api_addr)
        .await
        .with_context(|| format!("binding api server to {api_addr}"))?;
    let hook_addr = hook_listener.local_addr()?;
    let api_addr = api_listener.local_addr()?;
    let callback_host = if api_addr.ip().is_unspecified() {
        if api_addr.is_ipv4() {
            "127.0.0.1".to_owned()
        } else {
            "[::1]".to_owned()
        }
    } else if api_addr.is_ipv6() {
        format!("[{}]", api_addr.ip())
    } else {
        api_addr.ip().to_string()
    };
    let _ = API_BASE.set(format!("http://{callback_host}:{}", api_addr.port()));
    *HOOK_LAUNCH.write().unwrap() = Some((
        hook_addr.port(),
        cfg.db_path.with_file_name("claude-settings"),
    ));
    let store = SessionStore::new();
    if let Some(control) = &control {
        *control.cleanup.lock().unwrap() = Some(store.clone());
    }
    let db = Db::open(&cfg.db_path)
        .with_context(|| format!("opening db at {}", cfg.db_path.display()))?;
    tracing::info!(db = %cfg.db_path.display(), "sqlite store ready");
    if let Err(err) = db.forget_stop_reasons() {
        tracing::warn!(?err, "forgetting the last run's stop reasons failed");
    }
    match db.finish_deletes() {
        Ok(0) => {}
        Ok(count) => tracing::info!(count, "finished deletes that were cut off"),
        Err(err) => tracing::warn!(?err, "finishing the deletes that were cut off failed"),
    }
    crate::session::images::keep_uploads_beside(&cfg.db_path);
    // Usage folds beside the database, so a restart reads only what each
    // transcript gained instead of every transcript from its first line.
    crate::session::usage::persist_usage_under(cfg.db_path.with_file_name("usage-cache"));
    crate::providers::persist_models_at(cfg.db_path.with_file_name("model-cache.json"));

    // Repopulate the in-memory list from the DB so sessions survive a daemon
    // restart: prior agents reappear (as stopped — no process is attached, so
    // they show as resumable, not live) and can be resumed with
    // `claude --resume <id>`. Bounded to the most-recent window. Nothing is
    // deleted; stale ones come back archived (see `SessionState::is_archived`)
    // so they stay out of the default list but remain reachable.
    // Codex background-terminal logs a crashed or killed daemon left behind
    // (a driver removes its own on exit).
    tokio::task::spawn_blocking(crate::providers::codex_terminal_logs::sweep_stale);

    if let Err(err) = db.list_transcripts() {
        tracing::warn!(
            ?err,
            "looking where an earlier engine left its sessions failed"
        );
    }
    match db.load_recent_sessions(SESSION_HYDRATE_LIMIT) {
        Ok(sessions) if !sessions.is_empty() => {
            let count = sessions.len();
            crate::session::usage::sweep_persisted_usage(
                sessions.iter().filter_map(|s| s.transcript_path.as_deref()),
            );
            let ids: Vec<_> = sessions.iter().map(|session| session.id.clone()).collect();
            store.hydrate(sessions);
            for id in ids {
                match db.shown(&id) {
                    Ok(shown) => store.restore_shown(&id, shown),
                    Err(err) => {
                        tracing::warn!(session = %id, ?err, "its usage and plan could not be read")
                    }
                }
            }
            store.hydrate_execution(&db);
            tracing::info!(count, "hydrated prior sessions from db");
            // Before the first list is served, and before a session still
            // running under its shim is brought back to life. A slow disk
            // holds neither up: what it has not answered yet stays listed,
            // and is settled when it does.
            settle_within(&store, SETTLE_LIMIT).await;
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(?err, "hydrating sessions from db failed"),
    }

    // Agents a previous engine left running under shims (see
    // `crate::agent_shim`). Picked up here, before anything subscribes to
    // session updates (a replay re-runs every frame of an agent's journal, and
    // none of that is news) and before readiness: the hub's first inventory
    // revokes the credentials of every session it does not see live.
    let conv = ConversationStore::new();
    conv.restore_reactions(db.reactions());
    let kept = db.clone();
    conv.set_decision_store(move |id, decision| kept.record_decision(id, decision));
    let counted = store.clone();
    conv.set_use_store(move |id, used| counted.counted_in_chat(id, used));
    {
        let (conv, db) = (conv.clone(), db.clone());
        let chats = crate::store::chats::beside(&cfg.db_path);
        tokio::task::spawn_blocking(move || {
            conv.save_chats_in(&chats, &db);
        })
        .await?;
    }
    if let Some(control) = &control {
        *control.conversations.lock().unwrap() = Some(conv.clone());
    }
    store.unsent().keep_in(&db);
    if let Some(settings) = crate::agent_shim::configure(&cfg.db_path) {
        reattach_shims(&settings, &db, &store, &conv).await;
    }
    // Before a chat is read: what an agent that is gone did not get is in it.
    let settled = tokio::spawn(unsent::settle_left(store.clone(), conv.clone()));
    if tokio::time::timeout(SETTLE_LIMIT, settled).await.is_err() {
        tracing::warn!("messages that agents did not get are still on their way into the chats");
    }
    // Before this engine launches a terminal agent of its own. Shims or not:
    // an engine without them still finds the records of one that had them.
    let (dir, shims) = (
        cfg.db_path.with_file_name("claude-settings"),
        cfg.db_path.with_file_name("agent-shims"),
    );
    match tokio::task::spawn_blocking(move || init::prune_launch_settings(&dir, &shims)).await? {
        Ok(0) => {}
        Ok(count) => tracing::info!(count, "deleted unused launch settings files"),
        Err(err) => tracing::debug!(?err, "launch settings files left in place"),
    }

    // Persistence runs out-of-band: subscribe to the raw-hook broadcast and
    // write each event to SQLite without blocking the hook handler's response.
    spawn_persistence_task(db.clone(), store.clone(), store.subscribe_hooks());
    // History for every provider: hook persistence above only ever saw Claude
    // hooks. Rows from the session-update stream, plus transcript copies.
    history::spawn(store.clone(), db.clone());
    // Turn checkpoints for every provider: one worker per session snapshots
    // its work tree when a turn starts and ends (session::checkpoints).
    crate::session::checkpoints::spawn(store.clone(), conv.clone());

    // Periodic durability sweep: bound the in-memory session map and trim old
    // event rows (session rows are permanent history). The FIRST
    // sweep runs immediately inside this task (off the boot path, on a blocking
    // thread) so a long-lived DB is still trimmed on a daemon that rarely stays
    // up — WITHOUT the synchronous startup prune that used to run here and could
    // delay the api-server bind past the client's health-check window.
    spawn_maintenance_task(
        store.clone(),
        db.clone(),
        cfg.db_path.with_file_name("agent-shims"),
    );

    // Transcript tailer: daemon-owned conversation parsing. Streams structured
    // deltas to clients so they never re-read the JSONL themselves.
    conversation::spawn_tailer(store.clone(), conv.clone());

    tokio::spawn(crate::session::missed_ends::watch(store.clone()));

    // What became of the messages that agents are sent.
    tokio::spawn(unsent::watch(store.clone(), conv.clone()));

    // Chats of sessions from before they were saved, or that went on outside.
    chat_import::spawn(store.clone(), conv.clone(), db.clone());
    // And those that were kept long enough.
    let shims = cfg.db_path.with_file_name("agent-shims");
    conv.keeper().set_up(shims, control.is_some());
    retention::spawn(retention::Retention {
        store: store.clone(),
        conv: conv.clone(),
        db: db.clone(),
    });

    // Account-usage poller: fills the 5h/7d/monthly gauges for stream-transport
    // Claude sessions, whose wire events carry reset times but (in practice) no
    // utilization %. Costs zero tokens. See session::account_usage.
    //
    // By default every CONFIGURED account is polled, so the gauges are right on
    // a daemon with nothing running. The user can restrict that to accounts
    // with a live session (`usage.pollOnBoot: false` in the workspacer config,
    // passed by process launchers as WORKSPACER_USAGE_POLL_ON_BOOT or by an
    // embedded host as an explicit option). Read once here rather than inside
    // the loop: this is a boot decision.
    let poll_idle_accounts = control
        .as_ref()
        .and_then(|control| control.options.usage_poll_on_boot)
        .unwrap_or_else(crate::session::account_usage::poll_on_boot_enabled);
    tracing::info!(
        poll_on_boot = poll_idle_accounts,
        "account usage poller starting",
    );
    crate::session::account_usage::spawn_poller(store.clone(), poll_idle_accounts);

    // Ghost sweep: a session row whose teardown escaped (superseded generation,
    // crash between spawn and register) advertises a live-looking mode forever
    // for a process that is gone. Every 5 minutes, rows with no live plumbing
    // and 15+ minutes of silence flip to Stopped (hook-adopted sessions revive
    // on their next hook event, so a false positive self-heals; a ghost never
    // does). See SessionStore::sweep_ghost_sessions.
    {
        let store = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5 * 60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                store.sweep_ghost_sessions(time::Duration::minutes(15));
            }
        });
    }

    // Idle shutdown: off until a host sets a threshold
    // (`EmbeddedClient::set_idle_shutdown`). Each minute, quiet managed
    // sessions past it have their provider process tree stopped; the row
    // stays, reads Paused (`stop_reason: "idle"`) and resumes on its next
    // message. See SessionStore::stop_idle_sessions for the race fence.
    {
        let store = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(IDLE_SWEEP_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if let Some(after) = store.idle_shutdown() {
                    store.stop_idle_sessions(after);
                }
            }
        });
    }

    // Agents that fell silent mid-turn. See SessionStore::mark_quiet.
    {
        let (store, conv) = (store.clone(), conv.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(QUIET_SWEEP_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                store.mark_quiet(&conv, crate::session::prompt_cache::now_ms());
            }
        });
    }

    tracing::info!(%hook_addr, "hook server listening");
    tracing::info!(%api_addr, "api server listening");

    // Same Host allowlist as the API router below — the hook port is an
    // unauthenticated write surface and was the one router that never got it.
    let hook_app = hook::router_with_host(
        store.clone(),
        conv.clone(),
        db.clone(),
        Some(cfg.host.clone()),
    );
    // Retained past the `store` move into ApiState so shutdown can kill the PTY
    // children the daemon spawned (they have no kill-on-drop).
    let store_for_shutdown = store.clone();
    let conv_for_shutdown = conv.clone();
    let api_app = api::router_with_host(
        api::ApiState { store, db, conv },
        // Accept the daemon's own bind address as a valid Host (loopback is
        // always accepted); wildcard binds add nothing (see `AllowedHosts`).
        Some(cfg.host.clone()),
    );

    // Fence only spawn handlers: parked MCP questions must not delay shutdown.
    // The read guard spans admission through PTY registration, so no HTTP
    // handler can publish a child after shutdown takes its cleanup snapshot.
    let spawn_closed = std::sync::Arc::new(tokio::sync::RwLock::new(false));
    let spawn_gate = spawn_closed.clone();
    let api_app = api_app.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let gate = spawn_gate.clone();
            async move {
                let path = request.uri().path();
                if matches!(
                    path,
                    "/sessions/spawn" | "/sessions/spawn-managed" | "/sessions/prewarm"
                ) {
                    let closed = gate.read().await;
                    if *closed {
                        use axum::response::IntoResponse;
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            "daemon is shutting down",
                        )
                            .into_response();
                    }
                    let response = next.run(request).await;
                    drop(closed);
                    response
                } else {
                    next.run(request).await
                }
            }
        },
    ));

    let command_task = control
        .map(|control| embedded::serve_commands(control, api_app.clone(), hook_addr, api_addr));
    let mut hook_task =
        tokio::spawn(async move { axum::serve(hook_listener, hook_app).tcp_nodelay(true).await });
    let mut api_task =
        tokio::spawn(async move { axum::serve(api_listener, api_app).tcp_nodelay(true).await });
    let result = tokio::select! {
        result = &mut hook_task => result.context("hook listener task failed").and_then(|r| r.context("hook listener failed")),
        result = &mut api_task => result.context("API listener task failed").and_then(|r| r.context("API listener failed")),
        _ = shutdown => Ok(()),
    };
    // First, as the agents below take a while.
    conv_for_shutdown.stop_rewriting();
    // Stop ingress first, then release managed drivers and kill/reap PTYs.
    // The embedded owner drops its dedicated runtime after this returns,
    // cancelling all daemon workers and dropping kill-on-drop provider children.
    hook_task.abort();
    api_task.abort();
    if let Some(task) = command_task {
        task.abort();
        let _ = task.await;
    }
    // A spawn may still be waiting for an incomplete HTTP request body. Do not
    // let that client prevent the embedded owner from cancelling its runtime.
    // On timeout the owner still sweeps PTYs during/after runtime destruction.
    let drained =
        tokio::time::timeout(std::time::Duration::from_secs(2), spawn_closed.write()).await;
    let admission_result = match drained {
        Ok(mut closed) => {
            *closed = true;
            Ok(())
        }
        Err(_) => Err(anyhow::anyhow!(
            "timed out draining active spawn requests during shutdown"
        )),
    };
    // A pre-warmed CLI is no session: nothing keeps it across a restart.
    store_for_shutdown.warm.discard(None, None);
    store_for_shutdown.shutdown_children().await;
    // Let managed drivers observe closed input channels and run their teardown.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let _ = tokio::task::spawn_blocking(move || {
        conv_for_shutdown.close_chats(crate::agent_shim::detaching(), CHATS_LIMIT)
    })
    .await;
    admission_result?;
    result?;

    Ok(())
}

/// How long an engine that stops waits for its chats to be written.
const CHATS_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long boot waits to learn which restored sessions were never used.
const SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long boot waits for reattached agents' journals to be replayed. A host
/// that limits a whole start gives it longer than this.
const REATTACH_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// And for an agent that must answer first. A server answers at once or is
/// busy (OpenCode for a minute, on its first use of a config folder) or hangs:
/// its session is live and its chat whole meanwhile, so it catches up later.
const ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How many of a reattached terminal agent's latest hooks rebuild its state.
const REATTACH_HOOKS: usize = 2000;

/// Open the log of a session whose agent an earlier engine left running,
/// before its driver replays anything into it. `dir`: its shim's.
async fn open_picked_up(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    (session_id, provider): (&str, &str),
    dir: &std::path::Path,
) {
    conv.was_here(session_id);
    let id = crate::session::state::Provider::from(provider);
    let Some(adapter) = crate::providers::adapter::managed_adapter(&id) else {
        return;
    };
    let load = || async {
        let (owner, owned) = (conv.clone(), session_id.to_owned());
        let chat = tokio::task::spawn_blocking(move || owner.load_chat(&owned));
        chat.await.unwrap_or_default()
    };
    let mut chat = load().await;
    let life = dir.file_name().unwrap_or_default().to_string_lossy();
    // What the chat gets from the file here is of the agent that still runs.
    let mut missed_from = None;
    if adapter.chat_file(false).is_some() && !chat.as_ref().is_some_and(|c| c.heard(&life)) {
        // An engine that did not save this chat started or drove the agent:
        // what was said before it did is only in the file.
        if let Err(why) =
            chat_import::bring_up_whole(conv, db, session_id, store.get(session_id)).await
        {
            tracing::warn!(session = %session_id, %why, "an agent goes on without all of its history");
        }
        missed_from = Some(chat.map_or(0, |chat| chat.last_seq()));
        chat = load().await;
    } else if adapter.chat_file(false).is_some() {
        // One before that had the agent in between, and saved all it said as if
        // this chat had none of it: it is still in the agent's journal.
        let (owner, owned) = (conv.clone(), session_id.to_owned());
        let dropped = tokio::task::spawn_blocking(move || owner.drop_replayed(&owned, |_| true));
        match dropped.await {
            Ok(Ok(0)) | Err(_) => {}
            Ok(Ok(_)) => chat = load().await,
            Ok(Err(err)) => {
                tracing::warn!(session = %session_id, ?err, "a chat may have some of its items twice");
            }
        }
    }
    let cwd = store.get(session_id).and_then(|state| state.cwd);
    conv.open_chat(session_id, provider, cwd.as_deref(), chat);
    if let Some(from) = missed_from {
        conv.life_goes_on(session_id, from);
    }
}

/// Reconnect to every agent shim a previous engine left running, newest per
/// session (an older duplicate is stopped), and wait (bounded) for their
/// journals to be replayed.
async fn reattach_shims(
    settings: &crate::agent_shim::Settings,
    db: &Db,
    store: &SessionStore,
    conv: &ConversationStore,
) {
    // A pre-warm no spawn adopted is killed, never reattached.
    let found = crate::agent_shim::discover_killing_prewarms(settings);
    // Nor is an agent the previous engine told to stop: its app closed, so
    // its session is over (it reads Paused), however long the agent takes.
    let found = crate::agent_shim::see_off_stopping(found);
    // One that died with its shim has nothing left, unless its last words are
    // only there.
    let (found, over): (Vec<_>, Vec<_>) = found.into_iter().partition(|shim| {
        !shim.dead || crate::providers::leaves_words(&shim.record.provider, &shim.record.transport)
    });
    for shim in over {
        let session_id = &shim.record.session_id;
        let goes_on = |other: &crate::agent_shim::Found| other.record.session_id == *session_id;
        if shim.record.provider == "claude" && !found.iter().any(goes_on) {
            if let Ok((_, records)) = crate::agent_shim::attach(&shim).await {
                crate::providers::claude_stream::observe_conversations(store, session_id, records);
            }
        }
        shim.discard();
    }
    let dormant = crate::agent_shim::discover_dormant(settings);
    if found.is_empty() && dormant.is_empty() {
        return;
    }
    // They are sorted, the dead first and then oldest first, so the newest
    // that runs wins per session (and per role: a Codex session has its
    // app-server and the TUI attached to it).
    let mut newest: std::collections::HashMap<(String, String, String), crate::agent_shim::Found> =
        std::collections::HashMap::new();
    let mut superseded = Vec::new();
    for shim in found {
        let key = (
            shim.record.session_id.clone(),
            shim.record.provider.clone(),
            shim.record.transport.clone(),
        );
        if let Some(older) = newest.insert(key, shim) {
            superseded.push(older);
        }
    }
    // A provider's companion processes go with its main one.
    let mut companions: std::collections::HashMap<String, crate::agent_shim::Found> =
        std::collections::HashMap::new();
    newest.retain(|(session_id, provider, transport), shim| {
        if crate::providers::is_companion_shim(provider, transport) {
            companions.insert(session_id.clone(), shim.clone());
            false
        } else {
            true
        }
    });
    let mut newest: std::collections::HashMap<String, crate::agent_shim::Found> = newest
        .into_iter()
        .map(|((session_id, _, _), shim)| (session_id, shim))
        .collect();
    let stop_later = |older: crate::agent_shim::Found| {
        tokio::spawn(async move {
            if let Ok((mut agent, _)) = crate::agent_shim::attach(&older).await {
                let _ = agent.shutdown(std::time::Duration::from_secs(3)).await;
            }
        });
    };
    for older in superseded {
        stop_later(older);
    }
    let mut replays = Vec::new();
    // Replays one, however long it takes, then puts back when its last turn
    // ended and what happened last, as the previous engine left them.
    let replaying = |replayed: tokio::sync::oneshot::Receiver<()>, replay| {
        tokio::spawn(async move {
            let _ = replayed.await;
            drop(replay);
        })
    };
    // Sessions with no process between turns; a turn in flight is a shim of
    // the same session, handed over with it. Oldest first: a newer record
    // of the same session supersedes an older one.
    let mut revived = std::collections::HashMap::new();
    for record in dormant {
        if let Some(older) = revived.insert(record.record.session_id.clone(), record) {
            let _ = std::fs::remove_dir_all(&older.dir);
        }
    }
    // Their chats, all before the first driver starts: what that saves can hold
    // up each later read while another program keeps the file.
    for (session_id, left) in &revived {
        conv.set_decisions(session_id, db.decisions(session_id));
        let of = (session_id.as_str(), left.record.provider.as_str());
        open_picked_up(store, conv, db, of, &left.dir).await;
    }
    for (session_id, shim) in &newest {
        if revived.contains_key(session_id) {
            continue;
        }
        // Instructions sent at launch, so a replayed transcript drops them.
        conv.set_launch_preambles(session_id, db.launch_preambles(session_id));
        conv.set_decisions(session_id, db.decisions(session_id));
        let of = (session_id.as_str(), shim.record.provider.as_str());
        open_picked_up(store, conv, db, of, &shim.dir).await;
    }
    for (session_id, record) in revived {
        let turn = newest.remove(&session_id);
        let provider = record.record.provider.clone();
        let dir = record.dir.clone();
        let replay = store.replaying(&session_id);
        match crate::providers::revive_dormant(store.clone(), conv.clone(), record, turn) {
            Some(replayed) => {
                tracing::info!(session = %session_id, %provider, "reviving a session from a previous engine");
                replays.push((REATTACH_LIMIT, replaying(replayed, replay)));
            }
            None => {
                tracing::warn!(session = %session_id, %provider, "a dormant session this engine cannot drive; dropping it");
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
    for (session_id, shim) in newest {
        let (provider, transport) = (shim.record.provider.clone(), shim.record.transport.clone());
        if shim.dead {
            // Its session is over, whatever its driver makes of it: only the
            // chat takes in what the agent said.
            let journal = shim.clone();
            let its_own = SessionStore::new();
            let mut updates = its_own.subscribe();
            match crate::providers::reattach_session(its_own, conv.clone(), shim, None) {
                Some(_) => {
                    tracing::info!(session = %session_id, %provider, "reading the last words of an agent that is gone");
                    // Until the driver has ended, not only read them: it lets go
                    // of the chat then, which may be another agent's by now if
                    // the session was started again.
                    let read = tokio::spawn(async move {
                        use tokio::sync::broadcast::error::RecvError;
                        while !matches!(updates.recv().await, Err(RecvError::Closed)) {}
                    });
                    replays.push((REATTACH_LIMIT, read));
                }
                None => journal.discard(),
            }
            continue;
        }
        let companion = companions.remove(&session_id);
        let replay = store.replaying(&session_id);
        store.note_found_running(&session_id);
        let reattached = if provider == crate::daemon::spawn::NATIVE_PTY_PROVIDER {
            // A terminal agent's state comes from its hooks, and the last of
            // those may have fired long ago (an agent idle at its prompt).
            let hooks = db
                .hooks_since_start(&session_id, REATTACH_HOOKS)
                .unwrap_or_else(|error| {
                    tracing::warn!(session = %session_id, %error, "reading a reattached agent's hooks");
                    Vec::new()
                });
            Some(crate::daemon::spawn::reattach_native_pty(
                store.clone(),
                conv.clone(),
                shim,
                hooks,
            ))
        } else {
            crate::providers::reattach_session(store.clone(), conv.clone(), shim, companion)
        };
        let state = store.get(&session_id);
        let in_doubt = state.as_ref().filter(|state| state.may_be_anothers);
        if let Some(path) = in_doubt.and_then(|state| state.transcript_path.as_ref()) {
            match db.went_on_itself(&session_id, path) {
                Ok(true) => store.is_in_its_own(&session_id),
                Ok(false) => {}
                Err(err) => tracing::warn!(?err, "looking where a terminal went on failed"),
            }
        } else if let Some(state) = state.filter(|state| state.provider.is_claude()) {
            let its: Vec<_> = state.transcripts().cloned().collect();
            match db.was_put_in(&session_id, &its) {
                Ok(Some((path, true))) => store.leaves_anothers(&session_id, path),
                Ok(Some((path, false))) => store.was_put_in(&session_id, path),
                Ok(None) => {}
                Err(err) => tracing::warn!(?err, "looking where a terminal was put failed"),
            }
        }
        let limit = if crate::providers::must_answer(&provider, &transport) {
            ANSWER_LIMIT
        } else {
            REATTACH_LIMIT
        };
        match reattached {
            Some(replayed) => {
                tracing::info!(session = %session_id, %provider, %transport, "reattaching to a running agent");
                // A terminal is only once it is attached.
                if provider != crate::daemon::spawn::NATIVE_PTY_PROVIDER {
                    store.is_still_running(&session_id);
                }
                replays.push((limit, replaying(replayed, replay)));
            }
            None => tracing::warn!(
                session = %session_id,
                %provider,
                %transport,
                "an agent shim this engine cannot drive; leaving it to its orphan timeout"
            ),
        }
    }
    // A companion whose main process is gone has nothing left to serve.
    for (_, orphan) in companions {
        stop_later(orphan);
    }
    let count = replays.len();
    let started = std::time::Instant::now();
    // One that takes longer goes on by itself.
    let replays = replays
        .into_iter()
        .map(|(limit, replay)| tokio::time::timeout(limit, replay));
    let late = futures::future::join_all(replays).await;
    let late = late.iter().filter(|replay| replay.is_err()).count();
    if late > 0 {
        tracing::warn!(late, "reattached agents still replaying; continuing boot");
    }
    tracing::info!(
        count,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "reattached running agents"
    );
}

/// Resolves when our parent process exits, so a daemon launched by the desktop
/// app never outlives it (no orphaned listeners holding ports 7890/7891).
///
/// Two independent triggers race, and whichever fires first wins:
///
///  1. **stdin EOF** — the launcher hands us a stdin pipe and holds the write
///     end open for its whole life; when it dies the kernel closes the pipe and
///     our read returns EOF. Fastest path when it works.
///  2. **parent-pid poll** — the safety net for Windows, where libuv marks the
///     stdio pipe handles inheritable, so a sibling daemon inherits a duplicate
///     of *our* stdin write handle. That duplicate keeps the pipe open after the
///     launcher dies, so EOF never arrives and the daemons keep each other's
///     ports hostage. Polling `WORKSPACER_PARENT_PID` for the launcher's death
///     doesn't depend on the pipe, so it frees the ports regardless.
///
/// Gated on `WORKSPACER_PARENT_PID` (set by the launcher): when it's unset — a
/// manual `claudemon serve` from a terminal — neither trigger resolves, so the
/// daemon keeps running.
async fn wait_for_parent_exit() {
    let Some(pid_os) = std::env::var_os("WORKSPACER_PARENT_PID") else {
        std::future::pending::<()>().await;
        return;
    };
    let parent_pid: Option<u32> = pid_os.to_str().and_then(|s| s.trim().parse().ok());

    // Path 1: stdin EOF. We discard any bytes the parent writes; only EOF matters.
    let eof = async {
        use tokio::io::AsyncReadExt;
        let mut stdin = tokio::io::stdin();
        let mut buf = [0u8; 256];
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => break, // parent closed the pipe (exited)
                Ok(_) => {}              // ignore anything the parent writes
            }
        }
    };

    // Path 2: watch the launcher pid — a pinned process handle on Windows
    // (immune to PID reuse, fires the instant the launcher exits), a liveness
    // poll elsewhere. If the pid didn't parse, this arm never resolves and we
    // fall back to the EOF path alone.
    let poll = async {
        match parent_pid {
            Some(pid) => parent_exit_signal(pid).await,
            None => std::future::pending::<()>().await,
        }
    };

    tokio::select! {
        _ = eof => {}
        _ = poll => {}
    }
}

/// How often the parent-pid safety net checks whether the launcher is still alive.
#[cfg(unix)]
const PARENT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Resolves once the launcher process has exited (Unix: 1s liveness poll —
/// PIDs recycle slowly there and `kill -0` is cheap).
#[cfg(unix)]
async fn parent_exit_signal(pid: u32) {
    loop {
        tokio::time::sleep(PARENT_POLL_INTERVAL).await;
        if !parent_alive(pid) {
            break; // launcher gone
        }
    }
}

/// Resolves once the launcher process has exited.
///
/// Windows pins a handle to the launcher ONCE and blocks on it. Re-opening the
/// pid per poll (the old approach) races Windows' aggressive PID reuse: if
/// another process claimed the launcher's pid between polls, the watcher
/// believed the launcher was alive forever and the daemon held ports
/// 7890/7891 until killed by hand. A pinned handle references the original
/// process object, which becomes signaled on exit no matter who now owns the
/// pid number.
#[cfg(windows)]
async fn parent_exit_signal(pid: u32) {
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    type Handle = *mut core::ffi::c_void;
    extern "system" {
        fn OpenProcess(access: u32, inherit_handle: i32, pid: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return; // can't open the pid → the launcher is already gone
    }
    // Raw pointers aren't Send; carry the handle across the blocking task as a
    // plain integer.
    let handle_bits = handle as usize;
    let _ = tokio::task::spawn_blocking(move || unsafe {
        let h = handle_bits as Handle;
        WaitForSingleObject(h, INFINITE); // blocks until the launcher exits
        CloseHandle(h);
    })
    .await;
}

/// Whether process `pid` is still running. Probes existence without disturbing
/// the process; on any ambiguity it errs toward "alive" so we never shut down a
/// daemon whose launcher is actually still up.
#[cfg(unix)]
fn parent_alive(pid: u32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    // Signal 0 delivers nothing; it just checks that the pid is a live process.
    match kill(Pid::from_raw(pid as i32), None) {
        Ok(()) => true,
        Err(Errno::EPERM) => true, // exists, but we may not signal it
        Err(_) => false,           // ESRCH (gone) or anything else → treat as dead
    }
}

/// Put the daemon (and all future children) in a kill-on-job-close Windows
/// job object. When the daemon's last handle to the job closes — which its own
/// death guarantees — the OS terminates every process in the job: all the PTY
/// children (claude.exe, conhost, shells) die with the daemon instead of
/// orphaning. Nested jobs are fine on Win8+; failure is logged and non-fatal
/// (the clean-shutdown path still runs kill_all_ptys).
#[cfg(windows)]
fn confine_to_job() {
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    // JobObjectExtendedLimitInformation
    const JOB_OBJECT_INFO_CLASS_EXTENDED: u32 = 9;
    type Handle = *mut core::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    extern "system" {
        fn CreateJobObjectW(attrs: *mut core::ffi::c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            class: u32,
            info: *const core::ffi::c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
    }

    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            tracing::warn!("job object confinement unavailable (CreateJobObject failed)");
            return;
        }
        let mut info = ExtendedLimits::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JOB_OBJECT_INFO_CLASS_EXTENDED,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<ExtendedLimits>() as u32,
        ) == 0
        {
            tracing::warn!("job object confinement unavailable (SetInformationJobObject failed)");
            CloseHandle(job);
            return;
        }
        if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            tracing::warn!("job object confinement unavailable (AssignProcessToJobObject failed)");
            CloseHandle(job);
            return;
        }
        // Intentionally leak `job`: it must stay open for the daemon's whole
        // life — its close (at process death) is exactly the kill trigger.
        tracing::info!("confined to kill-on-close job object (child PTYs die with the daemon)");
    }
}

/// Periodic durability sweep. Evicts archived (Stopped + stale) sessions from
/// the in-memory map, drops the hooks of ended sessions and gives their space
/// back to the disk, on a slow interval.
/// Session rows are never deleted here: History keeps every session
/// (`store::history`). See `SessionStore::evict_stale_stopped` and
/// `Db::trim_hooks`.
fn spawn_maintenance_task(store: SessionStore, db: Db, shims: std::path::PathBuf) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(MAINTENANCE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Tool output is no longer stored; what an earlier engine stored goes
        // once per run (an older engine may have run in between).
        let mut stored_output = Some(0);
        let mut hooks = crate::store::HookTrim::default();
        // The first tick fires immediately, so the startup GC pass happens here
        // in the background (not synchronously before the servers bind), then
        // every MAINTENANCE_INTERVAL after.
        loop {
            interval.tick().await;
            let evicted = store.evict_stale_stopped();
            if evicted > 0 {
                tracing::info!(evicted, "evicted archived sessions from memory");
            }
            match trim_ended_hooks(&db, &store, &shims, &mut hooks).await {
                Ok(0) => {}
                Ok(trimmed) => tracing::info!(trimmed, "trimmed the hooks of ended sessions"),
                Err(err) => tracing::warn!(?err, "trimming ended sessions' hooks failed"),
            }
            if let Err(err) = compact_db(&db, &mut stored_output).await {
                tracing::warn!(?err, "making the db file smaller failed; will retry");
            }
        }
    });
}

/// The pause between two short steps of maintenance: everything else waits for
/// the same connection meanwhile, and shutting down waits for one step at most.
const PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

/// Drop the stored hooks of sessions that ended about a day ago
/// ([`Db::find_ended_hooks`]), in short steps. Never of one whose agent may
/// still run: live in `store`, or with a shim's record under `shims`, which
/// the store shows as stopped until it is reattached.
pub(crate) async fn trim_ended_hooks(
    db: &Db,
    store: &SessionStore,
    shims: &std::path::Path,
    trim: &mut crate::store::HookTrim,
) -> anyhow::Result<usize> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let shims = shims.to_path_buf();
    let mut state = std::mem::take(trim);
    let (finder, mut total) = (db.clone(), 0);
    let (found, shimmed) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let shimmed = crate::agent_shim::recorded_sessions(&shims)?;
        finder.find_ended_hooks(
            &mut state,
            now - crate::store::HOOKS_KEPT_SECS,
            now - crate::session::state::ARCHIVE_AFTER_SECONDS,
            SESSION_HYDRATE_LIMIT,
        )?;
        Ok((state, std::sync::Arc::new(shimmed)))
    })
    .await??;
    *trim = found;
    while trim.pending() {
        let (db, store, shimmed) = (db.clone(), store.clone(), shimmed.clone());
        let mut state = std::mem::take(trim);
        let (state, changed) = tokio::task::spawn_blocking(move || {
            let running = |id: &str| {
                shimmed.contains(id)
                    || crate::agent_shim::is_shimmed(id)
                    || store
                        .get(id)
                        .is_some_and(|s| s.mode != SessionMode::Stopped)
            };
            let changed = db.trim_hooks(&mut state, running);
            (state, changed)
        })
        .await?;
        *trim = state;
        total += changed?;
        tokio::time::sleep(PAUSE).await;
    }
    Ok(total)
}

/// Drop the tool payloads still stored after the row `stored_output` (`None`:
/// all of it is gone), then give free space back to the disk. In short steps
/// with a [`PAUSE`] after each.
pub(crate) async fn compact_db(db: &Db, stored_output: &mut Option<i64>) -> anyhow::Result<()> {
    while let Some(after) = *stored_output {
        let db = db.clone();
        *stored_output =
            tokio::task::spawn_blocking(move || db.strip_stored_output(after)).await??;
        tokio::time::sleep(PAUSE).await;
    }
    let rebuilt = db.clone();
    if let Err(err) = tokio::task::spawn_blocking(move || rebuilt.rebuild_mostly_free()).await? {
        tracing::warn!(
            ?err,
            "rebuilding the db file failed; giving space back in steps"
        );
    }
    loop {
        let db = db.clone();
        if !tokio::task::spawn_blocking(move || db.give_back_space()).await?? {
            return Ok(());
        }
        tokio::time::sleep(PAUSE).await;
    }
}

/// Upper bound on hook events committed in one transaction.
const PERSIST_BATCH: usize = 256;

fn spawn_persistence_task(
    db: Db,
    store: SessionStore,
    mut rx: tokio::sync::broadcast::Receiver<HookEvent>,
) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    // Hooks arrive in bursts (a tool call is Pre+Post plus
                    // notifications); commit whatever is already queued as
                    // one transaction instead of a commit each.
                    let mut batch = vec![event];
                    let mut lagged = 0;
                    while batch.len() < PERSIST_BATCH {
                        match rx.try_recv() {
                            Ok(event) => batch.push(event),
                            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                                lagged += n
                            }
                            Err(_) => break,
                        }
                    }
                    if lagged > 0 {
                        tracing::warn!(skipped = lagged, "persistence task lagged");
                    }
                    // The model this session was ASKED for, carried into the
                    // same statement that CREATES its row. A spawn records it
                    // in memory before any row exists (rows are born from the
                    // first hook event), so writing it separately would UPDATE
                    // nothing and the row would then be inserted with a NULL —
                    // and a daemon restart would revert a 1M session to the
                    // table's guess for its marker-stripped transcript id.
                    // …and WHICH ACCOUNT it bills against, for the same reason
                    // and through the same statement. `None` here is a real
                    // answer — a session the daemon did not spawn genuinely has
                    // no attribution, and NULL says so rather than defaulting
                    // it onto the primary account.
                    let batch: Vec<_> = batch
                        .into_iter()
                        .map(|event| {
                            let selection = store.requested_model_selection(&event.session_id);
                            let config_root = store.config_root(&event.session_id);
                            (event, selection, config_root)
                        })
                        .collect();
                    let db_inner = db.clone();
                    // Run the synchronous sqlite write on the blocking pool so
                    // we don't tie up an async worker on file I/O.
                    let result = tokio::task::spawn_blocking(move || {
                        db_inner.record_events_with_spawn_facts(batch.iter().map(
                            |(event, selection, config_root)| {
                                (
                                    event,
                                    crate::store::SpawnFacts {
                                        requested_selection: selection.as_ref(),
                                        config_root: config_root.as_deref(),
                                    },
                                )
                            },
                        ))
                    })
                    .await
                    .unwrap_or_else(|join_err| Err(anyhow::anyhow!(join_err)));
                    match result {
                        Ok(results) => {
                            for err in results.into_iter().filter_map(Result::err) {
                                tracing::warn!(?err, "persisting hook event failed");
                            }
                        }
                        Err(err) => tracing::warn!(?err, "persisting hook events failed"),
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "persistence task lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::debug!("hook broadcast closed; persistence task exiting");
                    break;
                }
            }
        }
    });
}

/// Learn which restored sessions were never used, waiting at most `limit`:
/// the look goes on without its caller, and publishes what it finds.
async fn settle_within(store: &SessionStore, limit: std::time::Duration) {
    let settling = tokio::spawn({
        let store = store.clone();
        async move { store.settle_restored().await }
    });
    if tokio::time::timeout(limit, settling).await.is_err() {
        tracing::warn!("still looking for transcripts of restored sessions");
    }
}

#[cfg(test)]
mod settle_tests {
    use super::*;
    use crate::session::state::Transport;
    use crate::session::PendingWrite;

    /// The database says of all four that they ended. Two may still run: one
    /// is live in memory, one has a shim that was not reattached.
    #[tokio::test]
    async fn the_hooks_of_an_agent_that_may_still_run_are_kept() {
        use crate::store::{Db, HookTrim};
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("state.db")).unwrap();
        let store = SessionStore::new();
        for id in ["ended", "live", "stopped", "shimmed"] {
            for event in ["SessionStart", "Stop", "SessionEnd"] {
                let hook = HookEvent {
                    event: event.into(),
                    session_id: id.into(),
                    cwd: Some("/w".into()),
                    timestamp: time::OffsetDateTime::from_unix_timestamp(1000).ok(),
                    payload: Default::default(),
                };
                db.record_event(&hook).unwrap();
            }
        }
        rusqlite::Connection::open(dir.path().join("state.db"))
            .unwrap()
            .execute("UPDATE sessions SET ended_at = 1000", [])
            .unwrap();
        store.register_managed("live", "/w", "claude");
        store.register_managed("stopped", "/w", "claude");
        store.set_managed_mode("stopped", SessionMode::Stopped, PendingWrite::Keep);
        let shims = dir.path().join("agent-shims");
        let shim = shims.join("one");
        std::fs::create_dir_all(&shim).unwrap();
        let record = shim.join(workspacer_shim::ENGINE_FILE);
        std::fs::write(&record, "{").unwrap();

        // Which session that one drives cannot be told, so nothing goes.
        let mut trim = HookTrim::default();
        assert!(trim_ended_hooks(&db, &store, &shims, &mut trim)
            .await
            .is_err());
        std::fs::write(
            &record,
            r#"{"session_id":"shimmed","provider":"claude","transport":"pty","config":null}"#,
        )
        .unwrap();
        let trimmed = trim_ended_hooks(&db, &store, &shims, &mut trim).await;
        assert_eq!(trimmed.unwrap(), 6);
        let hooks = |id: &str| db.hooks_since_start(id, 10).unwrap().len();
        assert_eq!([hooks("ended"), hooks("stopped")], [0, 0]);
        assert_eq!([hooks("live"), hooks("shimmed")], [3, 3]);
    }

    /// Boot does not wait for a look that takes too long, and the row it had
    /// no answer for is listed until there is one.
    #[test]
    fn a_slow_look_is_not_waited_for_and_still_answers() {
        // The look needs a blocking thread, and there is only one.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap()
            .block_on(a_look_that_waits_for_its_thread());
    }

    async fn a_look_that_waits_for_its_thread() {
        let root = crate::testtmp::dir().join(format!("settle-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let store = SessionStore::new();
        let (stream, dir) = (Some(Transport::Stream), root.to_string_lossy());
        store.register_managed_as("slow", "/work", "claude", stream, Some(&dir));
        store.set_managed_mode("slow", SessionMode::Stopped, PendingWrite::Keep);
        let mut updates = store.subscribe();
        let (free_the_thread, held) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || held.recv());
        settle_within(&store, std::time::Duration::from_millis(10)).await;
        assert!(!store.get("slow").unwrap().is_empty_stopped());
        drop(free_the_thread);
        let wait = std::time::Duration::from_secs(20);
        let update = tokio::time::timeout(wait, updates.recv()).await;
        assert!(update.unwrap().unwrap().state.is_empty_stopped());
        let _ = std::fs::remove_dir_all(root);
    }
}
