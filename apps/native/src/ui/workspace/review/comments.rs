//! Comments on Changes' diff lines, for the agent of the session under
//! review (docs/branch-review.md, Part 2): written beside the diff, listed
//! by file, kept on this device until sent, and attached to the session's
//! next message as one card.
//!
//! The gutter, the editor and the list know nothing of sessions; what they
//! report ends here.
use super::*;
use comment_form::{CommentForm, FormDone, FormEvent};
use comment_list::{ListTouch, Listed};
use diff_pick::DiffSource;
use gpui::{Pixels, Point};
use gutter::{Mark, Marks, OnTouch, Touch};
use std::{collections::HashMap, ops::RangeInclusive, path::PathBuf, rc::Rc};
use wks_native::{
    conversation::timing::now_ms,
    kernel::SessionId,
    workspace::line_comments::{
        self as notes, LineComment, MAX_UNSENT, Side, View as MadeOn,
        find::{Found, Places},
        lines::{self, Lines},
        message,
        store::{self, Comments},
    },
};

/// `git.status` lists no more files than this, so past it a file that is
/// missing may only have been cut.
const MOST_CHANGES: usize = 5_000;

#[derive(Default)]
pub(in crate::ui) struct CommentsUi {
    /// This hub's file; `None` keeps nothing (a demo, no settings folder).
    path: Option<PathBuf>,
    /// As last read or written.
    saved: Comments,
    /// Every comment, by session (or folder, [`Workspace::comment_place`]).
    pub all: Comments,
    /// Counts changes to `all`.
    revision: u64,
    /// The session Changes was opened on. An agent that moves to another
    /// folder meanwhile keeps its comments.
    opened: Option<SessionId>,
    /// The comment being written in each place.
    writing: HashMap<String, Writing>,
    /// The marks of the diff on screen, and what they were made for.
    marks: Option<(Shown, Arc<Marks>)>,
    /// Scroll to this comment once its diff is here, and the answer the diff
    /// was from when it was asked for: a later one without it ends the wait.
    reveal: Option<(String, u64)>,
    /// The comment last gone to or opened: its lines stay lit.
    looked_at: Option<String>,
    /// The composer's card is open.
    pub(super) card_open: bool,
}

impl CommentsUi {
    /// Goes up with every change to a comment.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn look_away(&mut self) {
        self.looked_at = None;
    }
}

struct Writing {
    form: CommentForm,
    about: About,
}

enum About {
    /// A new comment on these rows of `diff`.
    New {
        diff: Arc<diff::Diff>,
        anchor: usize,
        rows: RangeInclusive<usize>,
        path: String,
        lines: Lines,
        /// The same text is elsewhere in the file too.
        repeated: bool,
        made_on: MadeOn,
    },
    /// A saved one, as it was when it was opened: it may be deleted in
    /// another window meanwhile.
    Saved(Box<LineComment>),
}

impl About {
    /// The row to extend the lines from in `from`, when row `row` of it is
    /// of the same file. A diff read again since is another one, in which
    /// that line has to be found.
    fn anchor_in(&self, from: &DiffSource, row: usize) -> Option<usize> {
        let Self::New {
            diff,
            anchor,
            path,
            lines,
            made_on,
            ..
        } = self
        else {
            return None;
        };
        if Arc::ptr_eq(diff, &from.diff) {
            return Some(*anchor);
        }
        if from.path_at(row).as_ref() != Some(path) || !same_view(made_on, from.comments.as_ref()?)
        {
            return None;
        }
        let only = from.path.as_deref();
        let line = lines::take(&diff.rows, *anchor..=*anchor, lines.side)?;
        let repeated = is_repeated(diff, only, path, &line);
        match Places::new(&from.diff, only).find(path, line.side, line.lines, &line.code, repeated)
        {
            Found::At { rows, .. } => rows.first().copied(),
            Found::Gone | Found::Unknown => None,
        }
    }
}

fn is_repeated(diff: &diff::Diff, only: Option<&str>, path: &str, lines: &Lines) -> bool {
    let found = Places::new(diff, only).find(path, lines.side, lines.lines, &lines.code, false);
    matches!(found, Found::At { repeated: true, .. })
}

/// One commit, however much of its hash each says.
fn same_commit(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

/// Whether both are of the same view of the changes, whatever it was
/// compared with.
fn same_view(a: &MadeOn, b: &MadeOn) -> bool {
    match (a, b) {
        (MadeOn::Branch { .. }, MadeOn::Branch { .. }) => true,
        (MadeOn::Commit { hash: a }, MadeOn::Commit { hash: b }) => same_commit(a, b),
        _ => a == b,
    }
}

/// A diff on screen, as the marks were made for it.
struct Shown {
    diff: Arc<diff::Diff>,
    made_on: MadeOn,
    place: String,
    revision: u64,
}

/// The rows a comment lights up.
#[derive(Clone, Default)]
pub(in crate::ui) struct Lit {
    rows: Option<(RangeInclusive<usize>, Side)>,
    id: Option<String>,
}

impl Lit {
    pub fn on(&self, ix: usize, row: &diff::Row, mark: Option<&Mark>) -> bool {
        self.rows
            .as_ref()
            .is_some_and(|(rows, side)| rows.contains(&ix) && lines::number(row, *side).is_some())
            || self
                .id
                .as_ref()
                .zip(mark)
                .is_some_and(|(id, mark)| mark.ids.contains(id))
    }
}

/// `1 review comment`, `3 review comments`.
pub(in crate::ui) fn counted(count: usize) -> String {
    match count {
        1 => "1 review comment".into(),
        n => format!("{n} review comments"),
    }
}

/// Whether both were compared with the same base, as far as `side` goes: the
/// new side is the work tree whatever it is compared with.
fn same_base(a: &MadeOn, b: &MadeOn, side: Side) -> bool {
    match (a, b) {
        (MadeOn::Branch { base: a, .. }, MadeOn::Branch { base: b, .. }) => {
            side == Side::New || a == b
        }
        _ => false,
    }
}

pub(super) fn made_on_label(made_on: &MadeOn) -> String {
    match made_on {
        MadeOn::Branch { .. } => "Branch".into(),
        MadeOn::Changed { staged: false } => "Changed".into(),
        MadeOn::Changed { staged: true } => "Staged".into(),
        MadeOn::Commit { hash } => hash.chars().take(7).collect(),
        MadeOn::Pull { head } => head.chars().take(7).collect(),
    }
}

impl Workspace {
    /// Read the comments kept for this hub, once its settings are known.
    pub(in crate::ui) fn load_review_comments(&mut self) {
        let path = self
            .settings_path
            .as_deref()
            .filter(|_| !self.demo)
            .map(|settings| store::path(settings, &self.project_scope));
        if self.demo && self.project_scope == "demo" && self.review.comments.all.is_empty() {
            self.review.comments.all = wks_native::dev::fixture_hub::review_comments();
        }
        if path == self.review.comments.path {
            return;
        }
        let all = path.as_deref().map(store::load).unwrap_or_default();
        self.review.comments = CommentsUi {
            path,
            saved: all.clone(),
            all,
            ..Default::default()
        };
    }

    /// Changes opened on `cwd`: whose comments it shows from now on.
    pub(super) fn open_comments(&mut self, cwd: &str) {
        self.review.comments.opened = self
            .selected_session()
            .filter(|s| s.cwd.as_str() == cwd)
            .map(|s| s.id.clone());
        self.review.comments.reveal = None;
        self.review.comments.looked_at = None;
        self.sync_review_comments();
    }

    /// The session whose work is on screen in Changes.
    fn commented_session(&self) -> Option<&Session> {
        let (cwd, _) = self.review_paths()?;
        self.selected_session().filter(|s| {
            s.cwd.as_str() == cwd || self.review.comments.opened.as_ref() == Some(&s.id)
        })
    }

    /// Where comments made in Changes now belong: the session, or the folder
    /// when it is reviewed without one. On a pull request's page, that.
    fn comment_place(&self) -> Option<String> {
        if let Some(place) = self.pull_request_comment_place() {
            return Some(place);
        }
        match self.commented_session() {
            Some(session) => Some(session.id.to_string()),
            None => self.review_paths().map(|(cwd, _)| format!("folder:{cwd}")),
        }
    }

    pub(in crate::ui) fn comments_here(&self) -> &[LineComment] {
        self.comment_place()
            .and_then(|place| self.review.comments.all.get(&place))
            .map_or(&[], Vec::as_slice)
    }

    pub(in crate::ui) fn change_comments(
        &mut self,
        place: &str,
        change: impl FnOnce(&mut Vec<LineComment>),
    ) {
        let ui = &mut self.review.comments;
        let mut comments = ui.all.remove(place).unwrap_or_default();
        change(&mut comments);
        notes::sort(&mut comments);
        if !comments.is_empty() {
            ui.all.insert(place.to_owned(), comments);
        }
        ui.revision += 1;
        self.save_review_comments();
    }

    #[cfg(test)]
    pub(in crate::ui) fn change_comments_for_tests(
        &mut self,
        change: impl FnOnce(&mut Vec<LineComment>),
    ) {
        let place = self.comment_place().unwrap();
        self.change_comments(&place, change);
    }

    fn save_review_comments(&mut self) {
        if self.review.comments.all != self.review.comments.saved {
            self.sync_review_comments();
        }
    }

    /// Write what changed here and take in what another chat or window wrote.
    pub(in crate::ui) fn sync_review_comments(&mut self) {
        let ui = &mut self.review.comments;
        let Some(path) = ui.path.as_deref() else {
            return;
        };
        match store::save(path, &ui.saved, &ui.all, now_ms()) {
            Ok(kept) => {
                // With what another window did since.
                if kept != ui.all {
                    ui.revision += 1;
                    ui.all = kept.clone();
                    self.pr_diff.look_again();
                }
                ui.saved = kept;
            }
            Err(error) => self.extras.notice = format!("Your comments could not be saved: {error}"),
        }
    }

    /// `session` was deleted for good: so are its comments.
    pub(in crate::ui) fn forget_review_comments(&mut self, session: &str) {
        self.unsent_mut().comments.remove(session);
        self.review.comments.writing.remove(session);
        if self.review.comments.all.contains_key(session) {
            self.change_comments(session, Vec::clear);
        }
    }

    /// The work of `from` goes on in session `to`: with its comments, those
    /// attached to its next message, and the one being written.
    pub(in crate::ui) fn carry_comments(&mut self, from: &str, to: &str) {
        if self.beside_others() {
            // Another chat may have written some.
            self.sync_review_comments();
        }
        let ui = &mut self.review.comments;
        if !ui.writing.contains_key(to)
            && let Some(writing) = ui.writing.remove(from)
        {
            ui.writing.insert(to.to_owned(), writing);
        }
        if ui.opened.as_ref().is_some_and(|id| id.as_str() == from) {
            ui.opened = Some(to.into());
        }
        if let Some(comments) = ui.all.remove(from) {
            // Saved once, so they are never in neither place.
            self.change_comments(to, |all| all.extend(comments));
        }
    }

    // --- the diff ---

    /// Look for the comments made on this diff again, and mark the rows of
    /// those found. `file`: the one file it is of; `None` for a commit's.
    /// `answer`: the number of the settled answer it is from.
    pub(super) fn mark_comments(
        &mut self,
        diff: &Arc<diff::Diff>,
        made_on: &MadeOn,
        file: Option<&str>,
        answer: Option<u64>,
    ) -> Arc<Marks> {
        let Some(place) = self.comment_place() else {
            return Arc::default();
        };
        let ui = &self.review.comments;
        let marks = match &ui.marks {
            Some((shown, marks))
                if Arc::ptr_eq(&shown.diff, diff)
                    && shown.revision == ui.revision
                    && shown.made_on == *made_on
                    && shown.place == place =>
            {
                marks.clone()
            }
            _ => {
                // Saving what was found can bring in another window's
                // comments, which are to be found too.
                let mut marks = Marks::default();
                for _ in 0..3 {
                    let revision = self.review.comments.revision;
                    marks = self.find_comments(&place, diff, made_on, file);
                    if self.review.comments.revision == revision {
                        break;
                    }
                }
                let marks = Arc::new(marks);
                let shown = Shown {
                    diff: diff.clone(),
                    made_on: made_on.clone(),
                    place,
                    revision: self.review.comments.revision,
                };
                self.review.comments.marks = Some((shown, marks.clone()));
                marks
            }
        };
        let ui = &mut self.review.comments;
        if let Some(row) = ui.reveal.as_ref().and_then(|(id, _)| marks.row_of(id)) {
            ui.looked_at = ui.reveal.take().map(|(id, _)| id);
            self.review
                .scroll
                .scroll_to_item(row, gpui::ScrollStrategy::Center);
        } else if let Some(answer) = answer {
            ui.reveal.take_if(|(_, asked_at)| answer > *asked_at);
        }
        marks
    }

    pub(in crate::ui) fn find_comments(
        &mut self,
        place: &str,
        diff: &diff::Diff,
        made_on: &MadeOn,
        file: Option<&str>,
    ) -> Marks {
        let mut marks = Marks::default();
        let Some(mut comments) = self.review.comments.all.get(place).cloned() else {
            return marks;
        };
        let changes = self.review_changes();
        // Staging moves a file's changes from one of its two diffs to the
        // other; its comments go with them.
        let other_side_left = |path: &str, staged: bool| {
            !changes.iter().any(|c| {
                c.path == path
                    && match staged {
                        true => c.has_staged(),
                        false => c.has_unstaged(),
                    }
            })
        };
        let mut places = Places::new(diff, file);
        for comment in &mut comments {
            let here = file.is_none_or(|file| file == comment.path)
                && match (&comment.view, made_on) {
                    (MadeOn::Changed { staged }, MadeOn::Changed { staged: shown }) => {
                        staged == shown || other_side_left(&comment.path, *staged)
                    }
                    (MadeOn::Commit { hash }, MadeOn::Commit { hash: shown }) => {
                        same_commit(hash, shown)
                    }
                    (MadeOn::Pull { .. }, MadeOn::Pull { .. }) => true,
                    (made, shown) => same_base(made, shown, comment.side),
                };
            if !here {
                continue;
            }
            match places.find(
                &comment.path,
                comment.side,
                comment.lines,
                &comment.code,
                comment.repeated,
            ) {
                Found::At {
                    lines,
                    rows,
                    repeated,
                } => {
                    comment.repeated = repeated;
                    comment.lines = lines;
                    comment.view = made_on.clone();
                    comment.outdated = false;
                    marks.add(&comment.id, &rows, comment.sent_at.is_some());
                }
                Found::Gone => comment.outdated = true,
                Found::Unknown => {}
            }
        }
        if self.review.comments.all.get(place) != Some(&comments) {
            self.change_comments(place, |all| *all = comments);
        }
        marks
    }

    /// Comments whose file has left the list its diff was opened from are on
    /// lines that are gone too.
    pub(in crate::ui) fn outdate_comments(&mut self, gone: impl Fn(&LineComment) -> bool) {
        let Some(place) = self.comment_place() else {
            return;
        };
        let lost = |c: &LineComment| !c.outdated && gone(c);
        if self.comments_here().iter().any(lost) {
            self.change_comments(&place, |all| {
                for comment in all.iter_mut().filter(|c| lost(c)) {
                    comment.outdated = true;
                }
            });
        }
    }

    /// The uncommitted files were read again.
    pub(super) fn check_changed_comments(&mut self) {
        let changes = self.review_changes();
        if changes.len() < MOST_CHANGES {
            self.outdate_comments(|c| {
                matches!(c.view, MadeOn::Changed { .. })
                    && !changes.iter().any(|change| change.path == c.path)
            });
        }
    }

    /// The branch's files were read again.
    pub(super) fn check_branch_comments(&mut self) {
        let Some(answer) = self.branch_answer().cloned() else {
            return;
        };
        if let Some(made_on) = branch::made_on(&answer)
            && !answer.truncated
        {
            self.outdate_comments(|c| {
                same_base(&c.view, &made_on, c.side)
                    && !answer.files.iter().any(|file| file.path == c.path)
            });
        }
    }

    /// The rows to light in `diff`: picked for a comment, being written
    /// about, or gone to from the list.
    pub(in crate::ui) fn lit_rows(&self, shown: &Arc<diff::Diff>) -> Lit {
        if let Some(rows) = self.picked_for_comment(shown) {
            return Lit {
                rows: Some(rows),
                id: None,
            };
        }
        match self.writing().map(|w| &w.about) {
            Some(About::New {
                diff, rows, lines, ..
            }) if Arc::ptr_eq(diff, shown) => Lit {
                rows: Some((rows.clone(), lines.side)),
                id: None,
            },
            _ => Lit {
                rows: None,
                id: self.review.comments.looked_at.clone(),
            },
        }
    }

    /// What the gutter of `from` does.
    pub(in crate::ui) fn comment_gutter(
        &self,
        from: &DiffSource,
        cx: &mut Context<Self>,
    ) -> OnTouch {
        let (workspace, from) = (cx.entity().downgrade(), from.clone());
        Rc::new(move |touch, at, window, cx| {
            let _ = workspace.update(cx, |this, cx| match touch {
                Touch::Begin { row, extend } => {
                    let about = this.writing().map(|w| &w.about);
                    let writing = about.is_some();
                    let anchor = match about {
                        _ if !extend => None,
                        Some(about) => about.anchor_in(&from, row),
                        None => this.picked_from(&from.diff),
                    };
                    if writing && anchor.is_none() && this.keep_writing(window, cx) {
                        return;
                    }
                    this.review.comments.looked_at = None;
                    this.press_comment_line(&from, row, anchor, cx);
                }
                Touch::Open(ids) => {
                    // Several on one line: each click opens the next.
                    let last = this.review.comments.looked_at.as_ref();
                    let next = ids
                        .iter()
                        .position(|id| Some(id) == last)
                        .map_or(0, |n| n + 1);
                    if let Some(id) = ids.get(next % ids.len().max(1)) {
                        this.open_comment(id, at, window, cx);
                    }
                }
            });
        })
    }

    // --- writing ---

    fn writing(&self) -> Option<&Writing> {
        self.review.comments.writing.get(&self.comment_place()?)
    }

    fn writing_mut(&mut self) -> Option<&mut Writing> {
        let place = self.comment_place()?;
        self.review.comments.writing.get_mut(&place)
    }

    /// The open editor, when its page is on screen.
    pub(super) fn comment_form(&self) -> Option<&CommentForm> {
        let shown = self.screen == Screen::Changes || self.shown_pull_request().is_some();
        (shown && !self.new_session)
            .then(|| self.writing())
            .flatten()
            .map(|writing| &writing.form)
    }

    pub(super) fn comment_form_mut(&mut self) -> Option<&mut CommentForm> {
        self.writing_mut().map(|writing| &mut writing.form)
    }

    /// Words that only this chat has are in an editor.
    pub(in crate::ui) fn half_written_comment(&self, cx: &App) -> bool {
        let mut writing = self.review.comments.writing.values();
        writing.any(|writing| writing.form.unsaved(cx))
    }

    /// Start on a comment on `comment`'s lines, in `session`'s review.
    #[cfg(test)]
    pub(in crate::ui) fn half_write_for_tests(
        &mut self,
        session: &str,
        comment: LineComment,
        words: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = Point::default();
        let form = CommentForm::open(at, comment.place(), Vec::new(), None, window, cx);
        form.write_for_tests(words, window, cx);
        let about = About::Saved(Box::new(comment));
        let writing = &mut self.review.comments.writing;
        writing.insert(session.into(), Writing { form, about });
    }

    /// Something else is to be written where the open editor is. When that
    /// would lose words it asks instead, and the answer is true.
    fn keep_writing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(form) = self.comment_form_mut().filter(|form| form.unsaved(cx)) else {
            return false;
        };
        form.ask(window, cx);
        cx.notify();
        true
    }

    /// Write a comment on `rows` of `from` on `side`, or make the one being
    /// written be about them.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui) fn write_comment(
        &mut self,
        from: &DiffSource,
        anchor: usize,
        rows: RangeInclusive<usize>,
        side: Side,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let taken = lines::take(&from.diff.rows, rows.clone(), side)
            .zip(from.path_at(*rows.start()))
            .zip(from.comments.clone());
        let (Some(((lines, path), made_on)), Some(key)) = (taken, self.comment_place()) else {
            return;
        };
        let place = notes::place(&path, side, lines.lines);
        let code = lines.code.clone();
        // The one being written keeps its words when the lines are of the
        // same file, also after that was read again.
        let extends = self.writing().is_some_and(|writing| {
            matches!(&writing.about, About::New { path: p, made_on: m, .. }
                if *p == path && same_view(m, &made_on))
        });
        if !extends && self.keep_writing(window, cx) {
            return;
        }
        let about = About::New {
            repeated: is_repeated(&from.diff, from.path.as_deref(), &path, &lines),
            diff: from.diff.clone(),
            anchor,
            rows,
            path,
            lines,
            made_on,
        };
        if extends && let Some(writing) = self.review.comments.writing.get_mut(&key) {
            writing.about = about;
            (writing.form.place, writing.form.code) = (place, code);
            writing.form.focus(window, cx);
        } else if notes::unsent(self.comments_here()) >= MAX_UNSENT {
            self.extras.notice = format!(
                "{MAX_UNSENT} comments are waiting to be sent, which is the most. Send or delete some first."
            );
        } else {
            let form = CommentForm::open(at, place, code, None, window, cx);
            let writing = Writing { form, about };
            self.review.comments.writing.insert(key, writing);
        }
        cx.notify();
    }

    /// Open comment `id` to change or delete it.
    pub(in crate::ui) fn open_comment(
        &mut self,
        id: &str,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.comments_here().iter().find(|c| c.id == id).cloned();
        let (Some(comment), Some(place)) = (found, self.comment_place()) else {
            return;
        };
        let already = self
            .writing()
            .is_some_and(|w| matches!(&w.about, About::Saved(open) if open.id == id));
        if self.keep_writing(window, cx) {
            // It is this one that is being changed: just go on.
            if already && let Some(form) = self.comment_form_mut() {
                form.go_on(window, cx);
            }
            return;
        }
        let form = CommentForm::open(
            at,
            comment.place(),
            comment.code.clone(),
            Some(comment.body.clone()),
            window,
            cx,
        );
        self.review.comments.looked_at = Some(comment.id.clone());
        let about = About::Saved(Box::new(comment));
        self.review
            .comments
            .writing
            .insert(place, Writing { form, about });
        cx.notify();
    }

    fn on_comment_form(&mut self, event: FormEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.comment_place() else {
            return;
        };
        let Some(mut writing) = self.review.comments.writing.remove(&place) else {
            return;
        };
        let Some(done) = writing.form.event(event, window, cx) else {
            self.review.comments.writing.insert(place, writing);
            return;
        };
        match (done, writing.about) {
            (
                FormDone::Saved(body),
                About::New {
                    path,
                    lines,
                    repeated,
                    made_on,
                    ..
                },
            ) => {
                let (now, count) = (now_ms(), self.review.comments.revision);
                let comment = LineComment {
                    id: format!("{now:x}-{count}"),
                    path,
                    side: lines.side,
                    lines: lines.lines,
                    code: lines.code,
                    view: made_on,
                    body,
                    sent_at: None,
                    posting: None,
                    outdated: false,
                    repeated,
                };
                self.change_comments(&place, |all| all.push(comment));
            }
            (FormDone::Saved(body), About::Saved(was)) => self.change_comments(&place, |all| {
                let at = all.iter().position(|c| c.id == was.id);
                if at.is_none() && was.body == body {
                    return;
                }
                // Rewritten here, deleted in another window: words win.
                let at = at.unwrap_or_else(|| {
                    all.push(*was);
                    all.len() - 1
                });
                let comment = &mut all[at];
                if comment.body != body {
                    // Rewritten, it has not been sent as it now reads.
                    comment.sent_at = None;
                    comment.posting = None;
                    comment.body = body;
                }
            }),
            (FormDone::Deleted, About::Saved(was)) => {
                self.change_comments(&place, |all| all.retain(|c| c.id != was.id));
            }
            (FormDone::Deleted | FormDone::Closed, _) => {}
        }
        // The field it leaves is gone: shortcuts need a focus to be heard.
        window.focus(&self.focus);
        cx.notify();
    }

    pub(in crate::ui) fn render_comment_editor(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let form = self.comment_form()?;
        Some(self.render_comment_form(form, Self::on_comment_form, cx))
    }

    // --- the list ---

    /// `files`, the panel beside the diff, with the comments under it.
    pub(super) fn with_comments(&self, files: Div, cx: &mut Context<Self>) -> Div {
        let comments = self.comments_here();
        if comments.is_empty() {
            return files;
        }
        let p = self.palette();
        let waiting = notes::unsent(comments);
        let sent = comments.len() - waiting;
        let to_agent = self.agent_takes_comments();
        let listed = comments.iter().map(Listed::of).collect();
        let title = div()
            .px_3()
            .pt_2()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(scale::CAPTION))
            .text_color(rgb(p.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Comments ({})", comments.len())),
            )
            .when(sent > 0, |d| {
                d.child(
                    self.small_action("review-comments-clear", "Clear sent", true)
                        .debug_selector(|| "review-comments-clear".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(place) = this.comment_place() {
                                this.change_comments(&place, |all| {
                                    all.retain(|c| c.sent_at.is_none())
                                });
                            }
                            cx.notify();
                        })),
                )
            });
        let act = self
            .button(
                "review-comments-send",
                match to_agent {
                    true => "Add to message",
                    false => "Copy",
                },
                waiting > 0,
            )
            .debug_selector(|| "review-comments-send".into())
            .when(waiting > 0, |d| {
                d.on_click(cx.listener(|this, _, window, cx| {
                    if this.agent_takes_comments() {
                        this.attach_comments(window, cx)
                    } else {
                        this.copy_comments(cx)
                    }
                }))
            });
        let card = chrome::card(p)
            .debug_selector(|| "review-comments".into())
            .flex_shrink_0()
            .max_h(gpui::relative(0.5))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1()
            .child(title)
            .child(self.render_comment_list(listed, Self::on_comment_list, cx))
            .child(div().p_2().flex_shrink_0().child(act));
        div()
            .h_full()
            .flex_shrink_0()
            .w(px(EXPLORER_WIDTH))
            .flex()
            .flex_col()
            .gap_3()
            .child(files.flex_1().min_h_0())
            .child(card)
    }

    fn on_comment_list(
        &mut self,
        touch: ListTouch,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match touch {
            ListTouch::Edit(id) => self.open_comment(&id, at, window, cx),
            ListTouch::Go(id) => {
                let found = self.comments_here().iter().find(|c| c.id == id).cloned();
                match found {
                    // It has no line to go to.
                    Some(comment) if comment.outdated => self.open_comment(&id, at, window, cx),
                    Some(comment) => self.go_to_comment(&comment, cx),
                    None => {}
                }
            }
        }
    }

    /// Show the diff `comment` was made on, at its line.
    fn go_to_comment(&mut self, comment: &LineComment, cx: &mut Context<Self>) {
        self.extras.diff_pick = None;
        self.extras.notice.clear();
        self.review.comments.looked_at = None;
        match &comment.view {
            // Its page has no way here.
            MadeOn::Pull { .. } => {}
            MadeOn::Branch { .. } => {
                self.set_review_mode(Mode::Branch, cx);
                self.show_branch_file(Some(&comment.path), cx);
            }
            MadeOn::Changed { staged } => {
                if self.review.mode != Mode::Files {
                    self.set_review_mode(Mode::Changed, cx);
                }
                let changes = self.review_changes();
                let change = changes.iter().find(|c| c.path == comment.path);
                if let Some(change) = change.cloned() {
                    let there = match staged {
                        true => change.has_staged(),
                        false => change.has_unstaged(),
                    };
                    self.show_diff(&change, there.then_some(*staged), cx);
                }
            }
            MadeOn::Commit { hash } => {
                self.set_review_mode(Mode::Commits, cx);
                self.show_commit(hash, cx);
            }
        }
        let shown = self.view.workspace.diff.status().map_or(0, |s| s.number);
        self.review.comments.reveal = Some((comment.id.clone(), shown));
        cx.notify();
    }

    // --- sending ---

    /// The session under review has a composer the comments can go to.
    fn agent_takes_comments(&self) -> bool {
        self.commented_session().is_some() && self.takes_quotes()
    }

    /// Attach every unsent comment to the session's next message, and show
    /// its chat.
    fn attach_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.comment_place() else {
            return;
        };
        // Another window may have sent some of them.
        self.sync_review_comments();
        let waiting = self.comments_here().iter().filter(|c| c.sent_at.is_none());
        let ids = waiting.map(|c| c.id.clone()).collect();
        self.unsent_mut().comments.insert(place, ids);
        self.show_screen(Screen::Conversation, window, cx);
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn copy_comments(&mut self, cx: &mut Context<Self>) {
        let waiting: Vec<LineComment> = self
            .comments_here()
            .iter()
            .filter(|c| c.sent_at.is_none())
            .cloned()
            .collect();
        let text = message::write(&waiting).trim_end().to_owned();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.extras.notice = format!("Copied {}.", counted(waiting.len()));
        cx.notify();
    }

    /// The comments `session`'s next message carries, in the order it does.
    pub(in crate::ui) fn draft_comments(&self, session: &str) -> Vec<LineComment> {
        let unsent = self.unsent();
        let Some(ids) = unsent.comments.get(session) else {
            return Vec::new();
        };
        let all = &self.review.comments.all;
        all.get(session)
            .into_iter()
            .flatten()
            .filter(|c| c.sent_at.is_none() && ids.contains(&c.id))
            .cloned()
            .collect()
    }

    /// The hub took the message that carried `sent`.
    pub(in crate::ui) fn comments_sent(&mut self, session: &str, sent: &[LineComment]) {
        if sent.is_empty() {
            return;
        }
        if let Some(ids) = self.unsent_mut().comments.get_mut(session) {
            ids.retain(|id| !sent.iter().any(|c| c.id == *id));
        }
        self.change_comments(session, |all| notes::mark_sent(all, sent, now_ms()));
    }

    /// The message that carried `sent` did not go, or was never read: they
    /// wait again, attached to the next one.
    pub(in crate::ui) fn comments_back(&mut self, session: &str, sent: &[LineComment]) {
        if sent.is_empty() {
            return;
        }
        self.change_comments(session, |all| notes::mark_unsent(all, sent));
        let mut unsent = self.unsent_mut();
        let ids = unsent.comments.entry(session.to_owned()).or_default();
        for comment in sent {
            if !ids.contains(&comment.id) {
                ids.push(comment.id.clone());
            }
        }
    }

    /// Queued messages that read `texts` were taken back before they were
    /// sent: the comments they carried wait again.
    pub(in crate::ui) fn comments_unqueued(&mut self, session: &str, texts: &[String]) {
        let mut carried: Vec<_> = texts
            .iter()
            .flat_map(|text| message::split(text).0)
            .collect();
        if carried.is_empty() {
            return;
        }
        self.change_comments(session, |all| {
            for comment in all.iter_mut().filter(|c| c.sent_at.is_some()) {
                if let Some(at) = carried.iter().position(|sent| message::is(sent, comment)) {
                    carried.swap_remove(at);
                    comment.sent_at = None;
                }
            }
        });
    }

    /// Take comments off `session`'s next message: one, or all of them. They
    /// stay in Changes.
    pub(super) fn detach_comments(&mut self, session: &str, one: Option<&str>) {
        if let Some(ids) = self.unsent_mut().comments.get_mut(session) {
            ids.retain(|id| one.is_some_and(|one| one != id));
        }
    }
}
