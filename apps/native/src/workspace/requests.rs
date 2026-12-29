//! The Workspace context's requests: the project registry and groups,
//! project links, files and git on a session's machine, and pull requests.
use std::sync::Arc;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::{FollowUp, Policy, Settled};
use crate::wire::backend::Backend;
use crate::wire::dto::decode::Ack;
use crate::wire::dto::workspace::{FileWrite, StoredIcon, lists, saved_group_id, status_summary};
use crate::wire::images::{document_picture, full_image, project_icon};
use crate::workspace::git::DiffText;
use crate::workspace::pr_merge::Order;
use crate::workspace::pr_review::Submit;
use crate::workspace::pull_requests::Target;
use crate::workspace::state::{ProjectTouchReceipt, WorkspaceState};

/// The owner's project-link writes (`projectLinks.set` /
/// `projectLinks.remove`), each answered with the hub's `{links}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Use `peer_path` on `peer` for the local folder `local_path`.
    Set {
        local_path: String,
        peer: String,
        peer_path: String,
    },
    Remove {
        local_path: String,
        peer: String,
    },
}

impl LinkAction {
    /// The (local folder, peer) pair the write is about.
    pub fn pair(&self) -> (&str, &str) {
        match self {
            Self::Set {
                local_path, peer, ..
            }
            | Self::Remove { local_path, peer } => (local_path, peer),
        }
    }
}

/// The owner's writes to a repository from Review. Each one runs in the
/// repository holding `cwd`; `path: None` stages or unstages everything under
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitAction {
    Stage {
        cwd: String,
        path: Option<String>,
    },
    Unstage {
        cwd: String,
        path: Option<String>,
    },
    Commit {
        cwd: String,
        message: String,
        /// The user says the conflict markers staged belong there.
        allow_markers: bool,
    },
    Push {
        cwd: String,
    },
    /// Fast-forward only (`git.pull`): never a merge commit.
    Pull {
        cwd: String,
    },
    /// Start tracking a folder that is in no repository (`git.init`).
    Init {
        cwd: String,
    },
    /// Throw away one file's unstaged changes (`git.discard`); an untracked
    /// file is deleted. Destructive, so Review asks twice.
    Discard {
        cwd: String,
        path: String,
    },
    /// Some lines of one file (`git.applyLines`), the staged side's or the
    /// work tree's.
    Lines {
        cwd: String,
        path: String,
        /// As the diff was asked for, a rename's other name.
        old_path: Option<String>,
        action: LinesAction,
        /// The diff the lines were picked in, exactly as the hub sent it: it
        /// refuses any other.
        diff: Arc<DiffText>,
        /// Which lines of that text, counted from 0.
        lines: Vec<usize>,
    },
    /// Put back what a discard threw away (`git.undoDiscard`). `undo` is what
    /// the discard answered.
    UndoDiscard {
        cwd: String,
        path: String,
        undo: String,
    },
}

/// What to do with some lines of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinesAction {
    Stage,
    Unstage,
    Discard,
}

impl LinesAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Unstage => "unstage",
            Self::Discard => "discard",
        }
    }
}

impl GitAction {
    pub fn cwd(&self) -> &str {
        match self {
            Self::Stage { cwd, .. }
            | Self::Unstage { cwd, .. }
            | Self::Commit { cwd, .. }
            | Self::Push { cwd }
            | Self::Pull { cwd }
            | Self::Init { cwd }
            | Self::Discard { cwd, .. }
            | Self::Lines { cwd, .. }
            | Self::UndoDiscard { cwd, .. } => cwd,
        }
    }
}

/// A write to a linked pull request's discussion, made as the user signed in
/// to the provider's CLI on the hub's machine. Each answers with the
/// refreshed `pr.threads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrAction {
    Reply {
        pr: Target,
        thread: String,
        body: String,
    },
    Comment {
        pr: Target,
        body: String,
    },
    Resolve {
        pr: Target,
        thread: String,
        resolved: bool,
    },
}

/// Open a pull request for the branch checked out in `cwd` (`pr.create`),
/// as the user signed in to the provider's CLI on the hub's machine. The hub
/// publishes the branch first when its remote lacks commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrCreate {
    pub cwd: String,
    /// The branch the form was opened on: sent as `branch`, so the hub
    /// refuses when another one is checked out by now, and the answer is
    /// attached to it when the provider's does not name one.
    pub branch: String,
    pub title: String,
    pub body: String,
    /// The branch to merge into; `None` is the repository's default branch.
    pub base: Option<String>,
    pub draft: bool,
    /// The session to link the pull request to.
    pub session: Option<String>,
}

impl PrCreate {
    /// `pr.create`'s params.
    pub fn params(&self) -> Value {
        let mut params = json!({"cwd":self.cwd,"title":self.title.trim(),"body":self.body});
        if !self.branch.is_empty() {
            params["branch"] = json!(self.branch);
        }
        if let Some(base) = self
            .base
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        {
            params["base"] = json!(base);
        }
        if self.draft {
            params["draft"] = json!(true);
        }
        if let Some(session) = self.session.as_deref().filter(|s| !s.is_empty()) {
            params["sessionId"] = json!(session);
        }
        params
    }
}

impl PrAction {
    pub fn target(&self) -> &Target {
        match self {
            Self::Reply { pr, .. } | Self::Comment { pr, .. } | Self::Resolve { pr, .. } => pr,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Request {
    /// The hub's shared project registry (`config.projects` and its legacy
    /// arrays); see [`crate::workspace::projects`].
    Projects,
    /// A user-initiated pin/unpin/forget, verified against the hub's reply.
    SaveProject {
        path: String,
        change: crate::workspace::projects::Patch,
    },
    /// Record a launch's project as recently used. Its own key, so it never
    /// supersedes a user's save.
    TouchProject {
        path: String,
        at: i64,
    },
    /// Whether a directory exists on the hub and what git says about it.
    InspectProject {
        path: String,
    },
    /// One level of the hub's filesystem, for choosing a remote folder.
    BrowseFolders {
        path: String,
    },
    /// Downloaded project icons (`iconFile`) from the hub's
    /// `<configDir>/project-icons/`, as small PNGs keyed by file name.
    ProjectIcons {
        files: Vec<String>,
    },
    /// Projects as named groups of folders (`projectGroups.list`;
    /// docs/features/projects.md).
    ProjectGroups,
    /// Create or change a project (`projectGroups.save` with the editor's
    /// params, revision included), answered with the refreshed list plus
    /// `saved` (the project's id). Never superseded.
    SaveProjectGroup {
        params: Value,
    },
    /// Delete a project (`projectGroups.remove`); its folders and their
    /// settings are untouched. Answered with the refreshed list.
    RemoveProjectGroup {
        id: String,
        revision: u64,
    },
    /// Every local project against every peer (`projectLinks.matrix`) and
    /// the saved links (`projectLinks.list`), read together; see
    /// `project_links::Snapshot`.
    ProjectLinks,
    /// Save or remove a project link, answered with `{links}`. Never
    /// superseded.
    LinkAction(LinkAction),
    /// A linked pull request's discussion (`pr.threads`).
    PrThreads(Target),
    /// Its state, reviews, CI and description (`pr.get`). The hub also
    /// refreshes the row of every session linked to it.
    PrDetails(Target),
    /// Its changed files with their patches (`pr.diff`).
    PrDiff(Target),
    /// The pull requests waiting for the user's review, and the user's own
    /// (`pr.inbox`), in these folders and the hub's configured projects.
    PrInbox {
        projects: Vec<String>,
    },
    /// Send the user's review (`pr.submitReview`). Never superseded, and
    /// never sent twice: a lost answer is reported as one.
    PrSubmitReview(Submit),
    /// Merge it or end its draft (`pr.merge`, `pr.markReady`), as the user;
    /// sent like a review.
    PrMerge(Order),
    /// The open pull request for the branch checked out in `cwd`
    /// (`pr.forBranch`): what the Pull request page offers to link.
    PrForBranch {
        cwd: String,
    },
    /// Link a session to a pull request (`sessions.linkPullRequest`), or unlink it
    /// (`sessions.unlinkPullRequest`, `pr: None`). The session's snapshot carries the result.
    PrLink {
        session: String,
        pr: Option<Target>,
    },
    /// Attach a ticket, pull request or link to a session
    /// (`sessions.attachReference`). The session's snapshot carries the
    /// result. Never superseded.
    AttachReference {
        session: String,
        attach: crate::sessions::session_references::Attach,
    },
    /// Remove one (`sessions.detachReference`). Never superseded.
    DetachReference {
        session: String,
        kind: crate::sessions::session_references::Kind,
        key: String,
    },
    /// Tell the session's agent about changes on an attached ticket, or stop
    /// (`sessions.setReferenceNotify`). Never superseded.
    SetReferenceNotify {
        session: String,
        key: String,
        notify: bool,
    },
    /// Reply, comment or resolve; answers with the refreshed threads.
    PrAction(PrAction),
    /// A proposed title and description for the branch checked out in
    /// `cwd` (`pr.draft`), for Review's Create pull request.
    PrDraft {
        cwd: String,
    },
    /// The same, written by the hub's model (`pr.draft` with `generate`),
    /// against `base` when the form names one.
    PrWrite {
        cwd: String,
        base: Option<String>,
    },
    /// The open pull request for `cwd`'s branch as Review asks it
    /// (`pr.forBranch`), in its own slot apart from the Pull request page's.
    ReviewPrBranch {
        cwd: String,
    },
    /// Open a pull request (`pr.create`). Never superseded.
    PrCreate(PrCreate),
    /// The pull request provider a folder resolves to (`pr.detect`).
    PrDetect {
        cwd: String,
    },
    /// Whether `gh` and `az` are installed and signed in on the hub.
    PrProviders,
    /// Pull requests of `cwd`'s repository matching a number or title words
    /// (`pr.search`), for the composer's `#` menu.
    PrSearch {
        cwd: String,
        query: String,
    },
    /// Files of `cwd` matching a name (`search.files`), for the composer's
    /// `@` menu or the palette; each has its own slot. `host` is the linked
    /// machine the folder is on.
    FileSearch {
        host: Option<String>,
        cwd: String,
        query: String,
        palette: bool,
    },
    /// Tickets matching a key, number or title words (`tickets.search`), for
    /// the composer's `#` menu.
    TicketSearch {
        query: String,
    },
    /// How the hub reaches the issue tracker (`tickets.providers`).
    TicketProviders,
    /// Whether the user's GitLab and Gitea servers answer
    /// (`tickets.providers {servers: true}`), for Settings' Test button.
    GitServers,
    /// The notes agents share, about the user and each project (`memory.list`).
    ProjectMemory,
    /// Delete one of them (`memory.forget`), answered with the refreshed
    /// list. Never superseded.
    ForgetNote {
        id: String,
    },
    /// Open tickets assigned to the user (`tickets.mine`).
    TicketsMine,
    /// One ticket's details (`tickets.get`).
    Ticket {
        key: String,
    },
    /// The moves a ticket's workflow offers now (`tickets.transitions`).
    TicketMoves {
        key: String,
    },
    /// Projects a ticket can be created in (`tickets.projects`).
    TicketProjects {
        query: String,
    },
    /// The types of ticket a project takes (`tickets.issueTypes`).
    TicketTypes {
        project: String,
    },
    /// What creating one takes (`tickets.createFields`).
    TicketForm {
        project: String,
        issue_type: String,
    },
    /// Change a ticket or make one, as the user. Never superseded, never
    /// sent again by itself.
    TicketWrite(Box<crate::workspace::ticket_writes::Write>),
    /// What agents propose to change in the tracker (`tickets.proposals`).
    TicketProposals,
    /// The user's decision about one. Never superseded, never sent again by
    /// itself.
    TicketDecision(Box<crate::workspace::ticket_proposals::Decide>),
    /// What a proposed move or new ticket takes, to edit it
    /// (`tickets.transitions` or `tickets.createFields`).
    TicketProposalForm(Box<crate::workspace::ticket_proposals::Change>),
    /// An attachment, prepared to show: a viewer-sized image or text
    /// (`tickets.attachment`).
    TicketAttachment {
        id: String,
    },
    /// An attachment written to this computer's downloads folder; answers
    /// `{path}`. Never superseded.
    SaveTicketAttachment {
        id: String,
    },
    Changes {
        cwd: String,
    },
    /// Learn where the reviewed branch and the default one are on the remote
    /// (`git.fetch`): the hub asks again only after a while, sooner when the
    /// user said `refresh`.
    Fetch {
        cwd: String,
        refresh: bool,
    },
    /// Where a new worktree of `cwd` would start, and what it could start
    /// from instead (`worktrees.bases`). It may fetch.
    WorktreeBases {
        cwd: String,
        base: Option<String>,
    },
    /// The worktrees of `cwd`'s repository and what each still holds
    /// (`worktrees.list`).
    Worktrees {
        cwd: String,
    },
    /// What the folder of a session still holds, or where it could come back
    /// from (`worktrees.check`). `deleting`: asked by History's "Delete…",
    /// which must not replace the open session's answer.
    WorktreeCheck {
        cwd: String,
        project: String,
        deleting: bool,
    },
    /// Make the deleted worktree `path` of `cwd` again (`worktrees.restore`).
    WorktreeRestore {
        cwd: String,
        path: String,
        branch: String,
    },
    /// Bring the default branch of `cwd`'s repository up to its remote's
    /// (`git.updateDefault`).
    UpdateDefault {
        cwd: String,
    },
    Diff {
        cwd: String,
        path: String,
        /// A rename's other name.
        old_path: Option<String>,
        staged: bool,
        untracked: bool,
    },
    /// Everything the branch changes compared with `base`, or with the base
    /// the hub picks (`git.branchChanges`).
    BranchChanges {
        cwd: String,
        base: Option<String>,
    },
    /// One of those files against `commit`, the merge base they were listed
    /// from (`git.branchDiff`). Shares the `diff` slot.
    BranchDiff {
        cwd: String,
        commit: String,
        path: String,
        old_path: Option<String>,
        untracked: bool,
    },
    /// The repository's recent commits (`git.log`, newest first).
    Log {
        cwd: String,
    },
    /// One commit's whole patch (`git.commitDiff`). Shares the `diff` slot,
    /// so choosing a commit replaces a working-tree diff and vice versa.
    CommitDiff {
        cwd: String,
        hash: String,
    },
    /// Stage, unstage, commit or push. Never superseded while in flight.
    Git(GitAction),
    TurnChanges {
        session: String,
        turn: String,
        cwd: String,
    },
    CardDiff {
        session: String,
        path: String,
    },
    /// Read-only view of a chat-linked file on the session's machine.
    FilePreview {
        session: String,
        target: crate::conversation::links::FileTarget,
    },
    /// Write an edited file back on the session's machine. Unless `force`,
    /// the hub's current contents must still equal `base` (what the editor
    /// loaded); otherwise nothing is written and the answer is a conflict.
    SaveFile {
        session: String,
        path: String,
        contents: String,
        base: String,
        force: bool,
    },
    /// One directory of a file explorer, read on the session's machine by
    /// `fs.listEntries`. `.git` is always omitted; git-ignored entries are
    /// omitted unless `include_ignored` (older hubs always omit them, and say
    /// so by not echoing `includeIgnored: true`). Entries say whether git
    /// tracks them (`tracked`) where the hub can tell.
    ListDir {
        path: String,
        include_ignored: bool,
    },
    /// Text search in a project's files on the session's machine. A newer
    /// one takes its place, which cancels the call, and the hub then stops
    /// searching (an older hub goes on to its end).
    SearchProject(crate::workspace::search::Query),
    /// The pictures a previewed Markdown document shows, read on the
    /// session's machine by `fs.readImage` (bounded in number and size) and
    /// returned by path as PNGs no wider than the reading column needs.
    DocumentImages {
        paths: Vec<String>,
    },
}

impl Policy for Request {
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::PrLink { session, .. }
            | Self::AttachReference { session, .. }
            | Self::DetachReference { session, .. }
            | Self::SetReferenceNotify { session, .. }
            | Self::TurnChanges { session, .. }
            | Self::CardDiff { session, .. }
            | Self::FilePreview { session, .. }
            | Self::SaveFile { session, .. } => vec![session.as_str()],
            // The session a new pull request is linked to.
            Self::PrCreate(create) => create.session.as_deref().into_iter().collect(),
            Self::Projects
            | Self::SaveProject { .. }
            | Self::TouchProject { .. }
            | Self::InspectProject { .. }
            | Self::BrowseFolders { .. }
            | Self::ProjectIcons { .. }
            | Self::ProjectGroups
            | Self::SaveProjectGroup { .. }
            | Self::RemoveProjectGroup { .. }
            | Self::ProjectLinks
            | Self::LinkAction(_)
            | Self::PrThreads(_)
            | Self::PrDetails(_)
            | Self::PrDiff(_)
            | Self::PrInbox { .. }
            | Self::PrSubmitReview(_)
            | Self::PrMerge(_)
            | Self::PrForBranch { .. }
            | Self::PrAction(_)
            | Self::PrDraft { .. }
            | Self::PrWrite { .. }
            | Self::ReviewPrBranch { .. }
            | Self::PrDetect { .. }
            | Self::PrProviders
            | Self::PrSearch { .. }
            | Self::FileSearch { .. }
            | Self::TicketSearch { .. }
            | Self::TicketProviders
            | Self::GitServers
            | Self::ProjectMemory
            | Self::ForgetNote { .. }
            | Self::TicketsMine
            | Self::Ticket { .. }
            | Self::TicketMoves { .. }
            | Self::TicketProjects { .. }
            | Self::TicketTypes { .. }
            | Self::TicketForm { .. }
            | Self::TicketWrite(_)
            | Self::TicketProposals
            | Self::TicketDecision(_)
            | Self::TicketProposalForm(_)
            | Self::TicketAttachment { .. }
            | Self::SaveTicketAttachment { .. }
            | Self::Changes { .. }
            | Self::Fetch { .. }
            | Self::WorktreeBases { .. }
            | Self::Worktrees { .. }
            | Self::WorktreeCheck { .. }
            | Self::WorktreeRestore { .. }
            | Self::UpdateDefault { .. }
            | Self::Diff { .. }
            | Self::Log { .. }
            | Self::CommitDiff { .. }
            | Self::BranchChanges { .. }
            | Self::BranchDiff { .. }
            | Self::Git(_)
            | Self::ListDir { .. }
            | Self::SearchProject(_)
            | Self::DocumentImages { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::SaveProject { .. } => "project-save",
            Self::TouchProject { .. } => "project-touch",
            Self::InspectProject { .. } => "project-inspect",
            Self::BrowseFolders { .. } => "project-browse",
            Self::ProjectIcons { .. } => "project-icons",
            Self::ProjectGroups => "project-groups",
            Self::SaveProjectGroup { .. } => "project-group-save",
            Self::RemoveProjectGroup { .. } => "project-group-remove",
            Self::ProjectLinks => "project-links",
            Self::LinkAction(_) => "link-action",
            Self::PrThreads(_) => "pr-threads",
            Self::PrDetails(_) => "pr-details",
            Self::PrDiff(_) => "pr-diff",
            Self::PrInbox { .. } => "pr-inbox",
            Self::PrSubmitReview(_) => "pr-submit-review",
            Self::PrMerge(_) => "pr-merge",
            Self::PrForBranch { .. } => "pr-branch",
            Self::PrLink { .. } => "pr-link",
            Self::AttachReference { .. } => "reference-attach",
            Self::DetachReference { .. } => "reference-detach",
            Self::SetReferenceNotify { .. } => "reference-notify",
            Self::PrAction(_) => "pr-action",
            Self::PrDraft { .. } => "pr-draft",
            Self::PrWrite { .. } => "pr-write",
            Self::ReviewPrBranch { .. } => "review-pr-branch",
            Self::PrCreate(_) => "pr-create",
            Self::PrDetect { .. } => "pr-detect",
            Self::PrProviders => "pr-providers",
            Self::PrSearch { .. } => "pr-search",
            Self::FileSearch { palette: false, .. } => "file-mentions",
            Self::FileSearch { palette: true, .. } => "file-search",
            Self::TicketSearch { .. } => "ticket-search",
            Self::TicketProviders => "ticket-providers",
            Self::GitServers => "git-servers",
            Self::ProjectMemory => "project-memory",
            Self::ForgetNote { .. } => "project-memory-forget",
            Self::TicketsMine => "tickets-mine",
            Self::Ticket { .. } => "ticket",
            Self::TicketMoves { .. } => "ticket-moves",
            Self::TicketProjects { .. } => "ticket-projects",
            Self::TicketTypes { .. } => "ticket-types",
            Self::TicketForm { .. } => "ticket-form",
            Self::TicketWrite(write) if write.launch => "ticket-launch-write",
            Self::TicketWrite(_) => "ticket-write",
            Self::TicketProposals => "ticket-proposals",
            Self::TicketDecision(_) => "ticket-decision",
            Self::TicketProposalForm(_) => "ticket-proposal-form",
            Self::TicketAttachment { .. } => "ticket-attachment",
            Self::SaveTicketAttachment { .. } => "ticket-attachment-save",
            Self::Changes { .. } => "changes",
            Self::Fetch { .. } => "git-fetch",
            Self::WorktreeBases { .. } => "worktree-bases",
            Self::Worktrees { .. } => "worktrees",
            Self::WorktreeCheck { deleting: true, .. } => "worktree-delete-check",
            Self::WorktreeCheck { .. } => "worktree-check",
            Self::WorktreeRestore { .. } => "worktree-restore",
            Self::UpdateDefault { .. } => "git-update-default",
            Self::BranchChanges { .. } => "branch-changes",
            Self::Diff { .. } | Self::CommitDiff { .. } | Self::BranchDiff { .. } => "diff",
            Self::Log { .. } => "git-log",
            Self::Git(_) => "git-action",
            Self::TurnChanges { .. } => "turn-changes",
            Self::CardDiff { .. } => "card-diff",
            Self::FilePreview { .. } => "file-preview",
            Self::SaveFile { .. } => "file-save",
            Self::ListDir { .. } => "file-tree",
            Self::SearchProject(_) => "project-search",
            Self::DocumentImages { .. } => "document-images",
        }
    }

    fn never_superseded(&self) -> bool {
        matches!(
            self,
            Self::SaveProject { .. }
                | Self::SaveProjectGroup { .. }
                | Self::RemoveProjectGroup { .. }
                | Self::LinkAction(_)
                | Self::PrLink { .. }
                | Self::AttachReference { .. }
                | Self::DetachReference { .. }
                | Self::SetReferenceNotify { .. }
                | Self::PrAction(_)
                | Self::PrSubmitReview(_)
                | Self::PrMerge(_)
                | Self::PrCreate(_)
                | Self::Git(_)
                | Self::WorktreeRestore { .. }
                | Self::UpdateDefault { .. }
                | Self::SaveFile { .. }
                | Self::SaveTicketAttachment { .. }
                | Self::TicketWrite(_)
                | Self::TicketDecision(_)
                | Self::ForgetNote { .. }
        )
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Fetch { .. } => Some(methods::GIT_FETCH),
            Self::WorktreeBases { .. } => Some(methods::WORKTREES_BASES),
            Self::Worktrees { .. } => Some(methods::WORKTREES_LIST),
            Self::WorktreeCheck { .. } => Some(methods::WORKTREES_CHECK),
            Self::WorktreeRestore { .. } => Some(methods::WORKTREES_RESTORE),
            Self::UpdateDefault { .. } => Some(methods::GIT_UPDATE_DEFAULT),
            Self::PrThreads(_) => Some(methods::PR_THREADS),
            Self::PrDetails(_) => Some(methods::PR_GET),
            Self::PrDiff(_) => Some(methods::PR_DIFF),
            Self::PrInbox { .. } => Some(methods::PR_INBOX),
            Self::PrSubmitReview(_) => Some(methods::PR_SUBMIT_REVIEW),
            Self::PrMerge(order) => Some(order.method()),
            Self::PrForBranch { .. } | Self::ReviewPrBranch { .. } => Some(methods::PR_FOR_BRANCH),
            Self::PrDraft { .. } | Self::PrWrite { .. } => Some(methods::PR_DRAFT),
            Self::PrCreate(_) => Some(methods::PR_CREATE),
            Self::PrLink { pr: Some(_), .. } => Some(methods::SESSIONS_LINK_PULL_REQUEST),
            Self::PrLink { pr: None, .. } => Some(methods::SESSIONS_UNLINK_PULL_REQUEST),
            Self::AttachReference { .. } => Some(methods::SESSIONS_ATTACH_REFERENCE),
            Self::DetachReference { .. } => Some(methods::SESSIONS_DETACH_REFERENCE),
            Self::SetReferenceNotify { .. } => Some(methods::SESSIONS_SET_REFERENCE_NOTIFY),
            Self::PrAction(PrAction::Reply { .. }) => Some(methods::PR_REPLY),
            Self::PrAction(PrAction::Comment { .. }) => Some(methods::PR_COMMENT),
            Self::PrAction(PrAction::Resolve { .. }) => Some(methods::PR_RESOLVE),
            Self::PrDetect { .. } => Some(methods::PR_DETECT),
            Self::SearchProject(_) => Some(methods::SEARCH_PROJECT),
            Self::PrProviders => Some(methods::PR_PROVIDERS),
            Self::PrSearch { .. } => Some(methods::PR_SEARCH),
            // A linked machine's own hub says whether it can.
            Self::FileSearch { host, .. } => host.is_none().then_some(methods::SEARCH_FILES),
            Self::TicketSearch { .. } => Some(methods::TICKETS_SEARCH),
            Self::TicketProviders | Self::GitServers => Some(methods::TICKETS_PROVIDERS),
            Self::ProjectMemory => Some(methods::MEMORY_LIST),
            Self::ForgetNote { .. } => Some(methods::MEMORY_FORGET),
            Self::TicketsMine => Some(methods::TICKETS_MINE),
            Self::Ticket { .. } => Some(methods::TICKETS_GET),
            Self::TicketMoves { .. } => Some(methods::TICKETS_TRANSITIONS),
            Self::TicketProjects { .. } => Some(methods::TICKETS_PROJECTS),
            Self::TicketTypes { .. } => Some(methods::TICKETS_ISSUE_TYPES),
            Self::TicketForm { .. } => Some(methods::TICKETS_CREATE_FIELDS),
            Self::TicketWrite(write) => Some(write.method()),
            Self::TicketProposals => Some(methods::TICKETS_PROPOSALS),
            Self::TicketDecision(decide) => Some(decide.method()),
            Self::TicketAttachment { .. } | Self::SaveTicketAttachment { .. } => {
                Some(methods::TICKETS_ATTACHMENT)
            }
            Self::ProjectGroups => Some(methods::PROJECT_GROUPS_LIST),
            Self::SaveProjectGroup { .. } => Some(methods::PROJECT_GROUPS_SAVE),
            Self::RemoveProjectGroup { .. } => Some(methods::PROJECT_GROUPS_REMOVE),
            _ => None,
        }
    }

    /// Each accepted touch keeps its own job. Jobs queue on the shared
    /// per-hub FIFO transaction lock; never cancel an acknowledged launch's
    /// recency update merely because another launch used the same slot.
    fn queued(&self) -> bool {
        matches!(self, Self::TouchProject { .. })
    }

    /// Every touch settles its own receipt.
    fn settles_out_of_order(&self) -> bool {
        matches!(self, Self::TouchProject { .. })
    }

    fn keeps(&self, before: &Self, before_failed: bool) -> bool {
        match (self, before) {
            // Re-checking the same folder keeps the last answer up (the New
            // Agent form asks on every open) instead of blanking it.
            (Self::InspectProject { path }, Self::InspectProject { path: was }) => {
                path == was && !before_failed
            }
            // Another base of the same folder: the branches on offer stay.
            (Self::WorktreeBases { cwd, .. }, Self::WorktreeBases { cwd: was, .. }) => {
                cwd == was && !before_failed
            }
            // The menu narrows what it shows as the name is typed.
            (
                Self::FileSearch { host, cwd, .. },
                Self::FileSearch {
                    host: on, cwd: was, ..
                },
            ) => host == on && cwd == was && !before_failed,
            // Looking again keeps what was found.
            (Self::Worktrees { cwd }, Self::Worktrees { cwd: was })
            | (Self::WorktreeCheck { cwd, .. }, Self::WorktreeCheck { cwd: was, .. }) => {
                cwd == was && !before_failed
            }
            // A refresh of the same pull request keeps it on screen.
            (Self::PrThreads(pr), Self::PrThreads(was))
            | (Self::PrDetails(pr), Self::PrDetails(was))
            | (Self::PrDiff(pr), Self::PrDiff(was)) => pr.url == was.url,
            // Review re-reads these when the branch moves; the last answer
            // stays up for the same folder until the new one lands.
            (Self::PrDraft { cwd }, Self::PrDraft { cwd: was })
            | (Self::ReviewPrBranch { cwd }, Self::ReviewPrBranch { cwd: was }) => {
                cwd == was && !before_failed
            }
            // A refresh keeps the list, and the same ticket, on screen.
            (Self::TicketsMine, Self::TicketsMine) => !before_failed,
            (Self::TicketProposals, Self::TicketProposals) => !before_failed,
            (Self::PrInbox { .. }, Self::PrInbox { .. }) => !before_failed,
            (Self::Ticket { key }, Self::Ticket { key: was }) => key == was && !before_failed,
            // Project links stay on screen while a re-read (a refresh, a link
            // change) is running.
            (Self::ProjectLinks, _) => !before_failed,
            // The diff being read stays on screen when the same one is asked
            // for again (a turn ended, a git action finished).
            _ => !before_failed && self.same_diff(before),
        }
    }
}

impl Request {
    /// Both ask for the same diff, so a reader keeps their place in it.
    pub fn same_diff(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Diff {
                    cwd, path, staged, ..
                },
                Self::Diff {
                    cwd: c,
                    path: p,
                    staged: s,
                    ..
                },
            ) => cwd == c && path == p && staged == s,
            // The merge base moves when the base is merged in: still the
            // same file being read.
            (
                Self::BranchDiff { cwd, path, .. },
                Self::BranchDiff {
                    cwd: c, path: p, ..
                },
            ) => cwd == c && path == p,
            (Self::CommitDiff { cwd, hash }, Self::CommitDiff { cwd: c, hash: h }) => {
                cwd == c && hash == h
            }
            _ => false,
        }
    }

    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Projects => {
                let mut revision = backend.project_write().await;
                let config = backend.call(methods::CONFIG_GET, json!({})).await?;
                Ok(project_snapshot(&config, &mut revision))
            }
            Self::SaveProject { path, change } => save_project(backend, path, change).await,
            Self::TouchProject { path, at } => {
                save_project(
                    backend,
                    path,
                    &crate::workspace::projects::Patch::Touch(*at),
                )
                .await
            }
            Self::InspectProject { path } => inspect_project(backend, path).await,
            Self::BrowseFolders { path } => {
                backend
                    .call(methods::FS_LIST_DIR, json!({"path":path}))
                    .await
            }
            Self::ProjectIcons { files } => {
                let mut icons = serde_json::Map::new();
                for file in files.iter().take(16) {
                    let icon = match backend
                        .call(methods::UI_ASSET, json!({"file":file,"kind":"icon"}))
                        .await
                    {
                        Ok(value) => tokio::task::spawn_blocking(move || project_icon(&value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    icons.insert(
                        file.clone(),
                        icon.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(icons))
            }
            Self::ProjectGroups => backend.call(methods::PROJECT_GROUPS_LIST, json!({})).await,
            Self::SaveProjectGroup { params } => {
                let saved = backend
                    .call(methods::PROJECT_GROUPS_SAVE, params.clone())
                    .await?;
                let mut list = backend
                    .call(methods::PROJECT_GROUPS_LIST, json!({}))
                    .await?;
                list["saved"] = saved_group_id(&saved);
                Ok(list)
            }
            Self::RemoveProjectGroup { id, revision } => {
                backend
                    .call(
                        methods::PROJECT_GROUPS_REMOVE,
                        json!({"id":id,"revision":revision}),
                    )
                    .await?;
                backend.call(methods::PROJECT_GROUPS_LIST, json!({})).await
            }
            Self::ProjectLinks => Ok(backend.project_links_snapshot().await),
            Self::LinkAction(action) => {
                let links = match action {
                    LinkAction::Set {
                        local_path,
                        peer,
                        peer_path,
                    } => {
                        ensure!(
                            crate::launch::absolute_directory(peer_path),
                            "Choose a full folder path on {peer}."
                        );
                        backend
                            .project_set_link(local_path, peer, peer_path)
                            .await?
                    }
                    LinkAction::Remove { local_path, peer } => {
                        backend.project_remove_link(local_path, peer).await?
                    }
                };
                ensure!(
                    crate::workspace::project_links::parse_links(&links).is_some(),
                    "The hub saved the link but did not list the links."
                );
                Ok(links)
            }
            Self::PrThreads(pr) => {
                backend
                    .call(methods::PR_THREADS, pr.params(json!({})))
                    .await
            }
            Self::PrDetails(pr) => backend.call(methods::PR_GET, pr.params(json!({}))).await,
            Self::PrDiff(pr) => backend.call(methods::PR_DIFF, pr.params(json!({}))).await,
            Self::PrForBranch { cwd } | Self::ReviewPrBranch { cwd } => {
                backend
                    .call(methods::PR_FOR_BRANCH, json!({"cwd":cwd}))
                    .await
            }
            Self::PrInbox { projects } => {
                backend
                    .call(methods::PR_INBOX, json!({"projects":projects}))
                    .await
            }
            // Nothing is sent, so no answer is only a question to ask again.
            Self::PrSubmitReview(review) if review.check => {
                backend
                    .call(methods::PR_SUBMIT_REVIEW, review.params())
                    .await
            }
            Self::PrSubmitReview(review) => {
                backend
                    .send_as_user(methods::PR_SUBMIT_REVIEW, review.params())
                    .await
            }
            Self::PrMerge(order) => backend.send_as_user(order.method(), order.params()).await,
            Self::PrDraft { cwd } => backend.call(methods::PR_DRAFT, json!({"cwd":cwd})).await,
            Self::PrWrite { cwd, base } => {
                let mut params = json!({"cwd":cwd,"generate":true});
                if let Some(base) = base {
                    params["base"] = json!(base);
                }
                backend.call(methods::PR_DRAFT, params).await
            }
            Self::PrCreate(create) => backend.create_pull_request(create.params()).await,
            Self::PrLink { session, pr } => match pr {
                Some(pr) => {
                    let value = backend
                        .call(
                            methods::SESSIONS_LINK_PULL_REQUEST,
                            pr.params(json!({"sessionId":session})),
                        )
                        .await?;
                    Ack::parse(&value).check("The hub did not link the pull request")?;
                    Ok(value)
                }
                None => {
                    backend
                        .call(
                            methods::SESSIONS_UNLINK_PULL_REQUEST,
                            json!({"sessionId":session}),
                        )
                        .await
                }
            },
            Self::AttachReference { session, attach } => {
                let value = backend
                    .call(methods::SESSIONS_ATTACH_REFERENCE, attach.params(session))
                    .await?;
                Ack::parse(&value).check("The hub did not attach it")?;
                Ok(value)
            }
            Self::DetachReference { session, kind, key } => {
                let value = backend
                    .call(
                        methods::SESSIONS_DETACH_REFERENCE,
                        json!({"sessionId":session,"kind":kind.wire(),"key":key}),
                    )
                    .await?;
                Ack::parse(&value).check("The hub did not remove it")?;
                Ok(value)
            }
            Self::SetReferenceNotify {
                session,
                key,
                notify,
            } => {
                let value = backend
                    .call(
                        methods::SESSIONS_SET_REFERENCE_NOTIFY,
                        json!({"sessionId":session,"key":key,"notify":notify}),
                    )
                    .await?;
                Ack::parse(&value).check("The hub did not change it")?;
                Ok(value)
            }
            Self::PrAction(action) => {
                let (method, params) = match action {
                    PrAction::Reply { thread, body, .. } => {
                        (methods::PR_REPLY, json!({"threadId":thread,"body":body}))
                    }
                    PrAction::Comment { body, .. } => (methods::PR_COMMENT, json!({"body":body})),
                    PrAction::Resolve {
                        thread, resolved, ..
                    } => (
                        methods::PR_RESOLVE,
                        json!({"threadId":thread,"resolved":resolved}),
                    ),
                };
                let pr = action.target();
                backend.call(method, pr.params(params)).await?;
                backend
                    .call(methods::PR_THREADS, pr.params(json!({})))
                    .await
            }
            Self::PrDetect { cwd } => backend.call(methods::PR_DETECT, json!({"cwd":cwd})).await,
            Self::PrProviders => backend.call(methods::PR_PROVIDERS, json!({})).await,
            Self::PrSearch { cwd, query } => {
                backend
                    .call(
                        methods::PR_SEARCH,
                        json!({"cwd":cwd,"query":query,"limit":8}),
                    )
                    .await
            }
            Self::FileSearch {
                host, cwd, query, ..
            } => {
                let method = match host {
                    Some(host) => format!("hub:{host}/{}", methods::SEARCH_FILES),
                    None => methods::SEARCH_FILES.to_owned(),
                };
                let limit = crate::workspace::file_mentions::MENU_FILES;
                backend
                    .call(&method, json!({"cwd":cwd,"query":query,"limit":limit}))
                    .await
            }
            Self::TicketSearch { query } => {
                backend
                    .call(methods::TICKETS_SEARCH, json!({"query":query,"limit":8}))
                    .await
            }
            Self::TicketProviders => backend.call(methods::TICKETS_PROVIDERS, json!({})).await,
            Self::GitServers => {
                backend
                    .call(methods::TICKETS_PROVIDERS, json!({"servers": true}))
                    .await
            }
            Self::ProjectMemory => backend.call(methods::MEMORY_LIST, json!({})).await,
            Self::ForgetNote { id } => {
                backend
                    .call(methods::MEMORY_FORGET, json!({"id": id}))
                    .await?;
                backend.call(methods::MEMORY_LIST, json!({})).await
            }
            Self::TicketsMine => {
                backend
                    .call(methods::TICKETS_MINE, json!({"limit":100}))
                    .await
            }
            Self::Ticket { key } => backend.call(methods::TICKETS_GET, json!({"key":key})).await,
            Self::TicketMoves { key } => {
                backend
                    .call(methods::TICKETS_TRANSITIONS, json!({"key":key}))
                    .await
            }
            Self::TicketProjects { query } => {
                backend
                    .call(methods::TICKETS_PROJECTS, json!({"query":query}))
                    .await
            }
            Self::TicketTypes { project } => {
                backend
                    .call(methods::TICKETS_ISSUE_TYPES, json!({"project":project}))
                    .await
            }
            Self::TicketForm {
                project,
                issue_type,
            } => {
                backend
                    .call(
                        methods::TICKETS_CREATE_FIELDS,
                        json!({"project":project,"issueType":issue_type}),
                    )
                    .await
            }
            Self::TicketWrite(write) => backend.call(write.method(), write.params()).await,
            Self::TicketProposals => backend.call(methods::TICKETS_PROPOSALS, json!({})).await,
            Self::TicketDecision(decide) => backend.call(decide.method(), decide.params()).await,
            Self::TicketProposalForm(change) => proposal_form(backend, change).await,
            Self::TicketAttachment { id } => {
                let reply = backend
                    .call(methods::TICKETS_ATTACHMENT, json!({"id":id}))
                    .await?;
                tokio::task::spawn_blocking(move || crate::workspace::tickets::prepare(&reply))
                    .await
                    .unwrap_or_else(|e| Err(e.into()))
            }
            Self::SaveTicketAttachment { id } => {
                let dir = crate::workspace::tickets::downloads_dir()
                    .ok_or_else(|| anyhow::anyhow!("This computer has no downloads folder"))?;
                let reply = backend
                    .call(methods::TICKETS_ATTACHMENT, json!({"id":id}))
                    .await?;
                tokio::task::spawn_blocking(move || crate::workspace::tickets::save(&reply, &dir))
                    .await
                    .unwrap_or_else(|e| Err(e.into()))
            }
            Self::Changes { cwd } => backend.call(methods::GIT_STATUS, json!({"cwd":cwd})).await,
            Self::Fetch { cwd, refresh } => {
                backend
                    .call(methods::GIT_FETCH, json!({"cwd":cwd,"refresh":refresh}))
                    .await
            }
            Self::WorktreeBases { cwd, base } => {
                let mut params = json!({"cwd":cwd});
                if let Some(base) = base {
                    params["base"] = json!(base);
                }
                backend.call(methods::WORKTREES_BASES, params).await
            }
            Self::Worktrees { cwd } => {
                backend
                    .call(methods::WORKTREES_LIST, json!({"cwd":cwd}))
                    .await
            }
            Self::WorktreeCheck { cwd, project, .. } => {
                let params = json!({"cwd":cwd,"project":project});
                backend.call(methods::WORKTREES_CHECK, params).await
            }
            Self::WorktreeRestore { cwd, path, branch } => {
                let params = json!({"cwd":cwd,"path":path,"branch":branch});
                backend.call(methods::WORKTREES_RESTORE, params).await
            }
            Self::UpdateDefault { cwd } => {
                backend
                    .call(methods::GIT_UPDATE_DEFAULT, json!({"cwd":cwd}))
                    .await
            }
            Self::Diff {
                cwd,
                path,
                old_path,
                staged,
                untracked,
            } => {
                let mut params =
                    json!({"cwd":cwd,"path":path,"staged":staged,"untracked":untracked});
                if let Some(old) = old_path {
                    params["oldPath"] = json!(old);
                }
                backend.call(methods::GIT_DIFF, params).await
            }
            Self::Log { cwd } => {
                let value = backend
                    .call(methods::GIT_LOG, json!({"cwd":cwd,"limit":50}))
                    .await?;
                ensure!(lists(&value, "commits"), "The hub returned no commits.");
                Ok(value)
            }
            Self::BranchChanges { cwd, base } => {
                let mut params = json!({"cwd":cwd});
                if let Some(base) = base {
                    params["base"] = json!(base);
                }
                backend.call(methods::GIT_BRANCH_CHANGES, params).await
            }
            Self::BranchDiff {
                cwd,
                commit,
                path,
                old_path,
                untracked,
            } => {
                let mut params =
                    json!({"cwd":cwd,"commit":commit,"path":path,"untracked":untracked});
                if let Some(old) = old_path {
                    params["oldPath"] = json!(old);
                }
                backend.call(methods::GIT_BRANCH_DIFF, params).await
            }
            Self::CommitDiff { cwd, hash } => {
                backend
                    .call(methods::GIT_COMMIT_DIFF, json!({"cwd":cwd,"hash":hash}))
                    .await
            }
            Self::Git(action) => {
                let (method, params) = match action {
                    GitAction::Stage { cwd, path } => (
                        methods::GIT_STAGE,
                        json!({"cwd":cwd,"path":path.as_deref().unwrap_or("")}),
                    ),
                    GitAction::Unstage { cwd, path } => (
                        methods::GIT_UNSTAGE,
                        json!({"cwd":cwd,"path":path.as_deref().unwrap_or("")}),
                    ),
                    GitAction::Commit {
                        cwd,
                        message,
                        allow_markers,
                    } => {
                        ensure!(!message.trim().is_empty(), "Write a commit message first.");
                        let mut params = json!({"cwd":cwd,"message":message});
                        if *allow_markers {
                            params["allowMarkers"] = json!(true);
                        }
                        (methods::GIT_COMMIT, params)
                    }
                    GitAction::Push { cwd } => (methods::GIT_PUSH, json!({"cwd":cwd})),
                    GitAction::Pull { cwd } => (methods::GIT_PULL, json!({"cwd":cwd})),
                    GitAction::Init { cwd } => (methods::GIT_INIT, json!({"cwd":cwd})),
                    GitAction::Discard { cwd, path } => {
                        ensure!(!path.is_empty(), "Choose a file to discard.");
                        (methods::GIT_DISCARD, json!({"cwd":cwd,"path":path}))
                    }
                    GitAction::Lines {
                        cwd,
                        path,
                        old_path,
                        action,
                        diff,
                        lines,
                    } => {
                        let mut params = json!({"cwd":cwd,"path":path,"action":action.as_str(),
                            "diff":diff.text,"lines":lines});
                        if let Some(old) = old_path {
                            params["oldPath"] = json!(old);
                        }
                        (methods::GIT_APPLY_LINES, params)
                    }
                    GitAction::UndoDiscard { cwd, path, undo } => (
                        methods::GIT_UNDO_DISCARD,
                        json!({"cwd":cwd,"path":path,"undo":undo}),
                    ),
                };
                let value = backend.call(method, params).await?;
                Ack::parse(&value).check("The hub did not apply the git change.")?;
                Ok(value)
            }
            Self::TurnChanges { cwd, .. } => {
                let (status, staged, unstaged) = tokio::join!(
                    backend.call(methods::GIT_STATUS, json!({"cwd":cwd})),
                    backend.call(methods::GIT_NUMSTAT, json!({"cwd":cwd,"staged":true})),
                    backend.call(methods::GIT_NUMSTAT, json!({"cwd":cwd,"staged":false}))
                );
                Ok(json!({"status":status?,"staged":staged?,"unstaged":unstaged?}))
            }
            Self::CardDiff { session, path } => {
                backend
                    .call(
                        methods::UI_HTML_CARD_DIFF,
                        json!({"ownerId":session,"target":path}),
                    )
                    .await
            }
            Self::FilePreview { target, .. } => {
                let fail = |e: anyhow::Error| {
                    anyhow::anyhow!(crate::conversation::links::read_error(
                        target,
                        &e.to_string()
                    ))
                };
                match target.kind {
                    crate::conversation::links::FileKind::Text => {
                        let value = backend
                            .call(methods::FS_READ, json!({"path":target.path}))
                            .await
                            .map_err(fail)?;
                        let contents = FileWrite::parse(&value)
                            .contents
                            .ok_or_else(|| anyhow::anyhow!("The hub returned no file contents."))?;
                        crate::conversation::links::check_text(&contents)?;
                        Ok(value)
                    }
                    crate::conversation::links::FileKind::Image => {
                        let value = backend
                            .call(methods::FS_READ_IMAGE, json!({"path":target.path}))
                            .await
                            .map_err(fail)?;
                        tokio::task::spawn_blocking(move || full_image(value))
                            .await?
                            .map_err(fail)
                    }
                }
            }
            Self::SaveFile {
                path,
                contents,
                base,
                force,
                ..
            } => save_file(backend, path, contents, base, *force).await,
            Self::ListDir {
                path,
                include_ignored,
            } => {
                let value = backend
                    .call(
                        methods::FS_LIST_ENTRIES,
                        json!({"path":path,"includeIgnored":include_ignored,"markTracked":true}),
                    )
                    .await?;
                ensure!(
                    lists(&value, "entries"),
                    "The hub returned no directory entries."
                );
                Ok(value)
            }
            Self::SearchProject(query) => {
                let value = backend
                    .call(methods::SEARCH_PROJECT, query.params())
                    .await?;
                ensure!(
                    lists(&value, "results"),
                    "The hub returned no search results."
                );
                Ok(value)
            }
            Self::DocumentImages { paths } => {
                let mut pictures = serde_json::Map::new();
                for path in paths.iter().take(crate::conversation::document::MAX_IMAGES) {
                    let picture = backend
                        .call(methods::FS_READ_IMAGE, json!({"path":path}))
                        .await;
                    let picture = match picture {
                        Ok(value) => tokio::task::spawn_blocking(move || document_picture(value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    pictures.insert(
                        path.clone(),
                        picture.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(pictures))
            }
        }
    }
}

/// Fold a finished Workspace request into the slice: hold the newest
/// project registry a read or write returned, keep a receipt for each launch
/// touch, and report a link change.
pub fn apply(
    request: &Request,
    settled: &Settled<'_>,
    state: &mut WorkspaceState,
) -> Option<FollowUp> {
    if let Request::TouchProject { path, at } = request {
        state.touch_receipts.push_back(ProjectTouchReceipt {
            number: settled.number,
            path: path.clone(),
            at: *at,
            error: settled.error.map(str::to_owned),
        });
        if state.touch_receipts.len() > 128 {
            state.touch_receipts.pop_front();
        }
    }
    if !settled.ok() {
        return None;
    }
    match request {
        Request::Projects | Request::SaveProject { .. } | Request::TouchProject { .. } => {
            state.adopt_registry(crate::wire::dto::workspace::registry(settled.reply));
            None
        }
        // A saved or removed link changes what the matrix resolves.
        Request::LinkAction(_) => Some(FollowUp::LinksChanged),
        _ => None,
    }
}

/// The fields a proposed change takes, in the shape of a create form.
async fn proposal_form(
    backend: &Backend,
    change: &crate::workspace::ticket_proposals::Change,
) -> Result<Value> {
    use crate::workspace::ticket_proposals::Change;
    match change {
        Change::Comment { .. } => Ok(json!({"fields": []})),
        Change::Move { key, id, .. } => {
            let moves = backend
                .call(methods::TICKETS_TRANSITIONS, json!({"key": key}))
                .await?;
            let chosen = moves["transitions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == id.as_str())
                .ok_or_else(|| anyhow::anyhow!("{key} can no longer make that move"))?;
            Ok(json!({"fields": chosen["fields"]}))
        }
        Change::Create {
            project,
            issue_type,
            ..
        } => {
            backend
                .call(
                    methods::TICKETS_CREATE_FIELDS,
                    json!({"project": project, "issueType": issue_type}),
                )
                .await
        }
    }
}

/// Local projection metadata only, never sent to config.save. Allocate while
/// holding the hub transaction guard, before another read/write can begin.
fn project_snapshot(config: &Value, revision: &mut u64) -> Value {
    *revision += 1;
    let mut snapshot = crate::workspace::projects::registry(config);
    snapshot["revision"] = json!(*revision);
    snapshot
}

/// Read, patch and write back the shared registry, then confirm the hub kept
/// the change: `config.save` answers a skipped write with the old config.
/// The whole round holds the hub's project-write lock, so a pin and a launch
/// touch (separate request keys, separate receipts) cannot both read the same
/// map and have the later wholesale save erase the earlier change.
async fn save_project(
    backend: &Backend,
    path: &str,
    change: &crate::workspace::projects::Patch,
) -> Result<Value> {
    // A new icon URL is fetched by the hub (ui.downloadProjectIcon:
    // http(s) only, image types only, 2 MiB, content-addressed) BEFORE the
    // registry transaction, so a slow host never holds the write lock and a
    // failed download saves nothing rather than a half-applied identity.
    let change = &with_icon(backend, change).await?;
    let mut revision = backend.project_write().await;
    let current = backend.call(methods::CONFIG_GET, json!({})).await?;
    let partial = crate::workspace::projects::patch(&current, path, change)?;
    let saved = backend.call(methods::CONFIG_SAVE, partial).await?;
    crate::workspace::projects::verify(&saved, path, change)?;
    Ok(project_snapshot(&saved, &mut revision))
}

/// `change` with a new icon URL downloaded by the hub.
async fn with_icon(
    backend: &Backend,
    change: &crate::workspace::projects::Patch,
) -> Result<crate::workspace::projects::Patch> {
    use crate::workspace::projects::Patch;
    let identity = match change {
        Patch::Identity(identity) => identity,
        Patch::Settings(changes) => {
            let mut done = Vec::new();
            for change in changes {
                done.push(Box::pin(with_icon(backend, change)).await?);
            }
            return Ok(Patch::Settings(done));
        }
        other => return Ok(other.clone()),
    };
    let mut identity = identity.normalized()?;
    if !identity.favicon.is_empty() && identity.icon_file.is_empty() {
        let stored = backend
            .call(
                methods::UI_DOWNLOAD_PROJECT_ICON,
                json!({"url":identity.favicon}),
            )
            .await
            .map_err(|e| anyhow::anyhow!("Couldn't download the icon: {e}"))?;
        let ack = Ack::parse(&stored);
        ensure!(
            !ack.refused(),
            "Couldn't download the icon: {}",
            ack.error().unwrap_or("refused")
        );
        identity.icon_file = StoredIcon::parse(&stored)
            .file
            .ok_or_else(|| anyhow::anyhow!("The hub stored no icon file"))?;
        identity = identity.normalized()?;
    }
    Ok(Patch::Identity(identity))
}

/// Compare and write under the owning host's file lock. The distinct method
/// makes old hubs fail safely instead of ignoring a new conditional parameter.
async fn save_file(
    backend: &Backend,
    path: &str,
    contents: &str,
    base: &str,
    force: bool,
) -> Result<Value> {
    ensure!(
        contents.len() <= crate::conversation::links::MAX_EDITABLE_BYTES,
        "This file is {}; the editor saves files up to {}.",
        crate::conversation::links::size(contents.len() as u64),
        crate::conversation::links::size(crate::conversation::links::MAX_EDITABLE_BYTES as u64)
    );
    let saved = backend
        .call(
            methods::FS_COMPARE_WRITE,
            json!({
                "path":path,"contents":contents,"expected":base,"force":force
            }),
        )
        .await?;
    let write = FileWrite::parse(&saved);
    if write.saved == Some(true) {
        ensure!(
            write.contents.as_deref() == Some(contents),
            "The hub returned an invalid save acknowledgement."
        );
        let readback = backend.call(methods::FS_READ, json!({"path":path})).await?;
        ensure!(
            FileWrite::parse(&readback).contents.as_deref() == Some(contents),
            "The file changed again after saving. Reload to see the current contents."
        );
    } else {
        ensure!(
            write.saved == Some(false) && write.conflict.is_some(),
            "The hub does not support guarded editor saves. Update the hub and try again."
        );
    }
    Ok(saved)
}

/// `exists` comes from listing the folder; `git` from `git.status`, whose
/// failure on an existing folder is reported, not treated as a missing one.
async fn inspect_project(backend: &Backend, path: &str) -> Result<Value> {
    if let Err(error) = backend
        .call(methods::FS_LIST_DIR, json!({"path":path}))
        .await
    {
        return Ok(json!({"path":path,"exists":false,"error":error.to_string()}));
    }
    Ok(
        match backend.call(methods::GIT_STATUS, json!({"cwd":path})).await {
            Ok(status) => {
                let (branch, changes) = status_summary(&status);
                // Named and null before the first commit; an older hub does
                // not name it.
                let unborn = status.get("head").is_some_and(Value::is_null);
                json!({"path":path,"exists":true,"git":{"branch":branch,"changes":changes,
                    "behind":status["behind"],"unborn":unborn}})
            }
            Err(error) => json!({"path":path,"exists":true,"gitError":error.to_string()}),
        },
    )
}
