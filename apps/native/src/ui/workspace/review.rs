//! Review changes: a Git-style diff with the repository on the right.
//! The right-hand panel, which can be hidden, shows everything the branch
//! changes (`branch.rs`), the uncommitted files (status from `git.status`),
//! the whole project tree, or recent commits. Changed
//! files are staged, unstaged, committed and pushed from it; choosing one
//! shows its diff, choosing a commit shows its patch, and choosing any file in
//! the tree opens it in the editor. Every read and write runs on the hub
//! (`git.*`, `fs.*`), and paths are joined under the repository root the hub
//! reports, never outside it. Lines of a diff take comments for the session's
//! agent (`comments.rs`).
//!
//! A linked machine's session is reviewed on that machine: its folder is a
//! place there (`topology::federation::place`), read over the link. Nothing
//! that changes it is offered.
mod branch;
mod comment_cards;
mod comment_form;
pub(in crate::ui) mod comment_list;
mod comments;
mod create_pr;
pub(in crate::ui) mod gutter;
mod stage_lines;
pub(in crate::ui) mod watch;
pub(in crate::ui) use branch::{BASE_MENU_WIDTH, BaseInput, base_menu_row};
pub(in crate::ui) use comments::counted;
#[cfg(test)]
pub(in crate::ui) use create_pr::{LOOKUP_EVERY, PrOffer};

use super::*;
use crate::ui::workspace::diff_pick;
use gpui::{AnyElement, KeyDownEvent, ListHorizontalSizingBehavior, StyledText};
use gpui_component::Sizable;
use std::collections::BTreeSet;
use wks_native::{
    conversation::diff::{self, Kind},
    conversation::links,
    requests::Slot,
    requests::WorkspaceRequest,
    topology::federation as fed,
    workspace::asks,
    workspace::git::{AgainstDefault, Conflict, DiffText, GitStatus},
    workspace::line_comments::View as MadeOn,
    workspace::requests::GitAction,
};

pub(in crate::ui) const COMMENT_ICON: &str = "lucide/message-square.svg";
const EXPLORER_WIDTH: f32 = 300.;
/// One diff line's height (shared with the chat's turn diffs).
pub(in crate::ui) const ROW_HEIGHT: f32 = 20.;
const CHANGE_ROW_HEIGHT: f32 = 36.;
const COMMIT_ROW_HEIGHT: f32 = 40.;

/// What the right-hand panel lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum Mode {
    Branch,
    #[default]
    Changed,
    Files,
    Commits,
}

#[derive(Default)]
pub(in crate::ui) struct ReviewUi {
    pub mode: Mode,
    pub expanded: BTreeSet<String>,
    /// The Files tree leaves out what git does not track.
    pub hide_untracked: bool,
    /// Repository-relative path whose diff is shown.
    pub selected: Option<String>,
    /// Hash of the commit whose patch is shown under Commits.
    pub commit: Option<String>,
    /// The file whose Discard was clicked once; the second click discards.
    pub confirm_discard: Option<String>,
    /// Create pull request: what was asked, and the form.
    pub pr: create_pr::PrUi,
    /// The Branch view: its base, files and where Changes opens.
    pub branch: branch::BranchUi,
    /// Comments on diff lines.
    pub comments: comments::CommentsUi,
    /// Discards to take back, and whether the hub can change lines.
    pub lines: stage_lines::LinesUi,
    watch: watch::Watch,
    /// The `changes` state already used to pick a first file.
    seen: u64,
    /// The last `git-action` answer acted on.
    action_seen: u64,
    /// The last `git-fetch` answer acted on.
    fetch_seen: u64,
    /// Each folder's commit message.
    messages: super::drafts::Drafts,
    /// The last status the hub answered, parsed once. A refresh keeps showing
    /// it (for the same folder) until the new answer lands, so the list never
    /// blanks and nothing is re-parsed per frame.
    status: Option<Status>,
    /// The diff and appearance it was parsed and colored for.
    parsed: Option<(Arc<DiffText>, Appearance, ParsedDiff)>,
    /// Syntax-coloring the parsed diff off the UI thread.
    coloring: Option<gpui::Task<()>>,
    pub scroll: gpui::UniformListScrollHandle,
    list_scroll: gpui::UniformListScrollHandle,
}

#[derive(PartialEq)]
struct Status {
    cwd: String,
    root: String,
    branch: Option<String>,
    upstream: Option<String>,
    ahead: u64,
    behind: u64,
    head: Option<String>,
    /// How it stands against the default branch, unless it is that.
    base: Option<AgainstDefault>,
    changes: Arc<Vec<Change>>,
    /// Reading it again has failed since.
    unread: bool,
}

/// One row of `git status`, with its paths resolved.
#[derive(Clone, Debug, PartialEq)]
struct Change {
    path: String,
    old_path: Option<String>,
    absolute: Option<String>,
    staged: String,
    unstaged: String,
    letter: char,
    conflict: Option<Conflict>,
}

/// A line of the change list.
#[derive(Clone, Copy)]
enum Listed {
    Heading(&'static str),
    Change(usize),
}

/// The files in conflict come first, under a heading of their own.
fn listed(changes: &[Change]) -> Vec<Listed> {
    let conflicts = changes.iter().filter(|c| c.conflict.is_some()).count();
    let rows = (0..changes.len()).map(Listed::Change);
    if conflicts == 0 {
        return rows.collect();
    }
    let mut list = vec![Listed::Heading("Conflicts")];
    list.extend(rows);
    if conflicts < changes.len() {
        list.insert(conflicts + 1, Listed::Heading("Other changes"));
    }
    list
}

/// Why nothing can be committed yet, when a conflict is why.
fn conflict_reason(changes: &[Change]) -> Option<String> {
    let open = changes.iter().filter(|c| c.conflict.is_some()).count();
    let marked = changes
        .iter()
        .filter(|c| c.conflict == Some(Conflict::Markers))
        .count();
    match (open, marked) {
        (0, _) => None,
        (1, 1) => Some("Can’t commit: 1 file still has conflict markers.".into()),
        (_, n) if n > 1 => Some(format!(
            "Can’t commit: {n} files still have conflict markers."
        )),
        (1, _) => Some("Can’t commit: stage the file in conflict once it is resolved.".into()),
        (n, _) => Some(format!(
            "Can’t commit: stage the {n} files in conflict once they are resolved."
        )),
    }
}

impl Change {
    fn untracked(&self) -> bool {
        self.letter == '?'
    }
    fn has_unstaged(&self) -> bool {
        self.untracked() || !self.unstaged.trim().is_empty()
    }
    /// Git gives a file in conflict a letter in both columns, and has
    /// neither side of it.
    fn has_staged(&self) -> bool {
        !self.untracked() && self.conflict.is_none() && !self.staged.trim().is_empty()
    }
    fn staged_in_part(&self) -> bool {
        self.has_staged() && self.has_unstaged()
    }
}

fn review_changes_of(status: &GitStatus, root: &str) -> Vec<Change> {
    let mut changes: Vec<Change> = status
        .files
        .iter()
        .map(|file| Change {
            absolute: links::join_within(root, &file.path),
            letter: diff::status_letter(&file.staged, &file.unstaged),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            staged: file.staged.clone(),
            unstaged: file.unstaged.clone(),
            conflict: file.conflict,
        })
        .collect();
    changes.sort_by_key(|change| change.conflict.is_none());
    changes
}

/// A diff slot's state, copied out of the view.
type DiffSlot = Slot<DiffText, WorkspaceRequest>;

impl Workspace {
    /// The project being reviewed and the root its status paths hang from.
    fn review_paths(&self) -> Option<(String, String)> {
        let state = &self.view.workspace.changes;
        let cwd = match &state.request {
            Some(WorkspaceRequest::Changes { cwd }) => Some(cwd.to_string()),
            _ => None,
        }
        .or_else(|| self.selected_session().map(|s| s.folder()))?;
        // Older hubs do not report the work-tree root; the cwd then is it.
        let root = state
            .value
            .as_deref()
            .and_then(|s| s.root.clone())
            .or_else(|| self.review_status_for(&cwd).map(|s| s.root.clone()))
            .unwrap_or_else(|| cwd.clone());
        Some((cwd, root))
    }

    /// The linked machine the reviewed folder is on: only read from here.
    pub(super) fn review_elsewhere(&self) -> Option<String> {
        let (cwd, _) = self.review_paths()?;
        fed::machine_of(&cwd).map(str::to_owned)
    }

    fn review_status_for(&self, cwd: &str) -> Option<&Status> {
        self.review.status.as_ref().filter(|s| s.cwd == cwd)
    }

    fn review_status(&self) -> Option<&Status> {
        let (cwd, _) = self.review_paths()?;
        self.review_status_for(&cwd)
    }

    fn review_changes(&self) -> Arc<Vec<Change>> {
        self.review_status()
            .map(|s| s.changes.clone())
            .unwrap_or_default()
    }

    fn git_busy(&self) -> bool {
        self.view.loading("git-action")
    }

    fn git_action(&mut self, action: GitAction, cx: &mut Context<Self>) {
        if self.git_busy() || fed::machine_of(action.cwd()).is_some() {
            return;
        }
        self.request(WorkspaceRequest::Git(action), cx);
    }

    fn commit_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        let message = self
            .extras
            .commit_message
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if message.is_empty() {
            self.extras.notice = "Write a commit message first.".into();
            self.extras
                .commit_message
                .update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        if let Some(reason) = conflict_reason(&self.review_changes()) {
            self.extras.notice = reason;
            cx.notify();
            return;
        }
        self.git_action(
            GitAction::Commit {
                cwd,
                message,
                allow_markers: false,
            },
            cx,
        );
    }

    /// The commit the hub refused for the conflict markers staged with it:
    /// some files are meant to hold them.
    fn refused_for_markers(&self) -> Option<GitAction> {
        let state = self.view.workspace.git_action.status()?;
        let refused = state
            .error
            .is_some_and(|error| error.contains("Conflict markers are still in"));
        match state.request {
            WorkspaceRequest::Git(GitAction::Commit { cwd, message, .. }) if refused => {
                Some(GitAction::Commit {
                    cwd: cwd.clone(),
                    message: message.clone(),
                    allow_markers: true,
                })
            }
            _ => None,
        }
    }

    /// Ask the session's agent to resolve what is in conflict.
    fn ask_to_resolve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self.review_changes();
        let open: Vec<&str> = changes
            .iter()
            .filter(|c| c.conflict.is_some())
            .map(|c| c.path.as_str())
            .collect();
        if !open.is_empty() {
            self.ask_agent(&asks::resolve_conflicts(&open), window, cx);
        }
    }

    /// Show `change`'s diff: the working tree when it has one, else staged.
    fn show_diff(&mut self, change: &Change, staged: Option<bool>, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        let staged = staged.unwrap_or(!change.has_unstaged());
        if self.review.selected.as_ref() != Some(&change.path) {
            self.review.confirm_discard = None;
        }
        self.review.selected = Some(change.path.clone());
        self.extras.notice.clear();
        self.read_diff(
            WorkspaceRequest::Diff {
                cwd,
                path: change.path.clone(),
                old_path: change.old_path.clone(),
                staged,
                untracked: change.untracked() && !staged,
            },
            cx,
        );
    }

    /// Ask for a diff. One that was not on screen starts at its top; the
    /// same one read again (a turn ended) stays where the reader is.
    fn read_diff(&mut self, request: WorkspaceRequest, cx: &mut Context<Self>) {
        if !self
            .view
            .workspace
            .diff
            .request
            .as_ref()
            .is_some_and(|shown| request.same_diff(shown))
        {
            self.review
                .scroll
                .scroll_to_item(0, gpui::ScrollStrategy::Top);
        }
        self.command(Command::Request(request.into()), cx);
    }

    /// Open Changes on the commit list with `hash`'s patch shown, as a
    /// clicked commit link does.
    pub(in crate::ui) fn open_commit(
        &mut self,
        hash: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_feature(Screen::Changes, window, cx);
        if self.screen != Screen::Changes {
            return;
        }
        self.review.commit = Some(hash.to_owned());
        self.review.branch.opening = None;
        if self.review.mode == Mode::Commits {
            if let Some((cwd, _)) = self.review_paths() {
                self.request(WorkspaceRequest::Log { cwd }, cx);
            }
            self.show_commit(hash, cx);
        } else {
            // Entering Commits reads the log and shows `review.commit`.
            self.set_review_mode(Mode::Commits, cx);
        }
        cx.notify();
    }

    fn show_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        self.review.commit = Some(hash.to_owned());
        self.extras.notice.clear();
        self.read_diff(
            WorkspaceRequest::CommitDiff {
                cwd,
                hash: hash.to_owned(),
            },
            cx,
        );
    }

    #[cfg(test)]
    pub(in crate::ui) fn open_commit_for_tests(&mut self, hash: &str, cx: &mut Context<Self>) {
        self.set_review_mode(Mode::Commits, cx);
        self.show_commit(hash, cx);
    }

    fn set_review_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        // Changes had not settled which view it opens on.
        let opening = self.review.branch.opening.take().is_some();
        if self.review.mode == mode && !opening {
            return;
        }
        let was_elsewhere = opening || matches!(self.review.mode, Mode::Commits | Mode::Branch);
        self.review.mode = mode;
        let Some((cwd, root)) = self.review_paths() else {
            cx.notify();
            return;
        };
        match mode {
            Mode::Files => {
                self.explore(&root, cx);
                self.reread_explorer(&root, cx);
            }
            Mode::Commits => {
                self.request(WorkspaceRequest::Log { cwd }, cx);
                if let Some(hash) = self.review.commit.clone() {
                    self.show_commit(&hash, cx);
                }
            }
            Mode::Branch => self.show_branch_file(None, cx),
            Mode::Changed => {}
        }
        // The diff slot held a commit's or the branch's; put the change back.
        if was_elsewhere && matches!(mode, Mode::Changed | Mode::Files) {
            let changes = self.review_changes();
            let keep = self
                .review
                .selected
                .as_ref()
                .and_then(|s| changes.iter().find(|c| &c.path == s))
                .or_else(|| changes.first())
                .cloned();
            match keep {
                Some(change) => self.show_diff(&change, None, cx),
                None => self.review.selected = None,
            }
        }
        cx.notify();
    }

    /// The session `path` is opened for: the selected one, unless Review
    /// shows a folder of another machine than that session's. Then none for a
    /// file here, and any session there for one there.
    fn file_owner(&self, path: &str) -> String {
        let selected = self
            .view
            .sessions
            .selected
            .as_ref()
            .map_or("", |s| s.as_str());
        let others = self.view.sessions.roster.iter().map(|s| s.id.as_str());
        [selected, ""]
            .into_iter()
            .chain(others)
            .find(|session| fed::same_machine(session, path))
            .unwrap_or(selected)
            .to_owned()
    }

    /// Open a project file in the editor, owned by the selected session
    /// ([`Self::file_owner`]).
    /// `line`: where to put the cursor.
    pub(in crate::ui) fn review_open_file(
        &mut self,
        path: &str,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let links::Link::File(target) = links::tool_file("", path, line) else {
            return;
        };
        let owner = self.file_owner(&target.path);
        if let Err(message) = self.request_preview(owner.as_str(), target, cx) {
            self.extras.notice = message;
            cx.notify();
        }
    }

    /// A git write finished: the status is always re-read (even a failed
    /// write may have changed the index), a landed commit leaves the message
    /// box, and an open commit list picks up new or pushed commits.
    fn finish_git_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.view.workspace.git_action.status() else {
            return;
        };
        if state.loading || state.number <= self.review.action_seen {
            return;
        }
        self.review.action_seen = state.number;
        let WorkspaceRequest::Git(action) = state.request.clone() else {
            return;
        };
        let error = state.error.map(str::to_owned);
        let ok = error.is_none();
        self.finish_lines(&action, error.as_deref());
        let cwd = action.cwd().to_owned();
        // Another folder's, since the user moved on: its state is read when
        // it is opened again.
        let shown = self.review_paths().is_some_and(|(shown, _)| shown == cwd);
        if ok
            && shown
            && matches!(
                action,
                GitAction::Commit { .. } | GitAction::Push { .. } | GitAction::Pull { .. }
            )
            && self.review.mode == Mode::Commits
        {
            self.request(WorkspaceRequest::Log { cwd: cwd.clone() }, cx);
        }
        if shown {
            self.reread_review(&cwd, cx);
        }
        if !ok {
            return;
        }
        match &action {
            GitAction::Commit { message, .. } => {
                self.review
                    .messages
                    .sent(&cwd, message, &self.extras.commit_message, window, cx);
                self.extras.notice = "Committed.".into();
            }
            GitAction::Push { .. } => {
                let tracking = self
                    .view
                    .workspace
                    .git_action
                    .value
                    .as_deref()
                    .and_then(|done| done.tracking.clone());
                self.extras.notice = match tracking {
                    Some(upstream) => format!("Pushed. Now tracking {upstream}."),
                    None => "Pushed.".into(),
                };
            }
            GitAction::Pull { .. } => self.extras.notice = "Pulled.".into(),
            GitAction::Init { .. } => {
                self.extras.notice =
                    "Git tracks this folder now. Every file is new until your first commit.".into()
            }
            GitAction::Stage { .. } => {
                let done = &self.view.workspace.git_action.value;
                match done.as_deref().map_or(0, |done| done.skipped) {
                    0 => {}
                    1 => {
                        self.extras.notice =
                            "Staged everything but 1 file whose conflicts are not resolved.".into()
                    }
                    n => {
                        self.extras.notice = format!(
                            "Staged everything but {n} files whose conflicts are not resolved."
                        )
                    }
                }
            }
            _ => {}
        }
    }

    /// Review open on a session whose turn just ended: the agent may have
    /// changed files, so the status (and an open commit list) is re-read
    /// instead of showing what was true before it worked.
    pub(in crate::ui) fn refresh_review_after_turn(&mut self, next: &View, cx: &mut Context<Self>) {
        if self.screen != Screen::Changes {
            return;
        }
        let Some(id) = next
            .sessions
            .selected
            .as_ref()
            .filter(|id| self.view.sessions.selected.as_ref() == Some(*id))
        else {
            return;
        };
        let was = self.view.sessions.roster.iter().find(|s| &s.id == id);
        let now = next.sessions.roster.iter().find(|s| &s.id == id);
        let ended = was.is_some_and(|s| s.working()) && now.is_some_and(|s| !s.working());
        // A new connection starts with none of what was read, or being read.
        let reconnected =
            next.shell.connected && self.view.shell.connection != next.shell.connection;
        if !ended && !reconnected {
            return;
        }
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        if self.review.mode == Mode::Commits {
            self.request(WorkspaceRequest::Log { cwd: cwd.clone() }, cx);
            // A commit never changes: only a lost patch is read again.
            if reconnected && let Some(hash) = self.review.commit.clone() {
                self.show_commit(&hash, cx);
            }
        }
        self.reread_review(&cwd, cx);
    }

    /// Take what the hub answered since the last view update.
    pub(in crate::ui) fn sync_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Changes {
            return;
        }
        self.finish_git_action(window, cx);
        self.finish_fetch(cx);
        self.finish_pr_create(cx);
        self.finish_pr_write(window, cx);
        self.sync_changes(cx);
        self.sync_branch(cx);
    }

    /// When the change list arrives, show the first change's diff (or keep
    /// the one being read if it is still changed).
    fn sync_changes(&mut self, cx: &mut Context<Self>) {
        let slot = &self.view.workspace.changes;
        let Some(state) = slot.status() else {
            return;
        };
        if state.loading || state.number <= self.review.seen {
            return;
        }
        if state.error.is_some() {
            // The branch and the rest stay; see [`Self::changes_known`].
            if let WorkspaceRequest::Changes { cwd } = state.request
                && let Some(status) = &mut self.review.status
                && status.cwd == *cwd
            {
                status.unread = true;
            }
            return;
        }
        self.review.seen = state.number;
        let WorkspaceRequest::Changes { cwd } = state.request else {
            return;
        };
        let cwd = cwd.clone();
        let value = slot.value.clone().unwrap_or_default();
        let root = value.root.clone().unwrap_or_else(|| cwd.clone());
        let changes = Arc::new(review_changes_of(&value, &root));
        let status = Status {
            cwd: cwd.clone(),
            root: root.clone(),
            branch: value.branch.clone(),
            upstream: value.upstream.clone(),
            ahead: value.ahead,
            behind: value.behind,
            head: value.head.clone(),
            base: value.base.clone(),
            changes: changes.clone(),
            unread: false,
        };
        let quiet = std::mem::take(&mut self.review.watch.quiet);
        if quiet && let Some(shown) = &mut self.review.status {
            // Read again, whatever failed before.
            shown.unread = false;
            if *shown == status {
                return;
            }
        }
        let commits = self
            .review_status_for(&cwd)
            .is_none_or(|was| (&was.head, &was.branch) != (&status.head, &status.branch));
        self.review.status = Some(status);
        // What the user was told last is still about what they did.
        let notice = quiet.then(|| self.extras.notice.clone());
        self.show_changes(&root, changes, cx);
        if let Some(notice) = notice {
            self.extras.notice = notice;
            self.review_moved(&cwd, commits, cx);
        }
    }

    fn show_changes(&mut self, root: &str, changes: Arc<Vec<Change>>, cx: &mut Context<Self>) {
        self.sync_pr_proposal(cx);
        self.check_changed_comments();
        let keep = self
            .review
            .selected
            .as_ref()
            .and_then(|s| changes.iter().find(|c| &c.path == s))
            .cloned();
        if matches!(self.review.mode, Mode::Commits | Mode::Branch)
            || self.review.branch.opening.is_some()
        {
            // The diff slot is not this list's; only remember which change is next.
            self.review.selected = keep.or_else(|| changes.first().cloned()).map(|c| c.path);
            return;
        }
        match keep.or_else(|| changes.first().cloned()) {
            Some(change) => {
                let staged = self
                    .view
                    .workspace
                    .diff
                    .request
                    .as_ref()
                    .and_then(|request| match request {
                        WorkspaceRequest::Diff { path, staged, .. } if path == &change.path => {
                            Some(*staged)
                        }
                        _ => None,
                    })
                    // Staging, unstaging or a commit may have emptied that side.
                    .filter(|staged| match staged {
                        true => change.has_staged(),
                        false => change.has_unstaged(),
                    });
                self.show_diff(&change, staged, cx)
            }
            None => self.review.selected = None,
        }
        if self.review.mode == Mode::Files {
            self.explore(root, cx);
        }
    }

    pub(in crate::ui) fn render_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let p = self.palette();
        let short = window.viewport_size().height < px(620.);
        let caption = chrome::custom_caption();
        let back = self
            .quiet_button("feature-back", "Back to chat", IconName::ArrowLeft, true)
            .debug_selector(|| "feature-back".into())
            .on_click(cx.listener(|this, _, window, cx| this.back_from_feature(window, cx)));
        let paths = self.review_paths();
        if let Some((cwd, _)) = &paths {
            self.review
                .messages
                .bind(cwd, &self.extras.commit_message, window, cx);
        }
        let branch = self
            .review_status()
            .and_then(|s| s.branch.clone())
            .unwrap_or_else(|| {
                if self.untracked_folder().is_some() {
                    "Not a Git repository".into()
                } else {
                    "Repository".into()
                }
            });
        let panel_open = self.settings.review_panel;
        let elsewhere = self.review_elsewhere();
        let editor = match elsewhere {
            Some(_) => "Open files",
            None => "Open editor",
        };
        let trailing = paths.clone().map(|(cwd, root)| {
            let session = self.file_owner(&root);
            div()
                .flex()
                .items_center()
                .gap_1()
                .children(self.render_pr_button(cx))
                .child(
                    self.quiet_button("review-editor", editor, IconName::FolderOpen, true)
                        .debug_selector(|| "review-editor".into())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_editor(session.as_str(), &root, window, cx)
                        })),
                )
                .child(
                    self.quiet_button(
                        "review-panel",
                        if panel_open {
                            "Hide files"
                        } else if self.comments_here().is_empty() {
                            "Show files"
                        } else {
                            "Show files and comments"
                        },
                        if panel_open {
                            IconName::PanelRightClose
                        } else {
                            IconName::PanelRightOpen
                        },
                        true,
                    )
                    .debug_selector(|| "review-panel".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.review_panel = !panel_open;
                        this.save_settings(cx);
                        cx.notify();
                    })),
                )
                .child(
                    self.quiet_button(
                        "changes-refresh",
                        "Refresh",
                        IconName::Redo,
                        self.view.shell.connected,
                    )
                    .debug_selector(|| "changes-refresh".into())
                    .when(self.view.shell.connected, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.reread_review(&cwd, cx);
                            this.fetch_review(&cwd, true, cx);
                            if this.review.mode == Mode::Commits {
                                this.request(WorkspaceRequest::Log { cwd: cwd.clone() }, cx);
                            }
                            if let Some((_, root)) = this.review_paths()
                                && this.review.mode == Mode::Files
                            {
                                this.refresh_explorer(&root, cx);
                            }
                        }))
                    }),
                )
                .into_any_element()
        });
        let description = paths.as_ref().map(|(_, root)| match &elsewhere {
            Some(machine) => {
                let root = fed::there(root);
                format!("{root} · {branch} · On {machine}, read-only").into()
            }
            None => SharedString::from(format!("{root} · {branch}")),
        });
        let header = self.page_header(
            Some(back),
            Some("REVIEW"),
            "Changes",
            description,
            trailing,
            short,
        );
        let notice = (!self.extras.notice.is_empty()).then(|| {
            let tone = chrome::notice_tone(&self.extras.notice);
            chrome::notice_line(self.extras.notice.clone(), tone, p)
                .debug_selector(|| "feature-notice".into())
        });
        let body: AnyElement = match paths {
            None => div()
                .p_6()
                .text_color(rgb(p.muted))
                .child("Select a session or request a project review first.")
                .into_any_element(),
            Some((_, root)) => {
                let changes = self.review_changes();
                let diff = if self.pr_form_open() {
                    self.render_pr_form(cx)
                } else if self.review.branch.opening.is_some() {
                    self.diff_panel_shell()
                        .child(self.diff_placeholder("Reading changes…"))
                } else if self.review.mode == Mode::Commits {
                    self.render_commit_panel(cx)
                } else if self.review.mode == Mode::Branch {
                    self.render_branch_panel(cx)
                } else {
                    self.render_diff_panel(&changes, cx)
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_3()
                    .child(diff)
                    .when(panel_open, |d| {
                        let files = self.render_review_files(&changes, &root, window, cx);
                        d.child(self.with_comments(files, cx))
                    })
                    .into_any_element()
            }
        };
        div()
            .id("review-view")
            .debug_selector(|| "review-view".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(p.chat))
            .flex()
            .flex_col()
            .px(px(if short { 12. } else { 20. }))
            .pt(px(if caption {
                chrome::PAGE_CAPTION_INSET
            } else if short {
                12.
            } else {
                20.
            }))
            .pb(px(if short { 12. } else { 20. }))
            .gap_3()
            .children(chrome::page_drag_strip())
            .child(header)
            .children(notice)
            // Said in the panel itself, with what to do about it.
            .when(self.untracked_folder().is_none(), |d| {
                d.child(self.changes_message())
            })
            .child(self.feature_message("git-action"))
            .children(self.render_discarded(cx))
            .children(self.refused_for_markers().map(|action| {
                div().flex().child(
                    self.button("review-commit-anyway", "Commit anyway", !self.git_busy())
                        .debug_selector(|| "review-commit-anyway".into())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.git_action(action.clone(), cx)),
                        ),
                )
            }))
            .child(self.feature_message("pr-create"))
            .child(body)
    }

    fn diff_panel_shell(&self) -> Div {
        let p = self.palette();
        chrome::card(p)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
    }

    fn diff_placeholder(&self, text: impl Into<SharedString>) -> Div {
        let p = self.palette();
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .text_size(px(chrome::scale::META))
            .text_color(rgb(p.muted))
            // Free to shrink, so a long line wraps instead of running off both sides.
            .child(div().min_w_0().text_center().child(text.into()))
    }

    /// The parsed rows of a loaded diff (kept while it is read again), parsed
    /// once per text and again when the appearance changes. Rows show at once; their syntax colors
    /// follow from a background task (tree-sitter over up to 20,000 rows).
    fn parsed_diff(
        &mut self,
        state: Option<&DiffSlot>,
        cx: &mut Context<Self>,
    ) -> Option<ParsedDiff> {
        let s = state.filter(|s| s.error.is_none())?;
        let text = match (&s.value, s.loading) {
            (Some(text), _) => text.clone(),
            (None, true) => return None,
            (None, false) => Arc::default(),
        };
        Some(match &mut self.review.parsed {
            Some((was, appearance, parsed))
                if *appearance == self.appearance && (Arc::ptr_eq(was, &text) || *was == text) =>
            {
                // A re-read with the same text: compared by address from now.
                *was = text;
                parsed.clone()
            }
            _ => {
                let mut diff = diff::parse(&text.text);
                diff.truncated |= text.truncated;
                let diff = Arc::new(diff);
                let widest = diff
                    .rows
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, r)| r.text.len())
                    .map_or(0, |(ix, _)| ix);
                let parsed = ParsedDiff {
                    diff: diff.clone(),
                    partial: text.truncated,
                    widest,
                    highlights: Arc::default(),
                };
                let appearance = self.appearance;
                self.review.parsed = Some((text, appearance, parsed.clone()));
                let theme = syntax::highlight_theme(appearance);
                let colored_for = diff.clone();
                let colored = cx
                    .background_executor()
                    .spawn(async move { syntax::highlight_diff(&diff, &theme) });
                self.review.coloring = Some(cx.spawn(async move |this, cx| {
                    let highlights = Arc::new(colored.await);
                    let _ = this.update(cx, |this, cx| {
                        if let Some((_, a, parsed)) = &mut this.review.parsed
                            && *a == appearance
                            && Arc::ptr_eq(&parsed.diff, &colored_for)
                        {
                            parsed.highlights = highlights;
                            cx.notify();
                        }
                    });
                }));
                parsed
            }
        })
    }

    fn diff_header(&self) -> Div {
        let p = self.palette();
        div()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.code_header))
    }

    /// The header of one file's diff: status letter, name, folder and
    /// counts, which come from `counted` when the diff is only its start.
    fn diff_file_header(
        &self,
        letter: Option<char>,
        path: &str,
        parsed: Option<&ParsedDiff>,
        counted: Option<(u64, u64)>,
    ) -> Div {
        let p = self.palette();
        let (name, dir) = match path.rsplit_once(['/', '\\']) {
            Some((dir, name)) => (name.to_owned(), format!("{dir}/")),
            None => (path.to_owned(), String::new()),
        };
        self.diff_header()
            .when_some(letter, |d, letter| {
                d.child(
                    div()
                        .font_family(mono_font())
                        .text_size(px(scale::META))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(explorer::status_color(letter, p)))
                        .child(letter.to_string()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .debug_selector(|| "review-diff-title".into())
                            .flex_shrink_0()
                            .text_size(px(chrome::scale::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(dir),
                    ),
            )
            .children(parsed.and_then(|parsed| Self::diff_counts(parsed, counted, p)))
    }

    /// Open the diff's file, unless it is gone (`None`).
    fn open_file_button(
        &self,
        target: Option<String>,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.quiet_button(
            "review-open-file",
            match target.as_deref().and_then(fed::machine_of) {
                Some(_) => "Open file",
                None => "Open in editor",
            },
            IconName::File,
            target.is_some(),
        )
        .debug_selector(|| "review-open-file".into())
        .when_some(target, |d, target| {
            d.on_click(cx.listener(move |this, _, _, cx| this.review_open_file(&target, line, cx)))
        })
    }

    /// Whether `diff` is the one this screen shows.
    pub(super) fn review_shows(&self, diff: &Arc<diff::Diff>) -> bool {
        self.screen == Screen::Changes
            && self
                .review
                .parsed
                .as_ref()
                .is_some_and(|(_, _, parsed)| Arc::ptr_eq(&parsed.diff, diff))
    }

    /// Where the shown file opens: at the lines picked in it, else at its
    /// first change.
    fn line_to_open(&self, parsed: Option<&ParsedDiff>) -> Option<u32> {
        let diff = &parsed?.diff;
        match self.picked_rows(diff) {
            Some(range) => diff::pick(&diff.rows, range, "")?.line,
            None => diff::first_change(&diff.rows),
        }
    }

    /// Lines added and removed; nothing when only part of the diff is here
    /// and nobody counted the rest.
    fn diff_counts(parsed: &ParsedDiff, counted: Option<(u64, u64)>, p: Palette) -> Option<Div> {
        let (added, removed) = if parsed.partial {
            counted?
        } else {
            (parsed.diff.added as u64, parsed.diff.removed as u64)
        };
        let counts = div()
            .flex_shrink_0()
            .flex()
            .gap_1()
            .font_family(mono_font())
            .text_size(px(chrome::scale::CAPTION))
            .child(div().text_color(rgb(p.success)).child(format!("+{added}")))
            .child(div().text_color(rgb(p.error)).child(format!("−{removed}")));
        Some(counts)
    }

    /// The diff rows under `panel`, or the state that stands in for them.
    #[allow(clippy::too_many_arguments)]
    fn diff_body(
        &mut self,
        panel: Div,
        state: Option<&DiffSlot>,
        parsed: Option<ParsedDiff>,
        open_hint: &'static str,
        // The file on disk that lines picked here open.
        open: Option<String>,
        // What comments on it are made on, and its one file.
        made_on: Option<(MadeOn, Option<&str>)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let Some(state) = state else {
            return panel.child(
                div()
                    .p_4()
                    .text_color(rgb(p.muted))
                    .child("Loading the diff…"),
            );
        };
        if (state.loading && state.value.is_none()) || state.error.is_some() {
            return panel.child(div().px_4().py_2().child(self.feature_message("diff")));
        }
        let Some(ParsedDiff {
            diff: parsed,
            widest,
            highlights,
            ..
        }) = parsed
        else {
            return panel;
        };
        if parsed.rows.is_empty() || parsed.binary {
            return panel.child(
                div()
                    .p_4()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child(if parsed.binary {
                        "Binary file — no text diff to show."
                    } else {
                        "No text diff. The file may be binary, a mode change only, or changed since the last refresh."
                    }),
            );
        }
        let count = parsed.rows.len();
        let rows = parsed.clone();
        let mono = gpui_component::Theme::global(cx).mono_font_family.clone();
        let from = diff_pick::DiffSource {
            diff: parsed.clone(),
            // Known where the diff is of one file; a commit's names its own.
            path: made_on
                .as_ref()
                .and_then(|(_, file)| file.map(str::to_owned)),
            open,
            comments: made_on.as_ref().map(|(made_on, _)| made_on.clone()),
        };
        let marks = match &made_on {
            Some((made_on, file)) => {
                let answer = state.status().filter(|s| !s.loading).map(|s| s.number);
                self.mark_comments(&parsed, made_on, *file, answer)
            }
            None => Arc::default(),
        };
        let lit = self.lit_rows(&parsed);
        let touched = self.comment_gutter(&from, cx);
        let picked = self.picked_rows(&from.diff);
        let hunks = self.hunk_edits(&parsed);
        let workspace = cx.entity().downgrade();
        panel
            .child(
                uniform_list(
                    "review-diff",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|ix| {
                                let colors = highlights.get(ix).map_or(&[][..], Vec::as_slice);
                                let line = &rows.rows[ix];
                                let mark = marks.at(ix);
                                let row = match &hunks {
                                    Some(edits) if line.kind == Kind::Hunk => {
                                        this.hunk_row(line, ix, edits, cx)
                                    }
                                    _ => diff_row(line, colors, ix, p),
                                };
                                let row = gutter::gutter(row, line, ix, mark, &touched, p);
                                let picked = picked.as_ref().is_some_and(|r| r.contains(&ix))
                                    || lit.on(ix, line, mark);
                                diff_pick::pickable(row, &from, ix, picked, &workspace, p)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(Some(widest))
                .track_scroll(self.review.scroll.clone())
                .debug_selector(|| "review-diff".into())
                .flex_1()
                .min_h_0()
                .bg(rgb(p.code_block))
                .font_family(mono)
                .text_size(px(chrome::scale::META)),
            )
            .when(parsed.truncated, |d| {
                d.child(div().px_4().py_2().child(chrome::notice_line(
                    format!("Showing the first {count} diff lines. {open_hint}"),
                    chrome::Tone::Info,
                    p,
                )))
            })
    }

    /// The reviewed folder, when the hub said it is in no Git repository.
    fn untracked_folder(&self) -> Option<String> {
        let error = self.view.status("changes")?.error?;
        let (cwd, _) = self.review_paths()?;
        wks_native::workspace::git::not_a_repository(error).then_some(cwd)
    }

    fn render_untracked_folder(&self, panel: Div, cwd: String, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let enabled = !self.git_busy() && self.view.shell.connected;
        let here = fed::machine_of(&cwd).is_none();
        panel.debug_selector(|| "review-untracked".into()).child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(
                    div().min_w_0().text_center().child(
                        "Changes can't be shown because this folder isn't a Git repository.",
                    ),
                )
                .when(here, |d| {
                    d.child(
                        self.button("review-git-init", "Start tracking with Git", enabled)
                            .debug_selector(|| "review-git-init".into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.git_action(GitAction::Init { cwd: cwd.clone() }, cx)
                                }))
                            }),
                    )
                }),
        )
    }

    fn render_diff_panel(&mut self, changes: &[Change], cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let panel = self.diff_panel_shell();
        let loaded = self.changes_known().is_some();
        if let Some(cwd) = self.untracked_folder() {
            return self.render_untracked_folder(panel, cwd, cx);
        }
        // What was picked in another folder is not in one that is not read.
        let selected = self.review.selected.clone().filter(|_| loaded);
        let Some(selected) = selected else {
            return panel.child(self.diff_placeholder(if loaded && changes.is_empty() {
                if self.review_elsewhere().is_some() {
                    "No uncommitted changes. Switch to Files to browse the project, or Commits to read what landed."
                } else {
                    "No uncommitted changes. Switch to Files to browse and edit the project, or Commits to read what landed."
                }
            } else {
                match loaded {
                    false => self.changes_unread(),
                    true => "Choose a changed file on the right to see its diff.",
                }
            }));
        };
        let change = changes.iter().find(|c| c.path == selected).cloned();
        let state = Some(&self.view.workspace.diff)
            .filter(|s| matches!(&s.request, Some(WorkspaceRequest::Diff { path, .. }) if path == &selected))
            .cloned();
        let staged_view = matches!(
            state.as_ref().and_then(|s| s.request.as_ref()),
            Some(WorkspaceRequest::Diff { staged: true, .. })
        );
        let parsed = self.parsed_diff(state.as_ref(), cx);
        let side = |id: &'static str, label: &'static str, active: bool, enabled: bool| {
            chrome::interactive_control(div().id(id), p, enabled)
                .debug_selector(move || id.into())
                .px_2()
                .py(px(2.))
                .rounded(px(p.control_radius))
                .text_size(px(chrome::scale::CAPTION))
                .when(active, |d| d.bg(rgb(p.selected)).text_color(rgb(p.text)))
                .when(!active, |d| {
                    d.text_color(rgb(if enabled { p.muted } else { p.disabled }))
                })
                .child(label)
        };
        let open_target = change
            .as_ref()
            .filter(|c| c.letter != 'D')
            .and_then(|c| c.absolute.clone());
        let mut header = self.diff_file_header(
            change.as_ref().map(|c| c.letter),
            &selected,
            parsed.as_ref(),
            None,
        );
        if let Some(change) = change.clone()
            && change.has_unstaged()
            && change.has_staged()
        {
            let (a, b) = (change.clone(), change.clone());
            header = header.child(
                div()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(p.control_radius + 2.))
                    .bg(rgb(p.surface))
                    .child(
                        side("review-side-unstaged", "Unstaged", !staged_view, true).on_click(
                            cx.listener(move |this, _, _, cx| this.show_diff(&a, Some(false), cx)),
                        ),
                    )
                    .child(
                        side("review-side-staged", "Staged", staged_view, true).on_click(
                            cx.listener(move |this, _, _, cx| this.show_diff(&b, Some(true), cx)),
                        ),
                    ),
            );
        } else if change.as_ref().is_some_and(Change::has_staged) {
            header = header.child(side("review-side-staged", "Staged", true, true));
        }
        // Discard asks twice: the first click arms it for this file only.
        if let Some(change) = change
            .clone()
            .filter(|change| change.has_unstaged() && self.review_elsewhere().is_none())
        {
            let busy = self.git_busy() || !self.view.shell.connected;
            let cwd = self.review_paths().map(|(cwd, _)| cwd).unwrap_or_default();
            if self.review.confirm_discard.as_ref() == Some(&change.path) {
                let path = change.path.clone();
                header = header
                    .child(
                        self.danger_button(
                            "review-discard-confirm",
                            if change.untracked() {
                                "Delete file"
                            } else {
                                "Discard changes"
                            },
                            !busy,
                        )
                        .py_1()
                        .debug_selector(|| "review-discard-confirm".into())
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.review.confirm_discard = None;
                                this.git_action(
                                    GitAction::Discard {
                                        cwd: cwd.clone(),
                                        path: path.clone(),
                                    },
                                    cx,
                                )
                            }))
                        }),
                    )
                    .child(
                        self.quiet_button("review-discard-cancel", "Cancel", IconName::Close, true)
                            .debug_selector(|| "review-discard-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.review.confirm_discard = None;
                                cx.notify();
                            })),
                    );
            } else {
                let path = change.path.clone();
                header = header.child(
                    self.quiet_button(
                        "review-discard",
                        if change.untracked() {
                            "Delete…"
                        } else {
                            "Discard…"
                        },
                        IconName::Undo,
                        !busy,
                    )
                    .debug_selector(|| "review-discard".into())
                    .when(!busy, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.review.confirm_discard = Some(path.clone());
                            cx.notify();
                        }))
                    }),
                );
            }
        }
        let line = self.line_to_open(parsed.as_ref());
        header = header.child(self.open_file_button(open_target.clone(), line, cx));
        self.diff_body(
            panel.child(header),
            state.as_ref(),
            parsed,
            "Open the file to see all of it.",
            open_target,
            Some((
                MadeOn::Changed {
                    staged: staged_view,
                },
                Some(&selected),
            )),
            cx,
        )
    }

    fn commit_rows(&self) -> Vec<(String, String, i64)> {
        self.view
            .workspace
            .git_log
            .ready()
            .map(|log| {
                log.0
                    .iter()
                    .map(|c| (c.hash.clone(), c.subject.clone(), c.authored_at * 1000))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn render_commit_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let panel = self.diff_panel_shell();
        let Some(hash) = self.review.commit.clone() else {
            return panel
                .child(self.diff_placeholder("Choose a commit on the right to see its changes."));
        };
        let subject = self
            .commit_rows()
            .into_iter()
            .find(|(h, ..)| h == &hash)
            .map(|(_, subject, _)| subject)
            .unwrap_or_default();
        let state = Some(&self.view.workspace.diff)
            .filter(|s| matches!(&s.request, Some(WorkspaceRequest::CommitDiff { hash: h, .. }) if h == &hash))
            .cloned();
        let parsed = self.parsed_diff(state.as_ref(), cx);
        let header = self
            .diff_header()
            .child(
                div()
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.accent))
                    .child(hash.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "review-commit-title".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(chrome::scale::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(subject),
            )
            .children(
                parsed
                    .as_ref()
                    .and_then(|parsed| Self::diff_counts(parsed, None, p)),
            );
        self.diff_body(
            panel.child(header),
            state.as_ref(),
            parsed,
            "The rest of this commit is not shown.",
            None,
            Some((MadeOn::Commit { hash }, None)),
            cx,
        )
    }

    /// The tab, with a count only of what was read.
    pub(in crate::ui) fn changed_label(&self) -> String {
        match self.changes_known() {
            Some(status) => format!("Changed ({})", status.changes.len()),
            None => "Changed".to_owned(),
        }
    }

    /// The changes as last read. That there were none does not hold any more
    /// once reading them again has failed.
    fn changes_known(&self) -> Option<&Status> {
        self.review_status()
            .filter(|status| !(status.unread && status.changes.is_empty()))
    }

    /// Why the changes are not known.
    fn changes_unread(&self) -> &'static str {
        let slot = &self.view.workspace.changes;
        if slot.failure().is_some() || self.look_failed().is_some() {
            "The changes could not be read."
        } else if !self.view.shell.connected {
            "Not connected to the hub."
        } else if !self.view.may_call(workspacer_kernel::methods::GIT_STATUS) {
            "Your access to this hub does not include reading changes."
        } else {
            "Reading changes…"
        }
    }

    /// What the empty list of changes says: none, or that they are not known.
    pub(in crate::ui) fn no_changes_text(&self) -> &'static str {
        if self.untracked_folder().is_some() {
            "Not a Git repository."
        } else if self.changes_known().is_some() {
            "No uncommitted changes."
        } else {
            self.changes_unread()
        }
    }

    fn render_review_files(
        &mut self,
        changes: &Arc<Vec<Change>>,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let opening = self.review.branch.opening.is_some();
        let mode = self.review.mode;
        let is = |m: Mode| mode == m && !opening;
        let segment = |id: &'static str, label: String, active: bool| {
            chrome::interactive_control(div().id(id), p, true)
                .debug_selector(move || id.into())
                .flex_1()
                .flex()
                .justify_center()
                .px_1()
                .py(px(3.))
                .rounded(px(p.control_radius))
                .whitespace_nowrap()
                .text_size(px(chrome::scale::CAPTION))
                .when(active, |d| {
                    d.bg(rgb(p.surface))
                        .text_color(rgb(p.text))
                        .shadow(chrome::floating_shadow(p))
                })
                .when(!active, |d| d.text_color(rgb(p.muted)))
                .child(label)
        };
        let toggle = div()
            .m_2()
            .p(px(2.))
            .flex()
            .gap(px(2.))
            .rounded(px(p.control_radius + 2.))
            .bg(rgb(p.selected))
            .when(self.branch_supported(), |d| {
                d.child(
                    segment("review-mode-branch", "Branch".to_owned(), is(Mode::Branch)).on_click(
                        cx.listener(|this, _, _, cx| this.pick_review_mode(Mode::Branch, cx)),
                    ),
                )
            })
            .child(
                segment(
                    "review-mode-changed",
                    self.changed_label(),
                    is(Mode::Changed),
                )
                .on_click(cx.listener(|this, _, _, cx| this.pick_review_mode(Mode::Changed, cx))),
            )
            .child(
                segment(
                    "review-mode-all",
                    if self.explorer.show_ignored {
                        "All files".to_owned()
                    } else {
                        "Files".to_owned()
                    },
                    is(Mode::Files),
                )
                .on_click(cx.listener(|this, _, _, cx| this.pick_review_mode(Mode::Files, cx))),
            )
            .child(
                segment(
                    "review-mode-commits",
                    "Commits".to_owned(),
                    is(Mode::Commits),
                )
                .on_click(cx.listener(|this, _, _, cx| this.pick_review_mode(Mode::Commits, cx))),
            );
        let card = chrome::card(p)
            .debug_selector(|| "review-files".into())
            .w(px(EXPLORER_WIDTH))
            .flex_shrink_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(toggle)
            .children(self.render_behind(cx));
        if opening {
            return card.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Reading changes…"),
            );
        }
        match mode {
            Mode::Branch => self.render_branch_list(card, cx),
            Mode::Files => card.child(
                div()
                    .id("review-files-scroll")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_review_tree(changes, root, cx)),
            ),
            Mode::Commits => card.child(self.render_commit_list(cx)),
            Mode::Changed => self.render_change_list(card, changes, root, window, cx),
        }
    }

    /// How far the branch is behind the default one, with the agent to ask
    /// for an update; and that the counts are old, when the remote could not
    /// be asked.
    fn render_behind(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.palette();
        let status = self.review_status()?;
        let base = status.base.clone().filter(|base| base.behind > 0);
        let problem = self.fetch_problem();
        if base.is_none() && problem.is_none() {
            return None;
        }
        // The conflicts of an update already begun come first.
        let settled = status.changes.iter().all(|c| c.conflict.is_none());
        let can_ask = settled && self.can_ask_agent(&status.cwd);
        let line = |text: String, color: u32| {
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(color))
                .child(text)
        };
        Some(
            div()
                .px_3()
                .pb_2()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .when_some(base, |d, base| {
                    d.child(
                        line(format!("{} behind {}", base.behind, base.name), p.warning)
                            .debug_selector(|| "review-behind".into()),
                    )
                    .when(can_ask, |d| {
                        let label = format!("Ask the agent to update from {}", base.name);
                        let text = asks::update_from(&base);
                        d.child(
                            self.small_action("review-ask-update", label, true)
                                .debug_selector(|| "review-ask-update".into())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.ask_agent(&text, window, cx)
                                })),
                        )
                    })
                })
                .when_some(problem, |d, problem| {
                    d.child(
                        line(format!("{problem}. Counted as last fetched."), p.muted)
                            .debug_selector(|| "review-fetch-problem".into()),
                    )
                }),
        )
    }

    fn render_review_tree(
        &mut self,
        changes: &[Change],
        root: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let hide_untracked = self.review.hide_untracked;
        let tree = self
            .explorer
            .tree(root, &self.review.expanded, hide_untracked);
        let mut marks: explorer::Marks = HashMap::new();
        for change in changes {
            let Some(absolute) = &change.absolute else {
                continue;
            };
            let color = explorer::status_color(change.letter, p);
            marks.insert(absolute.clone(), (change.letter, color));
            let mut dir = links::parent(absolute);
            while links::within(root, &dir) && dir.len() > root.trim_end_matches(['/', '\\']).len()
            {
                // A folder already marked had its ancestors marked too.
                if marks.contains_key(&dir) {
                    break;
                }
                marks.insert(dir.clone(), ('•', p.warning));
                let parent = links::parent(&dir);
                if parent == dir {
                    break;
                }
                dir = parent;
            }
        }
        let view = cx.entity().downgrade();
        let on_row: explorer::OnRow = std::rc::Rc::new(move |row, _, cx| {
            let row = row.clone();
            let _ = view.update(cx, |this, cx| {
                if row.entry.dir {
                    if !this.review.expanded.remove(&row.entry.path) {
                        this.review.expanded.insert(row.entry.path.clone());
                        this.explore(&row.entry.path, cx);
                    }
                    cx.notify();
                } else {
                    this.review_open_file(&row.entry.path, None, cx);
                }
            });
        });
        let show_ignored = self.explorer.show_ignored;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .pb_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(match fed::machine_of(root) {
                                Some(_) => "Choose a file to read it.",
                                None => "Choose a file to edit it.",
                            }),
                    )
                    .child(
                        self.button_style(
                            "review-files-untracked",
                            if hide_untracked {
                                "Show untracked"
                            } else {
                                "Hide untracked"
                            },
                            true,
                            false,
                        )
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .debug_selector(|| "review-files-untracked".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.review.hide_untracked = !hide_untracked;
                            cx.notify();
                        })),
                    )
                    .child(
                        self.button_style(
                            "review-files-ignored",
                            if show_ignored {
                                "Hide ignored"
                            } else {
                                "Show ignored"
                            },
                            true,
                            false,
                        )
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .debug_selector(|| "review-files-ignored".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_show_ignored(!show_ignored, cx)
                        })),
                    ),
            )
            .child(explorer::render_tree(
                "review-tree",
                &tree,
                None,
                &marks,
                p,
                on_row,
            ))
            .into_any_element()
    }

    fn small_action(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        enabled: bool,
    ) -> Stateful<Div> {
        self.button_style(id, label, enabled, false)
            .flex_shrink_0()
            .px_2()
            .py_1()
    }

    /// The changed files (virtualized, so a huge status stays cheap), with
    /// stage controls above and the commit box below.
    fn render_change_list(
        &mut self,
        card: Div,
        changes: &Arc<Vec<Change>>,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let busy = self.git_busy() || !self.view.shell.connected;
        let staged = changes.iter().filter(|c| c.has_staged()).count();
        // What Stage all would take: not a conflict nobody resolved.
        let unstaged = changes
            .iter()
            .filter(|c| c.has_unstaged())
            .filter(|c| matches!(c.conflict, None | Some(Conflict::Resolved)))
            .count();
        let status = self.review_status();
        let (ahead, behind) = status.map_or((0, 0), |s| (s.ahead, s.behind));
        let unpublished = status.is_some_and(|s| s.upstream.is_none() && s.branch.is_some());
        let cwd = self.review_paths().map(|(cwd, _)| cwd).unwrap_or_default();
        let list: AnyElement = if changes.is_empty() {
            div()
                .flex_1()
                .px_3()
                .py_2()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(self.no_changes_text())
                .into_any_element()
        } else {
            let rows = changes.clone();
            let list = listed(&rows);
            uniform_list(
                "review-changes",
                list.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|at| match list[at] {
                            Listed::Heading(text) => this.change_heading(text, cx),
                            Listed::Change(ix) => {
                                this.change_row(ix, &rows[ix], busy, cx).into_any_element()
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.review.list_scroll.clone())
            .debug_selector(|| "review-changes".into())
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        if let Some(machine) = self.review_elsewhere() {
            let text = if changes.is_empty() {
                format!("On {machine}, read-only.")
            } else {
                format!("{staged} staged · On {machine}, read-only.")
            };
            return card
                .child(
                    div()
                        .debug_selector(|| "review-read-only".into())
                        .px_3()
                        .pb_1()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(text),
                )
                .child(list);
        }
        let (stage_root, unstage_root) = (root.to_owned(), root.to_owned());
        let (stage_cwd, unstage_cwd) = (cwd.clone(), cwd.clone());
        let bulk = div()
            .px_3()
            .pb_1()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(chrome::scale::CAPTION))
            .text_color(rgb(p.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{staged} staged")),
            )
            .child(
                self.small_action("review-stage-all", "Stage all", !busy && unstaged > 0)
                    .debug_selector(|| "review-stage-all".into())
                    .when(!busy && unstaged > 0, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.git_action(
                                GitAction::Stage {
                                    cwd: stage_cwd.clone(),
                                    path: Some(stage_root.clone()),
                                },
                                cx,
                            )
                        }))
                    }),
            )
            .child(
                self.small_action("review-unstage-all", "Unstage all", !busy && staged > 0)
                    .debug_selector(|| "review-unstage-all".into())
                    .when(!busy && staged > 0, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.git_action(
                                GitAction::Unstage {
                                    cwd: unstage_cwd.clone(),
                                    path: Some(unstage_root.clone()),
                                },
                                cx,
                            )
                        }))
                    }),
            );
        let conflicts = conflict_reason(changes);
        let can_commit = !busy && staged > 0 && conflicts.is_none();
        let can_push = !busy && (ahead > 0 || unpublished);
        // The first push of an untracked branch publishes and tracks it.
        let push_label: SharedString = if unpublished {
            "Publish branch".into()
        } else {
            format!("Push ↑{ahead}").into()
        };
        let push_cwd = cwd.clone();
        let committing = self.view.workspace.git_action.status().is_some_and(|s| {
            s.loading && matches!(s.request, WorkspaceRequest::Git(GitAction::Commit { .. }))
        });
        let composer = div()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .debug_selector(|| "review-commit-message".into())
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let k = &event.keystroke;
                        if k.key == "enter" && (k.modifiers.control || k.modifiers.platform) {
                            cx.stop_propagation();
                            this.commit_staged(window, cx);
                        }
                    }))
                    .child(Input::new(&self.extras.commit_message).small()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        self.primary_button(
                            "review-commit",
                            if committing {
                                "Committing…".to_owned()
                            } else if staged > 0 {
                                format!("Commit {staged} staged")
                            } else {
                                "Commit".to_owned()
                            },
                            can_commit,
                        )
                        .flex_1()
                        .flex()
                        .justify_center()
                        .debug_selector(|| "review-commit".into())
                        .when(can_commit, |d| {
                            d.on_click(
                                cx.listener(|this, _, window, cx| this.commit_staged(window, cx)),
                            )
                        }),
                    )
                    .when(behind > 0, |d| {
                        let pull_cwd = cwd.clone();
                        let can_pull = !busy;
                        d.child(
                            self.button("review-pull", format!("Pull ↓{behind}"), can_pull)
                                .debug_selector(|| "review-pull".into())
                                .when(can_pull, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.git_action(
                                            GitAction::Pull {
                                                cwd: pull_cwd.clone(),
                                            },
                                            cx,
                                        )
                                    }))
                                }),
                        )
                    })
                    .when(ahead > 0 || unpublished, |d| {
                        d.child(
                            self.button("review-push", push_label, can_push)
                                .debug_selector(|| "review-push".into())
                                .when(can_push, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.git_action(
                                            GitAction::Push {
                                                cwd: push_cwd.clone(),
                                            },
                                            cx,
                                        )
                                    }))
                                }),
                        )
                    }),
            )
            .when_some(conflicts.clone(), |d, reason| {
                d.child(
                    div()
                        .debug_selector(|| "review-commit-off".into())
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.warning))
                        .child(reason),
                )
            })
            .when(staged == 0 && conflicts.is_none() && !changes.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("Stage files to commit them."),
                )
            })
            // Pull only fast-forwards; a branch that has moved both ways needs
            // a rebase or merge, which Review does not attempt.
            .when(behind > 0 && ahead > 0, |d| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.warning))
                        .child("This branch and its upstream have both moved; rebase or merge in a terminal."),
                )
            });
        let _ = window;
        card.child(bulk).child(list).child(composer)
    }

    fn change_heading(&self, text: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let cwd = self.review_paths().map(|(cwd, _)| cwd).unwrap_or_default();
        let ask = text == "Conflicts" && self.can_ask_agent(&cwd);
        div()
            .h(px(CHANGE_ROW_HEIGHT))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(chrome::scale::CAPTION))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.muted))
            .child(div().flex_1().min_w_0().truncate().child(text))
            .when(text == "Conflicts", |d| {
                d.debug_selector(|| "review-conflicts".into())
                    .text_color(rgb(p.warning))
            })
            .when(ask, |d| {
                d.child(
                    self.small_action("review-ask-resolve", "Ask the agent to resolve", true)
                        .debug_selector(|| "review-ask-resolve".into())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.ask_to_resolve(window, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn change_row(
        &mut self,
        ix: usize,
        change: &Change,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let active = self.review.selected.as_ref() == Some(&change.path);
        let clicked = change.clone();
        // A change with anything unstaged stages; a fully staged one unstages.
        let stage = change.has_unstaged();
        let cwd = self.review_paths().map(|(cwd, _)| cwd).unwrap_or_default();
        let here = fed::machine_of(&cwd).is_none();
        let action = if stage {
            GitAction::Stage {
                cwd,
                path: Some(change.path.clone()),
            }
        } else {
            GitAction::Unstage {
                cwd,
                path: Some(change.path.clone()),
            }
        };
        let toggle = self
            .icon_button(
                SharedString::from(format!("review-stage-{ix}")),
                if stage { "Stage" } else { "Unstage" },
                if stage {
                    IconName::Plus
                } else {
                    IconName::Minus
                },
                !busy,
            )
            .size(px(22.))
            .debug_selector({
                let name = format!("review-stage-{}", change.path);
                move || name
            })
            .when(!busy, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.git_action(action.clone(), cx)
                }))
            });
        file_row(
            ("review-change", ix),
            format!("review-change-{}", change.path),
            &change.path,
            active,
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.show_diff(&clicked, None, cx)))
        .when_some(change.conflict, |d, conflict| {
            let (text, color) = match conflict {
                Conflict::Markers => ("markers left", p.warning),
                Conflict::Undecided => ("choose a side", p.warning),
                Conflict::Resolved => ("resolved", p.success),
            };
            d.child(
                div()
                    .text_size(px(scale::OVERLINE))
                    .text_color(rgb(color))
                    .child(text),
            )
        })
        .when(change.staged_in_part(), |d| {
            d.child(
                div()
                    .text_size(px(scale::OVERLINE))
                    .text_color(rgb(p.muted))
                    .child("partly staged"),
            )
        })
        .when(
            change.has_staged() && !change.has_unstaged() && change.conflict.is_none(),
            |d| {
                d.child(
                    div()
                        .text_size(px(scale::OVERLINE))
                        .text_color(rgb(p.accent))
                        .child("staged"),
                )
            },
        )
        .child(file_letter(change.letter, p))
        .when(here, |d| d.child(toggle))
    }

    fn render_commit_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let state = self.view.workspace.git_log.status();
        if state.is_none_or(|s| s.loading) {
            return div()
                .px_3()
                .py_2()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child("Reading commits…")
                .into_any_element();
        }
        if state.is_some_and(|s| s.error.is_some()) {
            return div()
                .px_3()
                .child(self.feature_message("git-log"))
                .into_any_element();
        }
        let commits = Arc::new(self.commit_rows());
        if commits.is_empty() {
            return div()
                .px_3()
                .py_2()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child("No commits yet.")
                .into_any_element();
        }
        // `git log` is newest first, so the first `ahead` are not pushed.
        let ahead = self.review_status().map_or(0, |s| s.ahead as usize);
        let now = wks_native::conversation::timing::now_ms();
        uniform_list(
            "review-commits",
            commits.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| {
                        let (hash, subject, at) = &commits[ix];
                        this.commit_row(ix, hash, subject, *at, ix < ahead, now, cx)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .debug_selector(|| "review-commits".into())
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_row(
        &mut self,
        ix: usize,
        hash: &str,
        subject: &str,
        at: i64,
        unpushed: bool,
        now: i64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let active = self.review.commit.as_deref() == Some(hash);
        let clicked = hash.to_owned();
        div()
            .id(("review-commit", ix))
            .debug_selector({
                let name = format!("review-commit-{hash}");
                move || name
            })
            .w_full()
            .h(px(COMMIT_ROW_HEIGHT))
            .px_3()
            .flex()
            .flex_col()
            .justify_center()
            .cursor_pointer()
            .when(active, |d| d.bg(rgb(p.selected)))
            .hover(|s| s.bg(rgb(p.selected)))
            .on_click(cx.listener(move |this, _, _, cx| this.show_commit(&clicked, cx)))
            .child(
                div()
                    .truncate()
                    .text_size(px(chrome::scale::META))
                    .child(subject.to_owned()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(scale::OVERLINE))
                    .text_color(rgb(p.muted))
                    .child(
                        div()
                            .font_family(mono_font())
                            .text_color(rgb(if active { p.accent } else { p.muted }))
                            .child(hash.to_owned()),
                    )
                    .child(wks_native::sessions::history::age(at, now))
                    .when(unpushed, |d| {
                        d.child(div().text_color(rgb(p.warning)).child("not pushed"))
                    }),
            )
    }
}

/// A changed file's row: icon, name before folder. The caller adds the rest.
fn file_row(
    id: impl Into<gpui::ElementId>,
    selector: String,
    path: &str,
    active: bool,
    p: Palette,
) -> Stateful<Div> {
    let (name, dir) = match path.rsplit_once(['/', '\\']) {
        Some((dir, name)) => (name.to_owned(), dir.to_owned()),
        None => (path.to_owned(), String::new()),
    };
    div()
        .id(id)
        .debug_selector(move || selector)
        .w_full()
        .h(px(CHANGE_ROW_HEIGHT))
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(p.selected)))
        .hover(|s| s.bg(rgb(p.selected)))
        .child(
            Icon::new(IconName::File)
                .size(px(icon_size::MD))
                .flex_shrink_0()
                .text_color(rgb(if active { p.accent } else { p.muted })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .text_size(px(chrome::scale::META))
                        .child(name),
                )
                .when(!dir.is_empty(), |d| {
                    d.child(
                        div()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(scale::OVERLINE))
                            .text_color(rgb(p.muted))
                            .child(dir),
                    )
                }),
        )
}

/// A row's git status letter, in its color.
fn file_letter(letter: char, p: Palette) -> Div {
    div()
        .w(px(12.))
        .flex_shrink_0()
        .font_family(mono_font())
        .text_size(px(scale::CAPTION))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(explorer::status_color(letter, p)))
        .child(letter.to_string())
}

/// A loaded diff's rows and the syntax colors for each.
#[derive(Clone)]
struct ParsedDiff {
    diff: Arc<diff::Diff>,
    /// The hub sent only the start of it: its line counts are short.
    partial: bool,
    /// The row with the longest text, which sizes the list's width.
    widest: usize,
    highlights: Arc<syntax::RowHighlights>,
}

/// A line number's column, and the `+`/`−`'s.
const NUMBER_WIDTH: f32 = 44.;
const MARKER_WIDTH: f32 = 16.;
/// Everything left of a line's text.
const NUMBERS_WIDTH: f32 = 2. * NUMBER_WIDTH + MARKER_WIDTH;

/// A diff row without what is in it: its height and its tint, which spans
/// the row and not just its text.
fn diff_row_frame(kind: Kind, ix: usize, p: Palette) -> Stateful<Div> {
    let tint = |color, opacity| Some(gpui::Hsla::from(rgb(color)).opacity(opacity));
    let bg = match kind {
        Kind::Added => tint(p.success, 0.14),
        Kind::Removed => tint(p.error, 0.14),
        Kind::Hunk => tint(p.accent, 0.10),
        _ => None,
    };
    div()
        .id(("diff-row", ix))
        .w_full()
        .min_w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .when_some(bg, |d, bg| d.bg(bg))
}

/// One numbered diff line: old and new line numbers, marker, text in its
/// file's syntax colors. The chat's turn diffs use it too.
pub(in crate::ui) fn diff_row(
    row: &diff::Row,
    highlights: &[(std::ops::Range<usize>, gpui::HighlightStyle)],
    ix: usize,
    p: Palette,
) -> gpui::Stateful<Div> {
    let (fg, marker) = match row.kind {
        Kind::Added => (p.prose, "+"),
        Kind::Removed => (p.prose, "−"),
        Kind::Hunk => (p.accent, ""),
        Kind::Meta | Kind::File | Kind::Note => (p.muted, ""),
        Kind::Context => (p.prose, ""),
    };
    let number = |n: Option<u32>| {
        div()
            .w(px(NUMBER_WIDTH))
            .flex_shrink_0()
            .pr_2()
            .flex()
            .justify_end()
            .text_color(rgb(p.disabled))
            .child(n.map(|n| n.to_string()).unwrap_or_default())
    };
    diff_row_frame(row.kind, ix, p)
        .child(number(row.old))
        .child(number(row.new))
        .child(
            div()
                .w(px(MARKER_WIDTH))
                .flex_shrink_0()
                .text_color(rgb(match row.kind {
                    Kind::Added => p.success,
                    Kind::Removed => p.error,
                    _ => p.muted,
                }))
                .child(marker),
        )
        .child(
            div()
                .pr_4()
                .text_color(rgb(fg))
                .child(if row.text.is_empty() {
                    StyledText::new(" ")
                } else {
                    StyledText::new(row.text.clone()).with_highlights(highlights.to_vec())
                }),
        )
        .when(row.cut, |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .pr_4()
                    .text_color(rgb(p.muted))
                    .child("… line shortened"),
            )
        })
}
