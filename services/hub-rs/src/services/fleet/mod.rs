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
//! `briefs.*`.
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
