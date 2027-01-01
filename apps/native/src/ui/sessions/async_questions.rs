//! Codex's non-blocking questions as cards in the transcript, and the user's
//! replies to them read back as answers rather than raw envelopes.
//!
//! The agent keeps working while a card waits, so nothing here blocks the
//! composer. Answering sends one ordinary `sessions.sendMessage` (steering a
//! running turn, else starting one) whose text is Codex's own reply envelope
//! (`wks_native::sessions::questions`). A card counts as answered once this window sent
//! its reply, or once the transcript holds a reply naming its item; after a
//! reload with that reply outside the window it shows as unanswered again.
use super::*;
use crate::ui::conversation::transcript;
use std::rc::Rc;
use wks_native::sessions::kept_drafts as disk;
use wks_native::sessions::questions::{self as aq, AsyncQuestion, Reply};

/// `(question, answer)` pairs, in question order.
type Answers = Vec<(String, String)>;

/// Replies in one transcript, by the question item they answer.
type Replies = Rc<HashMap<String, Answers>>;

#[derive(Default)]
pub(in crate::ui) struct AsyncQuestionUi {
    /// Cards answered from this window, by card key, with what was sent.
    answered: HashMap<String, Answers>,
    /// The reply in flight: card key, message text and its answers.
    submitting: Option<(String, String, Answers)>,
    errors: HashMap<String, String>,
    /// The option chosen per (card key, question). Card keys carry their
    /// session, so each session keeps its own half-written answers.
    picks: HashMap<(String, usize), usize>,
    /// Typed answers per (card key, question), made as cards render, with
    /// the subscription that redraws on typing.
    inputs: HashMap<(String, usize), (Entity<InputState>, gpui::Subscription)>,
    /// When each card was last drawn, for evicting the least recent.
    used: HashMap<String, u64>,
    clock: u64,
    /// The transcript's replies, read once per transcript revision.
    replies: std::cell::RefCell<Option<(String, u64, Replies)>>,
}

/// Typed-answer fields kept; past this the least recently drawn card's
/// drafts go (cards scrolled far away).
const MAX_INPUTS: usize = 64;

fn card_key(session: &str, item_id: &str) -> String {
    format!("{session}\0{item_id}")
}

impl Workspace {
    /// A finished reply marks its card answered (or shows why it failed).
    pub(in crate::ui) fn sync_async_questions(&mut self, next: &View) {
        let ui = &mut self.async_questions;
        let fresh = &self.receipts.fresh;
        if fresh.is_empty() {
            return;
        }
        let Some((key, text, answers)) = ui.submitting.clone() else {
            return;
        };
        // The reply's own receipt, wherever it settled among this read's.
        let ours = fresh.iter().find(|receipt| {
            matches!(&receipt.action, Action::Send(sent) if *sent == text)
                && key.starts_with(&format!("{}\0", receipt.session))
        });
        if let Some(receipt) = ours {
            ui.submitting = None;
            match &receipt.error {
                None => {
                    if ui.answered.len() > 256 {
                        ui.answered.clear();
                    }
                    // Its draft may be put away already.
                    if let Some((session, item)) = key.split_once('\0') {
                        let kept = disk::answers_key(session, item);
                        self.unsent.borrow_mut().answers.remove(&kept);
                    }
                    ui.answered.insert(key, answers);
                }
                Some(error) => {
                    ui.errors.insert(key, error.clone());
                }
            }
        } else if !next.shell.busy
            && !next
                .sessions
                .sending
                .iter()
                .any(|(_, session)| key.starts_with(&format!("{session}\0")))
        {
            // Another control won admission first (this answer is a send:
            // it waits on nothing but a send to its own session); allow an
            // explicit retry.
            ui.submitting = None;
        }
    }

    /// Every reply in the shown transcript, by question item: read once per
    /// transcript revision rather than on every frame.
    fn transcript_replies(&self) -> Replies {
        let owner = self.chat_owner();
        let revision = transcript::transcript_stamp(&self.view.conversation.transcript);
        if let Some((cached_owner, cached, replies)) = &*self.async_questions.replies.borrow()
            && *cached_owner == owner
            && *cached == revision
        {
            return replies.clone();
        }
        let mut found: HashMap<String, Answers> = HashMap::new();
        for reply in self
            .view
            .conversation
            .transcript
            .rows
            .iter()
            .filter(|r| r.role == "You")
            .filter_map(|r| aq::parse_reply(&r.text))
            .flatten()
        {
            found
                .entry(reply.question_item_id)
                .or_default()
                .push((reply.question, reply.answer));
        }
        let replies = Rc::new(found);
        *self.async_questions.replies.borrow_mut() = Some((owner, revision, replies.clone()));
        replies
    }

    /// What answered this card: this window's reply, or one in the
    /// transcript naming the same item.
    fn async_answers(&self, key: &str, item_id: &str) -> Option<Answers> {
        if let Some(sent) = self.async_questions.answered.get(key) {
            return Some(sent.clone());
        }
        self.transcript_replies().get(item_id).cloned()
    }

    /// What is written on each card, by its kept key: nothing for one that
    /// was answered.
    pub(in crate::ui) fn async_unsent(&self, cx: &App) -> Vec<(String, disk::Kept)> {
        let ui = &self.async_questions;
        let mut cards: HashMap<&str, disk::Kept> = HashMap::new();
        for ((key, ix), (input, _)) in &ui.inputs {
            let kept = cards.entry(key).or_default();
            if kept.typed.len() <= *ix {
                kept.typed.resize(ix + 1, String::new());
            }
            kept.typed[*ix] = input.read(cx).value().to_string();
        }
        for ((key, ix), pick) in &ui.picks {
            let kept = cards.entry(key).or_default();
            if kept.picks.len() <= *ix {
                kept.picks.resize(ix + 1, Vec::new());
            }
            kept.picks[*ix] = vec![*pick];
        }
        cards
            .into_iter()
            .filter_map(|(key, kept)| {
                let (session, item) = key.split_once('\0')?;
                let kept = match self.async_answers(key, item) {
                    Some(_) => disk::Kept::default(),
                    None => kept,
                };
                Some((disk::answers_key(session, item), kept))
            })
            .collect()
    }

    /// Let go of the drafts on the cards drawn here, all but `keep`'s
    /// session: they are put away, and read back when a card is drawn again.
    pub(in crate::ui) fn drop_async_drafts(&mut self, keep: Option<&str>) {
        let kept = |key: &str| keep.is_some() && key.split_once('\0').map(|k| k.0) == keep;
        let ui = &mut self.async_questions;
        ui.used.retain(|key, _| kept(key));
        ui.inputs.retain(|(key, _), _| kept(key));
        ui.picks.retain(|(key, _), _| kept(key));
    }

    /// Drop the least recently drawn card's drafts (never `keep`'s); false
    /// when there is none to drop.
    fn evict_async_drafts(&mut self, keep: &str) -> bool {
        let ui = &mut self.async_questions;
        let Some(oldest) = ui
            .used
            .iter()
            .filter(|(key, _)| key.as_str() != keep)
            .min_by_key(|(_, at)| **at)
            .map(|(key, _)| key.clone())
        else {
            return false;
        };
        ui.used.remove(&oldest);
        ui.inputs.retain(|(key, _), _| *key != oldest);
        ui.picks.retain(|(key, _), _| *key != oldest);
        true
    }

    pub(in crate::ui) fn async_input(
        &mut self,
        key: &str,
        question: usize,
        has_options: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let slot = (key.to_owned(), question);
        if let Some((input, _)) = self.async_questions.inputs.get(&slot) {
            return input.clone();
        }
        if self.async_questions.inputs.len() >= MAX_INPUTS {
            self.stash_answers(cx);
        }
        while self.async_questions.inputs.len() >= MAX_INPUTS && self.evict_async_drafts(key) {}
        let kept = self.kept_async(key);
        let typed = kept.as_ref().and_then(|k| k.typed.get(question)).cloned();
        let pick = kept
            .as_ref()
            .and_then(|k| k.picks.get(question)?.first().copied());
        if let Some(pick) = pick {
            self.async_questions
                .picks
                .entry(slot.clone())
                .or_insert(pick);
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if has_options {
                    "Or type a different answer"
                } else {
                    "Type your answer"
                })
                .default_value(typed.unwrap_or_default())
        });
        let owner = key.to_owned();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &gpui_component::input::InputEvent, _, cx| match event {
                gpui_component::input::InputEvent::Change => {
                    this.keep_drafts_soon(cx);
                    cx.notify()
                }
                gpui_component::input::InputEvent::PressEnter { secondary: false } => {
                    this.submit_async_answers(&owner, cx)
                }
                _ => {}
            },
        );
        self.async_questions
            .inputs
            .insert(slot, (input.clone(), subscription));
        input
    }

    /// A card's typed-answer field, once rendered.
    #[cfg(all(test, feature = "ui-tests"))]
    pub(in crate::ui) fn async_questions_input(
        &self,
        key: &str,
        question: usize,
    ) -> Option<Entity<InputState>> {
        self.async_questions
            .inputs
            .get(&(key.to_owned(), question))
            .map(|(input, _)| input.clone())
    }

    /// This window sent the card's reply and the hub accepted it.
    #[cfg(all(test, feature = "ui-tests"))]
    pub(in crate::ui) fn async_answered(&self, key: &str) -> bool {
        self.async_questions.answered.contains_key(key)
    }

    /// `(question, answer)` for each question the user answered: typed text
    /// wins over a chosen option.
    fn async_draft(
        &self,
        key: &str,
        questions: &[AsyncQuestion],
        cx: &App,
    ) -> Vec<(String, String)> {
        questions
            .iter()
            .enumerate()
            .filter_map(|(ix, q)| {
                let slot = (key.to_owned(), ix);
                let typed = self
                    .async_questions
                    .inputs
                    .get(&slot)
                    .map(|(input, _)| input.read(cx).value().trim().to_owned())
                    .filter(|t| !t.is_empty());
                let answer = typed.or_else(|| {
                    let pick = *self.async_questions.picks.get(&slot)?;
                    q.options.get(pick).cloned()
                })?;
                Some((q.title.clone(), answer))
            })
            .collect()
    }

    /// The card's question row, by its key, from the selected transcript.
    fn async_row(&self, key: &str) -> Option<Arc<wks_native::conversation::transcript::Row>> {
        let session = self.view.selected_id()?;
        self.view
            .conversation
            .transcript
            .rows
            .iter()
            .rev()
            .find(|r| r.role == "Questions" && card_key(session, &r.item_id) == key)
            .cloned()
    }

    fn async_enabled(&self) -> bool {
        self.view.shell.connected
            && self.away_notice().is_none()
            && !self.composer_held()
            && self.view.sessions.child.is_none()
            && self.async_questions.submitting.is_none()
            && self.selected_session().is_some_and(|s| !s.stopped())
    }

    pub(in crate::ui) fn submit_async_answers(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(row) = self.async_row(key) else {
            return;
        };
        if !self.async_enabled() || row.item_id.is_empty() {
            return;
        }
        let answers = self.async_draft(key, &row.questions, cx);
        if answers.is_empty() {
            return;
        }
        let text = aq::reply_text(&row.item_id, &answers);
        self.async_questions.errors.remove(key);
        self.async_questions.submitting = Some((key.to_owned(), text.clone(), answers));
        let session = self.view.sessions.selected.clone();
        self.act(Action::Send(text), cx);
        if let Some(session) = session {
            self.user_sent_to(session.as_str(), cx);
        }
    }

    /// A `Questions` row: the questions with option buttons and a typed
    /// answer each, or what was answered. Outside the live chat (History, a
    /// child's transcript) it is read-only.
    pub(in crate::ui) fn render_async_questions(
        &mut self,
        row: &wks_native::conversation::transcript::Row,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let session = self.view.sessions.selected.clone().unwrap_or_default();
        let key = card_key(session.as_str(), &row.item_id);
        let live = live && !row.item_id.is_empty() && self.view.sessions.child.is_none();
        let answered = live
            .then(|| self.async_answers(&key, &row.item_id))
            .flatten();
        let enabled = live && answered.is_none() && self.async_enabled();
        if live {
            let ui = &mut self.async_questions;
            ui.clock += 1;
            ui.used.insert(key.clone(), ui.clock);
        }
        let sending = self
            .async_questions
            .submitting
            .as_ref()
            .is_some_and(|(k, ..)| *k == key);
        let submit_key = key.clone();
        let mut card = div()
            .debug_selector(|| "async-question-card".into())
            // Its own key context: Ctrl/Cmd+Enter here sends the card's
            // answers (Enter in a field does too), never the composer draft.
            .key_context("AsyncQuestion")
            .on_action(cx.listener(move |this, _: &SubmitAsyncAnswers, _, cx| {
                this.submit_async_answers(&submit_key, cx)
            }))
            .w_full()
            .p_3()
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(scale::META))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(status_dot(if answered.is_some() {
                        p.success
                    } else {
                        p.accent
                    }))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if answered.is_some() {
                                p.success
                            } else {
                                p.text
                            }))
                            .child(if answered.is_some() {
                                "Answered"
                            } else if row.questions.len() > 1 {
                                "Questions for you"
                            } else {
                                "A question for you"
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .when(answered.is_none(), |d| {
                                d.child("The agent keeps working; answer whenever you like.")
                            }),
                    ),
            );
        if let Some(answers) = &answered {
            return card.child(render_answer_list(
                answers.iter().map(|(q, a)| (q.as_str(), a.as_str())),
                p,
            ));
        }
        for (qix, question) in row.questions.iter().enumerate() {
            let slot = (key.clone(), qix);
            // First: it brings back a choice kept for the card.
            let input =
                live.then(|| self.async_input(&key, qix, !question.options.is_empty(), window, cx));
            let typed = self
                .async_questions
                .inputs
                .get(&slot)
                .is_some_and(|(input, _)| !input.read(cx).value().trim().is_empty());
            let picked = (!typed)
                .then(|| self.async_questions.picks.get(&slot).copied())
                .flatten();
            let options = question.options.iter().enumerate().map(|(oix, option)| {
                let chosen = picked == Some(oix);
                let key = key.clone();
                chrome::interactive_control(
                    div().id(SharedString::from(format!(
                        "async-option-{key}-{qix}-{oix}"
                    ))),
                    p,
                    enabled,
                )
                .debug_selector(move || format!("async-option-{qix}-{oix}"))
                .px_2()
                .py_1()
                .rounded(px(p.control_radius))
                .text_size(px(scale::META))
                .text_color(rgb(if enabled { p.text } else { p.muted }))
                .bg(if chosen {
                    gpui::Hsla::from(rgb(p.accent)).opacity(0.16)
                } else {
                    rgb(p.base).into()
                })
                .when(chosen, |d| d.font_weight(FontWeight::SEMIBOLD))
                .when(enabled && !chosen, |d| d.hover(|s| s.bg(rgb(p.selected))))
                .child(option.clone())
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        let slot = (key.clone(), qix);
                        this.async_questions.picks.insert(slot.clone(), oix);
                        this.keep_drafts_soon(cx);
                        if let Some((input, _)) = this.async_questions.inputs.get(&slot) {
                            let input = input.clone();
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        cx.notify();
                    }))
                })
            });
            let options = options.collect::<Vec<_>>();
            card = card
                .child(
                    div()
                        .debug_selector(move || format!("async-question-{qix}"))
                        .mt_1()
                        .text_size(px(scale::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(question.title.clone()),
                )
                .when(!question.options.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap_1().children(options))
                })
                .when_some(input, |d, input| {
                    d.child(
                        div()
                            .debug_selector(move || format!("async-answer-{qix}"))
                            .child(Input::new(&input).disabled(!enabled)),
                    )
                });
        }
        if !live {
            return card.child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Answer from the conversation's composer."),
            );
        }
        let ready = !self.async_draft(&key, &row.questions, cx).is_empty();
        let error = self.async_questions.errors.get(&key).cloned();
        let submit_key = key.clone();
        card.children(error.map(|error| chrome::notice_line(error, chrome::Tone::Error, p)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(sending, |d| {
                        d.child(chrome::notice_line("Sending…", chrome::Tone::Loading, p))
                    })
                    .child(
                        self.primary_button(
                            SharedString::from(format!("async-submit-{key}")),
                            if row.questions.len() > 1 {
                                "Send answers"
                            } else {
                                "Send answer"
                            },
                            enabled && ready,
                        )
                        .debug_selector(|| "async-submit".into())
                        .when(enabled && ready, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.submit_async_answers(&submit_key, cx)
                            }))
                        }),
                    ),
            )
    }
}

/// A reply to async questions, read as the answers it gives.
pub(in crate::ui) fn render_reply(replies: &[Reply], p: Palette) -> Div {
    div()
        .debug_selector(|| "async-reply".into())
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(if replies.len() > 1 {
                    "Answered the agent's questions"
                } else {
                    "Answered the agent's question"
                }),
        )
        .child(render_answer_list(
            replies
                .iter()
                .map(|r| (r.question.as_str(), r.answer.as_str())),
            p,
        ))
}

fn render_answer_list<'a>(answers: impl Iterator<Item = (&'a str, &'a str)>, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .children(answers.map(|(question, answer)| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(question.to_owned()),
                )
                .child(div().text_color(rgb(p.text)).child(answer.to_owned()))
        }))
}
