//! The Pull requests page: the open pull requests waiting for the user's
//! review and the user's own, across the projects; one of them read in full;
//! and the review the user writes and submits. A review is sent once, for the
//! commit on screen: a head that moved is asked about, and an answer that
//! never came is said to be uncertain, not tried again.
use super::*;
use crate::ui::shell::features;
use gpui::AnyElement;
use gpui_component::input::Input;
use std::collections::HashMap;
use wks_native::{
    kernel::methods,
    requests::{ContextRequest, WorkspaceRequest},
    sessions::history::age,
    workspace::{
        pr_review::{Item, Submit, Submitted, Verdict, may_have_arrived, short_commit},
        pull_requests::{Decision, Details, Link},
    },
};

pub(in crate::ui) const DESCRIPTION: &str = "Pull requests waiting for your review, and your own, in the repositories of your projects. Read when you open this page or press Refresh.";

/// Folders one inbox read names; the hub looks at no more.
const MAX_FOLDERS: usize = 300;

/// The user's review of one pull request, kept while they look elsewhere.
#[derive(Default)]
struct Draft {
    body: String,
    verdict: Verdict,
    /// The commit the user is reviewing: the head when they opened it.
    commit: String,
    /// The hub said the head is here now, and how many times the pull
    /// request had been read then: a later read knows better.
    moved: Option<(String, u64)>,
    /// A review was sent and nobody knows whether it arrived.
    unsure: bool,
    /// That review's id and text, to ask the hub what became of it.
    request: Option<(String, String)>,
    /// The review the hub does not know the end of either: only the user can
    /// say. By its id, since another chat may settle it and send the next.
    asked: Option<String>,
    /// Only the line comment with this place in the review is in doubt: those
    /// before it are there, and nothing after it was sent.
    doubt: Option<usize>,
    note: Option<(chrome::Tone, String)>,
}

pub(in crate::ui) struct ReviewsUi {
    /// The pull request being read; `None` shows the list.
    pub selected: Option<Item>,
    /// The New session form is filled in to review one.
    pub start: Option<crate::ui::launch::review::ReviewStart>,
    pub body: Entity<InputState>,
    /// The pull request `body` is about.
    bound: String,
    drafts: HashMap<String, Draft>,
    /// The request about a review this window has not heard back about.
    sent: Option<Sent>,
}

struct Sent {
    /// Its pull request.
    url: String,
    review: String,
    /// It only asks what became of the review.
    check: bool,
    /// The last request made before it, whose answer is not its own.
    after: u64,
}

impl ReviewsUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            selected: None,
            start: None,
            body: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(4, 16)
                    .placeholder("What you want the author to know")
            }),
            bound: String::new(),
            drafts: HashMap::new(),
            sent: None,
        }
    }
}

#[cfg(test)]
impl ReviewsUi {
    /// What a restart forgets.
    pub fn forget(&mut self) {
        self.drafts.clear();
    }
}

/// A review section's heading over its rows.
fn heading(text: String, p: Palette) -> Div {
    div()
        .text_size(px(scale::META))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.muted))
        .child(text)
}

impl Workspace {
    /// Read the inbox, and the open pull request again.
    pub(in crate::ui) fn open_pull_requests(&mut self, cx: &mut Context<Self>) {
        self.read_inbox(cx);
        if let Some(item) = self.reviews.selected.clone() {
            self.read_pull_request(&item.link, cx);
        }
    }

    fn read_inbox(&mut self, cx: &mut Context<Self>) {
        if !self.view.may_call(methods::PR_INBOX) {
            return;
        }
        let projects = self
            .known_projects()
            .into_iter()
            .filter(|project| !project.worktree)
            .map(|project| project.path.to_string())
            .take(MAX_FOLDERS)
            .collect();
        self.request(WorkspaceRequest::PrInbox { projects }, cx);
    }

    pub(in crate::ui) fn pull_requests_refresh(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ready = self.view.shell.connected && !self.view.workspace.pr_inbox.is_loading();
        Some(
            self.quiet_button("prs-refresh", "Refresh", IconName::Redo, ready)
                .debug_selector(|| "prs-refresh".into())
                .when(ready, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.open_pull_requests(cx)))
                })
                .into_any_element(),
        )
    }

    pub(in crate::ui) fn render_pull_requests(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match self.reviews.selected.clone() {
            Some(item) => self.render_inbox_pull_request(&item, window, cx),
            None => self.render_inbox(cx),
        }
    }

    fn render_inbox(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let page = div().flex().flex_col().gap_4();
        if !self.view.may_call(methods::PR_INBOX) {
            return page.child(
                chrome::notice_line(
                    "This connection's access does not include pull requests.",
                    chrome::Tone::Info,
                    p,
                )
                .debug_selector(|| "prs-unavailable".into()),
            );
        }
        let slot = &self.view.workspace.pr_inbox;
        // The last answer stays while a refresh runs.
        let Some(inbox) = slot.value.clone() else {
            return page.child(match slot.failure() {
                Some(error) => chrome::notice_line(error.to_owned(), chrome::Tone::Error, p),
                None if !self.view.shell.connected => chrome::notice_line(
                    "Connect to the hub to see your pull requests.",
                    chrome::Tone::Info,
                    p,
                ),
                None => chrome::notice_line(
                    "Reading your projects' pull requests…",
                    chrome::Tone::Loading,
                    p,
                ),
            });
        };
        let mut page = page;
        if slot.is_loading() {
            page = page.child(chrome::notice_line("Refreshing…", chrome::Tone::Loading, p));
        }
        for (ix, source) in inbox.sources.iter().enumerate() {
            let line = if let Some(error) = &source.error {
                Some((format!("{}: {error}", source.name), chrome::Tone::Warning))
            } else if let Some(problem) = &source.problem {
                Some((format!("{}: {problem}", source.name), chrome::Tone::Warning))
            } else if source.truncated {
                Some((
                    format!("{} has more than is listed here.", source.name),
                    chrome::Tone::Info,
                ))
            } else {
                None
            };
            page = page.children(line.map(|(text, tone)| {
                chrome::notice_line(text, tone, p)
                    .debug_selector(move || format!("prs-source-{ix}"))
            }));
        }
        if inbox.sources.is_empty() {
            return page.child(features::empty_note(
                "None of your projects has a remote on a pull request provider.",
                p,
            ));
        }
        // A list is only known to be empty when every source was read.
        let unread = inbox
            .sources
            .iter()
            .filter(|s| s.error.is_some() || s.problem.is_some())
            .count();
        let all_unread = unread == inbox.sources.len();
        let section = |id: &'static str,
                       title: &str,
                       empty: &'static str,
                       items: &[Item],
                       cx: &mut Context<Self>| {
            let mut list = div()
                .debug_selector(move || id.into())
                .flex()
                .flex_col()
                .gap_1()
                .child(heading(
                    if items.is_empty() && unread > 0 {
                        title.to_owned()
                    } else {
                        format!("{title} · {}", items.len())
                    },
                    p,
                ));
            if items.is_empty() {
                let (note, name) = match (unread, all_unread) {
                    (0, _) => (empty, "empty"),
                    (_, true) => ("Not known: nothing could be read.", "unknown"),
                    _ => ("None in the projects that could be read.", "partial"),
                };
                list = list.child(
                    div()
                        .debug_selector(move || format!("{id}-{name}"))
                        .child(features::empty_note(note, p)),
                );
            }
            for (ix, item) in items.iter().enumerate() {
                list = list.child(self.render_inbox_row(id, ix, item, cx));
            }
            list
        };
        page.child(section(
            "prs-review",
            "Waiting for your review",
            "Nothing is waiting for your review.",
            &inbox.review,
            cx,
        ))
        .child(section(
            "prs-mine",
            "Your open pull requests",
            "You have no open pull requests here.",
            &inbox.mine,
            cx,
        ))
    }

    fn render_inbox_row(
        &self,
        list: &'static str,
        ix: usize,
        item: &Item,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let link = &item.link;
        let open = item.clone();
        let about = [
            link.repo.clone(),
            link.author.clone(),
            age(item.created_at, timing::now_ms()),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let standing = pull_request::standing(link, p)
            .into_iter()
            // A list says what is wrong or done, not that all is well.
            .filter(|(label, ..)| match *label {
                "Merge" => link.conflicts == Some(true),
                "Reviews" => link.decision != Some(Decision::ReviewRequired),
                _ => true,
            });
        chrome::interactive_control(div().id((list, ix)), p, true)
            .debug_selector(move || format!("{list}-{ix}"))
            .px_3()
            .py_2()
            .rounded(px(p.control_radius))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .gap_3()
            .child(
                pull_request::icon()
                    .size(px(icon_size::MD))
                    .flex_shrink_0()
                    .text_color(rgb(pull_request::state_color(link, p))),
            )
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
                            .text_size(px(scale::LABEL))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(rgb(p.muted))
                                    .child(link.short()),
                            )
                            .child(div().min_w_0().truncate().child(link.title.clone())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(about),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_0p5()
                    .text_size(px(scale::CAPTION))
                    .children(
                        standing.map(|(_, text, color)| div().text_color(rgb(color)).child(text)),
                    ),
            )
            .when(link.state == "draft", |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(p.selected))
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("Draft"),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.reviews.selected = Some(open.clone());
                this.pr.replying = None;
                this.read_pull_request(&open.link, cx);
                cx.notify();
            }))
    }

    /// The page of a pull request opened from the list, linked to no session.
    fn render_inbox_pull_request(
        &mut self,
        item: &Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let back = self
            .quiet_button("prs-back", "All pull requests", IconName::ArrowLeft, true)
            .debug_selector(|| "prs-back".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.reviews.selected = None;
                this.pr.replying = None;
                cx.notify();
            }));
        // What was read of it last, still as the user's list calls it.
        let link = self.pr_details(&item.link).0.map_or_else(
            || item.link.clone(),
            |details| Link {
                review: item.link.review,
                ..details.link.clone()
            },
        );
        let actions = self.render_inbox_actions(item, &link, cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().flex().child(back))
            .child(self.render_pr_page(&link, Some(actions), window, cx))
    }

    /// "Review with an agent", or the session that already does.
    fn render_inbox_actions(&self, item: &Item, link: &Link, cx: &mut Context<Self>) -> Div {
        let row = div().flex().flex_wrap().gap_1();
        let reviewing = self.view.sessions.roster.iter().find(|session| {
            !session.stopped()
                && session
                    .pull_request
                    .as_ref()
                    .is_some_and(|pr| pr.review && pr.url == link.url)
        });
        let details = self.pr_details(&item.link).0;
        let ready = self.can_start_review() && details.is_some() && !link.ended();
        let row = row.when_some(reviewing.map(|s| s.id.clone()), |d, id| {
            d.child(
                self.quiet_button(
                    "pr-reviewing",
                    "Open its review session",
                    IconName::Bot,
                    true,
                )
                .debug_selector(|| "pr-reviewing".into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_screen(Screen::Conversation, window, cx);
                    this.go_to_session(id.clone(), window, cx);
                })),
            )
        });
        let item = item.clone();
        row.child(
            self.pill_button(
                "pr-review-agent",
                "Review with an agent",
                IconName::Bot,
                ready,
                true,
            )
            .debug_selector(|| "pr-review-agent".into())
            .when(ready, |d| {
                d.on_click(cx.listener(move |this, _, window, cx| {
                    let details = this.pr_details(&item.link).0;
                    this.start_pr_review(&item, details.as_deref(), window, cx)
                }))
            }),
        )
    }

    /// Point the review box at `url`, putting away what was typed for another.
    fn bind_review(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.reviews.bound == url {
            return;
        }
        let typed = self.reviews.body.read(cx).value().to_string();
        let was = std::mem::replace(&mut self.reviews.bound, url.to_owned());
        if !was.is_empty() {
            self.reviews.drafts.entry(was).or_default().body = typed;
        }
        let body = self
            .reviews
            .drafts
            .entry(url.to_owned())
            .or_default()
            .body
            .clone();
        self.reviews
            .body
            .update(cx, |input, cx| input.set_value(body, window, cx));
    }

    /// The head as far as anyone knows: what was read last, or where the hub
    /// said it moved to since.
    fn known_head(&self, draft: &Draft, details: &Details) -> String {
        match &draft.moved {
            Some((head, reads)) if self.view.workspace.pr_details.number <= *reads => head.clone(),
            _ => details.head.clone(),
        }
    }

    /// Submit a review, as the user.
    pub(super) fn render_review_card(
        &mut self,
        link: &Link,
        details: &Details,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if link.ended() || !self.view.may_call(methods::PR_SUBMIT_REVIEW) {
            return None;
        }
        self.bind_review(&link.url, window, cx);
        let p = self.palette();
        let entry = self.reviews.drafts.entry(link.url.clone()).or_default();
        if entry.commit.is_empty() {
            entry.commit = details.head.clone();
        }
        let commit_reviewed = entry.commit.clone();
        let placed = self.placed_comments(link, &commit_reviewed);
        let unanswered = self.unanswered_review(&link.url);
        let draft = &self.reviews.drafts[&link.url];
        let head = self.known_head(draft, details);
        let moved = !head.is_empty() && !head.eq_ignore_ascii_case(&draft.commit);
        let sending =
            self.reviews.sent.is_some() || self.view.workspace.pr_submit_review.is_loading();
        let typed = !self.reviews.body.read(cx).value().trim().is_empty();
        let verdict = draft.verdict;
        let (going, unplaced) = match placed {
            Ok(going) => (going, None),
            Err(why) => (0, Some(why)),
        };
        let doubt = draft.doubt.is_some();
        let unsure = !sending && (draft.unsure || unanswered.is_some());
        let asked = draft
            .asked
            .as_ref()
            .is_some_and(|asked| unanswered.as_ref().is_none_or(|now| now == asked));
        let ask = unanswered
            .or_else(|| draft.request.as_ref().map(|(id, _)| id.clone()))
            .filter(|_| !asked);
        // Line comments say enough by themselves; asking for changes does not.
        let alone = going > 0 && verdict == Verdict::Comment;
        let ready = self.view.shell.connected
            && !sending
            && !moved
            && !unsure
            && !draft.commit.is_empty()
            && (typed || verdict == Verdict::Approve || alone)
            && unplaced.is_none();
        let commit = if draft.commit.is_empty() {
            "The commit at its head could not be read, so a review cannot be submitted from here."
                .to_owned()
        } else {
            format!(
                "For commit {}. Posted to {} as you.",
                short_commit(&draft.commit),
                link.provider_label()
            )
        };
        let url = link.url.clone();
        let mut card = chrome::card(p)
            .debug_selector(|| "pr-review-card".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Your review"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "pr-review-commit".into())
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(commit),
                    ),
            )
            .child(
                div().flex().child(
                    self.segmented_enabled(
                        "pr-verdict",
                        Verdict::ALL
                            .iter()
                            .map(|verdict| (*verdict, verdict.label().to_owned()))
                            .collect(),
                        verdict,
                        !sending,
                        move |this, verdict, _, cx| {
                            this.reviews.drafts.entry(url.clone()).or_default().verdict = verdict;
                            cx.notify();
                        },
                        cx,
                    ),
                ),
            )
            .child(Input::new(&self.reviews.body).disabled(sending))
            .children(self.render_waiting_line_comments(link, unplaced.is_none() && !unsure, cx))
            .when_some(unplaced, |d, why| {
                d.child(
                    chrome::notice_line(why.to_owned(), chrome::Tone::Info, p)
                        .debug_selector(|| "pr-line-comments-unplaced".into()),
                )
            });
        if moved {
            let (url, head) = (link.url.clone(), head.clone());
            card = card.child(
                div()
                    .debug_selector(|| "pr-review-moved".into())
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(chrome::notice_line(
                        format!(
                            "New commits arrived: its head is {} now. Look at them before you submit.",
                            short_commit(&head)
                        ),
                        chrome::Tone::Warning,
                        p,
                    )))
                    .child(
                        self.quiet_button(
                            "pr-review-newest",
                            "Review the new head",
                            IconName::Check,
                            !sending,
                        )
                        .debug_selector(|| "pr-review-newest".into())
                        .when(!sending, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.reviews.drafts.entry(url.clone()).or_default().commit =
                                    head.clone();
                                cx.notify();
                            }))
                        }),
                    ),
            );
        }
        if let Some((tone, note)) = &draft.note {
            card = card.child(
                chrome::notice_line(note.clone(), *tone, p)
                    .debug_selector(|| "pr-review-note".into()),
            );
        }
        if unsure && draft.note.is_none() {
            card = card.child(
                chrome::notice_line(
                    "A review with these comments was sent, and no answer came back.".to_owned(),
                    chrome::Tone::Warning,
                    p,
                )
                .debug_selector(|| "pr-review-unanswered".into()),
            );
        }
        let target = link.clone();
        Some(
            card.child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .when(unsure, |d| match ask {
                        Some(id) => {
                            let link = link.clone();
                            d.child(
                                self.quiet_button(
                                    "pr-review-ask",
                                    "Check whether it arrived",
                                    IconName::Undo,
                                    true,
                                )
                                .debug_selector(|| "pr-review-ask".into())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.ask_after_review(&link, id.clone(), cx)
                                    },
                                )),
                            )
                        }
                        None => d.children(
                            [
                                (
                                    "pr-review-there",
                                    if doubt {
                                        "That comment is there"
                                    } else {
                                        "It is there"
                                    },
                                    IconName::Check,
                                ),
                                (
                                    "pr-review-again",
                                    if doubt {
                                        "That comment isn't there"
                                    } else {
                                        "It isn't there, let me submit again"
                                    },
                                    IconName::Undo,
                                ),
                            ]
                            .map(|(id, label, icon)| {
                                let url = link.url.clone();
                                self.quiet_button(id, label, icon, true)
                                    .debug_selector(move || id.into())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.settle_review(
                                            &url,
                                            id == "pr-review-there",
                                            window,
                                            cx,
                                        )
                                    }))
                            }),
                        ),
                    })
                    .child(
                        self.primary_button(
                            "pr-review-submit",
                            if sending {
                                "Submitting…"
                            } else {
                                verdict.submit()
                            },
                            ready,
                        )
                        .debug_selector(|| "pr-review-submit".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.submit_review(target.clone(), cx)
                            }))
                        }),
                    ),
            ),
        )
    }

    /// The user looked at the pull request: the review is `there`, or not.
    pub(in crate::ui) fn settle_review(
        &mut self,
        url: &str,
        there: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_review_comments();
        let now = self.unanswered_review(url);
        // Another chat settled it and sent the next one, which is also
        // unanswered: this answer says nothing about that.
        let draft = self.reviews.drafts.get(url);
        let (asked, doubt) = draft.map_or((None, None), |d| (d.asked.clone(), d.doubt));
        let other = now.is_some() && now != asked;
        let there = there && !other;
        if let Some(id) = now.filter(|_| !other) {
            let there = match (there, doubt) {
                (true, Some(nth)) => nth + 1,
                (true, None) => usize::MAX,
                (false, _) => 0,
            };
            self.line_comments_arrived(url, &id, there, true);
        }
        // With one comment in doubt, the text did not go out.
        if there && doubt.is_none() {
            self.review_arrived(url, window, cx);
        }
        let draft = self.reviews.drafts.entry(url.to_owned()).or_default();
        (draft.unsure, draft.asked, draft.doubt) = (false, None, None);
        (draft.request, draft.note) = (None, None);
        cx.notify();
    }

    /// The next review of `url` starts empty. Text written since this one
    /// was sent stays.
    fn review_arrived(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let bound = self.reviews.bound == url;
        let typed = bound.then(|| self.reviews.body.read(cx).value().to_string());
        let draft = self.reviews.drafts.entry(url.to_owned()).or_default();
        let now = typed.unwrap_or_else(|| draft.body.clone());
        let sent = draft.request.take();
        draft.verdict = Verdict::default();
        // The next one is about what is there then.
        draft.commit.clear();
        draft.moved = None;
        if sent.is_some_and(|(_, sent)| sent == now) {
            draft.body.clear();
            if bound {
                self.reviews
                    .body
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
    }

    /// Ask the hub what became of the review `id`; nothing is sent again.
    fn ask_after_review(&mut self, pr: &Link, id: String, cx: &mut Context<Self>) {
        if self.reviews.sent.is_some() {
            return;
        }
        self.sync_review_comments();
        // Settled in another window since.
        let known = self.reviews.drafts.get(&pr.url);
        let known = known.is_some_and(|d| d.request.as_ref().is_some_and(|(r, _)| *r == id));
        if !known && self.unanswered_review(&pr.url).as_ref() != Some(&id) {
            cx.notify();
            return;
        }
        let check = Submit::check(pr.into(), id);
        if let Err(error) = self.send_review(&pr.url, check) {
            let draft = self.reviews.drafts.entry(pr.url.clone()).or_default();
            draft.note = Some((chrome::Tone::Error, error));
        }
        cx.notify();
    }

    fn send_review(&mut self, url: &str, review: Submit) -> Result<(), String> {
        let sent = Sent {
            url: url.to_owned(),
            review: review.request_id.clone(),
            check: review.check,
            after: self.view.workspace.pr_submit_review.number,
        };
        let request = ContextRequest::Workspace(WorkspaceRequest::PrSubmitReview(review));
        self.controller
            .command(Command::Request(request))
            .map_err(|error| error.to_string())?;
        self.reviews.sent = Some(sent);
        Ok(())
    }

    fn submit_review(&mut self, pr: Link, cx: &mut Context<Self>) {
        // A second click can land before the first one's request shows.
        if self.reviews.sent.is_some() || self.reviews.bound != pr.url {
            return;
        }
        let body = self.reviews.body.read(cx).value().to_string();
        let url = pr.url.clone();
        // Another window may have sent them, or be sending them now.
        self.sync_review_comments();
        if self.unanswered_review(&url).is_some() {
            cx.notify();
            return;
        }
        if let (Some(diff), ..) = self.pr_diff(&pr) {
            self.check_pr_comments(&diff, cx);
        }
        let commit = self.reviews.drafts.get(&url).map(|d| d.commit.clone());
        let placed = self.comments_to_post(&pr, &commit.unwrap_or_default());
        let draft = self.reviews.drafts.entry(url.clone()).or_default();
        let (comments, ids) = match placed {
            Ok(placed) => placed,
            Err(why) => {
                draft.note = Some((chrome::Tone::Warning, why.into()));
                cx.notify();
                return;
            }
        };
        draft.note = None;
        let commit = draft.commit.clone();
        let review = Submit::new((&pr).into(), draft.verdict, body.clone(), commit, comments);
        let Some(review) = review else {
            draft.note = Some((
                chrome::Tone::Error,
                "Not submitted: this machine could not make an id for it.".into(),
            ));
            cx.notify();
            return;
        };
        let id = review.request_id.clone();
        draft.request = Some((id.clone(), body));
        draft.asked = None;
        self.line_comments_sent(&url, &ids, &id);
        if let Err(error) = self.send_review(&url, review) {
            self.line_comments_arrived(&url, &id, 0, true);
            let draft = self.reviews.drafts.entry(url).or_default();
            draft.request = None;
            draft.note = Some((chrome::Tone::Error, error));
        }
        cx.notify();
    }

    /// A review was sent, and is not answered.
    pub(in crate::ui) fn review_out(&self) -> bool {
        self.reviews.sent.is_some()
    }

    /// Take in what became of the review this window sent.
    pub(in crate::ui) fn sync_submitted_review(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = &next.workspace.pr_submit_review;
        let Some(WorkspaceRequest::PrSubmitReview(Submit { pr, .. })) = &slot.request else {
            return;
        };
        let Some(Sent {
            url, review, check, ..
        }) = self.reviews.sent.take_if(|sent| {
            !slot.loading
                && slot.number != sent.after
                && matches!(&slot.request, Some(WorkspaceRequest::PrSubmitReview(r))
                    if r.request_id == sent.review && r.check == sent.check)
        })
        else {
            return;
        };
        let outcome = match (&slot.error, slot.value.as_deref()) {
            (Some(error), _) if !check && may_have_arrived(error) => {
                Ok(Submitted::Uncertain(error.clone()))
            }
            (Some(error), _) => Err(error.clone()),
            (None, Some(outcome)) => Ok(outcome.clone()),
            (None, None) => Ok(Submitted::Uncertain(String::new())),
        };
        let reads = next.workspace.pr_details.number;
        let next_one = match &outcome {
            Ok(Submitted::Partial { posted, .. }) => self.posted_nth(&url, &review, *posted),
            _ => None,
        };
        // Other providers may have some of the comments without the rest.
        let some = match pr.provider.as_str() {
            "github" | "gitea" => "",
            _ if self.unanswered_review(&url).is_none() => "",
            _ => {
                " If only some line comments are there, delete those from the list here, then submit again."
            }
        };
        let draft = self.reviews.drafts.entry(url.clone()).or_default();
        let mut arrived = false;
        // How many of its line comments are there now.
        let mut there = 0;
        // Whether that is all there is to know.
        let mut sure = true;
        (draft.asked, draft.doubt) = (None, None);
        draft.note = match outcome {
            Ok(Submitted::Done) => {
                arrived = true;
                there = usize::MAX;
                Some((chrome::Tone::Success, "Your review was submitted.".into()))
            }
            Ok(Submitted::CommentOnly(message)) => {
                arrived = true;
                there = usize::MAX;
                let message = if message.is_empty() {
                    "Your comment was posted, but not the verdict.".into()
                } else {
                    message
                };
                Some((chrome::Tone::Warning, message))
            }
            // The card's own line says where it moved to.
            Ok(Submitted::Moved(head)) => {
                draft.moved = Some((head, reads));
                Some((
                    chrome::Tone::Info,
                    "Nothing was submitted; your text is still here.".into(),
                ))
            }
            Ok(Submitted::Partial {
                posted,
                total,
                message,
                uncertain,
            }) => {
                there = posted;
                sure = !uncertain;
                // Asked again, the hub would say the same.
                draft.asked = uncertain.then(|| review.clone());
                draft.doubt = (uncertain && posted < total).then_some(posted);
                Some((
                    chrome::Tone::Warning,
                    format!(
                        "{} posted, then it stopped: {}. {}",
                        match posted {
                            0 => "No line comment was".to_owned(),
                            1 => "1 line comment was".to_owned(),
                            n => format!("{n} line comments were"),
                        },
                        message.trim_end_matches('.'),
                        match (draft.doubt, next_one) {
                            _ if !uncertain => "The rest is still here to submit again.".to_owned(),
                            (None, _) => {
                                "Your text may be there too: look at the pull request.".to_owned()
                            }
                            (Some(_), Some(place)) => format!(
                                "The next one, on {place}, may be there too: look at the pull request."
                            ),
                            (Some(_), None) => {
                                "The next one may be there too: look at the pull request."
                                    .to_owned()
                            }
                        }
                    ),
                ))
            }
            Ok(Submitted::Sending) => {
                sure = false;
                Some((
                    chrome::Tone::Info,
                    "It is still being sent. Check again in a moment.".into(),
                ))
            }
            Ok(Submitted::Unknown) => {
                sure = false;
                draft.asked = Some(review.clone());
                Some((
                    chrome::Tone::Warning,
                    format!(
                        "The hub does not know whether your review arrived. Look at the pull request.{some}"
                    ),
                ))
            }
            Ok(Submitted::Uncertain(message)) => {
                sure = false;
                draft.asked = check.then(|| review.clone());
                Some((
                    chrome::Tone::Warning,
                    format!(
                        "It is not certain that your review arrived{}{}",
                        if message.is_empty() {
                            ".".to_owned()
                        } else {
                            format!(": {}.", message.trim_end_matches('.'))
                        },
                        if check {
                            " Look at the pull request before submitting it again."
                        } else {
                            ""
                        }
                    ),
                ))
            }
            Err(error) if check => {
                sure = false;
                // A hub that cannot be asked leaves it to the user; one that
                // is not there can be asked later.
                let final_word = next.shell.connected && !may_have_arrived(&error);
                draft.asked = final_word.then(|| review.clone());
                Some((
                    chrome::Tone::Error,
                    format!("Could not check whether your review arrived: {error}"),
                ))
            }
            Err(error) => Some((chrome::Tone::Error, format!("Not submitted: {error}"))),
        };
        draft.unsure = !sure;
        if arrived {
            self.review_arrived(&url, window, cx);
        } else if sure {
            draft.request = None;
        }
        self.line_comments_arrived(&url, &review, there, sure);
        // Read it again wherever it is on screen: the review, or the new
        // commits, are the next thing to look at.
        self.read_shown_pull_request(&url, cx);
        if arrived && self.screen == Screen::PullRequests {
            self.read_inbox(cx);
        }
    }
}
