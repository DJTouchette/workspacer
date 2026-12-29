//! The small editor a comment on diff lines is written in, floating beside
//! them. It holds the words and asks before losing them; the page that
//! opened it keeps what it is about, and what saving does.
use super::*;
use gpui::{MouseDownEvent, Pixels, Point};
use gpui_component::input::InputEvent;
use wks_native::workspace::line_comments::{self, MAX_BODY};

const WIDTH: f32 = 400.;
/// Lines of code shown above the words.
const SHOWN_CODE: usize = 4;

pub(in crate::ui) struct CommentForm {
    pub input: Entity<InputState>,
    /// Where it was opened.
    at: Point<Pixels>,
    /// The lines it is about: `src/auth.rs:41`, and their code.
    pub place: String,
    pub code: Vec<String>,
    /// What it held when it opened; `None` for a new comment.
    was: Option<String>,
    /// Closing it would lose words, so it asks.
    asking: bool,
    _typing: gpui::Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum FormEvent {
    Save,
    Delete,
    /// Escape, Cancel, or a press elsewhere.
    Close,
    Keep,
    Discard,
}

/// What the page has to do about an event.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::ui) enum FormDone {
    Saved(String),
    Deleted,
    Closed,
}

pub(in crate::ui) type OnForm = fn(&mut Workspace, FormEvent, &mut Window, &mut Context<Workspace>);

impl CommentForm {
    /// Open, empty or on `was`, with the keyboard in it.
    pub fn open(
        at: Point<Pixels>,
        place: String,
        code: Vec<String>,
        was: Option<String>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .auto_grow(3, 10)
                .placeholder("Write a comment");
            if let Some(was) = &was {
                input.set_value(was.clone(), window, cx);
                // Writing goes on where it stopped.
                let last = was.lines().last().unwrap_or_default();
                let end = gpui_component::input::Position::new(
                    was.lines().count().saturating_sub(1) as u32,
                    last.chars().count() as u32,
                );
                input.set_cursor_position(end, window, cx);
            }
            input
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let _typing = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // Writing on answers the question.
                if let Some(form) = this.comment_form_mut() {
                    form.asking = false;
                }
                cx.notify();
            }
        });
        Self {
            input,
            at,
            place,
            code,
            was,
            asking: false,
            _typing,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    #[cfg(test)]
    pub fn write_for_tests(&self, words: &str, window: &mut Window, cx: &mut Context<Workspace>) {
        self.input.update(cx, |input, cx| {
            input.set_value(words.to_owned(), window, cx)
        });
    }

    /// Ask before what was written is lost.
    pub fn ask(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.asking = true;
        self.focus(window, cx);
    }

    /// Take the question back.
    pub fn go_on(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.asking = false;
        self.focus(window, cx);
    }

    /// Closing it now would lose something that was written.
    pub fn unsaved(&self, cx: &App) -> bool {
        let text = self.input.read(cx).value();
        text.trim() != self.was.as_deref().unwrap_or_default()
    }

    pub fn event(
        &mut self,
        event: FormEvent,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<FormDone> {
        cx.notify();
        match event {
            FormEvent::Save => {
                line_comments::clean(self.input.read(cx).value().as_ref()).map(FormDone::Saved)
            }
            FormEvent::Delete => Some(FormDone::Deleted),
            FormEvent::Discard => Some(FormDone::Closed),
            FormEvent::Close if !self.unsaved(cx) => Some(FormDone::Closed),
            // Escape again goes back to writing.
            FormEvent::Close | FormEvent::Keep => {
                self.asking = event == FormEvent::Close && !self.asking;
                self.focus(window, cx);
                None
            }
        }
    }
}

impl Workspace {
    pub(in crate::ui) fn render_comment_form(
        &self,
        form: &CommentForm,
        on: OnForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let text = form.input.read(cx).value();
        let length = text.trim().chars().count();
        let can_save = (1..=MAX_BODY).contains(&length);
        let act = |event: FormEvent| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                on(this, event, window, cx)
            })
        };
        let hidden = form.code.len().saturating_sub(SHOWN_CODE);
        let code = div()
            .px_2()
            .py_1()
            .rounded(px(p.control_radius))
            .bg(rgb(p.code_block))
            .font_family(mono_font())
            .text_size(px(scale::CAPTION))
            .text_color(rgb(p.prose))
            .children(form.code.iter().take(SHOWN_CODE).map(|line| {
                let line = if line.is_empty() { " " } else { line };
                div().truncate().child(line.to_owned())
            }))
            .when(hidden > 0, |d| {
                d.child(
                    div()
                        .text_color(rgb(p.muted))
                        .child(format!("… {hidden} more")),
                )
            });
        let buttons = div().flex().items_center().gap_2();
        let buttons = if form.asking {
            buttons
                .debug_selector(|| "comment-asking".into())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.warning))
                        .child(match form.was {
                            Some(_) => "Discard your changes?",
                            None => "Discard this comment?",
                        }),
                )
                .child(
                    self.button("comment-keep", "Keep writing", true)
                        .debug_selector(|| "comment-keep".into())
                        .on_click(act(FormEvent::Keep)),
                )
                .child(
                    self.danger_button("comment-discard", "Discard", true)
                        .debug_selector(|| "comment-discard".into())
                        .on_click(act(FormEvent::Discard)),
                )
        } else {
            buttons
                .when(form.was.is_some(), |d| {
                    d.child(
                        self.danger_button("comment-delete", "Delete", true)
                            .debug_selector(|| "comment-delete".into())
                            .on_click(act(FormEvent::Delete)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(if length > MAX_BODY { p.error } else { p.muted }))
                        // Only said once it is near.
                        .when(length * 10 > MAX_BODY * 9, |d| {
                            d.debug_selector(|| "comment-length".into())
                                .child(format!("{length} of {MAX_BODY} characters"))
                        }),
                )
                .child(
                    self.button("comment-cancel", "Cancel", true)
                        .debug_selector(|| "comment-cancel".into())
                        .on_click(act(FormEvent::Close)),
                )
                .child(
                    self.primary_button("comment-save", "Save", can_save)
                        .debug_selector(|| "comment-save".into())
                        .when(can_save, |d| d.on_click(act(FormEvent::Save))),
                )
        };
        let panel = div()
            .id("comment-form")
            .debug_selector(|| "comment-form".into())
            .key_context("CommentForm")
            .on_action(cx.listener(move |this, _: &CommentSave, window, cx| {
                on(this, FormEvent::Save, window, cx)
            }))
            .on_action(cx.listener(move |this, _: &CommentClose, window, cx| {
                on(this, FormEvent::Close, window, cx)
            }))
            .occlude()
            .w(px(WIDTH))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .child(
                div()
                    .debug_selector(|| "comment-place".into())
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(form.place.clone()),
            )
            .child(code)
            .child(Input::new(&form.input))
            .child(buttons)
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.press_outside_form(event, on, window, cx)
                }),
            );
        let layer = gpui::anchored()
            .anchor(gpui::Corner::TopLeft)
            .position(gpui::point(form.at.x + px(16.), form.at.y + px(14.)))
            .snap_to_window_with_margin(px(8.))
            .child(panel);
        gpui::deferred(layer).with_priority(1).into_any_element()
    }

    /// A press beside the open form closes it, or asks and goes no further.
    /// With Shift it extends the lines the form is about.
    fn press_outside_form(
        &mut self,
        event: &MouseDownEvent,
        on: OnForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.comment_form() else {
            return;
        };
        // The field's own Cut, Copy and Paste menu hangs over the edge.
        if event.modifiers.shift || form.input.read(cx).is_context_menu_open(cx) {
            return;
        }
        if form.unsaved(cx) {
            cx.stop_propagation();
            if form.asking {
                return;
            }
        }
        on(self, FormEvent::Close, window, cx);
    }
}
