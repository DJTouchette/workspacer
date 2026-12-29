//! Comments on diff lines as a list by file, for the panel beside a diff.
use super::*;
use gpui::{Pixels, Point};
use wks_native::workspace::line_comments::{LineComment, numbers};

/// One comment, as its row reads.
pub(in crate::ui) struct Listed {
    pub id: String,
    pub path: String,
    /// `Lines 41-44 (removed lines)`.
    pub lines: String,
    /// Which diff it was made on.
    pub made_on: String,
    pub body: String,
    pub outdated: bool,
    /// Done with: drawn dimmed, with this word.
    pub done: Option<&'static str>,
}

impl Listed {
    pub fn of(comment: &LineComment) -> Self {
        let lines = numbers(comment.side, comment.lines);
        let word = match comment.lines.0 == comment.lines.1 {
            true => "Line",
            false => "Lines",
        };
        Self {
            id: comment.id.clone(),
            path: comment.path.clone(),
            lines: format!("{word} {lines}"),
            made_on: comments::made_on_label(&comment.view),
            body: comment.body.clone(),
            outdated: comment.outdated,
            done: comment.sent_at.is_some().then_some("Sent"),
        }
    }
}

pub(in crate::ui) enum ListTouch {
    /// Go to its line.
    Go(String),
    Edit(String),
}

pub(in crate::ui) type OnList =
    fn(&mut Workspace, ListTouch, Point<Pixels>, &mut Window, &mut Context<Workspace>);

impl Workspace {
    pub(in crate::ui) fn render_comment_list(
        &self,
        comments: Vec<Listed>,
        on: OnList,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let mut list = div()
            .id("comment-list")
            .debug_selector(|| "comment-list".into())
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let mut file = None;
        for comment in comments {
            if file.as_ref() != Some(&comment.path) {
                list = list.child(
                    div()
                        .px_3()
                        .pt_1()
                        .flex_shrink_0()
                        .truncate()
                        .font_family(mono_font())
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(comment.path.clone()),
                );
                file = Some(comment.path.clone());
            }
            let tag = |text: &'static str, color: u32| {
                div().flex_shrink_0().text_color(rgb(color)).child(text)
            };
            let (go, edit) = (comment.id.clone(), comment.id.clone());
            let (row_id, edit_id) = (comment.id.clone(), comment.id.clone());
            let text = if comment.done.is_some() {
                p.disabled
            } else {
                p.text
            };
            list = list.child(
                chrome::interactive_control(
                    div().id(SharedString::from(format!("comment-row-{}", comment.id))),
                    p,
                    true,
                )
                .debug_selector(move || format!("comment-row-{row_id}"))
                .flex_shrink_0()
                .mx_1()
                .px_2()
                .py_1()
                .rounded(px(p.control_radius))
                .flex()
                .flex_col()
                .hover(|d| d.bg(rgb(p.selected)))
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        on(
                            this,
                            ListTouch::Go(go.clone()),
                            event.position(),
                            window,
                            cx,
                        )
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(if comment.done.is_some() {
                            p.disabled
                        } else {
                            p.muted
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} · {}", comment.lines, comment.made_on)),
                        )
                        .when(comment.outdated, |d| {
                            d.child(
                                tag("Outdated", p.warning)
                                    .debug_selector(|| "comment-outdated".into()),
                            )
                        })
                        .children(comment.done.map(|word| tag(word, p.disabled)))
                        .child(
                            div()
                                .id(SharedString::from(format!("comment-edit-{edit_id}")))
                                .debug_selector(move || format!("comment-edit-{edit_id}"))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_color(rgb(p.accent))
                                .child("Edit")
                                .on_click(cx.listener(
                                    move |this, event: &gpui::ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        let edit = ListTouch::Edit(edit.clone());
                                        on(this, edit, event.position(), window, cx)
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .line_clamp(2)
                        .text_size(px(scale::META))
                        .text_color(rgb(text))
                        .child(comment.body),
                ),
            );
        }
        list
    }
}
