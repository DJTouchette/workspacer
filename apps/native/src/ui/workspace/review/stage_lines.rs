//! Staging, unstaging and discarding some lines of the shown file: the ones
//! picked, or a whole hunk from its heading. A discard happens at once, so it
//! leaves an Undo behind (`git.applyLines`, `git.undoDiscard`).
use super::*;
use wks_native::{kernel::methods, topology::hosts, workspace::requests::LinesAction};

/// The most discards kept to take back, newest last.
const KEPT: usize = 50;

/// The uncommitted diff on screen, whose lines can be changed.
#[derive(Clone)]
pub(in crate::ui) struct LineEdits {
    cwd: String,
    path: String,
    old_path: Option<String>,
    /// Exactly as the hub sent it, which is how it knows the lines again.
    text: Arc<DiffText>,
    actions: &'static [LinesAction],
}

impl LineEdits {
    fn change(&self, action: LinesAction, lines: Vec<usize>) -> GitAction {
        GitAction::Lines {
            cwd: self.cwd.clone(),
            path: self.path.clone(),
            old_path: self.old_path.clone(),
            action,
            diff: self.text.clone(),
            lines,
        }
    }
}

/// A discard on this page, to be taken back.
struct Discarded {
    /// The connection's own folders (`project_scope`), and the folder.
    place: (String, String),
    path: String,
    /// None: the hub kept nothing.
    undo: Option<String>,
    lines: Option<usize>,
    /// The hub would not take it back when it was asked to.
    refused: bool,
    /// Which one it is, for Dismiss.
    number: u64,
}

impl Discarded {
    fn stuck(&self) -> bool {
        self.refused || self.undo.is_none()
    }
}

/// What this page remembers of changes to lines and of discards.
#[derive(Default)]
pub(in crate::ui) struct LinesUi {
    discarded: Vec<Discarded>,
    numbered: u64,
    /// The connection whose hub turned out too old for this.
    unsupported: Option<u64>,
}

/// Its name on a hunk, on picked lines, and its icon.
fn named(action: LinesAction) -> (&'static str, &'static str, IconName) {
    match action {
        LinesAction::Stage => ("Stage", "Stage lines", IconName::Plus),
        LinesAction::Unstage => ("Unstage", "Unstage lines", IconName::Minus),
        LinesAction::Discard => ("Discard", "Discard lines", IconName::Undo),
    }
}

impl Workspace {
    /// How the lines of `diff` can be changed: only while it is the shown
    /// file's uncommitted diff, whole, and the hub knows how.
    fn line_edits(&self, diff: &Arc<diff::Diff>) -> Option<LineEdits> {
        let slot = &self.view.workspace.diff;
        let Some(WorkspaceRequest::Diff {
            cwd,
            path,
            old_path,
            staged,
            ..
        }) = &slot.request
        else {
            return None;
        };
        let (text, _, parsed) = self.review.parsed.as_ref()?;
        // The rows are those of the text the slot holds now.
        let same = Arc::ptr_eq(&parsed.diff, diff) && Arc::ptr_eq(slot.value.as_ref()?, text);
        let known = self.view.may_call(methods::GIT_APPLY_LINES)
            && self.view.may_call(methods::GIT_UNDO_DISCARD)
            && self.review.lines.unsupported != Some(self.view.shell.connection);
        if fed::machine_of(cwd).is_some() || !same || !known || text.truncated || diff.binary {
            return None;
        }
        // A deleted file has no lines here to put back among.
        let deleted = (diff.rows.iter())
            .take_while(|row| row.kind != Kind::Hunk)
            .any(|row| row.text.starts_with("deleted file mode "));
        Some(LineEdits {
            cwd: cwd.clone(),
            path: path.clone(),
            old_path: old_path.clone(),
            text: text.clone(),
            actions: match (staged, deleted) {
                (true, _) => &[LinesAction::Unstage],
                (false, true) => &[LinesAction::Stage],
                (false, false) => &[LinesAction::Stage, LinesAction::Discard],
            },
        })
    }

    fn can_change_lines(&self) -> bool {
        self.view.shell.connected && !self.git_busy()
    }

    /// Buttons for the changed lines among `rows` of `diff`, for the actions
    /// beside a pick.
    pub(in crate::ui) fn line_buttons(
        &self,
        diff: &Arc<diff::Diff>,
        rows: std::ops::RangeInclusive<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(edits) = self.line_edits(diff) else {
            return Vec::new();
        };
        let lines: Vec<usize> = rows
            .filter(|ix| {
                let row = diff.rows.get(*ix);
                row.is_some_and(|row| matches!(row.kind, Kind::Added | Kind::Removed))
            })
            .collect();
        if lines.is_empty() {
            return Vec::new();
        }
        let enabled = self.can_change_lines();
        let button = |action: &LinesAction| {
            let (name, label, icon) = named(*action);
            let id = format!("diff-pick-{}", name.to_lowercase());
            let change = edits.change(*action, lines.clone());
            self.quiet_button(id.clone(), label, icon, enabled)
                .debug_selector(move || id)
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.extras.diff_pick = None;
                        this.git_action(change.clone(), cx);
                        cx.notify();
                    }))
                })
                .into_any_element()
        };
        edits.actions.iter().map(button).collect()
    }

    /// What the headings of `diff`'s hunks offer.
    pub(super) fn hunk_edits(&self, diff: &Arc<diff::Diff>) -> Option<(LineEdits, bool)> {
        Some((self.line_edits(diff)?, self.can_change_lines()))
    }

    /// The heading of the hunk at `ix`, with what can be done with all of it
    /// where the other rows have their line numbers: always in view, however
    /// long the heading is.
    pub(super) fn hunk_row(
        &self,
        line: &diff::Row,
        ix: usize,
        (edits, enabled): &(LineEdits, bool),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let enabled = *enabled;
        let font = gpui_component::Theme::global(cx).font_family.clone();
        let button = |action: &LinesAction| {
            let (name, _, _) = named(*action);
            let action = *action;
            let id = format!("diff-hunk-{}-{ix}", name.to_lowercase());
            let edits = edits.clone();
            chrome::interactive_control(div().id(SharedString::from(id.clone())), p, enabled)
                .debug_selector(move || id)
                .h(px(ROW_HEIGHT))
                .px_1()
                .flex()
                .items_center()
                .rounded(px(radius::TAG))
                .font_family(font.clone())
                .text_size(px(scale::CAPTION))
                .text_color(rgb(if enabled { p.muted } else { p.disabled }))
                .child(name)
                .when(enabled, |d| {
                    d.hover(move |s| s.text_color(rgb(p.text)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // Read from the whole text: the rows may stop
                            // inside the hunk.
                            let lines = diff::changes_under(&edits.text.text, ix);
                            this.git_action(edits.change(action, lines), cx)
                        }))
                })
        };
        diff_row_frame(line.kind, ix, p)
            .child(
                div()
                    .min_w(px(NUMBERS_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .children(edits.actions.iter().map(button)),
            )
            .child(
                div()
                    .pr_4()
                    .text_color(rgb(p.accent))
                    .child(line.text.clone()),
            )
    }

    /// A git write to lines, or a discard, was answered.
    pub(super) fn finish_lines(&mut self, action: &GitAction, error: Option<&str>) {
        match (action, error) {
            (GitAction::Lines { .. }, Some(error)) if hosts::unsupported(error) => {
                self.review.lines.unsupported = Some(self.view.shell.connection);
            }
            (
                GitAction::Lines {
                    cwd,
                    path,
                    action: LinesAction::Discard,
                    lines,
                    ..
                },
                None,
            ) => self.keep_discarded(cwd, path, Some(lines.len())),
            (GitAction::Discard { cwd, path }, None) => self.keep_discarded(cwd, path, None),
            (GitAction::UndoDiscard { undo, .. }, error) => {
                let discarded = &mut self.review.lines.discarded;
                // Taken back, or gone for good.
                if error.is_none_or(|e| e.contains("can no longer be undone")) {
                    discarded.retain(|d| d.undo.as_ref() != Some(undo));
                }
                for one in discarded.iter_mut() {
                    one.refused |= one.undo.as_ref() == Some(undo);
                }
            }
            _ => {}
        }
    }

    fn keep_discarded(&mut self, cwd: &str, path: &str, lines: Option<usize>) {
        let done = &self.view.workspace.git_action.value;
        self.review.lines.numbered += 1;
        let discarded = Discarded {
            place: (self.project_scope.clone(), cwd.to_owned()),
            path: path.to_owned(),
            undo: done.as_deref().and_then(|done| done.undo.clone()),
            lines,
            refused: false,
            number: self.review.lines.numbered,
        };
        let kept = &mut self.review.lines.discarded;
        if kept.len() >= KEPT {
            kept.remove(0);
        }
        kept.push(discarded);
    }

    /// The last discard in the folder under review, with its Undo. Taking it
    /// back offers the one before it: two in one file only undo in that order.
    /// One that cannot be taken back leaves room for another file's that can.
    pub(super) fn render_discarded(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let Some((cwd, _)) = self.review_paths() else {
            return Vec::new();
        };
        let place = (self.project_scope.clone(), cwd);
        // Each file's last one, the newest first.
        let mut files: Vec<&Discarded> = Vec::new();
        for one in self.review.lines.discarded.iter().rev() {
            if one.place == place && files.iter().all(|seen| seen.path != one.path) {
                files.push(one);
            }
        }
        let Some((last, others)) = files.split_first() else {
            return Vec::new();
        };
        let other = others.iter().find(|one| last.stuck() && !one.stuck());
        std::iter::once(self.discarded_card(last, "", cx))
            .chain(other.map(|one| self.discarded_card(one, "-older", cx)))
            .collect()
    }

    /// `which` tells two cards' buttons apart.
    fn discarded_card(
        &self,
        discarded: &Discarded,
        which: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let mut text = match discarded.lines {
            Some(1) => format!("Discarded 1 line in {}.", discarded.path),
            Some(n) => format!("Discarded {n} lines in {}.", discarded.path),
            None => format!("Discarded changes to {}.", discarded.path),
        };
        if discarded.undo.is_none() {
            text += " This can’t be undone.";
        }
        let enabled = self.can_change_lines();
        let undo = discarded.undo.clone().map(|undo| GitAction::UndoDiscard {
            cwd: discarded.place.1.clone(),
            path: discarded.path.clone(),
            undo,
        });
        let number = discarded.number;
        let undo_id = format!("review-discard-undo{which}");
        let dismiss_id = format!("review-discard-dismiss{which}");
        chrome::card(p)
            .debug_selector(move || format!("review-discarded{which}"))
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(chrome::notice_line(text, chrome::Tone::Info, p)),
            )
            .when_some(undo, |d, undo| {
                d.child(
                    self.quiet_button(undo_id.clone(), "Undo", IconName::Undo, enabled)
                        .debug_selector(move || undo_id)
                        .when(enabled, |d| {
                            d.on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.git_action(undo.clone(), cx)
                                }),
                            )
                        }),
                )
            })
            .child(
                self.quiet_button(dismiss_id.clone(), "Dismiss", IconName::Close, true)
                    .debug_selector(move || dismiss_id)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        (this.review.lines.discarded).retain(|d| d.number != number);
                        cx.notify();
                    })),
            )
    }
}
