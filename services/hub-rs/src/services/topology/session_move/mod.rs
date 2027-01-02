//! Carries a session folder's work to the same project on another machine.
//!
//! [`pack`] reads a folder and writes one data file and a [`Manifest`];
//! [`unpack`] makes a new worktree from them and proves it identical;
//! [`fingerprint`] says whether a folder has changed since. None of these
//! talks to the bus.
//!
//! The rest carries a whole session over a link between two hubs. The hub its
//! user is at drives (`driver`); each hub plays the source or the target
//! (`parts`, `moves.*` for a linked hub), remembers what it did (`journal`)
//! and reaches its sessions through a port ([`Host`]).
//!
//! The work is carried as git objects in one pack: the commits the target
//! lacks, a tree of what is staged and a tree of the files as they are on
//! disk. The second holds raw bytes, never what a filter or a line-ending
//! setting would make of them ([`NotSent::line_endings`] is the exception).
//!
//! What must always hold is in `.rivet/context/modules/session-move.md`.
mod driver;
mod error;
mod git;
mod have;
mod host;
mod journal;
mod lfs;
mod names;
mod pack;
mod parts;
mod scan;
mod submodule;
mod unpack;

#[cfg(test)]
mod tests;

pub use error::MoveError;
pub use have::{have, known};
pub use host::{Activity, Brief, Host, Launch, Notes, Session, Started, Told};
pub(crate) use journal::Marks;
use journal::Released;
pub use pack::{Look, builds_on, look, pack};
pub use scan::{Fingerprint, fingerprint, traces};
pub use unpack::{Unpacked, cleanup, discard, unpack};

use crate::{
    Caller, Registrar,
    federation::Routes,
    services::{Services, namespaces::Context},
};
use anyhow::ensure;
use driver::Driver;
use parts::{Parts, Who};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use workspacer_kernel::methods;

pub type Result<T> = std::result::Result<T, MoveError>;

/// The only manifest layout this hub writes and reads.
pub const MANIFEST_VERSION: u32 = 1;
/// The most changed file content one move carries, and the most its data file
/// may hold.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The name of the data file, in the folder given to [`pack`] and [`unpack`].
pub const DATA_FILE: &str = "objects.pack";
/// The most names any list in [`NotSent`] holds; its count is always whole.
const NAMES_MAX: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Executable,
    /// A symbolic link; its content is the text of the link.
    Link,
    /// A submodule, of which only the commit id is carried.
    Submodule,
}

/// A file whose content on disk is not what the last commit has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFile {
    /// From the top of the worktree, with `/` between its parts.
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Some of the names there are, and how many there are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Names {
    pub count: u64,
    pub names: Vec<String>,
}

impl Names {
    fn of(all: Vec<String>) -> Self {
        Self {
            count: all.len() as u64,
            names: all.into_iter().take(NAMES_MAX).collect(),
        }
    }
}

/// Files git ignores. A folder that is wholly ignored is one name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ignored {
    #[serde(flatten)]
    pub names: Names,
    pub bytes: u64,
    /// Whether `bytes` counts everything. A very large folder is not read to
    /// its end only to say its size.
    pub bytes_complete: bool,
}

/// What stays behind, so that a person can be told before they rely on it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotSent {
    pub ignored: Ignored,
    pub stashes: u64,
    /// Local branches other than the one checked out.
    pub branches: Names,
    /// Local tags of commits that are sent.
    #[serde(default)]
    pub tags: Names,
    /// Files stored with Git LFS on disk, staged, in the last commit or in one
    /// that is sent. Their content on disk is sent; `lfs_contents` is not.
    pub lfs_files: u64,
    /// Contents that a staged file, the last commit or a commit being sent
    /// only points to and that are not on disk as a file, each by the name of
    /// one file that has it.
    #[serde(default)]
    pub lfs_contents: Names,
    /// Whether there was too much to look at all of it for `lfs_contents`.
    #[serde(default)]
    pub lfs_unchecked: bool,
    /// Submodules, of which only the commit id is sent.
    pub submodules: Names,
    /// Those of them, and of the ones inside them, whose commit is only known
    /// by a tag and so may be on no remote.
    #[serde(default)]
    pub submodules_unproven: Names,
    pub empty_folders: Names,
    /// Unchanged files marked assume-unchanged or skip-worktree. They are
    /// there, but without the mark.
    pub unmarked_files: u64,
    /// Unchanged files whose line endings differ from the commit only through
    /// this machine's `core.autocrlf`. They arrive as committed.
    pub line_endings: u64,
}

/// What a move carries. On the target every field of it is untrusted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    /// `sha1` or `sha256`.
    pub object_format: String,
    pub head: String,
    /// `None` when HEAD was detached.
    pub branch: Option<String>,
    /// The packed folder, from the top of its worktree; empty for the top.
    pub subfolder: String,
    /// Commits the target must have; the data file builds on them.
    pub bases: Vec<String>,
    /// How many commits are sent.
    pub commits: u64,
    pub staged_tree: String,
    pub working_tree: String,
    /// Paths added with `git add --intent-to-add`.
    pub intent_to_add: Vec<String>,
    pub files: Vec<SentFile>,
    /// Files of the last commit that are not on disk.
    pub deleted: Vec<String>,
    /// Files and folders that only their owner can use, on a system that can
    /// say so. One name stands for all that is in a folder, `.` for the
    /// whole worktree.
    #[serde(default)]
    pub private: Vec<String>,
    /// [`Fingerprint::digest`] of the folder that was packed.
    pub digest: String,
    pub data: DataFile,
    pub not_sent: NotSent,
}

/// Stops what the moves do when the hub ends. What was reached is on disk.
pub(crate) struct Owner(Arc<Parts>);

impl Drop for Owner {
    fn drop(&mut self) {
        journal::lock(&self.0.tasks).abort_all();
    }
}

/// What one part of a move asks of the other hub.
const PART_METHODS: [&str; 13] = [
    methods::MOVES_LOOK,
    methods::MOVES_BRIEF,
    methods::MOVES_PACK,
    methods::MOVES_READ,
    methods::MOVES_RELEASE,
    methods::MOVES_DROP,
    methods::MOVES_FOLDERS,
    methods::MOVES_HAVE,
    methods::MOVES_RECEIVE,
    methods::MOVES_WRITE,
    methods::MOVES_UNPACK,
    methods::MOVES_START,
    methods::MOVES_DISCARD,
];

/// Registers `moves.*` for linked hubs and `sessions.move*` for the user, on
/// a hub that runs agents. The caller is outside any context's install.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
    routes: Routes,
) -> anyhow::Result<Option<Owner>> {
    let host = services.host.move_host.clone();
    let native = || host::Native::new(services).map(|host| host as Arc<dyn Host>);
    let (Some(directory), Some(host)) = (services.configured_dir(), host.or_else(native)) else {
        return Ok(None);
    };
    let directory = directory.join("session-moves");
    let marks = services.move_marks.clone();
    let opened = Parts::open(host, &directory, marks, routes.clone()).and_then(|parts| {
        let hub = services.handle.clone();
        let driver = Driver::open(parts.clone(), &directory, routes, hub)?;
        Ok((parts, driver))
    });
    // A record that cannot be read stops the moves, not the hub: without it
    // a move could do something twice.
    let opened = opened.map_err(|error| {
        tracing::error!(error = format!("{error:#}"), "sessions cannot be moved");
        format!(
            "Sessions cannot be moved now: the record of earlier moves cannot be read ({error:#})."
        )
    });
    let parts = opened.clone().map(|(parts, _)| parts);
    let driver = opened.map(|(_, driver)| driver);

    registrar.enter(Context::Topology);
    for method in PART_METHODS {
        let parts = parts.clone();
        registrar.handler(method, move |caller, params| {
            let parts = parts.clone();
            async move {
                let parts = parts.map_err(anyhow::Error::msg)?;
                let who = linked_hub(&caller, &parts)?;
                Ok(serde_json::to_value(
                    parts.answer(&who, method, params).await,
                )?)
            }
        });
    }
    registrar.leave();

    registrar.enter(Context::Sessions);
    let driver_for = {
        let driver = driver.clone();
        move |caller: &Caller| -> anyhow::Result<Arc<Driver>> {
            in_person(caller)?;
            driver.clone().map_err(anyhow::Error::msg)
        }
    };
    let get = driver_for.clone();
    registrar.typed(methods::SESSIONS_MOVE_CHECK, move |caller, ask| {
        let driver = get(&caller);
        async move { driver?.check(&ask).await }
    });
    let get = driver_for.clone();
    registrar.typed(methods::SESSIONS_MOVE, move |caller, ask| {
        let driver = get(&caller);
        async move { driver?.begin(ask).await }
    });
    let get = driver_for.clone();
    registrar.handler(methods::SESSIONS_MOVES, move |caller, _| {
        let moves = get(&caller).map(|driver| driver.list());
        async move { moves }
    });
    let get = driver_for.clone();
    registrar.typed(methods::SESSIONS_MOVE_RESUME, move |caller, named| {
        let resumed = get(&caller).and_then(|driver| driver.resume(&named));
        async move { resumed }
    });
    registrar.typed(methods::SESSIONS_MOVE_CANCEL, move |caller, named| {
        let cancelled = driver_for(&caller).and_then(|driver| driver.cancel(&named));
        async move { cancelled }
    });
    registrar.leave();

    let (parts, driver) = match (parts, driver) {
        (Ok(parts), Ok(driver)) => (parts, driver),
        (Err(error), _) | (_, Err(error)) => {
            // Nobody knows which sessions are half moved.
            services
                .wanted
                .add("the moves", move || anyhow::bail!("{error}"));
            return Ok(None);
        }
    };
    let (moving, moves) = (parts.clone(), driver.clone());
    services.wanted.add("the moves", move || {
        let mut ids = moving.unfinished();
        ids.extend(moves.unfinished());
        Ok(ids)
    });
    for forgetters in [&services.forgetters, &services.linked_forgetters] {
        let (parts, driver) = (parts.clone(), driver.clone());
        forgetters.add("the record of its move", move |gone| {
            let (parts, driver) = (parts.clone(), driver.clone());
            async move {
                tokio::task::spawn_blocking(
                    move || match crate::services::sessions::linked_session(&gone.id) {
                        Some((hub, id)) => driver.forget(hub, id),
                        None => Ok(parts.forget(&gone.id)? | driver.forget("", &gone.id)?),
                    },
                )
                .await?
            }
        });
    }
    let owner = Owner(parts.clone());
    let expiring = parts.clone();
    journal::lock(&parts.tasks).spawn(async move {
        let mut hours = tokio::time::interval(Duration::from_secs(60 * 60));
        loop {
            hours.tick().await;
            expiring.expire().await;
            if let Err(error) = driver.expire() {
                tracing::warn!(%error, "old moves were not ended");
            }
        }
    });
    Ok(Some(owner))
}

/// A linked hub that may do here what a move does. `admission` has refused
/// the others already.
fn linked_hub(caller: &Caller, parts: &Parts) -> anyhow::Result<Who> {
    ensure!(
        caller.federated
            && caller.scope == "operator"
            && caller.plugin_id.is_empty()
            && !caller.token_id.is_empty(),
        "Only a linked hub with Full control may call this."
    );
    Ok(Who {
        owner: caller.token_id.clone(),
        hub: parts.link_of(&caller.token_id),
    })
}

/// The user at one of their own clients with Full control.
fn in_person(caller: &Caller) -> anyhow::Result<()> {
    ensure!(
        !caller.federated
            && caller.scope == "operator"
            && caller.plugin_id.is_empty()
            && !caller.hub_service,
        "Only you can move a session, from a computer or a device with Full control."
    );
    Ok(())
}
