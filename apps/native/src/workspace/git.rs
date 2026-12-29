//! A repository on a session's machine as Review and the chat read it: the
//! working tree's status, diffs, recent commits and line counts. Parsed in
//! `wire::dto::workspace`.

/// Whether the hub's refusal says the folder is in no Git repository, rather
/// than that Git could not be read there.
pub fn not_a_repository(error: &str) -> bool {
    error.contains("not inside a git work tree")
}

/// A git write's answer. `git.push` names the upstream it set
/// (`<remote>/<branch>`) when the branch did not track itself before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitDone {
    pub tracking: Option<String>,
    /// Files staging everything left alone: their conflicts are not resolved.
    pub skipped: usize,
    /// How to take a discard back; None when the hub kept nothing.
    pub undo: Option<String>,
}

/// `git.fetch`: the remote asked, and why it could not be.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    /// None in a repository without one.
    pub remote: Option<String>,
    pub error: Option<String>,
}

/// `worktrees.bases`: where a new worktree would start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeBases {
    /// None with a [`Self::problem`].
    pub start: Option<StartsFrom>,
    /// Why the base asked for cannot be used.
    pub problem: Option<String>,
    /// The branches on offer, the one changed last first.
    pub branches: Vec<String>,
    /// The branch the project folder is on.
    pub branch: Option<String>,
}

/// The commit a worktree starts from (`launch.spawn`'s `worktree.base` too).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartsFrom {
    /// `origin/main`; None for a commit no branch names.
    pub name: Option<String>,
    pub commit: String,
    /// Why it is not what one would expect.
    pub note: Option<String>,
}

impl StartsFrom {
    /// `origin/main (abc1234)`, or the commit alone.
    pub fn label(&self) -> String {
        let short: String = self.commit.chars().take(7).collect();
        match &self.name {
            Some(name) => format!("{name} ({short})"),
            None => short,
        }
    }
}

/// How the checked-out branch stands against the default branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgainstDefault {
    /// `main`.
    pub name: String,
    pub remote: String,
    /// Commits the default branch has that this one lacks.
    pub behind: u64,
}

/// Where a file with a merge conflict stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// The markers are still in it.
    Markers,
    /// Nobody has chosen a side: one deleted it, or it is not text.
    Undecided,
    /// No marker is left; it is not staged yet.
    Resolved,
}

/// `git.status`: the work tree's root, branch and changed files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitStatus {
    /// The work tree's root; older hubs do not report it.
    pub root: Option<String>,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    /// The commit checked out; older hubs and unborn branches report none.
    pub head: Option<String>,
    /// None on the default branch itself, and from older hubs.
    pub base: Option<AgainstDefault>,
    /// At most 5,000 changed files.
    pub files: Vec<StatusFile>,
}

/// One changed file and its two status letters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusFile {
    /// Relative to the work tree's root.
    pub path: String,
    /// What a renamed file was called.
    pub old_path: Option<String>,
    /// The index column (" " when unchanged).
    pub staged: String,
    /// The work-tree column (" " when unchanged).
    pub unstaged: String,
    pub conflict: Option<Conflict>,
}

/// `git.branchChanges`: everything a branch changes compared with its base,
/// committed or not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchChanges {
    /// The work tree's root, which the paths hang from.
    pub root: String,
    /// `None` with a detached HEAD.
    pub branch: Option<String>,
    /// What it is compared with; `None` with a [`Self::problem`].
    pub base: Option<BranchBase>,
    /// The bases on offer.
    pub bases: Vec<BaseChoice>,
    /// At most 5,000 changed files.
    pub files: Vec<BranchFile>,
    /// There were more.
    pub truncated: bool,
    /// Why there is no base to compare with.
    pub problem: Option<String>,
}

/// The base a branch is compared with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchBase {
    /// `origin/main`; `None` for a commit (where the branch started).
    pub name: Option<String>,
    pub reference: Option<String>,
    /// The full hash of the commit the diff starts from (the merge base).
    pub commit: String,
    /// Commits on the branch the base lacks.
    pub ahead: u64,
}

/// One base on offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BaseChoice {
    pub name: Option<String>,
    pub reference: Option<String>,
    /// The commit it is at.
    pub commit: String,
    pub ahead: u64,
}

impl BaseChoice {
    /// What `git.branchChanges` is asked for to compare with this one.
    pub fn asked(&self) -> &str {
        self.reference.as_deref().unwrap_or(&self.commit)
    }
}

/// One file a branch changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchFile {
    /// Relative to the work tree's root.
    pub path: String,
    /// What a renamed file was called.
    pub old_path: Option<String>,
    /// `M A D R T`, `U` conflicted, `?` untracked.
    pub letter: char,
    /// Lines; none for a binary or untracked file.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    /// Some of the change is not committed yet.
    pub uncommitted: bool,
    /// Git does not track the file as it is on disk.
    pub untracked: bool,
}

/// A unified diff (`git.diff`, `git.commitDiff`, `git.branchDiff`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffText {
    pub text: String,
    /// The hub cut a patch too large to send.
    pub truncated: bool,
}

/// `git.log`: recent commits, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitLog(pub Vec<Commit>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    /// Epoch seconds.
    pub authored_at: i64,
}

/// A turn's line counts (`git.numstat`, staged and not).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnChanges {
    pub staged: Vec<Numstat>,
    pub unstaged: Vec<Numstat>,
}

/// One file's added and deleted lines; binary files have neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Numstat {
    pub path: String,
    pub added: Option<u64>,
    pub deleted: Option<u64>,
}

impl TurnChanges {
    /// `path`'s (added, deleted) lines over both columns, when git counted
    /// them.
    pub fn counted(&self, path: &str) -> Option<(u64, u64)> {
        let mut found = None;
        for entry in self.staged.iter().chain(&self.unstaged) {
            if entry.path == path
                && let (Some(added), Some(deleted)) = (entry.added, entry.deleted)
            {
                let (a, d) = found.unwrap_or((0, 0));
                found = Some((a + added, d + deleted));
            }
        }
        found
    }
}

/// An HTML card's before/after text (`ui.htmlCardDiff`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardDiff {
    pub before: String,
    pub after: String,
}

/// One worktree of a repository, and what it still holds (`worktrees.list`,
/// `worktrees.check`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Worktree {
    /// Empty for a branch no folder has.
    pub path: String,
    pub branch: Option<String>,
    /// The repository's own folder.
    pub main: bool,
    pub exists: bool,
    /// For a folder that is gone: its project is still there.
    pub project: bool,
    /// Uncommitted files.
    pub changes: u64,
    /// Commits the default branch lacks.
    pub ahead: Option<u64>,
    /// Commits no remote has; None without a remote.
    pub unpushed: Option<u64>,
    /// The default branch has all of its commits.
    pub merged: bool,
    /// Why git could not read it.
    pub error: Option<String>,
}

impl Worktree {
    /// Work that is only here: "2 uncommitted files", "1 unpushed commit".
    pub fn only_here(&self) -> Vec<String> {
        let counted = |n: u64, one: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {one}s")),
        };
        let commits = match self.unpushed {
            Some(n) => counted(n, "unpushed commit"),
            None => counted(self.ahead.unwrap_or(0), "unmerged commit"),
        };
        counted(self.changes, "uncommitted file")
            .into_iter()
            .chain(commits)
            .collect()
    }
}

/// `worktrees.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Worktrees {
    pub worktrees: Vec<Worktree>,
    /// How many more there are than the hub lists.
    pub more: u64,
    /// Branches made for worktrees that are gone, with unmerged commits.
    pub branches: Vec<Worktree>,
}

/// `git.updateDefault`: what moved, and by how much.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultUpdated {
    pub branch: String,
    pub remote: String,
    pub commits: u64,
}

impl DefaultUpdated {
    pub fn summary(&self) -> String {
        let Self { branch, remote, .. } = self;
        match self.commits {
            0 => format!("{branch} is up to date with {remote}/{branch}."),
            1 => format!("{branch} moved 1 commit forward, to {remote}/{branch}."),
            n => format!("{branch} moved {n} commits forward, to {remote}/{branch}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_names_only_what_is_nowhere_else() {
        let held = Worktree {
            changes: 1,
            ahead: Some(5),
            unpushed: Some(2),
            ..Default::default()
        };
        assert_eq!(
            held.only_here(),
            ["1 uncommitted file", "2 unpushed commits"]
        );
        let pushed = Worktree {
            unpushed: Some(0),
            changes: 0,
            ..held.clone()
        };
        assert!(pushed.only_here().is_empty());
        let local = Worktree {
            unpushed: None,
            changes: 0,
            ..held
        };
        assert_eq!(local.only_here(), ["5 unmerged commits"], "no remote");
    }
}
