use crate::auth::{Identity, Kind};
use crate::protocol::{Event, Frame, matches, now};
use anyhow::{Result, anyhow, bail};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

const COMMAND_QUEUE: usize = 256;
const MAX_CONNECTIONS: usize = 1024;
const MAX_TOPICS: usize = 512;
const MAX_FRAME_TOPICS: usize = 256;
const MAX_PENDING: usize = 4096;
const MAX_DEMAND_TOPICS: usize = 4096;

/// Supplied by the runtime, never deserialized from a caller's parameters.
#[derive(Clone, Debug)]
pub struct Caller {
    pub call_id: u64,
    pub activity_seq: u64,
    pub federated: bool,
    pub connection_id: u64,
    pub authenticated_host: bool,
    pub trusted: bool,
    pub scope: String,
    pub plugin_id: String,
    pub token_id: String,
    /// Set when the call came through this hub's provider relay (a Node
    /// answering its central hub): the scope that relay was started with.
    /// The identity is the upstream caller's, so an owner call upstream is
    /// `authenticated_host` here too; a catalog-scope relay still never
    /// passes on owner trust (see [`Caller::keeps_host_trusted_config`]).
    pub relay_scope: Option<crate::provider_relay::Scope>,
    /// The name of the paired device calling, when it may decide what this
    /// method decides: by a right the owner gave it
    /// ([`crate::auth::decision_right`]), or a pull request by its Full control. The broker
    /// reads the device's record for each call that asks, so a right taken
    /// away or a device unpaired counts at once.
    pub decider: Option<String>,
    /// A linked hub the owner lets show and use agents' browsers calls one of
    /// [`crate::auth::LINKED_BROWSER`]. Read from its record like `decider`.
    pub shows_browsers: bool,
    /// One of the hub's own services calls (a job, the work queue). It holds
    /// the owner's authority but acts for agents too, so it is not the user.
    pub hub_service: bool,
}
impl Caller {
    /// Whether this call may write host-trusted config keys (Provider CLI
    /// paths, terminal shells, queue limits, scripts, ...): the server
    /// owner's own connection, or the owner's call relayed through a
    /// full-scope provider relay. A catalog-scope relay offers only shared
    /// stores, so its owner calls save like any other caller's.
    pub fn keeps_host_trusted_config(&self) -> bool {
        self.authenticated_host && self.relay_scope != Some(crate::provider_relay::Scope::Catalog)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LaunchPermit {
    pub(crate) call_id: u64,
    pub(crate) connection_id: u64,
    pub(crate) session_id: String,
    pub(crate) plugin_id: String,
    pub(crate) nonce: String,
}

type Handler = Arc<dyn Fn(Caller, Value) -> BoxFuture<'static, Result<Value>> + Send + Sync>;
/// A fixture's hook into startup: it runs once every context has installed,
/// before the runtime starts their work or admission opens, and may register
/// more handlers or swap a shared service.
#[cfg(test)]
pub type AfterServices = Arc<dyn Fn(&mut Registrar, &mut crate::services::Services) + Send + Sync>;

mod broker;
mod cleanup;
mod connection;
pub(crate) mod params;
mod registrar;
mod serve;
use broker::{Command, ConnectMode};
#[cfg(test)]
use broker::{Core, Peer, Pending, REVALIDATE_EVERY};
use connection::MISSED;
pub use connection::{Connection, EVENTS_MISSED};
pub(crate) use connection::{Outgoing, Room, SharedEvent};
pub use registrar::Registrar;
#[cfg(test)]
use serve::close_command_channel;
use serve::{Prepared, run};

/// What the embedding host configures before [`Hub::start`]: listeners,
/// credentials, directories, the engine, and any handlers the host owns.
///
/// It is configuration, not a service locator: the hub builds its shared
/// services from it once (`services::Services::build`) and then installs
/// every context's handlers on a [`Registrar`].
pub struct Options {
    #[cfg(test)]
    pub(crate) test_after_services: Option<AfterServices>,
    /// None starts an entirely in-memory hub: no listener or token required.
    pub listen: Option<SocketAddr>,
    pub mcp_listen: Option<SocketAddr>,
    /// TLS for `listen` (see `server::tls`). `None`: plain HTTP, as when a
    /// TLS-terminating proxy such as Tailscale Serve sits in front.
    pub tls: Option<crate::server::tls::Identity>,
    /// What `listen` does with a credential in a `?token=` URL. `None` reads
    /// `remote.legacyTokenLinks` from `config_dir`'s config.yaml at start.
    pub legacy_token_links: Option<crate::server::LegacyLinks>,
    /// `listen` sits behind a TLS-terminating proxy on another machine (the
    /// operator passed `--allow-insecure-remote`, as the Railway
    /// deployment does), so the client address is the one that proxy forwards.
    pub behind_proxy: bool,
    pub token: String,
    pub mcp_untokened: Option<crate::mcp::UntokenedAccess>,
    pub mcp_static_token: Option<String>,
    /// Claude settings file to strip legacy claudemon hook entries from at
    /// startup, with every configured Claude profile's; `None` strips none.
    /// Nothing is added to them: normal sessions use no hooks, and terminal
    /// sessions carry theirs per launch.
    pub claude_hook_settings: Option<std::path::PathBuf>,
    pub network_admin_socket: Option<std::path::PathBuf>,
    pub network_admin_token_file: Option<std::path::PathBuf>,
    pub uploads_to_worker: bool,
    pub control_plane_only: bool,
    pub provider_relay: Option<crate::provider_relay::Config>,
    pub scoped_tokens: Option<std::path::PathBuf>,
    pub data_dir: Option<std::path::PathBuf>,
    pub config_dir: Option<std::path::PathBuf>,
    /// What `config_dir` held before this process wrote into it. An entry
    /// point takes it before it creates the pairing identity, so the config
    /// store's first-load STATE LOSS check is not fooled by the files this
    /// start wrote itself. `None`: that check reads the directory as it is.
    pub config_dir_before_start: Option<crate::state_loss::Snapshot>,
    pub home_dir: Option<std::path::PathBuf>,
    pub jobs_file: Option<std::path::PathBuf>,
    /// The host work queue file. Defaults to `queue.json` next to `jobs_file`
    /// (else in `data_dir`); an empty path disables the queue.
    pub work_queue_file: Option<std::path::PathBuf>,
    pub machine_power_provider:
        Option<Arc<dyn crate::services::topology::machine_power::PowerProvider>>,
    /// Server mode (sleep-on-idle, aggressive session pausing). Only a
    /// standalone launcher sets it; see `services::topology::idle_host`.
    pub server_mode: Option<crate::services::topology::idle_host::Config>,
    pub federation_peers: Vec<crate::federation::Peer>,
    pub peers_file: Option<std::path::PathBuf>,
    pub plugins_dir: Option<std::path::PathBuf>,
    pub plugins_stream_logs: bool,
    pub sidecar_node: Option<String>,
    pub plugin_origin: String,
    pub trusted_hosts: Vec<String>,
    /// Proxy names this hub trusted at its owner's request (Tailscale Serve),
    /// reloaded at start and rewritten when sharing changes.
    pub trusted_hosts_file: Option<std::path::PathBuf>,
    pub push_dir: Option<std::path::PathBuf>,
    pub nodes_file: Option<std::path::PathBuf>,
    pub nodes_keep_failed_wakes_running: bool,
    pub plugin_examples_dir: Option<std::path::PathBuf>,
    pub engine: Option<claudemon::daemon::embedded::EmbeddedClient>,
    /// Shorter waits and extra switches for the built-in browser's tests.
    #[doc(hidden)]
    pub browser: crate::services::browser::Tuning,
    /// Stands in for this hub's sessions in the tests of session moves.
    #[doc(hidden)]
    pub move_host: Option<Arc<dyn crate::services::topology::session_move::Host>>,
    pub call_timeout: Duration,
    pub event_buffer: usize,
    /// The hub's session projection and the paired-worker projections. The
    /// host may seed or observe them; `Services` shares these same maps.
    pub(crate) session_snapshots: crate::services::sessions::row::Rows,
    pub(crate) remote_proxy_snapshots: crate::services::sessions::row::Rows,
    /// Live controls the engine acknowledged, shared the same way.
    pub(crate) confirmed_controls: Arc<crate::services::sessions::live_controls::ConfirmedControls>,
    pub(crate) remote_dispatch_delivery:
        Option<Arc<dyn crate::services::topology::remote_dispatch::Delivery>>,
    pub(crate) remote_dispatch_execution:
        Option<Arc<dyn crate::services::topology::remote_dispatch::Execution>>,
    /// The layout the roster curates with in place of this hub's own; a
    /// full-scope provider relay gets one the relay keeps current.
    pub(crate) upstream_layout: Option<Arc<std::sync::RwLock<Value>>>,
    /// Handlers the host registered before start (outside any context).
    registrar: Registrar,
    plugins: BTreeMap<String, (String, Vec<String>)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            test_after_services: None,
            listen: None,
            mcp_listen: None,
            tls: None,
            legacy_token_links: None,
            behind_proxy: false,
            token: String::new(),
            mcp_untokened: None,
            mcp_static_token: None,
            claude_hook_settings: None,
            network_admin_socket: None,
            network_admin_token_file: None,
            uploads_to_worker: false,
            control_plane_only: false,
            provider_relay: None,
            scoped_tokens: None,
            data_dir: None,
            config_dir: None,
            config_dir_before_start: None,
            home_dir: None,
            jobs_file: None,
            work_queue_file: None,
            machine_power_provider: None,
            server_mode: None,
            federation_peers: Vec::new(),
            peers_file: None,
            plugins_dir: None,
            plugins_stream_logs: false,
            sidecar_node: None,
            plugin_origin: String::new(),
            trusted_hosts: Vec::new(),
            trusted_hosts_file: None,
            push_dir: None,
            nodes_file: None,
            nodes_keep_failed_wakes_running: false,
            plugin_examples_dir: None,
            engine: None,
            browser: Default::default(),
            move_host: None,
            call_timeout: crate::protocol::CALL_BUDGET,
            event_buffer: 64,
            session_snapshots: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            remote_proxy_snapshots: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            confirmed_controls: Default::default(),
            remote_dispatch_delivery: None,
            remote_dispatch_execution: None,
            upstream_layout: None,
            registrar: Registrar::default(),
            plugins: BTreeMap::new(),
        }
    }
}

impl Options {
    /// Every registered method with the context whose install registered it
    /// (`None`: registered outside any context install, e.g. by the host).
    pub fn registered_contexts(
        &self,
    ) -> impl Iterator<Item = (&str, Option<crate::services::namespaces::Context>)> {
        self.registrar.registered_contexts()
    }
    /// Every registered method with the source location that registered it.
    pub fn registered_methods(
        &self,
    ) -> impl Iterator<Item = (&str, &'static std::panic::Location<'static>)> {
        self.registrar.registered_methods()
    }
    /// The host's own registrations, for fixtures that drive one context's
    /// sub-install directly.
    #[cfg(test)]
    pub(crate) fn registrar(&mut self) -> &mut Registrar {
        &mut self.registrar
    }
    pub fn plugin_token(
        mut self,
        token: impl Into<String>,
        id: impl Into<String>,
        provides: Vec<String>,
    ) -> Self {
        let id = id.into();
        let prefix = format!("{id}.");
        let provides = provides
            .into_iter()
            .filter(|p| {
                !id.is_empty()
                    && p.starts_with(&prefix)
                    && p != &prefix
                    && (!p[prefix.len()..].contains('*') || p == &(prefix.clone() + "*"))
            })
            .collect();
        self.plugins.insert(token.into(), (id, provides));
        self
    }
    /// Install a host-owned service before admission opens. Local methods cannot
    /// be claimed by a socket provider, and use the same dispatch for both hosts.
    ///
    /// Each method has exactly one owner: registering a method that already has
    /// a handler panics, in every build, naming both registration sites. Use
    /// [`Options::fallback_handler`] for a default another owner may supply
    /// first, and [`Options::replace_handler`] for a deliberate override.
    #[track_caller]
    pub fn handler<F, Fut>(mut self, method: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.registrar.handler(method, handler);
        self
    }
    /// Install `handler` only when no owner registered `method` already (see
    /// [`Registrar::fallback_handler`]).
    #[track_caller]
    pub fn fallback_handler<F, Fut>(mut self, method: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.registrar.fallback_handler(method, handler);
        self
    }
    /// Replace the handler registered for `method` on purpose (see
    /// [`Registrar::replace_handler`]).
    #[track_caller]
    pub fn replace_handler<F, Fut>(mut self, method: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.registrar.replace_handler(method, handler);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Starting,
    Ready {
        address: Option<SocketAddr>,
        mcp_address: Option<SocketAddr>,
    },
    Stopped,
    Failed(String),
}

/// Host owns this object. A window or a client disappearing never shuts down
/// the hub. No process-wide signal handlers are installed by the library.
pub struct Hub {
    handle: Handle,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<()>>>,
}

#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Command>,
    status: watch::Receiver<Status>,
}

impl Hub {
    pub fn start(options: Options) -> Result<Self> {
        let state_paths = cleanup::StatePaths::of(&options);
        cleanup::ensure_released(&state_paths)?;
        anyhow::ensure!(
            !options.control_plane_only || options.engine.is_none(),
            "control-plane-only cannot own an execution engine"
        );
        // Built before the runtime thread so a bad MCP policy fails `start`
        // itself.
        let mcp_access = match options.mcp_listen {
            Some(address) => Some(crate::mcp::access::Policy::new(
                options
                    .config_dir
                    .as_ref()
                    .map(|path| path.join("config.yaml")),
                options.mcp_untokened,
                options.mcp_static_token.clone().unwrap_or_default(),
                address.ip(),
            )?),
            None => None,
        };
        let prepared = Prepared { mcp_access };
        if options.event_buffer == 0 || options.event_buffer > 65536 {
            bail!("invalid event buffer");
        }
        if options.call_timeout.is_zero() {
            bail!("call timeout must be positive");
        }
        if (options.listen.is_some() || options.mcp_listen.is_some()) && options.token.is_empty() {
            bail!("a listener requires an explicit host token");
        }
        crate::server::policy::Policy::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            &options.trusted_hosts,
        )?;
        // Listener selection is host-owned. Every network adapter requires the
        // explicit credential above and pins browser policy to its actual socket.
        let (tx, rx) = mpsc::channel(COMMAND_QUEUE);
        let (state, status) = watch::channel(Status::Starting);
        let handle = Handle { tx, status };
        let worker_handle = handle.clone();
        let (stop, stopping) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("hub-backend".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
                        let rt = tokio::runtime::Builder::new_multi_thread()
                            .worker_threads(2)
                            .thread_name("hub-worker")
                            .enable_all()
                            .build()?;
                        let result = rt.block_on(run(options, prepared, worker_handle, rx, stopping, &state));
                        if !cleanup::shut_down(rt, state_paths, cleanup::LIMIT) {
                            bail!("hub shutdown reached its two-second runtime cleanup limit; blocking work is still finishing, and another hub over the same files cannot start until it has");
                        }
                        result
                    }))
                    .unwrap_or_else(|_| Err(anyhow!("hub runtime panicked")));
                state.send_replace(match &result {
                    Ok(()) => Status::Stopped,
                    Err(e) => Status::Failed(e.to_string()),
                });
                result
            })?;
        Ok(Self {
            handle,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }
    pub async fn ready(&self) -> Result<Option<SocketAddr>> {
        self.handle.ready().await
    }
    pub fn shutdown(mut self) -> Result<()> {
        self.stop_and_join()
    }
    fn stop_and_join(&mut self) -> Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow!("hub thread panicked"))??;
        }
        Ok(())
    }
}
impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

impl Handle {
    pub(crate) async fn publish_live_stream(
        &self,
        delivery: crate::services::sessions::live_streams::Delivery,
    ) -> Result<()> {
        self.tx
            .send(Command::LiveStream(delivery))
            .await
            .map_err(|_| anyhow!("hub stopped"))
    }
    /// A connection that calls on behalf of an upstream caller, for a
    /// provider relay started with `scope`.
    pub(crate) async fn connect_provider_caller(
        &self,
        proof: crate::protocol::ProviderCaller,
        scope: crate::provider_relay::Scope,
    ) -> Result<Connection> {
        let decider = proof.ticket_decider.clone();
        let identity = Identity::from_provider_caller(proof)?;
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(
            None,
            ConnectMode::Delegated(identity, scope, decider),
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting provider caller"))?
    }

    pub(crate) async fn provider_connection(&self, method: &str) -> Result<Option<u64>> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::ProviderConnection(method.into(), reply))
            .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped during provider observation"))
    }
    pub(crate) async fn evict_provider(
        &self,
        method: &str,
        expected_connection: u64,
    ) -> Result<bool> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::EvictProvider(
            method.into(),
            expected_connection,
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped during provider eviction"))
    }

    pub(crate) async fn disconnect_for_machine_stop(&self) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::MachineStop(reply)).await?;
        let clients = result
            .await
            .map_err(|_| anyhow!("hub stopped before client drain"))?;
        tokio::time::timeout(Duration::from_secs(5), async move {
            futures_util::future::join_all(clients.into_iter().map(|mut done| async move {
                while !*done.borrow() {
                    if done.changed().await.is_err() {
                        break;
                    }
                }
            }))
            .await;
        })
        .await
        .map_err(|_| anyhow!("interactive client close acknowledgement timed out"))?;
        Ok(())
    }

    pub(crate) async fn connect_service(&self) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(None, ConnectMode::Service, reply))
            .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting service"))?
    }
    pub(crate) async fn quiescence_clients(
        &self,
    ) -> Result<Vec<crate::services::topology::quiescence::ClientInfo>> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::QuiescenceClients(reply)).await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while reading client activity"))
    }

    /// Facade delegation preserves the inbound operator tier without granting
    /// authenticated-host administration. This never accepts wire metadata.
    pub(crate) async fn connect_facade(&self, token: String) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(
            Some((token.into(), false)),
            ConnectMode::Facade,
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting facade"))?
    }
    pub(crate) async fn connect_ephemeral_facade(
        &self,
        lease: crate::mcp::access::Lease,
    ) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(
            None,
            ConnectMode::EphemeralFacade(lease),
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting facade"))?
    }
    pub(crate) async fn begin_launch_preparation(
        &self,
        caller: &Caller,
        session_id: String,
        plugin_id: String,
    ) -> Result<LaunchPermit> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::BeginLaunch(
            caller.clone(),
            session_id,
            plugin_id,
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped during launch preparation"))?
    }
    pub(crate) async fn check_launch_preparation(
        &self,
        permit: &LaunchPermit,
        finish: bool,
    ) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::CheckLaunch(permit.clone(), finish, reply))
            .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped during launch preparation"))?
    }
    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }
    pub async fn ready(&self) -> Result<Option<SocketAddr>> {
        let mut status = self.status.clone();
        loop {
            match status.borrow_and_update().clone() {
                Status::Ready { address, .. } => return Ok(address),
                Status::Starting => (),
                Status::Stopped => bail!("hub stopped before readiness"),
                Status::Failed(e) => bail!("hub startup failed: {e}"),
            }
            status
                .changed()
                .await
                .map_err(|_| anyhow!("hub readiness channel closed"))?;
        }
    }
    /// A trusted in-process connection. Wire credentials are verified by the
    /// transport before it obtains this handle's connection.
    pub async fn connect(&self) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(None, ConnectMode::User, reply))
            .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting"))?
    }
    pub async fn connect_authenticated(
        &self,
        token: String,
        federated: bool,
    ) -> Result<Connection> {
        self.connect_authenticated_context(token, federated, false)
            .await
    }
    pub(crate) async fn connect_authenticated_context(
        &self,
        token: String,
        federated: bool,
        identity: bool,
    ) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(
            Some((token.into(), federated)),
            if identity {
                ConnectMode::UserIdentity
            } else {
                ConnectMode::User
            },
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting"))?
    }
    /// A paired device that just proved it holds the key of record `id`
    /// (`server::device`). The caller verified the proof.
    pub(crate) async fn connect_keyed_device(&self, id: String) -> Result<Connection> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Connect(
            Some((crate::auth::Credential::DeviceKey(id), false)),
            ConnectMode::User,
            reply,
        ))
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while connecting"))?
    }
    pub async fn health(&self) -> Result<Value> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Health(reply)).await?;
        result.await.map_err(|_| anyhow!("hub stopped"))
    }
    /// The host-owned handler of every local method, keyed by method, with the
    /// `file:line` that registered it. Socket providers are not included.
    pub async fn registered_handlers(&self) -> Result<BTreeMap<String, String>> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::RegisteredHandlers(reply)).await?;
        result.await.map_err(|_| anyhow!("hub stopped"))
    }
    /// The context whose install registered each local method (see
    /// `services::namespaces`); `None` for one registered outside any
    /// context, such as by the embedding host before start.
    pub async fn registered_contexts(
        &self,
    ) -> Result<BTreeMap<String, Option<crate::services::namespaces::Context>>> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::RegisteredContexts(reply)).await?;
        result.await.map_err(|_| anyhow!("hub stopped"))
    }
    /// Plugin lifecycle is host-owned; no bus frame can mint or revoke identity.
    pub async fn register_plugin(
        &self,
        token: String,
        id: String,
        provides: Vec<String>,
    ) -> Result<()> {
        anyhow::ensure!(
            !token.is_empty() && !id.is_empty(),
            "plugin identity must not be empty"
        );
        let (reply, result) = oneshot::channel();
        self.ask(Command::Plugin {
            token,
            identity: Some((id, provides)),
            reply,
        })
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while registering plugin"))?
    }
    pub async fn revoke_plugin(&self, token: String) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::Plugin {
            token,
            identity: None,
            reply,
        })
        .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while revoking plugin"))?
    }
    /// HTTP settings entitlement uses the same live registry as bus admission.
    pub(crate) async fn plugin_token_matches(&self, token: String, id: String) -> Result<bool> {
        let (reply, result) = oneshot::channel();
        self.ask(Command::PluginTokenMatches(token, id, reply))
            .await?;
        result
            .await
            .map_err(|_| anyhow!("hub stopped while checking plugin identity"))
    }
    pub fn publish(&self, event: Event) -> Result<()> {
        self.submit(Command::Publish(event))
    }
    /// Backpressure for owned asynchronous producers. Dropping a GUI receiver
    /// does not turn a temporary full command queue into a backend failure.
    pub async fn publish_wait(&self, event: Event) -> Result<()> {
        self.tx
            .send(Command::Publish(event))
            .await
            .map_err(|_| anyhow!("hub stopped before publishing event"))
    }
    /// Waits for room in the command queue, and returns it to publish with.
    /// A producer that must check something at the moment it publishes does
    /// its waiting here, before the check.
    pub(crate) async fn publish_slot(&self) -> Result<PublishSlot<'_>> {
        self.tx
            .reserve()
            .await
            .map(PublishSlot)
            .map_err(|_| anyhow!("hub stopped before publishing event"))
    }
    /// Submits a command whose reply the caller then waits for. While the
    /// queue is full it waits here as well: that says the hub is busy, and
    /// services that end the hub when they fail ask through this.
    async fn ask(&self, command: Command) -> Result<()> {
        self.tx
            .send(command)
            .await
            .map_err(|_| anyhow!("hub stopped; command was not submitted"))
    }
    fn submit(&self, command: Command) -> Result<()> {
        self.tx.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => {
                anyhow!("hub command queue full; command was not submitted")
            }
            mpsc::error::TrySendError::Closed(_) => {
                anyhow!("hub stopped; command was not submitted")
            }
        })
    }
}

/// Room for one event in the hub's command queue ([`Handle::publish_slot`]).
pub(crate) struct PublishSlot<'a>(mpsc::Permit<'a, Command>);

impl PublishSlot<'_> {
    pub(crate) fn publish(self, event: Event) {
        self.0.send(Command::Publish(event));
    }
}

#[cfg(test)]
mod machine_stop_tests;

#[cfg(test)]
mod provider_eviction_tests;

#[cfg(test)]
mod provider_context_tests;

#[cfg(test)]
mod full_access_tests;

#[cfg(test)]
mod shutdown_queue_tests;

#[cfg(test)]
mod launch_proof_tests;

#[cfg(test)]
mod quiescence_activity_tests;

#[cfg(test)]
mod conversation_overflow_tests;

#[cfg(test)]
mod prewarm_disconnect_tests;

#[cfg(test)]
#[path = "runtime/bus_audit_tests.rs"]
mod bus_audit_tests;
