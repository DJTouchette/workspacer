//! Host-owned services, grouped by bounded context (see
//! `docs/architecture/domain-model.md`, sections 3 and 4).
//!
//! Each context folder names what it owns in its module doc and has one
//! `install` that registers its bus handlers; [`namespaces`] says which
//! method namespaces each context owns, and a test holds every registration
//! to it. `platform` is the shared technical kernel and registers nothing.
pub mod accounts;
pub mod fleet;
pub mod launch;
pub mod namespaces;
pub mod platform;
pub mod scheduling;
pub mod sessions;
pub mod shell;
pub mod topology;
pub mod usage;
pub mod workspace;

/// Kept at the old path for the native app (`check_all`,
/// `resolve_spawn_binary`).
pub use launch::models;
/// Kept at the old path for the native app (`PowerProvider`).
pub use topology::machine_power;

use crate::{Handle, Options};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

type Task = tokio::task::JoinHandle<anyhow::Result<()>>;

/// The config directory of a hub that serves its own configuration: set, and
/// not an Electron `--hub-only` control plane.
pub(crate) fn configured_dir(options: &Options) -> Option<PathBuf> {
    options
        .config_dir
        .clone()
        .filter(|_| !options.control_plane_only)
}

/// What the bus server listens on, for the contexts that expose it.
pub(crate) struct Endpoints {
    pub address: Option<SocketAddr>,
    pub trusted_hosts: crate::server::policy::TrustedHosts,
}

/// The observers and tasks the installed contexts started. The runtime owns
/// them from here: it selects on the tasks and shuts each down.
pub(crate) struct Running {
    pub file_watches: Option<Arc<workspace::filewatch::Watches>>,
    pub filewatch_task: Option<Task>,
    pub thresholds: Option<Arc<fleet::thresholds::Thresholds>>,
    pub threshold_task: Option<Task>,
    pub session_task: Option<Task>,
    pub work_queue_task: Option<Task>,
    pub jobs_task: Option<Task>,
    pub topology: topology::Running,
}

/// Installs every context, in data-flow order: a context reads the services
/// an earlier one put on `Options` (the config file, replacement state, the
/// spawn coordinator, the work queue). Handler registration itself is order-
/// free except for the few `fallback_handler` defaults, which each context
/// registers after anything that could own the method first.
pub(crate) async fn install(
    options: Options,
    handle: Handle,
    endpoints: Endpoints,
) -> anyhow::Result<(Options, Running)> {
    // Manager replacement state is read by the owner lookups the shell,
    // usage and fleet installs build, so it opens before any of them.
    let options = fleet::prepare(options)?;
    let options = shell::install(options, &handle);
    let options = accounts::install(options);
    let options = usage::install(options, &handle)?;
    let (options, file_watches, filewatch_task) = workspace::install(options, &handle);
    let (options, thresholds, threshold_task) = fleet::install(options, &handle)?;
    let options = launch::install(options, &handle);
    let (options, session_task) = sessions::install(options, &handle).await?;
    if let Some(service) = &options.workflow_artifacts {
        service.start();
    }
    // The queue first: queued jobs submit through it.
    let (options, work_queue_task, jobs_task) = scheduling::install(options, &handle)?;
    let (options, topology) = topology::install(options, &handle, endpoints).await?;
    Ok((
        options,
        Running {
            file_watches,
            filewatch_task,
            thresholds,
            threshold_task,
            session_task,
            work_queue_task,
            jobs_task,
            topology,
        },
    ))
}
