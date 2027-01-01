//! Workspace: the code sessions work on.
//!
//! Owns **Projects** and **Project groups**, files and file watches, git,
//! **worktrees** (allocation and artifact cleanup), **pull requests** and their
//! session links, search, the prompt/skill **library**, the **shared memory**
//! agents share and **Project links**
//! (`projectLinks.*`, registered here over the store the work queue keeps,
//! see `scheduling::work_queue::install_project_links`).
//!
//! Bus namespaces: `projects.*`, `projectGroups.*`, `projectLinks.*`, `fs.*`,
//! `git.*`, `worktrees.*`, `pr.*`, `tickets.*`, `library.*`, `memory.*`,
//! `search.*`. A session's link
//! to a pull request is Sessions' (`sessions.linkPullRequest`).
pub mod file_search;
pub mod files;
pub mod filewatch;
pub mod git;
pub mod library;
pub(crate) mod library_watch;
pub mod memory;
pub mod project_groups;
pub mod pull_requests;
pub mod search;
pub(crate) mod servers;
pub(crate) mod tickets;
pub mod worktrees;

use crate::{
    Registrar,
    services::{Services, namespaces::Context, shell::config::Config},
};
use std::{path::Path, sync::Arc};

type Task = tokio::task::JoinHandle<anyhow::Result<()>>;

/// Pull request providers over the shared config, with the session links
/// kept beside it (`Services::build`; Sessions enriches rows with them).
pub(crate) fn open_pull_requests(
    directory: &Path,
    config: Arc<Config>,
    home: Option<std::path::PathBuf>,
    writer: Option<Arc<dyn pull_requests::create::DraftWriter>>,
) -> Arc<pull_requests::Service> {
    Arc::new(pull_requests::Service::new(
        config,
        home,
        Arc::new(pull_requests::links::Links::open(
            directory.join("pr-links.json"),
        )),
        writer,
    ))
}

/// The tracker over the shared config, with its records and the proposed
/// changes beside it (`Services::build`; Sessions tells an agent what the
/// user decided about its proposal).
pub(crate) fn open_tickets(
    directory: &Path,
    config: Arc<Config>,
    home: Option<std::path::PathBuf>,
    credentials: Arc<pull_requests::credentials::Credentials>,
    rows: crate::services::sessions::snapshots::RowLookup,
    hub: crate::Handle,
) -> (Arc<tickets::Service>, Arc<tickets::proposals::Proposals>) {
    let service = Arc::new(tickets::Service::new(config, home, directory, credentials));
    let proposals = tickets::proposals::Proposals::open(
        service.clone(),
        rows,
        Box::new(move |event| {
            let _ = hub.publish(event);
        }),
        Some(directory.join("ticket-proposals.json")),
    );
    (service, proposals)
}

/// The notes agents share about a project, in the hub's data directory
/// (`Services::build`; Launch opens sessions with them).
pub(crate) fn open_memory(
    directory: &Path,
    tokens: std::path::PathBuf,
    config: Arc<Config>,
) -> Arc<memory::Memory> {
    memory::Memory::open(directory.join("project-memory.json"), tokens, move || {
        config.get()["agents"]["sharedMemory"] == true
    })
}

/// Registers Workspace: the library and pull requests of a configured hub,
/// project groups (every hub with a config directory, including a
/// `--hub-only` control plane, which owns them: no worker serves them),
/// files, git and search, and file watches. Returns the file watches and the
/// library watcher the runtime runs.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> (
    Option<Arc<filewatch::Watches>>,
    Option<Task>,
    Option<Arc<library_watch::Watcher>>,
) {
    registrar.enter(Context::Workspace);
    let host = &services.host;
    let handle = &services.handle;
    let mut library_watcher = None;
    if let (Some(directory), Some(_)) = (services.configured_dir(), services.config.as_ref()) {
        library_watcher = Some(library::install(
            registrar,
            directory.clone(),
            handle.clone(),
            services.session_snapshots.clone(),
            host.engine.is_some(),
        ));
        if let Some(service) = services.pull_requests.clone() {
            services
                .forgetters
                .add_blocking("its pull request", &service.links, |links, id| {
                    links.forget(id)
                });
            pull_requests::install(registrar, service);
        }
        if let (Some(service), Some(proposals)) =
            (services.tickets.clone(), services.ticket_proposals.clone())
        {
            services.forgetters.add_blocking(
                "its ticket proposals",
                &proposals,
                |proposals, id| proposals.forget(id),
            );
            let waiting = proposals.clone();
            services
                .wanted
                .add("the ticket proposals", move || Ok(waiting.proposers()));
            tickets::install(registrar, service);
            tickets::proposals::install(registrar, proposals);
        }
    }
    if let Some(memory) = services.memory.clone() {
        memory::install(registrar, memory);
    }
    if let Some(directory) = host.config_dir.clone() {
        project_groups::install(registrar, directory, handle.clone());
    }
    // Project links are kept by the work queue's store (see
    // `scheduling::work_queue::install_project_links`).
    if let Some(queue) = services.work_queue.clone() {
        crate::services::scheduling::work_queue::install_project_links(registrar, queue);
    }
    if let Some(home) = host.home_dir.clone().filter(|_| !host.control_plane_only) {
        files::install(registrar, home);
        git::install(registrar);
        if let Some(worktrees) = services.worktrees.clone() {
            worktrees::install(worktrees, registrar);
        }
        search::install(registrar);
        file_search::install(registrar);
    }
    let (watches, task) = filewatch::install(registrar, host.home_dir.as_deref(), handle.clone());
    registrar.leave();
    (watches, task, library_watcher)
}
