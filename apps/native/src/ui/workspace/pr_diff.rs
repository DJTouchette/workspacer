//! What a pull request changes, on its page: its files, each a row that opens
//! its own diff. It is read when asked for, not with the page: a large pull
//! request takes the provider a while.
use super::*;
use crate::ui::{
    sessions::changes_card,
    workspace::{
        diff_pick, pr_comments,
        review::{self, gutter},
    },
};
use std::collections::{HashMap, HashSet};
use wks_native::{
    conversation::diff,
    kernel::methods,
    requests::WorkspaceRequest,
    workspace::{
        line_comments::View as MadeOn,
        pull_request_diff::{PrDiff, PrFile},
        pull_requests::{Details, Link},
    },
};

/// Files listed on the page.
const MAX_LISTED: usize = 300;

/// One file's parsed patch.
pub(super) struct Patch {
    pub(super) diff: Arc<diff::Diff>,
    /// Its first row to show: past the names, which its heading says.
    first: usize,
    widest: usize,
    highlights: Arc<syntax::RowHighlights>,
    /// Its commented rows, and the comments' revision they are of.
    pub(super) marks: Option<(u64, Arc<gutter::Marks>)>,
}

#[derive(Default)]
pub(in crate::ui) struct PrDiffUi {
    /// The answer (by number) and appearance the patches are of.
    read: (u64, Option<Appearance>),
    /// By [`PrFile::key`], once opened.
    pub(super) patches: HashMap<String, Patch>,
    /// The same, when the comments were last looked for.
    pub(super) checked: (u64, Option<Appearance>),
    pub(super) placed: Option<pr_comments::Placed>,
    /// Files whose row was pressed, by address and key: a lone file starts
    /// open, the others closed.
    toggled: HashSet<(String, String)>,
}

impl PrDiffUi {
    /// There are comments that were not looked for yet.
    pub(in crate::ui) fn look_again(&mut self) {
        self.checked = Default::default();
    }
}

impl Workspace {
    /// `pr.diff`'s answer for `link`, whether it is being read, and why it
    /// could not be.
    pub(super) fn pr_diff(&self, link: &Link) -> (Option<Arc<PrDiff>>, bool, Option<String>) {
        let slot = &self.view.workspace.pr_diff;
        match &slot.request {
            Some(WorkspaceRequest::PrDiff(pr)) if pr.url == link.url => {
                (slot.value.clone(), slot.loading, slot.error.clone())
            }
            _ => (None, false, None),
        }
    }

    /// Whether `diff` is a file's on the pull request page on screen.
    pub(in crate::ui) fn pr_diff_shows(&self, diff: &Arc<diff::Diff>) -> bool {
        matches!(self.screen, Screen::PullRequest | Screen::PullRequests)
            && self.pr_diff.read.0 == self.view.workspace.pr_diff.answered
            && self
                .pr_diff
                .patches
                .values()
                .any(|patch| Arc::ptr_eq(&patch.diff, diff))
    }

    /// Parse the patch of `file` when its row is first opened.
    pub(super) fn parse_pr_file(&mut self, file: &PrFile, cx: &mut Context<Self>) {
        let read = (self.view.workspace.pr_diff.answered, Some(self.appearance));
        if self.pr_diff.read != read {
            self.pr_diff.read = read;
            self.pr_diff.patches.clear();
        }
        if self.pr_diff.patches.contains_key(&file.key()) {
            return;
        }
        let Some(text) = file.as_git() else { return };
        let diff = Arc::new(diff::parse(&text));
        let first = diff
            .rows
            .iter()
            .position(|row| row.kind == diff::Kind::Hunk)
            .unwrap_or(0);
        let widest = diff.rows[first..]
            .iter()
            .enumerate()
            .max_by_key(|(_, row)| row.text.len())
            .map_or(0, |(ix, _)| ix);
        self.pr_diff.patches.insert(
            file.key(),
            Patch {
                diff: diff.clone(),
                first,
                widest,
                highlights: Arc::default(),
                marks: None,
            },
        );
        let theme = syntax::highlight_theme(self.appearance);
        let key = file.key();
        let colored_for = diff.clone();
        let colored = cx
            .background_executor()
            .spawn(async move { syntax::highlight_diff(&diff, &theme) });
        cx.spawn(async move |this, cx| {
            let highlights = Arc::new(colored.await);
            let _ = this.update(cx, |this, cx| {
                if let Some(patch) = this.pr_diff.patches.get_mut(&key)
                    && Arc::ptr_eq(&patch.diff, &colored_for)
                {
                    patch.highlights = highlights;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pull request's changed files, or the button that reads them.
    pub(super) fn render_pr_diff(
        &mut self,
        link: &Link,
        details: Option<&Details>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.view.may_call(methods::PR_DIFF) {
            return None;
        }
        let p = self.palette();
        let (diff, loading, error) = self.pr_diff(link);
        let summary = diff.as_ref().map(|diff| {
            let count = diff.files.len();
            let (added, deleted) = diff.lines();
            format!(
                "{count}{} file{} changed, +{added} −{deleted}",
                if diff.truncated { "+" } else { "" },
                if count == 1 { "" } else { "s" },
            )
        });
        let can_read = self.view.shell.connected && !loading;
        let request = WorkspaceRequest::PrDiff(link.into());
        let read = self
            .quiet_button(
                "pr-diff-read",
                if diff.is_some() {
                    "Read again"
                } else {
                    "Show changes"
                },
                if diff.is_some() {
                    IconName::Redo
                } else {
                    IconName::File
                },
                can_read,
            )
            .debug_selector(|| "pr-diff-read".into())
            .when(can_read, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| this.request(request.clone(), cx)))
            });
        let mut card = chrome::card(p)
            .debug_selector(|| "pr-diff".into())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Changes"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "pr-diff-summary".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .children(summary),
                    )
                    .child(read),
            );
        let note = |text: String, tone: chrome::Tone| {
            div()
                .px_3()
                .pb_3()
                .child(chrome::notice_line(text, tone, p))
        };
        if let Some(error) = error {
            card = card.child(note(
                format!("Couldn’t read the changes: {error}"),
                chrome::Tone::Error,
            ));
        } else if loading && diff.is_none() {
            card = card.child(note("Reading the changes…".into(), chrome::Tone::Loading));
        }
        let Some(diff) = diff else {
            return Some(card);
        };
        let moved = details.is_some_and(|d| {
            !d.head.is_empty() && !diff.head.is_empty() && !d.head.eq_ignore_ascii_case(&diff.head)
        });
        if moved && !loading {
            card = card.child(
                note(
                    "These are the changes of another commit than the page shows. Read them again."
                        .into(),
                    chrome::Tone::Warning,
                )
                .debug_selector(|| "pr-diff-moved".into()),
            );
        }
        if diff.files.is_empty() {
            return Some(card.child(note("No files changed.".into(), chrome::Tone::Info)));
        }
        let comments = self
            .takes_line_comments(link, &diff)
            .then(|| pr_comments::made_on(&diff));
        let twice = diff.listed_twice();
        if comments.is_some() {
            self.check_pr_comments(&diff, cx);
        }
        for (ix, file) in diff.files.iter().take(MAX_LISTED).enumerate() {
            let key = (link.url.clone(), file.key());
            let open = self.pr_diff.toggled.contains(&key) != (diff.files.len() == 1);
            let row = changes_card::file_row(
                changes_card::FileLine {
                    path: &file.path,
                    old_path: file.old_path.as_deref(),
                    letter: Some(file.letter),
                    added: file.added.unwrap_or(0),
                    removed: file.deleted.unwrap_or(0),
                    binary: false,
                    note: None,
                    open: Some(open),
                },
                p,
            );
            card = card.child(
                chrome::interactive_control(row.id(("pr-diff-file", ix)), p, true)
                    .debug_selector(move || format!("pr-diff-file-{ix}"))
                    .hover(|s| s.bg(rgb(p.selected)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.pr_diff.toggled.remove(&key) {
                            this.pr_diff.toggled.insert(key.clone());
                        }
                        cx.notify();
                    })),
            );
            if open {
                self.parse_pr_file(file, cx);
                card = card.child({
                    // Which of two of one name a comment is on, no provider can say.
                    let one = !twice.contains(file.path.as_str());
                    self.render_pr_file(ix, file, comments.clone().filter(|_| one), cx)
                });
            }
        }
        let listed = diff.files.len().min(MAX_LISTED);
        if diff.truncated || diff.files.len() > listed {
            card = card.child(
                note(
                    format!(
                        "Only the first {listed} files are listed. See the rest in the browser."
                    ),
                    chrome::Tone::Info,
                )
                .pt_3()
                .debug_selector(|| "pr-diff-more".into()),
            );
        }
        Some(card)
    }

    fn render_pr_file(
        &mut self,
        ix: usize,
        file: &PrFile,
        comments: Option<MadeOn>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let note = |text: String| {
            div()
                .px_3()
                .py_2()
                .child(chrome::notice_line(text, chrome::Tone::Info, p))
        };
        if let Err(missing) = &file.patch {
            return note(missing.note().into());
        }
        let marks = comments
            .as_ref()
            .map(|made_on| self.pr_file_marks(file, made_on));
        let Some(patch) = self.pr_diff.patches.get(&file.key()) else {
            return note("This diff could not be read.".into());
        };
        let from = diff_pick::DiffSource {
            diff: patch.diff.clone(),
            path: Some(file.path.clone()),
            open: None,
            comments,
        };
        let touched = self.comment_gutter(&from, cx);
        let lit = self.lit_rows(&from.diff);
        let picked = self.picked_rows(&from.diff);
        let workspace = cx.entity().downgrade();
        let (first, highlights) = (patch.first, patch.highlights.clone());
        let count = patch.diff.rows.len() - first;
        div()
            .child(
                div()
                    .id(("pr-diff-rows", ix))
                    .debug_selector(move || format!("pr-diff-rows-{ix}"))
                    .w_full()
                    .overflow_x_scroll()
                    .bg(rgb(p.code_block))
                    .font_family(mono_font())
                    .text_size(px(scale::META))
                    .child(fixed_rows::fixed_rows(
                        count,
                        px(review::ROW_HEIGHT),
                        patch.widest,
                        move |ix| {
                            let row = first + ix;
                            let picked = picked.as_ref().is_some_and(|r| r.contains(&row));
                            let colors = highlights.get(row).map_or(&[][..], Vec::as_slice);
                            let line = &from.diff.rows[row];
                            let mark = marks.as_ref().and_then(|marks| marks.at(row));
                            let picked = picked || marks.is_some() && lit.on(row, line, mark);
                            let mut drawn = review::diff_row(line, colors, row, p);
                            if marks.is_some() {
                                drawn = gutter::gutter(drawn, line, row, mark, &touched, p);
                            }
                            diff_pick::pickable(drawn, &from, row, picked, &workspace, p)
                                .into_any_element()
                        },
                    )),
            )
            .when(patch.diff.truncated, |d| {
                d.child(note(format!("Showing the first {count} diff lines.")))
            })
    }
}
