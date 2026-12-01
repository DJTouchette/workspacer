//! Scheduling: when and where queued work runs.
//!
//! Owns **Jobs** and their **Runs**, the **Work queue** with its placement and
//! host-resource admission gate (`host_resources`).
//!
//! Decision: project links (`work_queue::project_links`) stay inside the work
//! queue for now: the queue opens them beside its state and answers
//! `projects.links`/`setLink`/`removeLink`/`linkMatrix` from its own `call`.
//! Section 3 of the domain model moves them to Workspace (`projectLinks.*`)
//! when the work queue is split.
//!
//! Bus namespaces: `jobs.*`, `queue.*` (target `workQueue.*`); today also
//! `projects.*` links and `host.resources` (see `namespaces`).
pub mod host_resources;
pub mod jobs;
pub mod work_queue;

use crate::{Handle, Options, services::namespaces::Context};

type Task = tokio::task::JoinHandle<anyhow::Result<()>>;

/// Registers Scheduling: the work queue first (queued jobs submit through
/// it), then jobs.
pub(crate) fn install(
    options: Options,
    handle: &Handle,
) -> anyhow::Result<(Options, Option<Task>, Option<Task>)> {
    let options = options.enter(Context::Scheduling);
    let (options, queue_task) = work_queue::install(options, handle.clone())?;
    let (options, jobs_task) = jobs::install(options, handle.clone());
    Ok((options.leave(), queue_task, jobs_task))
}
