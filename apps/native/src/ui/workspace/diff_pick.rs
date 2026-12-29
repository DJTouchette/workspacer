//! Picking lines in a diff: click one, or drag (or Shift+click) for a range
//! inside its hunk. The lines can go to the session's composer as a quote
//! headed by their place (`src/lib.rs:41-44`), to the clipboard, or open in
//! the editor. The same in Changes and on a turn's card in the chat. Lines of
//! an uncommitted diff can be staged, unstaged or discarded too
//! (`review/stage_lines.rs`).
//!
//! A pick holds the parsed diff it was made on and counts only while that
//! very diff is shown, so a reload never moves it onto other lines.
//!
//! Where lines take comments, a drag begun on the gutter's **+** picks the
//! lines of one, on one side of the diff; letting go opens its editor
//! (`review/comments.rs`).
use super::*;
use crate::ui::workspace::review;
use gpui::{AnyElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, WeakEntity};
use gpui_component::{Icon, IconName};
use std::ops::RangeInclusive;
use wks_native::conversation::{diff, quotes};
use wks_native::workspace::line_comments::{Side, View as MadeOn, lines};

/// The diff on screen, for its rows to pick from.
#[derive(Clone)]
pub(in crate::ui) struct DiffSource {
    pub diff: Arc<diff::Diff>,
    /// The file, where the diff's own headers are not to be asked.
    pub path: Option<String>,
    /// The file as it is on disk, to open it.
    pub open: Option<String>,
    /// What a comment on its lines is made on, where they take comments.
    pub comments: Option<MadeOn>,
}

impl DiffSource {
    /// The file that row `ix` is a line of.
    pub fn path_at(&self, ix: usize) -> Option<String> {
        match &self.path {
            Some(path) => Some(path.clone()),
            None => diff::path_at(&self.diff.rows, ix),
        }
    }
}

pub(in crate::ui) struct DiffPick {
    from: DiffSource,
    screen: Screen,
    /// The session open then: whose composer a quote goes to.
    owner: Option<wks_native::kernel::SessionId>,
    /// The rows first pressed and last reached.
    anchor: usize,
    head: usize,
    dragging: bool,
    /// The lines are for a comment, which stays on this side.
    comment: Option<Side>,
    /// Where the pointer let go, while the actions are beside it.
    at: Option<Point<Pixels>>,
}

impl DiffPick {
    fn rows(&self) -> RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }

    /// Reach for row `ix`, as far as the hunk goes.
    fn reach(&mut self, ix: usize) {
        let rows = &self.from.diff.rows;
        if let Some(side) = self.comment {
            self.head = lines::reach(rows, self.anchor, ix, side);
        } else if let Some(hunk) = diff::hunk_around(rows, self.anchor) {
            self.head = ix.clamp(hunk.start, hunk.end - 1);
        }
    }

    fn lines(&self) -> Option<diff::Picked> {
        let rows = &self.from.diff.rows;
        let path = self.from.path_at(self.anchor)?;
        diff::pick(rows, self.rows(), &path)
    }
}

/// `row`, line `ix` of `from`, ready to be picked; `picked`: it is.
pub(in crate::ui) fn pickable(
    row: Stateful<Div>,
    from: &DiffSource,
    ix: usize,
    picked: bool,
    workspace: &WeakEntity<Workspace>,
    p: Palette,
) -> Stateful<Div> {
    // Rows of nothing: a file's heading, a hunk's, a note.
    if diff::hunk_around(&from.diff.rows, ix).is_none() {
        return row;
    }
    let (pressed, moved, released) = (workspace.clone(), workspace.clone(), workspace.clone());
    let from = from.clone();
    let over = from.diff.clone();
    row.debug_selector(move || format!("diff-line-{ix}"))
        .cursor_text()
        .when(picked, |d| {
            d.bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.32))
        })
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
            let _ = pressed.update(cx, |this, cx| {
                this.press_diff_line(&from, ix, event.modifiers.shift, cx)
            });
        })
        .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let _ = moved.update(cx, |this, cx| {
                let pick = this.extras.diff_pick.as_mut();
                if let Some(pick) =
                    pick.filter(|pick| pick.dragging && Arc::ptr_eq(&pick.from.diff, &over))
                {
                    let was = pick.head;
                    pick.reach(ix);
                    if pick.head != was {
                        cx.notify();
                    }
                }
            });
        })
        .on_mouse_up(MouseButton::Left, move |event, window, cx| {
            let _ = released.update(cx, |this, cx| {
                this.release_diff_line(event.position, window, cx)
            });
        })
}

impl Workspace {
    fn press_diff_line(
        &mut self,
        from: &DiffSource,
        ix: usize,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        let owner = self.view.sessions.selected.clone();
        self.review.comments.look_away();
        match &mut self.extras.diff_pick {
            Some(pick) if extend && Arc::ptr_eq(&pick.from.diff, &from.diff) => {
                pick.reach(ix);
                pick.dragging = true;
                pick.at = None;
            }
            pick => {
                *pick = Some(DiffPick {
                    from: from.clone(),
                    screen: self.screen,
                    owner,
                    anchor: ix,
                    head: ix,
                    dragging: true,
                    comment: None,
                    at: None,
                })
            }
        }
        cx.notify();
    }

    /// The gutter's **+** on line `ix`: pick the lines of a comment, from
    /// `anchor` on when a range is being extended.
    pub(in crate::ui) fn press_comment_line(
        &mut self,
        from: &DiffSource,
        ix: usize,
        anchor: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let anchor = anchor.unwrap_or(ix);
        let Some(side) = from.diff.rows.get(anchor).and_then(lines::side_of) else {
            return;
        };
        let mut pick = DiffPick {
            from: from.clone(),
            screen: self.screen,
            owner: self.view.sessions.selected.clone(),
            anchor,
            head: anchor,
            dragging: true,
            comment: Some(side),
            at: None,
        };
        pick.reach(ix);
        self.extras.diff_pick = Some(pick);
        cx.notify();
    }

    /// The row lines were first picked at in `diff`: where Shift extends from.
    pub(in crate::ui) fn picked_from(&self, diff: &Arc<diff::Diff>) -> Option<usize> {
        let pick = self.extras.diff_pick.as_ref()?;
        Arc::ptr_eq(&pick.from.diff, diff).then_some(pick.anchor)
    }

    fn release_diff_line(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pick) = self.extras.diff_pick.as_mut().filter(|pick| pick.dragging) else {
            return;
        };
        pick.dragging = false;
        pick.at = Some(at);
        if pick.comment.is_some() {
            self.comment_on_pick(at, window, cx);
        }
        cx.notify();
    }

    /// Write a comment on the picked lines.
    fn comment_on_pick(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pick) = self.extras.diff_pick.take() else {
            return;
        };
        let rows = pick.rows();
        let side = pick
            .comment
            .or_else(|| lines::side_of_all(pick.from.diff.rows.get(rows.clone())?));
        if let Some(side) = side {
            self.write_comment(&pick.from, pick.anchor, rows, side, at, window, cx);
        }
    }

    /// The rows picked in `diff`, if any are.
    pub(in crate::ui) fn picked_rows(
        &self,
        diff: &Arc<diff::Diff>,
    ) -> Option<RangeInclusive<usize>> {
        let pick = self.extras.diff_pick.as_ref()?;
        (pick.comment.is_none() && Arc::ptr_eq(&pick.from.diff, diff)).then(|| pick.rows())
    }

    /// The rows being picked for a comment, and the side it is on.
    pub(in crate::ui) fn picked_for_comment(
        &self,
        diff: &Arc<diff::Diff>,
    ) -> Option<(RangeInclusive<usize>, Side)> {
        let pick = self.extras.diff_pick.as_ref()?;
        let side = pick.comment?;
        Arc::ptr_eq(&pick.from.diff, diff).then(|| (pick.rows(), side))
    }

    /// The pick, when what it was made on is still on screen.
    fn diff_pick(&self) -> Option<&DiffPick> {
        self.extras.diff_pick.as_ref().filter(|pick| {
            pick.screen == self.screen
                && !self.new_session
                && pick.owner == self.view.sessions.selected
                && (self.review_shows(&pick.from.diff)
                    || self.turn_diff_shows(&pick.from.diff)
                    || self.pr_diff_shows(&pick.from.diff))
        })
    }

    /// Whether the open session has a composer for a quote to land in. The
    /// Pull requests page is about no session.
    pub(in crate::ui) fn takes_quotes(&self) -> bool {
        self.screen != Screen::PullRequests
            && self.view.sessions.child.is_none()
            && self
                .selected_session()
                .is_some_and(|session| !self.nothing_to_resume(session))
    }

    /// Put the picked lines above the session's draft, and show its chat.
    fn quote_diff_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quote = self
            .diff_pick()
            .filter(|_| self.takes_quotes())
            .and_then(DiffPick::lines)
            .and_then(|lines| quotes::clean(&format!("{}\n{}", lines.place, lines.text)));
        let (Some(quote), Some(id)) = (quote, self.view.sessions.selected.clone()) else {
            return;
        };
        self.extras.diff_pick = None;
        self.hold_quote(id.as_str(), quote, cx);
        if self.screen != Screen::Conversation {
            self.show_screen(Screen::Conversation, window, cx);
        }
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The picked lines' actions, floating where the pointer let go.
    pub(in crate::ui) fn render_diff_pick(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pick = self.diff_pick()?;
        let workspace = cx.entity().downgrade();
        if pick.dragging {
            // The button may come up outside the diff.
            let watch = canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, window, cx| {
                        if phase.capture() {
                            let _ = workspace.update(cx, |this, cx| {
                                this.release_diff_line(event.position, window, cx)
                            });
                        }
                    });
                },
            )
            .absolute()
            .size(px(0.));
            return Some(watch.into_any_element());
        }
        let at = pick.at?;
        let lines = pick.lines()?;
        let p = self.palette();
        let copy = lines.text.clone();
        let open = pick.from.open.clone().zip(lines.line);
        let changes = self.line_buttons(&pick.from.diff, pick.rows(), cx);
        let bar = div()
            .id("diff-pick")
            .debug_selector(|| "diff-pick".into())
            .occlude()
            .p_1()
            .flex()
            .items_center()
            .gap_1()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .when(pick.from.comments.is_some(), |d| {
                d.child(
                    self.quiet_button(
                        "diff-pick-comment",
                        "Comment",
                        Icon::empty().path(review::COMMENT_ICON),
                        true,
                    )
                    .debug_selector(|| "diff-pick-comment".into())
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.comment_on_pick(at, window, cx)
                        }),
                    ),
                )
            })
            .when(self.takes_quotes(), |d| {
                d.child(
                    self.quiet_button(
                        "diff-pick-quote",
                        "Quote in message",
                        Icon::empty().path(crate::ui::conversation::quotes::QUOTE_ICON),
                        true,
                    )
                    .debug_selector(|| "diff-pick-quote".into())
                    .on_click(cx.listener(|this, _, window, cx| this.quote_diff_lines(window, cx))),
                )
            })
            .child(
                self.quiet_button("diff-pick-copy", "Copy", IconName::Copy, true)
                    .debug_selector(|| "diff-pick-copy".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                        this.extras.diff_pick = None;
                        cx.notify();
                    })),
            )
            .when_some(open, |d, (path, line)| {
                d.child(
                    self.quiet_button("diff-pick-open", "Open in editor", IconName::File, true)
                        .debug_selector(|| "diff-pick-open".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.extras.diff_pick = None;
                            this.review_open_file(&path, Some(line), cx);
                            cx.notify();
                        })),
                )
            })
            .children(changes)
            // A press elsewhere lets the lines go; Shift+click extends them.
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if !event.modifiers.shift {
                    this.extras.diff_pick = None;
                    cx.notify();
                }
            }));
        let layer = div()
            .child(
                gpui::anchored()
                    .anchor(gpui::Corner::TopLeft)
                    .position(gpui::point(at.x + px(8.), at.y + px(12.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(bar),
            )
            .child(
                // The lines scroll out from under it: the actions go, the
                // pick stays, for Shift+click further down.
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event(move |_: &gpui::ScrollWheelEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = workspace.update(cx, |this, cx| {
                                    if let Some(pick) = &mut this.extras.diff_pick
                                        && pick.at.take().is_some()
                                    {
                                        cx.notify();
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size(px(0.)),
            );
        Some(gpui::deferred(layer).with_priority(1).into_any_element())
    }
}
