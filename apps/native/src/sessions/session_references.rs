//! What a session is about: the tickets, pull requests and links attached to
//! it (the hub's `references` on a session row). A session may carry several.
//!
//! Native attaches a ticket when it is sent to an agent or picked from the
//! composer's `#` menu; Session details lists them and attaches or removes
//! one by hand; an agent attaches its own with the MCP tool
//! `attach_reference`.
use serde_json::{Value, json};

/// References one session may carry (the hub's bound).
pub const MAX: usize = 50;
/// Tickets of one session whose changes its agent is told (the hub's bound).
pub const MAX_NOTIFYING: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ticket,
    PullRequest,
    Link,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Ticket => "ticket",
            Self::PullRequest => "pullRequest",
            Self::Link => "link",
        }
    }

    fn parse(wire: &str) -> Option<Self> {
        Some(match wire {
            "ticket" => Self::Ticket,
            "pullRequest" => Self::PullRequest,
            "link" => Self::Link,
            _ => return None,
        })
    }

    /// How a row labels the kind.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ticket => "Ticket",
            Self::PullRequest => "Pull request",
            Self::Link => "Link",
        }
    }
}

/// Whether the agent hears what others change on a ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updates {
    On,
    /// By the user, or because the agent attached it itself.
    Muted,
    /// Wanted, but [`MAX_NOTIFYING`] tickets before it already report.
    Limit,
}

impl Updates {
    fn parse(wire: &str) -> Option<Self> {
        Some(match wire {
            "on" => Self::On,
            "muted" => Self::Muted,
            "limit" => Self::Limit,
            _ => return None,
        })
    }

    /// One short phrase for a row or a tooltip.
    pub fn label(self) -> &'static str {
        match self {
            Self::On => "agent gets updates",
            Self::Muted => "updates muted",
            Self::Limit => "no updates: over the limit",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionReference {
    pub kind: Kind,
    /// How it is written: `PROJ-7`, `#12`, `owner/repo#12`, or a link's URL.
    pub key: String,
    pub url: Option<String>,
    pub title: Option<String>,
    /// The agent attached it (it may also remove it); else a person did.
    pub by_agent: bool,
    /// `None` for what the hub does not watch: anything but a ticket on a tracker.
    pub updates: Option<Updates>,
}

fn text(value: &Value, key: &str, limit: usize) -> Option<String> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty()).then(|| crate::conversation::presentation::head(text, limit))
}

impl SessionReference {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            kind: Kind::parse(value["kind"].as_str()?)?,
            key: text(value, "key", 2048)?,
            url: text(value, "url", 2048),
            title: text(value, "title", 300),
            by_agent: value["source"] == "agent",
            updates: value["updates"].as_str().and_then(Updates::parse),
        })
    }

    /// A session row's `references`, bounded; entries that do not parse are
    /// left out.
    pub fn parse_list(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX)
            .filter_map(Self::parse)
            .collect()
    }

    /// The short text a chip shows: the key, or a link's host.
    pub fn short(&self) -> String {
        if self.kind == Kind::Link
            && let Some(host) = url::Url::parse(&self.key)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
        {
            return host;
        }
        self.key.clone()
    }
}

/// What to attach, as `sessions.attachReference` takes it. The hub infers
/// the kind, and the key from a URL, when they are absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attach {
    pub kind: Option<Kind>,
    pub key: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
}

impl Attach {
    /// What a person typed: a URL, or a key such as `PROJ-7` or `#12`.
    pub fn typed(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let url = text.starts_with("http://") || text.starts_with("https://");
        Some(Self {
            key: (!url).then(|| text.to_owned()),
            url: url.then(|| text.to_owned()),
            ..Self::default()
        })
    }

    pub fn params(&self, session: &str) -> Value {
        let mut params = self.fields();
        params["sessionId"] = json!(session);
        params
    }

    /// What names the reference: an entry of a launch's `references`.
    pub fn fields(&self) -> Value {
        let mut params = json!({});
        if let Some(kind) = self.kind {
            params["kind"] = json!(kind.wire());
        }
        for (key, value) in [
            ("key", &self.key),
            ("url", &self.url),
            ("title", &self.title),
        ] {
            if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                params[key] = json!(value);
            }
        }
        params
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_parse_and_bad_entries_are_dropped() {
        let list = SessionReference::parse_list(&json!([
            {"kind":"ticket","key":"PROJ-7","title":"Fix login","source":"user","addedAt":1,"updates":"on"},
            {"kind":"pullRequest","key":"o/r#9","url":"https://github.com/o/r/pull/9","source":"agent"},
            {"kind":"link","key":"https://docs.example.com/a","url":"https://docs.example.com/a"},
            {"kind":"bogus","key":"x"},
            {"kind":"ticket","key":"  "},
        ]));
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].title.as_deref(), Some("Fix login"));
        assert!(!list[0].by_agent && list[1].by_agent);
        assert_eq!(list[0].updates, Some(Updates::On));
        assert_eq!(list[1].updates, None);
        assert_eq!(list[1].short(), "o/r#9");
        assert_eq!(list[2].short(), "docs.example.com");
        assert!(SessionReference::parse_list(&json!(null)).is_empty());
    }

    #[test]
    fn typed_text_is_a_url_or_a_key() {
        let url = Attach::typed(" https://x.test/browse/P-1 ").unwrap();
        assert_eq!(
            url.params("s"),
            json!({"sessionId":"s","url":"https://x.test/browse/P-1"})
        );
        let key = Attach::typed("#12").unwrap();
        assert_eq!(key.params("s"), json!({"sessionId":"s","key":"#12"}));
        assert!(Attach::typed("  ").is_none());
        let full = Attach {
            kind: Some(Kind::Ticket),
            key: Some("PROJ-7".into()),
            url: None,
            title: Some("Fix login".into()),
        };
        assert_eq!(
            full.params("s"),
            json!({"sessionId":"s","kind":"ticket","key":"PROJ-7","title":"Fix login"})
        );
    }
}
