//! Carries a session folder's work to the same project on another machine.
//!
//! [`pack`] reads a folder and writes one data file and a [`Manifest`];
//! [`unpack`] makes a new worktree from them and proves it identical;
//! [`fingerprint`] says whether a folder has changed since. Nothing here talks
//! to the bus: the caller moves the manifest and the file between two hubs.
//!
//! The work is carried as git objects in one pack: the commits the target
//! lacks, a tree of what is staged and a tree of the files as they are on
//! disk. The second holds raw bytes, never what a filter or a line-ending
//! setting would make of them ([`NotSent::line_endings`] is the exception).
//!
//! What must always hold is in `.rivet/context/modules/session-move.md`.
mod error;
mod git;
mod have;
mod lfs;
mod names;
mod pack;
mod scan;
mod submodule;
mod unpack;

#[cfg(test)]
mod tests;

pub use error::MoveError;
pub use have::{have, known};
pub use pack::pack;
pub use scan::{Fingerprint, fingerprint};
pub use unpack::{Unpacked, cleanup, unpack};

use serde::{Deserialize, Serialize};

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
