//! The New session form's isolated-worktree switch: the agent works on a
//! branch of its own in a separate folder (`launch.spawn {worktree: true}`),
//! leaving the project folder as it is. Offered only for a direct launch on
//! this machine into a git repository, never for a resume or a queued or
//! peer launch, and remembered per project and hub. A session started from a
//! ticket has its own choice (see `ticket`), which is not remembered.
//!
//! Where the branch starts is the hub's to say (`worktrees.bases`): the
//! default branch as it is on the remote now, for a project folder that is on
//! it with nothing of its own; else the folder's own commit. The user may
//! choose another base for this launch (`worktreeBase`).
use super::*;
use crate::ui::{
    sessions::session_menu::{menu_closer, menu_divider, menu_layer, menu_surface},
    workspace::review::{BASE_MENU_WIDTH, BaseInput, base_menu_row},
};
use gpui_component::{Disableable, Sizable, switch::Switch};
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    topology::hosts,
    workspace::{
        git::WorktreeBases,
        projects::{Inspection, same_dir},
    },
};

/// How much of the branches a menu shows before it scrolls.
const BASE_LIST_HEIGHT: f32 = 320.;

pub(in crate::ui) struct WorktreeUi {
    /// The project a base was chosen for, and the base.
    base: Option<(String, String)>,
    /// The project and base last asked about.
    asked: Option<(String, Option<String>)>,
    /// The last `worktree-bases` answer used.
    seen: u64,
    /// Where the menu was opened.
    menu: Option<gpui::Point<gpui::Pixels>>,
    other: BaseInput,
}

impl WorktreeUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            base: None,
            asked: None,
            seen: 0,
            menu: None,
            other: BaseInput::new(window, cx, |this, base, window, cx| {
                if this.extras.worktree.menu.is_some() {
                    this.choose_start(Some(base), window, cx);
                }
            }),
        }
    }
}

impl Workspace {
    /// The switch applies: a new session, here or queued, in a folder the hub
    /// says is a git repository. A peer's folder cannot be asked about from
    /// here: its hub refuses the work when it is none.
    pub(in crate::ui) fn worktree_offered(&self) -> bool {
        self.extras.resume.is_none()
            // A review always has one of its own.
            && self.reviews.start.is_none()
            && match self.launch_peer() {
                Some(_) => !self.extras.launch_host_cwd.is_empty(),
                None => matches!(self.inspection(), Some(Ok(Inspection::Repository { .. }))),
            }
    }

    /// The folder the choice is remembered for: a peer's by its name.
    fn worktree_project(&self) -> String {
        match self.launch_peer() {
            Some(peer) => format!("{peer}:{}", self.extras.launch_host_cwd),
            None => self.projects.cwd.clone(),
        }
    }

    /// The folder's repository has no commit yet: a worktree has nothing to
    /// start from.
    fn no_commits(&self) -> bool {
        // The folder looked at is this machine's.
        self.launch_peer().is_none()
            && matches!(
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
                    .isolated_worktree(&self.project_scope, &self.worktree_project()),
            }
    }

    /// Where it starts can be said and chosen: it is made now, on this hub.
    /// Queued work gets its worktree when its turn comes.
    fn worktree_starts_now(&self) -> bool {
        self.worktree_requested() && self.queued_launch().is_none()
    }

    /// The base the user chose for this launch; none leaves it to the hub.
    pub(in crate::ui) fn worktree_base(&self) -> Option<String> {
        let (project, base) = self.extras.worktree.base.as_ref()?;
        (self.worktree_starts_now() && same_dir(project, &self.projects.cwd)).then(|| base.clone())
    }

    /// The form opened: what the remote has may have changed.
    pub(in crate::ui) fn reset_worktree_start(&mut self, cx: &mut Context<Self>) {
        let start = &mut self.extras.worktree;
        (start.base, start.asked, start.menu) = (None, None, None);
        self.sync_worktree_start(cx);
    }

    /// Ask where a worktree would start when the form came to want one, or
    /// the project or the base changed.
    pub(in crate::ui) fn sync_worktree_start(&mut self, cx: &mut Context<Self>) {
        if !self.new_session || !self.view.shell.connected {
            // Asked again on the next connection.
            self.extras.worktree.asked = None;
            return;
        }
        if !self.worktree_starts_now() || !self.view.may_call(methods::WORKTREES_BASES) {
            self.extras.worktree.menu = None;
            return;
        }
        // The hub fetched for its answer: how far behind the folder is, too.
        let slot = &self.view.workspace.worktree_bases;
        if !slot.loading && slot.number > self.extras.worktree.seen {
            self.extras.worktree.seen = slot.number;
            if slot.value.is_some() {
                self.refresh_project_inspection(cx);
            }
        }
        let wanted = (self.projects.cwd.clone(), self.worktree_base());
        if self.extras.worktree.asked.as_ref() == Some(&wanted) {
            return;
        }
        self.extras.worktree.asked = Some(wanted.clone());
        let (cwd, base) = wanted;
        // A background read: it leaves the form's notice alone.
        self.command(
            Command::Request(WorkspaceRequest::WorktreeBases { cwd, base }.into()),
            cx,
        );
    }

    fn choose_start(&mut self, base: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.extras.worktree.menu = None;
        self.extras.worktree.base = base.map(|base| (self.projects.cwd.clone(), base));
        self.sync_worktree_start(cx);
        // Back to the message, which the shortcut that starts it reads.
        self.prompt.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// What the hub said about the chosen project, whichever base it was
    /// asked about; the flag says it is about the one in use.
    fn worktree_bases(&self) -> Option<(Arc<WorktreeBases>, bool)> {
        let slot = &self.view.workspace.worktree_bases;
        let Some(WorkspaceRequest::WorktreeBases { cwd, base }) = &slot.request else {
            return None;
        };
        if *cwd != self.projects.cwd {
            return None;
        }
        let current = !slot.loading && *base == self.worktree_base();
        Some((slot.value.clone()?, current))
    }

    /// Where the branch starts, as the row's own line, and what it opens: the
    /// bases to choose from. Nothing on a hub that does not say.
    fn render_worktree_start(&self, busy: bool, cx: &mut Context<Self>) -> Option<Div> {
        let slot = &self.view.workspace.worktree_bases;
        if !self.worktree_starts_now()
            || !self.view.may_call(methods::WORKTREES_BASES)
            || slot.failure().is_some_and(hosts::unsupported)
        {
            return None;
        }
        let p = self.palette();
        let answer = self.worktree_bases();
        let (label, note) = match &answer {
            Some((bases, true)) => match (&bases.start, &bases.problem) {
                (Some(start), _) => (
                    format!("Starting from {}", start.label()),
                    start.note.clone(),
                ),
                (None, Some(problem)) => (
                    self.worktree_base()
                        .unwrap_or_else(|| "Choose a base".into()),
                    Some(problem.clone()),
                ),
                // No commit yet: the launch says what that means.
                (None, None) => ("Starting from the first commit".into(), None),
            },
            _ => match slot.failure() {
                Some(error) => ("Starting point unknown".into(), Some(error.to_owned())),
                None => ("Asking the remote what is new…".into(), None),
            },
        };
        let can_choose = !busy && answer.is_some();
        Some(
            div()
                .px_3()
                .pb_2()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .child(
                    chrome::interactive_control(div().id("launch-worktree-base"), p, can_choose)
                        .debug_selector(|| "launch-worktree-base".into())
                        .max_w_full()
                        .px_2()
                        .py(px(3.))
                        .rounded(px(p.control_radius))
                        .bg(chrome::tonal(p, alpha::REST))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(if can_choose { p.text } else { p.muted }))
                        .child(div().min_w_0().truncate().child(label))
                        .child(
                            Icon::new(IconName::ChevronDown)
                                .size(px(icon_size::SM))
                                .flex_shrink_0()
                                .text_color(rgb(p.muted)),
                        )
                        .when(can_choose, |d| {
                            d.hover(|s| s.bg(rgb(p.selected))).on_click(cx.listener(
                                |this, event: &gpui::ClickEvent, window, cx| {
                                    this.extras.worktree.menu = Some(event.position());
                                    this.extras.worktree.other.open(window, cx);
                                    cx.notify();
                                },
                            ))
                        }),
                )
                .children(note.map(|note| {
                    div()
                        .debug_selector(|| "launch-worktree-note".into())
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.warning))
                        .child(note)
                })),
        )
    }

    /// The bases a worktree could start from, over everything.
    pub(in crate::ui) fn render_start_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let at = self.extras.worktree.menu?;
        let (bases, _) = self.worktree_bases().filter(|_| self.new_session)?;
        let p = self.palette();
        let picked = self.worktree_base();
        let here = bases.branch.clone().unwrap_or_else(|| "commit".into());
        let mut rows = vec![
            ("Automatic".to_owned(), "newest".to_owned(), None),
            (
                format!("{here} as it is here"),
                String::new(),
                Some("HEAD".to_owned()),
            ),
        ];
        if let Some(base) = &picked
            && base != "HEAD"
            && !bases.branches.contains(base)
        {
            rows.push((base.clone(), String::new(), Some(base.clone())));
        }
        rows.extend(
            bases
                .branches
                .iter()
                .map(|name| (name.clone(), String::new(), Some(name.clone()))),
        );
        let rows =
            rows.into_iter()
                .enumerate()
                .map(|(ix, (name, note, base))| {
                    let current = base == picked;
                    let selector = format!("launch-base-{ix}");
                    base_menu_row(("launch-base-row", ix), selector, name, note, current, p)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_start(base.clone(), window, cx)
                        }))
                });
        let menu = menu_surface("launch-base-menu", p)
            .w(px(BASE_MENU_WIDTH))
            .child(
                div()
                    .id("launch-base-list")
                    .max_h(px(BASE_LIST_HEIGHT))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(menu_divider(p))
            .child(
                div()
                    .debug_selector(|| "launch-base-input".into())
                    .p_1()
                    .child(Input::new(&self.extras.worktree.other.input).small()),
            );
        Some(menu_layer(
            "launch-base-backdrop",
            at,
            menu,
            menu_closer(cx, |this| this.extras.worktree.menu = None),
            window,
        ))
    }

    fn toggle_worktree(&mut self, cx: &mut Context<Self>) {
        let on = !self.worktree_requested();
        if let Some(start) = &mut self.tickets.start {
            start.worktree = on;
            self.sync_worktree_start(cx);
            cx.notify();
            return;
        }
        let (scope, project) = (self.project_scope.clone(), self.worktree_project());
        self.settings.set_isolated_worktree(&scope, &project, on);
        self.save_settings(cx);
        self.sync_worktree_start(cx);
    }

    /// The switch, as a row the whole of which toggles it.
    pub(in crate::ui) fn render_worktree_choice(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.worktree_offered() {
            return None;
        }
        let p = self.palette();
        let on = self.worktree_requested();
        let no_commits = self.no_commits();
        let busy = busy || no_commits;
        let detail: SharedString = if no_commits {
            "Needs a first commit".into()
        } else if on && self.queued_launch().is_some() {
            "The agent gets a branch of its own in a separate folder, made from the newest default branch when its turn comes."
                .into()
        } else if on {
            "The agent works on a branch of its own in a separate folder; the project folder stays as it is."
                .into()
        } else {
            "The agent works in the project folder itself.".into()
        };
        let row = chrome::interactive_control(div().id("launch-worktree"), p, !busy)
            .debug_selector(|| "launch-worktree".into())
            .w_full()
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
            });
        Some(
            div()
                .w_full()
                .max_w(px(PANEL_WIDTH))
                .flex()
                .flex_col()
                .child(row)
                .children(self.render_worktree_start(busy, cx)),
        )
    }
}
