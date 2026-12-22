//! Link updates: what the hub tells a session about something it is linked
//! to (a pull request, a ticket) or asked for (a ticket change the user
//! decided on). Like a fleet wake, the text is a stored wire format every
//! client recognises and draws as a card, so its headers live in
//! `assets/link-update-messages.json` and its grammar is pinned by
//! `contracts/link-update-message-cases.json`:
//!
//! ```text
//! [pull request] Updates on owner/repo #7 https://… (3 new):
//!
//! - CI failed (event ci-failed)
//!   > build / linux https://…
//!
//! - Changes requested by lead (event changes-requested)
//!   > Every line of a review is quoted,
//!   > so its text can never look like any other part.
//!
//! - src/lib.rs:4 (thread T1)
//!   reviewer:
//!   > So is every line of a comment.
//!
//! What the agent should do.
//! ```
//!
//! An entry is a discussion (`(thread …)`) or something that happened
//! (`(event <kind>)`): its title says it in full, quoted lines add detail, and
//! the kind only picks a card's colour, so a client draws kinds it has never
//! heard of. A ticket's update is all events: a comment, a changed
//! description (its new text quoted), a status that went from one name to
//! another (both in the title).
//!
//! Comments, names and paths are other people's text. Anything that goes on
//! an unquoted line is flattened to one line first.
use serde_json::Value;
use std::sync::OnceLock;

/// A source of link updates: its key in the shared asset.
pub(crate) const PULL_REQUEST: &str = "pull-request";
pub(crate) const TICKET: &str = "ticket";
/// What the user decided about ticket changes the session proposed.
pub(crate) const TICKET_PROPOSAL: &str = "ticket-proposal";

fn assets() -> &'static Value {
    static ASSETS: OnceLock<Value> = OnceLock::new();
    ASSETS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../assets/link-update-messages.json")).unwrap()
    })
}

/// Whether `text` is one of the hub's own link updates, from any source.
pub(crate) fn is_link_update(text: &str) -> bool {
    assets()["headers"].as_object().is_some_and(|sources| {
        sources
            .values()
            .filter_map(Value::as_object)
            .flat_map(|headers| headers.values())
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

pub(crate) fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Provider text for a line that ends in `(thread …)` or `(event …)`: it
/// cannot bring such an ending of its own, which a message cut short right
/// after it would show.
fn titled(text: &str) -> String {
    let text = one_line(text);
    ["thread", "event"].iter().fold(text, |text, mark| {
        text.replace(&format!("({mark} "), &format!("[{mark} "))
    })
}

/// The first line: what changed, where it lives and how many are new.
/// `header` is one of the source's headers in the shared asset.
pub(crate) fn header(source: &str, header: &str, subject: &str, url: &str, count: usize) -> String {
    format!(
        "{}{} {} ({count} new):\n",
        assets()["headers"][source][header].as_str().unwrap(),
        one_line(subject),
        one_line(url)
    )
}

/// The line that starts one discussion.
pub(crate) fn entry(place: &str, thread: &str) -> String {
    format!("\n- {} (thread {})\n", titled(place), titled(thread))
}

/// The line that starts something that happened. `kind` is a fixed word of
/// this hub's; the title may name people or states.
pub(crate) fn event(title: &str, kind: &str) -> String {
    format!("\n- {} (event {kind})\n", titled(title))
}

/// Other people's text, every line of it quoted.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::new();
    for line in text.replace("\r\n", "\n").trim_end().split(breaks_line) {
        out.push_str(&format!("  > {line}\n"));
    }
    out
}

/// One comment: its author on an unquoted line, then every line of the body
/// quoted, so a body can neither start another comment nor end its own.
pub(crate) fn comment(author: &str, body: &str) -> String {
    let author = one_line(author);
    // An author's name must not read as a quoted line or a cut-off mark.
    let author = author.trim_start_matches(['>', '…', ' ']);
    let author = if author.is_empty() { "unknown" } else { author };
    format!("  {author}:\n{}", quote(body))
}

/// What the agent should do about it: the source's `tails` in the shared
/// asset, one after the other.
pub(crate) fn tail(source: &str, parts: &[&str]) -> String {
    let parts: Vec<&str> = parts
        .iter()
        .map(|part| assets()["tails"][source][part].as_str().unwrap())
        .collect();
    format!("\n{}", parts.join(" "))
}
