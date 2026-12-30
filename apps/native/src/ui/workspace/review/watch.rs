//! Keeping Changes true while it is open: an agent, a terminal or a phone
//! commits, pushes and edits in the same folder, and nothing tells this app.
use super::*;

pub(in crate::ui) const EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// Behind another window it is looked at each this many [`EVERY`].
pub(in crate::ui) const BEHIND: u32 = 3;

#[derive(Default)]
pub(super) struct Watch {
    poll: Option<Task<()>>,
    waited: u32,
    /// The status under way was asked for here: when it says what is already
    /// shown, nothing is read or drawn again.
    pub quiet: bool,
}

impl Workspace {
    fn watches_review(&self) -> bool {
        self.screen == Screen::Changes
            && !self.new_session
            && !self.demo
            && self.view.shell.connected
    }

    /// Whether the page says it is loading: not for a look nobody asked for,
    /// which would move everything below by a line each time (an empty line
    /// stands there otherwise).
    pub(super) fn says_loading(&self) -> bool {
        !(self.review.watch.quiet && self.view.workspace.changes.is_loading())
    }

    pub(in crate::ui) fn watch_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.watch.poll.is_some() || !self.watches_review() {
            return;
        }
        self.review.watch.waited = 0;
        self.review.watch.poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let on = this.update_in(cx, |this, window, cx| {
                    if !this.watches_review() {
                        this.review.watch.poll = None;
                        return false;
                    }
                    this.review.watch.waited += 1;
                    if window.is_window_active() || this.review.watch.waited >= BEHIND {
                        this.look_at_review(cx);
                    }
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// Read the folder's status, and the rest only if that has moved.
    pub(in crate::ui) fn look_at_review(&mut self, cx: &mut Context<Self>) {
        let slot = &self.view.workspace.changes;
        if !self.watches_review()
            || slot.is_loading()
            // Any other failure may pass: it is asked again.
            || self.untracked_folder().is_some()
            || self.git_busy()
            || self.review_status().is_none()
        {
            return;
        }
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        self.review.watch.waited = 0;
        self.review.watch.quiet = true;
        // Not `request`: it leaves the page's notice alone.
        self.command(
            Command::Request(WorkspaceRequest::Changes { cwd }.into()),
            cx,
        );
    }

    /// The folder moved by somebody else's hand: read what else shows it.
    pub(super) fn review_moved(&mut self, cwd: &str, cx: &mut Context<Self>) {
        if self.review.mode == Mode::Commits {
            let cwd = cwd.to_owned();
            self.command(Command::Request(WorkspaceRequest::Log { cwd }.into()), cx);
        }
        if self.branch_supported_for(cwd) {
            self.read_branch(cwd, cx);
        }
    }
}
