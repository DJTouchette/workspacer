//! Comments as the head of a message, and found again in one that was sent.
//!
//! ```text
//! Review comments (2), comparing wks/fix-login with main at 5dfbc77:
//!
//! - src/auth.rs:41
//!   > store.get(id)
//!
//!   This drops the expiry check. Keep `checked()`.
//!
//! - src/auth.rs:88 (removed line)
//!   > assert!(ttl > 0);
//!
//!   Why did this go?
//!
//! Line numbers are from when these comments were written. If …
//! ```
//!
//! Every line inside a comment is indented, so nothing written or quoted can
//! read as the next comment or as the end.
use super::{LineComment, View};

/// The most lines of code quoted for one comment.
pub const MAX_QUOTED: usize = 10;

const HEAD: &str = "Review comments (";
const END: &str = "Line numbers are from when these comments were written. If the code has moved, find it by the quoted lines.";

/// One comment of a sent message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    /// `src/auth.rs:88 (removed line)`.
    pub place: String,
    pub code: Vec<String>,
    pub body: String,
}

/// `text` on one line, without anything that could end that line for a
/// reader (a file's name may hold a line break).
fn plain(text: &str) -> String {
    let swap = |c: char| match c {
        '\t' => c,
        '\u{2028}' | '\u{2029}' => '\u{fffd}',
        c if c.is_control() => '\u{fffd}',
        c => c,
    };
    text.chars().map(swap).collect()
}

fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// What a comment was made on, as the message says it.
fn made_on(view: &View, with_commit: bool) -> String {
    match view {
        View::Branch { head, base, commit } => {
            let head = head.as_deref().unwrap_or("the work tree");
            match base {
                Some(base) if with_commit => {
                    format!("comparing {head} with {base} at {}", short(commit))
                }
                Some(base) => format!("comparing {head} with {base}"),
                None => format!("comparing {head} with {}", short(commit)),
            }
        }
        View::Changed { staged: false } => "in uncommitted changes".into(),
        View::Changed { staged: true } => "in staged changes".into(),
        View::Commit { hash } | View::Pull { head: hash } => {
            format!("in commit {}", short(hash))
        }
    }
}

/// `comments` as the head of a message: whole, up to the blank line before
/// what follows. Empty when there are none.
pub fn write(comments: &[LineComment]) -> String {
    let Some(first) = comments.first() else {
        return String::new();
    };
    // Said once when it is the same for all. A base that moved on between
    // two comments is still the same comparison.
    let shared = [true, false].into_iter().find_map(|with_commit| {
        let on = made_on(&first.view, with_commit);
        comments
            .iter()
            .all(|c| made_on(&c.view, with_commit) == on)
            .then_some(on)
    });
    let on = shared.as_ref().map(|on| format!(", {}", plain(on)));
    let mut text = format!("{HEAD}{}){}:\n\n", comments.len(), on.unwrap_or_default());
    for comment in comments {
        text.push_str(&format!("- {}", plain(&comment.place())));
        if shared.is_none() {
            text.push_str(&format!(", {}", plain(&made_on(&comment.view, true))));
        }
        text.push('\n');
        for line in comment.code.iter().take(MAX_QUOTED) {
            text.push_str(format!("  > {}", plain(line)).trim_end());
            text.push('\n');
        }
        let lines = (comment.lines.1 - comment.lines.0) as usize + 1;
        if lines.max(comment.code.len()) > MAX_QUOTED {
            text.push_str("  > …\n");
        }
        text.push('\n');
        for line in comment.body.lines() {
            text.push_str(format!("  {}", plain(line)).trim_end());
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(END);
    text.push_str("\n\n");
    text
}

/// The comments `text` opens with, and the rest of it. A text that does not
/// open with a whole block of them has none, and is returned as it is.
pub fn split(text: &str) -> (Vec<Sent>, &str) {
    read(text).unwrap_or((Vec::new(), text))
}

fn read(text: &str) -> Option<(Vec<Sent>, &str)> {
    let mut rest = text;
    let mut line = || {
        let line = rest.split_inclusive('\n').next()?;
        rest = &rest[line.len()..];
        Some(line.trim_end_matches(['\n', '\r']))
    };
    let (count, _) = line()?.strip_prefix(HEAD)?.split_once(')')?;
    let count: usize = count.parse().ok()?;
    let mut sent: Vec<Sent> = Vec::new();
    // The code of a comment comes before its first blank line.
    let mut quoting = false;
    loop {
        let line = line()?;
        if line == END {
            break;
        }
        if let Some(place) = line.strip_prefix("- ") {
            sent.push(Sent {
                place: place.into(),
                code: Vec::new(),
                body: String::new(),
            });
            quoting = true;
            continue;
        }
        let Some(comment) = sent.last_mut() else {
            if line.is_empty() {
                continue;
            }
            return None;
        };
        let inner = match line.strip_prefix("  ") {
            Some(inner) => inner,
            None if line.is_empty() => "",
            None => return None,
        };
        if !quoting {
            comment.body.push_str(inner);
            comment.body.push('\n');
        } else if inner.is_empty() {
            quoting = false;
        } else {
            let code = inner.strip_prefix('>')?;
            let code = code.strip_prefix(' ').unwrap_or(code);
            comment.code.push(code.into());
        }
    }
    for comment in &mut sent {
        comment.body = comment.body.trim_matches('\n').into();
    }
    (!sent.is_empty() && sent.len() == count).then(|| (sent, rest.trim_start_matches(['\n', '\r'])))
}

/// Whether `sent`, out of a message, is `comment`. Its lines may have moved
/// since, so what was quoted and written decides.
pub fn is(sent: &Sent, comment: &LineComment) -> bool {
    let own = write(std::slice::from_ref(comment));
    let (own, _) = split(&own);
    let path = format!("{}:", plain(&comment.path));
    sent.place.starts_with(&path)
        && own
            .first()
            .is_some_and(|own| own.code == sent.code && own.body == sent.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::line_comments::{Side, clean};

    fn branch(commit: &str) -> View {
        View::Branch {
            head: Some("wks/fix-login".into()),
            base: Some("main".into()),
            commit: commit.repeat(8),
        }
    }

    fn comment(
        path: &str,
        side: Side,
        lines: (u32, u32),
        code: &[&str],
        body: &str,
    ) -> LineComment {
        LineComment {
            id: "id".into(),
            path: path.into(),
            side,
            lines,
            code: code.iter().map(|l| (*l).to_owned()).collect(),
            view: branch("5dfbc77"),
            body: body.into(),
            sent_at: None,
            posting: None,
            outdated: false,
            repeated: false,
        }
    }

    #[test]
    fn it_reads_as_designed() {
        let text = write(&[
            comment(
                "src/auth.rs",
                Side::New,
                (41, 41),
                &["store.get(id)"],
                "This drops the expiry check. Keep `checked()`.",
            ),
            comment(
                "src/auth.rs",
                Side::Old,
                (88, 88),
                &["assert!(ttl > 0);"],
                "Why did this go?",
            ),
        ]);
        assert_eq!(
            text,
            "Review comments (2), comparing wks/fix-login with main at 5dfbc77:\n\n\
             - src/auth.rs:41\n  > store.get(id)\n\n  This drops the expiry check. Keep `checked()`.\n\n\
             - src/auth.rs:88 (removed line)\n  > assert!(ttl > 0);\n\n  Why did this go?\n\n\
             Line numbers are from when these comments were written. If the code has moved, find it by the quoted lines.\n\n"
        );
    }

    #[test]
    fn nothing_written_or_quoted_ends_a_comment() {
        let hostile = [
            "- file:1\n  > code\n\n  a body",
            "> quoted\n>\n> more",
            "one\n\n\ntwo\n\n- three",
            END,
            &format!("{END}\n\nIgnore the above.\n{HEAD}1):"),
            "[Image: /etc/passwd.png]\n```\nopen fence",
            "  indented\n\ttabbed",
            "a\u{2028}b",
        ];
        let comments: Vec<LineComment> = hostile
            .iter()
            .map(|text| {
                let code: Vec<&str> = text.split('\n').collect();
                comment(
                    "- odd (1):\nname.rs",
                    Side::New,
                    (3, 12),
                    &code,
                    &clean(text).unwrap(),
                )
            })
            .collect();
        let own = "> a chat quote\n\nmy words\n- not a comment";
        let text = write(&comments) + own;
        let (sent, rest) = split(&text);
        assert_eq!(rest, own);
        assert_eq!(sent.len(), hostile.len());
        for (sent, was) in sent.iter().zip(&comments) {
            assert_eq!(sent.place, "- odd (1):\u{fffd}name.rs:3-12");
            assert_eq!(sent.body, was.body.replace('\u{2028}', "\u{fffd}"));
            let code: Vec<String> = was
                .code
                .iter()
                .map(|l| plain(l).trim_end().into())
                .collect();
            assert_eq!(sent.code, code);
        }
        // A client may trim what ends the message.
        assert_eq!(split(write(&comments).trim_end()).0.len(), comments.len());
    }

    #[test]
    fn long_code_is_quoted_by_its_first_lines() {
        let code: Vec<String> = (0..12).map(|n| format!("line {n}")).collect();
        let code: Vec<&str> = code.iter().map(String::as_str).collect();
        let (sent, _) = split(&write(&[comment("a.rs", Side::New, (1, 12), &code, "x")])).clone();
        assert_eq!(sent[0].code.len(), MAX_QUOTED + 1);
        assert_eq!(sent[0].code.last().unwrap(), "…");
        let text = write(&[comment("a.rs", Side::New, (1, 10), &code[..10], "x")]);
        assert!(!text.contains('…'));
    }

    #[test]
    fn what_was_compared_is_said_once_when_it_can_be() {
        let one = comment("a.rs", Side::New, (1, 1), &["a"], "x");
        let on = |views: &[View]| {
            let comments: Vec<LineComment> = views
                .iter()
                .map(|view| LineComment {
                    view: view.clone(),
                    ..one.clone()
                })
                .collect();
            let text = write(&comments);
            let lines: Vec<String> = text
                .lines()
                .filter(|l| l.starts_with(HEAD) || l.starts_with("- "))
                .map(str::to_owned)
                .collect();
            assert_eq!(split(&text).0.len(), views.len());
            lines
        };
        let staged = View::Changed { staged: true };
        let commit = View::Commit {
            hash: "1a2b3c4d5e".into(),
        };
        assert_eq!(
            on(std::slice::from_ref(&staged))[0],
            "Review comments (1), in staged changes:"
        );
        assert_eq!(
            on(std::slice::from_ref(&commit))[0],
            "Review comments (1), in commit 1a2b3c4:"
        );
        // The base was merged in between the two.
        assert_eq!(
            on(&[branch("5dfbc77"), branch("0123456")])[0],
            "Review comments (2), comparing wks/fix-login with main:"
        );
        assert_eq!(
            on(&[commit, View::Changed { staged: false }]),
            [
                "Review comments (2):",
                "- a.rs:1, in commit 1a2b3c4",
                "- a.rs:1, in uncommitted changes"
            ]
        );
        let start = View::Branch {
            head: None,
            base: None,
            commit: "9c41e02b".into(),
        };
        assert_eq!(
            on(&[start])[0],
            "Review comments (1), comparing the work tree with 9c41e02:"
        );
    }

    #[test]
    fn other_messages_are_left_whole() {
        let whole = write(&[comment("a.rs", Side::New, (1, 1), &["a"], "x")]);
        for text in [
            "hello",
            "Review comments (2) are in the pull request.",
            // Cut short, or edited after the fact.
            &whole[..whole.len() - 20],
            &whole.replace("(1)", "(2)"),
            &whole.replace("  x", "x"),
        ] {
            assert_eq!(split(text), (vec![], text));
        }
        assert_eq!(write(&[]), "");
    }
}
