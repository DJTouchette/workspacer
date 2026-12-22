//! The chat's card for the files a turn changed. Two sources draw it, so a
//! turn looks the same whichever knows about it: the engine's recorded turns
//! (`turn_changes`) and, without a recording, the tools' own estimate.
//!
//! Closed, it is one line: how many files, lines added and removed, and
//! their share as a bar. Open, it lists the files, name first and folder
//! after; a recorded file's row opens that file's diff.
use super::*;
use crate::ui::sessions::turn_changes::MAX_LISTED_FILES;
use wks_native::conversation::presentation::FileChange;

/// Marks in the added/removed bar.
const BAR: u64 = 5;

/// A card's one-line summary, always in view.
pub(in crate::ui) struct Head {
    /// Element id and test selector of the part that opens the card.
    pub id: String,
    pub files: u64,
    pub added: u64,
    pub removed: u64,
    /// Where the numbers come from, when they are not a recorded turn's.
    pub note: Option<&'static str>,
    pub open: bool,
    /// Opening it works now (a recorded turn's diff needs the connection).
    pub enabled: bool,
    /// Offer the Changes screen. It shows the work tree as it is now, so
    /// closed cards of earlier turns leave it out.
    pub review: bool,
}

/// One changed file's row.
pub(in crate::ui) struct FileLine<'a> {
    pub path: &'a str,
    pub old_path: Option<&'a str>,
    pub letter: Option<&'static str>,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
    /// Its diff is showing; `None` when the row has none to open.
    pub open: Option<bool>,
}

/// The card surface, as the tool activity cards have it.
pub(in crate::ui) fn card(p: Palette) -> Div {
    div()
        .w_full()
        .rounded(px(p.panel_radius))
        .border_1()
        .border_color(rgb(p.border))
        .bg(gpui::Hsla::from(rgb(p.surface)).opacity(0.6))
        .overflow_hidden()
        .flex()
        .flex_col()
}

/// What an open card holds, below its head.
pub(in crate::ui) fn body(p: Palette) -> Div {
    div()
        .w_full()
        .border_t_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
}

/// `src/ui/mod.rs` → (`mod.rs`, `src/ui`).
fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (name, dir),
        _ => (path, ""),
    }
}

/// How many of the bar's marks are added and removed lines. Either side
/// with any lines at all gets at least one.
fn bar_marks(added: u64, removed: u64) -> (u64, u64) {
    let total = added.saturating_add(removed);
    if total == 0 {
        return (0, 0);
    }
    let share = (added as f64 / total as f64 * BAR as f64).round() as u64;
    let green = share.clamp(u64::from(added > 0), BAR - u64::from(removed > 0));
    (green, BAR - green)
}

fn bar(added: u64, removed: u64, p: Palette) -> Div {
    let (green, red) = bar_marks(added, removed);
    let mark = |color: u32| {
        div()
            .w(px(6.))
            .h(px(6.))
            .rounded(px(radius::HAIRLINE))
            .bg(rgb(color))
    };
    div()
        .flex()
        .flex_shrink_0()
        .gap(px(2.))
        .children((0..green).map(|_| mark(p.success)))
        .children((0..red).map(|_| mark(p.error)))
}

/// "+12 −4"; a side with nothing is left out.
fn counts(added: u64, removed: u64, p: Palette) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .gap_2()
        .text_size(px(scale::CAPTION))
        .when(added > 0, |d| {
            d.child(div().text_color(rgb(p.success)).child(format!("+{added}")))
        })
        .when(removed > 0, |d| {
            d.child(div().text_color(rgb(p.error)).child(format!("−{removed}")))
        })
}

fn chevron(open: bool, p: Palette) -> Icon {
    Icon::new(if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .size(px(icon_size::SM))
    .flex_shrink_0()
    .text_color(rgb(p.disabled))
}

pub(in crate::ui) fn file_row(file: FileLine, p: Palette) -> Div {
    let (name, dir) = split_path(file.path);
    let place = match file.old_path {
        Some(old) => format!("from {old}"),
        None => dir.to_owned(),
    };
    let letter_color = match file.letter {
        Some("A") => p.success,
        Some("D") => p.error,
        _ => p.muted,
    };
    div()
        .w_full()
        .px_3()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .font_family(mono_font())
        .text_size(px(scale::META))
        .children(file.open.map(|open| chevron(open, p)))
        .children(file.letter.map(|letter| {
            div()
                .w(px(12.))
                .flex_shrink_0()
                .text_color(rgb(letter_color))
                .child(letter)
        }))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(p.text))
                .child(name.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(place),
        )
        .child(if file.binary {
            div()
                .flex_shrink_0()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child("binary")
        } else {
            counts(file.added, file.removed, p)
        })
}

/// "and 12 more files" when a card lists only the first ones.
pub(in crate::ui) fn more_files(total: usize, p: Palette) -> Option<Div> {
    let more = total.saturating_sub(MAX_LISTED_FILES);
    (more > 0).then(|| {
        div()
            .px_3()
            .py_1()
            .text_size(px(scale::CAPTION))
            .text_color(rgb(p.muted))
            .child(format!(
                "and {more} more file{}",
                if more == 1 { "" } else { "s" }
            ))
    })
}

impl Workspace {
    /// The card's head: a wide toggle, and the Changes screen beside it.
    pub(in crate::ui) fn render_changes_head(
        &self,
        head: Head,
        toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        // The hover fill follows the card's corners: overflow clipping is
        // rectangular, so a square fill would poke out of them.
        let corner = px((p.panel_radius - 1.).max(0.));
        let selector = head.id.clone();
        let review_id = format!("{}-review", head.id);
        let (open, enabled) = (head.open, head.enabled);
        div()
            .flex()
            .items_center()
            .child(
                chrome::interactive_control(div().id(SharedString::from(head.id)), p, enabled)
                    .debug_selector(move || selector.clone())
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .py(px(6.))
                    .rounded_tl(corner)
                    .when(!open, |d| d.rounded_bl(corner))
                    .when(!head.review, |d| {
                        d.rounded_tr(corner).when(!open, |d| d.rounded_br(corner))
                    })
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(enabled, |d| {
                        d.hover(|s| s.bg(rgb(p.selected)))
                            .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
                    })
                    .child(chevron(open, p))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if enabled { p.text } else { p.disabled }))
                            .child(format!(
                                "{} file{} changed",
                                head.files,
                                if head.files == 1 { "" } else { "s" }
                            )),
                    )
                    .child(counts(head.added, head.removed, p))
                    .child(bar(head.added, head.removed, p))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .children(head.note),
                    ),
            )
            .when(head.review, |d| {
                d.child(
                    div().px_1().flex_shrink_0().child(
                        self.quiet_button(
                            SharedString::from(review_id),
                            "Changes",
                            IconName::ArrowRight,
                            connected,
                        )
                        .py_1()
                        .when(connected, |d| {
                            d.on_click(cx.listener(|this, _, window, cx| {
                                this.open_feature(Screen::Changes, window, cx)
                            }))
                        }),
                    ),
                )
            })
    }

    /// The card for a turn known only from its tool calls: the files and
    /// their counts, with no diffs to open.
    pub(in crate::ui) fn render_estimated_changes(
        &self,
        head: Head,
        open_key: String,
        files: &[FileChange],
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let cwd = self
            .selected_session()
            .map(|s| format!("{}/", s.cwd.as_str().trim_end_matches('/')))
            .unwrap_or_default();
        let open = head.open;
        let head = self.render_changes_head(
            head,
            move |this, cx| this.toggle_open(open_key.clone(), false, cx),
            cx,
        );
        card(p).mt_2().child(head).when(open, |d| {
            d.child(
                body(p)
                    .debug_selector(|| "turn-estimate-files".into())
                    .py_1()
                    .children(files.iter().take(MAX_LISTED_FILES).map(|file| {
                        file_row(
                            FileLine {
                                path: file.path.strip_prefix(&cwd).unwrap_or(&file.path),
                                old_path: None,
                                letter: None,
                                added: file.added as u64,
                                removed: file.removed as u64,
                                binary: false,
                                open: None,
                            },
                            p,
                        )
                    }))
                    .children(more_files(files.len(), p)),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_reads_name_first() {
        assert_eq!(split_path("src/ui/mod.rs"), ("mod.rs", "src/ui"));
        assert_eq!(split_path("README.md"), ("README.md", ""));
        assert_eq!(split_path("vendor/gpui/"), ("vendor/gpui/", ""));
    }

    #[test]
    fn the_bar_never_hides_a_side_that_has_lines() {
        assert_eq!(bar_marks(0, 0), (0, 0));
        assert_eq!(bar_marks(7, 0), (5, 0));
        assert_eq!(bar_marks(0, 7), (0, 5));
        assert_eq!(bar_marks(1, 1), (3, 2));
        assert_eq!(bar_marks(1, 10_000), (1, 4));
        assert_eq!(bar_marks(10_000, 1), (4, 1));
    }
}
