//! Text said in any session (`sessions.search`): what the `Ctrl+K` palette
//! lists under Messages.
use serde_json::Value;

use crate::kernel::Provider;
use crate::requests::Reply;
use crate::topology::federation;
use workspacer_kernel::linked::Reach;
use workspacer_kernel::search_text::Words;

/// Matches the palette asks for: a screenful, the best first.
pub const SEARCH_LIMIT: u64 = 30;

/// Whether `query` is sent. Of two characters that are not enough, such as
/// `#1`, the hub knows a ticket.
pub fn is_asked(query: &str) -> bool {
    query.chars().count() >= 2 || Words::new(query).is_enough()
}

/// One place a query was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchHit {
    /// As this client keys it: on a linked machine with that machine's name
    /// ([`federation::qualify`]).
    pub session_id: String,
    /// The subagent of that session whose chat says it, else empty.
    pub agent: String,
    pub cwd: String,
    /// The hub's name for the session, when it has one.
    pub title: String,
    /// Who the session is resumed with.
    pub provider: Provider,
    /// Who said it: `user`, `assistant`, `tool`, `result` or `command`.
    pub kind: String,
    /// The match with some text either side, on one line.
    pub snippet: String,
    /// When it was said, as the engine keeps it.
    pub timestamp: Option<String>,
    /// The message, as `sessions.find` names it; `None` from an older hub.
    pub item: Option<u64>,
    /// Its chat has more matches than are listed.
    pub more: bool,
}

impl SearchHit {
    /// The conversation it is in, as the chat pane names what it shows.
    pub fn chat(&self) -> String {
        chat_of(
            &self.session_id,
            Some(self.agent.as_str()).filter(|id| !id.is_empty()),
        )
    }

    /// The speaker, as a row's badge reads.
    pub fn speaker(&self) -> &'static str {
        match self.kind.as_str() {
            "user" => "You",
            "assistant" => "Agent",
            _ => "Message",
        }
    }
}

/// The name of a session's conversation, or of its subagent's.
pub fn chat_of(session: &str, agent: Option<&str>) -> String {
    match agent {
        Some(agent) => format!("{session}/{agent}"),
        None => session.to_owned(),
    }
}

/// A `sessions.search` reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    /// The query the hub answered (trimmed).
    pub query: String,
    pub hits: Vec<SearchHit>,
    /// What was not searched, for the reader.
    pub missing: Option<String>,
}

impl Reply for SearchResults {
    fn parse(reply: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        Some(Self {
            query: text(&reply["query"]),
            missing: Reach::of(reply).missing("searched"),
            hits: reply["results"]
                .as_array()?
                .iter()
                .filter_map(|hit| {
                    let session_id = hit["session_id"].as_str().filter(|s| !s.is_empty())?;
                    let host = hit["hub"].as_str().filter(|host| !host.is_empty());
                    let cwd = text(&hit["cwd"]);
                    let (session_id, cwd) = match host {
                        None => (session_id.to_owned(), cwd),
                        Some(host) if federation::peer_name(host) => {
                            let key = federation::qualify(host, session_id).to_string();
                            let cwd = federation::place(&key, &cwd);
                            (key, cwd)
                        }
                        Some(_) => return None,
                    };
                    Some(SearchHit {
                        session_id,
                        agent: text(&hit["agent_id"]),
                        cwd,
                        title: text(&hit["title"]),
                        provider: hit["provider"].as_str().map(Into::into).unwrap_or_default(),
                        kind: text(&hit["kind"]),
                        snippet: text(&hit["snippet"]),
                        timestamp: hit["timestamp"].as_str().map(str::to_owned),
                        item: hit["item"].as_u64(),
                        more: hit["more"] == true,
                    })
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_hits_and_skips_rows_without_a_session() {
        let parsed = SearchResults::parse(&json!({
            "query": "flaky",
            "results": [
                {"session_id":"s1","cwd":"/r","title":"Fix CI","kind":"user","snippet":"the flaky test"},
                {"cwd":"/r","kind":"user","snippet":"orphan"},
            ],
        }))
        .unwrap();
        assert_eq!(parsed.query, "flaky");
        assert_eq!(parsed.hits.len(), 1);
        assert_eq!(parsed.hits[0].speaker(), "You");
        assert_eq!(parsed.hits[0].title, "Fix CI");
        assert!(SearchResults::parse(&json!({"query":"x"})).is_none());
    }

    #[test]
    fn a_hit_on_a_linked_machine_is_keyed_to_it() {
        let parsed = SearchResults::parse(&json!({"query": "flaky", "results": [
            {"session_id":"s1","hub":"studio","cwd":"/r","snippet":"flaky","item":7,"agent_id":"kid"},
            {"session_id":"s1","hub":"not/a name","snippet":"flaky"},
        ], "machines": [{"hub":"barn","state":"off"}]}))
        .unwrap();
        let hit = &parsed.hits[0];
        assert_eq!(
            (hit.session_id.as_str(), hit.item),
            ("hub:studio/s1", Some(7))
        );
        assert_eq!(hit.chat(), "hub:studio/s1/kid");
        assert_eq!(hit.cwd, "hub:studio//r");
        assert_eq!(parsed.hits.len(), 1);
        assert!(parsed.missing.unwrap().contains("barn"));
    }
}
