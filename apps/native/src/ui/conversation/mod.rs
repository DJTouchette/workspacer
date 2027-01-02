//! The conversation page: the transcript under a floating title header, and
//! the dock below it with the composer. What the agent waits on (an approval,
//! a plan, questions) is a card at the end of the chat ([`decisions`]); the
//! dock keeps it only while there is no transcript to put it in.
mod chat_room;
pub(super) mod chat_window;
pub(super) mod decisions;
pub(super) mod find;
pub(super) mod island;
pub(super) mod lines;
mod live_rail;
mod made;
pub(super) mod plan;
pub(super) mod quotes;
mod reactions;
pub(super) mod side_chat;
pub(super) mod side_panel;
pub(super) mod split;
pub(super) mod tools;
pub(super) mod transcript;
pub(super) mod turn_files;
pub(super) mod turn_rail;
pub(super) mod work;
use super::*;
use wks_native::kernel::turn::TurnOutcome;
use wks_native::sessions::approval::Approval;
use wks_native::sessions::message_queue::Op as QueueOp;
use wks_native::usage::accounts::OtherAccount;

/// What sending does while a plan waits.
const KEEP_PLANNING: &str = "Keep planning with this note";

/// How far each sloped side of the status tab runs in from its base.
const NOTCH_SLANT: f32 = 14.;

/// The status tab's height above the composer; shorter where space is tight.
fn notch_height(compact: bool) -> f32 {
    if compact { 18. } else { 26. }
}

type Point = gpui::Point<gpui::Pixels>;

/// The tab's sides and top as segments from its left foot to its right foot:
/// each a point, with a control point where it curves.
fn notch_outline(
    bounds: gpui::Bounds<gpui::Pixels>,
    height: f32,
    z: f32,
) -> Vec<(Point, Option<Point>)> {
    // Everything here is in laid-out (already zoomed) pixels: `bounds` comes
    // from layout, so only the shape's own constants take the interface zoom.
    // (Zooming `bounds` again drew the right side short of the label.)
    let at = |x: f32, y: f32| bounds.origin + gpui::point(gpui::px(x), gpui::px(y));
    let w = f32::from(bounds.size.width);
    // The middle of the composer's 1px border row, where the feet join it.
    let base = height * z + 0.5;
    let s = NOTCH_SLANT * z;
    let (foot, rise, shoulder) = (5. * z, 3. * z, 3. * z);
    // Flared foot, sloped side, rounded shoulder; mirrored on the right.
    vec![
        (at(0., base), None),
        (at(foot, base - rise), Some(at(foot * 0.7, base))),
        (at(s - shoulder, 4. * z), None),
        (at(s + shoulder, 0.5), Some(at(s - z, 0.5))),
        (at(w - s - shoulder, 0.5), None),
        (at(w - s + shoulder, 4. * z), Some(at(w - s + z, 0.5))),
        (at(w - foot, base - rise), None),
        (at(w, base), Some(at(w - foot * 0.7, base))),
    ]
}

/// The tab's outline: a filled body whose base covers the composer's top
/// border, and the stroked sides and top (no base line, so the tab opens
/// into the composer).
fn notch_paths(
    bounds: gpui::Bounds<gpui::Pixels>,
    height: f32,
) -> (
    anyhow::Result<gpui::Path<gpui::Pixels>>,
    anyhow::Result<gpui::Path<gpui::Pixels>>,
) {
    let outline = notch_outline(bounds, height, zoom());
    let trace = |b: &mut gpui::PathBuilder| {
        for (ix, (to, ctrl)) in outline.iter().enumerate() {
            match (ix, ctrl) {
                (0, _) => b.move_to(*to),
                (_, Some(ctrl)) => b.curve_to(*to, *ctrl),
                (_, None) => b.line_to(*to),
            }
        }
    };
    let mut fill = gpui::PathBuilder::fill();
    trace(&mut fill);
    // A pixel past the border row: ending flush with it left an antialiased
    // sliver of the border showing under the label at fractional scales.
    // The overlap lands on the composer's own surface colour.
    let floor = bounds.origin.y + gpui::px(height * zoom() + 2.);
    fill.line_to(gpui::point(bounds.right(), floor));
    fill.line_to(gpui::point(bounds.left(), floor));
    fill.close();
    let mut stroke = gpui::PathBuilder::stroke(gpui::px(1.));
    trace(&mut stroke);
    (fill.build(), stroke.build())
}

struct ComposerActivity {
    label: String,
    /// Something is running or pending: shown in the composer's notch.
    live: bool,
    animate: bool,
}

/// What the conversation decided once per frame, for the pieces it builds.
#[derive(Clone, Copy)]
struct ChatLayout {
    narrow: bool,
    compact: bool,
    /// The selected session can take a message or decision now.
    enabled: bool,
    working: bool,
}

/// How a pending card stands out: afloat in the dock, or outlined in the
/// chat, where it is part of the conversation.
pub(in crate::ui) fn pending_frame<E: gpui::Styled>(
    card: E,
    docked: bool,
    color: u32,
    p: Palette,
) -> E {
    if docked {
        card.shadow(chrome::floating_shadow(p))
    } else {
        card.border_1()
            .border_color(gpui::Hsla::from(rgb(color)).opacity(0.45))
    }
}

/// Below this width a chat is narrow (unzoomed): a 900px window less its
/// default sidebar.
const NARROW_CHAT: f32 = 900. - 312.;

/// The tool rail's width and its gap from the chat's right edge.
const RAIL_ROOM: f32 = 70.;

impl Workspace {
    pub(super) fn render_conversation(
        &mut self,
        narrow: bool,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let selected = self.selected_session().cloned();
        let enabled = self.view.shell.connected
            && !self.view.conversation.loading
            && self
                .navigation_selected
                .as_ref()
                .is_none_or(|id| Some(id) == self.view.sessions.selected.as_ref())
            && !self.composer_held()
            && self.away_notice().is_none()
            // A launch shown ahead of its receipt has no agent to take a
            // message yet.
            && !self.view.launching_selected()
            // A resume on its way already reads Starting (not stopped): it
            // takes nothing more until its receipt.
            // A stopped one takes a message unless it has nothing to resume:
            // it resumes it, or the hub routes or refuses it.
            && selected.as_ref().is_some_and(|s| {
                // A linked machine's assistant is only read here.
                !s.read_only_here()
                    && (!s.stopped() && self.resuming.as_deref() != Some(s.id.as_str())
                        || s.stopped() && !self.nothing_to_resume(s) && self.resuming.is_none())
            });
        // An agent whose browser waits for a site is still in its turn, and can
        // be stopped.
        let working = self.view.shell.connected
            && self.away_notice().is_none()
            && selected.as_ref().is_some_and(|s| {
                let mut life = s.life();
                life.site = false;
                life.working()
            });
        let layout = ChatLayout {
            narrow,
            compact,
            enabled,
            working,
        };
        self.begin_decision_frame(layout);
        // Decided before anything is laid out against the dock's height.
        // A linked machine's read-only assistant shows its notice in the
        // composer's place, with no status tab.
        self.frame_notch_room = if selected.is_some()
            && self.view.sessions.child.is_none()
            && selected.as_ref().is_none_or(|s| !s.read_only_here())
            && self.composer_activity(layout).live
        {
            px(notch_height(compact) - if compact { 4. } else { 8. })
        } else {
            px(0.)
        };
        self.frame_pending_room = if self.docks_pending() {
            self.dock_pending_visible()
        } else {
            px(0.)
        };
        let entity = cx.entity().downgrade();
        let transcript = list(self.list.clone(), move |ix, window, cx| {
            entity
                .update(cx, |this, cx| this.render_chat_row(ix, window, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        .flex_1()
        .min_h_0()
        .pt(self.chat_top())
        // This is scrollable tail space, not a smaller viewport: history still
        // paints behind the floating dock, while the last message can clear it.
        .pb(if selected.is_some() {
            self.dock_height() + px(12.)
        } else {
            px(0.)
        });
        let terminal_panel = self.render_terminal_panel(window, cx);
        let header = self.render_chat_header(layout, selected.as_ref(), window, cx);
        let empty = self.view.conversation.transcript.rows.is_empty();
        let only_children = self.shows_only_children();
        // A thread just started with its first message (shown before the
        // hub answers, or not echoed yet): that message is the thread, in
        // the dock with how it stands, and no empty-thread invitation to
        // write a first message shows above it.
        let starting_thread = empty
            && !only_children
            && self.view.sessions.child.is_none()
            && self.view.shell.connected
            && !self.view.conversation.loading
            && self.view.sessions.selected.as_ref().is_some_and(|id| {
                self.view
                    .sessions
                    .pending_messages
                    .iter()
                    .any(|p| &p.session == id)
            });
        let chat = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .bg(rgb(p.chat))
            .child(chrome::measure(
                cx.entity().downgrade(),
                |this: &mut Self, bounds, _| {
                    let changed = this.chat_width != bounds.size.width;
                    this.chat_width = bounds.size.width;
                    changed
                },
            ))
            .when(starting_thread, |d| {
                d.child(
                    div()
                        .debug_selector(|| "state-thread-starting".into())
                        .flex_1()
                        .min_h_0(),
                )
            })
            .when(empty && !only_children && !starting_thread, |d| {
                d.child(self.render_empty_state(compact, window, cx))
            })
            .when(only_children, |d| {
                d.child(self.render_child_only(window, cx))
            })
            .when(!empty, |d| {
                d.child(transcript)
                    .child(self.wheel_smoother(cx))
                    // After the list: it marks what this frame laid out.
                    .children(self.render_turn_rail(cx))
            })
            .child(header)
            .children(self.render_find_bar(cx))
            .when_some(
                selected.as_ref().filter(|_| self.live_rail_shows(narrow)),
                |d, session| d.child(self.render_tool_rail(session, enabled, cx)),
            )
            .child(self.watch_decision(cx))
            .map(|d| match self.render_waiting_pill(cx) {
                Some(pill) => d.child(pill),
                None => d.when(!self.follow, |d| d.child(self.render_jump_latest(cx))),
            })
            .children(self.render_link_status())
            .child(self.render_dock(layout, selected.as_ref(), window, cx))
            .child(self.render_file_drop(cx));
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(p.chat))
            .child(chat)
            .children(terminal_panel)
    }

    /// The dock's height as this frame lays it out: as last measured, with
    /// the composer's status tab room as it is now rather than as it was
    /// then. The tab comes and goes with the composer's live status (a
    /// conversation loading, a turn running); taken from the lagging
    /// measure alone, the transcript's tail space stayed one frame behind
    /// it, and the messages jumped by its height a frame after they first
    /// painted on opening a conversation. A new thread's first message
    /// leaves the dock for the transcript the same way: its room goes in
    /// the frame that moves it, not a frame later.
    pub(in crate::ui) fn dock_height(&self) -> gpui::Pixels {
        (self.composer_dock_bounds.size.height - self.dock_notch_room + self.frame_notch_room
            - self.dock_pending_visible()
            + self.frame_pending_room)
            .max(px(0.))
    }

    /// How much the dock shrinks when the docked messages leave it, as last
    /// measured: their room, less what of the cards' content the height
    /// cap clips (that much is scrolled away, not in the dock's height, and
    /// the cards left behind still fill the cap up to it).
    pub(in crate::ui) fn dock_pending_visible(&self) -> gpui::Pixels {
        (self.dock_pending_room - self.dock_cards_scroll.max_offset().height).max(px(0.))
    }

    /// Whether the session's tools float in the rail rather than the title.
    /// Only where the rail clears the centred chat column, so it never
    /// covers a card's own controls at the column's edge.
    fn tools_float(&self, narrow: bool) -> bool {
        self.settings.tool_rail && !narrow && self.chat_width >= px(CHAT_WIDTH + 2. * RAIL_ROOM)
    }

    /// Whether the live rail shows, and with it the task list, the pull
    /// request and the background work, which the title then leaves out.
    pub(in crate::ui) fn live_rail_shows(&self, narrow: bool) -> bool {
        self.tools_float(narrow) && self.viewed_child().is_none()
    }

    /// The session's tools in a floating pill at the chat's right edge,
    /// centred between the title and the composer.
    fn render_tool_rail(&self, session: &Session, enabled: bool, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .top(self.header_bounds.size.height)
            .bottom(self.dock_height())
            .right_3()
            .flex()
            .items_center()
            .child(self.render_live_rail(session, enabled, cx))
    }

    /// The title capsule over a transparent fade rather than a ruled strip:
    /// history scrolls softly under the floating pill instead of colliding
    /// with a hard edge.
    fn render_chat_header(
        &mut self,
        layout: ChatLayout,
        selected: Option<&Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let title = selected
            .map(|s| self.session_title(s))
            .unwrap_or_else(|| "Your sessions".into());
        let notice = self.title_notice();
        let (title_bar, title_actions) = match self.render_child_title_bar(cx) {
            Some(bar) => (bar, None),
            None => (
                self.render_title_bar(layout.narrow, layout.enabled, &title, selected, cx),
                // Wide windows float the tools at the chat's right edge; the
                // capsule still reveals the context figures on hover.
                Some(if !self.tools_float(layout.narrow) {
                    self.chat_actions(layout.enabled, false, cx)
                } else {
                    div()
                }),
            ),
        };
        let title_island = self.render_title_island(title_bar, title_actions, notice, window, cx);
        // The rail shows the task list itself, off the conversation.
        let plan = (!self.live_rail_shows(layout.narrow))
            .then(|| self.render_pinned_plan(layout.compact, window, cx))
            .flatten();
        // A header that grows or shrinks while reading history keeps the
        // same message under the reader's eye.
        let header_size = chrome::measure(cx.entity().downgrade(), |this: &mut Self, bounds, _| {
            if this.header_bounds == bounds {
                return false;
            }
            let delta = bounds.size.height - this.header_bounds.size.height;
            if !this.follow && delta != px(0.) {
                // scroll_by, not scroll_to with `offset_in_item += delta`: a
                // shrinking header would leave a negative row offset, which
                // GPUI's list stores as given and later trips over.
                this.scroll_anchor();
                this.list.scroll_by(delta);
            }
            this.header_bounds = bounds;
            true
        });
        // The caption buttons take the right edge, so the title row's room
        // stops short of them and its centre sits left of the transcript's.
        // Nudge the capsule back by that half-gutter, as far as the room on
        // its right allows. A paint offset, not layout: the capsule's measured
        // width (which decides where the context gauge goes) never moves.
        let captioned = self.chat_under_caption(window);
        let in_split = self.in_split();
        let nudge = if captioned {
            // The widest the capsule gets: drawn last frame, or at rest with
            // its actions revealed, but never past its column (where the title
            // truncates instead). The same at rest and open, so revealing the
            // actions grows it about a fixed centre.
            let widest = self
                .title_island_width
                .max(self.title_base_width + self.title_reveal.width + px(2.))
                .min(self.header_bounds.size.width - px(40.));
            // How far right it can go before its widest outline reaches the
            // caption buttons.
            let right = self.header_bounds.center().x + widest / 2.;
            let room = window.viewport_size().width - px(chrome::CAPTION_WIDTH) - right;
            let nudge = room.clamp(px(0.), px(chrome::CAPTION_WIDTH / 2.));
            // Whole device pixels only. Layout rounds the capsule's edges, so
            // a fractional shift changes its rounded width by half a pixel,
            // and that width feeds `widest` above: the nudge and the
            // measured width would chase each other forever. A whole-pixel
            // shift never changes how the edges round.
            let scale = window.scale_factor();
            gpui::px((f32::from(nudge) * scale).floor() / scale)
        } else {
            px(0.)
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .flex()
            .justify_center()
            .bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(rgb(p.chat), 0.6),
                gpui::linear_color_stop(gpui::Hsla::from(rgb(p.chat)).opacity(0.), 1.),
            ))
            // Only the top chrome row drags, with later occluding title pills
            // and caption controls excluded by GPUI's hit test. Occluding the
            // drag surface itself keeps shell focus from cancelling OS moves.
            .when(chrome::custom_caption() && self.chat_at_top(), |d| {
                d.child(
                    chrome::drag_region(div())
                        .debug_selector(|| "chat-drag-region".into())
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(56.)),
                )
            })
            // Its close button takes as much on either side: the title stays
            // in the middle.
            .when(in_split && !captioned, |d| d.px(px(split::CLOSE_ROOM)))
            .when(captioned, |d| {
                let room = if in_split { split::CLOSE_ROOM } else { 0. };
                d.pr(px(chrome::CAPTION_WIDTH + room))
            })
            .when(in_split, |d| {
                let right = if captioned { chrome::CAPTION_WIDTH } else { 0. };
                d.child(
                    div()
                        .absolute()
                        .top_3()
                        .right(px(right + 8.))
                        .child(self.render_leave(cx)),
                )
            })
            .child(
                chrome::chat_column()
                    .relative()
                    .pt_3()
                    .pb_5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(header_size)
                    .child(
                        div()
                            .relative()
                            .left(nudge)
                            // Passes the column's width limit on to the island.
                            .max_w_full()
                            .min_w_0()
                            .flex()
                            .child(chrome::measure(
                                cx.entity().downgrade(),
                                |this: &mut Self, bounds, _| {
                                    let changed = this.title_island_width != bounds.size.width;
                                    this.title_island_width = bounds.size.width;
                                    changed
                                },
                            ))
                            .child(title_island),
                    )
                    // Centred under the capsule, so it takes the same nudge.
                    .children(plan.map(|plan| plan.relative().left(nudge))),
            )
    }

    /// The notice the title capsule carries: this window's own first, and a
    /// local backend that is still starting says so in the empty state
    /// instead.
    pub(super) fn title_notice(&self) -> String {
        // A backend that stopped on an error stays the story: an action it
        // could no longer take ("Client busy or stopped") never hides why.
        if let Some(reason) = self.backend_failure() {
            // The pane's empty state already spells the reason out in full
            // (`backend-failure`): the capsule names the state only. Not
            // when the pane shows anything else (a conversation, children's
            // work, a requested session): then the capsule carries it.
            if self.shows_connection_state() {
                self.connection_copy().title.to_owned()
            } else {
                format!("{}: {reason}", self.connection_copy().title)
            }
        } else if !self.local_notice.is_empty() {
            self.local_notice.clone()
        } else if !self.view.shell.connected
            && self.view.shell.notice.starts_with("Starting Rust backend")
        {
            String::new()
        } else if !self.view.shell.connected {
            self.view
                .shell
                .notice
                .trim_end_matches(". Reconnecting…")
                .to_owned()
        } else {
            self.view.shell.notice.clone()
        }
    }

    fn render_jump_latest(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        div()
            .absolute()
            .left_0()
            .w_full()
            .bottom(self.dock_height() + px(6.))
            .flex()
            .justify_center()
            .child(
                self.button("latest", "Jump to latest", true)
                    .shadow(chrome::floating_shadow(p))
                    .debug_selector(|| "jump-latest".into())
                    .mx_auto()
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.surface))
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.follow = true;
                        this.scroll_to_tail();
                        cx.notify();
                    })),
            )
    }

    /// The dock and its backdrop: opaque behind the cards and hint line so
    /// scrolled-back history never shows through their gaps, fading out over
    /// the 12px above them (the transcript's spare padding).
    fn render_dock(
        &mut self,
        layout: ChatLayout,
        selected: Option<&Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let compact = layout.compact;
        let composer_docked = selected.is_some() && self.view.sessions.child.is_none();
        // A linked machine's assistant: its controls are refused over the
        // link, so the composer gives way to why.
        let read_only = selected
            .filter(|_| composer_docked)
            .and_then(Session::read_only_notice);
        let docked = selected.filter(|_| self.decision_docked());
        // Gutters and the gap above the composer stay inside this clip, so
        // card shadows keep their room.
        let cards = chrome::chat_column()
            .id("conversation-dock-cards")
            .debug_selector(|| "conversation-dock-cards".into())
            .flex_shrink_0()
            .max_h(self.dock_cards_budget(selected, compact, window))
            .overflow_y_scroll()
            .track_scroll(&self.dock_cards_scroll)
            // The region stops the mouse, not each card: a card that did
            // would keep the wheel from scrolling the ones below into view.
            // What scrolls inside a card stops it, so only that moves.
            .occlude()
            .pt(px(if compact { 8. } else { 12. }))
            .pb(px(match (composer_docked, compact) {
                (false, _) => 0.,
                (true, true) => 4.,
                (true, false) => 8.,
            }))
            .flex()
            .flex_col()
            .gap(px(if compact { 4. } else { 8. }))
            .when(self.view.sessions.child.is_none(), |d| {
                d.child(self.render_pending(window, cx))
            })
            .when_some(docked.and_then(|s| s.approval.as_ref()), |d, approval| {
                d.child(self.render_approval_card(approval, layout, window, cx))
            })
            .children(selected.and_then(|session| self.render_limit_card(session, compact, cx)))
            .children(selected.and_then(|session| self.render_deaf_card(session, compact, cx)))
            .when_some(docked.filter(|s| s.questions.is_some()), |d, session| {
                d.child(self.render_questions(session, layout.enabled, compact, window, cx))
            })
            .children(
                selected
                    .filter(|_| self.view.sessions.child.is_none())
                    .and_then(|session| self.render_session_proposals(session, cx)),
            )
            .children(self.render_child_bar(cx))
            .children(
                selected
                    .filter(|_| self.view.sessions.child.is_none())
                    .and_then(|session| self.render_move_card(session, compact, cx)),
            )
            // Closest to the composer: what will be sent from it next.
            .children(selected.and_then(|session| {
                self.render_queue_panel(session, layout.enabled, compact, window, cx)
            }));
        let composer_layer = chrome::chat_column()
            .relative()
            .flex_shrink_0()
            // Room for the status tab on the composer's top edge, while it shows.
            .pt(self.frame_notch_room)
            .pb(px(if compact { 8. } else { 16. }))
            .when(composer_docked && read_only.is_none(), |d| {
                d.child(self.render_composer(layout, window, cx))
            })
            .when_some(read_only, |d, notice| {
                d.child(
                    chrome::card(p)
                        .debug_selector(|| "read-only-notice".into())
                        .occlude()
                        .w_full()
                        .px_4()
                        .py_3()
                        .rounded(px(p.composer_radius))
                        .shadow(chrome::floating_shadow(p))
                        .child(chrome::notice_line(notice, chrome::Tone::Info, p)),
                )
            })
            // After the composer, so this frame's `/` menu measure (inside
            // it) has landed when this one runs: the layer height and the
            // menu height it includes always come from the same frame.
            .child(chrome::measure(
                cx.entity().downgrade(),
                move |this: &mut Self, bounds, _| {
                    let menu = if composer_docked {
                        this.extras.slash_menu_height
                    } else {
                        gpui::Pixels::ZERO
                    };
                    let changed = this.composer_layer_height != bounds.size.height
                        || this.composer_layer_menu != menu;
                    this.composer_layer_height = bounds.size.height;
                    this.composer_layer_menu = menu;
                    changed
                },
            ));
        let notch_room = self.frame_notch_room;
        let dock_height = f32::from(self.composer_dock_bounds.size.height);
        let opaque_until = 1. - DOCK_FADE / (dock_height + DOCK_FADE).max(DOCK_FADE * 2.);
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .flex()
            .justify_center()
            .pt(px(DOCK_FADE))
            .bg(gpui::linear_gradient(
                0.,
                gpui::linear_color_stop(rgb(p.chat), opaque_until),
                gpui::linear_color_stop(gpui::Hsla::from(rgb(p.chat)).opacity(0.), 1.),
            ))
            // Two layers under one measured frame (bug #26): the cards scroll
            // in their own region, capped at what the measured composer
            // leaves of the dock's share; the composer never scrolls or
            // clips. (Measuring inside a scroll container would count as
            // content: a phantom pt+pb scroll range.)
            .child(
                chrome::chat_frame()
                    .id("conversation-dock")
                    .debug_selector(|| "conversation-dock".into())
                    .relative()
                    .flex()
                    .flex_col()
                    .child(chrome::measure(
                        cx.entity().downgrade(),
                        move |this: &mut Self, bounds, _| {
                            let changed = this.composer_dock_bounds != bounds
                                || this.dock_notch_room != notch_room;
                            this.composer_dock_bounds = bounds;
                            this.dock_notch_room = notch_room;
                            changed
                        },
                    ))
                    .child(cards)
                    .child(composer_layer),
            )
    }

    /// The height the dock's cards may take: their share of the chat's room less
    /// the measured composer, never under the floor beside a big draft.
    fn dock_cards_budget(
        &self,
        selected: Option<&Session>,
        compact: bool,
        window: &Window,
    ) -> gpui::Pixels {
        let height = self.chat_size(window).height;
        // A pending decision takes more of the dock: it is what the agent is
        // waiting on. A question set's own list scrolls inside its card; an
        // approval read in full still leaves the queue below it in view.
        let decision_pending = self.view.sessions.child.is_none()
            && self.decision_docked()
            && selected.is_some_and(|s| {
                s.questions.is_some() || (s.approval.is_some() && self.extras.approval_details)
            });
        let dock_share = height
            * match (decision_pending, compact) {
                (true, _) => 0.7,
                (false, true) => 0.45,
                (false, false) => 0.55,
            };
        // Reserve a title row, one notice row and some readable transcript.
        // Unlike the scaled UI units, the room remains physical pixels.
        let readable = if unzoom(height) < 300. {
            gpui::px(24.)
        } else {
            px(24.)
        };
        // The `/` menu does not count: it is the one that yields, capping
        // its own list (it scrolls) to what the cards leave, so an approval
        // card's actions never shrink behind it.
        let composer = (self.composer_layer_height - self.slash_menu_footprint(window)).max(px(0.));
        (dock_share - composer)
            .max(px(DOCK_CARDS_FLOOR))
            .min((height - px(104.) - gpui::px(24.) - composer).max(readable))
    }

    fn render_approval_card(
        &self,
        approval: &Approval,
        layout: ChatLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let (compact, enabled) = (layout.compact, layout.enabled && !self.deciding());
        let docked = self.decision_docked();
        if let Some(plan) = &approval.plan {
            return self.render_plan_card(plan, layout, window, cx);
        }
        let mono = gpui_component::Theme::global(cx).mono_font_family.clone();
        let label = approval.label.as_str();
        let summary = approval.summary.clone();
        let details = approval.details.clone();
        let open = self.extras.approval_details;
        // The card the user is deciding on, sent with the decision so it can
        // never land on a newer one.
        let card = self.selected_session().and_then(Session::card);
        let always = approval.always.clone();
        // Others of this project that wait on the very same.
        let same = self
            .selected_session()
            .map(|session| {
                wks_native::sessions::session::same_asks(&self.view.sessions.roster, session)
            })
            .filter(|same| {
                same.len() > 1
                    && self
                        .view
                        .may_call(wks_native::kernel::methods::SESSIONS_APPROVE_SAME)
            })
            .unwrap_or_default();
        div()
            .debug_selector(|| "approval-card".into())
            .block_mouse_except_scroll()
            .w_full()
            .p(px(if compact { 8. } else { 12. }))
            .rounded(px(p.panel_radius))
            .map(|d| pending_frame(d, docked, p.warning, p))
            .bg(rgb(p.surface))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(scale::META))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(rgb(p.warning))
                    .child(status_dot(p.warning))
                    .child(format!("Permission needed · {label}"))
                    .when(compact, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(p.text))
                                .font_family(mono.clone())
                                .child(summary.clone()),
                        )
                        .child(self.approval_toggle(
                            "approval-toggle-compact",
                            if open { "Hide" } else { "Details" },
                            cx,
                        ))
                    }),
            )
            .when(!compact, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .child(if summary.is_empty() {
                                    "Review request details".to_owned()
                                } else {
                                    summary
                                }),
                        )
                        .child(self.approval_toggle(
                            "approval-toggle",
                            if open { "Hide details" } else { "Details" },
                            cx,
                        )),
                )
            })
            .when(open, |d| {
                d.child(
                    div()
                        .id("approval-details")
                        .max_h(px(if compact { 52. } else { 120. }))
                        .overflow_y_scroll()
                        .occlude()
                        .p_3()
                        .rounded(px(p.control_radius))
                        .bg(rgb(p.code_block))
                        .border_1()
                        .border_color(rgb(p.border))
                        .font_family(mono)
                        .text_color(rgb(p.prose))
                        .child(details),
                )
            })
            .when(self.extras.deny_open, |d| {
                d.child(self.render_deny_note(enabled, "Deny and tell it", cx))
            })
            .children(self.decision_status())
            .children(self.decision_key_hint(false, window))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child({
                        let card = card.clone();
                        self.primary_button("approve", "Allow once", enabled)
                            .debug_selector(|| "approve".into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.decide(Action::Approve(true, card.clone()), cx)
                                }))
                            })
                    })
                    .when(!same.is_empty(), |d| {
                        let label = format!("Allow for all {}", same.len());
                        d.child(
                            self.button("approve-same", label, enabled)
                                .debug_selector(|| "approve-same".into())
                                .when(enabled, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide(Action::ApproveSame(same.clone()), cx)
                                    }))
                                }),
                        )
                    })
                    // One button per grant the card offers, in the hub's own
                    // words: the user sees exactly what "always" would allow.
                    .children(always.into_iter().enumerate().map(|(ix, option)| {
                        let card = card.clone();
                        let enabled = enabled && card.is_some();
                        self.button(
                            SharedString::from(format!("always-option-{ix}")),
                            option.label.clone(),
                            enabled,
                        )
                        .debug_selector(move || format!("always-option-{ix}"))
                        .when(enabled, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let Some(card) = card.clone() else {
                                    return;
                                };
                                this.decide(
                                    Action::AlwaysAllow {
                                        option: option.id.clone(),
                                        label: option.label.clone(),
                                        card,
                                    },
                                    cx,
                                )
                            }))
                        })
                    }))
                    .child({
                        let card = card.clone();
                        self.button("deny", "Deny", enabled)
                            .debug_selector(|| "deny".into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.decide(Action::Approve(false, card.clone()), cx)
                                }))
                            })
                    })
                    // Claude reads a deny's note (stream: the deny message; PTY:
                    // the hook's reason); Codex gets it as a user message
                    // ("Denied …: note"). Other providers have no field for it.
                    .when(
                        !self.extras.deny_open
                            && self
                                .selected_session()
                                .is_some_and(|s| s.provider.launchable()),
                        |d| {
                            d.child(
                                self.button("deny-with-note", "Deny with note…", enabled)
                                    .debug_selector(|| "deny-with-note".into())
                                    .when(enabled, |d| {
                                        let card = card.clone();
                                        d.on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_deny_note(card.clone(), window, cx)
                                        }))
                                    }),
                            )
                        },
                    ),
            )
    }

    /// Claude finished planning (`ExitPlanMode` waiting for approval): the
    /// plan itself, readable, with Approve plan / Keep planning. Keeping on
    /// planning is a deny with a note, so the feedback reaches the model.
    fn render_plan_card(
        &self,
        plan: &str,
        layout: ChatLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let (compact, enabled) = (layout.compact, layout.enabled && !self.deciding());
        let docked = self.decision_docked();
        let card = self.selected_session().and_then(Session::card);
        let note_card = card.clone();
        div()
            .debug_selector(|| "plan-card".into())
            .block_mouse_except_scroll()
            .w_full()
            .p(px(if compact { 8. } else { 12. }))
            .rounded(px(p.panel_radius))
            .map(|d| pending_frame(d, docked, p.accent, p))
            .bg(rgb(p.surface))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(scale::META))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(rgb(p.accent))
                    .child(status_dot(p.accent))
                    .child("Plan ready · review it before Claude starts"),
            )
            .child(
                div()
                    .id("plan-body")
                    .debug_selector(|| "plan-body".into())
                    // In the chat it reads in full, scrolling with it.
                    .when(docked, |d| {
                        d.max_h(px(if compact { 140. } else { 320. }))
                            .overflow_y_scroll()
                            .occlude()
                    })
                    .px_3()
                    .py_2()
                    .rounded(px(p.control_radius))
                    .bg(rgb(p.chat))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(self.render_markdown("approval-plan", plan, window, cx)),
            )
            .when(self.extras.deny_open, |d| {
                d.child(self.render_deny_note(enabled, "Keep planning", cx))
            })
            .children(self.decision_status())
            .children(self.decision_key_hint(true, window))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.primary_button("approve", "Approve plan", enabled)
                            .debug_selector(|| "plan-approve".into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.decide(Action::Approve(true, card.clone()), cx)
                                }))
                            }),
                    )
                    .when(!self.extras.deny_open, |d| {
                        d.child(
                            self.button("plan-revise", "Keep planning…", enabled)
                                .debug_selector(|| "plan-revise".into())
                                .when(enabled, |d| {
                                    d.on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_deny_note(note_card.clone(), window, cx)
                                    }))
                                }),
                        )
                    }),
            )
    }

    /// An interrupt the agent did not answer: say so, and offer to end it
    /// and start it again on the same conversation.
    fn render_deaf_card(
        &self,
        session: &Session,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        session.interrupt_unanswered?;
        let p = self.palette();
        let can = session.provider.resumable()
            && self.view.shell.connected
            && !self.view.shell.busy
            && self
                .view
                .may_call(wks_native::kernel::methods::SESSIONS_END_AND_RESUME);
        Some(
            div()
                .debug_selector(|| "deaf-card".into())
                .block_mouse_except_scroll()
                .w_full()
                .p(px(if compact { 8. } else { 12. }))
                .rounded(px(p.panel_radius))
                .shadow(chrome::floating_shadow(p))
                .bg(rgb(p.surface))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(scale::META))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(rgb(p.warning))
                        .child(status_dot(p.warning))
                        .child("The agent has not answered the interrupt"),
                )
                .child(div().text_color(rgb(p.muted)).child(
                    "It may still stop by itself. Ending it stops what it is running; the conversation goes on from here.",
                ))
                .child(
                    div().flex().child(
                        self.primary_button("end-and-resume", "End and resume", can)
                            .debug_selector(|| "end-and-resume".into())
                            .when(can, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    this.act(Action::EndAndResume, cx)
                                }))
                            }),
                    ),
                ),
        )
    }

    /// The account behind this session is out of a usage window: say which,
    /// when it comes back, and offer to carry on with the other provider (the
    /// existing handoff). Short of that, the provider's own warning as a line.
    fn render_limit_card(
        &self,
        session: &Session,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let limits = &session.limits;
        let card = || {
            div()
                .debug_selector(|| "limit-card".into())
                .block_mouse_except_scroll()
                .w_full()
                .p(px(if compact { 8. } else { 12. }))
                .rounded(px(p.panel_radius))
                .shadow(chrome::floating_shadow(p))
                .bg(rgb(p.surface))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(scale::META))
        };
        let now = wks_native::conversation::timing::now_ms() / 1000;
        let Some((window, resets_at)) = limits.exhausted(now) else {
            let warning = limits.warning(now)?.to_owned();
            return Some(
                card().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(rgb(p.warning))
                        .child(status_dot(p.warning))
                        .child(warning),
                ),
            );
        };
        if session.working()
            || self.extras.limit_dismissed.as_ref()
                == Some(&(session.id.clone(), window, resets_at))
        {
            return None;
        }
        let provider = session.provider.label().to_owned();
        let when = resets_at
            .map(|at| {
                format!(
                    " · resets in {}",
                    wks_native::usage::accounts::resets_in(at, now)
                )
            })
            .unwrap_or_default();
        let other = match wks_native::launch::handoff::target(session) {
            Ok(other) => format!("Continue with {}", other.label()),
            Err(_) => "Continue with another provider".into(),
        };
        let source = session.clone();
        let can_hand_off = self.view.shell.connected && !self.demo;
        let key = (session.id.clone(), window, resets_at);
        // Only a turn it cut short has something to go on with.
        let cut_short = session
            .last_turn
            .as_ref()
            .is_some_and(|turn| turn.outcome == TurnOutcome::Limit);
        let continues = session.queue.continues_at.is_some();
        let accounts = self.other_accounts(session, now);
        let any_left = accounts.iter().any(|account| !account.spent);
        Some(
            card()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(rgb(p.warning))
                        .child(status_dot(p.warning))
                        .child(format!("{provider}'s {window} usage limit is reached{when}")),
                )
                .child(
                    div()
                        .text_color(rgb(p.muted))
                        .child(if continues {
                            "This session continues when it resets."
                        } else if any_left {
                            "Go on now with another of your Claude accounts, in this same conversation, or hand the work to the other provider."
                        } else if cut_short {
                            "Queued messages are held. A handoff carries this work to the other provider now."
                        } else {
                            "Messages may fail until it resets. A handoff carries this work to the other provider now."
                        }),
                )
                .children(
                    accounts
                        .into_iter()
                        .enumerate()
                        .map(|(ix, account)| self.render_other_account(ix, account, cx)),
                )
                // The agent starts again there, and takes these down with it.
                .children((any_left && session.background_tasks > 0).then(|| {
                    div()
                        .debug_selector(|| "limit-account-ends".into())
                        .text_color(rgb(p.muted))
                        .child("Another account starts the agent again, which ends the commands it still runs in the background.")
                }))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            self.primary_button("limit-handoff", other, can_hand_off)
                                .debug_selector(|| "limit-handoff".into())
                                .when(can_hand_off, |d| {
                                    d.on_click(cx.listener(move |this, _, window, cx| {
                                        this.continue_past_limit(&source, window, cx)
                                    }))
                                }),
                        )
                        .when(cut_short && resets_at.is_some(), |d| {
                            let label = if continues {
                                "Don't continue"
                            } else {
                                "Continue at the reset"
                            };
                            d.child(
                                self.button("limit-continue", label, can_hand_off)
                                    .debug_selector(|| "limit-continue".into())
                                    .when(can_hand_off, |d| {
                                        d.on_click(cx.listener(move |this, _, _, cx| {
                                            this.queue_op(QueueOp::AtReset(!continues), cx)
                                        }))
                                    }),
                            )
                        })
                        .child(
                            self.button("limit-dismiss", "Hide", true)
                                .debug_selector(|| "limit-dismiss".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.extras.limit_dismissed = Some(key.clone());
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// The user's other signed-in Claude accounts `session` could go on with,
    /// as this hub's usage report lists them. None for a linked machine's
    /// session, whose accounts are that machine's.
    fn other_accounts(&self, session: &Session, now: i64) -> Vec<OtherAccount> {
        if session.provider != Provider::Claude
            || self.selected_remote()
            || !self
                .view
                .may_call(wks_native::kernel::methods::SESSIONS_END_AND_RESUME)
        {
            return Vec::new();
        }
        let report = self.view.usage.report();
        report
            .map(|report| report.other_claude_accounts(&session.profile_id, &session.model, now))
            .unwrap_or_default()
    }

    /// One other account: go on with it, and how much it has left.
    fn render_other_account(
        &self,
        ix: usize,
        account: OtherAccount,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let can =
            !account.spent && self.view.shell.connected && !self.view.shell.busy && !self.demo;
        let OtherAccount { profile, left, .. } = account;
        let name = match profile.name.trim() {
            "" => profile.id.clone(),
            name => wks_native::conversation::presentation::head(name, 40),
        };
        let action = Action::ContinueOnAccount {
            profile: profile.id,
            name: name.clone(),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                self.button(
                    SharedString::from(format!("limit-account-{ix}")),
                    format!("Continue on {name}"),
                    can,
                )
                .debug_selector(move || format!("limit-account-{ix}"))
                .when(can, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| this.act(action.clone(), cx)))
                }),
            )
            .child(
                div()
                    .debug_selector(move || format!("limit-account-left-{ix}"))
                    .text_color(rgb(p.muted))
                    .child(left),
            )
    }

    /// The one-line note box under a Deny with note / Keep planning.
    fn render_deny_note(&self, enabled: bool, send: &'static str, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "deny-note".into())
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        let k = &event.keystroke;
                        if k.key == "enter" && !k.modifiers.shift {
                            cx.stop_propagation();
                            this.send_deny_note(window, cx);
                        } else if k.key == "escape" {
                            cx.stop_propagation();
                            this.extras.deny_open = false;
                            cx.notify();
                        }
                    }))
                    .child(Input::new(&self.extras.deny_note)),
            )
            .child(
                self.button("deny-note-send", send, enabled)
                    .debug_selector(|| "deny-note-send".into())
                    .when(enabled, |d| {
                        d.on_click(
                            cx.listener(|this, _, window, cx| this.send_deny_note(window, cx)),
                        )
                    }),
            )
    }

    /// Open the note box on `card`, ready to type in.
    pub(super) fn open_deny_note(
        &mut self,
        card: Option<wks_native::kernel::PendingRequestId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A request without a card id is told by what it asks for.
        let asks = self
            .selected_session()
            .filter(|_| card.is_none())
            .map(|s| &s.approval);
        let subject = format!("{:?}:{asks:?}", decisions::pending_key(&self.view));
        self.tools.deny_card = card;
        self.extras
            .deny_notes
            .bind(&subject, &self.extras.deny_note, window, cx);
        self.extras.deny_open = true;
        self.extras
            .deny_note
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Deny with the typed note; an empty note focuses the box instead.
    pub(super) fn send_deny_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.extras.deny_note.read(cx).value().trim().to_owned();
        if note.is_empty() {
            self.extras
                .deny_note
                .update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        self.extras
            .deny_note
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.extras.deny_open = false;
        self.decide(Action::DenyWithNote(note, self.tools.deny_card.clone()), cx);
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
    }

    fn approval_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.button(id, label, true)
            .on_click(cx.listener(|this, _, _, cx| {
                this.extras.approval_details = !this.extras.approval_details;
                cx.notify();
            }))
    }

    /// The floating composer with its draft attachments, and the activity
    /// and send-hint line under it.
    fn render_composer(
        &mut self,
        layout: ChatLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let ChatLayout {
            narrow,
            compact,
            enabled,
            working,
        } = layout;
        let uploading = self.uploading();
        let can_send = enabled && !uploading;
        // Attachments upload to this machine; a linked machine's session
        // cannot read them.
        let can_attach = enabled && self.can_attach();
        let selected = self.selected_session();
        // The title capsule carries the context gauge; only where it is too
        // narrow does the composer keep its meter.
        let meter = selected
            .filter(|_| !self.title_carries_context())
            .and_then(|s| gauge::context_meter(s, p));
        let draft_files = self.draft_files(cx);
        let draft_refs = self.draft_refs(cx);
        let viewport = self.chat_size(window).height;
        let attachments_share = if unzoom(viewport) < 300. { 0.05 } else { 0.10 };
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        // A round tonal stop holding the familiar filled square.
        let stop = chrome::interactive_control(div().id("stop"), p, enabled)
            .size(px(32.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .bg(rgb(p.selected))
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Interrupt").build(window, cx)
            })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(p.border)))
                    .active(|s| s.bg(rgb(p.border)))
            })
            .child(
                div()
                    .size(px(10.))
                    .rounded(px(radius::MARK))
                    .bg(rgb(if enabled { p.text } else { p.disabled })),
            );
        // Mid-turn the send steers the running turn; Queue holds the draft
        // for the turn's end and Send now has the agent read it at once.
        let steering = self.composer_busy();
        let send_label = if self.composer_held() {
            "Sending…"
        } else {
            "Send message"
        };
        let tip = |text: &'static str| {
            move |window: &mut Window, cx: &mut App| {
                gpui_component::tooltip::Tooltip::new(text).build(window, cx)
            }
        };
        // Mid-turn the round Send gives way to Queue and a filled Send now
        // (icon-only where the window is narrow).
        let queue_button = if narrow {
            self.icon_button(
                "composer-queue",
                "Queue for when this turn ends (Tab)",
                IconName::Inbox,
                can_send,
            )
            .size(px(32.))
            .bg(rgb(p.selected))
        } else {
            self.pill_button("composer-queue", "Queue", IconName::Inbox, can_send, false)
                .tooltip(tip("Hold it until this turn ends (Tab)"))
        }
        .debug_selector(|| "composer-queue".into())
        .when(can_send, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.submit(Submit::Queue, window, cx)))
        });
        // A waiting plan takes the draft as its note: said on the button, so
        // sending never reads as an answer it is not.
        let planning = self.plan_waits();
        let now_button = if planning && narrow {
            self.primary_icon_button(
                "composer-send-now",
                KEEP_PLANNING,
                IconName::ArrowUp,
                can_send && !self.deciding(),
            )
            .size(px(32.))
        } else if planning {
            self.pill_button(
                "composer-send-now",
                KEEP_PLANNING,
                IconName::ArrowUp,
                can_send && !self.deciding(),
                true,
            )
            .tooltip(tip(
                "Sends your words as a note on the plan. The plan is not approved",
            ))
        } else if narrow {
            self.primary_icon_button(
                "composer-send-now",
                "Send now — the agent reads it right away",
                IconName::ArrowUp,
                can_send,
            )
            .size(px(32.))
        } else {
            self.pill_button(
                "composer-send-now",
                "Send now",
                IconName::ArrowUp,
                can_send,
                true,
            )
            .tooltip(tip(
                "The agent sets its current work aside and reads it right away",
            ))
        }
        .debug_selector(move || {
            if planning {
                "composer-keep-planning"
            } else {
                "composer-send-now"
            }
            .into()
        })
        .when(can_send, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.submit(Submit::Now, window, cx)))
        });
        let attach_label = if uploading {
            "Attaching file…"
        } else {
            "Attach files (or drop them here, or paste an image)"
        };
        // Elsewhere Tab moves the focus, so the hint waits for the composer's.
        let suggested = self.offered_suggestion(cx).is_some()
            && self.composer.read(cx).focus_handle(cx).is_focused(window);
        let slash_rows = self.slash_menu(cx);
        // The `/` menu wins; the `#` or `@` menu shows when it is shut.
        let ref_menu = slash_rows.is_empty().then(|| self.ref_menu(cx)).flatten();
        let mentions = (slash_rows.is_empty() && ref_menu.is_none())
            .then(|| self.mention_menu(cx))
            .flatten();
        let ref_open = ref_menu.is_some() || mentions.is_some();
        let slash_menu = if !slash_rows.is_empty() {
            Some(self.render_slash_menu(slash_rows, window, cx))
        } else if let Some(menu) = ref_menu {
            Some(self.render_ref_menu(menu, window, cx))
        } else if let Some(menu) = mentions {
            Some(self.render_mention_menu(menu, window, cx))
        } else {
            self.extras.slash_menu_height = gpui::Pixels::ZERO;
            None
        };
        let edge: gpui::Hsla = if focused {
            rgb(p.accent).into()
        } else {
            gpui::Hsla::from(rgb(p.border)).opacity(0.55)
        };
        let activity = self.composer_activity(layout);
        let notch = activity
            .live
            .then(|| self.render_notch(&activity.label, activity.animate, edge, compact));
        let composer = div()
            .id("floating-composer")
            .debug_selector(|| "chat-composer".into())
            .when(self.in_split(), |d| {
                d.capture_any_mouse_down(
                    cx.listener(|this, _, window, cx| this.composer_clicked(window, cx)),
                )
            })
            .key_context(
                match (self.settings.enter_sends, slash_menu.is_none(), ref_open) {
                    (true, true, _) => "Composer ComposerEnter",
                    (false, true, _) => "Composer",
                    (true, false, true) => "Composer ComposerEnter RefMenu",
                    (false, false, true) => "Composer RefMenu",
                    (true, false, false) => "Composer ComposerEnter SlashMenu",
                    (false, false, false) => "Composer SlashMenu",
                },
            )
            .occlude()
            .relative()
            .bg(rgb(p.surface))
            .border_1()
            .border_color(edge)
            .rounded(px(p.composer_radius))
            .shadow(chrome::floating_shadow(p))
            .px(px(if compact { 10. } else { 14. }))
            .pt(px(if compact { 8. } else { 14. }))
            .pb(px(if compact { 8. } else { 10. }))
            .flex()
            .flex_col()
            .gap_2()
            .children(self.render_lost_folder(cx))
            .children(self.render_draft_comments(cx))
            .when(!self.draft_quotes().is_empty(), |d| {
                d.child(
                    div()
                        .id("composer-quotes-scroll")
                        .debug_selector(|| "composer-quotes-scroll".into())
                        .max_h((viewport * 0.2).min(px(160.)))
                        .overflow_y_scroll()
                        .child(self.render_draft_quotes(cx)),
                )
            })
            .when(!draft_refs.is_empty(), |d| {
                d.child(self.render_draft_refs(draft_refs, cx))
            })
            .children(self.render_draft_attachments(
                draft_files,
                (viewport * attachments_share).min(px(80.)),
                cx,
            ))
            .children(slash_menu)
            .child(
                // Only an action holding the app stops typing. A send still
                // waiting for the hub holds the Send, not the text: what is
                // typed meanwhile lands, and outlives the send's answer.
                Input::new(&self.composer)
                    .appearance(false)
                    .disabled(self.view.shell.busy),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                self.icon_button(
                                    "attach-file",
                                    if self.selected_remote() {
                                        wks_native::topology::federation::REMOTE_ONLY_THERE
                                    } else {
                                        attach_label
                                    },
                                    IconName::Plus,
                                    can_attach,
                                )
                                .debug_selector(|| "attach-file".into())
                                .size(px(32.))
                                .when(can_attach, |d| {
                                    d.on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_attachment(window, cx)
                                    }))
                                }),
                            )
                            .children(meter),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(suggested, |d| {
                                d.child(
                                    div()
                                        .debug_selector(|| "composer-suggestion-hint".into())
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .child(keycap("Tab", p))
                                        .child("to use"),
                                )
                            })
                            .when(working, |d| {
                                d.child(stop.when(enabled, |d| {
                                    d.on_click(
                                        cx.listener(|this, _, _, cx| this.act(Action::Stop, cx)),
                                    )
                                }))
                            })
                            .when(steering, |d| d.child(queue_button).child(now_button))
                            // Queue and Send now replace Send mid-turn; Enter
                            // still steers from the keyboard.
                            .when(!steering, |d| {
                                d.child(
                                    self.primary_icon_button(
                                        "send",
                                        send_label,
                                        IconName::ArrowUp,
                                        can_send,
                                    )
                                    .debug_selector(|| "composer-send".into())
                                    .size(px(32.))
                                    .rounded_full()
                                    .when(can_send, |d| {
                                        d.on_click(cx.listener(|this, _, window, cx| {
                                            this.send(&SendMessage, window, cx)
                                        }))
                                    }),
                                )
                            }),
                    ),
            );
        div()
            .debug_selector(|| "chat-composer-group".into())
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            // Clear of the tab, which would cover the note's buttons.
            .children(
                self.render_cold_note(cx).map(|note| {
                    note.when(notch.is_some(), |d| d.mb(px(notch_height(compact) - 4.)))
                }),
            )
            // The tab paints after the composer: GPUI draws a div's border
            // over its own children, so only a sibling can open it.
            .child(div().relative().child(composer).children(notch))
            .child(self.render_activity_line(layout, steering, activity))
    }

    /// What the session is doing, beside how to send.
    /// What the selected conversation is doing. Live states (connecting,
    /// loading, sending, working, waiting) ride in the composer's notch; the
    /// rest (a finished turn's summary, Ready) stay on the hint line.
    fn composer_activity(&self, layout: ChatLayout) -> ComposerActivity {
        let now = timing::now_ms();
        let clock = self
            .view
            .sessions
            .selected
            .as_ref()
            .and_then(|id| self.turn_clocks.get(id.as_str()));
        // A launch shown ahead of its receipt, or a session not yet at its
        // first turn: neither can take a message yet, and neither is
        // unavailable.
        let starting = self.view.launching_selected()
            || self.selected_session().is_some_and(Session::starting);
        let animate = (!self.view.shell.connected && self.connection_copy().animated)
            || starting
            || self.view.conversation.loading
            || self.composer_held()
            || (layout.working && self.quiet_label(now).is_none());
        let live = if !self.view.shell.connected {
            Some(self.connection_copy().label.to_owned())
        } else if let Some(away) = self.away_notice() {
            return ComposerActivity {
                label: away,
                live: true,
                animate: false,
            };
        } else if self.view.conversation.loading {
            Some("Loading conversation…".to_owned())
        } else if self.composer_held() {
            Some("Sending…".to_owned())
        } else if starting {
            let step = self.view.setup_step();
            Some(step.map_or_else(|| "Starting…".to_owned(), |step| step.label()))
        } else if let Some(resting) = layout
            .working
            .then(|| self.selected_session().and_then(|s| s.resting_label(now)))
            .flatten()
        {
            Some(resting)
        } else if let Some(retry) = layout
            .working
            .then(|| self.selected_session()?.status.api_retry.as_ref())
            .flatten()
        {
            Some(retry.label())
        } else if let Some(quiet) = layout.working.then(|| self.quiet_label(now)).flatten() {
            Some(quiet)
        } else if layout.working {
            Some(
                clock
                    .and_then(|clock| clock.elapsed_label(now))
                    .map(|elapsed| format!("Working · {elapsed}"))
                    .unwrap_or_else(|| "Working…".into()),
            )
        } else if clock.and_then(|clock| clock.elapsed_label(now)).is_some() {
            Some("Waiting…".to_owned())
        } else {
            None
        };
        if let Some(label) = live {
            return ComposerActivity {
                label,
                live: true,
                animate,
            };
        }
        let label = self.composer_idle_label(
            clock.and_then(|clock| clock.latest_completion_for(&self.view.conversation.transcript)),
            layout.enabled,
        );
        ComposerActivity {
            label,
            live: false,
            animate: false,
        }
    }

    /// "No activity for 6 min", when the open session works in silence.
    pub(in crate::ui) fn quiet_label(&self, now: i64) -> Option<String> {
        let since = self.selected_session()?.quiet_since?;
        Some(wks_native::kernel::sidebar::status::quiet(since, now))
    }

    /// The hint line of a composer with nothing live to show: the last
    /// turn's summary (`completion`), Ready, or why it takes nothing. A
    /// stopped session's says what a message does, ahead of that summary:
    /// the turn is over, and the next message is what the user decides.
    pub(in crate::ui) fn composer_idle_label(
        &self,
        completion: Option<String>,
        enabled: bool,
    ) -> String {
        if let Some(s) = self.selected_session().filter(|s| s.stopped()) {
            return self.stopped_hint(s);
        }
        completion.unwrap_or_else(|| {
            if enabled {
                "Ready"
            } else {
                "Session unavailable"
            }
            .into()
        })
    }

    /// The live status on a tab joined to the composer's top edge: sloped
    /// sides with flared feet, its base covering the composer's border so
    /// the two read as one surface.
    fn render_notch(&self, label: &str, animate: bool, edge: gpui::Hsla, compact: bool) -> Div {
        let p = self.palette();
        let height = notch_height(compact);
        let fill = gpui::Hsla::from(rgb(p.surface));
        div()
            .absolute()
            // The tab's base covers the composer's 1px top border.
            .top(px(-height))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "composer-notch".into())
                    .relative()
                    // Sized by its content: the label never spills past the
                    // sloped sides.
                    .flex_shrink_0()
                    // The extra (unzoomed) pixel covers the composer's border.
                    .h(px(height) + gpui::px(1.))
                    .max_w(px(320.))
                    .px(px(NOTCH_SLANT + 10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.text))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let (fill_path, stroke_path) = notch_paths(bounds, height);
                                if let Ok(path) = fill_path {
                                    window.paint_path(path, fill);
                                }
                                if let Ok(path) = stroke_path {
                                    window.paint_path(path, edge);
                                }
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(if animate {
                        brand_spinner(11., p)
                    } else {
                        status_dot(p.warning)
                    })
                    .child(
                        div()
                            .debug_selector(|| "composer-notch-label".into())
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .child({
                                // What it says, for tests to read.
                                let says = format!("composer-notch-says-{label}");
                                div().debug_selector(move || says).child(label.to_owned())
                            }),
                    ),
            )
    }

    fn render_activity_line(
        &self,
        layout: ChatLayout,
        steering: bool,
        activity: ComposerActivity,
    ) -> Div {
        let p = self.palette();
        let enter_sends = self.settings.enter_sends;
        let send_key = if enter_sends {
            "Enter"
        } else if cfg!(target_os = "macos") {
            "⌘ Enter"
        } else {
            "Ctrl Enter"
        };
        let now_key = match (enter_sends, cfg!(target_os = "macos")) {
            (true, true) => "⌘ Enter",
            (true, false) => "Ctrl Enter",
            (false, true) => "⌘ ⇧ Enter",
            (false, false) => "Ctrl Shift Enter",
        };
        div()
            .when(layout.compact, |d| d.hidden())
            .occlude()
            .bg(rgb(p.chat))
            .rounded_md()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .text_size(px(scale::OVERLINE))
            .text_color(rgb(p.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    // Live states show in the notch instead.
                    .when(!activity.live, |d| {
                        d.child(div().truncate().child(activity.label))
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "composer-send-hint".into())
                    .flex()
                    .gap_1()
                    .items_center()
                    .flex_shrink_0()
                    .child(keycap(send_key, p))
                    .map(|d| {
                        if !steering {
                            return d.child("to send");
                        }
                        let planning = self.plan_waits();
                        // Mid-turn: how each key delivers the draft.
                        d.child(if planning { "keep planning" } else { "steer" })
                            .child(keycap("Tab", p))
                            .child("queue")
                            .when(!layout.narrow && !planning, |d| {
                                d.child(keycap(now_key, p)).child("send now")
                            })
                    }),
            )
            .when(!layout.narrow && !steering, |d| {
                d.child(if enter_sends {
                    "Shift Enter for a new line"
                } else {
                    "Enter for a new line"
                })
            })
    }
}

#[cfg(test)]
mod notch_tests {
    use super::*;

    /// At any interface zoom the outline spans the tab's laid-out bounds
    /// exactly, so the label laid out inside them stays inside the shape.
    #[test]
    fn the_outline_spans_its_bounds_at_every_zoom() {
        for z in [0.9, 1., 1.25] {
            let bounds = gpui::Bounds::new(
                gpui::point(gpui::px(300.), gpui::px(40.)),
                gpui::size(gpui::px(170. * z), gpui::px((22. + 1.) * z)),
            );
            let outline = notch_outline(bounds, 22., z);
            let xs = outline.iter().map(|(p, _)| f32::from(p.x));
            let (min, max) = xs.fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(x), b.max(x)));
            assert_eq!((min, max), (300., 300. + 170. * z), "zoom {z}");
            // The flat top covers all but the two slopes.
            let top = &outline[3..5];
            assert!(
                f32::from(top[1].0.x - top[0].0.x) >= 170. * z - 2. * (NOTCH_SLANT + 3.) * z - 0.01
            );
        }
    }
}
