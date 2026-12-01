//! Fleet: a manager session and the workers it runs.
//!
//! Owns the **Fleet Manager** and its **Workers**: **Wakes** (completion and
//! idle deliveries to the manager), **progress** notes, context
//! **thresholds** (`agents.notifyWhen`), **worker results**, fleet messages,
//! **Dispatch records** (`task_store`), **Manager replacement** (handoff),
//! manager requests, **briefs**, and **Workflows** (definitions, runtime,
//! artifacts).
//!
//! Decision: `thresholds` is Fleet, not Usage: it arms one-shot
//! notifications a manager asks for about its workers' context use.
//!
//! Bus namespaces: `fleet.*`, `fleetWorkflows.*`, `workflows.*`, `brief.*`,
//! `briefs.*`. Today also `agents.notifyWhen`, `agents.reportProgress` and
//! `desktop.fleetWorkflowRequest` (see `namespaces`).
pub mod briefs;
pub mod desktop_workflows;
pub mod fleet_messages;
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

use crate::Options;
use std::sync::Arc;

/// Who owns a dispatch record: the session row from the hub projection, with
/// its launch and replacement metadata.
pub(crate) fn local_lookup(options: &Options) -> task_store::OwnerLookup {
    let rows = options.session_snapshots.clone();
    let lifecycle = options.launch_lifecycle.clone();
    let replacements = options.replacements.clone();
    Arc::new(move |id| {
        let row = rows.read().unwrap().get(id).cloned()?;
        Some(crate::services::sessions::snapshots::with_host_metadata(
            row,
            lifecycle.as_deref(),
            replacements.as_deref(),
        ))
    })
}

use crate::{Handle, services::configured_dir, services::namespaces::Context};

/// Opens the manager replacement state of a configured hub. It registers no
/// handler: Shell, Usage, Fleet and Launch all read it (owner lookups, the
/// spawn coordinator), so it exists before any of them installs.
pub(crate) fn prepare(mut options: Options) -> anyhow::Result<Options> {
    if let Some(directory) = configured_dir(&options) {
        let replacements = manager_replacements::ReplacementState::open(
            directory.join("manager-replacements.json"),
        )?;
        options.message_tracker = Some(manager_replacements::MessageTracker::new(
            replacements.clone(),
        ));
        options.replacements = Some(replacements);
    }
    Ok(options)
}

/// Registers Fleet: briefs, the workflow runtime over dispatch records
/// (`fleetWorkflows.request`), wakes, workflow artifacts (with an engine),
/// the owner's workflow adapter, progress and context thresholds.
#[allow(clippy::type_complexity)]
pub(crate) fn install(
    options: Options,
    handle: &Handle,
) -> anyhow::Result<(
    Options,
    Option<Arc<thresholds::Thresholds>>,
    Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
)> {
    let mut options = options.enter(Context::Fleet);
    if let (Some(directory), Some(config)) =
        (configured_dir(&options), options.shared_config.clone())
    {
        if options.home_dir.is_some() {
            options = briefs::install(options, handle.clone());
        }
        let owner = local_lookup(&options);
        let definitions = Arc::new(workflows::WorkflowStore::new(directory.clone(), config));
        let tasks = Arc::new(task_store::TaskStore::open(
            directory.join("dispatch-history.json"),
        )?);
        let replacements = options
            .replacements
            .clone()
            .expect("fleet::prepare opens replacement state on a configured hub");
        replacements.settle_abandoned(&tasks)?;
        let workflow = Arc::new(workflow_runtime::WorkflowRuntime::new(
            definitions,
            tasks,
            owner,
        ));
        workflow.set_replacements(replacements);
        options.workflow_runtime = Some(workflow.clone());
        options = options.handler("fleetWorkflows.request", move |_, params| {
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
    options = wakes::install(options);
    if options.engine.is_some() {
        options = workflow_artifacts::prepare(options, handle.clone());
    }
    options = desktop_workflows::install(options);
    options = progress::install(options);
    let (options, thresholds, task) = thresholds::install(options, handle.clone());
    Ok((options.leave(), thresholds, task))
}
