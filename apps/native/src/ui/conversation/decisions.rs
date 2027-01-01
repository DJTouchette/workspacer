//! Decisions in the chat: the pending card at the end of the transcript, and
//! what it becomes once settled. A permission folds into the call it let
//! through (a chip; a denial keeps its note in view), a question set or a
//! plan becomes a receipt, and a decision no call in the transcript names is
//! one line.
use super::*;
use gpui::AnyElement;
use gpui_component::{Icon, IconName};
use wks_native::conversation::decision::{DecidedQuestion, Decision, proposed_plan};
use wks_native::conversation::transcript::Row;
use wks_native::sessions::controls::MAX_NOTE;

/// How long a card that just appeared is still being placed.
const PLACE_AGAIN: std::time::Duration = std::time::Duration::from_secs(1);

/// The pending card as this window last drew it.
#[derive(Default)]
pub(in crate::ui) struct DecisionUi {
    /// Where this frame painted it; `None` until it does.
    painted: Option<gpui::Bounds<gpui::Pixels>>,
    /// Scrolled out of the reader's view.
    hidden: bool,
    /// Its height when last laid out, and the card that was.
    height: (String, gpui::Pixels),
    /// When that card was first drawn.
    arrived: Option<std::time::Instant>,
    /// What became of the last decision sent from an approval card.
    sent: Option<(String, Sent)>,
    /// The card pending on the open session, and since when.
    noted: Option<(String, std::time::Instant)>,
    /// The layout the chat row draws the card with.
    layout: Option<ChatLayout>,
}

/// A card that only just appeared takes no key: it was meant for what was
/// there before.
pub(in crate::ui) const KEY_GUARD: std::time::Duration = std::time::Duration::from_millis(500);

enum Sent {
    Waiting,
    Failed(String),
}

/// Whether an action settles an approval card.
fn settles_approval(action: &Action) -> bool {
    matches!(
        action,
        Action::Approve(..)
            | Action::DenyWithNote(..)
            | Action::AlwaysAllow { .. }
            | Action::ApproveSame(_)
    )
}

/// The card pending on `view`'s selected session, as one comparable key.
pub(in crate::ui) fn pending_key(view: &View) -> Option<String> {
    let id = view.sessions.selected.as_ref()?;
    let session = view.sessions.roster.iter().find(|s| &s.id == id)?;
    let kind = if session.approval.is_some() {
        "approval"
    } else if session.questions.is_some() {
        "question"
    } else {
        return None;
    };
    let revision = session.questions.as_ref().map(|q| q.revision.to_string());
    Some(format!("{id}:{kind}:{:?}:{revision:?}", session.card()))
}

fn chip(icon: Icon, label: String, color: u32, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(1.))
        .rounded_full()
        .bg(gpui::Hsla::from(rgb(color)).opacity(if color == p.muted { 0.10 } else { 0.12 }))
        .text_size(px(scale::CAPTION))
        .text_color(rgb(color))
        .child(icon.size(px(icon_size::XS)))
        .child(label)
}

/// What was decided about a call, in its row.
pub(in crate::ui) fn decision_chip(decision: &Decision, p: Palette) -> AnyElement {
    let denied = decision.denied();
    let (icon, color) = if denied {
        (Icon::new(IconName::Close), p.error)
    } else {
        (Icon::empty().path("lucide/shield-check.svg"), p.muted)
    };
    let rule = decision.rule.clone();
    chip(icon, decision.verdict(), color, p)
        .id("decision-chip")
        .debug_selector(move || {
            if denied {
                "decision-denied".into()
            } else {
                "decision-allowed".into()
            }
        })
        // The grant in the card's own words.
        .when(!rule.is_empty(), |d| {
            d.tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(rule.clone()).build(window, cx)
            })
        })
        .into_any_element()
}

/// The note a denial carried, or why the provider refused, always in view under what it denied.
pub(in crate::ui) fn decision_note(decision: &Decision, p: Palette) -> Option<Div> {
    (!decision.note.is_empty()).then(|| {
        div()
            .debug_selector(|| "decision-note".into())
            .flex()
            .items_start()
            .gap_2()
            .text_size(px(scale::META))
            .line_height(gpui::relative(1.45))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(p.muted))
                    .child(decision.note_label()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(p.text))
                    .child(decision.note.clone()),
            )
    })
}

/// A decision with no call to fold into, or one a closed line of work holds:
/// verdict, what about, the command, and any note under it. `what` stands in
/// for what the decision itself does not say.
pub(in crate::ui) fn decision_line(
    decision: &Decision,
    what: Option<(String, String)>,
    time: Option<String>,
    p: Palette,
    cx: &App,
) -> Div {
    let (about, target) = what.unwrap_or_else(|| (decision.about(), decision.target().to_owned()));
    let denied = decision.denied();
    div()
        .debug_selector(|| "decision-line".into())
        .w_full()
        .py_1()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(scale::META))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    Icon::new(if denied {
                        IconName::Close
                    } else {
                        IconName::Check
                    })
                    .size(px(icon_size::SM))
                    .flex_shrink_0()
                    .text_color(rgb(if denied { p.error } else { p.success })),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(if denied { p.error } else { p.text }))
                        .child(decision.verdict()),
                )
                .when(!about.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(240.))
                            .truncate()
                            .text_color(rgb(p.muted))
                            .child(about),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(gpui_component::Theme::global(cx).mono_font_family.clone())
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(target),
                )
                .children(time.map(|time| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.disabled))
                        .child(time)
                })),
        )
        .children(decision_note(decision, p).map(|note| note.pl(px(20.))))
}

/// The answers of a receipt: named by header in two columns, or under their
/// questions when a question has no short name.
fn answers(questions: &[DecidedQuestion], p: Palette) -> Div {
    let named = questions.iter().all(|q| {
        q.header.as_deref().is_some_and(|h| !h.trim().is_empty()) && q.label().chars().count() <= 24
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .children(questions.iter().map(|q| {
            let blank = q.answer.is_none();
            let answer = div()
                .min_w_0()
                .text_size(px(scale::BODY))
                .text_color(rgb(if blank { p.muted } else { p.text }))
                .child(q.answer_text().to_owned());
            let label = div()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(q.label().to_owned());
            if named {
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(label.w(px(112.)).flex_shrink_0().line_height(px(20.)))
                    .child(answer.flex_1().line_height(px(20.)))
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(label)
                    .child(answer)
            }
        }))
}

/// The questions as they were asked: every option, the chosen ones lit.
fn asked(questions: &[DecidedQuestion], p: Palette) -> Div {
    let option = |label: String, chosen: bool| {
        div()
            .debug_selector(move || {
                if chosen {
                    "receipt-chosen".into()
                } else {
                    "receipt-option".into()
                }
            })
            .flex()
            .items_start()
            .gap_2()
            .text_size(px(scale::META))
            .line_height(px(18.))
            .text_color(rgb(if chosen { p.text } else { p.disabled }))
            .child(
                div()
                    .w(px(icon_size::MD))
                    .h(px(18.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(chosen, |d| {
                        d.child(
                            Icon::new(IconName::Check)
                                .size(px(icon_size::SM))
                                .text_color(rgb(p.success)),
                        )
                    }),
            )
            .child(div().flex_1().min_w_0().child(label))
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .children(questions.iter().map(|q| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(q.question.clone()),
                )
                .children(q.options.iter().map(|o| option(o.clone(), q.chose(o))))
                .when(q.typed() || q.answer.is_none(), |d| {
                    d.child(option(q.answer_text().to_owned(), q.typed()))
                })
        }))
}

impl Workspace {
    /// Whether the pending card belongs in the dock: before the first
    /// message there is no transcript to put it in, and a child's transcript
    /// is not the one that asked.
    pub(in crate::ui) fn decision_docked(&self) -> bool {
        self.view.conversation.transcript.rows.is_empty() || self.view.sessions.child.is_some()
    }

    /// A row's receipt or line, when what it shows is a decision.
    pub(in crate::ui) fn render_decision_row(
        &mut self,
        row: &Row,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let decision = row.decision.as_deref()?;
        let time = decision.at_ms.map(|at| {
            timing::timestamp_label(Some(at), timing::now_ms(), self.settings.twelve_hour_clock)
        });
        if !decision.is_receipt() {
            return row
                .tool
                .is_none()
                .then(|| decision_line(decision, None, time, p, cx));
        }
        let plan = row.tool.as_ref().and_then(proposed_plan);
        let is_plan = decision.subject == "plan";
        let expandable = !is_plan || plan.is_some();
        let open_key = format!("receipt:{key}");
        let open = expandable && self.chat.open.get(&open_key).copied().unwrap_or(false);
        let body = if is_plan {
            match plan {
                Some((_, plan)) if open => {
                    Some(div().debug_selector(|| "receipt-plan".into()).child(
                        self.render_markdown(&format!("{open_key}-plan"), &plan, window, cx),
                    ))
                }
                Some((title, _)) => Some(
                    div()
                        .text_size(px(scale::BODY))
                        .text_color(rgb(p.text))
                        .child(title),
                ),
                None => None,
            }
        } else if open {
            Some(asked(&decision.questions, p))
        } else {
            Some(answers(&decision.questions, p))
        };
        let note = decision_note(decision, p);
        let has_body = body.is_some() || note.is_some();
        let (icon, color) = if decision.denied() {
            (IconName::Close, p.muted)
        } else {
            (IconName::Check, p.success)
        };
        let toggle = match (is_plan, open) {
            (true, false) => "Show plan",
            (true, true) => "Hide plan",
            (false, false) => "Show questions",
            (false, true) => "Hide questions",
        };
        let selector = if is_plan {
            "plan-receipt"
        } else {
            "question-receipt"
        };
        Some(
            chrome::chat_card(p)
                .debug_selector(move || selector.into())
                .child(
                    div()
                        .px_3()
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(icon)
                                .size(px(icon_size::MD))
                                .flex_shrink_0()
                                .text_color(rgb(color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(scale::META))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(decision.verdict()),
                        )
                        .children(time.map(|time| {
                            div()
                                .flex_shrink_0()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.disabled))
                                .child(time)
                        }))
                        .when(expandable, |d| {
                            d.child(
                                self.quiet_button(
                                    SharedString::from(format!("{open_key}-toggle")),
                                    toggle,
                                    if open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    },
                                    true,
                                )
                                .debug_selector(|| "receipt-toggle".into())
                                .py_1()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.toggle_open(open_key.clone(), false, cx)
                                    },
                                )),
                            )
                        }),
                )
                .when(has_body, |d| {
                    d.child(
                        div()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(body)
                            .children(note),
                    )
                }),
        )
    }

    pub(super) fn begin_decision_frame(&mut self, layout: ChatLayout) {
        self.decision.painted = None;
        self.decision.layout = Some(layout);
    }

    /// The card the agent is waiting on, as the last thing in the chat.
    pub(super) fn render_decision_in_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let layout = self.decision.layout.filter(|_| !self.decision_docked())?;
        let key = pending_key(&self.view)?;
        let session = self.selected_session().cloned()?;
        let approval = session
            .approval
            .as_ref()
            .map(|approval| self.render_approval_card(approval, layout, window, cx));
        let questions = session
            .questions
            .is_some()
            .then(|| self.render_questions(&session, layout.enabled, layout.compact, window, cx));
        Some(
            div()
                .debug_selector(|| "decision-in-chat".into())
                .relative()
                .w_full()
                .pt_2()
                .flex()
                .flex_col()
                .gap_2()
                .children(approval)
                .children(questions)
                .child(chrome::measure(
                    cx.entity().downgrade(),
                    move |this: &mut Self, bounds, _| this.place_decision(key, bounds),
                )),
        )
    }

    /// What the reader sees of the transcript, between the header and dock.
    fn reading_area(&self) -> (gpui::Pixels, gpui::Pixels) {
        let viewport = self.list.viewport_bounds();
        (
            viewport.top() + self.header_bounds.size.height + px(8.),
            viewport.bottom() - self.dock_height(),
        )
    }

    /// A reader at the end stays there as the card grows (a note box, its
    /// details); one taller than the reading area opens at its top instead,
    /// so a long set or plan starts with its first line.
    fn place_decision(&mut self, key: String, bounds: gpui::Bounds<gpui::Pixels>) -> bool {
        self.decision.painted = Some(bounds);
        let height = bounds.size.height;
        let (top, bottom) = self.reading_area();
        let arrived = self.decision.height.0 != key;
        if arrived {
            self.decision.arrived = Some(std::time::Instant::now());
        }
        // A chat that just opened learns its dock's height a frame late: a
        // card is placed again if it turns out not to fit after all.
        let settling = self
            .decision
            .arrived
            .is_some_and(|at| at.elapsed() < PLACE_AGAIN);
        let fresh = arrived || settling;
        let taller = height > bottom - top;
        if !arrived && self.decision.height.1 == height && !(settling && taller) {
            return false;
        }
        if !self.follow {
            self.decision.height = (key, height);
            return false;
        }
        if fresh && taller {
            self.decision.height = (key, height);
            self.pause_follow();
            self.list.scroll_by(bounds.top() - top);
        } else {
            self.decision.height = (key, height);
            self.scroll_to_tail();
        }
        true
    }

    pub(in crate::ui) fn scroll_to_tail(&self) {
        self.list.scroll_to(ListOffset {
            item_ix: self.view.conversation.transcript.rows.len(),
            offset_in_item: px(0.),
        });
    }

    /// Scroll the chat just enough to show `bounds` (a focused answer).
    pub(in crate::ui) fn reveal_in_chat(&mut self, bounds: gpui::Bounds<gpui::Pixels>) -> bool {
        let (top, bottom) = self.reading_area();
        let distance = if bounds.bottom() > bottom {
            bounds.bottom() - bottom + px(8.)
        } else if bounds.top() < top {
            bounds.top() - top - px(8.)
        } else {
            return false;
        };
        self.pause_follow();
        self.list.scroll_by(distance);
        true
    }

    /// After the list has painted: whether the pending card is out of view.
    pub(super) fn watch_decision(&self, cx: &mut Context<Self>) -> impl IntoElement {
        chrome::measure(cx.entity().downgrade(), |this: &mut Self, _, _| {
            let (top, bottom) = this.reading_area();
            let hidden = !this.decision_docked()
                && pending_key(&this.view).is_some()
                && this.decision.painted.is_none_or(|card| {
                    let shown = (card.size.height / 2.).min(px(64.));
                    card.top() + shown > bottom || card.bottom() < top + shown
                });
            let changed = hidden != this.decision.hidden;
            this.decision.hidden = hidden;
            changed
        })
    }

    /// "Waiting on you · Permission · Bash": the way back to a card that
    /// scrolled out of view.
    pub(super) fn render_waiting_pill(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.decision.hidden || self.follow || self.decision_docked() {
            return None;
        }
        let session = self.selected_session()?;
        let what = match (&session.approval, &session.questions) {
            (Some(approval), _) if approval.plan.is_some() => "Plan".to_owned(),
            (Some(approval), _) => format!("Permission · {}", approval.label),
            (None, Some(set)) if set.questions.len() > 1 => {
                format!("{} questions", set.questions.len())
            }
            (None, Some(_)) => "Question".to_owned(),
            (None, None) => return None,
        };
        let p = self.palette();
        Some(
            div()
                .absolute()
                .left_0()
                .w_full()
                .bottom(self.dock_height() + px(6.))
                .flex()
                .justify_center()
                .child(
                    chrome::interactive_control(div().id("waiting-on-you"), p, true)
                        .debug_selector(|| "waiting-on-you".into())
                        .max_w(gpui::relative(0.9))
                        .px_3()
                        .py(px(6.))
                        .rounded_full()
                        .border_1()
                        .border_color(gpui::Hsla::from(rgb(p.warning)).opacity(0.45))
                        .bg(rgb(p.surface))
                        .shadow(chrome::floating_shadow(p))
                        .occlude()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.text))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.selected)))
                        .child(status_dot(p.warning))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(format!("Waiting on you · {what}")),
                        )
                        .child(
                            Icon::new(IconName::ArrowDown)
                                .size(px(icon_size::SM))
                                .flex_shrink_0()
                                .text_color(rgb(p.muted)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.show_decision(cx))),
                ),
        )
    }

    /// Before `next` lands: when the open session's card appeared.
    pub(in crate::ui) fn note_pending(&mut self, next: &View) {
        let key = pending_key(next);
        if self.decision.noted.as_ref().map(|(key, _)| key) != key.as_ref() {
            self.decision.noted = key.map(|key| (key, std::time::Instant::now()));
        }
    }

    /// Whether `y` and `x` answer the pending request: its card is what this
    /// screen shows, and no text field has the focus.
    pub(in crate::ui) fn decision_keys_live(&self, window: &Window) -> bool {
        self.screen == Screen::Conversation
            && !self.new_session
            && !self.usage_open
            && self.extras.closing.asking.is_none()
            && !self.moving_open()
            && !self.chat_hidden(window)
            && self.view.sessions.child.is_none()
            // A chat beside it that is still opening is the one in use.
            && !self.side_in_use()
            && self.focus.is_focused(window)
            && self
                .selected_session()
                .is_some_and(|session| session.approval.is_some())
            && self.decision.layout.is_some_and(|layout| layout.enabled)
    }

    /// `y` or `x`: what Allow once and Deny do on the card (a plan's Approve
    /// plan and Keep planning).
    pub(in crate::ui) fn answer_by_key(
        &mut self,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.decision_keys_live(window) || self.deciding() {
            return;
        }
        // Never an answer to a card the reader cannot see: show it instead.
        if self.decision.hidden {
            self.show_decision(cx);
            return;
        }
        let settled = |(_, since): &(String, std::time::Instant)| since.elapsed() >= KEY_GUARD;
        if !self.decision.noted.as_ref().is_some_and(settled) {
            return;
        }
        let Some(session) = self.selected_session() else {
            return;
        };
        let card = session.card();
        let plan = session.approval.as_ref().is_some_and(|a| a.plan.is_some());
        if plan && !allow {
            self.open_deny_note(card, window, cx);
        } else {
            self.decide(Action::Approve(allow, card), cx);
        }
    }

    /// The keys that answer the card, said on it while they work.
    pub(super) fn decision_key_hint(&self, plan: bool, window: &Window) -> Option<Div> {
        let p = self.palette();
        self.decision_keys_live(window).then(|| {
            div()
                .debug_selector(|| "decision-keys".into())
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(keycap("y", p))
                .child(if plan { "approve" } else { "allow once" })
                .child(keycap("x", p))
                .child(if plan { "keep planning" } else { "deny" })
        })
    }

    fn show_decision(&mut self, cx: &mut Context<Self>) {
        self.follow = true;
        // Placed as if it had just arrived.
        self.decision.height = Default::default();
        self.scroll_to_tail();
        cx.notify();
    }

    /// Send a decision from an approval card; the card then says how it went.
    pub(super) fn decide(&mut self, action: Action, cx: &mut Context<Self>) {
        self.decided(action, cx);
    }

    /// `false` when it did not go.
    fn decided(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        if self.deciding() {
            return false;
        }
        self.decision.sent = pending_key(&self.view).map(|key| (key, Sent::Waiting));
        let went = self.acted(action, cx);
        if !went {
            self.decision.sent = None;
        }
        went
    }

    /// The open session waits on its plan: a message now would reach the
    /// agent only after the decision, so the composer sends its draft as the
    /// note that keeps it planning.
    pub(in crate::ui) fn plan_waits(&self) -> bool {
        self.view.sessions.child.is_none()
            && self
                .selected_session()
                .and_then(|session| session.approval.as_ref())
                .is_some_and(|approval| approval.plan.is_some())
    }

    /// Send `session`'s draft, with its quotes, as the note on its waiting
    /// plan. This only ever declines the plan. Attachments go as path
    /// markers: a note is text.
    pub(in crate::ui) fn keep_planning_with_draft(
        &mut self,
        session: &str,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        if self.deciding() {
            return;
        }
        let note = self.attachment_text_with(session, &draft, &[]);
        if note.chars().count() > MAX_NOTE {
            self.extras.notice = format!(
                "Too long for a note on the plan: it can have {MAX_NOTE} characters. Shorten it, or queue it."
            );
            cx.notify();
            return;
        }
        let sent = self.outgoing(session, draft, note.clone());
        self.note_sent(session, sent, cx);
        let card = self.selected_session().and_then(Session::card);
        if !self.decided(Action::DenyWithNote(note, card), cx) {
            self.take_sent(session);
        }
        self.user_sent_to(session, cx);
    }

    /// The decision on the pending approval card is on its way.
    pub(super) fn deciding(&self) -> bool {
        self.view.shell.busy && self.decision_out()
    }

    /// A decision the hub has not answered yet, taken up by the controller
    /// or not.
    pub(super) fn decision_out(&self) -> bool {
        matches!(&self.decision.sent, Some((key, Sent::Waiting))
            if Some(key) == pending_key(&self.view).as_ref())
    }

    pub(super) fn decision_status(&self) -> Option<Div> {
        let p = self.palette();
        if self.deciding() {
            return Some(chrome::notice_line("Sending…", chrome::Tone::Loading, p));
        }
        if let Some(away) = self.away_notice() {
            return Some(chrome::notice_line(away, chrome::Tone::Warning, p));
        }
        match &self.decision.sent {
            Some((key, Sent::Failed(error))) if Some(key) == pending_key(&self.view).as_ref() => {
                Some(
                    chrome::notice_line(error.clone(), chrome::Tone::Error, p)
                        .debug_selector(|| "decision-failed".into()),
                )
            }
            _ => None,
        }
    }

    pub(in crate::ui) fn note_decision_receipt(
        &mut self,
        receipt: &wks_native::controller::ActionReceipt,
    ) {
        if !settles_approval(&receipt.action) {
            return;
        }
        if let Some((key, Sent::Waiting)) = self.decision.sent.take()
            && let Some(error) = &receipt.error
        {
            self.decision.sent = Some((key, Sent::Failed(error.clone())));
        }
    }
}
