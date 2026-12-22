//! What the hub told this session about something it is linked to (a pull
//! request's new comments), as a card in the fleet wakes' shape. It arrives
//! as a plain user turn, so without this it reads as if the user had typed it.
use super::fleet_card::{EventHeader, event_shell};
use super::*;
use wks_native::conversation::link_updates::{LinkSource, LinkUpdate};

/// What of a long comment shows before it is opened; the phone pages' limits.
const CLAMP_LINES: usize = 6;
const CLAMP_CHARS: usize = 280;

struct Face {
    overline: &'static str,
    icon: Icon,
    open: &'static str,
    rest: &'static str,
}

fn face(source: LinkSource) -> Face {
    match source {
        LinkSource::PullRequest => Face {
            overline: "Workspacer · pull request update",
            icon: Icon::empty().path("lucide/git-pull-request.svg"),
            open: "Open pull request",
            rest: "This message was shortened. The rest are on the pull request.",
        },
    }
}

/// The start of a long comment, or `None` when all of it is short enough.
fn clamp(body: &str) -> Option<String> {
    let head: Vec<&str> = body.lines().take(CLAMP_LINES).collect();
    let short: String = head.join("\n").chars().take(CLAMP_CHARS).collect();
    let short = short.trim_end();
    (short.len() < body.trim_end().len()).then(|| format!("{short}…"))
}

impl Workspace {
    pub(in crate::ui) fn render_link_update_card(
        &self,
        key: &str,
        update: LinkUpdate,
        copy: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let tone = p.accent;
        let face = face(update.source);
        let original_text = copy.clone();
        let url = update.url.clone();
        let count = match update.count {
            1 => "1 new comment".to_owned(),
            n => format!("{n} new comments"),
        };
        let mut card = event_shell("link-update-card", tone, p).child(
            self.event_header(
                EventHeader {
                    key,
                    selector: "link-update-card",
                    icon: face.icon,
                    tone,
                    overline: face.overline,
                    title: update.subject,
                    badge: Some((count.into(), tone)),
                    copy_label: "Copy message",
                    copy,
                },
                Some(
                    self.icon_button(
                        SharedString::from(format!("{key}-open")),
                        face.open,
                        IconName::ExternalLink,
                        true,
                    )
                    .debug_selector(|| "link-update-open".into())
                    .on_click(move |_, _, cx| cx.open_url(&url)),
                ),
            ),
        );
        for (index, entry) in update.entries.iter().enumerate() {
            let mut row = div()
                .debug_selector(move || format!("link-update-entry-{index}"))
                .pl_4()
                .pr_3()
                .py_2()
                .when(index > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .font_family(super::mono_font())
                        .text_color(rgb(p.muted))
                        .child(entry.place.clone()),
                );
            for (at, comment) in entry.comments.iter().enumerate() {
                let short = clamp(&comment.body);
                let open_key = format!("{key}-comment-{index}-{at}");
                let open = self.chat.open.get(&open_key).copied().unwrap_or(false);
                let long = short.is_some();
                let author = if comment.author.is_empty() {
                    "Comment"
                } else {
                    &comment.author
                };
                let body = match short {
                    _ if comment.body.trim().is_empty() => "No text".to_owned(),
                    Some(short) if !open => short,
                    _ => comment.body.clone(),
                };
                row = row
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(author.to_owned()),
                    )
                    // Someone else's words: quoted, and never as Markdown.
                    .child(
                        div()
                            .debug_selector(move || format!("link-update-comment-{index}-{at}"))
                            .pl_2()
                            .border_l_2()
                            .border_color(rgb(p.border))
                            .text_size(px(scale::BODY))
                            .text_color(rgb(p.prose))
                            .child(body),
                    )
                    .when(long, |d| {
                        d.child(div().flex().child(self.fleet_disclosure(
                            open_key,
                            "Full comment",
                            open,
                            cx,
                        )))
                    });
            }
            card = card.child(row);
        }
        if update.truncated {
            card = card.child(
                div()
                    .debug_selector(|| "link-update-shortened".into())
                    .pl_4()
                    .pr_3()
                    .pb_2()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(face.rest),
            );
        }
        // What the agent read, one quiet disclosure away, as on a wake.
        let original = format!("{key}-original");
        let expanded = self.chat.open.get(&original).copied().unwrap_or(false);
        card.child(
            div()
                .flex()
                .pl_4()
                .pr_2()
                .pb_2()
                .child(self.fleet_disclosure(original.clone(), "Original message", expanded, cx)),
        )
        .when(expanded, |d| {
            d.child(div().pl_4().pr_2().pb_2().child(self.render_raw(
                &original,
                &original_text,
                window,
                cx,
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_long_comments_are_clamped() {
        assert_eq!(clamp("Rename it\nplease"), None);
        assert_eq!(clamp(&"é".repeat(280)), None);
        assert_eq!(
            clamp(&"é".repeat(281)),
            Some(format!("{}…", "é".repeat(280)))
        );
        assert_eq!(
            clamp("1\n2\n3\n4\n5\n6\n7").as_deref(),
            Some("1\n2\n3\n4\n5\n6…")
        );
    }
}
