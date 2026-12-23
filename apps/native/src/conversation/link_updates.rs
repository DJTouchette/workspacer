//! Link updates: messages the hub sends a session about something it is
//! linked to (a pull request, a ticket) or asked for (a ticket change the user
//! decided on). Like a fleet wake, one arrives
//! as an ordinary user message and is recognized from its text alone. The
//! grammar is pinned by `contracts/link-update-message-cases.json`; the hub's
//! `sessions/link_updates.rs` writes it and the phone pages read it too.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkSource {
    PullRequest,
    Ticket,
    /// The user's decision about a ticket change the session proposed.
    TicketProposal,
}

/// Each source's message headers (the hub's `link-update-messages.json`).
const HEADERS: [(LinkSource, &str); 4] = [
    (
        LinkSource::PullRequest,
        "[pull request] New review comments on ",
    ),
    (LinkSource::PullRequest, "[pull request] Updates on "),
    (LinkSource::Ticket, "[ticket] Updates on "),
    (
        LinkSource::TicketProposal,
        "[ticket proposal] The user decided on ",
    ),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkComment {
    /// Empty when the message does not say.
    pub author: String,
    pub body: String,
}

/// One discussion and what is new in it, or something that happened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkEntry {
    /// "path:line", a path, or "conversation"; an event's whole title.
    pub place: String,
    /// What kind of event it is ("merged", "ci-failed"). A newer hub may name
    /// kinds this client has not heard of. `None` for a discussion.
    pub event: Option<String>,
    /// An event's text is one of these without an author.
    pub comments: Vec<LinkComment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkUpdate {
    pub source: LinkSource,
    /// "owner/repo #7", or a ticket's "PROJ-7 Its title".
    pub subject: String,
    /// Always http(s).
    pub url: String,
    /// How many comments and events are new; more than `entries` holds when `truncated`.
    pub count: usize,
    pub truncated: bool,
    pub entries: Vec<LinkEntry>,
}

/// `<title> (event <kind>)` or `<place> (thread <id>)`, after the dash.
fn entry(line: &str) -> Option<LinkEntry> {
    let line = line.strip_suffix(')')?;
    let event = line.rsplit_once(" (event ").filter(|(_, kind)| {
        !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    });
    let (place, event) = match event {
        Some((title, kind)) => (title, Some(kind.to_owned())),
        None => (line.rsplit_once(" (thread ")?.0, None),
    };
    (!place.is_empty()).then(|| LinkEntry {
        place: place.into(),
        event,
        comments: vec![],
    })
}

/// The rest of the first line: `<subject> <url>[ (<n> new)]:`.
fn header(rest: &str) -> Option<(&str, &str, Option<usize>)> {
    let rest = rest.strip_suffix(':')?;
    let (rest, count) = match rest
        .strip_suffix(" new)")
        .and_then(|r| r.rsplit_once(" ("))
        .and_then(|(r, n)| Some((r, n.parse().ok()?)))
    {
        Some((rest, count)) => (rest, Some(count)),
        None => (rest, None),
    };
    let (subject, url) = rest.rsplit_once(' ')?;
    let web = ["https://", "http://"]
        .iter()
        .any(|scheme| url.strip_prefix(scheme).is_some_and(|r| !r.is_empty()));
    (!subject.is_empty() && web).then_some((subject, url, count))
}

/// Add one quoted line; `opened` when the line before it named an author.
fn quoted(entry: &mut LinkEntry, line: &str, opened: bool) {
    let line = line.strip_prefix(' ').unwrap_or(line);
    if let Some(comment) = entry.comments.last_mut() {
        if !opened {
            comment.body.push('\n');
        }
        comment.body.push_str(line);
        return;
    }
    // An event's text is nobody's comment. A discussion's without an author
    // line is the first release's format: the author led the quote. A second
    // comment looked like one more quoted line, and still does, so nothing
    // quoted is ever taken for a comment of its own.
    let (author, body) = match entry.event {
        Some(_) => ("", line),
        None => line.split_once(": ").unwrap_or(("", line)),
    };
    entry.comments.push(LinkComment {
        author: author.into(),
        body: body.into(),
    });
}

/// Whether a user turn opens as a link update, without reading the rest of
/// it: cheap enough to ask of every row.
pub fn is_link_update(text: &str) -> bool {
    let text = text.trim_start();
    HEADERS.iter().any(|(_, header)| text.starts_with(header))
}

/// Recognize a link update. `None` for anything malformed, except a last
/// line the text was cut in the middle of.
pub fn link_update(text: &str) -> Option<LinkUpdate> {
    let mut lines = text.trim().lines();
    let first = lines.next()?;
    let (source, rest) = HEADERS
        .iter()
        .find_map(|(source, header)| Some((*source, first.strip_prefix(header)?)))?;
    let (subject, url, count) = header(rest)?;
    let mut entries: Vec<LinkEntry> = vec![];
    // Cleared once something after the comments shows they are all here.
    let mut truncated = true;
    let mut opened = false;
    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        if line.trim_start().starts_with('…') {
            break;
        }
        if let Some(entry) = line.strip_prefix("- ").and_then(entry) {
            entries.push(entry);
            continue;
        }
        if let Some(entry) = entries.last_mut() {
            if let Some(line) = line.strip_prefix("  >") {
                quoted(entry, line, std::mem::take(&mut opened));
                continue;
            }
            if let Some(author) = line
                .strip_prefix("  ")
                .filter(|l| !l.starts_with(' '))
                .and_then(|l| l.strip_suffix(':'))
                .filter(|a| !a.is_empty())
            {
                entry.comments.push(LinkComment {
                    author: author.into(),
                    ..Default::default()
                });
                opened = true;
                continue;
            }
        }
        if !line.starts_with([' ', '-']) {
            truncated = false;
            break;
        }
        let next = lines.find(|l| !l.trim().is_empty());
        if next.is_some_and(|l| !l.trim_start().starts_with('…')) {
            return None;
        }
        break;
    }
    if truncated && let Some(entry) = entries.last_mut() {
        entry.comments.pop_if(|c| c.body.is_empty());
    }
    entries.retain(|e| e.event.is_some() || !e.comments.is_empty());
    let shown = entries
        .iter()
        .map(|e| match e.event {
            Some(_) => 1,
            None => e.comments.len(),
        })
        .sum();
    (shown > 0).then(|| LinkUpdate {
        source,
        subject: subject.into(),
        url: url.into(),
        count: count.unwrap_or(shown),
        truncated,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn wire(update: &LinkUpdate) -> Value {
        json!({
            "source": match update.source {
                LinkSource::PullRequest => "pull-request",
                LinkSource::Ticket => "ticket",
                LinkSource::TicketProposal => "ticket-proposal",
            },
            "subject": update.subject,
            "url": update.url,
            "count": update.count,
            "truncated": update.truncated,
            "entries": update.entries.iter().map(|e| json!({
                "place": e.place,
                "event": e.event,
                "comments": e.comments.iter()
                    .map(|c| json!({"author": c.author, "body": c.body}))
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }

    /// The strings the hub writes, and the damaged or older ones it does not,
    /// make the same card here as on the phone pages.
    #[test]
    fn every_contract_case_parses_to_its_card() {
        let contract: Value = serde_json::from_str(include_str!(
            "../../../../contracts/link-update-message-cases.json"
        ))
        .unwrap();
        let mut seen = 0;
        for (block, text) in [
            ("messages", "expected"),
            ("tickets", "expected"),
            ("decisions", "expected"),
            ("stored", "text"),
        ] {
            for case in contract[block].as_array().unwrap() {
                let card = link_update(case[text].as_str().unwrap());
                let got = card.as_ref().map_or(Value::Null, wire);
                assert_eq!(got, case["card"], "{}", case["name"]);
                seen += 1;
            }
        }
        assert!(seen >= 30);
    }

    #[test]
    fn the_headers_are_the_hubs() {
        let asset: Value = serde_json::from_str(include_str!(
            "../../../../services/hub-rs/assets/link-update-messages.json"
        ))
        .unwrap();
        let headers: Vec<&str> = asset["headers"]
            .as_object()
            .unwrap()
            .values()
            .flat_map(|source| source.as_object().unwrap().values())
            .map(|h| h.as_str().unwrap())
            .collect();
        assert_eq!(headers, HEADERS.map(|(_, h)| h));
    }

    /// Cutting a message anywhere still gives a card or a bubble, never a
    /// comment that was not there.
    #[test]
    fn a_message_cut_anywhere_invents_nothing() {
        let contract: Value = serde_json::from_str(include_str!(
            "../../../../contracts/link-update-message-cases.json"
        ))
        .unwrap();
        let written =
            ["messages", "tickets", "decisions"].map(|block| contract[block].as_array().unwrap());
        for case in written.into_iter().flatten() {
            let text = case["expected"].as_str().unwrap();
            let whole = link_update(text).unwrap();
            for (at, _) in text.char_indices() {
                let Some(cut) = link_update(&text[..at]) else {
                    continue;
                };
                assert_eq!(cut.url, whole.url);
                assert!(cut.entries.len() <= whole.entries.len());
                for (a, b) in cut.entries.iter().zip(&whole.entries) {
                    assert_eq!(a.place, b.place);
                    assert_eq!(a.event, b.event, "{}", case["name"]);
                    for (a, b) in a.comments.iter().zip(&b.comments) {
                        assert_eq!(a.author, b.author);
                        assert!(b.body.starts_with(a.body.as_str()), "{}", case["name"]);
                    }
                }
            }
        }
    }
}
