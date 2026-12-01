//! Launch: everything from "start a session" until it is ready.
//!
//! Owns the **Spawn plan** (`spawn_plan`), the spawn coordinator
//! (`agent_spawn`: admission, routing, worktree, journal), the launch
//! **lifecycle** until ready (`agent_lifecycle`), the session MCP facade,
//! **launch instructions** and skills, **Provider CLIs** (`harness_binaries`),
//! dispatch templates and the **model catalog** (`models`).
//!
//! Bus namespaces: `launch.*` (target: `spawn`, `fork`, `handoff*`,
//! `models`), `providers.*`. Today's `agents.spawn`/`agents.fork` and
//! `claude.listModels` are exceptions in `services::namespaces`.
pub mod agent_lifecycle;
pub mod agent_spawn;
pub mod dispatch_templates;
pub mod harness_binaries;
pub mod launch_instructions;
pub mod models;
pub mod session_facade;
pub mod spawn_plan;

use crate::{
    Handle, Options,
    services::{configured_dir, namespaces::Context, topology::remote_dispatch::readiness},
};
use std::sync::Arc;

/// Registers Launch on a configured hub: the spawn coordinator
/// (`agents.spawn`, `agents.fork`) once its inputs exist, the model catalog,
/// and the Provider CLI paths the engine shares.
///
/// The coordinator also backs remote dispatch: without a host-supplied
/// execution, a hub with an engine spawns paired workers' launches through
/// it. That execution is built here, not in Topology, because the work queue
/// (Scheduling) reads it before Topology installs.
pub(crate) fn install(options: Options, handle: &Handle) -> Options {
    let mut options = options.enter(Context::Launch);
    let (Some(directory), Some(config)) = (configured_dir(&options), options.shared_config.clone())
    else {
        return options.leave();
    };
    if let (Some(home), Some(lifecycle), Some(worktrees), Some(routing), Some(workflow)) = (
        options.home_dir.clone(),
        options.launch_lifecycle.clone(),
        options.worktrees.clone(),
        options.routing.clone(),
        options.workflow_runtime.clone(),
    ) {
        let coordinator = agent_spawn::SpawnCoordinator::new(
            directory,
            home,
            config.clone(),
            lifecycle,
            workflow,
            worktrees,
            routing,
        );
        coordinator.set_replacements(
            options
                .replacements
                .clone()
                .expect("fleet::prepare opens replacement state on a configured hub"),
        );
        if let Some(preparation) = options.launch_preparation.clone() {
            coordinator.set_launch_integrations(handle.clone(), preparation);
        }
        options.spawn_coordinator = Some(coordinator.clone());
        if options.remote_dispatch_execution.is_none()
            && let Some(engine) = options.engine.clone()
        {
            let remote_coordinator = coordinator.clone();
            let spawn: readiness::Spawn = Arc::new(move |caller, admission, params| {
                let coordinator = remote_coordinator.clone();
                Box::pin(async move { coordinator.spawn_remote(caller, admission, params).await })
            });
            options.remote_dispatch_execution =
                Some(readiness::Native::new(config.clone(), engine, spawn));
        }
        let forks = coordinator.clone();
        options = options.handler("agents.spawn", move |caller, params| {
            let coordinator = coordinator.clone();
            async move { coordinator.spawn_for(caller, params).await }
        });
        // A fork is a launch: same coordinator, admission and journal as
        // agents.spawn, with the source's launch record as its template.
        options = options.handler("agents.fork", move |caller, params| {
            let coordinator = forks.clone();
            async move { coordinator.fork_for(caller, params).await }
        });
    }
    options = models::install(options, config.clone());
    if let Some(engine) = &options.engine {
        harness_binaries::share_with_engine(engine, config);
    }
    options.leave()
}
