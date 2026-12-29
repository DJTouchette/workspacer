//! Review comments in the chat: the card above the draft that will carry
//! them, and the one in the message that did.
use super::*;
use wks_native::{
    sessions::message_queue::MAX_TEXT_BYTES, workspace::line_comments::message::Sent,
};

/// A sent message with at most this many shows them at once.
const SHOWN_OPEN: usize = 3;
/// Lines of code shown for each.
const SENT_CODE: usize = 3;

fn caption(text: String, color: u32) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(scale::CAPTION))
        .text_color(rgb(color))
        .child(text)
}

fn heading(count: usize, open: bool, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(scale::META))
        .text_color(rgb(p.text))
        .child(
            Icon::empty()
                .path(COMMENT_ICON)
                .size(px(icon_size::MD))
                .flex_shrink_0()
                .text_color(rgb(p.accent)),
        )
        .child(comments::counted(count))
        .child(
            Icon::new(match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            })
            .size(px(icon_size::SM))
            .flex_shrink_0()
            .text_color(rgb(p.muted)),
        )
}

impl Workspace {
    /// Why `text` cannot be sent with the comments it carries.
    pub(in crate::ui) fn comments_too_long(&self, session: &str, text: &str) -> Option<String> {
        (text.len() > MAX_TEXT_BYTES && !self.draft_comments(session).is_empty()).then(|| {
            format!(
                "Too long to send: a message can have {} KB. Take some comments off it.",
                MAX_TEXT_BYTES / 1024
            )
        })
    }

    /// The review comments the selected session's draft carries, as one card.
    pub(in crate::ui) fn render_draft_comments(&self, cx: &mut Context<Self>) -> Option<Div> {
        let id = self.view.sessions.selected.clone()?;
        let comments = self.draft_comments(id.as_str());
        if comments.is_empty() {
            return None;
        }
        let p = self.palette();
        let enabled = !self.composer_held();
        let open = self.review.comments.card_open;
        let text = self.attachment_text(id.as_str(), self.composer.read(cx).value().as_ref());
        let problem = self.comments_too_long(id.as_str(), &text);
        let remove = |key: String, tip: &'static str, one: Option<String>| {
            let selector = key.clone();
            let id = id.clone();
            self.icon_button(key, tip, IconName::Close, enabled)
                .debug_selector(move || selector.clone())
                .size(px(control::HEIGHT_XS))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.detach_comments(id.as_str(), one.as_deref());
                        cx.notify();
                    }))
                })
        };
        let rows = open.then(|| {
            div()
                .id("draft-comments-list")
                .max_h(px(160.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(comments.iter().enumerate().map(|(ix, comment)| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(caption(comment.place(), p.muted).font_family(mono_font()))
                                .child(
                                    div().truncate().text_size(px(scale::META)).child(
                                        comment.body.lines().next().unwrap_or("").to_owned(),
                                    ),
                                ),
                        )
                        .child(remove(
                            format!("remove-draft-comment-{ix}"),
                            "Take off this message",
                            Some(comment.id.clone()),
                        ))
                }))
        });
        Some(
            div()
                .debug_selector(|| "draft-comments".into())
                .pl_2()
                .pr_1()
                .py_1()
                .rounded(px(p.control_radius))
                .bg(chrome::tonal(p, alpha::FAINT))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            chrome::interactive_control(div().id("draft-comments-open"), p, true)
                                .debug_selector(|| "draft-comments-open".into())
                                .flex_1()
                                .min_w_0()
                                .child(heading(comments.len(), open, p))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.review.comments.card_open ^= true;
                                    cx.notify();
                                })),
                        )
                        .child(remove(
                            "remove-draft-comments".into(),
                            "Remove from the message",
                            None,
                        )),
                )
                .children(rows)
                .children(problem.map(|text| {
                    chrome::notice_line(text, chrome::Tone::Warning, p)
                        .debug_selector(|| "draft-comments-long".into())
                })),
        )
    }

    /// The review comments a sent message opened with. `key` names the
    /// message.
    pub(in crate::ui) fn render_sent_comments(
        &self,
        key: &str,
        comments: &[Sent],
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let key = format!("{key}-review-comments");
        let short = comments.len() <= SHOWN_OPEN;
        let open = self.chat.open.get(&key).copied().unwrap_or(short);
        div()
            .debug_selector(|| "message-comments".into())
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                chrome::interactive_control(div().id(SharedString::from(key.clone())), p, true)
                    .debug_selector(|| "message-comments-open".into())
                    .rounded(px(p.control_radius))
                    .child(heading(comments.len(), open, p))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_open(key.clone(), short, cx)),
                    ),
            )
            .when(open, |d| {
                d.children(comments.iter().map(|comment| {
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(caption(comment.place.clone(), p.muted).font_family(mono_font()))
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(radius::TAG))
                                .bg(rgb(p.code_block))
                                .font_family(mono_font())
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.prose))
                                .children(comment.code.iter().take(SENT_CODE).map(|line| {
                                    let line = if line.is_empty() { " " } else { line };
                                    div().truncate().child(line.to_owned())
                                }))
                                .when(comment.code.len() > SENT_CODE, |d| {
                                    d.child(div().text_color(rgb(p.muted)).child("…"))
                                }),
                        )
                        .child(div().min_w_0().child(comment.body.clone()))
                }))
            })
    }
}
