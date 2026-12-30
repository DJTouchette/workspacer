//! The Pull request page: the selected session's linked GitHub or Azure
//! DevOps pull request, its CI and reviews, its review threads (reply,
//! resolve, hand to the agent), and linking, changing or unlinking it. Everything runs on the
//! hub, as the user signed in to `gh` / `az` there.
use super::*;
use crate::ui::shell::features;
use gpui::Subscription;
use gpui_component::input::{Input, InputEvent};
use wks_native::{
    requests::WorkspaceRequest,
    workspace::asks,
    workspace::pull_requests::{
        self, CheckState, Decision, Details, Link, Need, Review, Target, Thread, Threads, Verdict,
    },
    workspace::requests::PrAction,
};

pub(in crate::ui) const DESCRIPTION: &str = "Reviews, checks and comments of the pull request this session works on. Replies and resolutions are posted as you.";

pub(in crate::ui) struct PrUi {
    pub url: Entity<InputState>,
    pub reply: Entity<InputState>,
    pub comment: Entity<InputState>,
    /// The thread whose reply box is open.
    pub replying: Option<String>,
    /// Each pull request's comment and each thread's reply, by address and
    /// thread.
    comments: super::drafts::Drafts,
    replies: super::drafts::Drafts,
    /// The last `pr-action` answer acted on.
    action_seen: u64,
    pub show_resolved: bool,
    /// Change the link even though one is set.
    pub relinking: bool,
    /// Enter in the URL field links it; typing re-renders Link URL's state.
    _watch: Subscription,
}

impl PrUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Paste a pull request or merge request URL")
        });
        let _watch = cx.subscribe_in(
            &url,
            window,
            |this: &mut Workspace, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { secondary: false }
                    if this.screen == Screen::PullRequest =>
                {
                    this.link_typed_url(window, cx)
                }
                InputEvent::Change if this.screen == Screen::PullRequest => cx.notify(),
                _ => {}
            },
        );
        Self {
            url,
            reply: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder("Reply")
            }),
            comment: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder("Add a comment to the pull request")
            }),
            replying: None,
            comments: Default::default(),
            replies: Default::default(),
            action_seen: 0,
            show_resolved: false,
            relinking: false,
            _watch,
        }
    }
}

pub(in crate::ui) fn icon() -> Icon {
    Icon::empty().path("lucide/git-pull-request.svg")
}

/// A thread's reply among the drafts: thread ids are only unique within a
/// pull request.
fn reply_subject(url: &str, thread: &str) -> String {
    format!("{url} {thread}")
}

/// The colour a pull request's state reads in.
pub(in crate::ui) fn state_color(link: &Link, p: Palette) -> u32 {
    match link.state.as_str() {
        "open" => p.success,
        "merged" => p.accent,
        "closed" => p.error,
        _ => p.muted,
    }
}

/// The colour something the pull request needs reads in.
pub(in crate::ui) fn need_color(need: Need, p: Palette) -> u32 {
    match need {
        Need::FailingChecks => p.error,
        Need::ChangesRequested | Need::Conflicts => p.warning,
    }
}

/// CI, the reviews and mergeability in a line each, with its colour; only
/// what the hub could read.
pub(in crate::ui) fn standing(link: &Link, p: Palette) -> Vec<(&'static str, String, u32)> {
    let mut rows = vec![];
    if let Some(checks) = &link.checks {
        let color = match checks.state {
            CheckState::Failing => p.error,
            CheckState::Passing => p.success,
            CheckState::None | CheckState::Pending | CheckState::Stopped => p.muted,
        };
        rows.push(("Checks", checks.summary(), color));
    }
    if let Some(decision) = link.decision {
        let (text, color) = match decision {
            Decision::Approved => ("Approved", p.success),
            Decision::ChangesRequested => ("Changes requested", p.warning),
            Decision::ReviewRequired => ("Waiting for a review", p.muted),
        };
        rows.push(("Reviews", text.into(), color));
    }
    // Once it has ended, nobody merges it any more.
    if let Some(conflicts) = link.conflicts.filter(|_| !link.ended()) {
        let target = match link.target_branch.as_str() {
            "" => "the target branch",
            branch => branch,
        };
        rows.push(if conflicts {
            ("Merge", format!("Conflicts with {target}"), p.warning)
        } else {
            ("Merge", format!("No conflicts with {target}"), p.muted)
        });
    }
    rows
}

/// The title chip: what it needs most, or else its open comments, a pending
/// or passing state; with the colour to read it in.
pub(in crate::ui) fn chip_text(link: &Link, p: Palette) -> (String, u32) {
    let short = link.short();
    let unresolved = link.unresolved.filter(|n| *n > 0 && !link.ended());
    if let Some(need) = link.needs().first() {
        let text = match unresolved {
            Some(n) => format!("{short} · {} · {n}", need.label()),
            None => format!("{short} · {}", need.label()),
        };
        return (text, need_color(*need, p));
    }
    let text = match unresolved {
        Some(n) => format!("{short} · {n}"),
        None if !link.ended() && link.decision == Some(Decision::Approved) => {
            format!("{short} · Approved")
        }
        None => format!("{short} · {}", link.state_label()),
    };
    (text, state_color(link, p))
}

/// The chip's tooltip: everything known about it, a line each.
pub(in crate::ui) fn chip_tip(link: &Link, p: Palette) -> String {
    let mut lines = vec![format!(
        "{} {}{}",
        link.provider_label(),
        link.short(),
        if link.title.is_empty() {
            String::new()
        } else {
            format!(" {}", link.title)
        }
    )];
    lines.push(link.state_label().into());
    lines.extend(
        standing(link, p)
            .into_iter()
            .map(|(label, text, _)| format!("{label}: {text}")),
    );
    if let Some(n) = link.unresolved.filter(|n| *n > 0) {
        lines.push(format!(
            "{n} unresolved comment{}",
            if n == 1 { "" } else { "s" }
        ));
    }
    lines.join("\n")
}

impl Workspace {
    /// Read a linked pull request again: its state and its discussion.
    pub(super) fn read_pull_request(&mut self, link: &Link, cx: &mut Context<Self>) {
        self.request(WorkspaceRequest::PrDetails(link.into()), cx);
        self.request(WorkspaceRequest::PrThreads(link.into()), cx);
    }

    /// Keep the open page on what the selected session is linked to: read a
    /// newly linked pull request, and the reviews and failed checks again
    /// when the hub's watch says those changed.
    pub(in crate::ui) fn sync_pull_request(&mut self, next: &View, cx: &mut Context<Self>) {
        if self.screen != Screen::PullRequest {
            return;
        }
        let link_in = |view: &View| {
            let id = view.sessions.selected.as_ref()?;
            let session = view.sessions.roster.iter().find(|s| &s.id == id)?;
            session.pull_request.clone()
        };
        if self.view.sessions.selected != next.sessions.selected {
            return;
        }
        let Some(link) = link_in(next) else { return };
        let before = link_in(&self.view);
        if before.as_ref().is_none_or(|b| b.url != link.url) {
            self.read_pull_request(&link, cx);
        } else if before.is_some_and(|b| !b.same_standing(&link))
            && let details = &next.workspace.pr_details
            && !details.loading
            && !details
                .value
                .as_deref()
                .is_some_and(|d| d.link.url == link.url && d.link.same_standing(&link))
        {
            self.request(WorkspaceRequest::PrDetails((&link).into()), cx);
        }
    }

    /// `pr.get`'s answer for `link`, and why it could not be read again.
    pub(super) fn pr_details(&self, link: &Link) -> (Option<Arc<Details>>, Option<String>) {
        let slot = &self.view.workspace.pr_details;
        match &slot.request {
            Some(WorkspaceRequest::PrDetails(pr)) if pr.url == link.url => {
                (slot.value.clone(), slot.error.clone())
            }
            _ => (None, None),
        }
    }

    /// Load what the page shows: the pull request when linked, else a suggestion
    /// for the session's branch.
    pub(in crate::ui) fn open_pull_request(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session().cloned() else {
            return;
        };
        self.pr.replying = None;
        self.pr.relinking = false;
        match &session.pull_request {
            Some(link) => self.read_pull_request(link, cx),
            None => self.suggest_pull_request(session.cwd.as_str(), cx),
        }
    }

    fn suggest_pull_request(&mut self, cwd: &str, cx: &mut Context<Self>) {
        if !cwd.is_empty() {
            self.request(
                WorkspaceRequest::PrForBranch {
                    cwd: cwd.to_owned(),
                },
                cx,
            );
        }
    }

    /// The newest discussion for `url`: a plain refresh or the answer to a
    /// reply or resolution, whichever came last.
    fn pr_threads(&self, url: &str) -> (Option<Threads>, bool, Option<String>) {
        let read = Some(&self.view.workspace.pr_threads).filter(
            |s| matches!(&s.request, Some(WorkspaceRequest::PrThreads(pr)) if pr.url == url),
        );
        let wrote = Some(&self.view.workspace.pr_action).filter(
            |s| matches!(&s.request, Some(WorkspaceRequest::PrAction(a)) if a.target().url == url),
        );
        let newest = match (read, wrote) {
            (Some(r), Some(w)) if w.number > r.number && !w.loading && w.error.is_none() => Some(w),
            (Some(r), _) => Some(r),
            (None, w) => w.filter(|w| !w.loading && w.error.is_none()),
        };
        let loading = read.is_some_and(|r| r.loading);
        let threads = newest.and_then(|s| s.value.as_deref().cloned());
        let error = read.and_then(|r| r.error.clone());
        (threads, loading, error)
    }

    /// A post was answered: what was posted leaves its box. A failed one
    /// stays there, to be sent again.
    pub(in crate::ui) fn finish_pr_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slot = &self.view.workspace.pr_action;
        if slot.loading || slot.number <= self.pr.action_seen {
            return;
        }
        self.pr.action_seen = slot.number;
        let (None, Some(WorkspaceRequest::PrAction(action))) = (&slot.error, slot.request.clone())
        else {
            return;
        };
        match action {
            PrAction::Comment { pr, body } => {
                self.pr
                    .comments
                    .sent(&pr.url, &body, &self.pr.comment, window, cx);
            }
            PrAction::Reply { pr, thread, body } => {
                let subject = reply_subject(&pr.url, &thread);
                let sent = self
                    .pr
                    .replies
                    .sent(&subject, &body, &self.pr.reply, window, cx);
                if sent && self.pr.replying.as_deref() == Some(thread.as_str()) {
                    self.pr.replying = None;
                }
            }
            PrAction::Resolve { .. } => {}
        }
        cx.notify();
    }

    /// Why the last post to `url` failed, for the box it came from: a
    /// thread's own, or (`None`) the pull request's.
    fn pr_action_error(&self, url: &str, thread: Option<&str>, p: Palette) -> Option<Div> {
        let slot = &self.view.workspace.pr_action;
        let Some(WorkspaceRequest::PrAction(action)) = &slot.request else {
            return None;
        };
        let on = match action {
            PrAction::Reply { thread, .. } | PrAction::Resolve { thread, .. } => {
                Some(thread.as_str())
            }
            PrAction::Comment { .. } => None,
        };
        if action.target().url != url || on != thread {
            return None;
        }
        self.request_error("pr-action", p)
    }

    /// A finished request's error line under the control that made it.
    fn request_error(&self, key: &str, p: Palette) -> Option<Div> {
        let error = self.view.status(key)?.error?.to_owned();
        Some(chrome::notice_line(error, chrome::Tone::Error, p))
    }

    fn pr_busy(&self, key: &str) -> bool {
        self.view.loading(key)
    }

    /// The snapshot carries the link, with its provider; the page reads the
    /// rest then ([`Self::sync_pull_request`]).
    fn link_pull_request(&mut self, pr: Target, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        self.pr.relinking = false;
        self.request(
            WorkspaceRequest::PrLink {
                session: session.to_string(),
                pr: Some(pr),
            },
            cx,
        );
    }

    /// Link the URL typed in the linker, from its button or Enter.
    fn link_typed_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.pr.url.read(cx).value().trim().to_owned();
        if url.is_empty() || !self.view.shell.connected {
            return;
        }
        self.pr
            .url
            .update(cx, |input, cx| input.set_value("", window, cx));
        let pr = Target {
            url,
            ..Default::default()
        };
        self.link_pull_request(pr, cx);
    }

    fn pr_action(&mut self, action: PrAction, cx: &mut Context<Self>) {
        self.request(WorkspaceRequest::PrAction(action), cx);
    }

    /// "Send to agent": the threads, quoted, in the composer for the user to
    /// edit and send.
    fn send_threads_to_agent(
        &mut self,
        link: &Link,
        threads: &[Thread],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if threads.is_empty() {
            return;
        }
        let refs: Vec<&Thread> = threads.iter().collect();
        let text = pull_requests::agent_brief(link, &refs);
        self.prefill(&text, window, cx);
    }

    pub(in crate::ui) fn render_pull_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let Some(session) = self.selected_session().cloned() else {
            return features::empty_note("Select a session in the sidebar first.", p);
        };
        let link = session.pull_request.clone();
        let mut page = div().flex().flex_col().gap_4();
        if let Some(link) = &link {
            page = page.child(self.render_pr_page(link, None, window, cx));
        }
        if link.is_none() || self.pr.relinking {
            page = page.child(self.render_pr_linker(&session, link.is_some(), cx));
        }
        page
    }

    /// Everything about one pull request: linked to the selected session, or
    /// opened from the Pull requests page with that page's own `actions`.
    pub(super) fn render_pr_page(
        &mut self,
        link: &Link,
        actions: Option<Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        // Nobody to hand its comments to: no session here works on it.
        let handoff = actions.is_none() && !link.review;
        let mut page = div().flex().flex_col().gap_4();
        {
            let (details, error) = self.pr_details(link);
            page = page.child(self.render_pr_header(link, details.as_deref(), actions, cx));
            if let Some(error) = error {
                page = page.child(
                    chrome::notice_line(
                        format!("Couldn’t read its reviews and checks: {error}"),
                        chrome::Tone::Error,
                        p,
                    )
                    .debug_selector(|| "pr-details-error".into()),
                );
            }
            if let Some(details) = details {
                page = page
                    .children(self.render_pr_description(link, &details, window, cx))
                    .children(self.render_pr_reviews(link, &details, window, cx))
                    .children(self.render_pr_diff(link, Some(&details), cx))
                    .children(self.render_merge_card(link, &details, cx));
                if link.review {
                    page = page.children(self.render_review_card(link, &details, window, cx));
                }
            }
        }
        page.child(self.render_pr_threads(link, handoff, window, cx))
    }

    /// Text of the pull request: its session's own work links into the
    /// session's folder; somebody else's is only text.
    fn pr_text(
        &self,
        link: &Link,
        key: &str,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if link.review || self.screen == Screen::PullRequests {
            self.render_untrusted_markdown(key, source, window, cx)
                .into_any_element()
        } else {
            self.render_markdown(key, source, window, cx)
                .into_any_element()
        }
    }

    /// One of the header's label-and-value lines.
    fn pr_fact(label: &'static str, value: impl IntoElement, p: Palette) -> Div {
        div()
            .flex()
            .items_start()
            .gap_3()
            .min_w_0()
            .text_size(px(chrome::scale::META))
            .child(
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .text_color(rgb(p.muted))
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(value))
    }

    /// The failed checks by name, each opening its run. They are the
    /// details' own: a row says only how many, and of which commit.
    fn render_failing_checks(&self, link: &Link, details: &Details) -> Option<Div> {
        let p = self.palette();
        let shown = details.link.checks.as_ref()?;
        let row = link.checks.as_ref()?;
        if shown.failing.is_empty() || row.commit != shown.commit || row.failed == 0 {
            return None;
        }
        let mut list = div()
            .debug_selector(|| "pr-failing-checks".into())
            .flex()
            .flex_col()
            .items_start()
            .gap_0p5();
        for (index, check) in shown.failing.iter().enumerate() {
            let line = div()
                .flex()
                .items_center()
                .gap_2()
                .max_w_full()
                .child(
                    Icon::new(IconName::CircleX)
                        .size(px(scale::META))
                        .text_color(rgb(p.error)),
                )
                .child(div().min_w_0().truncate().child(check.name.clone()));
            list = list.child(match check.url.clone() {
                Some(url) => chrome::interactive_control(
                    div().id(SharedString::from(format!("pr-check-{index}"))),
                    p,
                    true,
                )
                .debug_selector(move || format!("pr-check-{index}"))
                .max_w_full()
                .rounded(px(p.control_radius))
                .child(line)
                .on_click(move |_, _, cx| cx.open_url(&url))
                .into_any_element(),
                None => line.into_any_element(),
            });
        }
        let hidden = shown.failed.saturating_sub(shown.failing.len() as u64);
        Some(list.when(hidden > 0, |d| {
            d.child(
                div()
                    .text_color(rgb(p.muted))
                    .child(format!("and {hidden} more")),
            )
        }))
    }

    /// The description, open when it is short.
    fn render_pr_description(
        &self,
        link: &Link,
        details: &Details,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if details.body.is_empty() {
            return None;
        }
        let p = self.palette();
        let key = format!("pr-description-{}", link.url);
        let short = details.body.len() <= 600 && details.body.lines().count() <= 12;
        let open = self.chat.open.get(&key).copied().unwrap_or(short);
        let toggle = key.clone();
        Some(
            chrome::card(p)
                .debug_selector(|| "pr-description".into())
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div().flex().child(
                        self.quiet_button(
                            "pr-description-toggle",
                            "Description",
                            if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            true,
                        )
                        .debug_selector(|| "pr-description-toggle".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_open(toggle.clone(), short, cx)
                        })),
                    ),
                )
                .when(open, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "pr-description-body".into())
                            .px_1()
                            .child(self.pr_text(link, &key, &details.body, window, cx)),
                    )
                }),
        )
    }

    /// Submitted reviews, newest last like the discussion below them.
    fn render_pr_reviews(
        &self,
        link: &Link,
        details: &Details,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if details.reviews.is_empty() {
            return None;
        }
        let p = self.palette();
        let mut card = chrome::card(p)
            .debug_selector(|| "pr-reviews".into())
            .p_3()
            .flex()
            .flex_col()
            .gap_2();
        if details.reviews_truncated {
            card = card.child(chrome::notice_line(
                "Older reviews are on the provider.",
                chrome::Tone::Info,
                p,
            ));
        }
        for (index, review) in details.reviews.iter().enumerate() {
            card = card.child(self.render_pr_review(link, index, review, window, cx));
        }
        Some(card)
    }

    fn render_pr_review(
        &self,
        link: &Link,
        index: usize,
        review: &Review,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let color = match review.verdict {
            Verdict::Approved => p.success,
            Verdict::ChangesRequested => p.warning,
            Verdict::Commented | Verdict::Dismissed => p.muted,
        };
        let author = if review.author.is_empty() {
            "Someone".to_owned()
        } else {
            review.author.clone()
        };
        div()
            .debug_selector(move || format!("pr-review-{index}"))
            .flex()
            .flex_col()
            .gap_1()
            .when(index > 0, |d| {
                d.pt_2().border_t_1().border_color(rgb(p.border))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(author),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(color))
                            .child(review.verdict.label()),
                    ),
            )
            .when(!review.body.is_empty(), |d| {
                d.child(self.pr_text(
                    link,
                    &format!("pr-review-{}-{}", link.url, review.id),
                    &review.body,
                    window,
                    cx,
                ))
            })
    }

    fn render_pr_header(
        &self,
        link: &Link,
        details: Option<&Details>,
        actions: Option<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        let open = link.url.clone();
        let refresh = link.clone();
        let linked = actions.is_none();
        let source = match link.source {
            _ if !linked => "",
            _ if link.review => "Reviewed by this session",
            pull_requests::Source::User => "Linked by you",
            pull_requests::Source::Branch => "Linked from the session's branch",
            pull_requests::Source::Agent => "Linked by the agent",
        };
        let title = if link.title.is_empty() {
            format!("{} {}", link.provider_label(), link.short())
        } else {
            link.title.clone()
        };
        let failing = details.and_then(|d| self.render_failing_checks(link, d));
        let asks = linked
            .then(|| self.render_pr_asks(link, details, cx))
            .flatten();
        let offers = linked
            .then(|| self.render_merged_offers("pr", &link.url, cx))
            .flatten();
        let mut standing = standing(link, p);
        // An earlier read found none; whether there are any now is not known.
        if self.pr_details(link).1.is_some()
            && link
                .checks
                .as_ref()
                .is_some_and(|c| c.state == CheckState::None)
        {
            standing.retain(|(label, ..)| *label != "Checks");
        }
        let facts = (!standing.is_empty()).then(|| {
            let mut facts = div()
                .debug_selector(|| "pr-standing".into())
                .flex()
                .flex_col()
                .gap_1();
            let mut failing = failing;
            for (label, text, color) in standing {
                facts = facts.child(Self::pr_fact(
                    label,
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_color(rgb(color)).child(text))
                        .when(label == "Checks", |d| d.children(failing.take())),
                    p,
                ));
            }
            facts
        });
        chrome::card(p)
            .debug_selector(|| "pr-header".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child(format!("{} · {}", link.provider_label(), link.repo))
                    .child(div().flex_1())
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(rgb(p.selected))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(state_color(link, p)))
                            .child(link.state_label()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(chrome::scale::HEADING))
                            .text_color(rgb(p.muted))
                            .child(link.short()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(chrome::scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child(
                        [
                            link.author.clone(),
                            match (link.source_branch.as_str(), link.target_branch.as_str()) {
                                (from, "") => from.to_owned(),
                                (from, into) => format!("{from} → {into}"),
                            },
                            source.to_owned(),
                        ]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                    ),
            )
            .children(facts)
            .children(asks)
            .children(offers)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        self.quiet_button(
                            "pr-open",
                            "Open in browser",
                            IconName::ExternalLink,
                            true,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&open)),
                    )
                    .child(
                        self.quiet_button("pr-refresh", "Refresh", IconName::Redo, connected)
                            .debug_selector(|| "pr-refresh".into())
                            .when(connected, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.read_pull_request(&refresh, cx)
                                }))
                            }),
                    )
                    .when(linked, |d| {
                        d.child(
                            self.quiet_button("pr-change", "Change", IconName::Replace, connected)
                                .when(connected, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.pr.relinking = !this.pr.relinking;
                                        if let Some(cwd) =
                                            this.selected_session().map(|s| s.cwd.to_string())
                                        {
                                            this.suggest_pull_request(cwd.as_str(), cx);
                                        }
                                        cx.notify();
                                    }))
                                }),
                        )
                    })
                    .child(div().flex_1())
                    .children(actions)
                    .when(linked, |d| {
                        d.child(
                            self.danger_button(
                                "pr-unlink",
                                "Unlink",
                                connected && !self.pr_busy("pr-link"),
                            )
                            .debug_selector(|| "pr-unlink".into())
                            .when(connected, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(session) = this.view.sessions.selected.clone() {
                                        this.request(
                                            WorkspaceRequest::PrLink {
                                                session: session.to_string(),
                                                pr: None,
                                            },
                                            cx,
                                        );
                                    }
                                }))
                            }),
                        )
                    }),
            )
    }

    /// What the session's agent can be asked to do about it.
    fn render_pr_asks(
        &self,
        link: &Link,
        details: Option<&Details>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let session = self.selected_session()?;
        if !self.can_ask_agent(&session.folder()) {
            return None;
        }
        let needs = link.needs();
        let ask = |id: &'static str, label: &'static str, text: String| {
            self.button_style(id, label, true, false)
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |this, _, window, cx| this.ask_agent(&text, window, cx)))
        };
        let mut row = vec![];
        if needs.contains(&Need::FailingChecks) {
            // Details of an older commit name checks that no longer count.
            let checks = details.and_then(|d| d.link.checks.as_ref()).filter(|c| {
                link.checks
                    .as_ref()
                    .is_some_and(|row| row.commit == c.commit)
            });
            let text = asks::fix_checks(link, checks);
            row.push(ask("pr-ask-checks", "Ask to fix checks", text));
        }
        if needs.contains(&Need::Conflicts) {
            let text = asks::resolve_pull_request(link);
            row.push(ask("pr-ask-conflicts", "Ask to resolve conflicts", text));
        }
        (!row.is_empty()).then(|| div().flex().flex_wrap().gap_2().children(row))
    }

    /// Link a pull request: the one open for the session's branch, or any
    /// pasted URL.
    fn render_pr_linker(&self, session: &Session, relinking: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        let lookup = &self.view.workspace.pr_branch;
        let branch = lookup.status().filter(
            |s| matches!(s.request, WorkspaceRequest::PrForBranch { cwd } if *cwd == session.cwd),
        );
        let found = lookup.value.as_deref();
        let suggestion = branch
            .filter(|s| !s.loading)
            .and_then(|_| found?.pull_request.clone())
            .filter(|found| {
                session
                    .pull_request
                    .as_ref()
                    .is_none_or(|current| current.url != found.url)
            });
        let detected = branch.and(found);
        // The branch lookup only offers a shortcut: when it cannot answer,
        // that is a quiet aside, never the first thing the page shouts.
        let status: Option<(String, chrome::Tone)> = match branch {
            Some(s) if s.loading => Some((
                "Looking for a pull request on this branch…".into(),
                chrome::Tone::Loading,
            )),
            Some(s) => match (s.error, suggestion.as_ref()) {
                (Some(error), _) => Some((
                    format!(
                        "Couldn’t look for one on this branch ({error}). Paste its URL instead."
                    ),
                    chrome::Tone::Info,
                )),
                (None, Some(_)) => None,
                (None, None) => Some((
                    detected.and_then(|d| d.problem.clone()).unwrap_or_else(|| {
                        match detected.and_then(|d| d.branch.as_deref()) {
                            Some(branch) => format!(
                                "No open pull request for {branch}. Paste a URL to link another."
                            ),
                            None => "No branch is checked out here.".into(),
                        }
                    }),
                    chrome::Tone::Info,
                )),
            },
            None => None,
        };
        let typed = !self.pr.url.read(cx).value().trim().is_empty();
        let can_link = connected && typed;
        let mut card = chrome::card(p)
            .debug_selector(|| "pr-linker".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .size(px(32.))
                            .flex_shrink_0()
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(chrome::tonal(p, alpha::REST))
                            .child(icon().size(px(15.)).text_color(rgb(p.muted))),
                    )
                    .child(div().flex_1().min_w_0().child(features::card_heading(
                        if relinking {
                            "Change the linked pull request"
                        } else {
                            "Link a pull request"
                        },
                        Some(
                            "The agent can then read its review comments, reply, resolve threads, and hear about new comments, reviews and failed checks while it works.",
                        ),
                        p,
                    ))),
            );
        let suggested = suggestion.is_some();
        if let Some(found) = suggestion {
            let pr = Target::from(&found);
            card = card.child(
                div()
                    .debug_selector(|| "pr-suggestion".into())
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .rounded(px(p.control_radius))
                    .bg(chrome::tonal(p, alpha::SUBTLE))
                    .child(icon().size(px(14.)).text_color(rgb(p.success)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .min_w_0()
                                    .text_size(px(chrome::scale::BODY))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(rgb(p.muted))
                                            .child(found.short()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(found.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(chrome::scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(format!(
                                        "Open for {} on {}",
                                        found.source_branch,
                                        found.provider_label()
                                    )),
                            ),
                    )
                    .child(
                        self.primary_button("pr-link-suggested", "Link", connected)
                            .debug_selector(|| "pr-link-suggested".into())
                            .when(connected, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.link_pull_request(pr.clone(), cx)
                                }))
                            }),
                    ),
            );
        }
        if let Some((text, tone)) = status {
            card = card.child(chrome::notice_line(text, tone, p));
        }
        card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(Input::new(&self.pr.url)))
                .child(
                    // The suggestion, when there is one, is the primary way.
                    self.button_style("pr-link-url", "Link URL", can_link, !suggested)
                        .debug_selector(|| "pr-link-url".into())
                        .when(can_link, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                this.link_typed_url(window, cx)
                            }))
                        }),
                ),
        )
        .children(self.request_error("pr-link", p))
    }

    fn render_pr_threads(
        &mut self,
        link: &Link,
        handoff: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        let (threads, loading, error) = self.pr_threads(&link.url);
        let mut column = div().flex().flex_col().gap_3();
        if let Some(error) = error {
            column = column.child(chrome::notice_line(error, chrome::Tone::Error, p));
        }
        let Some(threads) = threads else {
            return column.child(if loading {
                chrome::notice_line(
                    "Loading review comments…".to_owned(),
                    chrome::Tone::Loading,
                    p,
                )
            } else {
                div()
            });
        };
        let open: Vec<Thread> = threads
            .threads
            .iter()
            .filter(|t| t.open())
            .cloned()
            .collect();
        let resolved = threads.threads.iter().filter(|t| t.resolved).count();
        let show_resolved = self.pr.show_resolved;
        let brief_link = link.clone();
        let brief_threads = open.clone();
        column = column.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(format!(
                            "{} unresolved · {} resolved{}",
                            open.len(),
                            resolved,
                            if threads.truncated {
                                " · more on the provider"
                            } else {
                                ""
                            }
                        )),
                )
                .when(resolved > 0, |d| {
                    d.child(
                        self.quiet_button(
                            "pr-toggle-resolved",
                            if show_resolved {
                                "Hide resolved"
                            } else {
                                "Show resolved"
                            },
                            if show_resolved {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            },
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pr.show_resolved = !this.pr.show_resolved;
                            cx.notify();
                        })),
                    )
                })
                .when(handoff, |d| {
                    d.child(
                        self.pill_button(
                            "pr-send-unresolved",
                            "Send unresolved to agent",
                            IconName::Bot,
                            !open.is_empty(),
                            true,
                        )
                        .debug_selector(|| "pr-send-unresolved".into())
                        .when(!open.is_empty(), |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                this.send_threads_to_agent(&brief_link, &brief_threads, window, cx)
                            }))
                        }),
                    )
                }),
        );
        let visible: Vec<Thread> = threads
            .threads
            .iter()
            .filter(|t| show_resolved || !t.resolved)
            .cloned()
            .collect();
        if visible.is_empty() {
            column = column.child(features::empty_note("No open review comments.", p));
        }
        for thread in visible {
            column = column.child(self.render_pr_thread(link, &thread, handoff, window, cx));
        }
        let comment = self.pr.comment.clone();
        self.pr.comments.bind(&link.url, &comment, window, cx);
        let pr = Target::from(link);
        column.child(
            chrome::card(p)
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(Input::new(&self.pr.comment))
                .child(
                    div().flex().justify_end().child(
                        self.button_style(
                            "pr-comment-post",
                            "Comment",
                            connected && !self.pr_busy("pr-action"),
                            false,
                        )
                        .when(connected, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let body = comment.read(cx).value().trim().to_owned();
                                if body.is_empty() {
                                    return;
                                }
                                this.pr_action(
                                    PrAction::Comment {
                                        pr: pr.clone(),
                                        body,
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
                )
                .children(self.pr_action_error(&link.url, None, p)),
        )
    }

    fn render_pr_thread(
        &mut self,
        link: &Link,
        thread: &Thread,
        handoff: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        let id = thread.id.clone();
        let replying = self.pr.replying.as_deref() == Some(id.as_str());
        let busy = self.pr_busy("pr-action");
        let key = format!("pr-thread-{id}");
        let mut card = chrome::card(p)
            .debug_selector({
                let key = key.clone();
                move || key.clone()
            })
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .when(thread.resolved, |d| d.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .child(
                        Icon::new(if thread.path.is_some() {
                            IconName::File
                        } else {
                            IconName::Inbox
                        })
                        .size(px(12.))
                        .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_color(rgb(p.muted))
                            .child(thread.location()),
                    )
                    .when(thread.outdated, |d| {
                        d.child(div().text_color(rgb(p.warning)).child("Outdated"))
                    })
                    .when(thread.resolved, |d| {
                        d.child(div().text_color(rgb(p.success)).child("Resolved"))
                    }),
            );
        for (i, comment) in thread.comments.iter().enumerate() {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(i > 0, |d| d.pt_2().border_t_1().border_color(rgb(p.border)))
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if comment.author.is_empty() {
                                "Someone".to_owned()
                            } else {
                                comment.author.clone()
                            }),
                    )
                    .child(self.pr_text(
                        link,
                        &format!("{key}-{}", comment.id),
                        &comment.body,
                        window,
                        cx,
                    )),
            );
        }
        let send_link = link.clone();
        let send_thread = thread.clone();
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                self.quiet_button(
                    SharedString::from(format!("{key}-reply")),
                    if replying { "Cancel reply" } else { "Reply" },
                    if replying {
                        Icon::new(IconName::Close)
                    } else {
                        Icon::empty().path("lucide/reply.svg")
                    },
                    connected,
                )
                .debug_selector({
                    let key = key.clone();
                    move || format!("{key}-reply")
                })
                .when(connected, |d| {
                    let id = id.clone();
                    let subject = reply_subject(&link.url, &id);
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        let input = this.pr.reply.clone();
                        this.pr.replies.bind(&subject, &input, window, cx);
                        this.pr.replying = if this.pr.replying.as_deref() == Some(id.as_str()) {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                            None
                        } else {
                            input.update(cx, |input, cx| input.focus(window, cx));
                            Some(id.clone())
                        };
                        cx.notify();
                    }))
                }),
            )
            .when(handoff, |d| {
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("{key}-agent")),
                        "Send to agent",
                        IconName::Bot,
                        true,
                    )
                    .debug_selector({
                        let key = key.clone();
                        move || format!("{key}-agent")
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.send_threads_to_agent(
                            &send_link,
                            std::slice::from_ref(&send_thread),
                            window,
                            cx,
                        )
                    })),
                )
            });
        if thread.resolvable {
            let pr = Target::from(link);
            let resolve_id = id.clone();
            let resolved = thread.resolved;
            actions = actions.child(div().flex_1()).child(
                self.quiet_button(
                    SharedString::from(format!("{key}-resolve")),
                    if resolved { "Reopen" } else { "Resolve" },
                    if resolved {
                        IconName::Undo
                    } else {
                        IconName::Check
                    },
                    connected && !busy,
                )
                .debug_selector({
                    let key = key.clone();
                    move || format!("{key}-resolve")
                })
                .when(connected && !busy, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.pr_action(
                            PrAction::Resolve {
                                pr: pr.clone(),
                                thread: resolve_id.clone(),
                                resolved: !resolved,
                            },
                            cx,
                        )
                    }))
                }),
            );
        }
        card = card.child(actions);
        if replying {
            let reply = self.pr.reply.clone();
            let subject = reply_subject(&link.url, &id);
            self.pr.replies.bind(&subject, &reply, window, cx);
            let pr = Target::from(link);
            let thread_id = id.clone();
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(Input::new(&self.pr.reply))
                    .child(
                        div().flex().justify_end().child(
                            self.primary_button(
                                SharedString::from(format!("{key}-reply-send")),
                                "Post reply",
                                connected && !busy,
                            )
                            .debug_selector({
                                let key = key.clone();
                                move || format!("{key}-reply-send")
                            })
                            .when(connected && !busy, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    let body = reply.read(cx).value().trim().to_owned();
                                    if body.is_empty() {
                                        return;
                                    }
                                    this.pr_action(
                                        PrAction::Reply {
                                            pr: pr.clone(),
                                            thread: thread_id.clone(),
                                            body,
                                        },
                                        cx,
                                    );
                                }))
                            }),
                        ),
                    ),
            );
        }
        card.children(self.pr_action_error(&link.url, Some(&id), p))
    }
}
