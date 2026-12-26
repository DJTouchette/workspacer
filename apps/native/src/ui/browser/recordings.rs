//! Recordings of agent runs, in the browser pane: the list, and the player.
//! The player holds what `wks_native::browser::player` decides to and
//! decodes the one frame it shows.
use std::time::{Duration, Instant};

use gpui::{AnyElement, Bounds, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, relative};
use gpui_component::{IconName, tooltip::Tooltip};
use wks_native::browser::{
    self, Recording,
    player::{Player, SPEEDS},
};

use super::{
    PAUSE, PLAY, TRASH, icon,
    page::{agent_pointer, paint_shot},
    pane::{BrowserPane, Shot},
};
use crate::ui::{Workspace, kit::chrome, *};

/// How often a playing recording moves on: a recording has at most ten
/// frames a second, and the scrubber should still glide.
const TICK: Duration = Duration::from_millis(40);

/// What the pane shows in the page's place.
pub(super) struct Shelf {
    confirm: Option<Confirm>,
    playing: Option<Playing>,
}

#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    One(String),
    All,
}

pub(super) struct Playing {
    player: Player,
    shot: Option<(usize, Shot)>,
    decoding: bool,
    unreadable: Option<usize>,
    clock: Option<Task<()>>,
    ticked: Instant,
    focus: FocusHandle,
    track: Bounds<Pixels>,
    dragging: bool,
    /// The step under way when last drawn, and since when.
    step: (Option<usize>, Instant),
    steps: gpui::UniformListScrollHandle,
}

impl Shelf {
    pub(super) fn release(self, cx: &mut App) {
        if let Some((_, shot)) = self.playing.and_then(|playing| playing.shot) {
            cx.retire_image(shot.image);
        }
    }
}

/// `1:05`, or `1:02:05`.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn days(count: u32) -> String {
    match count {
        1 => "1 day".to_owned(),
        n => format!("{n} days"),
    }
}

fn when(at: u64) -> String {
    let now = timing::now_ms().max(0) as u64;
    match now.saturating_sub(at) / 1000 {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 172_800 => "yesterday".to_owned(),
        s => format!("{} days ago", s / 86_400),
    }
}

fn title(recording: &Recording) -> String {
    match (recording.title.trim(), recording.url.trim()) {
        ("", "") => "Untitled page".to_owned(),
        ("", url) => url.to_owned(),
        (title, _) => title.to_owned(),
    }
}

impl BrowserPane {
    pub(super) fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        self.close_menu();
        if self.shelf.is_some() {
            self.shelf_away(cx);
        } else {
            self.shelf = Some(Shelf {
                confirm: None,
                playing: None,
            });
            self.command(browser::Command::Recordings);
        }
        cx.notify();
    }

    pub(super) fn shelf_away(&mut self, cx: &mut Context<Self>) {
        if let Some(shelf) = self.shelf.take() {
            shelf.release(cx);
        }
    }

    fn playing(&mut self) -> Option<&mut Playing> {
        self.shelf.as_mut()?.playing.as_mut()
    }

    /// The hub's list changed: a recording that is gone stops playing.
    pub(super) fn shelf_synced(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.state.recordings.clone() else {
            return;
        };
        let gone = self.playing().is_some_and(|playing| {
            !list
                .list
                .iter()
                .any(|r| r.id == playing.player.recording.id)
        });
        if gone {
            self.stop_playing(cx);
        }
    }

    pub(super) fn play(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self
            .state
            .recordings
            .as_ref()
            .and_then(|all| all.list.iter().find(|r| r.id == id))
            .cloned()
        else {
            return;
        };
        self.stop_playing(cx);
        let focus = cx.focus_handle();
        window.focus(&focus);
        let Some(shelf) = &mut self.shelf else {
            return;
        };
        shelf.confirm = None;
        shelf.playing = Some(Playing {
            player: Player::new(recording),
            shot: None,
            decoding: false,
            unreadable: None,
            clock: None,
            ticked: Instant::now(),
            focus,
            track: Default::default(),
            dragging: false,
            step: (None, Instant::now()),
            steps: Default::default(),
        });
        self.start_clock(cx);
        self.pump(cx);
        cx.notify();
    }

    /// Play a recording from `at`, whatever the pane shows now.
    pub(super) fn play_from(
        &mut self,
        id: &str,
        at: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shelf.is_none() {
            self.toggle_shelf(cx);
        }
        self.play(id, window, cx);
        if at > 0 {
            self.seek(at, cx);
        }
    }

    /// The live page, in place of the recordings.
    pub(super) fn show_page(&mut self, cx: &mut Context<Self>) {
        self.shelf_away(cx);
        cx.notify();
    }

    fn stop_playing(&mut self, cx: &mut Context<Self>) {
        if let Some(shelf) = &mut self.shelf
            && let Some(playing) = shelf.playing.take()
            && let Some((_, shot)) = playing.shot
        {
            cx.retire_image(shot.image);
        }
        cx.notify();
    }

    /// Ticks only while it plays.
    fn start_clock(&mut self, cx: &mut Context<Self>) {
        let Some(playing) = self.playing() else {
            return;
        };
        playing.ticked = Instant::now();
        playing.clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let on = this.update(cx, |this, cx| {
                    let Some(playing) = this.playing() else {
                        return false;
                    };
                    let now = Instant::now();
                    let ms = now.duration_since(playing.ticked).as_secs_f64() * 1e3;
                    playing.ticked = now;
                    // A window that slept does not jump ahead by that much.
                    playing.player.advance(ms.min(500.));
                    let on = playing.player.playing;
                    this.pump(cx);
                    cx.notify();
                    on
                });
                if !matches!(on, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Ask for the page the player needs next, and decode the frame it is on.
    fn pump(&mut self, cx: &mut Context<Self>) {
        let Some(playing) = self.playing() else {
            return;
        };
        let id = playing.player.recording.id.clone();
        let wanted = playing.player.wanted();
        let shown = playing.shot.as_ref().map(|(index, _)| *index);
        let frame = playing
            .player
            .frame()
            .filter(|(index, _)| Some(*index) != shown && Some(*index) != playing.unreadable)
            .filter(|_| !playing.decoding)
            .map(|(index, frame)| (index, frame.clone()));
        playing.decoding |= frame.is_some();
        if let Some(from) = wanted {
            let (reply, answer) = async_channel::bounded(1);
            self.command(browser::Command::Recording {
                id: id.clone(),
                from,
                reply,
            });
            let id = id.clone();
            cx.spawn(async move |this, cx| {
                // The sender goes unanswered when the connection does.
                let page = answer
                    .recv()
                    .await
                    .unwrap_or_else(|_| Err("The hub did not answer. Try again.".into()));
                let _ = this.update(cx, |this, cx| {
                    if let Some(playing) = this.playing().filter(|p| p.player.recording.id == id) {
                        playing.player.arrived(from, page);
                        this.pump(cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if let Some((index, raw)) = frame {
            cx.spawn(async move |this, cx| {
                let picture = cx
                    .background_executor()
                    .spawn(async move { raw.decode() })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let Some(playing) = this.playing().filter(|p| p.player.recording.id == id)
                    else {
                        return;
                    };
                    playing.decoding = false;
                    match picture.ok().and_then(Shot::new) {
                        Some(shot) => {
                            if let Some((_, old)) = playing.shot.replace((index, shot)) {
                                cx.retire_image(old.image);
                            }
                        }
                        // One damaged frame is passed over.
                        None => playing.unreadable = Some(index),
                    }
                    this.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(playing) = self.playing() {
            playing.player.toggle();
            if playing.player.playing {
                self.start_clock(cx);
            }
            self.pump(cx);
            cx.notify();
        }
    }

    fn seek(&mut self, at: u64, cx: &mut Context<Self>) {
        if let Some(playing) = self.playing() {
            playing.player.seek(at);
            playing.unreadable = None;
            self.pump(cx);
            cx.notify();
        }
    }

    fn seek_to_pointer(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(playing) = self.playing()
            && playing.track.size.width > gpui::px(0.)
        {
            let share = ((x - playing.track.origin.x) / playing.track.size.width).clamp(0., 1.);
            let at = (f64::from(share) * playing.player.length() as f64) as u64;
            self.seek(at, cx);
        }
    }

    /// To the step before or after where it is.
    fn seek_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(playing) = self.playing() else {
            return;
        };
        let at = playing.player.position();
        let steps = &playing.player.steps;
        let to = if forward {
            steps.iter().map(|s| s.at).find(|t| *t > at)
        } else {
            // A little grace, or a playing recording never gets past one.
            steps
                .iter()
                .map(|s| s.at)
                .rfind(|t| *t + 400 < at)
                .or(Some(0))
        };
        if let Some(to) = to {
            self.seek(to, cx);
        }
    }

    fn delete(&mut self, ids: Option<Vec<String>>, cx: &mut Context<Self>) {
        if let Some(shelf) = &mut self.shelf {
            shelf.confirm = None;
        }
        self.command(browser::Command::DeleteRecordings { ids });
        cx.notify();
    }

    // ── Drawing ───────────────────────────────────────────────────────────

    pub(super) fn render_shelf(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self
            .shelf
            .as_ref()
            .is_some_and(|shelf| shelf.playing.is_some())
        {
            self.render_player(workspace, window, cx)
        } else {
            self.render_list(workspace.read(cx), cx)
        }
    }

    fn render_list(&self, ws: &Workspace, cx: &Context<Self>) -> AnyElement {
        let p = ws.palette();
        let confirm = self.shelf.as_ref().and_then(|shelf| shelf.confirm.clone());
        let deleting = self.state.deleting;
        let all = self.state.recordings.clone();
        let count = all.as_ref().map_or(0, |all| all.list.len());
        let kept = all.as_ref().map(|all| {
            format!(
                "Kept for {} on the hub’s machine, in its data folder under browser-recordings. Nothing is uploaded.",
                days(all.keep_days)
            )
        });
        let off = all.as_ref().is_some_and(|all| !all.on);
        let head = div()
            .flex_shrink_0()
            .px_4()
            .pt_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Recordings"),
                    )
                    .when(count > 0 && confirm != Some(Confirm::All), |d| {
                        d.child(
                            ws.danger_button("recordings-delete-all", "Delete all", !deleting)
                                .debug_selector(|| "recordings-delete-all".into())
                                .when(!deleting, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.ask_delete(Confirm::All, cx)
                                    }))
                                }),
                        )
                    })
                    .child(
                        ws.button("recordings-back", "Back to page", true)
                            .debug_selector(|| "recordings-back".into())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_shelf(cx))),
                    ),
            )
            .children(kept.map(|kept| {
                div()
                    .debug_selector(|| "recordings-kept".into())
                    .text_size(px(scale::META))
                    .line_height(relative(1.45))
                    .text_color(rgb(p.muted))
                    .child(kept)
            }))
            .when(off, |d| {
                d.child(chrome::notice_line(
                    "New agent runs are not recorded: recording is off in Settings.",
                    chrome::Tone::Info,
                    p,
                ))
            })
            .children(
                self.state
                    .recordings_error
                    .clone()
                    .map(|error| chrome::notice_line(error, chrome::Tone::Error, p)),
            )
            .when(confirm == Some(Confirm::All), |d| {
                let bytes = all.as_ref().map_or(0, |all| all.bytes);
                d.child(self.confirm_line(
                    ws,
                    format!(
                        "Delete {}? This frees {} and cannot be undone.",
                        match count {
                            1 => "the recording".to_owned(),
                            n => format!("all {n} recordings"),
                        },
                        wks_native::conversation::links::size(bytes)
                    ),
                    None,
                    cx,
                ))
            });
        let body = match &all {
            None if self.state.recordings_error.is_none() => div()
                .p_4()
                .child(chrome::notice_line("Loading…", chrome::Tone::Loading, p))
                .into_any_element(),
            _ if count == 0 => div()
                .debug_selector(|| "recordings-empty".into())
                .flex_1()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .text_center()
                .child(
                    div()
                        .text_size(px(scale::LABEL))
                        .font_weight(FontWeight::MEDIUM)
                        .child("No recordings"),
                )
                .child(
                    div()
                        .text_size(px(scale::BODY))
                        .text_color(rgb(p.muted))
                        .child("When an agent uses the browser, what it does is recorded here."),
                )
                .into_any_element(),
            _ => div()
                .id("recordings-list")
                .debug_selector(|| "recordings-list".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_2()
                .pb_3()
                .children(all.iter().flat_map(|all| all.list.iter()).enumerate().map(
                    |(ix, recording)| self.recording_row(ws, ix, recording, &confirm, deleting, cx),
                ))
                .into_any_element(),
        };
        div()
            .debug_selector(|| "browser-recordings-page".into())
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .child(head)
            .child(body)
            .into_any_element()
    }

    fn ask_delete(&mut self, what: Confirm, cx: &mut Context<Self>) {
        if let Some(shelf) = &mut self.shelf {
            shelf.confirm = Some(what);
            cx.notify();
        }
    }

    /// The question before deleting: `id`, or everything.
    fn confirm_line(
        &self,
        ws: &Workspace,
        question: String,
        id: Option<String>,
        cx: &Context<Self>,
    ) -> Div {
        let p = ws.palette();
        div()
            .debug_selector(|| "recordings-confirm".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .text_size(px(scale::META))
                    .text_color(rgb(p.text))
                    .child(question),
            )
            .child(
                ws.button("recordings-keep", "Cancel", true)
                    .debug_selector(|| "recordings-keep".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(shelf) = &mut this.shelf {
                            shelf.confirm = None;
                        }
                        cx.notify();
                    })),
            )
            .child(
                ws.danger_button("recordings-confirm-delete", "Delete", true)
                    .debug_selector(|| "recordings-confirm-delete".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.delete(id.clone().map(|id| vec![id]), cx)
                    })),
            )
    }

    fn recording_row(
        &self,
        ws: &Workspace,
        ix: usize,
        recording: &Recording,
        confirm: &Option<Confirm>,
        deleting: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = ws.palette();
        let id = recording.id.clone();
        if *confirm == Some(Confirm::One(id.clone())) {
            return div()
                .px_2()
                .py_2()
                .child(self.confirm_line(
                    ws,
                    format!("Delete “{}”? This cannot be undone.", title(recording)),
                    Some(id),
                    cx,
                ))
                .into_any_element();
        }
        let session = ws
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id.as_str() == recording.session)
            .map(|s| ws.session_title(s));
        let mut facts = vec![when(recording.started_at)];
        facts.push(match recording.length_ms() {
            Some(ms) => clock(ms),
            None => "still recording".to_owned(),
        });
        facts.push(wks_native::conversation::links::size(recording.bytes));
        facts.extend(session);
        let deleted = id.clone();
        chrome::interactive_control(div().id(("recording", ix)), p, true)
            .debug_selector(move || format!("recording-{ix}"))
            .px_2()
            .py_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(p.control_radius))
            .hover(|s| s.bg(rgb(p.selected)))
            .child(
                icon(PLAY)
                    .flex_shrink_0()
                    .size(px(icon_size::MD))
                    .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::LABEL))
                            .child(title(recording)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(facts.join(" · ")),
                    ),
            )
            .child(
                ws.icon_button(
                    SharedString::from(format!("recording-delete-{ix}")),
                    "Delete recording",
                    icon(TRASH),
                    !deleting,
                )
                .debug_selector(move || format!("recording-delete-{ix}"))
                .when(!deleting, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.ask_delete(Confirm::One(deleted.clone()), cx)
                    }))
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.play(&id, window, cx)))
            .into_any_element()
    }

    fn render_player(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (p, still) = {
            let ws = workspace.read(cx);
            (ws.palette(), ws.settings.reduce_motion)
        };
        let tall = self.room.size.height > px(420.);
        let Some(playing) = self.playing() else {
            return div().into_any_element();
        };
        let step = playing.player.step();
        if playing.step.0 != step {
            playing.step = (step, Instant::now());
            if let Some(ix) = step {
                playing
                    .steps
                    .scroll_to_item(ix, gpui::ScrollStrategy::Center);
            }
        }
        let since = playing.step.1.elapsed();
        let count = playing.player.steps.len();
        let list_scroll = playing.steps.clone();
        let point = step.and_then(|ix| playing.player.steps[ix].point);
        let shot = playing
            .shot
            .as_ref()
            .map(|(_, shot)| (shot.image.clone(), shot.css));
        let error = playing.player.error.clone();
        let empty = playing.player.recording.frames == 0 && playing.player.recording.steps == 0;
        // The stage's size as last drawn places the pointer.
        let stage = window.use_state(cx, |_, _| Bounds::<Pixels>::default());
        let room = stage.read(cx).size;
        let pointer = shot
            .as_ref()
            .and_then(|(_, css)| {
                browser::placement::Placement::fit((room.width.into(), room.height.into()), *css)
            })
            .zip(point)
            .map(|(placed, at)| {
                agent_pointer(placed.from_page(at.0, at.1), since, still, p, window)
            });
        let has_shot = shot.is_some();
        let picture = div()
            .debug_selector(|| "player-stage".into())
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(rgb(p.code_block))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        if stage.read(cx).size != bounds.size {
                            let stage = stage.clone();
                            cx.defer(move |cx| {
                                stage.update(cx, |stage, cx| {
                                    *stage = bounds;
                                    cx.notify();
                                })
                            });
                        }
                    },
                    move |bounds, _, window, _| {
                        if let Some(shot) = &shot {
                            paint_shot(shot, bounds, window);
                        }
                    },
                )
                .size_full(),
            )
            .children(pointer)
            .when(!has_shot && error.is_none(), |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(scale::BODY))
                        .text_color(rgb(p.muted))
                        .child(if empty {
                            "This recording is empty."
                        } else {
                            "Loading…"
                        }),
                )
            });
        let focus = self.playing().map(|playing| playing.focus.clone());
        let controls = self.player_controls(workspace.read(cx), cx);
        let list = (count > 0 && tall).then(|| {
            uniform_list(
                "player-steps",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|ix| this.step_row(ix, step == Some(ix), p, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(list_scroll)
            .debug_selector(|| "player-steps".into())
            .flex_shrink_0()
            .h(px(28. * (count.min(5) as f32) + 8.))
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(rgb(p.border))
        });
        let ws = workspace.read(cx);
        let recording = self
            .shelf
            .as_ref()
            .and_then(|shelf| shelf.playing.as_ref())
            .map(|playing| playing.player.recording.clone())
            .unwrap_or_default();
        let id = recording.id.clone();
        div()
            .id("browser-player")
            .debug_selector(|| "browser-player".into())
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .when_some(focus, |d, focus| {
                d.track_focus(&focus).on_key_down(cx.listener(
                    |this, event: &gpui::KeyDownEvent, _, cx| {
                        let taken = match event.keystroke.key.as_str() {
                            "space" => {
                                this.toggle_play(cx);
                                true
                            }
                            "left" => {
                                this.seek_step(false, cx);
                                true
                            }
                            "right" => {
                                this.seek_step(true, cx);
                                true
                            }
                            _ => false,
                        };
                        if taken {
                            cx.stop_propagation();
                        }
                    },
                ))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .h(px(36.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(
                        ws.icon_button("player-back", "All recordings", IconName::ArrowLeft, true)
                            .debug_selector(|| "player-back".into())
                            .on_click(cx.listener(|this, _, _, cx| this.stop_playing(cx))),
                    )
                    .child(
                        div()
                            .debug_selector(|| "player-title".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!(
                                "{} · {}",
                                title(&recording),
                                when(recording.started_at)
                            )),
                    )
                    .child(
                        ws.icon_button(
                            "player-delete",
                            "Delete recording",
                            icon(TRASH),
                            !self.state.deleting,
                        )
                        .debug_selector(|| "player-delete".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.stop_playing(cx);
                            this.ask_delete(Confirm::One(id.clone()), cx)
                        })),
                    ),
            )
            .child(picture)
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "player-error".into())
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .child(chrome::notice_line(error, chrome::Tone::Error, p))
            }))
            .child(controls)
            .children(list)
            .into_any_element()
    }

    fn player_controls(&self, ws: &Workspace, cx: &Context<Self>) -> Div {
        let p = ws.palette();
        let Some(playing) = self.shelf.as_ref().and_then(|shelf| shelf.playing.as_ref()) else {
            return div();
        };
        let player = &playing.player;
        let length = player.length();
        let share = |at: u64| (at as f64 / length as f64).clamp(0., 1.) as f32;
        let done = share(player.position());
        // Markers closer than a mark's width would only draw a bar.
        let mut last = -1.;
        let marks: Vec<f32> = player
            .steps
            .iter()
            .map(|step| share(step.at))
            .filter(|at| {
                let apart = at - last > 0.006;
                if apart {
                    last = *at;
                }
                apart
            })
            .collect();
        let track = cx.entity().downgrade();
        let dragging = playing.dragging;
        let scrubber = div()
            .id("player-scrubber")
            .debug_selector(|| "player-scrubber".into())
            .relative()
            .flex_1()
            .min_w(px(60.))
            .h(px(20.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(playing) = this.playing() {
                        playing.dragging = true;
                    }
                    this.seek_to_pointer(event.position.x, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left_0()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(p.border))
                    .child(
                        div()
                            .h_full()
                            .w(relative(done))
                            .rounded_full()
                            .bg(rgb(p.accent)),
                    ),
            )
            .children(marks.into_iter().map(|at| {
                div()
                    .absolute()
                    .top(px(5.))
                    .left(relative(at))
                    .w(px(2.))
                    .h(px(10.))
                    .rounded(px(radius::HAIRLINE))
                    .bg(rgb(if at <= done { p.accent } else { p.muted }))
            }))
            .child(
                div()
                    .absolute()
                    .top(px(4.))
                    .left(relative(done))
                    .ml(px(-6.))
                    .size(px(12.))
                    .rounded_full()
                    .bg(rgb(p.accent)),
            )
            .child(
                canvas(
                    {
                        let track = track.clone();
                        move |bounds, _, cx| {
                            let _ = track.update(cx, |this, _| {
                                if let Some(playing) = this.playing() {
                                    playing.track = bounds;
                                }
                            });
                        }
                    },
                    move |_, _, window, _| {
                        if !dragging {
                            return;
                        }
                        let moving = track.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = moving.update(cx, |this, cx| {
                                    this.seek_to_pointer(event.position.x, cx)
                                });
                            }
                        });
                        let releasing = track.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = releasing.update(cx, |this, cx| {
                                    if let Some(playing) = this.playing() {
                                        playing.dragging = false;
                                    }
                                    cx.notify();
                                });
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        let (label, glyph) = if player.playing {
            ("Pause (Space)", PAUSE)
        } else {
            ("Play (Space)", PLAY)
        };
        div()
            .flex_shrink_0()
            .h(px(44.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(
                ws.icon_button("player-play", label, icon(glyph), true)
                    .debug_selector(|| "player-play".into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(scrubber)
            .child(
                div()
                    .debug_selector(|| "player-time".into())
                    .flex_shrink_0()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!("{} / {}", clock(player.position()), clock(length))),
            )
            .children(SPEEDS.into_iter().enumerate().map(|(ix, speed)| {
                let on = player.speed == speed;
                chrome::interactive_control(div().id(("player-speed", ix)), p, true)
                    .debug_selector(move || format!("player-speed-{ix}"))
                    .h(px(control::HEIGHT_SM))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .text_size(px(scale::META))
                    .text_color(rgb(if on { p.text } else { p.muted }))
                    .when(on, |d| d.bg(rgb(p.selected)))
                    .hover(|s| s.bg(rgb(p.selected)))
                    .child(format!("{speed}x"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(playing) = this.playing() {
                            playing.player.speed = speed;
                        }
                        this.pump(cx);
                        cx.notify();
                    }))
            }))
    }

    fn step_row(
        &mut self,
        ix: usize,
        on: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let step = self.playing()?.player.steps.get(ix)?.clone();
        let words = step.words();
        let tip = SharedString::from(words.clone());
        let at = step.at;
        Some(
            div()
                .id(("player-step", ix))
                .debug_selector(move || format!("player-step-{ix}"))
                .h(px(28.))
                .w_full()
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(p.control_radius))
                .cursor_pointer()
                .text_size(px(scale::META))
                .text_color(rgb(if on { p.text } else { p.muted }))
                .when(on, |d| d.bg(chrome::tonal(p, alpha::SUBTLE)))
                .hover(|s| s.bg(rgb(p.selected)))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(40.))
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(clock(at)),
                )
                .child(div().flex_1().min_w_0().truncate().child(words))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.seek(at, cx))),
        )
    }
}

#[cfg(all(test, feature = "ui-tests"))]
impl BrowserPane {
    pub(in crate::ui) fn player(&mut self) -> Option<&mut Player> {
        self.playing().map(|playing| &mut playing.player)
    }

    pub(in crate::ui) fn address_text(&self, cx: &gpui::App) -> String {
        self.address.read(cx).value().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_as_clocks() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(65_400), "1:05");
        assert_eq!(clock(3_725_000), "1:02:05");
        assert_eq!(days(1), "1 day");
        assert_eq!(days(7), "7 days");
    }
}
