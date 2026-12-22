//! Link updates: what the hub tells a session about something it is linked
//! to (a pull request; tickets next). Like a fleet wake, the text is a stored
//! wire format every client recognises and draws as a card, so its headers
//! live in `assets/link-update-messages.json` and its grammar is pinned by
//! `contracts/link-update-message-cases.json`:
//!
//! ```text
//! [pull request] New review comments on owner/repo #7 https://… (2 new):
//!
//! - src/lib.rs:4 (thread T1)
//!   reviewer:
//!   > Every line of a comment is quoted,
//!   > so its text can never look like any other part.
//!
//! What the agent should do.
//! ```
//!
//! Comments, author names and paths are other people's text. Anything that
//! goes on an unquoted line is flattened to one line first.
use serde_json::Value;
use std::sync::OnceLock;

/// A source of link updates: its key in the shared asset.
pub(crate) const PULL_REQUEST: &str = "pull-request";

fn assets() -> &'static Value {
    static ASSETS: OnceLock<Value> = OnceLock::new();
    ASSETS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../assets/link-update-messages.json")).unwrap()
    })
}

/// Whether `text` is one of the hub's own link updates, from any source.
pub(crate) fn is_link_update(text: &str) -> bool {
    assets()["headers"].as_object().is_some_and(|headers| {
        headers
            .values()
            .any(|h| text.starts_with(h.as_str().unwrap()))
    })
}

/// Characters some reader treats as the end of a line.
fn breaks_line(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first line: what changed, where it lives and how many are new.
pub(crate) fn header(source: &str, subject: &str, url: &str, count: usize) -> String {
    format!(
        "{}{} {} ({count} new):\n",
        assets()["headers"][source].as_str().unwrap(),
        one_line(subject),
        one_line(url)
    )
}

/// The line that starts one discussion.
pub(crate) fn entry(place: &str, thread: &str) -> String {
    format!("\n- {} (thread {})\n", one_line(place), one_line(thread))
}

/// One comment: its author on an unquoted line, then every line of the body
/// quoted, so a body can neither start another comment nor end its own.
pub(crate) fn comment(author: &str, body: &str) -> String {
    let author = one_line(author);
    // An author's name must not read as a quoted line or a cut-off mark.
    let author = author.trim_start_matches(['>', '…', ' ']);
    let author = if author.is_empty() { "unknown" } else { author };
    let mut out = format!("  {author}:\n");
    let body = body.replace("\r\n", "\n");
    for line in body.trim_end().split(breaks_line) {
        out.push_str(&format!("  > {line}\n"));
    }
    out
}

/// What the agent should do about it.
pub(crate) fn tail(source: &str) -> String {
    format!("\n{}", assets()["tails"][source].as_str().unwrap())
}
