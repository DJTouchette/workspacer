//! A repository on a session's machine as Review and the chat read it: the
//! working tree's status, diffs, recent commits and line counts. Parsed in
//! `wire::dto::workspace`.

/// A git write's answer. `git.push` names the upstream it set
/// (`<remote>/<branch>`) when the branch did not track itself before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitDone {
    pub tracking: Option<String>,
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
    /// At most 5,000 changed files.
    pub files: Vec<StatusFile>,
}

/// One changed file and its two status letters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusFile {
    /// Relative to the work tree's root.
    pub path: String,
    /// The index column (" " when unchanged).
    pub staged: String,
    /// The work-tree column (" " when unchanged).
    pub unstaged: String,
}

/// A unified diff (`git.diff`, `git.commitDiff`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffText(pub String);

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
