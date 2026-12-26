//! The New session form's isolated-worktree switch: the agent works on a
//! branch of its own in a separate folder (`launch.spawn {worktree: true}`),
//! leaving the project folder as it is. Offered only for a direct launch on
//! this machine into a git repository, never for a resume or a queued or
//! peer launch, and remembered per project and hub. A session started from a
//! ticket has its own choice (see `ticket`), which is not remembered.
use super::*;
use gpui_component::{Disableable, switch::Switch};
use wks_native::workspace::projects::Inspection;

impl Workspace {
    /// The switch applies: a direct local launch (not a resume, not
    /// queued) into a folder the hub says is a git repository.
    pub(in crate::ui) fn worktree_offered(&self) -> bool {
        self.extras.resume.is_none()
            // A review always has one of its own.
            && self.reviews.start.is_none()
            && self.queued_launch().is_none()
            && matches!(self.inspection(), Some(Ok(Inspection::Repository { .. })))
    }

    /// The folder's repository has no commit yet: a worktree has nothing to
    /// start from.
    fn no_commits(&self) -> bool {
        matches!(
            self.inspection(),
            Some(Ok(Inspection::Repository { unborn: true, .. }))
        )
    }

    /// This launch asks for an isolated worktree.
    pub(in crate::ui) fn worktree_requested(&self) -> bool {
        self.worktree_offered()
            && !self.no_commits()
            && match &self.tickets.start {
                Some(start) => start.worktree,
                None => self
                    .settings
                    .isolated_worktree(&self.project_scope, &self.projects.cwd),
            }
    }

    /// Where the worktree's branch starts: the commit the project folder has
    /// checked out, which need not be the default branch.
    fn worktree_base(&self) -> String {
        match self.inspection() {
            Some(Ok(Inspection::Repository {
                branch: Some(branch),
                ..
            })) => format!("{branch}, the branch checked out there now"),
            _ => "the commit checked out there now".to_owned(),
        }
    }

    fn toggle_worktree(&mut self, cx: &mut Context<Self>) {
        let on = !self.worktree_requested();
        if let Some(start) = &mut self.tickets.start {
            start.worktree = on;
            cx.notify();
            return;
        }
        let (scope, project) = (self.project_scope.clone(), self.projects.cwd.clone());
        self.settings.set_isolated_worktree(&scope, &project, on);
        self.save_settings(cx);
    }

    /// The switch, as a row the whole of which toggles it.
    pub(in crate::ui) fn render_worktree_choice(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.worktree_offered() {
            return None;
        }
        let p = self.palette();
        let on = self.worktree_requested();
        let no_commits = self.no_commits();
        let busy = busy || no_commits;
        let detail: SharedString = if no_commits {
            "Needs a first commit".into()
        } else if on {
            format!(
                "The agent works on a branch of its own in a separate folder, starting from {}; the project folder stays as it is.",
                self.worktree_base()
            )
            .into()
        } else {
            "The agent works in the project folder itself.".into()
        };
        Some(
            chrome::interactive_control(div().id("launch-worktree"), p, !busy)
                .debug_selector(|| "launch-worktree".into())
                .w_full()
                .max_w(px(PANEL_WIDTH))
                .px_3()
                .py_2()
                .rounded(px(p.control_radius))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(chrome::scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if busy { p.disabled } else { p.text }))
                                .child("Isolated worktree"),
                        )
                        .child(
                            div()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child(detail),
                        ),
                )
                // Shows the state; the row takes the click.
                .child(
                    Switch::new("launch-worktree-switch")
                        .checked(on)
                        .disabled(busy),
                )
                .when(!busy, |d| {
                    d.cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_worktree(cx)))
                }),
        )
    }
}
