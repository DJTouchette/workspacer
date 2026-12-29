//! Review's Create pull request: the branch under review, proposed as a pull
//! request on its remote's provider.
//!
//! When the branch, its upstream, ahead/behind or the commit checked out
//! changes, Review asks the hub for a draft (`pr.draft`: a title and
//! description from the commits the base lacks) and for the branch's open
//! pull request (`pr.forBranch`, in Review's own slot). The header then
//! offers "Open pull request #N" for an open one, or "Create pull request"
//! when the draft names no problem (a detached HEAD, the default branch,
//! nothing to propose). The form replaces the diff: title, description,
//! base (the default branch unless changed) and draft. "Write with AI" asks
//! the hub's model for the title and description, and Undo brings back what
//! they replaced. What the user wrote is kept per branch until the pull
//! request is opened. Submitting calls
//! `pr.create`, which publishes the branch first when its remote lacks
//! commits and links the selected session when it works in this folder.
//! Nothing is asked or shown unless the connection may call `pr.create`.
//! The lookup is also re-asked, at most every [`LOOKUP_EVERY`], when Review
//! opens or the window regains focus, so a pull request merged or closed in
//! the browser shows as such.
use super::*;
use gpui_component::{Disableable, switch::Switch};
use wks_native::kernel::methods;
use wks_native::workspace::pr_review::Item;
use wks_native::workspace::pull_requests::{Link, Opened, Proposal};
use wks_native::workspace::requests::PrCreate;

/// The least time between two lookups that only refresh (Review opened,
/// the window focused); a moved branch always asks at once.
pub(in crate::ui) const LOOKUP_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// What a draft and lookup were asked for: the folder, then the branch,
/// upstream, ahead, behind and commit. A change of any of them re-asks; the
/// file count does not.
type Asked = (String, String, Option<String>, u64, u64, Option<String>);

/// A title and a description.
type Words = (String, String);

/// What the form's boxes hold.
struct Filled {
    /// The folder and branch they are for.
    branch: (String, String),
    /// What was put there; anything else is the user's own.
    words: Words,
}

#[derive(Default)]
pub(in crate::ui) struct PrUi {
    asked: Option<Asked>,
    /// The form is open for this folder and branch.
    pub open: Option<(String, String)>,
    /// Open the pull request as a draft.
    pub draft: bool,
    filled: Option<Filled>,
    /// What the user wrote for branches the form is not showing.
    kept: std::collections::HashMap<(String, String), Words>,
    /// Asked the model to write it, over these words.
    writing: Option<Words>,
    /// The last `pr-write` answer acted on.
    write_seen: u64,
    /// What the model's words replaced.
    replaced: Option<Words>,
    /// The last `pr-create` answer acted on.
    create_seen: u64,
    /// The pull request the last create opened or found: its folder,
    /// branch and answer number.
    opened: Option<(String, String, u64, Link)>,
    /// When the branch's pull request was last asked for (the executor's
    /// clock).
    looked_up: Option<std::time::Instant>,
}

/// What the header offers.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum PrOffer {
    Open(Box<Link>),
    Create,
}

impl Workspace {
    /// Review may propose pull requests on this connection.
    fn may_propose(&self) -> bool {
        self.view.may_call(methods::PR_CREATE)
            && self.view.may_call(methods::PR_DRAFT)
            && self.view.may_call(methods::PR_FOR_BRANCH)
    }

    /// The reviewed folder and branch. Not a linked machine's: its pull
    /// requests are found and opened there.
    fn reviewed_branch(&self) -> Option<(String, String)> {
        let status = (self.review_status()).filter(|s| fed::machine_of(&s.cwd).is_none())?;
        Some((status.cwd.clone(), status.branch.clone()?))
    }

    /// After each status answer: close a form opened for another branch,
    /// and ask for a draft and the open pull request when the branch moved.
    pub(super) fn sync_pr_proposal(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.review.status.as_ref() else {
            return;
        };
        let current = (status.branch.clone())
            .filter(|_| fed::machine_of(&status.cwd).is_none())
            .map(|b| (status.cwd.clone(), b));
        if self.review.pr.open.is_some() && self.review.pr.open != current {
            self.review.pr.open = None;
        }
        if !self.may_propose() || !self.view.shell.connected {
            return;
        }
        let Some((cwd, branch)) = current else {
            return;
        };
        let asked = (
            cwd.clone(),
            branch,
            status.upstream.clone(),
            status.ahead,
            status.behind,
            status.head.clone(),
        );
        if self.review.pr.asked.as_ref() == Some(&asked) {
            return;
        }
        self.review.pr.asked = Some(asked);
        self.review.pr.looked_up = Some(cx.background_executor().now());
        // Background reads: they leave the page's notice alone.
        for request in [
            WorkspaceRequest::PrDraft { cwd: cwd.clone() },
            WorkspaceRequest::ReviewPrBranch { cwd },
        ] {
            self.command(Command::Request(request.into()), cx);
        }
    }

    /// Ask again for the reviewed branch's pull request when Review is
    /// showing and the last lookup is older than [`LOOKUP_EVERY`]: Review
    /// opened, or the window regained focus.
    pub(in crate::ui) fn refresh_pr_lookup(&mut self, cx: &mut Context<Self>) {
        if self.screen != Screen::Changes
            || !self.may_propose()
            || !self.view.shell.connected
            || self.view.loading("review-pr-branch")
        {
            return;
        }
        let Some((cwd, _)) = self.reviewed_branch() else {
            return;
        };
        let now = cx.background_executor().now();
        if self
            .review
            .pr
            .looked_up
            .is_some_and(|at| now.saturating_duration_since(at) < LOOKUP_EVERY)
        {
            return;
        }
        self.review.pr.looked_up = Some(now);
        self.command(
            Command::Request(WorkspaceRequest::ReviewPrBranch { cwd }.into()),
            cx,
        );
    }

    /// The draft for the reviewed branch; a draft about another branch (the
    /// checkout moved since it was asked) is ignored.
    fn pr_proposal(&self) -> Option<&Proposal> {
        let (cwd, branch) = self.reviewed_branch()?;
        let slot = &self.view.workspace.pr_draft;
        matches!(&slot.request, Some(WorkspaceRequest::PrDraft { cwd: asked }) if asked == &cwd)
            .then_some(())?;
        slot.value
            .as_deref()
            .filter(|draft| draft.branch.as_deref() == Some(branch.as_str()))
    }

    /// The reviewed branch's open pull request: the lookup's answer when it
    /// is newer than the last create, else what that create returned.
    pub(super) fn branch_pull_request(&self) -> Option<Link> {
        let (cwd, branch) = self.reviewed_branch()?;
        let slot = &self.view.workspace.review_pr_branch;
        let fresh = matches!(&slot.request, Some(WorkspaceRequest::ReviewPrBranch { cwd: asked }) if asked == &cwd)
            .then_some(slot.value.as_deref())
            .flatten()
            .filter(|lookup| lookup.branch.as_deref().is_none_or(|b| b == branch));
        let opened = self
            .review
            .pr
            .opened
            .as_ref()
            .filter(|(c, b, ..)| c == &cwd && b == &branch);
        match (fresh, opened) {
            (Some(lookup), Some((.., number, link))) => {
                if slot.number > *number && !slot.loading {
                    lookup.pull_request.clone()
                } else {
                    Some(link.clone())
                }
            }
            (Some(lookup), None) => lookup.pull_request.clone(),
            (None, Some((.., link))) => Some(link.clone()),
            (None, None) => None,
        }
    }

    pub(in crate::ui) fn pr_offer(&self) -> Option<PrOffer> {
        if !self.may_propose() {
            return None;
        }
        if let Some(link) = self.branch_pull_request() {
            return Some(PrOffer::Open(Box::new(link)));
        }
        self.pr_proposal()
            .filter(|draft| draft.problem.is_none())
            .map(|_| PrOffer::Create)
    }

    /// The form is open on the reviewed branch.
    pub(in crate::ui) fn pr_form_open(&self) -> bool {
        self.review.pr.open.is_some() && self.review.pr.open == self.reviewed_branch()
    }

    fn open_pr_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.pr_proposal().cloned() else {
            return;
        };
        let Some(branch) = self.reviewed_branch() else {
            return;
        };
        let base = draft
            .default_branch
            .clone()
            .or(draft.base.clone())
            .unwrap_or_default();
        self.keep_pr_words(cx);
        let words = (draft.title.clone(), draft.body.clone());
        let shown = self.review.pr.kept.remove(&branch);
        self.set_pr_words(shown.as_ref().unwrap_or(&words), window, cx);
        // As the box holds it, which may have normalized it.
        let words = if shown.is_some() {
            words
        } else {
            self.pr_words(cx)
        };
        self.review.pr.filled = Some(Filled {
            branch: branch.clone(),
            words,
        });
        self.review.pr.writing = None;
        self.review.pr.replaced = None;
        self.extras.pr_base.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(base, window, cx);
        });
        self.review.pr.open = Some(branch);
        self.review.pr.draft = false;
        self.extras
            .pr_title
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn pr_words(&self, cx: &App) -> Words {
        (
            self.extras.pr_title.read(cx).value().to_string(),
            self.extras.pr_body.read(cx).value().to_string(),
        )
    }

    fn set_pr_words(&mut self, words: &Words, window: &mut Window, cx: &mut Context<Self>) {
        for (input, text) in [
            (&self.extras.pr_title, &words.0),
            (&self.extras.pr_body, &words.1),
        ] {
            input.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        }
    }

    /// Put away what the user wrote in the form, if they did.
    fn keep_pr_words(&mut self, cx: &mut Context<Self>) {
        let words = self.pr_words(cx);
        if let Some(filled) = self.review.pr.filled.take()
            && filled.words != words
        {
            self.review.pr.kept.insert(filled.branch, words);
        }
    }

    /// Have the hub's model write the title and description.
    fn write_pr(&mut self, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.review.pr.open.clone() else {
            return;
        };
        if self.view.loading("pr-write") {
            return;
        }
        let base = self.extras.pr_base.read(cx).value().trim().to_owned();
        self.review.pr.writing = Some(self.pr_words(cx));
        self.request(
            WorkspaceRequest::PrWrite {
                cwd,
                base: (!base.is_empty()).then_some(base),
            },
            cx,
        );
    }

    /// The model answered: its words go in the form it was asked from, unless
    /// the user has been writing there meanwhile.
    pub(super) fn finish_pr_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slot = &self.view.workspace.pr_write;
        if slot.loading || slot.number <= self.review.pr.write_seen {
            return;
        }
        self.review.pr.write_seen = slot.number;
        let answer = slot.value.clone().filter(|_| slot.error.is_none());
        // Closed, or opened again, since: nobody waits for it.
        let Some(asked) = self.review.pr.writing.take() else {
            return;
        };
        let (Some(answer), Some((_, branch))) = (answer, self.review.pr.open.clone()) else {
            return;
        };
        if let Some(why) = answer.model_error.as_ref().or(answer.problem.as_ref()) {
            self.extras.notice = format!("The description could not be written: {why}");
        } else if answer.branch.as_deref() != Some(branch.as_str()) {
            self.extras.notice =
                "The description could not be written: another branch is checked out.".into();
        } else if self.pr_words(cx) != asked {
            self.extras.notice = "Your edits were kept, so the AI’s text was not used.".into();
        } else {
            self.set_pr_words(&(answer.title.clone(), answer.body.clone()), window, cx);
            self.review.pr.replaced = Some(asked);
        }
        cx.notify();
    }

    fn undo_pr_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(words) = self.review.pr.replaced.take() {
            self.set_pr_words(&words, window, cx);
        }
        cx.notify();
    }

    fn close_pr_form(&mut self, cx: &mut Context<Self>) {
        self.review.pr.open = None;
        cx.notify();
    }

    /// Put the form away, with its words, and go to the uncommitted files.
    fn commit_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_pr_form(cx);
        self.pick_review_mode(Mode::Changed, cx);
        if !self.settings.review_panel {
            self.settings.review_panel = true;
            self.save_settings(cx);
        }
        self.extras
            .commit_message
            .update(cx, |input, cx| input.focus(window, cx));
    }

    fn submit_pr(&mut self, cx: &mut Context<Self>) {
        if self.view.loading("pr-create") {
            return;
        }
        let Some((cwd, branch)) = self.review.pr.open.clone() else {
            return;
        };
        let title = self.extras.pr_title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            self.extras.notice = "Write a title first.".into();
            cx.notify();
            return;
        }
        let body = self.extras.pr_body.read(cx).value().to_string();
        let base = self.extras.pr_base.read(cx).value().trim().to_owned();
        // The selected session is linked when it works in this folder.
        let session = self
            .selected_session()
            .filter(|s| s.cwd.as_str() == cwd)
            .map(|s| s.id.to_string());
        self.request(
            WorkspaceRequest::PrCreate(PrCreate {
                cwd,
                branch,
                title,
                body,
                base: (!base.is_empty()).then_some(base),
                draft: self.review.pr.draft,
                session,
            }),
            cx,
        );
    }

    /// A create answered: remember the pull request, close the form,
    /// re-read the status (the branch may now be published) and say so.
    pub(super) fn finish_pr_create(&mut self, cx: &mut Context<Self>) {
        let slot = &self.view.workspace.pr_create;
        let Some(state) = slot.status() else {
            return;
        };
        if state.loading || state.number <= self.review.pr.create_seen {
            return;
        }
        self.review.pr.create_seen = state.number;
        let number = state.number;
        let failed = state.error.is_some();
        let Some(WorkspaceRequest::PrCreate(create)) = slot.request.clone() else {
            return;
        };
        let opened: Option<Opened> = slot.value.as_deref().cloned();
        if failed {
            return;
        }
        // The branch the pull request is from, which need not be the one
        // checked out now (the agent may have switched while it ran): the
        // provider's answer, else the branch the form was opened on.
        let branch = opened
            .as_ref()
            .map(|o| o.pull_request.source_branch.clone())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| create.branch.clone());
        // A form since opened on another branch stays open, with its words.
        let from = (create.cwd.clone(), create.branch.clone());
        if self.review.pr.open.as_ref() == Some(&from) {
            self.review.pr.open = None;
        }
        if self
            .review
            .pr
            .filled
            .as_ref()
            .is_some_and(|f| f.branch == from)
        {
            self.review.pr.filled = None;
        }
        self.review.pr.kept.remove(&from);
        self.reread_review(&create.cwd, cx);
        let Some(opened) = opened else {
            self.extras.notice = "The hub opened the pull request but did not say which.".into();
            return;
        };
        let short = opened.pull_request.short();
        let mut notice = if opened.created {
            format!("Opened pull request {short}.")
        } else {
            format!("Pull request {short} was already open for this branch.")
        };
        if let Some(error) = &opened.push_error {
            notice.push_str(&format!(" New commits were not pushed: {error}"));
        }
        if let Some(error) = &opened.link_error {
            notice.push_str(&format!(" It was not linked to the session: {error}"));
        }
        self.extras.notice = notice;
        if !branch.is_empty() {
            self.review.pr.opened = Some((create.cwd, branch, number, opened.pull_request));
        }
    }

    /// The branch's pull request, in the app: the session's own page when it
    /// is linked to it, else as the Pull requests page shows one.
    fn open_branch_pull_request(
        &mut self,
        link: &Link,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let linked = self
            .selected_session()
            .and_then(|session| session.pull_request.as_ref())
            .is_some_and(|linked| linked.url == link.url);
        if linked {
            self.open_feature(Screen::PullRequest, window, cx);
        } else if self.view.may_call(methods::PR_GET) && self.view.may_call(methods::PR_THREADS) {
            let item = Item {
                link: link.clone(),
                created_at: 0,
                projects: self
                    .reviewed_branch()
                    .map(|(cwd, _)| cwd)
                    .into_iter()
                    .collect(),
            };
            let asked = item.clone();
            if self.ask_window(window, cx, move |this, window, cx| {
                this.reviews.selected = Some(asked);
                this.open_feature(Screen::PullRequests, window, cx);
            }) {
                return;
            }
            self.reviews.selected = Some(item);
            self.open_feature(Screen::PullRequests, window, cx);
        } else {
            cx.open_url(&link.url);
        }
    }

    /// The header's pull request action, when there is one.
    pub(super) fn render_pr_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        match self.pr_offer()? {
            PrOffer::Open(link) => Some(
                self.button(
                    "review-open-pr",
                    format!("Open pull request {}", link.short()),
                    true,
                )
                .debug_selector(|| "review-open-pr".into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_branch_pull_request(&link, window, cx)
                })),
            ),
            PrOffer::Create => {
                let enabled = self.view.shell.connected && !self.pr_form_open();
                Some(
                    self.button("review-create-pr", "Create pull request", enabled)
                        .debug_selector(|| "review-create-pr".into())
                        .when(enabled, |d| {
                            d.on_click(
                                cx.listener(|this, _, window, cx| this.open_pr_form(window, cx)),
                            )
                        }),
                )
            }
        }
    }

    fn pr_field(&self, label: &'static str, id: &'static str, input: impl IntoElement) -> Div {
        let p = self.palette();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(chrome::scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child(label),
            )
            .child(div().debug_selector(move || id.into()).child(input))
    }

    /// The form, in the diff's place.
    pub(super) fn render_pr_form(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let (_, branch) = self.review.pr.open.clone().unwrap_or_default();
        let draft = self.pr_proposal();
        let creating = self.view.loading("pr-create");
        let writing = self.view.loading("pr-write");
        let can_write = self.view.shell.connected && !creating && !writing;
        let can_undo = self.review.pr.replaced.is_some() && !creating && !writing;
        let remote = draft
            .and_then(|d| d.remote.clone())
            .unwrap_or_else(|| "its remote".into());
        // The hub publishes the branch first when its remote lacks commits.
        let publishes = self
            .review_status()
            .is_some_and(|s| s.upstream.is_none() || s.ahead > 0);
        let left_out = self.review_changes().len();
        let draft_on = self.review.pr.draft;
        let can_submit = self.view.shell.connected && !creating;
        self.diff_panel_shell()
            .debug_selector(|| "review-pr-form".into())
            .child(
                div()
                    .id("review-pr-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(chrome::scale::SUBTITLE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Create pull request"),
                            )
                            .child(
                                div()
                                    .text_size(px(chrome::scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(format!("From {branch}")),
                            ),
                    )
                    .child(self.pr_field(
                        "Title",
                        "review-pr-title",
                        Input::new(&self.extras.pr_title).small(),
                    ))
                    .child(self.pr_field(
                        "Description",
                        "review-pr-body",
                        Input::new(&self.extras.pr_body).small(),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                self.quiet_button(
                                    "review-pr-write",
                                    if writing {
                                        "Writing…"
                                    } else {
                                        "Write with AI"
                                    },
                                    IconName::Bot,
                                    can_write,
                                )
                                .debug_selector(|| "review-pr-write".into())
                                .when(can_write, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| this.write_pr(cx)))
                                }),
                            )
                            .when(can_undo, |d| {
                                d.child(
                                    self.quiet_button(
                                        "review-pr-write-undo",
                                        "Undo",
                                        IconName::Undo,
                                        true,
                                    )
                                    .debug_selector(|| "review-pr-write-undo".into())
                                    .on_click(cx.listener(
                                        |this, _, window, cx| this.undo_pr_write(window, cx),
                                    )),
                                )
                            }),
                    )
                    .children(
                        self.view
                            .workspace
                            .pr_write
                            .failure()
                            .map(|_| self.feature_message("pr-write")),
                    )
                    .child(self.pr_field(
                        "Base branch",
                        "review-pr-base",
                        Input::new(&self.extras.pr_base).small(),
                    ))
                    .child(
                        chrome::interactive_control(div().id("review-pr-draft"), p, !creating)
                            .debug_selector(|| "review-pr-draft".into())
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(chrome::scale::BODY))
                                    .child("Open as a draft"),
                            )
                            .child(
                                Switch::new("review-pr-draft-switch")
                                    .checked(draft_on)
                                    .disabled(creating),
                            )
                            .when(!creating, |d| {
                                d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                    this.review.pr.draft = !this.review.pr.draft;
                                    cx.notify();
                                }))
                            }),
                    )
                    .when(left_out > 0, |d| {
                        d.child(
                            div()
                                .debug_selector(|| "review-pr-uncommitted".into())
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    chrome::notice_line(
                                        match left_out {
                                            1 => "1 uncommitted file will not be included."
                                                .to_owned(),
                                            n => format!(
                                                "{n} uncommitted files will not be included."
                                            ),
                                        },
                                        chrome::Tone::Warning,
                                        p,
                                    )
                                    .flex_1()
                                    .min_w_0(),
                                )
                                .child(
                                    self.small_action(
                                        "review-pr-commit-first",
                                        "Commit them first",
                                        !creating,
                                    )
                                    .debug_selector(|| "review-pr-commit-first".into())
                                    .when(!creating, |d| {
                                        d.on_click(cx.listener(|this, _, window, cx| {
                                            this.commit_first(window, cx)
                                        }))
                                    }),
                                ),
                        )
                    })
                    .when(publishes, |d| {
                        d.child(
                            chrome::notice_line(
                                format!("{branch} will be published to {remote} first."),
                                chrome::Tone::Info,
                                p,
                            )
                            .debug_selector(|| "review-pr-publish".into()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                self.button("review-pr-cancel", "Cancel", !creating)
                                    .debug_selector(|| "review-pr-cancel".into())
                                    .when(!creating, |d| {
                                        d.on_click(
                                            cx.listener(|this, _, _, cx| this.close_pr_form(cx)),
                                        )
                                    }),
                            )
                            .child(
                                self.primary_button(
                                    "review-pr-submit",
                                    if creating {
                                        "Creating…"
                                    } else {
                                        "Create pull request"
                                    },
                                    can_submit,
                                )
                                .debug_selector(|| "review-pr-submit".into())
                                .when(can_submit, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| this.submit_pr(cx)))
                                }),
                            ),
                    ),
            )
    }
}
