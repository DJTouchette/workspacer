//! Comments on a pull request's lines, posted with the user's review.
//!
//! The gutter, the editor, the list and the file they are kept in are the
//! ones Changes has ([`review::comments`]). They wait under the pull
//! request's address, so they are the same whichever page shows it.
use super::*;
use crate::ui::workspace::review::{
    comment_list::{ListTouch, Listed},
    gutter::Marks,
};
use wks_native::workspace::{
    line_comments::{LineComment, Posting, View as MadeOn, find::Found, find::Places},
    pr_review::PostedComment,
    pull_requests::Link,
};
use wks_native::{
    kernel::methods,
    workspace::pull_request_diff::{PrDiff, PrFile},
};

/// What the review card says of the waiting comments: how many go, or why
/// they cannot. Placing them searches the diff, so it is done once for each
/// state of what it depends on.
pub(super) struct Placed {
    of: PlacedOf,
    is: Result<usize, &'static str>,
}

#[derive(PartialEq)]
struct PlacedOf {
    url: String,
    commit: String,
    /// The comments' revision, and the answer they are placed in.
    revision: u64,
    diff: (u64, u64, bool),
    appearance: Appearance,
}

impl Workspace {
    /// The pull request whose page is on screen.
    pub(super) fn shown_pull_request(&self) -> Option<&Link> {
        match self.screen {
            Screen::PullRequests => self.reviews.selected.as_ref().map(|item| &item.link),
            Screen::PullRequest => self.selected_session()?.pull_request.as_ref(),
            _ => None,
        }
    }

    /// Where the comments of the pull request on screen are kept.
    pub(super) fn pull_request_comment_place(&self) -> Option<String> {
        self.shown_pull_request().map(|link| place(&link.url))
    }

    /// Whether lines of `link`'s diff take comments: the user can review it
    /// from here, and the hub posts them.
    pub(super) fn takes_line_comments(&self, link: &Link, diff: &PrDiff) -> bool {
        link.review
            && !link.ended()
            && diff.line_comments
            && self.view.may_call(methods::PR_SUBMIT_REVIEW)
            && self.shown_pull_request().is_some_and(|l| l.url == link.url)
    }

    /// The rows of one file's diff that are commented on.
    pub(super) fn pr_file_marks(&mut self, file: &PrFile, made_on: &MadeOn) -> Arc<Marks> {
        let Some(place) = self.pull_request_comment_place() else {
            return Arc::default();
        };
        let revision = self.review.comments.revision();
        let Some(patch) = self.pr_diff.patches.get(&file.key()) else {
            return Arc::default();
        };
        if let Some((_, marks)) = patch.marks.as_ref().filter(|(at, _)| *at == revision) {
            return marks.clone();
        }
        let diff = patch.diff.clone();
        let marks = Arc::new(self.find_comments(&place, &diff, made_on, Some(&file.path)));
        let revision = self.review.comments.revision();
        if let Some(patch) = self.pr_diff.patches.get_mut(&file.key()) {
            patch.marks = Some((revision, marks.clone()));
        }
        marks
    }

    /// The diff was read: look for every comment's lines in it, also in files
    /// that are closed.
    pub(super) fn check_pr_comments(&mut self, diff: &PrDiff, cx: &mut Context<Self>) {
        // Other colors parse the files again, so theirs are missing until then.
        let read = (self.view.workspace.pr_diff.answered, Some(self.appearance));
        if std::mem::replace(&mut self.pr_diff.checked, read) == read {
            return;
        }
        if !diff.truncated {
            let files: std::collections::HashSet<&str> =
                diff.files.iter().map(|file| file.path.as_str()).collect();
            self.outdate_comments(|comment| !files.contains(comment.path.as_str()));
        }
        let mut paths: Vec<String> = self
            .comments_here()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        paths.dedup();
        let made_on = made_on(diff);
        let twice = diff.listed_twice();
        for path in paths {
            let file = diff.files.iter().find(|file| file.path == path);
            if let Some(file) = file.filter(|_| !twice.contains(path.as_str())) {
                self.parse_pr_file(file, cx);
                self.pr_file_marks(file, &made_on);
            }
        }
    }

    /// [`Self::comments_to_post`] for the review card, which is drawn on every
    /// key.
    pub(super) fn placed_comments(
        &mut self,
        link: &Link,
        commit: &str,
    ) -> Result<usize, &'static str> {
        let slot = &self.view.workspace.pr_diff;
        let of = PlacedOf {
            url: link.url.clone(),
            commit: commit.to_owned(),
            revision: self.review.comments.revision(),
            diff: (slot.number, slot.answered, slot.loading),
            appearance: self.appearance,
        };
        if let Some(placed) = self.pr_diff.placed.as_ref().filter(|p| p.of == of) {
            return placed.is;
        }
        let is = self
            .comments_to_post(link, commit)
            .map(|(comments, _)| comments.len());
        self.pr_diff.placed = Some(Placed { of, is });
        is
    }

    /// The waiting comments as the hub takes them, placed in the diff of
    /// `commit`, and their ids; or why they cannot go.
    pub(super) fn comments_to_post(
        &self,
        link: &Link,
        commit: &str,
    ) -> Result<(Vec<PostedComment>, Vec<String>), &'static str> {
        let waiting: Vec<&LineComment> = self
            .review
            .comments
            .all
            .get(&place(&link.url))
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|c| !c.outdated)
            .collect();
        if waiting.is_empty() {
            return Ok(Default::default());
        }
        let (diff, loading, _) = self.pr_diff(link);
        let Some(diff) = diff.filter(|diff| !loading && diff.head.eq_ignore_ascii_case(commit))
        else {
            return Err(
                "Show the changes of this commit first, so your line comments can be placed.",
            );
        };
        if !diff.line_comments {
            return Err("This hub cannot post line comments. Update it, or delete them first.");
        }
        let mut posted = Vec::new();
        for comment in &waiting {
            let file = diff.files.iter().find(|file| file.path == comment.path);
            let patch = file.and_then(|file| self.pr_diff.patches.get(&file.key()));
            let (Some(file), Some(patch)) = (file, patch) else {
                return Err(
                    "The file of a line comment has no diff here. Delete the comment, or post it in the browser.",
                );
            };
            let found = Places::new(&patch.diff, Some(&comment.path)).find(
                &comment.path,
                comment.side,
                comment.lines,
                &comment.code,
                comment.repeated,
            );
            let Found::At { lines, rows, .. } = found else {
                return Err(
                    "A line comment is no longer in the diff. Look at your comments again.",
                );
            };
            let last = rows.last().map(|ix| &patch.diff.rows[*ix]);
            posted.push(PostedComment {
                path: comment.path.clone(),
                old_path: file.old_path.clone(),
                side: comment.side,
                lines,
                other_line: last
                    .filter(|row| row.kind == wks_native::conversation::diff::Kind::Context)
                    .and_then(|row| row.old),
                body: comment.body.clone(),
            });
        }
        Ok((posted, waiting.iter().map(|c| c.id.clone()).collect()))
    }

    /// They go out with the review `request`: kept before it is sent, so that
    /// a restart does not offer them again as if nothing had happened.
    pub(super) fn line_comments_sent(&mut self, url: &str, ids: &[String], request: &str) {
        if ids.is_empty() {
            return;
        }
        self.change_comments(&place(url), |all| {
            for (nth, id) in ids.iter().enumerate() {
                if let Some(comment) = all.iter_mut().find(|c| c.id == *id) {
                    comment.posting = Some(Posting {
                        request: request.to_owned(),
                        nth,
                    });
                }
            }
        });
    }

    /// A review whose comments may be on the pull request already.
    pub(super) fn unanswered_review(&self, url: &str) -> Option<String> {
        let comments = self.review.comments.all.get(&place(url))?;
        let posting = comments.iter().find_map(|c| c.posting.as_ref())?;
        Some(posting.request.clone())
    }

    /// The comment that was sent with `request` as its `nth`, by its place.
    pub(super) fn posted_nth(&self, url: &str, request: &str, nth: usize) -> Option<String> {
        let comments = self.review.comments.all.get(&place(url))?;
        let is = |c: &&LineComment| {
            let posting = c.posting.as_ref();
            posting.is_some_and(|p| p.request == request && p.nth == nth)
        };
        comments.iter().find(is).map(LineComment::place)
    }

    /// The first `there` comments of the review `request` are on the pull
    /// request now, and the others are not when `sure`. One rewritten
    /// meanwhile is not that one any more, so it stays.
    pub(super) fn line_comments_arrived(
        &mut self,
        url: &str,
        request: &str,
        there: usize,
        sure: bool,
    ) {
        let of = |c: &LineComment| {
            let posting = c.posting.as_ref();
            posting.filter(|p| p.request == request).map(|p| p.nth)
        };
        let comments = self.review.comments.all.get(&place(url));
        if !comments.is_some_and(|all| all.iter().any(|c| of(c).is_some())) {
            return;
        }
        self.change_comments(&place(url), |all| {
            all.retain(|c| of(c).is_none_or(|nth| nth >= there));
            for comment in all.iter_mut().filter(|c| sure && of(c).is_some()) {
                comment.posting = None;
            }
        });
    }

    /// The comments that go with the review, for its card.
    pub(super) fn render_waiting_line_comments(
        &self,
        link: &Link,
        placed: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let comments = self.review.comments.all.get(&place(&link.url))?;
        let lost = comments.iter().filter(|c| c.outdated).count();
        let listed: Vec<Listed> = comments.iter().map(Listed::of).collect();
        Some(
            div()
                .debug_selector(|| "pr-line-comments".into())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child(match comments.len() - lost {
                            0 => "No line comment goes with it.".to_owned(),
                            1 if !placed => "1 line comment waits here.".to_owned(),
                            n if !placed => format!("{n} line comments wait here."),
                            1 => "1 line comment goes with it.".to_owned(),
                            n => format!("{n} line comments go with it."),
                        }),
                )
                .when(lost > 0, |d| {
                    d.child(
                        chrome::notice_line(
                            "An outdated comment is not sent: its lines are no longer in the changes."
                                .to_owned(),
                            chrome::Tone::Warning,
                            p,
                        )
                        .debug_selector(|| "pr-line-comments-lost".into()),
                    )
                })
                .child(self.render_comment_list(
                    listed,
                    |this, touch, at, window, cx| {
                        let (ListTouch::Go(id) | ListTouch::Edit(id)) = touch;
                        this.open_comment(&id, at, window, cx);
                    },
                    cx,
                )),
        )
    }
}

fn place(url: &str) -> String {
    format!("pr:{url}")
}

pub(super) fn made_on(diff: &PrDiff) -> MadeOn {
    MadeOn::Pull {
        head: diff.head.clone(),
    }
}
