//! Launch: everything from "start a session" until it is ready.
//!
//! Owns the **Spawn plan** (`spawn_plan`), the spawn coordinator
//! (`agent_spawn`: admission, worktree, journal), the launch
//! **lifecycle** until ready (`agent_lifecycle`), the session MCP facade,
//! **launch instructions** and skills, **Provider CLIs** (`harness_binaries`),
//! dispatch templates, the result and escalation contracts a launch carries
//! (`result_contracts`), the **model catalog** (`models`) and the configured
//! ACP agents a launch may name (`acp_agents`).
//!
//! Launch does not depend on Fleet: what a spawn asks of the dispatch
//! records and the manager replacement journal are ports it owns
//! (`fleet_hooks`), which Fleet implements.
//!
//! Bus namespace: `launch.*` (`spawn`, `fork`, `continueOutside`, `models`, `providers`, and
//! the `handoff*Brief` methods, which the session live controls still
//! register: exceptions in `services::namespaces`).
pub mod acp_agents;
pub mod agent_lifecycle;
pub mod agent_spawn;
pub mod agent_task;
pub mod codex_access;
mod continue_outside;
pub mod dispatch_templates;
pub mod fleet_hooks;
pub mod harness_binaries;
pub mod launch_instructions;
pub mod models;
pub mod receipt;
pub mod result_contracts;
pub mod review;
pub mod session_facade;
pub mod spawn_plan;
pub mod user_skills;

use crate::{
    Handle, Options, Registrar,
    services::{
        Services,
        namespaces::Context,
        shell::config::Config,
        topology::remote_dispatch::{Execution, readiness},
    },
};
use std::{net::SocketAddr, sync::Arc};
use workspacer_kernel::methods;

/// The launch lifecycle journal of a hub that owns an engine and serves its
/// session MCP facade, with the launch preparation that facade drives
/// (`Services::build`). Sessions, Fleet, Usage and Topology all read it.
#[allow(clippy::type_complexity)]
pub(crate) fn open_lifecycle(
    host: &Options,
    handle: &Handle,
    mcp_address: Option<SocketAddr>,
    memory: Option<Arc<crate::services::workspace::memory::Memory>>,
) -> anyhow::Result<(
    Option<Arc<agent_lifecycle::Lifecycle>>,
    Option<Arc<crate::plugins::launch::Preparation>>,
)> {
    let (Some(engine), Some(data), Some(config), Some(home), Some(tokens)) = (
        host.engine.clone(),
        host.data_dir.as_ref(),
        host.config_dir.as_ref(),
        host.home_dir.as_ref(),
        host.scoped_tokens.as_ref(),
    ) else {
        return Ok((None, None));
    };
    let facade = session_facade::SessionFacade {
        readiness: if mcp_address.is_some() {
            session_facade::Readiness::OwnedRust(handle.clone())
        } else {
            session_facade::Readiness::Disabled
        },
        endpoint: mcp_address
            .map(|address| format!("http://{}/mcp", crate::net_address::dial_addr(address)).parse())
            .transpose()?,
        expected_hub: "in-process".into(),
        tokens: tokens.clone(),
        directory: facade_configs(config),
        home: home.clone(),
        instructions: String::new(),
        memory,
    };
    let preparation = crate::plugins::launch::Preparation::new(Arc::new(facade), handle.clone());
    let lifecycle = agent_lifecycle::Lifecycle::open(
        data.join("agent-launches.json"),
        Arc::new(engine),
        preparation.clone(),
    )?;
    Ok((Some(lifecycle), Some(preparation)))
}

/// Where each session's MCP server list is written for its CLI.
fn facade_configs(config: &std::path::Path) -> std::path::PathBuf {
    config.join("session-mcp")
}

/// Drop the MCP server list session `id` was started with. Whether there was
/// one.
fn forget_facade_config(directory: &std::path::Path, id: &str) -> anyhow::Result<bool> {
    match std::fs::remove_file(directory.join(format!("{id}.json"))) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Remote dispatch's execution on a hub with an engine and no host-supplied
/// one: paired workers' launches spawn through the coordinator. Built with
/// the shared services because the work queue (Scheduling) and the receiver
/// (Topology) both read it.
pub(crate) fn remote_execution(
    coordinator: &Arc<agent_spawn::SpawnCoordinator>,
    config: Arc<Config>,
    engine: claudemon::daemon::embedded::EmbeddedClient,
) -> Arc<dyn Execution> {
    let coordinator = coordinator.clone();
    let spawn: readiness::Spawn = Arc::new(move |caller, admission, params| {
        let coordinator = coordinator.clone();
        Box::pin(async move { coordinator.spawn_remote(caller, admission, params).await })
    });
    readiness::Native::new(config, engine, spawn)
}

/// Registers Launch: the handoff briefs on a hub with an engine and, on a
/// configured hub, the spawn coordinator's `launch.spawn` and `launch.fork`
/// (when its inputs exist), the model catalog, and the Provider CLI paths
/// the engine shares.
pub(crate) fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Launch);
    // The handoff briefs read the live session, so the session live controls
    // compose them; they register here, in Launch.
    crate::services::sessions::live_controls::install_handoff_briefs(registrar, services);
    let (Some(directory), Some(config)) = (services.configured_dir(), services.config.clone())
    else {
        registrar.leave();
        return;
    };
    services.forgetters.add_blocking(
        "its MCP servers",
        &Arc::new(facade_configs(&directory)),
        |directory, id| forget_facade_config(directory, id),
    );
    if let Some(lifecycle) = services.lifecycle.clone() {
        let parents = lifecycle.clone();
        services.wanted.add_parents(move || parents.parents());
        // A handoff brief goes back through all of them.
        let before = lifecycle.clone();
        services.wanted.add_parents(move || before.predecessors());
        services
            .wanted
            .add("the running agents", move || Ok(lifecycle.running()));
    }
    if let Some(coordinator) = services.spawn_coordinator.clone() {
        let forks = coordinator.clone();
        let prewarms = coordinator.clone();
        // A resume started ahead of its message; see `prewarm_for`.
        registrar.handler(methods::LAUNCH_PREWARM, move |caller, params| {
            let coordinator = prewarms.clone();
            async move { coordinator.prewarm_for(caller, params).await }
        });
        registrar.handler(methods::LAUNCH_SPAWN, move |caller, params| {
            let coordinator = coordinator.clone();
            async move { coordinator.spawn_for(caller, params).await }
        });
        // A fork is a launch: same coordinator, admission and journal as
        // launch.spawn, with the source's launch record as its template.
        registrar.handler(methods::LAUNCH_FORK, move |caller, params| {
            let coordinator = forks.clone();
            async move { coordinator.fork_for(caller, params).await }
        });
        if let Some(outside) = services.outside.clone() {
            let coordinator = services.spawn_coordinator.clone().expect("checked above");
            registrar.typed(
                methods::LAUNCH_CONTINUE_OUTSIDE,
                move |caller, params: continue_outside::Params| {
                    let (coordinator, outside) = (coordinator.clone(), outside.clone());
                    async move {
                        coordinator
                            .continue_outside_for(caller, params, &outside)
                            .await
                    }
                },
            );
        }
    }
    models::install(registrar, services, config.clone());
    if let (Some(_), Some(utilities)) = (
        services.host.home_dir.as_ref(),
        services.provider_utilities.clone(),
    ) {
        crate::services::shell::provider_utilities::install_readiness(registrar, utilities);
    }
    if let Some(engine) = &services.host.engine {
        acp_agents::share_with_engine(engine, config.clone());
        harness_binaries::share_with_engine(engine, config);
        if let Some(coordinator) = services.spawn_coordinator.clone() {
            let roots: claudemon::daemon::ProfileRootResolver =
                Arc::new(move |id: &str| coordinator.claude_root(id));
            if let Err(error) = engine.set_profile_roots(Some(roots)) {
                tracing::warn!(%error, "model lists will not follow launch profiles");
            }
        }
    }
    registrar.leave();
}
