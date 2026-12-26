//! The chat's card for one browser run: while the agent works, a small live
//! picture, the site and the step, with Watch, Join in and the answer to a
//! site question; afterwards one line that opens the recording.
use std::{
    rc::Rc,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use gpui::{AnyElement, Pixels, Window};
use gpui_component::{Icon, IconName, tooltip::Tooltip};
use wks_native::browser::{
    self, Driver,
    feed::Feed,
    frame::Picture,
    runs::{Run, runs, site_of},
};

use super::{
    PLAY, icon,
    page::{ask_title, paint_shot},
    pane::{BrowserPane, Shot},
};
use crate::ui::{kit::chrome, *};

/// The live picture's room: the agent's page, 1280 × 800, at a fifth.
const PICTURE: (f32, f32) = (256., 160.);
/// The words beside it need this much; a narrower chat puts them below.
const WORDS: f32 = 260.;
/// The picture shows what goes on; the pane is where it moves smoothly.
const PICTURE_GAP: Duration = Duration::from_millis(200);
/// How often the picture asks to be drawn, to learn whether it is in view.
const LOOK: Duration = Duration::from_secs(2);
/// Not drawn for this long, it is scrolled away or covered.
const UNSEEN: Duration = Duration::from_secs(5);

/// What the chat's cards are made from. Kept until the view changes.
#[derive(Default)]
pub(in crate::ui) struct Cards {
    held: std::cell::RefCell<(Weak<View>, Rc<Vec<Run>>)>,
    picture: Option<Entity<LivePicture>>,
    /// What decided the cards' heights when the rows were last measured.
    measured: Option<(String, Vec<Shape>)>,
    /// The hub was asked for its recordings.
    asked: bool,
}

/// What a card's height comes from.
#[derive(PartialEq)]
struct Shape {
    row: usize,
    live: bool,
    beside: bool,
}

/// The newest frame of one browser, small, for as long as it is in view.
pub(super) struct LivePicture {
    controller: Controller,
    feed: Arc<Feed>,
    session: String,
    shot: Option<Shot>,
    /// How wide its room is, in the screen's own pixels.
    width: u32,
    /// When it was last drawn where the user can see it.
    seen: Instant,
    tasks: Option<[Task<()>; 2]>,
}

/// `picture` no wider than `width`: the card's room is a fifth of the page,
/// and what is not uploaded costs nothing to draw.
fn shrink(mut picture: Picture, width: u32) -> Picture {
    let (w, h) = picture.size;
    if width == 0 || w <= width {
        return picture;
    }
    let to = (
        width,
        (u64::from(h) * u64::from(width) / u64::from(w)).max(1) as u32,
    );
    // The order of the colors does not matter to it.
    if let Some(full) = image::RgbaImage::from_raw(w, h, std::mem::take(&mut picture.bgra)) {
        picture.bgra = image::imageops::thumbnail(&full, to.0, to.1).into_raw();
        picture.size = to;
    }
    picture
}

impl LivePicture {
    fn new(
        controller: Controller,
        feed: Arc<Feed>,
        session: String,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this: &mut Self, cx| {
            this.stop();
            if let Some(shot) = this.shot.take() {
                cx.retire_image(shot.image);
            }
        })
        .detach();
        Self {
            controller,
            feed,
            session,
            shot: None,
            width: 0,
            seen: Instant::now(),
            tasks: None,
        }
    }

    fn command(&self, command: browser::Command) -> bool {
        let command = crate::ui::Command::Browser(command);
        self.controller.command(command).is_ok()
    }

    /// Give the lease back.
    fn stop(&mut self) {
        if self.tasks.take().is_some() {
            self.command(browser::Command::Hide {
                session: self.session.clone(),
            });
        }
    }

    /// The pane shows this browser now, and the lease is the pane's.
    fn hand_over(&mut self) {
        self.tasks = None;
    }

    fn drawn(&mut self, width: Pixels, window: &Window, cx: &mut Context<Self>) {
        self.seen = Instant::now();
        self.width = (f32::from(width) * window.scale_factor()).ceil() as u32;
        if self.tasks.is_some()
            || !self.command(browser::Command::Watch {
                session: self.session.clone(),
                size: None,
                scale: window.scale_factor().clamp(1., 3.),
            })
        {
            return;
        }
        self.tasks = Some([self.follow(cx), self.look(cx)]);
    }

    fn follow(&self, cx: &mut Context<Self>) -> Task<()> {
        let (feed, session) = (self.feed.clone(), self.session.clone());
        cx.spawn(async move |this, cx| {
            loop {
                let raw = feed.next_frame(&session).await;
                let Ok(width) = this.read_with(cx, |this, _| this.width) else {
                    break;
                };
                let picture = cx
                    .background_executor()
                    .spawn(async move { raw.decode().ok().map(|full| shrink(full, width)) })
                    .await;
                let shown = this.update(cx, |this, cx| {
                    if let Some(shot) = picture.and_then(Shot::new) {
                        if let Some(old) = this.shot.replace(shot) {
                            cx.retire_image(old.image);
                        }
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
                // Frames that come meanwhile replace each other undecoded.
                cx.background_executor().timer(PICTURE_GAP).await;
            }
        })
    }

    /// A page at rest sends no frames, so being drawn is asked for.
    fn look(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK).await;
                let on = this.update(cx, |this, cx| {
                    if this.seen.elapsed() > UNSEEN {
                        this.stop();
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(on, Ok(true)) {
                    break;
                }
            }
        })
    }
}

impl Render for LivePicture {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let shot = self.shot.as_ref().map(|s| (s.image.clone(), s.css));
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                if !bounds.intersects(&window.content_mask().bounds) {
                    return;
                }
                if let Some(shot) = &shot {
                    paint_shot(shot, bounds, window);
                }
                let _ = this.update(cx, |this, cx| this.drawn(bounds.size.width, window, cx));
            },
        )
        .size_full()
    }
}

/// `9 steps · 14 sec`
fn facts(steps: usize, ms: Option<i64>) -> String {
    let steps = match steps {
        1 => "1 step".to_owned(),
        n => format!("{n} steps"),
    };
    match ms {
        Some(ms) if ms >= 1000 => format!("{steps} · {}", timing::duration_label(ms)),
        _ => steps,
    }
}

impl Workspace {
    /// The browser runs of the conversation on screen. None in a subagent's,
    /// nor in a session of another machine, whose browser is not shown here.
    fn browser_runs(&self) -> Rc<Vec<Run>> {
        let mut held = self.browser.cards.held.borrow_mut();
        if !std::ptr::eq(held.0.as_ptr(), Arc::as_ptr(&self.view)) {
            let found = if self.view.sessions.child.is_some() || self.selected_remote() {
                Vec::new()
            } else {
                runs(&self.view.conversation.transcript.rows)
            };
            *held = (Arc::downgrade(&self.view), Rc::new(found));
        }
        held.1.clone()
    }

    /// The agent's browser, while run `n` goes on in it.
    fn live_browser(&self, runs: &[Run], n: usize) -> Option<&browser::Browser> {
        if n + 1 != runs.len() || !self.view.shell.connected {
            return None;
        }
        let session = self.view.sessions.selected.as_ref()?;
        let state = self.view.browser.browser(session.as_str())?;
        let going = runs[n].running
            || state.driver != Driver::Nobody
            // The hub ends it a minute after the last action.
            || state.recording.is_some()
            || (self.turn_under_way().0 && runs[n].recent(timing::now_ms()));
        (!state.asks.is_empty() || (state.open && going)).then_some(state)
    }

    /// The row a run's card stands under: its first call's, or the last of
    /// the work card that call is in, where that card is drawn.
    fn card_row(&self, run: &Run) -> usize {
        self.group_of(run.first)
            .map_or(run.first, |span| span.end - 1)
    }

    /// With every redraw of the workspace: the picture and its lease go when
    /// the card has no use for them, and rows whose card changed its height
    /// are measured again.
    pub(super) fn follow_cards(&mut self, cx: &mut Context<Self>) {
        let runs = self.browser_runs();
        let session = self
            .view
            .sessions
            .selected
            .as_ref()
            .map_or_else(String::new, |id| id.to_string());
        let beside = self.browser_on_screen(&session, cx);
        let live = !runs.is_empty() && self.live_browser(&runs, runs.len() - 1).is_some();
        if let Some(picture) = &self.browser.cards.picture {
            let stale = {
                let picture = picture.read(cx);
                picture.session != session || !Arc::ptr_eq(&picture.feed, &self.view.browser.feed)
            };
            if stale || !live || beside {
                if beside && !stale {
                    picture.update(cx, |picture, _| picture.hand_over());
                }
                self.browser.cards.picture = None;
            }
        }
        if live && !beside && self.browser.cards.picture.is_none() {
            let (controller, feed) = (self.controller.clone(), self.view.browser.feed.clone());
            let session = session.clone();
            self.browser.cards.picture =
                Some(cx.new(|cx| LivePicture::new(controller, feed, session, cx)));
        }
        if runs.is_empty() {
            return;
        }
        if self.view.browser.recordings.is_some() || !self.view.shell.connected {
            self.browser.cards.asked = false;
        } else if !self.browser.cards.asked
            && self
                .view
                .may_call(wks_native::kernel::methods::BROWSER_RECORDINGS)
        {
            self.browser.cards.asked = true;
            self.command(Command::Browser(browser::Command::Recordings), cx);
        }
        let last = runs.len() - 1;
        let shapes = runs
            .iter()
            .enumerate()
            .map(|(n, run)| Shape {
                row: self.card_row(run),
                live: live && n == last,
                beside: beside && n == last,
            })
            .collect();
        let shapes = Some((session, shapes));
        if self.browser.cards.measured != shapes {
            self.browser.cards.measured = shapes;
            self.remeasure_chat();
            if self.follow {
                self.list.scroll_to(ListOffset {
                    item_ix: self.view.conversation.transcript.rows.len(),
                    offset_in_item: px(0.),
                });
            }
        }
    }

    /// The card that stands under row `ix`, if a run's does.
    pub(in crate::ui) fn render_browser_card(
        &self,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let runs = self.browser_runs();
        // More than one run can share a work card's last row.
        let mut cards = runs
            .iter()
            .enumerate()
            .filter(|(_, run)| self.card_row(run) == ix)
            .map(|(n, run)| match self.live_browser(&runs, n) {
                Some(state) => self.live_card(state, cx),
                None => self.finished_card(run, cx),
            })
            .peekable();
        cards.peek()?;
        Some(
            div()
                .w_full()
                .my_1()
                .flex()
                .flex_col()
                .gap_2()
                .children(cards)
                .into_any_element(),
        )
    }

    fn live_card(&self, state: &browser::Browser, cx: &Context<Self>) -> AnyElement {
        let p = self.palette();
        let enabled = self.view.shell.connected;
        let ask = state.asks.first();
        let beside = self.browser_on_screen(&state.session, cx);
        let (dot, who) = match state.driver {
            _ if ask.is_some() => (p.warning, "Waits for your answer"),
            Driver::User => (p.accent, "You are driving"),
            Driver::Agent => (p.busy, "Agent is driving"),
            Driver::Nobody if self.turn_under_way().0 => (p.disabled, "Agent’s browser"),
            Driver::Nobody => (p.disabled, "Done. The page is still open."),
        };
        let resting = state.driver == Driver::User
            || (state.driver == Driver::Nobody && !self.turn_under_way().0);
        let site = state.active_tab().map_or("", |tab| site_of(&tab.url));
        let (title, detail) = match ask {
            Some(ask) => (ask_title(&state.session, ask), ask.url.clone()),
            None => (
                if site.is_empty() { "New page" } else { site }.to_owned(),
                match &state.step {
                    _ if resting => String::new(),
                    Some(step) => step.words(),
                    None => String::new(),
                },
            ),
        };
        let answer = |allow: bool, remember: bool| {
            let (session, id) = (
                state.session.clone(),
                ask.map(|ask| ask.id.clone()).unwrap_or_default(),
            );
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.command(
                    Command::Browser(browser::Command::DecideSite {
                        session: session.clone(),
                        id: id.clone(),
                        allow,
                        remember,
                    }),
                    cx,
                );
            })
        };
        let watch = |id: &'static str, label: &'static str| {
            self.button(id, label, true)
                .debug_selector(move || id.into())
                .on_click(cx.listener(|this, _, window, cx| this.watch_run(window, cx)))
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if ask.is_some() {
            actions = actions
                .child(
                    self.primary_button("browser-card-once", "Allow once", enabled)
                        .debug_selector(|| "browser-card-once".into())
                        .when(enabled, |d| d.on_click(answer(true, false))),
                )
                .child(
                    self.button("browser-card-always", "Always allow", enabled)
                        .debug_selector(|| "browser-card-always".into())
                        .when(enabled, |d| d.on_click(answer(true, true))),
                )
                .child(
                    self.button("browser-card-deny", "Don’t allow", enabled)
                        .debug_selector(|| "browser-card-deny".into())
                        .when(enabled, |d| d.on_click(answer(false, false))),
                );
        } else if !beside {
            actions = actions.child(watch("browser-card-watch", "Watch")).child(
                self.button("browser-card-drive", "Join in", true)
                    .debug_selector(|| "browser-card-drive".into())
                    .on_click(cx.listener(|this, _, window, cx| this.join_run(window, cx))),
            );
        }
        let line = |text: String, size: f32, color: u32| {
            div()
                .truncate()
                .text_size(px(size))
                .text_color(rgb(color))
                .child(text)
        };
        let words = div()
            .flex_1()
            .min_w(px(WORDS))
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(dot)))
                    .child(who)
                    .when(beside, |d| {
                        d.child("·")
                            .child("Shown in the browser pane")
                            .debug_selector(|| "browser-card-beside".into())
                    }),
            )
            .child(
                // A site's name is never cut short in a question: its end is
                // what says whose it is.
                div()
                    .text_size(px(scale::LABEL))
                    .text_color(rgb(p.text))
                    .when(ask.is_none(), |d| d.truncate())
                    .child(title)
                    .debug_selector(|| "browser-card-title".into())
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                // Kept when there is no step: the card does not jump.
                line(detail, scale::META, p.muted)
                    .debug_selector(|| "browser-card-step".into())
                    .min_h(px(scale::META * 1.5)),
            )
            .when(ask.is_some() || !beside, |d| {
                d.child(div().flex_1()).child(actions.pt_2())
            });
        let picture = self.browser.cards.picture.clone().filter(|_| !beside);
        chrome::chat_card(p)
            .debug_selector(|| "browser-card".into())
            .flex_row()
            .flex_wrap()
            .children(picture.map(|picture| {
                chrome::interactive_control(div().id("browser-card-picture"), p, true)
                    .debug_selector(|| "browser-card-picture".into())
                    .flex_shrink_0()
                    .w(px(PICTURE.0))
                    .h(px(PICTURE.1))
                    .m_2()
                    .bg(chrome::tonal(p, alpha::FAINT))
                    .tooltip(|window, cx| Tooltip::new("Watch").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.watch_run(window, cx)))
                    .child(picture)
            }))
            .child(words)
            .into_any_element()
    }

    fn finished_card(&self, run: &Run, cx: &Context<Self>) -> AnyElement {
        let p = self.palette();
        let session = self.view.sessions.selected.clone().unwrap_or_default();
        let recording = self
            .view
            .browser
            .recordings
            .as_ref()
            .and_then(|all| run.recording(all, session.as_str()))
            // One the hub still writes cannot be played to its end.
            .filter(|(recording, _)| recording.ended_at.is_some());
        let site = match (site_of(&run.url), recording) {
            ("", Some((recording, _))) => site_of(&recording.url),
            (site, _) => site,
        };
        let took = run.started.zip(run.ended).map(|(from, to)| to - from);
        let key = run.key;
        let plays = recording.map(|(recording, into)| (recording.id.clone(), into));
        let line = chrome::interactive_control(
            div().id(SharedString::from(format!("browser-run-{key}"))),
            p,
            plays.is_some(),
        )
        .rounded(px(p.panel_radius - 1.))
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .text_size(px(scale::META))
        .text_color(rgb(p.muted))
        .child(
            Icon::new(IconName::Globe)
                .size(px(icon_size::MD))
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child("Used the browser"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(if site.is_empty() {
                    facts(run.calls, took)
                } else {
                    format!("{site} · {}", facts(run.calls, took))
                }),
        )
        .when_some(plays, |d, (id, into)| {
            d.hover(|s| s.bg(rgb(p.selected)))
                .child(
                    div()
                        .debug_selector(|| "browser-card-play".into())
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(icon(PLAY).size(px(icon_size::SM)))
                        .child("Play recording"),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let id = id.clone();
                    this.on_run_pane(window, cx, move |pane, window, cx| {
                        pane.play_from(&id, into, window, cx)
                    })
                }))
        });
        chrome::chat_card(p)
            .debug_selector(|| "browser-card-finished".into())
            .child(line)
            .into_any_element()
    }

    /// The pane on the selected session's browser, in this window or its own.
    fn on_run_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut BrowserPane, &mut Window, &mut Context<BrowserPane>) + 'static,
    ) {
        self.browser.own_over = None;
        self.show_browser(window, cx);
        let session = self.browser_session();
        if self.browser_popped_out(&session, cx) {
            if let Some((handle, pane)) = &self.browser.popout {
                let pane = pane.clone();
                let _ = handle.update(cx, |_, window, cx| {
                    pane.update(cx, |pane, cx| then(pane, window, cx))
                });
            }
        } else if self.browser_showing()
            && let Some(pane) = self.browser.pane.clone()
        {
            pane.update(cx, |pane, cx| then(pane, window, cx));
        }
    }

    fn watch_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_run_pane(window, cx, |pane, _, cx| pane.show_page(cx));
    }

    /// Watch, with the keyboard on the page: the user's first key or click
    /// there is theirs, and pauses the recording. The agent goes on with its work.
    fn join_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_run_pane(window, cx, |pane, window, cx| {
            pane.show_page(cx);
            window.focus(&pane.focus);
            cx.notify();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_no_larger_than_its_room() {
        let picture = |w: u32, h: u32| Picture {
            css: (1280., 800.),
            size: (w, h),
            bgra: vec![7; (w * h * 4) as usize],
            ..Default::default()
        };
        let small = shrink(picture(1280, 800), 256);
        assert_eq!((small.size, small.css), ((256, 160), (1280., 800.)));
        assert_eq!(small.bgra.len(), 256 * 160 * 4);
        assert!(small.bgra.iter().all(|byte| *byte == 7));
        assert_eq!(shrink(picture(200, 100), 256).size, (200, 100));
        assert_eq!(shrink(picture(200, 100), 0).size, (200, 100));
    }

    #[test]
    fn a_finished_run_says_how_much_and_how_long() {
        assert_eq!(facts(1, None), "1 step");
        assert_eq!(facts(9, Some(400)), "9 steps");
        assert!(facts(9, Some(14_000)).starts_with("9 steps · 14"));
    }
}
