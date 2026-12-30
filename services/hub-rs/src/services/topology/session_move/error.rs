//! Why a move did not happen, as a code for programs and a sentence for people.
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
pub enum MoveError {
    NotARepository,
    NoCommit,
    /// The git operation that is not finished.
    InProgress(String),
    Conflicts(Vec<String>),
    UnderReview,
    SubmoduleChanged(Vec<String>),
    /// Marked assume-unchanged or skip-worktree, and different anyway.
    HiddenChanges(Vec<String>),
    SparseCheckout,
    ShallowHistory,
    NestedRepositories(Vec<String>),
    SpecialFiles(Vec<String>),
    /// On disk, but in none of git's lists.
    Overlooked(Vec<String>),
    Unreadable {
        path: String,
        why: String,
    },
    /// Added with `--intent-to-add`, and no longer on disk.
    IntentWithoutFile(Vec<String>),
    BadPath {
        path: String,
        why: String,
    },
    TooLarge {
        bytes: u64,
        limit: u64,
    },
    Changed,
    NoSharedHistory,

    BadMoveId,
    UnknownVersion(u32),
    /// The manifest or the data is not what a hub would send.
    Damaged(String),
    ObjectFormat {
        ours: String,
        theirs: String,
    },
    MissingCommits(Vec<String>),
    /// The project here leaves objects out, and some of them are needed.
    PartialClone,
    /// The same of the project that is packed.
    PartialSource,
    Collision(Vec<String>),
    LinksUnsupported(String),
    NoFreeName,
    /// This move's worktree is there and is no longer as it arrived.
    AlreadyInUse(String),
    /// This id was used for other work.
    DifferentMove,
    Busy,
    NotIdentical(Vec<String>),

    /// Git or the file system failed.
    Failed(String),
}

/// The first few names, and how many more there are.
fn some(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let shown = names
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use MoveError::*;
        match self {
            NotARepository => write!(f, "This folder is not in a git repository."),
            NoCommit => write!(f, "This repository has no commit yet. Make one first."),
            InProgress(what) => write!(
                f,
                "A {what} is in progress in this folder. Finish or abort it first."
            ),
            Conflicts(paths) => write!(f, "These files have conflicts: {}.", some(paths)),
            UnderReview => write!(
                f,
                "This folder holds a pull request under review, which can only be used on the computer that opened it."
            ),
            SubmoduleChanged(paths) => write!(
                f,
                "These submodules have work that would not be sent: {}. Commit and push it, and commit the submodule in this project, or undo it.",
                some(paths)
            ),
            HiddenChanges(paths) => write!(
                f,
                "Git was told to overlook changes in these files (assume-unchanged or skip-worktree): {}.",
                some(paths)
            ),
            SparseCheckout => write!(
                f,
                "This is a sparse checkout, which leaves files of the project out."
            ),
            ShallowHistory => write!(
                f,
                "This is a shallow clone, and it lacks history that the other computer needs. Run git fetch --unshallow first."
            ),
            NestedRepositories(paths) => write!(
                f,
                "These folders are git repositories of their own and would not be sent: {}.",
                some(paths)
            ),
            SpecialFiles(paths) => write!(
                f,
                "These are not ordinary files (sockets, pipes or devices): {}.",
                some(paths)
            ),
            Overlooked(paths) => write!(f, "Git does not list these files: {}.", some(paths)),
            Unreadable { path, why } => write!(f, "{path} could not be read: {why}."),
            IntentWithoutFile(paths) => write!(
                f,
                "These files were announced with git add --intent-to-add but are gone: {}.",
                some(paths)
            ),
            BadPath { path, why } => write!(f, "The name {path:?} cannot be sent: {why}."),
            TooLarge { bytes, limit } => write!(
                f,
                "There are {} MB to send, and {} MB is the most.",
                megabytes(*bytes),
                megabytes(*limit)
            ),
            Changed => write!(f, "The folder changed while it was being packed."),
            NoSharedHistory => write!(
                f,
                "The two copies of the project have no commit in common that is known. The one on the other computer may be another project, or need a git fetch."
            ),
            BadMoveId => write!(f, "The id of this move is not valid."),
            UnknownVersion(version) => write!(
                f,
                "This move was packed by another version of the hub (layout {version})."
            ),
            Damaged(why) => write!(f, "What arrived cannot be used: {why}."),
            ObjectFormat { ours, theirs } => write!(
                f,
                "This project uses {ours} object ids here and {theirs} on the other computer."
            ),
            MissingCommits(ids) => write!(
                f,
                "This project lacks commits the work builds on: {}. It may be another project, or need a git fetch.",
                some(ids)
            ),
            PartialClone => write!(
                f,
                "This project is a partial clone, and it lacks files that the work builds on. Run git fetch --refetch --no-filter in it first."
            ),
            PartialSource => write!(
                f,
                "This project is a partial clone, and it lacks files that have to be sent. Run git fetch --refetch --no-filter in it first."
            ),
            Collision(paths) => write!(
                f,
                "These names are the same file on this computer: {}.",
                some(paths)
            ),
            LinksUnsupported(path) => write!(
                f,
                "{path} is a symbolic link, which this computer does not allow."
            ),
            NoFreeName => write!(f, "No free name was found for the new worktree."),
            AlreadyInUse(path) => write!(
                f,
                "This work already arrived in {path}, which has changed since."
            ),
            DifferentMove => write!(f, "This id was already used to move other work."),
            Busy => write!(f, "Another move is being unpacked in this project."),
            NotIdentical(paths) => write!(
                f,
                "The copy is not identical to the original: {}.",
                some(paths)
            ),
            Failed(why) => write!(f, "{why}"),
        }
    }
}
impl std::error::Error for MoveError {}

impl From<anyhow::Error> for MoveError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(format!("{error:#}"))
    }
}
impl From<std::io::Error> for MoveError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl MoveError {
    /// An error of the file system, with the path it is about.
    pub(super) fn at(path: &Path, error: std::io::Error) -> Self {
        Self::Failed(format!("{}: {error}", path.display()))
    }

    /// Why `path` of the folder being packed could not be read. One that is
    /// gone was there a moment ago.
    pub(super) fn reading(path: &str, error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Self::Changed;
        }
        Self::Unreadable {
            path: path.to_owned(),
            why: error.to_string(),
        }
    }
}
