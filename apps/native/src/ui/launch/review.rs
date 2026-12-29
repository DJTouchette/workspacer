//! "Review with an agent": the New session form, filled in to review one
//! pull request, for the user to look over. Nothing starts until they press
//! Start. The hub checks the pull request's head out in a worktree of its own
//! and links the session to it as a reviewer (`launch.spawn
//! {reviewPullRequest}`). What is checked out is somebody else's, so the form
//! says what is kept from running and what is not.
use super::*;
use wks_native::workspace::{
    pr_review::{Item, review_brief},
    pull_requests::{Details, Target},
};

/// Bytes of a session name made from a pull request.
const LABEL: usize = 100;

/// What the hub keeps from running, and what remains.
const KEPT: &str = "Opened at its latest commit in a separate folder. Project setup, git hooks, and the agent settings, hooks and MCP servers in the pull request are not run or loaded.";
const REMAINS: &str = "This is somebody else's code. The agent reads it, and anything you let it run there, such as tests or build scripts, runs as you. Your own global hooks and settings still apply. The agent may still read instruction files such as CLAUDE.md in the pull request.";
const FULL_ACCESS: &str = "Full access lets the agent run anything here without asking you.";

/// What the open form was filled in with.
pub(in crate::ui) struct ReviewStart {
    pr: Target,
    name: String,
    /// The message as filled in, to tell the user's edits from it.
    brief: String,
}

fn name(item: &Item) -> String {
    let text = format!("Review {} {}", item.link.short(), item.link.title);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    wks_native::conversation::presentation::head(&text, LABEL)
        .trim_end()
        .to_owned()
}

impl Workspace {
    /// This connection can start a review session now.
    pub(in crate::ui) fn can_start_review(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && !self.launch_busy()
            && self
                .view
                .may_call(wks_native::kernel::methods::LAUNCH_SPAWN)
    }

    /// Open the New session form to review `item`.
    pub(in crate::ui) fn start_pr_review(
        &mut self,
        item: &Item,
        details: Option<&Details>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = (item.clone(), details.cloned());
        if self.ask_window(window, cx, move |this, window, cx| {
            this.start_pr_review(&asked.0, asked.1.as_ref(), window, cx)
        }) {
            return;
        }
        if !self.can_start_review() {
            return;
        }
        self.show_new_session(window, cx);
        self.extras.launch_host = HostChoice::Local;
        self.extras.launch_queue = false;
        // The hub can keep only these from loading what the checkout says.
        if !wks_native::launch::new_session::reviews(&self.provider) {
            self.choose_provider(Provider::Claude, window, cx);
        }
        self.permission = self.settings.review_access(&self.provider);
        let name = name(item);
        self.label
            .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
        let link = details.map_or(&item.link, |details| &details.link);
        let brief = review_brief(link, details);
        let draft = self.prompt.read(cx).value().trim_end().to_owned();
        let message = if draft.is_empty() {
            brief.clone()
        } else {
            format!("{draft}\n\n{brief}")
        };
        self.prompt
            .update(cx, |input, cx| input.set_value(message, window, cx));
        self.reviews.start = Some(ReviewStart {
            pr: Target::from(link),
            name,
            brief,
        });
        // The project its repository is checked out in, not wherever the
        // user last was: the hub refuses a folder without that remote.
        if let Some(folder) = item.projects.first() {
            self.select_project(folder, window, cx);
        }
        cx.notify();
    }

    /// The form opens for something else: take back what the review filled
    /// in, except a message the user has edited.
    pub(in crate::ui) fn drop_review_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.reviews.start.take() else {
            return;
        };
        self.permission = self.settings.default_access(&self.provider);
        self.label
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.prompt.read(cx).value().as_ref() == start.brief {
            self.prompt
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// The pull request this launch reviews.
    pub(in crate::ui) fn launch_review(&self) -> Option<Target> {
        self.reviews.start.as_ref().map(|start| start.pr.clone())
    }

    /// Why the form cannot start its review as it stands.
    pub(in crate::ui) fn review_refusal(&self) -> Option<&'static str> {
        self.reviews.start.as_ref()?;
        if self.queued_launch().is_some() {
            Some(
                "A review starts right away on this machine: it cannot be queued or sent to another one.",
            )
        } else if !wks_native::launch::new_session::reviews(&self.provider) {
            Some("Reviews run with Claude or Codex.")
        } else {
            None
        }
    }

    /// The form's card for the review: what is opened, what stays off, what
    /// remains, and a way out.
    pub(super) fn render_launch_review(&self, busy: bool, cx: &mut Context<Self>) -> Option<Div> {
        let start = self.reviews.start.as_ref()?;
        let p = self.palette();
        let warning = self
            .review_refusal()
            .or((self.launch_access() == Permission::FullAccess).then_some(FULL_ACCESS));
        // A row, so the card's height is measured at the width it gets: under
        // a maximum width the text below would be measured too wide.
        Some(
            div().w_full().flex().justify_center().child(
                chrome::card(p)
                    .debug_selector(|| "launch-review".into())
                    .w(px(PANEL_WIDTH))
                    .min_w_0()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                crate::ui::workspace::pull_request::icon()
                                    .size(px(icon_size::MD))
                                    .flex_shrink_0()
                                    .text_color(rgb(p.muted)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(start.name.clone()),
                            )
                            .child(
                                self.icon_button(
                                    "launch-review-remove",
                                    "Don't review this pull request",
                                    IconName::Close,
                                    !busy,
                                )
                                .debug_selector(|| "launch-review-remove".into())
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(|this, _, window, cx| {
                                        this.drop_review_start(window, cx);
                                        cx.notify();
                                    }))
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child(KEPT),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .debug_selector(|| "launch-review-remains".into())
                            .child(REMAINS),
                    )
                    .children(warning.map(|text| {
                        chrome::notice_line(text, chrome::Tone::Warning, p)
                            .debug_selector(|| "launch-review-warning".into())
                    })),
            ),
        )
    }
}
