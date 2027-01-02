//! Topology: the machines a hub knows and how they reach each other.
//!
//! Owns **Hosts** and **Peers**: cloud **nodes**, pairing and **remote
//! access** (`remote_admin`), **remote dispatch** to paired workers, web
//! **push**, **machine power** and **quiescence** (when a machine may sleep),
//! the host chores of an engine-owning backend, and moving a session's work
//! to or from a linked hub (`session_move`). Federation and the
//! provider relay (`crate::federation`, `crate::provider_relay`) belong here
//! too and are wired by this context's install.
//!
//! Bus namespaces: `hosts.*` (`hosts.resources` over the sample the work
//! queue's admission gate keeps), `nodes.*`, `federation.*`, `remote.*`,
//! `push.*`, `moves.*`, `machine.*`, `brain.*`, `providerRelay.*`. Also the hub-to-hub
//! `agents.dispatch*` and `fleet.dispatch*`, and `fleet.quiescence`, which
//! jobs and the CLI address by name (see `namespaces`). `sessions.move*` are
//! Sessions' and are installed here, where the links are.
pub(crate) mod host_chores;
pub mod idle_host;
pub(crate) mod keep_awake;
pub mod machine_power;
pub mod nodes;
pub(crate) mod push;
pub mod quiescence;
pub mod remote_admin;
pub mod remote_dispatch;
pub mod session_move;

use crate::{
    Options, Registrar,
    services::{Services, namespaces::Context},
};
use std::sync::Arc;
use workspacer_kernel::methods;

/// What Topology started: the runtime selects on these and stops them.
pub(crate) struct Running {
    pub nodes_owner: Option<nodes::Owner>,
    pub push_observer: Option<push::Observer>,
    pub remote_observer: Option<remote_dispatch::runtime::Observer>,
    pub federation: crate::federation::Manager,
    pub quiescence: Arc<quiescence::Watcher>,
    pub quiescence_task: tokio::task::JoinHandle<anyhow::Result<()>>,
    /// Sleep-on-idle, when the launcher enabled it.
    pub idle_host: Option<(
        Arc<idle_host::IdleHost>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    )>,
    /// Holds off this computer's sleep while agents work.
    pub keep_awake: Option<keep_awake::KeepAwake>,
    pub relay_owner: Option<crate::provider_relay::Owner>,
    pub remote: Remote,
    /// The provider relay's caller, which the MCP facade forwards through.
    pub upstream_caller: Option<Arc<crate::provider_relay::UpstreamCaller>>,
    /// Moves of sessions to and from linked hubs.
    pub session_moves: Option<session_move::Owner>,
}

/// Remote dispatch as the runtime routes it: the paired workers this hub
/// dispatches to, its origin receipts, and the receiver for a paired origin.
#[derive(Default)]
pub(crate) struct Remote {
    pub paired: Option<Arc<remote_dispatch::paired::Paired>>,
    pub origin: Option<Arc<remote_dispatch::Origin>>,
    pub receiver: Option<Arc<remote_dispatch::Receiver>>,
}

/// Registers Topology: remote administration, `brain.info` (configured hub),
/// the remote-dispatch receiver, nodes, push, federation (peers, resume,
/// paired workers, remote origin), quiescence and machine power, and the
/// provider relay. Federation starts here, after nodes and push.
pub(crate) async fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> anyhow::Result<Running> {
    registrar.enter(Context::Topology);
    let host = &services.host;
    let handle = &services.handle;
    remote_admin::install(
        registrar,
        host,
        services.endpoints.address.map(|address| address.port()),
        services.endpoints.trusted_hosts.clone(),
        handle.clone(),
    );
    if services.configured_dir().is_some() {
        install_info(registrar, host);
    }
    if let Some(queue) = services.work_queue.clone() {
        crate::services::scheduling::work_queue::install_host_resources(registrar, queue);
    }
    let receiver = services.remote_receiver.clone();
    if let Some(receiver) = &receiver {
        receiver.handlers(registrar, services.spawn_coordinator.is_some());
        let awaited = receiver.clone();
        services.wanted.add(
            "the work for linked machines",
            move || Ok(awaited.awaited()),
        );
    }
    let nodes_owner = nodes::install(registrar, host, handle.clone()).await?;
    let push_observer = push::install(registrar, host, handle.clone());
    let mut federation_peers = match &host.peers_file {
        Some(path) => crate::federation::load_peers(path)?,
        None => Vec::new(),
    };
    let paired_target = match &host.config_dir {
        Some(directory) => remote_dispatch::paired::target(directory)?,
        None => None,
    };
    // Peers configured outside the peers file: kept across every reload.
    let mut extra_peers = host.federation_peers.clone();
    if let Some(target) = &paired_target {
        extra_peers.push(target.peer.clone());
    }
    federation_peers.extend(extra_peers.iter().cloned());
    let federation = crate::federation::Manager::start(handle.clone(), federation_peers)?;
    crate::federation::config::install(
        registrar,
        host.peers_file.clone(),
        extra_peers,
        federation.reloader(),
    );
    let _ = services.linked_machines.set(federation.routes());
    if let Some(queue) = &services.work_queue {
        queue.attach_federation(federation.routes());
    }
    if let Some(lookout) = &services.lookout {
        lookout.attach_federation(federation.routes());
    }
    if let Some(reports) = &services.lookout_reports {
        let routes = federation.routes();
        reports.attach_afar(Arc::new(move |hub, session| {
            let routes = routes.clone();
            Box::pin(async move {
                let ask = serde_json::json!({"sessionId": session});
                routes.forward(&hub, methods::SESSIONS_SNAPSHOT, ask).await
            })
        }));
    }
    let started =
        remote_dispatch::runtime::install(registrar, services, paired_target, federation.routes())?;
    crate::federation::install_resume(registrar, federation.routes());
    let routes = federation.routes();
    registrar.handler(methods::FEDERATION_PEERS, move |_, _| {
        let peers = routes.peers();
        async move { Ok(serde_json::to_value(peers)?) }
    });
    let (quiescence, quiescence_task) = quiescence::install(
        registrar,
        quiescence::sources(services, federation.routes()),
        host.machine_power_provider.clone(),
        handle.clone(),
    );
    let idle_host = host.server_mode.clone().map(|mut config| {
        if config.state_file.is_none() {
            config.state_file = host
                .data_dir
                .clone()
                .or_else(|| host.config_dir.clone())
                .map(|dir| dir.join("idle-host.json"));
        }
        let effects = Arc::new(idle_host::HostEffects {
            engine: host.engine.clone(),
            dedicated_host: config.dedicated_host,
        });
        let owner = idle_host::IdleHost::new(
            config,
            idle_host::live_settings(services.config.clone()),
            quiescence::sources(services, federation.routes()),
            effects,
        );
        let running = owner.clone();
        let hub = handle.clone();
        let task = tokio::spawn(async move { running.run(hub).await });
        (owner, task)
    });
    let relay_owner = crate::provider_relay::install(
        registrar,
        host.provider_relay.clone(),
        handle.clone(),
        services.upstream_layout.clone(),
    )?;
    let upstream_caller = relay_owner
        .as_ref()
        .and_then(|owner| owner.relay.caller.clone());
    registrar.leave();
    let session_moves = session_move::install(registrar, services, federation.routes())?;
    Ok(Running {
        nodes_owner,
        push_observer,
        remote_observer: started.observer,
        federation,
        quiescence,
        quiescence_task,
        idle_host,
        keep_awake: keep_awake::KeepAwake::start(services),
        relay_owner,
        remote: Remote {
            paired: started.paired,
            origin: started.origin,
            receiver,
        },
        upstream_caller,
        session_moves,
    })
}

/// `brain.info`: this hub's scope (with or without an engine) and node id, and
/// `engineApi`, the loopback port its engine's own API answers on, so a
/// command on this machine asks that engine and not another hub's.
fn install_info(registrar: &mut Registrar, options: &Options) {
    let scope = if options.engine.is_some() {
        "full"
    } else {
        "catalog"
    };
    let node = options
        .provider_relay
        .as_ref()
        .map(|relay| relay.node_id.clone())
        .unwrap_or_else(|| {
            std::env::var("WKS_NODE_ID")
                .unwrap_or_default()
                .trim()
                .to_owned()
        });
    let engine = options.engine.clone();
    registrar.handler(methods::BRAIN_INFO, move |_, _| {
        let node = node.clone();
        let engine = engine
            .as_ref()
            .map(|engine| engine.status().borrow().clone());
        async move {
            let mut info = serde_json::json!({"scope":scope,"provider":"brain"});
            if !node.is_empty() {
                info["node"] = node.into();
            }
            if let Some(claudemon::daemon::embedded::Status::Ready(ready)) = engine {
                info["engineApi"] = ready.api_addr.port().into();
            }
            Ok(info)
        }
    });
}
