//! Comments on lines of a diff (docs/branch-review.md, Part 2): what one
//! holds, which lines it can cover ([`lines`]), finding those again after the
//! diff was read again ([`find`]), the message they make ([`message`]) and
//! where unsent ones are kept ([`store`]).
//!
//! Nothing here knows who the comments are for: the page that shows a diff
//! decides whether they go to an agent.
pub mod find;
pub mod lines;
pub mod message;
pub mod store;

use serde::{Deserialize, Serialize};

/// The most comments that wait to be sent in one place.
pub const MAX_UNSENT: usize = 50;
/// The most characters in one comment.
pub const MAX_BODY: usize = 4_000;
/// Sent comments kept until they are cleared; past this the oldest go.
const MAX_SENT: usize = 200;

/// Which file of a diff a line is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The file before: removed lines.
    Old,
    /// The file after: added and unchanged lines.
    New,
}

/// The diff a comment was made on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum View {
    /// The work tree against `commit`, where it left `base`.
    Branch {
        /// The branch checked out; `None` when none was.
        head: Option<String>,
        /// `None` when only the commit the branch started from is known.
        base: Option<String>,
        commit: String,
    },
    /// What is not committed yet, or what is staged of it.
    Changed {
        staged: bool,
    },
    Commit {
        hash: String,
    },
    /// A pull request's changes, up to this commit.
    Pull {
        head: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineComment {
    pub id: String,
    pub path: String,
    pub side: Side,
    /// First and last line, as that side numbers them.
    pub lines: (u32, u32),
    /// The commented lines as shown, up to [`lines::MAX_CODE_LINES`].
    pub code: Vec<String>,
    pub view: View,
    pub body: String,
    /// When it went out (ms since the epoch); `None` while it waits.
    #[serde(default)]
    pub sent_at: Option<i64>,
    /// Its lines were not in the diff when that was last read.
    #[serde(default)]
    pub outdated: bool,
    /// The same text was on that side of the file more than once when its
    /// lines were last found, so text alone does not say which is meant.
    #[serde(default)]
    pub repeated: bool,
    /// The review of a pull request it was last sent with, until it is known
    /// whether that arrived. Kept with it, so a restart or another window does
    /// not offer it a second time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posting: Option<Posting>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posting {
    /// The id the review was sent under.
    pub request: String,
    /// Its place among that review's comments, from 0.
    pub nth: usize,
}

impl LineComment {
    /// `src/auth.rs:41-44 (removed lines)`.
    pub fn place(&self) -> String {
        place(&self.path, self.side, self.lines)
    }

    /// It can be kept and sent.
    fn valid(&self) -> bool {
        !self.id.is_empty()
            && !self.path.is_empty()
            && !self.code.is_empty()
            && self.lines.0 > 0
            && self.lines.0 <= self.lines.1
            && !self.body.trim().is_empty()
            && self.body.chars().count() <= MAX_BODY
    }
}

/// `41`, `41-44 (removed lines)`.
pub fn numbers(side: Side, (from, to): (u32, u32)) -> String {
    let mut text = from.to_string();
    if to != from {
        text.push_str(&format!("-{to}"));
    }
    text.push_str(match side {
        Side::New => "",
        Side::Old if to == from => " (removed line)",
        Side::Old => " (removed lines)",
    });
    text
}

pub fn place(path: &str, side: Side, lines: (u32, u32)) -> String {
    format!("{path}:{}", numbers(side, lines))
}

/// A comment as it is kept: no space around it or at the end of its lines.
/// `None` when nothing was written, or more than [`MAX_BODY`].
pub fn clean(body: &str) -> Option<String> {
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = body.trim().lines().map(str::trim_end).collect();
    let body = lines.join("\n");
    (!body.is_empty() && body.chars().count() <= MAX_BODY).then_some(body)
}

/// By file, then by line: how they are listed and sent.
pub fn sort(comments: &mut [LineComment]) {
    comments.sort_by(|a, b| {
        (&a.path, a.lines, a.side == Side::New).cmp(&(&b.path, b.lines, b.side == Side::New))
    });
}

pub fn unsent(comments: &[LineComment]) -> usize {
    comments.iter().filter(|c| c.sent_at.is_none()).count()
}

/// `sent` went out at `at`. One rewritten meanwhile has not been sent as it
/// now reads, so it still waits.
pub fn mark_sent(comments: &mut Vec<LineComment>, sent: &[LineComment], at: i64) {
    for comment in comments.iter_mut() {
        if sent
            .iter()
            .any(|s| s.id == comment.id && s.body == comment.body)
        {
            comment.sent_at = Some(at);
        }
    }
    let mut times: Vec<i64> = comments.iter().filter_map(|c| c.sent_at).collect();
    if times.len() > MAX_SENT {
        times.sort_unstable();
        let mut extra = times.len() - MAX_SENT;
        let newest = times[extra - 1];
        comments.retain(|c| {
            let go = extra > 0 && c.sent_at.is_some_and(|at| at <= newest);
            extra -= usize::from(go);
            !go
        });
    }
}

/// `back` did not go out after all, so they wait again: also one cleared
/// from the list since, but not one rewritten and sent on its own.
pub fn mark_unsent(comments: &mut Vec<LineComment>, back: &[LineComment]) {
    for back in back {
        match comments.iter_mut().find(|c| c.id == back.id) {
            Some(comment) if comment.body == back.body => comment.sent_at = None,
            Some(_) => {}
            None => comments.push(LineComment {
                sent_at: None,
                ..back.clone()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn comment(id: &str, path: &str, line: u32, body: &str) -> LineComment {
        LineComment {
            id: id.into(),
            path: path.into(),
            side: Side::New,
            lines: (line, line),
            code: vec!["code".into()],
            view: View::Changed { staged: false },
            body: body.into(),
            sent_at: None,
            posting: None,
            outdated: false,
            repeated: false,
        }
    }

    #[test]
    fn what_did_not_go_out_waits_again_unless_rewritten() {
        let first = comment("1", "a", 1, "one");
        let mut all = vec![first.clone(), comment("2", "a", 2, "two")];
        let went = all.clone();
        mark_sent(&mut all, &went, 7);
        all[1].body = "rewritten, and sent".into();
        let mut gone = comment("3", "a", 3, "cleared since");
        gone.sent_at = Some(7);
        let mut back = went;
        back.push(gone);
        mark_unsent(&mut all, &back);
        let sent: Vec<_> = all.iter().map(|c| c.sent_at).collect();
        assert_eq!(sent, [None, Some(7), None]);
        assert_eq!(all[2].body, "cleared since");
    }

    #[test]
    fn a_body_is_trimmed_and_refused_when_empty_or_too_long() {
        assert_eq!(clean(" a \r\n\r\n  b\t\n").as_deref(), Some("a\n\n  b"));
        assert_eq!(clean(" \n\t"), None);
        assert!(clean(&"é".repeat(MAX_BODY)).is_some());
        assert_eq!(clean(&"é".repeat(MAX_BODY + 1)), None);
    }

    #[test]
    fn they_are_ordered_by_file_then_line() {
        let mut all = vec![
            comment("1", "b.rs", 1, "x"),
            comment("2", "a.rs", 20, "x"),
            comment("3", "a.rs", 3, "x"),
        ];
        sort(&mut all);
        let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["3", "2", "1"]);
    }

    #[test]
    fn only_what_really_went_out_counts_as_sent() {
        let mut all = vec![comment("1", "a", 1, "one"), comment("2", "a", 2, "two")];
        let sent = all.clone();
        all[1].body = "rewritten".into();
        all.push(comment("3", "a", 3, "new"));
        mark_sent(&mut all, &sent, 7);
        assert_eq!(all[0].sent_at, Some(7));
        assert_eq!(unsent(&all), 2);
    }

    #[test]
    fn the_oldest_sent_ones_make_room() {
        let mut all: Vec<LineComment> = (0..MAX_SENT + 5)
            .map(|n| comment(&n.to_string(), "a", 1, "x"))
            .collect();
        for (n, comment) in all.iter_mut().enumerate() {
            comment.sent_at = Some(n as i64);
        }
        all.push(comment("waits", "a", 1, "x"));
        mark_sent(&mut all, &[], 0);
        assert_eq!(all.len(), MAX_SENT + 1);
        assert_eq!(all[0].id, "5");
        assert_eq!(unsent(&all), 1);
    }
}
