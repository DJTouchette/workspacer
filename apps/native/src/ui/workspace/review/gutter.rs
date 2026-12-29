//! A diff's comment gutter: **+** on the line under the pointer, and a mark
//! on commented lines. It says what was touched; the page that owns the
//! comments decides what that does.
use super::*;
use gpui::{MouseButton, MouseDownEvent, Pixels, Point};
use gpui_component::tooltip::Tooltip;
use std::{collections::HashMap, rc::Rc};
use wks_native::workspace::line_comments::lines;

/// How wide it is, left of the line numbers.
const WIDTH: f32 = 20.;

/// The comments on one row, by id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct Mark {
    pub ids: Vec<String>,
    /// One of them starts here: the row has the icon, not only the bar.
    starts: bool,
    /// All of them are done with (sent): drawn dimmed.
    quiet: bool,
}

/// A diff's commented rows.
#[derive(Debug, Default)]
pub(in crate::ui) struct Marks(HashMap<usize, Mark>);

impl Marks {
    pub fn add(&mut self, id: &str, rows: &[usize], quiet: bool) {
        for (n, row) in rows.iter().enumerate() {
            let mark = self.0.entry(*row).or_insert_with(|| Mark {
                quiet: true,
                ..Default::default()
            });
            mark.ids.push(id.to_owned());
            mark.starts |= n == 0;
            mark.quiet &= quiet;
        }
    }

    pub fn at(&self, row: usize) -> Option<&Mark> {
        self.0.get(&row)
    }

    /// The first row of comment `id`.
    pub fn row_of(&self, id: &str) -> Option<usize> {
        let of = |mark: &Mark| mark.ids.iter().any(|i| i == id);
        self.0
            .iter()
            .filter(|(_, m)| of(m))
            .map(|(ix, _)| *ix)
            .min()
    }
}

pub(in crate::ui) enum Touch {
    /// **+** was pressed on a line; `extend`: with Shift.
    Begin { row: usize, extend: bool },
    /// The mark over these comments was clicked.
    Open(Vec<String>),
}

pub(in crate::ui) type OnTouch = Rc<dyn Fn(Touch, Point<Pixels>, &mut Window, &mut App)>;

/// `row`, which draws `line` (line `ix` of its diff), with the gutter before
/// it.
pub(in crate::ui) fn gutter(
    row: Stateful<Div>,
    line: &diff::Row,
    ix: usize,
    mark: Option<&Mark>,
    on: &OnTouch,
    p: Palette,
) -> Stateful<Div> {
    let row = row.pl(px(WIDTH));
    if lines::side_of(line).is_none() {
        return row;
    }
    let cell = || {
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(px(WIDTH))
            .flex()
            .items_center()
            .justify_center()
    };
    let row = row.relative().group("diff-line");
    if let Some(mark) = mark {
        let color = if mark.quiet { p.disabled } else { p.accent };
        let (on, ids) = (on.clone(), mark.ids.clone());
        let tip = match mark.ids.len() {
            1 => "Open the comment".to_owned(),
            n => format!("Open the comments ({n})"),
        };
        return row.child(
            cell()
                // Not a press on the line, which would pick it.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id(("diff-comment-mark", ix))
                        .debug_selector(move || format!("diff-comment-mark-{ix}"))
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(move |event, window, cx| {
                            on(Touch::Open(ids.clone()), event.position(), window, cx)
                        })
                        .child(if mark.starts {
                            Icon::empty()
                                .path(COMMENT_ICON)
                                .size(px(icon_size::MD))
                                .text_color(rgb(color))
                                .into_any_element()
                        } else {
                            div()
                                .w(px(2.))
                                .h_full()
                                .bg(gpui::Hsla::from(rgb(color)).opacity(0.55))
                                .into_any_element()
                        }),
                ),
        );
    }
    let on = on.clone();
    row.child(
        cell()
            .id(("diff-comment-add", ix))
            .debug_selector(move || format!("diff-comment-add-{ix}"))
            .opacity(0.)
            .group_hover("diff-line", |style| style.opacity(1.))
            .cursor_pointer()
            .tooltip(|window, cx| {
                Tooltip::new("Comment on this line. Drag for more lines").build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let extend = event.modifiers.shift;
                    on(Touch::Begin { row: ix, extend }, event.position, window, cx)
                },
            )
            .child(
                div()
                    .size(px(icon_size::XL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::TAG))
                    .bg(rgb(p.primary))
                    .child(
                        Icon::new(IconName::Plus)
                            .size(px(icon_size::SM))
                            .text_color(rgb(p.on_primary)),
                    ),
            ),
    )
}
