//! The turn rail: a mark at the chat's left edge for every message you sent,
//! so a long conversation can be read at a glance and jumped through. The
//! turns in view are brighter; pointing at a mark shows what was asked and
//! how it was answered, a click goes there and a drag scrubs.
//!
//! It is one canvas painted after the list, from the layout the list just
//! made: no element per turn, nothing measured, and no extra frame when the
//! chat scrolls. Which rows are marked is worked out again only when the rows
//! change, and only the pointer reaching another mark redraws it.
use super::*;
use gpui::{Bounds, MouseButton, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, fill};
use std::{ops::Range, rc::Rc, time::Duration};
use wks_native::conversation::{
    agent_message, link_updates, presentation as content, transcript::Row,
};

/// The rail's width: the narrowest the chat's gutter gets, and what it takes
/// when the centred column leaves more.
const WIDTH: std::ops::RangeInclusive<f32> = 20.0..=32.0;
/// Room for each turn, and the least a mark takes. A conversation with more
/// turns than fit at the least shares marks; the pointer still finds each.
const PITCH: f32 = 10.;
const MIN_PITCH: f32 = 7.;
/// A rail shorter than this says nothing.
const MIN_ROOM: f32 = 60.;
/// Mark lengths: out of view, in view, and by distance from the pointer.
const REST: f32 = 6.;
const IN_VIEW: f32 = 12.;
const NEAR: [f32; 3] = [16., 12., 9.];
/// How long the pointer rests before the card shows, so crossing the rail on
/// the way from the sidebar flashes nothing.
const CARD_DELAY: Duration = Duration::from_millis(120);
const CARD_WIDTH: f32 = 320.;
/// What the card says of a message and of its answer: three lines and two.
/// Cut here because a clamped text loses its ellipsis to word wrap.
const ASK_CHARS: usize = 120;
const ANSWER_CHARS: usize = 85;

/// What the marked rows were worked out from: the transcript, and whether it
/// continues another session (whose takeover message is not marked).
type TurnsKey = (RowsSignature, bool);

#[derive(Default)]
pub(in crate::ui) struct TurnRail {
    /// The rows the marks stand for.
    turns: Option<(TurnsKey, Rc<[usize]>)>,
    hover: Option<Hover>,
    /// The card is up for whatever is hovered.
    card: bool,
    /// The button went down on the rail and is still held.
    scrubbing: bool,
    card_delay: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Hover {
    turn: usize,
    /// Beside its mark, for the card.
    at: Point,
}

/// Where the marks sit: `marks` of them down `height` from `top`, standing
/// for `turns`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Track {
    top: f32,
    height: f32,
    marks: usize,
    turns: usize,
}

impl Track {
    /// Centred in `room` pixels from `top`; `zoom` scales the pitches.
    fn new(top: f32, room: f32, turns: usize, zoom: f32) -> Option<Self> {
        if turns < 2 || room < MIN_ROOM * zoom {
            return None;
        }
        let height = (turns as f32 * PITCH * zoom).min(room);
        Some(Self {
            top: top + (room - height) / 2.,
            height,
            marks: turns.min((height / (MIN_PITCH * zoom)) as usize),
            turns,
        })
    }
    /// The turn at `y`, clamped to the first and last.
    fn turn_at(&self, y: f32) -> usize {
        let part = ((y - self.top) / self.height).clamp(0., 1.);
        ((part * self.turns as f32) as usize).min(self.turns - 1)
    }
    fn mark_of(&self, turn: usize) -> usize {
        turn * self.marks / self.turns
    }
    /// The middle of a mark.
    fn y(&self, mark: usize) -> f32 {
        self.top + (mark as f32 + 0.5) * self.height / self.marks as f32
    }
}

/// The turns that show rows `first..=last`; none when only what came before
/// the first message does.
fn turns_showing(turns: &[usize], first: usize, last: usize) -> Range<usize> {
    let from = turns.partition_point(|row| *row <= first).saturating_sub(1);
    from..turns.partition_point(|row| *row <= last)
}

/// Whether the row is something the user said, rather than a wake, an update
/// or another agent's message the hub delivered as their turn.
fn asked(row: &Row) -> bool {
    match row.role.as_str() {
        "You" => {
            !content::is_fleet(&row.text)
                && !link_updates::is_link_update(&row.text)
                && agent_message(&row.text).is_none()
        }
        "Command" => true,
        _ => false,
    }
}

/// The start of a message as one run of words, without its Markdown marks
/// and code blocks: whole words up to `limit` characters, then an ellipsis.
fn gist(text: &str, limit: usize) -> String {
    let mut code = false;
    let words = text
        .lines()
        .filter(|line| {
            let fence = line.trim_start().starts_with("```");
            code ^= fence;
            !fence && !code
        })
        .flat_map(str::split_whitespace)
        .map(|word| word.replace("**", ""))
        .map(|word| word.trim_matches(['*', '`']).to_owned())
        .filter(|word| !word.is_empty() && !word.chars().all(|c| matches!(c, '#' | '>' | '-')));
    let (mut gist, mut length) = (String::new(), 0);
    for word in words {
        let left = limit.saturating_sub(length);
        let size = word.chars().count() + 1;
        if size > left {
            // A path or a link longer than the card is cut inside it.
            if gist.is_empty() {
                gist.extend(word.chars().take(left));
            }
            gist.push('…');
            break;
        }
        if !gist.is_empty() {
            gist.push(' ');
        }
        gist.push_str(&word);
        length += size;
    }
    gist
}

/// What a sent message says, in the card.
fn ask_gist(text: &str) -> String {
    if wks_native::sessions::questions::parse_reply(text).is_some() {
        return "Answered the agent’s questions".into();
    }
    let (text, _) = wks_native::workspace::session_mentions::split_notes(text);
    let (comments, text) = wks_native::workspace::line_comments::message::split(text);
    if !comments.is_empty() && text.trim().is_empty() {
        return crate::ui::workspace::review::counted(comments.len());
    }
    let (_, own) = wks_native::conversation::quotes::split(text);
    gist(if own.trim().is_empty() { text } else { own }, ASK_CHARS)
}

impl Workspace {
    fn rail_turns(&mut self) -> Rc<[usize]> {
        let switched = self
            .selected_session()
            .is_some_and(|s| !s.continues_from.is_empty());
        let key = (rows_signature(&self.view), switched);
        if let Some((held, turns)) = &self.turn_rail.turns
            && *held == key
        {
            return turns.clone();
        }
        let rows = &self.view.conversation.transcript.rows;
        let turns: Rc<[usize]> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| asked(row) && !self.is_takeover(row))
            .map(|(ix, _)| ix)
            .collect();
        self.turn_rail.turns = Some((key, turns.clone()));
        turns
    }

    /// The rail, and the card of the mark under the pointer. Nothing until
    /// there are two messages to move between.
    pub(in crate::ui) fn render_turn_rail(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let turns = self.rail_turns();
        if turns.len() < 2 {
            self.turn_rail.hover = None;
            return None;
        }
        let p = self.palette();
        let gutter = (unzoom(self.chat_width) - CHAT_WIDTH) / 2.;
        let width = px(gutter.clamp(*WIDTH.start(), *WIDTH.end()));
        let hover = self.turn_rail.hover.filter(|h| h.turn < turns.len());
        let card = hover
            .filter(|_| self.turn_rail.card)
            .map(|hover| self.render_turn_card(hover, &turns));
        let (list, entity) = (self.list.clone(), cx.entity().downgrade());
        let marks = canvas(
            {
                let turns = turns.clone();
                move |bounds: Bounds<Pixels>, window, _| {
                    if list.shows_everything() {
                        return None;
                    }
                    let track = Track::new(
                        bounds.top().into(),
                        bounds.size.height.into(),
                        turns.len(),
                        f32::from(px(1.)),
                    )?;
                    let shown = turns_showing(
                        &turns,
                        list.item_at(bounds.top())?,
                        list.item_at(bounds.bottom())?,
                    );
                    let reach = Bounds::new(
                        gpui::point(bounds.left(), gpui::px(track.top)),
                        gpui::size(bounds.size.width, gpui::px(track.height)),
                    );
                    // The wheel still scrolls the chat under it.
                    let hitbox =
                        window.insert_hitbox(reach, gpui::HitboxBehavior::BlockMouseExceptScroll);
                    Some((track, shown, hitbox))
                }
            },
            move |bounds, laid, window, _| {
                let Some((track, shown, hitbox)) = laid else {
                    return;
                };
                window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
                let pointed = hover.map(|h| track.mark_of(h.turn));
                let lit = (!shown.is_empty())
                    .then(|| track.mark_of(shown.start)..=track.mark_of(shown.end - 1));
                let (thick, inset) = (px(2.), px(if gutter > *WIDTH.end() { 8. } else { 2. }));
                for mark in 0..track.marks {
                    let in_view = lit.as_ref().is_some_and(|lit| lit.contains(&mark));
                    let near = pointed
                        .and_then(|at| NEAR.get(at.abs_diff(mark)))
                        .copied()
                        .unwrap_or(REST);
                    let length = near.max(if in_view { IN_VIEW } else { REST });
                    let color = if pointed == Some(mark) {
                        rgb(p.accent).into()
                    } else if in_view {
                        rgb(p.text).into()
                    } else {
                        gpui::Hsla::from(rgb(p.disabled)).opacity(0.7)
                    };
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                gpui::point(
                                    bounds.left() + inset,
                                    gpui::px(track.y(mark)) - thick / 2.,
                                ),
                                gpui::size(px(length), thick),
                            ),
                            color,
                        )
                        .corner_radii(px(radius::HAIRLINE)),
                    );
                }
                let edge = bounds.right();
                let hover_at = move |y: Pixels| {
                    let turn = track.turn_at(y.into());
                    let y = gpui::px(track.y(track.mark_of(turn)));
                    Hover {
                        turn,
                        at: gpui::point(edge, y),
                    }
                };
                window.on_mouse_event({
                    let (entity, turns, hitbox) = (entity.clone(), turns.clone(), hitbox.clone());
                    move |event: &gpui::MouseDownEvent, phase, window, cx| {
                        if !phase.bubble()
                            || event.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        // Not a press on the text beneath, nor one that takes
                        // the caret out of the composer.
                        cx.stop_propagation();
                        window.prevent_default();
                        let _ = entity.update(cx, |this, cx| {
                            let hover = hover_at(event.position.y);
                            this.turn_rail.scrubbing = true;
                            this.turn_rail.hover = Some(hover);
                            // What it told of is on screen now.
                            this.turn_rail.card = false;
                            this.turn_rail.card_delay = None;
                            this.jump_to_row(turns[hover.turn], cx);
                        });
                    }
                });
                window.on_mouse_event({
                    let entity = entity.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let over = hitbox.is_hovered(window);
                        let _ = entity.update(cx, |this, cx| {
                            // Released where no release was delivered.
                            if event.pressed_button != Some(MouseButton::Left) {
                                this.turn_rail.scrubbing = false;
                            }
                            if this.turn_rail.scrubbing {
                                cx.stop_propagation();
                                let hover = hover_at(event.position.y);
                                if this.turn_rail.hover.map(|h| h.turn) != Some(hover.turn) {
                                    this.turn_rail.hover = Some(hover);
                                    this.turn_rail.card = true;
                                    this.jump_to_row(turns[hover.turn], cx);
                                }
                            } else {
                                // A drag passing over is selecting text.
                                let over = over && event.pressed_button.is_none();
                                let hover = over.then(|| hover_at(event.position.y));
                                this.hover_turn(hover, cx);
                            }
                        });
                    }
                });
                window.on_mouse_event({
                    let entity = entity.clone();
                    move |_: &MouseUpEvent, phase, _, cx| {
                        if phase.capture() {
                            let _ = entity.update(cx, |this, _| this.turn_rail.scrubbing = false);
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = entity.update(cx, |this, cx| {
                            if !this.turn_rail.scrubbing {
                                this.hover_turn(None, cx);
                            }
                        });
                    }
                });
            },
        );
        Some(
            div()
                .debug_selector(|| "turn-rail".into())
                .absolute()
                .left_0()
                .top(self.header_bounds.size.height)
                .bottom(self.dock_height())
                .w(width)
                .child(marks.size_full())
                .children(card),
        )
    }

    fn hover_turn(&mut self, hover: Option<Hover>, cx: &mut Context<Self>) {
        let rail = &mut self.turn_rail;
        if rail.hover == hover {
            return;
        }
        rail.hover = hover;
        if hover.is_none() {
            rail.card = false;
            rail.card_delay = None;
        } else if !rail.card && rail.card_delay.is_none() {
            rail.card_delay = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CARD_DELAY).await;
                let _ = this.update(cx, |this, cx| {
                    this.turn_rail.card_delay = None;
                    this.turn_rail.card = this.turn_rail.hover.is_some();
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Put a row's top under the title and read on from there.
    pub(super) fn jump_to_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.smooth_scroll.stop();
        self.pause_follow();
        self.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// What was asked, when, and how the turn was answered.
    fn render_turn_card(&self, hover: Hover, turns: &[usize]) -> gpui::AnyElement {
        let p = self.palette();
        let transcript = &self.view.conversation.transcript;
        let rows = &transcript.rows;
        let start = turns[hover.turn].min(rows.len().saturating_sub(1));
        let end = turns
            .get(hover.turn + 1)
            .map_or(rows.len(), |next| (*next).min(rows.len()));
        let ask = &rows[start];
        let answer = rows
            .range(start..end)
            .rev()
            .find(|row| row.role == "Assistant")
            .map(|row| gist(&row.text, ANSWER_CHARS))
            .filter(|text| !text.is_empty());
        let when = ask
            .timestamp_ms
            .or_else(|| ask.timestamp.as_deref().and_then(timing::parse_timestamp))
            .map(|at| {
                timing::timestamp_label(Some(at), timing::now_ms(), self.settings.twelve_hour_clock)
            });
        // Numbers would shift as earlier messages load.
        let place =
            (!transcript.has_older).then(|| format!("{} of {}", hover.turn + 1, turns.len()));
        let low = hover.at.y > self.list.viewport_bounds().center().y;
        let card = div()
            .debug_selector(|| "turn-card".into())
            .w(px(CARD_WIDTH))
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .when(when.is_some() || place.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(place.unwrap_or_default())
                        .children(when),
                )
            })
            .child(
                div()
                    .line_clamp(3)
                    .text_size(px(scale::BODY))
                    .text_color(rgb(p.text))
                    .child(ask_gist(&ask.text)),
            )
            .children(answer.map(|answer| {
                div()
                    .line_clamp(2)
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(answer)
            }));
        // Level with its mark, opening toward the middle of the chat.
        let (corner, lift) = if low {
            (gpui::Corner::BottomLeft, px(16.))
        } else {
            (gpui::Corner::TopLeft, -px(16.))
        };
        gpui::deferred(
            gpui::anchored()
                .anchor(corner)
                .position(gpui::point(hover.at.x + px(4.), hover.at.y + lift))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_turn_has_its_own_mark_while_they_fit() {
        let track = Track::new(100., 500., 20, 1.).unwrap();
        assert_eq!((track.marks, track.height, track.top), (20, 200., 250.));
        for turn in 0..20 {
            assert_eq!(track.mark_of(turn), turn);
            assert_eq!(track.turn_at(track.y(turn)), turn);
        }
        assert_eq!(track.turn_at(0.), 0, "above it is the first");
        assert_eq!(track.turn_at(900.), 19, "below it is the last");
    }

    #[test]
    fn more_turns_than_marks_share_them_and_stay_reachable() {
        let track = Track::new(0., 500., 300, 1.).unwrap();
        assert_eq!((track.marks, track.height), (71, 500.));
        assert_eq!((track.mark_of(0), track.mark_of(299)), (0, 70));
        let reached: std::collections::BTreeSet<_> =
            (0..500).map(|y| track.turn_at(y as f32 + 0.5)).collect();
        assert_eq!(reached.len(), 300);
    }

    #[test]
    fn no_rail_without_turns_to_move_between_or_room() {
        assert_eq!(Track::new(0., 500., 1, 1.), None);
        assert_eq!(Track::new(0., 40., 20, 1.), None);
    }

    #[test]
    fn turns_showing_covers_the_one_being_read() {
        let turns = [2, 6, 9];
        assert_eq!(turns_showing(&turns, 0, 1), 0..0, "before any message");
        assert_eq!(turns_showing(&turns, 0, 3), 0..1);
        assert_eq!(turns_showing(&turns, 4, 5), 0..1, "inside a long reply");
        assert_eq!(turns_showing(&turns, 5, 9), 0..3);
        assert_eq!(turns_showing(&turns, 12, 20), 2..3);
    }

    #[test]
    fn wakes_and_updates_are_not_messages_you_sent() {
        let row = |role: &str, text: &str| Row {
            role: role.into(),
            text: text.into(),
            ..Default::default()
        };
        assert!(asked(&row("You", "Fix the build")));
        assert!(asked(&row("Command", "/review")));
        assert!(!asked(&row("Assistant", "Done")));
        assert!(!asked(&row("You", "[fleet] Worker finished:\n- A — done")));
        assert!(!asked(&row(
            "You",
            "[fleet] session:j (Juno) says:\nRun it again"
        )));
        assert!(!asked(&row(
            "You",
            "[ticket] Updates on PROJ-7 Login (1 new):"
        )));
    }

    #[test]
    fn a_gist_reads_as_plain_words() {
        assert_eq!(
            gist("## Done\n\n- **Fixed** `main`\n", 50),
            "Done Fixed main"
        );
        assert_eq!(
            gist("Run\n```sh\nmake\n```\nthen wait", 50),
            "Run then wait"
        );
        assert_eq!(
            gist("Added under **Changed**: a list", 50),
            "Added under Changed: a list"
        );
        assert_eq!(gist("one two three", 9), "one two…");
        assert_eq!(gist(&"x".repeat(50), 5), "xxxxx…");
        assert_eq!(ask_gist("> quoted\n\nDo this instead"), "Do this instead");
    }
}
