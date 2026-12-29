//! The merge card of a pull request's page: merge it now or once its checks
//! pass, take that back, and end a draft. Like a review, each is sent once,
//! for the commit on screen, and a lost answer is said to be uncertain.
use super::*;
use std::collections::HashMap;
use wks_native::{
    kernel::methods,
    requests::{ContextRequest, WorkspaceRequest},
    workspace::{
        pr_merge::{Action, MergeOptions, MergeState, Method, Order, Outcome},
        pr_review::{may_have_arrived, short_commit},
        pull_requests::{Details, Link, Target},
    },
};

/// The user's choices for one pull request, and what came of them.
#[derive(Default)]
struct Card {
    method: Option<Method>,
    /// The merge the user is asked to confirm: the commit, the branch it goes
    /// into and the order they were shown.
    asked: Option<(String, String, Action)>,
    note: Option<(chrome::Tone, String)>,
    /// Something was sent and nobody knows whether it was done.
    unsure: bool,
    /// How many times the pull request had been read when an answer came: a
    /// later read knows better than what is on screen.
    outdated: Option<u64>,
    /// The number of the read that followed the answer. Numbers count every
    /// request of the app, so the next one is not one more.
    followed: Option<u64>,
}

#[derive(Default)]
pub(in crate::ui) struct MergeUi {
    cards: HashMap<String, Card>,
    /// What this window sent and has not heard back about: its pull request
    /// and its id.
    sent: Option<(String, String)>,
}

impl Workspace {
    pub(super) fn render_merge_card(
        &self,
        link: &Link,
        details: &Details,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let options = details.merge.as_ref()?;
        if link.ended()
            || details.link.ended()
            || !options.offers()
            || !self.view.may_call(methods::PR_MERGE)
        {
            return None;
        }
        let p = self.palette();
        let none = Card::default();
        let card = self.merges.cards.get(&link.url).unwrap_or(&none);
        let reads = &self.view.workspace.pr_details;
        let sending = self.merges.sent.is_some();
        let ready = self.view.shell.connected
            && !sending
            && !card.unsure
            && !details.head.is_empty()
            && card
                .outdated
                .is_none_or(|then| reads.number > then && !reads.loading);
        let target = match options.target.as_str() {
            "" => "its target branch",
            branch => branch,
        };
        let heading = if options.state == MergeState::Draft {
            "Draft"
        } else {
            "Merge"
        };
        let about = if details.head.is_empty() {
            "The commit at its head could not be read, so nothing can be done from here.".to_owned()
        } else {
            format!(
                "Commit {} into {target}, on {} as you.",
                short_commit(&details.head),
                link.provider_label()
            )
        };
        let mut shown = chrome::card(p)
            .debug_selector(|| "pr-merge-card".into())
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
                            .child(heading),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(about),
                    ),
            );
        if let Some(problem) = &options.problem {
            shown = shown.child(chrome::notice_line(
                format!("Couldn’t read whether it can be merged: {problem}"),
                chrome::Tone::Warning,
                p,
            ));
        }
        // What was asked about something else than is there now is asked anew.
        let asked = card
            .asked
            .as_ref()
            .filter(|(commit, into, action)| {
                *commit == details.head && *into == options.target && options.still(*action)
            })
            .map(|(_, _, action)| *action);
        shown = if let Some(action) = asked {
            shown.child(self.render_merge_question(link, details, action, target, ready, cx))
        } else {
            self.render_merge_choices(shown, link, details, options, card, ready, cx)
        };
        // Read again since the read that followed the answer: what the note
        // says may no longer be so.
        let old = card.followed.is_some_and(|read| reads.number > read);
        if let Some((tone, note)) = card.note.as_ref().filter(|_| card.unsure || !old) {
            shown = shown.child(
                chrome::notice_line(note.clone(), *tone, p)
                    .debug_selector(|| "pr-merge-note".into()),
            );
        }
        if card.unsure {
            let link = link.clone();
            shown = shown.child(
                div().flex().justify_end().child(
                    self.quiet_button("pr-merge-look", "Look again", IconName::Redo, !sending)
                        .debug_selector(|| "pr-merge-look".into())
                        .when(!sending, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let reads = this.view.workspace.pr_details.number;
                                let card = this.merges.cards.entry(link.url.clone()).or_default();
                                card.unsure = false;
                                card.note = None;
                                (card.outdated, card.followed) = (Some(reads), None);
                                this.read_pull_request(&link, cx);
                                cx.notify();
                            }))
                        }),
                ),
            );
        }
        Some(shown)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_merge_choices(
        &self,
        mut shown: Div,
        link: &Link,
        details: &Details,
        options: &MergeOptions,
        card: &Card,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let sending = self.merges.sent.is_some();
        let usual = options.methods.first().copied();
        let method = card
            .method
            .filter(|m| options.methods.contains(m))
            .or(usual);
        let line = |text: String| {
            div()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let provider = link.provider_label();
        let send = |id: &'static str,
                    label: &'static str,
                    primary: bool,
                    action: Action,
                    cx: &mut Context<Self>| {
            let (pr, commit) = (Target::from(link), details.head.clone());
            let target = options.target.clone();
            self.button_style(id, label, ready, primary)
                .debug_selector(move || id.into())
                .when(ready, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.send_merge(pr.clone(), action, commit.clone(), target.clone(), cx)
                    }))
                })
        };
        let mut buttons = vec![];
        if let Some((how, by)) = &options.scheduled {
            let how = how.map_or(String::new(), |m| {
                format!(" ({})", m.label().to_lowercase())
            });
            let by = match by.as_str() {
                "" => String::new(),
                by => format!(" Set by {by}."),
            };
            let text = if options.queue {
                format!("{provider} merges it through the branch's queue.{by}")
            } else {
                format!(
                    "{provider} merges it by itself{how} once its required checks and reviews are in, {}.{by}",
                    options.after_a_push()
                )
            };
            shown = shown.child(
                chrome::notice_line(text, chrome::Tone::Info, p)
                    .debug_selector(|| "pr-merge-scheduled".into()),
            );
            buttons.push(send(
                "pr-merge-cancel",
                "Don’t merge by itself",
                false,
                Action::Cancel,
                cx,
            ));
        } else if let Some(method) = method {
            if options.methods.len() > 1 && !options.queue && options.state != MergeState::Draft {
                let url = link.url.clone();
                shown = shown.child(
                    div().flex().child(
                        self.segmented_enabled(
                            "pr-merge-method",
                            options
                                .methods
                                .iter()
                                .map(|m| (*m, m.label().to_owned()))
                                .collect(),
                            method,
                            !sending,
                            move |this, method, _, cx| {
                                this.merges.cards.entry(url.clone()).or_default().method =
                                    Some(method);
                                cx.notify();
                            },
                            cx,
                        ),
                    ),
                );
            }
            let obstacle = options.obstacle();
            if let Some(obstacle) = obstacle {
                shown = shown.child(line(obstacle.into()));
            } else if options.state == MergeState::Checks {
                shown = shown.child(chrome::notice_line(
                    "Not every check has passed.",
                    chrome::Tone::Warning,
                    p,
                ));
            }
            if options.can_schedule {
                shown = shown.child(line(if options.queue {
                    "The target branch merges through a queue, which also picks the way.".into()
                } else {
                    format!(
                        "Left to {provider}, it is merged once its required checks and reviews are in, {}.",
                        options.after_a_push()
                    )
                }));
                buttons.push(send(
                    "pr-merge-later",
                    if options.queue {
                        "Add to the merge queue"
                    } else {
                        "Merge when checks pass"
                    },
                    options.queue || obstacle.is_some(),
                    Action::WhenReady(method),
                    cx,
                ));
            } else if let Some(problem) = &options.schedule_problem {
                shown = shown.child(line(problem.clone()));
            }
            if obstacle.is_none() && !options.queue {
                let action = Action::Merge {
                    method,
                    over_checks: options.state == MergeState::Checks,
                };
                let (url, commit) = (link.url.clone(), details.head.clone());
                let target = options.target.clone();
                buttons.push(
                    self.button_style("pr-merge-now", "Merge now…", ready, true)
                        .debug_selector(|| "pr-merge-now".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let card = this.merges.cards.entry(url.clone()).or_default();
                                card.asked = Some((commit.clone(), target.clone(), action));
                                card.note = None;
                                cx.notify();
                            }))
                        }),
                );
            }
        } else if options.state == MergeState::Draft {
            shown = shown.child(line("It is a draft: nobody can merge it yet.".into()));
        }
        if options.can_mark_ready {
            buttons.push(send(
                "pr-ready",
                "Ready for review",
                true,
                Action::MarkReady,
                cx,
            ));
        }
        shown.when(!buttons.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(buttons),
            )
        })
    }

    /// A merge cannot be taken back, so it takes a second press.
    fn render_merge_question(
        &self,
        link: &Link,
        details: &Details,
        action: Action,
        target: &str,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let Action::Merge {
            method,
            over_checks,
        } = action
        else {
            return div();
        };
        let commit = short_commit(&details.head);
        let question = format!("{} {commit} into {target}?", method.verb());
        let (question, tone) = if over_checks {
            (
                format!("Not every check has passed. {question}"),
                chrome::Tone::Warning,
            )
        } else {
            (question, chrome::Tone::Info)
        };
        let url = link.url.clone();
        let (pr, commit) = (Target::from(link), details.head.clone());
        let into = target.to_owned();
        div()
            .debug_selector(|| "pr-merge-question".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(chrome::notice_line(question, tone, p))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button_style("pr-merge-back", "Back", true, false)
                            .debug_selector(|| "pr-merge-back".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.merges.cards.entry(url.clone()).or_default().asked = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        self.primary_button("pr-merge-confirm", method.verb(), ready)
                            .debug_selector(|| "pr-merge-confirm".into())
                            .when(ready, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    let into = into.clone();
                                    this.send_merge(pr.clone(), action, commit.clone(), into, cx)
                                }))
                            }),
                    ),
            )
    }

    fn send_merge(
        &mut self,
        pr: Target,
        action: Action,
        commit: String,
        target: String,
        cx: &mut Context<Self>,
    ) {
        // A second click can land before the first one's request shows.
        if self.merges.sent.is_some() {
            return;
        }
        let url = pr.url.clone();
        let card = self.merges.cards.entry(url.clone()).or_default();
        card.asked = None;
        (card.outdated, card.followed) = (None, None);
        let Some(order) = Order::new(pr, action, commit, target) else {
            card.note = Some((
                chrome::Tone::Error,
                "Nothing was sent: this machine could not make an id for it.".into(),
            ));
            cx.notify();
            return;
        };
        card.note = Some((
            chrome::Tone::Loading,
            match action {
                Action::Merge { .. } => "Merging…",
                Action::WhenReady(_) => "Leaving it to be merged…",
                Action::Cancel => "Taking it back…",
                Action::MarkReady => "Marking it ready for review…",
            }
            .into(),
        ));
        let id = order.request_id.clone();
        let request = ContextRequest::Workspace(WorkspaceRequest::PrMerge(order));
        match self.controller.command(Command::Request(request)) {
            Ok(()) => self.merges.sent = Some((url, id)),
            Err(error) => card.note = Some((chrome::Tone::Error, error.to_string())),
        }
        cx.notify();
    }

    /// Take in what became of what this window sent.
    pub(in crate::ui) fn sync_merge(&mut self, next: &View, cx: &mut Context<Self>) {
        let reads = &next.workspace.pr_details;
        if let Some(WorkspaceRequest::PrDetails(pr)) = &reads.request
            && let Some(card) = self.merges.cards.get_mut(&pr.url)
            && card.outdated.is_some_and(|then| reads.number > then)
        {
            card.followed.get_or_insert(reads.number);
        }
        let slot = &next.workspace.pr_merge;
        let Some((url, _)) = self.merges.sent.take_if(|(_, id)| {
            !slot.loading
                && matches!(&slot.request, Some(WorkspaceRequest::PrMerge(o)) if o.request_id == *id)
        }) else {
            return;
        };
        let outcome = match (&slot.error, slot.value.as_deref()) {
            (Some(error), _) if may_have_arrived(error) => Ok(Outcome::Uncertain(error.clone())),
            (Some(error), _) => Err(error.clone()),
            (None, Some(outcome)) => Ok(outcome.clone()),
            (None, None) => Ok(Outcome::Uncertain(String::new())),
        };
        let card = self.merges.cards.entry(url.clone()).or_default();
        (card.outdated, card.followed) = (Some(next.workspace.pr_details.number), None);
        card.note = Some(match outcome {
            Ok(Outcome::Merged) => (chrome::Tone::Success, "Merged.".into()),
            Ok(Outcome::Scheduled) => (
                chrome::Tone::Success,
                "It will be merged by itself when it may be.".into(),
            ),
            Ok(Outcome::Cancelled) => (
                chrome::Tone::Success,
                "It will not be merged by itself any more.".into(),
            ),
            Ok(Outcome::Ready) => (chrome::Tone::Success, "Ready for review.".into()),
            Ok(Outcome::Moved(head)) => (
                chrome::Tone::Warning,
                format!(
                    "Nothing was done: new commits arrived, and its head is {} now. Look at them first.",
                    short_commit(&head)
                ),
            ),
            Ok(Outcome::Blocked(why)) => {
                (chrome::Tone::Warning, format!("Nothing was done. {why}"))
            }
            Ok(Outcome::Uncertain(message)) => {
                card.unsure = true;
                let message = match message.trim_end_matches('.') {
                    "" => String::new(),
                    message => format!(" ({message})"),
                };
                (
                    chrome::Tone::Warning,
                    format!(
                        "It is not certain that this was done{message}. Look at the pull request before trying again."
                    ),
                )
            }
            Err(error) => (chrome::Tone::Error, format!("Nothing was done: {error}")),
        });
        self.read_shown_pull_request(&url, cx);
    }

    /// Read `url` again when its page is on screen.
    pub(super) fn read_shown_pull_request(&mut self, url: &str, cx: &mut Context<Self>) {
        let shown = match self.screen {
            Screen::PullRequests => self.reviews.selected.as_ref().map(|item| item.link.clone()),
            Screen::PullRequest => self
                .selected_session()
                .and_then(|session| session.pull_request.clone()),
            _ => None,
        };
        if let Some(link) = shown.filter(|link| link.url == url) {
            self.read_pull_request(&link, cx);
        }
    }
}
