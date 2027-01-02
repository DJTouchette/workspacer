//! Fleet: a manager session and the workers it runs.
//!
//! Owns the **Fleet Manager** and its **Workers**: **Wakes** (completion and
//! idle deliveries to the manager), **progress** notes, context
//! **thresholds** (`fleet.notifyWhen`), **worker results**, fleet messages,
//! **Dispatch records** (`task_store`), **Manager replacement** (handoff),
//! manager requests, **briefs**, and **Workflows** (definitions, runtime,
//! artifacts).
//!
//! Decision: `thresholds` is Fleet, not Usage: it arms one-shot
//! notifications a manager asks for about its workers' context use.
//!
//! Also owns the **Lookout** (`lookout`): the hub's fleet event log, turn
//! summaries, Lookout notes and the one Lookout session.
//!
//! Bus namespaces: `fleet.*` (including `fleet.notifyWhen` and
//! `fleet.reportProgress`), `workflows.*`, `briefs.*` and `lookout.*`.
pub mod briefs;
pub(crate) mod child_finishes;
pub(crate) mod delivery;
pub mod desktop_workflows;
pub mod fleet_messages;
pub(crate) mod hooks;
pub mod lookout;
pub mod manager_replacements;
pub mod manager_requests;
pub mod progress;
pub mod task_store;
pub mod thresholds;
pub mod wakes;
pub mod worker_results;
pub mod workflow_artifacts;
pub mod workflow_runtime;
pub mod workflows;

use crate::{
    Registrar,
    services::{Services, namespaces::Context, shell::config::Config},
};
use std::{path::Path, sync::Arc};
use workspacer_kernel::methods;

/// Opens the manager replacement state of a configured hub, with the message
/// tracker that delivers through it (`Services::build`). Owner lookups, the
/// spawn coordinator, wakes and the session service all read it.
pub(crate) fn open_lineage(directory: &Path) -> anyhow::Result<Arc<hooks::Lineage>> {
    let state =
        manager_replacements::ReplacementState::open(directory.join("manager-replacements.json"))?;
    Ok(Arc::new(hooks::Lineage {
        tracker: manager_replacements::MessageTracker::new(state.clone()),
        state,
    }))
}

/// The workflow runtime over this hub's dispatch records, after settling any
/// replacement a previous run abandoned (`Services::build`).
pub(crate) fn open_workflow_runtime(
    directory: &Path,
    config: Arc<Config>,
    replacements: Arc<manager_replacements::ReplacementState>,
    owner: task_store::OwnerLookup,
) -> anyhow::Result<Arc<workflow_runtime::WorkflowRuntime>> {
    let definitions = Arc::new(workflows::WorkflowStore::new(directory.into(), config));
    let tasks = Arc::new(task_store::TaskStore::open(
        directory.join("dispatch-history.json"),
    )?);
    replacements.settle_abandoned(&tasks)?;
    let workflow = Arc::new(workflow_runtime::WorkflowRuntime::new(
        definitions,
        tasks,
        owner,
    ));
    workflow.set_replacements(replacements);
    Ok(workflow)
}

/// What Fleet drops when a session is deleted from History.
fn forgotten_with(services: &Services) {
    let forgetters = &services.forgetters;
    if let Some(workflow) = &services.workflow_runtime {
        forgetters.add_blocking("its tasks", &workflow.tasks, |tasks, id| tasks.forget(id));
    }
    if let Some(replacements) = &services.replacements {
        forgetters.add_blocking("its manager launch", replacements, |state, id| {
            state.forget(id)
        });
    }
    if let Some(wakes) = &services.wakes {
        // Saved by the wakes' own loop, which tries again until it can.
        forgetters.add_blocking(
            "its unread results",
            wakes,
            |wakes, id| Ok(wakes.forget(id)),
        );
    }
    if let Some(lookout) = &services.lookout {
        forgetters.add_blocking("the assistant's log of it", lookout, |lookout, id| {
            lookout.delete(id)
        });
    }
}

/// The sessions Fleet still needs.
fn wanted(services: &Services) {
    let wanted = &services.wanted;
    if let Some(workflow) = &services.workflow_runtime {
        let tasks = workflow.tasks.clone();
        wanted.add("the tasks", move || tasks.unfinished());
    }
    if let Some(replacements) = services.replacements.clone() {
        wanted.add("the managers being replaced", move || {
            Ok(replacements.taking_part())
        });
    }
    if let Some(wakes) = services.wakes.clone() {
        if let Some(directory) = services.configured_dir() {
            wanted.add_file("the unread results", directory.join("child-finishes.json"));
        }
        wanted.add("the unread results", move || Ok(wakes.owing()));
    }
    if let Some(lookout) = services.lookout.clone() {
        wanted.add("the assistant's session", move || {
            Ok(lookout.session_id().into_iter().collect())
        });
    }
}

/// Registers Fleet: briefs, the workflow runtime (`workflows.request`),
/// progress and context thresholds. Wakes,
/// workflow artifacts and the runtime itself are built with the shared
/// services; the thresholds are returned for the runtime to run.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> (
    Option<Arc<thresholds::Thresholds>>,
    Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
) {
    registrar.enter(Context::Fleet);
    let host = &services.host;
    forgotten_with(services);
    wanted(services);
    if services.configured_dir().is_some() && services.config.is_some() {
        if host.home_dir.is_some() {
            briefs::install(
                registrar,
                services.handle.clone(),
                host.engine.clone(),
                services.session_snapshots.clone(),
                services.remote_proxy_snapshots.clone(),
            );
        }
        if let Some(workflow) = services.workflow_runtime.clone() {
            registrar.handler(methods::WORKFLOWS_REQUEST, move |_, params| {
                let workflow = workflow.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        let caller = params["callerSessionId"].as_str().unwrap_or("");
                        anyhow::Ok(workflow.request(&params, caller))
                    })
                    .await?
                }
            });
        }
    }
    progress::install(registrar, services);
    lookout::install(registrar, services);
    let running = thresholds::install(registrar, services);
    registrar.leave();
    running
}
