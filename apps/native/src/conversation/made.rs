//! What an agent made or touched, as the engine tells of it beside what was
//! said: a board it published, a pull request or ticket that was made or
//! attached, an agent it started. Each has a card in the chat.
//!
//! `contracts/schemas/chat-item.schema.json` describes the items. They say
//! what happened then; what changes later (whether a pull request is merged,
//! whether a board is still there) is asked when it is shown.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{presentation::head, transcript::Item};

/// Longest id or address kept. A cut one would name something else, so an item
/// with a longer one has no card.
const MAX_ID: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    /// Of the thing, not of the item.
    pub id: String,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    Board {
        title: String,
        summary: String,
        /// More than 1 when the agent changed a page it had published before.
        revision: u64,
    },
    PullRequest {
        /// `owner/name`
        repo: String,
        number: u64,
        title: String,
        url: String,
        /// Made here, and not only attached.
        created: bool,
    },
    Ticket {
        key: String,
        title: String,
        url: String,
    },
    /// Another Workspacer session; `id` is its id.
    Agent { label: String, provider: String },
}

/// Text of any shape that came: a later version may send another.
fn text(value: &Value, limit: usize) -> String {
    head(value.as_str().unwrap_or_default().trim(), limit)
}

/// What `link` opens, when that is `kind`.
fn target(link: &Value, kind: &str) -> Option<String> {
    let target = link["target"].as_str()?.trim();
    let fits = link["open"] == kind
        && !target.is_empty()
        && target.len() <= MAX_ID
        && !target.chars().any(char::is_control);
    fits.then(|| target.to_owned())
}

/// A web address, which is all a card hands to the browser.
fn web(link: &Value) -> Option<String> {
    target(link, "url").filter(|url| url.starts_with("https://") || url.starts_with("http://"))
}

impl Made {
    /// The card of `item`: `None` for what was said or done, for a pull
    /// request or ticket that was only mentioned, and for an item that does
    /// not say what to open.
    pub fn from_item(item: &Item) -> Option<Self> {
        let made = |id: String, what| Some(Self { id, what });
        let thing = || {
            let id = item.id.trim();
            (!id.is_empty() && id.len() <= MAX_ID).then(|| id.to_owned())
        };
        match item.kind.as_str() {
            "board" => made(
                target(&item.link, "board")?,
                What::Board {
                    title: text(&item.title, 180),
                    summary: head(item.summary.trim(), 400),
                    revision: item.revision.as_u64().unwrap_or(1),
                },
            ),
            "pull_request" => made(
                thing()?,
                What::PullRequest {
                    repo: text(&item.repo, 300),
                    number: item.number.as_u64()?,
                    title: text(&item.title, 300),
                    url: web(&item.link)?,
                    created: match item.action.as_str()? {
                        "created" => true,
                        "attached" => false,
                        _ => return None,
                    },
                },
            ),
            "ticket" if item.action == "attached" => made(
                thing()?,
                What::Ticket {
                    key: text(&item.key, 300),
                    title: text(&item.title, 300),
                    url: web(&item.link)?,
                },
            ),
            "agent" => made(
                target(&item.link, "session")?,
                What::Agent {
                    label: text(&item.label, 300),
                    provider: text(&item.provider, 64),
                },
            ),
            _ => None,
        }
    }

    /// The row's role, which also heads it where there are no cards.
    pub fn role(&self) -> &'static str {
        match &self.what {
            What::Board { .. } => "Board",
            What::PullRequest { .. } => "Pull request",
            What::Ticket { .. } => "Ticket",
            What::Agent { .. } => "Agent",
        }
    }

    /// Its name on the card.
    pub fn title(&self) -> String {
        let (title, other) = match &self.what {
            What::Board { title, .. } => (title, "Board".to_owned()),
            What::PullRequest {
                title,
                repo,
                number,
                ..
            } => (title, format!("{repo}#{number}")),
            What::Ticket { title, key, .. } => (title, key.clone()),
            What::Agent { label, .. } => (label, "Agent".to_owned()),
        };
        match title.as_str() {
            "" => other,
            title => title.to_owned(),
        }
    }

    /// What Copy takes, and what a search of the chat looks through.
    pub fn copy_text(&self) -> String {
        let title = self.title();
        match &self.what {
            What::Board { summary, .. } if !summary.is_empty() => format!("{title}\n{summary}"),
            What::Board { .. } | What::Agent { .. } => title,
            What::PullRequest {
                repo, number, url, ..
            } => match format!("{repo}#{number}") {
                short if short == title => format!("{title}\n{url}"),
                short => format!("{short} {title}\n{url}"),
            },
            What::Ticket { key, url, .. } if *key == title => format!("{title}\n{url}"),
            What::Ticket { key, url, .. } => format!("{key} {title}\n{url}"),
        }
    }

    /// Whether `later` tells of the same thing, so that one card says both: a
    /// pull request that was attached and then turned out to be made here.
    /// Each revision of a board is a page of its own.
    pub fn same_thing(&self, later: &Self) -> bool {
        !matches!(self.what, What::Board { .. })
            && std::mem::discriminant(&self.what) == std::mem::discriminant(&later.what)
            && self.id == later.id
    }

    /// Take what `later` says of the same thing: a title it knows, and that the
    /// pull request was made here, which an attachment does not undo.
    pub fn take(&mut self, later: Self) {
        match (&mut self.what, later.what) {
            (
                What::PullRequest { title, created, .. },
                What::PullRequest {
                    title: new,
                    created: made,
                    ..
                },
            ) => {
                *created |= made;
                if !new.is_empty() {
                    *title = new;
                }
            }
            (What::Ticket { title, .. }, What::Ticket { title: new, .. })
            | (What::Agent { label: title, .. }, What::Agent { label: new, .. })
                if !new.is_empty() =>
            {
                *title = new;
            }
            _ => {}
        }
    }

    pub fn bytes(&self) -> usize {
        self.id.len()
            + match &self.what {
                What::Board { title, summary, .. } => title.len() + summary.len(),
                What::PullRequest {
                    repo, title, url, ..
                } => repo.len() + title.len() + url.len(),
                What::Ticket { key, title, url } => key.len() + title.len() + url.len(),
                What::Agent { label, provider } => label.len() + provider.len(),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn made(item: Value) -> Option<Made> {
        Made::from_item(&serde_json::from_value(item).unwrap())
    }

    /// Every case of `contracts/schemas/chat-item-cases.json`.
    #[test]
    fn the_cases_have_the_cards_the_plan_gives_them() {
        let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        let mut carded = Vec::new();
        for case in cases["cases"].as_array().unwrap() {
            let card = made(case["item"].clone());
            if let Some(card) = card {
                let copied = card.copy_text();
                carded.push((case["name"].as_str().unwrap().to_owned(), copied));
            }
        }
        let wanted = [
            ("board", "Load test\np95 by route"),
            ("board, no more than it needs", "Load test"),
            (
                "pull_request",
                "o/r#12 Faster start\nhttps://github.com/o/r/pull/12",
            ),
            (
                "pull_request, no more than it needs",
                "o/r#12\nhttps://github.com/o/r/pull/12",
            ),
            (
                "ticket",
                "PROJ-7 Slow start\nhttps://acme.atlassian.net/browse/PROJ-7",
            ),
            (
                "ticket, no more than it needs",
                "PROJ-7\nhttps://acme.atlassian.net/browse/PROJ-7",
            ),
            ("agent", "Review"),
            ("agent, no more than it needs", "Review"),
        ];
        assert_eq!(
            carded,
            wanted.map(|(name, copied)| (name.to_owned(), copied.to_owned()))
        );
        for unknown in cases["unknown"].as_array().unwrap() {
            assert_eq!(made(unknown.clone()), None);
        }
    }

    #[test]
    fn what_was_only_mentioned_or_opens_nothing_has_no_card() {
        let item = |kind: &str, action: &str, url: &str| {
            json!({"kind": kind, "id": "x", "repo": "o/r", "number": 1, "key": "A-1",
                "action": action, "link": {"open": "url", "target": url}})
        };
        let web = "https://example.com/1";
        assert!(made(item("pull_request", "created", web)).is_some());
        assert!(made(item("ticket", "attached", web)).is_some());
        for (kind, action, url) in [
            ("pull_request", "mentioned", web),
            ("ticket", "mentioned", web),
            ("pull_request", "a later word", web),
            ("pull_request", "created", "file:///etc/passwd"),
            ("ticket", "attached", "javascript:alert(1)"),
            ("ticket", "attached", ""),
            ("file", "", web),
        ] {
            assert_eq!(made(item(kind, action, url)), None, "{kind} {action} {url}");
        }
        // Another shape than the schema's loses at most the card.
        for item in [
            json!({"kind": "board", "id": "b", "title": {"en": "T"}}),
            json!({"kind": "board", "id": "b", "link": "b"}),
            json!({"kind": "pull_request", "id": "x", "number": "12", "action": ["created"]}),
            json!({"kind": "agent", "id": "s", "link": {"open": "session", "target": 5}}),
        ] {
            assert_eq!(made(item.clone()), None, "{item}");
        }
    }
}
