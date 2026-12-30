//! Pointing at an element of the page to tell the agent about it: outlined
//! under the pointer, picked with a click, and put above the message being
//! written with the user's comment and a picture. Nothing is sent.
use gpui::MouseMoveEvent;
use gpui_component::input::{InputEvent, InputState};
use wks_native::{
    browser::{
        self,
        pick::{Area, Picked},
    },
    kernel::methods,
    sessions::attachments::AttachmentSource,
};

use super::pane::{BrowserPane, Place};
use crate::ui::{Workspace, kit::chrome, *};

/// What the user is doing about an element.
#[derive(Default)]
pub(super) enum Picking {
    #[default]
    Off,
    Pointing(Pointing),
    Commenting(Box<Commenting>),
}

#[derive(Default)]
pub(super) struct Pointing {
    /// The element under the pointer.
    over: Option<(String, Area)>,
    /// The hub was asked what is there; where the pointer went meanwhile.
    asking: bool,
    next: Option<(f32, f32)>,
    /// A click is being answered.
    taking: bool,
    error: Option<String>,
}

pub(super) struct Commenting {
    picked: Picked,
    /// The session whose message it goes to.
    session: String,
    comment: Entity<InputState>,
    _events: gpui::Subscription,
}

impl BrowserPane {
    /// The session an element picked here is for, and why there is none.
    fn pick_target(&self, ws: &Workspace) -> Result<String, &'static str> {
        const NO_CHAT: &str = "Open a chat to point its agent at an element";
        let session = if self.own() {
            let sessions = &ws.view.sessions;
            let selected = sessions
                .selected
                .as_ref()
                .filter(|_| sessions.child.is_none());
            selected.ok_or(NO_CHAT)?.to_string()
        } else {
            self.session.clone()
        };
        // It goes with a picture, which only a session here takes.
        if wks_native::topology::federation::host_of(&session).is_some() {
            return Err(wks_native::topology::federation::REMOTE_ONLY_THERE);
        }
        if !ws.view.may_call(methods::BROWSER_PICK) {
            return Err("This hub is too old to point at an element");
        }
        let listed = ws
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == session.as_str());
        match listed {
            Some(row) if row.read_only_notice().is_none() && !ws.nothing_to_resume(row) => {
                Ok(session)
            }
            _ => Err(NO_CHAT),
        }
    }

    pub(super) fn pointing(&self) -> bool {
        matches!(self.picking, Picking::Pointing(_))
    }

    /// Answers on their way are for nobody any more.
    pub(super) fn stop_picking(&mut self) {
        self.picking = Picking::Off;
        self.pick_turn += 1;
    }

    pub(super) fn toggle_picking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was = !matches!(self.picking, Picking::Off);
        let can = self.workspace.upgrade().is_some_and(|ws| {
            self.connected
                && self.browser().is_some_and(|b| b.open)
                && self.pick_target(ws.read(cx)).is_ok()
        });
        self.stop_picking();
        self.shelf_away(cx);
        self.close_menu();
        if !was && can {
            self.picking = Picking::Pointing(Pointing::default());
        }
        // Escape is heard here.
        window.focus(&self.focus);
        cx.notify();
    }

    fn ask_what_is(&mut self, at: (f32, f32), full: bool, window: &Window, cx: &mut Context<Self>) {
        let (reply, answer) = async_channel::bounded(1);
        self.command(browser::Command::Pick {
            session: self.session.clone(),
            at,
            full,
            reply,
        });
        let turn = self.pick_turn;
        let window = window.window_handle();
        cx.spawn(async move |this, cx| {
            let answer = answer
                .recv()
                .await
                .unwrap_or_else(|_| Err("The hub did not answer.".to_owned()));
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    if this.pick_turn == turn {
                        this.told_what_is(answer, full, window, cx);
                    }
                })
            });
        })
        .detach();
    }

    fn told_what_is(
        &mut self,
        answer: Result<Picked, String>,
        full: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Picking::Pointing(state) = &mut self.picking else {
            return;
        };
        cx.notify();
        if !full {
            state.asking = false;
            // Nothing there, or a page between two others.
            state.over = answer.ok().map(|picked| (picked.label, picked.area));
            if let Some(at) = state.next.take() {
                state.asking = true;
                self.ask_what_is(at, false, window, cx);
            }
            return;
        }
        let picked = match answer {
            Ok(picked) => picked,
            Err(error) => {
                state.taking = false;
                state.error = Some(error);
                return;
            }
        };
        let target = self
            .workspace
            .upgrade()
            .and_then(|ws| self.pick_target(ws.read(cx)).ok());
        let Some(session) = target else {
            self.stop_picking();
            return;
        };
        let comment = cx.new(|cx| InputState::new(window, cx).placeholder("What about it?"));
        let _events = cx.subscribe_in(
            &comment,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_picked(window, cx);
                }
            },
        );
        comment.update(cx, |comment, cx| comment.focus(window, cx));
        self.picking = Picking::Commenting(Box::new(Commenting {
            picked,
            session,
            comment,
            _events,
        }));
    }

    /// The pointer moved over the page while the user points. One question
    /// at a time, and then only the newest.
    pub(super) fn point_at(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.page_point(event.position);
        let Picking::Pointing(state) = &mut self.picking else {
            return;
        };
        if state.taking {
            return;
        }
        match at {
            None => {
                state.next = None;
                if state.over.take().is_some() {
                    cx.notify();
                }
            }
            Some(at) if state.asking => state.next = Some(at),
            Some(at) => {
                state.asking = true;
                self.ask_what_is(at, false, window, cx);
            }
        }
    }

    /// A click on the page while the user points: this one.
    pub(super) fn take_element(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.page_point(at);
        if let (Picking::Pointing(state), Some(at)) = (&mut self.picking, at)
            && !state.taking
        {
            state.taking = true;
            state.error = None;
            state.next = None;
            state.asking = false;
            // What is under way is about where the pointer was before.
            self.pick_turn += 1;
            self.ask_what_is(at, true, window, cx);
            cx.notify();
        }
    }

    fn add_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Picking::Commenting(state) = std::mem::take(&mut self.picking) else {
            return;
        };
        let Commenting {
            picked,
            session,
            comment,
            ..
        } = *state;
        let comment = comment.read(cx).value().to_string();
        let popped = self.place == Place::Window;
        self.workspace_call(window, cx, move |ws, window, cx| {
            ws.hold_picked(session, picked, &comment, popped, window, cx)
        });
        cx.notify();
    }

    /// The outline over the page, under the pointer or around what was
    /// picked.
    pub(super) fn pick_outline(&self, p: Palette) -> Option<Div> {
        let (label, area) = match &self.picking {
            Picking::Off => return None,
            Picking::Pointing(state) => state.over.as_ref().map(|(label, area)| (label, *area))?,
            Picking::Commenting(state) => (&state.picked.label, state.picked.area),
        };
        let placed = self.placement()?;
        let (x, y) = placed.from_page(area.x, area.y);
        let (width, height) = (area.width * placed.scale, area.height * placed.scale);
        // Its name goes above it, or inside where the page begins.
        let above = y - placed.y >= 22.;
        Some(
            div()
                .debug_selector(|| "browser-pick-outline".into())
                .absolute()
                .left(gpui::px(x))
                .top(gpui::px(y))
                .w(gpui::px(width))
                .h(gpui::px(height))
                .border_2()
                .border_color(rgb(p.accent))
                .bg(gpui::Hsla::from(rgb(p.accent)).opacity(alpha::FAINT))
                .child(
                    div()
                        .absolute()
                        .left(px(-2.))
                        .top(px(if above { -22. } else { 0. }))
                        .px_1()
                        .whitespace_nowrap()
                        .bg(rgb(p.accent))
                        .text_color(rgb(p.base))
                        .text_size(px(scale::CAPTION))
                        .child(label.clone()),
                ),
        )
    }

    /// What to do next, and the comment on what was picked.
    pub(super) fn pick_card(&self, ws: &Workspace, cx: &Context<Self>) -> Option<Div> {
        let p = ws.palette();
        // Out of the way of what it is about, and of the agent asking for a
        // site, whose card is at the top.
        let asked = self.browser().is_some_and(|b| !b.asks.is_empty());
        let low = |area: Area| {
            let placed = self.placement();
            !asked && placed.is_some_and(|at| area.y + area.height / 2. > at.height / at.scale / 2.)
        };
        let (top, card) = match &self.picking {
            Picking::Off => return None,
            Picking::Pointing(state) => {
                let (text, tone) = match &state.error {
                    Some(error) => (error.clone(), chrome::Tone::Error),
                    None if state.taking => ("Reading it…".into(), chrome::Tone::Loading),
                    None => (
                        "Click what you want to tell the agent about. Esc stops.".to_owned(),
                        chrome::Tone::Info,
                    ),
                };
                let line = chrome::notice_line(text, tone, p);
                let card = chrome::card(p).debug_selector(|| "browser-pick-hint".into());
                (false, card.px_3().py_2().child(line))
            }
            Picking::Commenting(state) => (
                low(state.picked.area),
                self.comment_card(state, ws, cx).occlude(),
            ),
        };
        Some(
            div()
                .absolute()
                .left_0()
                .map(|d| if top { d.top_0() } else { d.bottom_0() })
                .w_full()
                .p_3()
                .flex()
                .justify_center()
                .child(card.max_w(px(460.)).shadow(chrome::floating_shadow(p))),
        )
    }

    fn comment_card(&self, state: &Commenting, ws: &Workspace, cx: &Context<Self>) -> Div {
        let p = ws.palette();
        let to = ws
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == state.session.as_str())
            .map_or_else(|| "the chat".to_owned(), |s| ws.session_title(s));
        let picture = if state.picked.withheld {
            " Without a picture: it could show a password."
        } else {
            ""
        };
        chrome::card(p)
            .debug_selector(|| "browser-pick-card".into())
            .w_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .key_context("BrowserPick")
            .on_action(cx.listener(|this, _: &PickCancel, window, cx| {
                this.stop_picking();
                window.focus(&this.focus);
                cx.notify();
            }))
            .child(
                div()
                    .truncate()
                    .text_size(px(scale::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(state.picked.label.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "browser-pick-comment".into())
                    // Heard by the field already.
                    .on_action(|_: &gpui_component::input::Enter, _, _| {})
                    .child(gpui_component::input::Input::new(&state.comment)),
            )
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "Goes above your message to {to}. Nothing is sent yet.{picture}"
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ws.button("browser-pick-cancel", "Cancel", true)
                            .debug_selector(|| "browser-pick-cancel".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_picking();
                                window.focus(&this.focus);
                                cx.notify();
                            })),
                    )
                    .child(
                        ws.primary_button("browser-pick-add", "Add to message", true)
                            .debug_selector(|| "browser-pick-add".into())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_picked(window, cx)),
                            ),
                    ),
            )
    }

    /// The toolbar's button.
    pub(super) fn pick_button(
        &self,
        ws: &Workspace,
        open: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let target = self.pick_target(ws);
        let enabled = open && target.is_ok();
        let label = target
            .err()
            .unwrap_or("Point at an element for the agent (Ctrl+Shift+C)");
        let on = !matches!(self.picking, Picking::Off);
        ws.icon_button("browser-pick", label, super::icon(super::PICK), enabled)
            .debug_selector(|| "browser-pick".into())
            .when(on, |d| d.text_color(rgb(ws.palette().accent)))
            .when(enabled, |d| {
                d.on_click(cx.listener(|this, _, window, cx| this.toggle_picking(window, cx)))
            })
    }
}

impl Workspace {
    /// Put what was picked above `session`'s draft, and show it there.
    pub(in crate::ui) fn hold_picked(
        &mut self,
        session: String,
        mut picked: Picked,
        comment: &str,
        popped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A linked machine's session cannot read a file of this one.
        let here = wks_native::topology::federation::host_of(&session).is_none();
        let shot = picked.shot.clone().filter(|_| here);
        if let Some((id, _)) = picked.board.as_mut().filter(|_| !here) {
            // Nor the board: its tools ask its own machine.
            id.clear();
        }
        self.hold_quote(&session, picked.quote(comment, shot.is_some()), cx);
        if let Some(shot) = shot {
            let source = AttachmentSource::Image {
                name: shot.name,
                bytes: shot.bytes,
            };
            self.upload(session.clone(), source, cx);
        }
        if !self.view.is_selected(&session) {
            self.command(Command::Select(session.as_str().into()), cx);
        }
        if popped {
            window.activate_window();
        } else if self.dock(window).is_none() {
            // It stands where the message is.
            self.hide_browser(window, cx);
        }
        self.focus_editor(window, cx);
        cx.notify();
    }
}
