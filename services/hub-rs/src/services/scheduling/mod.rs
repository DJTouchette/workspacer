//! Scheduling: when and where queued work runs.
//!
//! Owns **Jobs** and their **Runs**, the **Work queue** with its placement and
//! host-resource admission gate (`host_resources`), and when a machine is
//! overloaded (`overload`).
//!
//! Decision: the project-link store (`work_queue::project_links`) stays
//! inside the work queue for now: the queue opens it beside its state.
//! Workspace owns project links and registers `projectLinks.*` over it; the
//! store moves to Workspace when the work queue is split.
//!
//! Bus namespaces: `jobs.*`, `queue.*` (target `workQueue.*`). The work
//! queue's host-resource sample answers Topology's `hosts.resources`.
pub mod host_resources;
pub mod jobs;
pub(crate) mod overload;
pub mod work_queue;

use crate::{
    Handle, Options, Registrar,
    services::{Services, namespaces::Context},
};
use std::sync::{Arc, Mutex};

type Task = tokio::task::JoinHandle<anyhow::Result<()>>;

/// The jobs service of a hub with a jobs file, and the run inbox its
/// scheduler consumes once Scheduling installs (`Services::build`; Topology's
/// quiescence reads the service).
pub(crate) struct Jobs {
    pub service: Arc<jobs::Service>,
    inbox: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<jobs::Job>>>,
}

impl Jobs {
    pub(crate) fn open(
        host: &Options,
        hub: Handle,
        work_queue: Option<Arc<work_queue::WorkQueue>>,
    ) -> Option<Self> {
        let path = host.jobs_file.clone()?;
        let (service, inbox) = jobs::Service::open_with_queue(path, hub, work_queue);
        if let Some(tokens) = &host.scoped_tokens {
            service.set_devices(tokens.clone());
        }
        Some(Self {
            service,
            inbox: Mutex::new(Some(inbox)),
        })
    }
}

/// Registers Scheduling: the work queue first (queued jobs submit through
/// it), then jobs, and starts both.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> (Option<Task>, Option<Task>) {
    registrar.enter(Context::Scheduling);
    if let Some(queue) = services.work_queue.clone() {
        services.wanted.add("the work queue", move || {
            let items = queue.snapshot().into_iter();
            let open = items.filter(|item| !item.is_terminal());
            Ok(open.map(|item| item.session_id).collect())
        });
    }
    if let Some(jobs) = &services.jobs {
        let jobs = jobs.service.clone();
        services.wanted.add("the jobs", move || jobs.sessions());
    }
    let queue_task = services
        .work_queue
        .clone()
        .map(|queue| work_queue::install(registrar, queue));
    let jobs_task = services.jobs.as_ref().and_then(|jobs| {
        let inbox = jobs.inbox.lock().unwrap().take()?;
        Some(jobs::install(registrar, jobs.service.clone(), inbox))
    });
    registrar.leave();
    (queue_task, jobs_task)
}
