//! Topology: the machines a hub knows and how they reach each other.
//!
//! Owns **Hosts** and **Peers**: cloud **nodes**, pairing and **remote
//! access** (`remote_admin`), **remote dispatch** to paired workers, web
//! **push**, **machine power** and **quiescence** (when a machine may sleep),
//! and the host chores of an engine-owning backend. Federation and the
//! provider relay (`crate::federation`, `crate::provider_relay`) belong here
//! too and are wired by this context's install.
//!
//! Bus namespaces: `hosts.*`, `host.*`, `nodes.*`, `federation.*`,
//! `remote.*`, `push.*`, `machine.*`, `brain.*`, `providerRelay.*`. Today
//! also `agents.dispatch*` and `fleet.dispatch*`/`fleet.quiescence` (see
//! `namespaces`).
pub(crate) mod host_chores;
pub mod machine_power;
pub mod nodes;
pub(crate) mod push;
pub mod quiescence;
pub mod remote_admin;
pub mod remote_dispatch;

use crate::{
    Handle, Options,
    services::{Endpoints, configured_dir, namespaces::Context},
};
use anyhow::anyhow;
use std::sync::Arc;

/// What Topology started: the runtime selects on these and stops them.
pub(crate) struct Running {
    pub nodes_owner: Option<nodes::Owner>,
    pub push_observer: Option<push::Observer>,
    pub remote_observer: Option<remote_dispatch::runtime::Observer>,
    pub federation: crate::federation::Manager,
    pub quiescence: Arc<quiescence::Watcher>,
    pub quiescence_task: tokio::task::JoinHandle<anyhow::Result<()>>,
    pub relay_owner: Option<crate::provider_relay::Owner>,
}

/// Registers Topology: remote administration, `brain.info` (configured hub),
/// the remote-dispatch receiver, nodes, push, federation (peers, resume,
/// paired workers, remote origin), quiescence and machine power, and the
/// provider relay. Federation starts here, after nodes and push.
pub(crate) async fn install(
    options: Options,
    handle: &Handle,
    endpoints: Endpoints,
) -> anyhow::Result<(Options, Running)> {
    let mut options = options.enter(Context::Topology);
    options = remote_admin::install(
        options,
        endpoints.address.map(|address| address.port()),
        endpoints.trusted_hosts,
    );
    if configured_dir(&options).is_some() {
        options = install_info(options);
    }
    if let Some(execution) = options.remote_dispatch_execution.clone() {
        let directory = options
            .config_dir
            .clone()
            .ok_or_else(|| anyhow!("remote execution requires a config directory"))?;
        let receiver = remote_dispatch::Receiver::open(directory, handle.clone(), execution)?;
        options = receiver.handlers(options);
        options.remote_receiver = Some(receiver);
    }
    let (configured, nodes_owner) = nodes::install(options, handle.clone()).await?;
    let (mut options, push_observer) = push::install(configured, handle.clone());
    let mut federation_peers = match &options.peers_file {
        Some(path) => crate::federation::load_peers(path)?,
        None => Vec::new(),
    };
    if options.paired_target.is_none()
        && let Some(directory) = &options.config_dir
    {
        options.paired_target = remote_dispatch::paired::target(directory)?;
    }
    if let Some(target) = &options.paired_target {
        options.federation_peers.push(target.peer.clone());
    }
    federation_peers.extend(std::mem::take(&mut options.federation_peers));
    let federation = crate::federation::Manager::start(handle.clone(), federation_peers)?;
    if let Some(queue) = &options.work_queue {
        queue.attach_federation(federation.routes());
    }
    let (configured, remote_observer) =
        remote_dispatch::runtime::install(options, handle.clone(), federation.routes())?;
    options = crate::federation::install_resume(configured, federation.routes());
    let routes = federation.routes();
    options = options.handler("federation.peers", move |_, _| {
        let peers = routes.peers();
        async move { Ok(serde_json::to_value(peers)?) }
    });
    let (configured, quiescence, quiescence_task) =
        quiescence::install(options, handle.clone(), federation.routes());
    let (options, relay_owner) = crate::provider_relay::install(configured, handle.clone())?;
    Ok((
        options.leave(),
        Running {
            nodes_owner,
            push_observer,
            remote_observer,
            federation,
            quiescence,
            quiescence_task,
            relay_owner,
        },
    ))
}

/// `brain.info`: this hub's scope (with or without an engine) and node id.
fn install_info(options: Options) -> Options {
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
    options.handler("brain.info", move |_, _| {
        let node = node.clone();
        async move {
            let mut info = serde_json::json!({"scope":scope,"provider":"brain"});
            if !node.is_empty() {
                info["node"] = node.into();
            }
            Ok(info)
        }
    })
}
