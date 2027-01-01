//! Changes' Branch view: everything the reviewed branch changes compared
//! with its base, committed or not (`git.branchChanges`, `git.branchDiff`;
//! docs/branch-review.md).
//!
//! The base is the user's pick for the folder, else the target of the
//! branch's open pull request, else the hub's own choice. Changes opens here
//! when the branch has commits its base lacks, and on Changed otherwise,
//! unless the user picked a view for the folder before. Picks last while the
//! app runs. Hidden on a hub that cannot compare branches.
use super::*;
use crate::ui::sessions::session_menu::{menu_closer, menu_divider, menu_layer, menu_surface};
use gpui_component::{input::InputEvent, tooltip::Tooltip};
use std::collections::HashMap;
use wks_native::{
    kernel::methods,
    topology::hosts,
    workspace::git::{BranchBase, BranchChanges, BranchFile},
};

#[derive(Default)]
pub(in crate::ui) struct BranchUi {
    /// What the user picked for each folder reviewed.
    folders: HashMap<String, Picks>,
    /// The folder Changes just opened on, until its answer says which view
    /// to start with.
    pub opening: Option<String>,
    /// Repository-relative path whose diff is shown.
    pub selected: Option<String>,
    /// The last answer: the folder it is for, and what the branch changes.
    /// It stays up while the folder is read again.
    answer: Option<(String, Arc<BranchChanges>)>,
    /// The folder and base last asked for.
    asked: Option<(String, Option<String>)>,
    /// The `branch-changes` answer already used.
    seen: u64,
    /// A folder and its pull request's target branch, when the hub could
    /// not compare with that: it is left to choose instead.
    unusable: Option<(String, String)>,
    /// Where the base menu was opened.
    pub menu: Option<gpui::Point<gpui::Pixels>>,
    list_scroll: gpui::UniformListScrollHandle,
}

#[derive(Default)]
struct Picks {
    mode: Option<Mode>,
    /// As `git.branchChanges` takes it: a name, a full ref or a commit.
    base: Option<String>,
}

/// A base menu's field for a branch that is not listed; Enter chooses it.
pub(in crate::ui) struct BaseInput {
    pub input: Entity<InputState>,
    _watch: gpui::Subscription,
}

impl BaseInput {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Workspace>,
        choose: fn(&mut Workspace, String, &mut Window, &mut Context<Workspace>),
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Another branch"));
        let _watch = cx.subscribe_in(
            &input,
            window,
            move |this: &mut Workspace, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary: false } = event {
                    let typed = input.read(cx).value().trim().to_owned();
                    if !typed.is_empty() {
                        choose(this, typed, window, cx);
                    }
                }
            },
        );
        Self { input, _watch }
    }

    /// Empty and focused, as a menu opens with it.
    pub fn open(&self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
    }
}

/// How wide a base menu is.
pub(in crate::ui) const BASE_MENU_WIDTH: f32 = 280.;

/// One base in a menu of them, ticked when it is the one in use.
pub(in crate::ui) fn base_menu_row(
    id: impl Into<gpui::ElementId>,
    selector: String,
    name: String,
    note: String,
    current: bool,
    p: Palette,
) -> Stateful<Div> {
    chrome::interactive_control(div().id(id), p, true)
        .debug_selector(move || selector)
        .px_2()
        .py(px(5.))
        .rounded(px(p.control_radius))
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(scale::META))
        .text_color(rgb(p.text))
        .hover(|d| d.bg(rgb(p.selected)))
        .child(
            div()
                .size(px(icon_size::MD))
                .flex_shrink_0()
                .when(current, |d| {
                    d.child(
                        Icon::new(IconName::Check)
                            .size(px(icon_size::MD))
                            .text_color(rgb(p.accent)),
                    )
                }),
        )
        .child(div().flex_1().min_w_0().truncate().child(name))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(note),
        )
}

/// `1 commit`, `3 commits`.
fn commits(count: u64) -> String {
    match count {
        1 => "1 commit".into(),
        n => format!("{n} commits"),
    }
}

/// What a comment made in this view is made on.
pub(super) fn made_on(answer: &BranchChanges) -> Option<MadeOn> {
    let base = answer.base.as_ref()?;
    Some(MadeOn::Branch {
        head: answer.branch.clone(),
        base: base.name.clone(),
        commit: base.commit.clone(),
    })
}

/// What the branch is compared with, as the button names it.
fn base_label(base: Option<&BranchBase>) -> String {
    match base {
        Some(BranchBase {
            name: Some(name), ..
        }) => format!("vs {name}"),
        // Only a commit has no name: where the branch started.
        Some(_) => "since the agent started".into(),
        None => "Choose a base".into(),
    }
}

impl Workspace {
    /// The reviewed folder's hub can compare branches.
    pub(super) fn branch_supported(&self) -> bool {
        let cwd = self.review_paths().map(|(cwd, _)| cwd).unwrap_or_default();
        self.branch_supported_for(&cwd)
    }

    /// The hub of the machine `cwd` is on can compare branches. An owner may
    /// call everything, and the app's own hub lists nothing, so an older hub
    /// is only found by asking: what one machine's answered says nothing of
    /// another's.
    pub(super) fn branch_supported_for(&self, cwd: &str) -> bool {
        let slot = &self.view.workspace.branch_changes;
        let asked = match &slot.request {
            Some(WorkspaceRequest::BranchChanges { cwd, .. }) => fed::machine_of(cwd),
            _ => None,
        };
        self.view.may_call(methods::GIT_BRANCH_CHANGES)
            && self.view.may_call(methods::GIT_BRANCH_DIFF)
            && !(asked == fed::machine_of(cwd) && slot.failure().is_some_and(hosts::unsupported))
    }

    /// Show `cwd` in Changes, which just became the screen: on the view the
    /// user picked for it, else on the one its answer calls for.
    pub(in crate::ui) fn open_review(&mut self, cwd: &str, cx: &mut Context<Self>) {
        self.review.branch.menu = None;
        self.review.branch.opening = None;
        self.open_comments(cwd);
        if self.branch_supported_for(cwd) {
            match self.review.branch.folders.get(cwd).and_then(|f| f.mode) {
                Some(mode) => {
                    self.review.mode = mode;
                    if mode == Mode::Commits {
                        self.request(
                            WorkspaceRequest::Log {
                                cwd: cwd.to_owned(),
                            },
                            cx,
                        );
                    }
                }
                None => {
                    self.review.mode = Mode::Changed;
                    self.review.branch.opening = Some(cwd.to_owned());
                }
            }
        }
        self.reread_review(cwd, cx);
        self.fetch_review(cwd, false, cx);
    }

    /// Learn what the remote has, in the background: what is read again once
    /// it answers counts against that. The hub asks the remote only when it
    /// has not for a while, sooner when the user said `refresh`. A linked
    /// machine's repository is only read, so its counts are as last fetched
    /// there.
    pub(super) fn fetch_review(&mut self, cwd: &str, refresh: bool, cx: &mut Context<Self>) {
        if !self.view.shell.connected
            || !self.view.may_call(methods::GIT_FETCH)
            || fed::machine_of(cwd).is_some()
        {
            return;
        }
        self.command(
            Command::Request(
                WorkspaceRequest::Fetch {
                    cwd: cwd.to_owned(),
                    refresh,
                }
                .into(),
            ),
            cx,
        );
    }

    /// The remote answered: count against what it has.
    pub(super) fn finish_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.view.workspace.git_fetch.status() else {
            return;
        };
        if state.loading || state.number <= self.review.fetch_seen {
            return;
        }
        self.review.fetch_seen = state.number;
        let WorkspaceRequest::Fetch { cwd, .. } = state.request.clone() else {
            return;
        };
        let reached = self
            .view
            .workspace
            .git_fetch
            .ready()
            .is_some_and(|f| f.remote.is_some() && f.error.is_none());
        if reached && self.review_paths().is_some_and(|(shown, _)| shown == cwd) {
            self.reread_review(&cwd, cx);
        }
    }

    /// Why the counts are only as good as the last fetch.
    pub(super) fn fetch_problem(&self) -> Option<String> {
        let (cwd, _) = self.review_paths()?;
        let slot = &self.view.workspace.git_fetch;
        matches!(&slot.request, Some(WorkspaceRequest::Fetch { cwd: asked, .. }) if *asked == cwd)
            .then_some(())?;
        let fetched = slot.ready()?;
        let error = fetched.error.as_deref()?;
        let remote = fetched.remote.as_deref().unwrap_or("The remote");
        Some(format!("{remote} could not be asked: {error}"))
    }

    /// Read what changed in `cwd` again, for every view that lists it.
    pub(super) fn reread_review(&mut self, cwd: &str, cx: &mut Context<Self>) {
        self.review.watch.quiet = false;
        self.request(
            WorkspaceRequest::Changes {
                cwd: cwd.to_owned(),
            },
            cx,
        );
        if self.branch_supported_for(cwd) {
            self.read_branch(cwd, cx);
        }
    }

    /// The base to ask for: the user's pick, else the open pull request's
    /// target; `None` leaves it to the hub.
    fn wanted_base(&self, cwd: &str) -> Option<String> {
        self.review
            .branch
            .folders
            .get(cwd)
            .and_then(|f| f.base.clone())
            .or_else(|| self.pull_request_base(cwd).map(|(target, _)| target))
    }

    /// The target of the reviewed branch's open pull request, and its number.
    fn pull_request_base(&self, cwd: &str) -> Option<(String, u64)> {
        let link = self.branch_pull_request()?;
        let target = link.target_branch;
        let usable = !target.is_empty()
            && self.review_status_for(cwd).is_some()
            && self
                .review
                .branch
                .unusable
                .as_ref()
                .is_none_or(|(c, t)| c != cwd || *t != target);
        usable.then_some((target, link.number))
    }

    /// A background read: it leaves the page's notice alone.
    pub(super) fn read_branch(&mut self, cwd: &str, cx: &mut Context<Self>) {
        let base = self.wanted_base(cwd);
        self.review.branch.asked = Some((cwd.to_owned(), base.clone()));
        self.command(
            Command::Request(
                WorkspaceRequest::BranchChanges {
                    cwd: cwd.to_owned(),
                    base,
                }
                .into(),
            ),
            cx,
        );
    }

    /// A base typed in the menu's field.
    pub(in crate::ui) fn typed_base(
        this: &mut Self,
        base: String,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if this.review.branch.menu.is_some() {
            this.choose_base(Some(base), cx);
        }
    }

    fn choose_base(&mut self, base: Option<String>, cx: &mut Context<Self>) {
        self.review.branch.menu = None;
        cx.notify();
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        self.review
            .branch
            .folders
            .entry(cwd.clone())
            .or_default()
            .base = base;
        self.read_branch(&cwd, cx);
    }

    /// What the reviewed folder's branch changes, as last answered.
    pub(in crate::ui) fn branch_answer(&self) -> Option<&Arc<BranchChanges>> {
        let (cwd, _) = self.review_paths()?;
        self.review
            .branch
            .answer
            .as_ref()
            .filter(|(c, _)| *c == cwd)
            .map(|(_, answer)| answer)
    }

    /// The user picked a view: Changes opens on it for this folder.
    pub(super) fn pick_review_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if let Some((cwd, _)) = self.review_paths() {
            self.review.branch.folders.entry(cwd).or_default().mode = Some(mode);
        }
        self.set_review_mode(mode, cx);
    }

    /// After each view update: take a new answer, ask again when the base to
    /// compare with changed, and settle which view Changes opens on.
    pub(super) fn sync_branch(&mut self, cx: &mut Context<Self>) {
        if !self.branch_supported() {
            self.review.branch.menu = None;
            if self.review.branch.opening.is_some() || self.review.mode == Mode::Branch {
                self.set_review_mode(Mode::Changed, cx);
            }
            return;
        }
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        let slot = &self.view.workspace.branch_changes;
        let settled = slot
            .status()
            .filter(|s| !s.loading && s.number > self.review.branch.seen)
            .and_then(|s| match s.request {
                WorkspaceRequest::BranchChanges { cwd, base } => {
                    Some((s.number, cwd.clone(), base.clone(), slot.value.clone()))
                }
                _ => None,
            });
        let (mut fresh, mut failed) = (false, false);
        if let Some((number, asked, base, value)) = settled {
            self.review.branch.seen = number;
            // A pull request can target a branch this checkout never fetched.
            let unusable = value.as_ref().is_none_or(|v| v.problem.is_some());
            if unusable
                && let Some((target, _)) = self.pull_request_base(&asked)
                && base.as_ref() == Some(&target)
                && self.wanted_base(&asked) == base
                && self
                    .review
                    .branch
                    .folders
                    .get(&asked)
                    .is_none_or(|f| f.base.is_none())
            {
                self.review.branch.unusable = Some((asked, target));
            } else if let Some(value) = value {
                fresh = asked == cwd;
                self.review.branch.answer = Some((asked, value));
            } else {
                failed = asked == cwd;
            }
        }
        if fresh {
            self.check_branch_comments();
        }
        // A pull request was found, opened or closed since the last read.
        if self
            .review
            .branch
            .asked
            .as_ref()
            .is_some_and(|(asked, base)| *asked == cwd && *base != self.wanted_base(&cwd))
        {
            self.read_branch(&cwd, cx);
        }
        if self.review.branch.opening.as_ref() == Some(&cwd) {
            let ahead = self
                .branch_answer()
                .map(|answer| answer.base.as_ref().is_some_and(|b| b.ahead > 0));
            match ahead {
                Some(true) => self.set_review_mode(Mode::Branch, cx),
                Some(false) => self.set_review_mode(Mode::Changed, cx),
                None if failed => self.set_review_mode(Mode::Changed, cx),
                None => {}
            }
        } else if fresh && self.review.mode == Mode::Branch {
            self.show_branch_file(None, cx);
        }
    }

    /// Show `path`'s diff, or the one being read when it is still there, or
    /// the first.
    pub(super) fn show_branch_file(&mut self, path: Option<&str>, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.review_paths() else {
            return;
        };
        let Some(answer) = self.branch_answer().cloned() else {
            return;
        };
        let find = |path: &str| answer.files.iter().find(|f| f.path == path);
        let file = path
            .and_then(find)
            .or_else(|| self.review.branch.selected.as_deref().and_then(find))
            // Coming from Changed: the same file, when the branch has it.
            .or_else(|| self.review.selected.as_deref().and_then(find))
            .or_else(|| answer.files.first());
        self.review.branch.selected = file.map(|f| f.path.clone());
        cx.notify();
        let (Some(file), Some(base)) = (file, &answer.base) else {
            return;
        };
        let request = WorkspaceRequest::BranchDiff {
            cwd,
            commit: base.commit.clone(),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            untracked: file.untracked,
        };
        self.read_diff(request, cx);
    }

    pub(super) fn render_branch_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let panel = self.diff_panel_shell();
        let answer = self.branch_answer().cloned();
        let file = answer.as_ref().and_then(|answer| {
            let selected = self.review.branch.selected.as_ref()?;
            answer.files.iter().find(|f| &f.path == selected).cloned()
        });
        let Some(file) = file else {
            let text = match &answer {
                None if self.view.workspace.branch_changes.failure().is_some() => {
                    "This branch could not be compared.".to_owned()
                }
                None => "Reading the branch…".into(),
                Some(answer) => match (&answer.problem, &answer.base) {
                    (Some(problem), _) => format!("{problem}."),
                    (None, Some(BranchBase { name: Some(n), .. })) if answer.files.is_empty() => {
                        format!("Nothing here differs from {n}.")
                    }
                    (None, _) if answer.files.is_empty() => {
                        "Nothing has changed since this branch started.".into()
                    }
                    _ => "Choose a changed file on the right to see its diff.".into(),
                },
            };
            return panel.child(self.diff_placeholder(text));
        };
        let state = Some(&self.view.workspace.diff)
            .filter(|s| matches!(&s.request, Some(WorkspaceRequest::BranchDiff { path, .. }) if path == &file.path))
            .cloned();
        let parsed = self.parsed_diff(state.as_ref(), cx);
        let target = (file.letter != 'D')
            .then(|| {
                let (_, root) = self.review_paths()?;
                links::join_within(&root, &file.path)
            })
            .flatten();
        let header = self
            .diff_file_header(
                Some(file.letter),
                &file.path,
                parsed.as_ref(),
                file.added.zip(file.deleted),
            )
            .child(self.open_file_button(target.clone(), self.line_to_open(parsed.as_ref()), cx));
        self.diff_body(
            panel.child(header),
            state.as_ref(),
            parsed,
            "Open the file to see all of it.",
            target,
            answer
                .as_deref()
                .and_then(made_on)
                .map(|made_on| (made_on, Some(file.path.as_str()))),
            cx,
        )
    }

    /// The base and totals above the files.
    pub(super) fn render_branch_list(&mut self, card: Div, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let muted = |text: SharedString| {
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let Some(answer) = self.branch_answer().cloned() else {
            return card.child(div().px_3().py_2().child(
                if self.view.workspace.branch_changes.failure().is_some() {
                    self.feature_message("branch-changes")
                } else {
                    muted("Reading the branch…".into())
                },
            ));
        };
        let base = answer.base.as_ref();
        let picker = chrome::interactive_control(div().id("review-base"), p, true)
            .debug_selector(|| "review-base".into())
            .min_w_0()
            .px_2()
            .py(px(3.))
            .rounded(px(p.control_radius))
            .bg(chrome::tonal(p, alpha::REST))
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(scale::META))
            .text_color(rgb(p.text))
            .hover(|s| s.bg(rgb(p.selected)))
            .child(div().min_w_0().truncate().child(base_label(base)))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(icon_size::SM))
                    .flex_shrink_0()
                    .text_color(rgb(p.muted)),
            )
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                this.review.branch.menu = Some(event.position());
                this.extras.review_base.open(window, cx);
                cx.notify();
            }));
        let (added, deleted) = answer.files.iter().fold((0, 0), |(a, d), f| {
            (a + f.added.unwrap_or(0), d + f.deleted.unwrap_or(0))
        });
        let header = div()
            .px_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(picker)
                    .when_some(base, |d, base| {
                        d.child(muted(commits(base.ahead).into()).flex_shrink_0())
                    }),
            )
            .when(!answer.files.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(muted(
                            match answer.files.len() {
                                1 => "1 file".to_owned(),
                                n => format!("{n} files"),
                            }
                            .into(),
                        ))
                        .child(line_counts(added, deleted, scale::CAPTION, p)),
                )
            });
        let card = card
            .child(header)
            .children(answer.problem.as_ref().map(|problem| {
                div().px_3().child(chrome::notice_line(
                    format!("{problem}."),
                    chrome::Tone::Info,
                    p,
                ))
            }));
        // A failed re-read says so above what it could not refresh.
        let card = card.when(
            self.view.workspace.branch_changes.failure().is_some(),
            |d| {
                d.child(
                    div()
                        .px_3()
                        .pb_2()
                        .child(self.feature_message("branch-changes")),
                )
            },
        );
        if answer.files.is_empty() {
            return card.when(answer.problem.is_none(), |d| {
                d.child(div().px_3().child(muted("No changes.".into())))
            });
        }
        let rows = answer.clone();
        card.child(
            uniform_list(
                "review-branch-files",
                rows.files.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|ix| this.branch_row(ix, &rows.files[ix], cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.review.branch.list_scroll.clone())
            .debug_selector(|| "review-branch-files".into())
            .flex_1()
            .min_h_0(),
        )
        .when(answer.truncated, |d| {
            d.child(div().p_3().child(chrome::notice_line(
                format!("Showing the first {} files.", answer.files.len()),
                chrome::Tone::Info,
                p,
            )))
        })
    }

    fn branch_row(
        &mut self,
        ix: usize,
        file: &BranchFile,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let active = self.review.branch.selected.as_ref() == Some(&file.path);
        let clicked = file.path.clone();
        file_row(
            ("review-branch-file", ix),
            format!("review-branch-file-{}", file.path),
            &file.path,
            active,
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.extras.notice.clear();
            this.show_branch_file(Some(&clicked), cx)
        }))
        .when(file.uncommitted, |d| {
            d.child(
                div()
                    .id(("review-uncommitted", ix))
                    .debug_selector({
                        let name = format!("review-uncommitted-{}", file.path);
                        move || name
                    })
                    .size(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(p.warning))
                    .tooltip(|window, cx| Tooltip::new("Not committed yet").build(window, cx)),
            )
        })
        .when_some(file.added.zip(file.deleted), |d, (added, deleted)| {
            d.child(line_counts(added, deleted, scale::OVERLINE, p))
        })
        .child(file_letter(file.letter, p))
    }

    /// The bases to compare with, over everything.
    pub(in crate::ui) fn render_base_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let at = self.review.branch.menu?;
        let (cwd, _) = self.review_paths()?;
        let answer = self.branch_answer()?.clone();
        let p = self.palette();
        let picked = self
            .review
            .branch
            .folders
            .get(&cwd)
            .and_then(|f| f.base.clone());
        let automatic = match self.pull_request_base(&cwd) {
            Some((_, number)) => format!("pull request #{number}"),
            None => "closest".into(),
        };
        let mut rows = vec![("Automatic".to_owned(), automatic, None)];
        // One that was typed is listed too, so it shows as the one in use.
        if let Some(base) = &picked
            && !answer.bases.iter().any(|b| b.asked() == base)
        {
            rows.push((base.clone(), String::new(), Some(base.clone())));
        }
        rows.extend(answer.bases.iter().map(|base| {
            let name = base.name.clone().unwrap_or_else(|| {
                let short: String = base.commit.chars().take(7).collect();
                format!("Agent’s start · {short}")
            });
            (name, commits(base.ahead), Some(base.asked().to_owned()))
        }));
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(ix, (name, note, base))| {
                let current = base == picked;
                let selector = format!("review-base-{ix}");
                base_menu_row(("review-base-row", ix), selector, name, note, current, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_base(base.clone(), cx)))
            });
        let menu = menu_surface("review-base-menu", p)
            .w(px(BASE_MENU_WIDTH))
            .children(rows)
            .child(menu_divider(p))
            .child(
                div()
                    .debug_selector(|| "review-base-input".into())
                    .p_1()
                    .child(Input::new(&self.extras.review_base.input).small()),
            );
        Some(menu_layer(
            "review-base-backdrop",
            at,
            menu,
            menu_closer(cx, |this| this.review.branch.menu = None),
            window,
        ))
    }
}

/// Added and deleted lines.
fn line_counts(added: u64, deleted: u64, size: f32, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .gap_1()
        .font_family(mono_font())
        .text_size(px(size))
        .child(div().text_color(rgb(p.success)).child(format!("+{added}")))
        .child(div().text_color(rgb(p.error)).child(format!("−{deleted}")))
}
