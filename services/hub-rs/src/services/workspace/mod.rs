//! Workspace: the code sessions work on.
//!
//! Owns **Projects** and **Project groups**, files and file watches, git,
//! **worktrees** (allocation and artifact cleanup), **pull requests** and their
//! session links, search, and the prompt/skill **library**. Project links
//! still live in `scheduling::work_queue` (see that context's doc).
//!
//! Bus namespaces: `projects.*`, `projectGroups.*`, `projectLinks.*`, `fs.*`,
//! `git.*`, `worktrees.*`, `pr.*`, `library.*`, `search.*`. Today
//! `projects.*` (links) is registered by Scheduling, `pr.link`/`pr.session`/
//! `pr.unlink` by Sessions, and `app.getCwd` here (see `namespaces`).
pub mod files;
pub mod filewatch;
pub mod git;
pub mod library;
pub(crate) mod library_watch;
pub mod project_groups;
pub mod pull_requests;
pub mod search;
pub mod worktrees;

use crate::{
    Handle, Options,
    services::{configured_dir, namespaces::Context},
};
use std::sync::Arc;

/// Registers Workspace: the library, worktrees and pull requests of a
/// configured hub, project groups (every hub with a config directory,
/// including an Electron `--hub-only` control plane: desktop never writes
/// project-groups.json), files, git and search, and file watches.
pub(crate) fn install(
    options: Options,
    handle: &Handle,
) -> (
    Options,
    Option<Arc<filewatch::Watches>>,
    Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
) {
    let mut options = options.enter(Context::Workspace);
    if let (Some(directory), Some(config)) =
        (configured_dir(&options), options.shared_config.clone())
    {
        options = library::install(options, directory.clone(), handle.clone());
        options = worktrees::install(options, config.clone());
        let service = Arc::new(pull_requests::Service::new(
            config,
            Arc::new(pull_requests::links::Links::open(
                directory.join("pr-links.json"),
            )),
        ));
        options.pull_requests = Some(service.clone());
        options = pull_requests::install(options, service);
    }
    if let Some(directory) = options.config_dir.clone() {
        options = project_groups::install(options, directory, handle.clone());
    }
    if let Some(home) = options
        .home_dir
        .clone()
        .filter(|_| !options.control_plane_only)
    {
        options = files::install(options, home);
        options = git::install(options);
        options = search::install(options);
    }
    let (options, watches, task) = filewatch::install(options, handle.clone());
    (options.leave(), watches, task)
}
