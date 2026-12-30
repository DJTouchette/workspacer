//! The live page: its newest picture, the user's pointer and keys turned
//! into the page's, where the agent acted, and the questions and states
//! drawn over it.
use std::{ops::Range, time::Duration};

use gpui::{
    AnyElement, Bounds, ElementInputHandler, EntityInputHandler, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollWheelEvent, UTF16Selection,
    point, size,
};
use gpui_component::{Icon, IconName};
use wks_native::browser::{
    self, Go, SiteAsk,
    input::{self, Button, Input, MouseKind},
    placement::Placement,
};

use super::{
    POINTER, icon,
    pane::{BrowserPane, Mark, Shot},
};
use crate::ui::{Workspace, kit::chrome, *};

/// A wheel notch in the page's pixels, near what desktop browsers scroll.
const WHEEL_LINE: f32 = 36.;
/// How long the ring around the agent's pointer grows and fades.
const RIPPLE: Duration = Duration::from_millis(600);
/// The agent's pointer stays this long after its last step.
const POINTER_STAYS: Duration = Duration::from_secs(8);

pub(super) fn ask_title(session: &str, ask: &SiteAsk) -> String {
    let who = if session == browser::OWN {
        "This page"
    } else {
        "The agent"
    };
    format!("{who} wants to open {}", ask.name())
}

fn held(m: &Modifiers) -> u8 {
    input::modifiers(m.alt, m.control, m.platform, m.shift)
}

fn button(button: MouseButton) -> Option<Button> {
    match button {
        MouseButton::Left => Some(Button::Left),
        MouseButton::Middle => Some(Button::Middle),
        MouseButton::Right => Some(Button::Right),
        // Back and forward are the pane's own.
        MouseButton::Navigate(_) => None,
    }
}

/// Draw `shot` whole at the top of `bounds`, on whole device pixels: a
/// page at its own size is not blurred by half a pixel.
pub(super) fn paint_shot(
    shot: &(Arc<gpui::RenderImage>, (f32, f32)),
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let room = (bounds.size.width.into(), bounds.size.height.into());
    let Some(at) = Placement::fit(room, shot.1) else {
        return;
    };
    let device = window.scale_factor();
    let snap = |v: Pixels| gpui::px((f32::from(v) * device).round() / device);
    let area = Bounds::new(
        point(
            snap(bounds.origin.x + gpui::px(at.x)),
            snap(bounds.origin.y + gpui::px(at.y)),
        ),
        size(gpui::px(at.width), gpui::px(at.height)),
    );
    let _ = window.paint_image(area, Default::default(), shot.0.clone(), 0, false);
}

/// The agent's pointer at a point of the page, with a ring that grows once
/// when it has just acted.
pub(super) fn agent_pointer(
    (x, y): (f32, f32),
    age: Duration,
    still: bool,
    p: Palette,
    window: &mut Window,
) -> Div {
    let t = (age.as_secs_f32() / RIPPLE.as_secs_f32()).min(1.);
    let ring = (!still && t < 1.).then(|| {
        window.request_animation_frame();
        let grown = 1. - (1. - t).powi(3);
        let across = 10. + 34. * grown;
        div()
            .absolute()
            .left(gpui::px(x - across / 2.))
            .top(gpui::px(y - across / 2.))
            .size(gpui::px(across))
            .rounded_full()
            .border_2()
            .border_color(gpui::Hsla::from(rgb(p.accent)).opacity(1. - t))
    });
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .children(ring)
        .child(
            div()
                .debug_selector(|| "browser-agent-pointer".into())
                .absolute()
                .left(gpui::px(x))
                .top(gpui::px(y))
                // The picture's tip is a little inside its corner.
                .ml(px(-3.))
                .mt(px(-3.))
                .child(
                    icon(POINTER)
                        .size(px(icon_size::HERO))
                        .text_color(rgb(p.accent)),
                ),
        )
}

impl BrowserPane {
    pub(super) fn placement(&self) -> Option<Placement> {
        let room = self.room.size;
        Placement::fit(
            (room.width.into(), room.height.into()),
            self.shot.as_ref()?.css,
        )
    }

    /// The page's CSS pixel under a window position; `None` off the page,
    /// unless a button is held (a drag goes on along its edge).
    pub(super) fn page_point(&self, at: Point<Pixels>) -> Option<(f32, f32)> {
        let placed = self.placement()?;
        let x = f32::from(at.x - self.room.origin.x);
        let y = f32::from(at.y - self.room.origin.y);
        (self.pressed.is_some() || placed.contains(x, y)).then(|| placed.to_page(x, y))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu();
        window.focus(&self.focus);
        cx.stop_propagation();
        cx.notify();
        if self.pointing() {
            if event.button == MouseButton::Left {
                self.take_element(event.position, window, cx);
            }
            return;
        }
        let Some(button) = button(event.button) else {
            let go = match event.button {
                MouseButton::Navigate(gpui::NavigationDirection::Back) => Go::Back,
                _ => Go::Forward,
            };
            self.go(go, cx);
            return;
        };
        let Some((x, y)) = self.page_point(event.position) else {
            return;
        };
        self.pointer = (x, y);
        self.pressed = Some(button);
        self.send(Input::Mouse {
            kind: MouseKind::Down,
            x,
            y,
            button: Some(button),
            clicks: event.click_count.clamp(1, 3) as u8,
            modifiers: held(&event.modifiers),
        });
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        // Only the release of what was pressed on the page.
        if self.pressed.is_none() || self.pressed != button(event.button) {
            return;
        }
        let at = self.page_point(event.position).unwrap_or(self.pointer);
        let button = self.pressed.take();
        self.pointer = at;
        self.send(Input::Mouse {
            kind: MouseKind::Up,
            x: at.0,
            y: at.1,
            button,
            clicks: event.click_count.clamp(1, 3) as u8,
            modifiers: held(&event.modifiers),
        });
        cx.stop_propagation();
    }

    /// The pointer over an agent's page is passed on only once the user has
    /// clicked into it. Otherwise crossing the pane would count as driving,
    /// and stop the recording.
    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        if self.pointing() {
            self.point_at(event, window, cx);
            return;
        }
        if self.pressed.is_none() && !self.own() && !self.page_has_focus(window) {
            return;
        }
        let Some((x, y)) = self.page_point(event.position) else {
            return;
        };
        if (x, y) == self.pointer {
            return;
        }
        self.pointer = (x, y);
        self.send(Input::Mouse {
            kind: MouseKind::Move,
            x,
            y,
            button: self.pressed,
            clicks: 0,
            modifiers: held(&event.modifiers),
        });
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let (Some((x, y)), Some(placed)) = (self.page_point(event.position), self.placement())
        else {
            return;
        };
        let delta = event.delta.pixel_delta(gpui::px(WHEEL_LINE));
        // The wheel says how the content moves, the page how far to scroll.
        let (dx, dy) = (
            -f32::from(delta.x) / placed.scale,
            -f32::from(delta.y) / placed.scale,
        );
        if dx == 0. && dy == 0. {
            return;
        }
        self.send(Input::Wheel {
            x,
            y,
            dx,
            dy,
            modifiers: held(&event.modifiers),
        });
    }

    /// A key while the page has focus. `false` leaves it to the app: the
    /// shortcuts the terminal leaves it too, and the pane's own toggle.
    pub(in crate::ui) fn keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = &keystroke.modifiers;
        let key = keystroke.key.as_str();
        let command = m.control || m.platform;
        if command && key == "`"
            || (m.platform && key == "q")
            || (command && m.shift && matches!(key, "q" | "e" | "b"))
        {
            return false;
        }
        if key == "escape" && self.pointing() {
            self.stop_picking();
            cx.notify();
            return true;
        }
        if command && m.shift && key == "c" {
            // The workspace hands on this key while it is being changed, and
            // it knows whom an element is for.
            let pane = cx.entity();
            window.defer(cx, move |window, cx| {
                pane.update(cx, |pane, cx| pane.toggle_picking(window, cx))
            });
            return true;
        }
        // What a browser window does itself, and a page alone cannot.
        if command && !m.shift && !m.alt {
            let go = match key {
                "l" => {
                    self.focus_address(window, cx);
                    return true;
                }
                "r" => Some(Go::Reload),
                "t" => Some(Go::NewTab(None)),
                "w" => self
                    .browser()
                    .filter(|b| b.tabs.len() > 1)
                    .and_then(|b| b.active_tab())
                    .map(|tab| Go::CloseTab(tab.id.clone())),
                _ => None,
            };
            if let Some(go) = go {
                self.go(go, cx);
                return true;
            }
        }
        if key == "f5" || (m.alt && !command && matches!(key, "left" | "right")) {
            self.go(
                match key {
                    "left" => Go::Back,
                    "right" => Go::Forward,
                    _ => Go::Reload,
                },
                cx,
            );
            return true;
        }
        // The page has a clipboard of its own on the hub's side; what is
        // copied on this machine is sent as text.
        if command && key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text())
                && !text.is_empty()
            {
                self.send(Input::Text { text });
            }
            return true;
        }
        if self.browser().is_none_or(|b| !b.open) {
            return false;
        }
        // While an input method composes, its keys are its own.
        if self.composing.is_some() {
            return false;
        }
        match input::key(key, keystroke.key_char.as_deref(), held(m)) {
            Some(event) => {
                self.send(event);
                true
            }
            None => false,
        }
    }

    // ── Drawing ───────────────────────────────────────────────────────────

    pub(super) fn render_page(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (p, still) = {
            let ws = workspace.read(cx);
            (ws.palette(), ws.settings.reduce_motion)
        };
        let focused = self.page_has_focus(window);
        let open = self.browser().is_some_and(|b| b.open);
        let shot = self
            .shot
            .as_ref()
            .filter(|_| open)
            .map(|Shot { image, css }| (image.clone(), *css));
        let pointer = self.pointer_mark().and_then(|(mark, at)| {
            let placed = self.placement()?;
            let (x, y) = placed.from_page(at.0, at.1);
            Some(agent_pointer((x, y), mark.seen.elapsed(), still, p, window))
        });
        let composing = self
            .composing
            .clone()
            .zip(self.placement())
            .map(|(text, placed)| {
                let (x, y) = placed.from_page(self.pointer.0, self.pointer.1);
                chrome::card(p)
                    .debug_selector(|| "browser-composing".into())
                    .absolute()
                    .left(gpui::px(x))
                    .top(gpui::px(y))
                    .px_1()
                    .text_size(px(scale::BODY))
                    .underline()
                    .child(text)
            });
        let (view, focus) = (cx.entity(), self.focus.clone());
        let has_shot = shot.is_some();
        let page = div()
            .id("browser-page")
            .debug_selector(|| "browser-page".into())
            .key_context("BrowserPage")
            .track_focus(&self.focus)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .bg(rgb(p.code_block))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(Self::mouse_down),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(Self::mouse_down),
            )
            .on_scroll_wheel(cx.listener(|this, event, _, cx| this.wheel(event, cx)))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        if let Some(shot) = &shot {
                            paint_shot(shot, bounds, window);
                        }
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, view.clone()),
                            cx,
                        );
                    },
                )
                .size_full(),
            )
            .on_mouse_move(
                cx.listener(|this, event, window, cx| this.mouse_move(event, window, cx)),
            )
            .child(self.drag_watch(cx))
            .children(pointer)
            .children(self.pick_outline(p))
            .children(composing);
        let ws = workspace.read(cx);
        let ask = self.ask_card(ws, cx);
        let pick = self.pick_card(ws, cx);
        let message = self.message(ws, has_shot, cx);
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(page)
            .children(message)
            .children(pick)
            .children(ask)
            // Which half of the window the keys go to.
            .when(focused, |d| {
                d.child(
                    div()
                        .debug_selector(|| "browser-page-focused".into())
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .border_2()
                        .border_color(rgb(p.accent)),
                )
            })
            .into_any_element()
    }

    /// While a button is held on the page, follow the pointer anywhere in
    /// the window: the drag ends wherever it is let go.
    fn drag_watch(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity().downgrade();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let moving = entity.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase.capture() {
                        let _ = moving.update(cx, |this, cx| {
                            // Over the page its own handler hears it.
                            if this.pressed.is_some() && !bounds.contains(&event.position) {
                                this.mouse_move(event, window, cx);
                            }
                        });
                    }
                });
                let releasing = entity.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = releasing.update(cx, |this, cx| this.mouse_up(event, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Where the agent acted, while that is recent.
    fn pointer_mark(&self) -> Option<(Mark, (f32, f32))> {
        let mark = self.mark?;
        let fresh = mark.seen.elapsed() < POINTER_STAYS;
        let driving = self
            .browser()
            .is_some_and(|b| b.driver == browser::Driver::Agent);
        (fresh || driving).then_some(())?;
        Some((mark, mark.point?))
    }

    fn ask_card(&self, ws: &Workspace, cx: &Context<Self>) -> Option<Div> {
        let asks = &self.browser()?.asks;
        let ask = asks.first()?;
        let p = ws.palette();
        let answer = |allow: bool, remember: bool| {
            let id = ask.id.clone();
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.command(browser::Command::DecideSite {
                    session: this.session.clone(),
                    id: id.clone(),
                    allow,
                    remember,
                });
                cx.notify();
            })
        };
        let enabled = self.connected;
        let elsewhere = self.elsewhere().map(str::to_owned);
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .p_3()
                .flex()
                .justify_center()
                .child(
                    chrome::card(p)
                        .id("browser-ask")
                        .debug_selector(|| "browser-ask".into())
                        .occlude()
                        .w_full()
                        .max_w(px(460.))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .shadow(chrome::floating_shadow(p))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Globe)
                                        .flex_shrink_0()
                                        .size(px(icon_size::LG))
                                        .text_color(rgb(p.warning)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(scale::BODY))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(ask_title(&self.session, ask)),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "browser-ask-url".into())
                                .truncate()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(ask.url.clone()),
                        )
                        .when(asks.len() > 1, |d| {
                            d.child(
                                div()
                                    .text_size(px(scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(format!("{} more to answer after this", asks.len() - 1)),
                            )
                        })
                        // Allowed where the agent runs, by who is there.
                        .children(elsewhere.as_ref().map(|host| {
                            div()
                                .debug_selector(|| "browser-ask-there".into())
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(format!("Answer this on {host}."))
                        }))
                        .when(elsewhere.is_none(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        ws.button("browser-ask-deny", "Don’t allow", enabled)
                                            .debug_selector(|| "browser-ask-deny".into())
                                            .when(enabled, |d| d.on_click(answer(false, false))),
                                    )
                                    .child(
                                        ws.button("browser-ask-always", "Always allow", enabled)
                                            .debug_selector(|| "browser-ask-always".into())
                                            .when(enabled, |d| d.on_click(answer(true, true))),
                                    )
                                    .child(
                                        ws.primary_button(
                                            "browser-ask-once",
                                            "Allow once",
                                            enabled,
                                        )
                                        .debug_selector(|| "browser-ask-once".into())
                                        .when(enabled, |d| d.on_click(answer(true, false))),
                                    ),
                            )
                        }),
                ),
        )
    }

    /// Why there is no page, or what is wrong with the one shown.
    fn message(&self, ws: &Workspace, has_shot: bool, cx: &Context<Self>) -> Option<AnyElement> {
        let p = ws.palette();
        let refused = self.state.refused.get(&self.session);
        let browser = self.browser();
        let host = self.elsewhere().unwrap_or_default();
        let trouble = refused
            .or_else(|| browser.and_then(|b| b.error.as_ref()))
            .or(self.unreadable.as_ref());
        if has_shot {
            let (text, tone) = match trouble {
                _ if !self.connected => (
                    "Not connected to the hub. This is the page as it last was.".to_owned(),
                    chrome::Tone::Warning,
                ),
                _ if !self.linked => (
                    format!("{host} is not connected. This is the page as it last was."),
                    chrome::Tone::Warning,
                ),
                Some(error) => (error.clone(), chrome::Tone::Error),
                None => return None,
            };
            return Some(
                div()
                    .debug_selector(|| "browser-notice".into())
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .px_3()
                    .py_2()
                    .bg(rgb(p.surface))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(chrome::notice_line(text, tone, p))
                    .into_any_element(),
            );
        }
        let settings = |label| {
            ws.button("browser-to-settings", label, true)
                .debug_selector(|| "browser-to-settings".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workspace_call(window, cx, |ws, window, cx| {
                        ws.open_browser_settings(window, cx)
                    })
                }))
                .into_any_element()
        };
        let (id, title, detail, action) = if !self.connected {
            (
                "browser-disconnected",
                "Not connected",
                "The browser runs on the hub. It comes back when the hub does.".to_owned(),
                None,
            )
        } else if !self.linked {
            (
                "browser-disconnected",
                "Not connected",
                format!("{host} is not connected. Its browser comes back when it does."),
                None,
            )
        } else if !ws.view.may_call(wks_native::kernel::methods::BROWSER_WATCH) {
            (
                "browser-not-owner",
                "The browser is not shared here",
                "Only the owner of this hub can see its browser, and the hub has to be new enough to have one."
                    .to_owned(),
                None,
            )
        } else if self.unavailable() {
            let reason = match self.state.reason.trim() {
                "" => "The hub could not find a Chromium to run.",
                reason => reason,
            };
            (
                "browser-unavailable",
                "No browser to run",
                format!(
                    "{reason}\n\nInstall Chromium on the hub’s machine (on Arch: pacman -S chromium), or say where it is in Settings."
                ),
                Some(settings("Browser settings")),
            )
        } else if let Some(error) = trouble {
            (
                "browser-error",
                match self.elsewhere() {
                    Some(_) if !browser.is_some_and(|b| b.open) => "This browser is not shown here",
                    _ => "The page did not open",
                },
                error.clone(),
                None,
            )
        } else if browser.is_some_and(|b| b.open) {
            ("browser-loading", "Loading…", String::new(), None)
        } else if browser.is_some_and(|b| !b.asks.is_empty()) {
            // The question over it says what is happening.
            return None;
        } else if self.own() {
            (
                "browser-empty",
                "Your browser",
                "Type an address, or :3000 for a server on this machine. Pages open on the hub."
                    .to_owned(),
                None,
            )
        } else if let Some(session) = self.at_rest(ws) {
            (
                "browser-at-rest",
                "No browser while this session is stopped",
                match (ws.no_work_there(session), ws.paused(session)) {
                    (Some(host), true) => {
                        format!("It has one again once it is resumed on {host}.")
                    }
                    (None, true) => "It has one again once a message resumes it.".to_owned(),
                    (_, false) => "An ended session has no browser.".to_owned(),
                },
                None,
            )
        } else if let Some(host) = self.elsewhere() {
            (
                "browser-empty",
                "No page open in this session",
                format!(
                    "The agent opens one when it tests a page. You can open one yourself: type an address, or :3000 for a server on {host}."
                ),
                None,
            )
        } else {
            (
                "browser-empty",
                "No page open in this session",
                "The agent opens one here when it tests a page. You can open one yourself: type an address, or :3000 for a local server."
                    .to_owned(),
                None,
            )
        };
        Some(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_center()
                .child(
                    Icon::new(IconName::Globe)
                        .size(px(icon_size::HERO))
                        .text_color(rgb(p.muted)),
                )
                .child(
                    div()
                        .text_size(px(scale::HEADING))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .when(!detail.is_empty(), |d| {
                    d.child(
                        div()
                            .max_w(px(420.))
                            .text_size(px(scale::BODY))
                            .line_height(gpui::relative(1.5))
                            .text_color(rgb(p.muted))
                            .child(detail),
                    )
                })
                .children(action)
                .into_any_element(),
        )
    }
}

/// Text from an input method: composed here, sent to the page whole. Keys
/// that type directly never come this way (`keystroke` took them).
impl EntityInputHandler for BrowserPane {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self.composing.as_ref()?.encode_utf16().collect();
        let end = range.end.min(units.len());
        Some(String::from_utf16_lossy(&units[range.start.min(end)..end]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self
            .composing
            .as_ref()
            .map_or(0, |text| text.encode_utf16().count());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        Some(0..self.composing.as_ref()?.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = None;
        if !text.is_empty() && self.browser().is_some_and(|b| b.open) {
            self.send(Input::Text { text: text.into() });
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    /// The input method's list of candidates opens where the user last
    /// clicked: the page does not say where its caret is.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (x, y) = self.placement()?.from_page(self.pointer.0, self.pointer.1);
        Some(Bounds::new(
            bounds.origin + point(gpui::px(x), gpui::px(y)),
            size(px(1.), px(20.)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
