//! Text said in any session (`sessions.search`): what the `Ctrl+K` palette
//! lists under Messages.
use serde_json::Value;

use crate::requests::Reply;

/// Matches the palette asks for: a screenful, newest sessions first.
pub const SEARCH_LIMIT: u64 = 30;
/// Shorter queries are not sent: the hub answers them with nothing.
pub const MIN_QUERY_CHARS: usize = 2;

/// One place a query was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchHit {
    pub session_id: String,
    pub cwd: String,
    /// The hub's name for the session, when it has one.
    pub title: String,
    /// Who said it: `user`, `assistant`, `tool`, `result` or `command`.
    pub kind: String,
    /// The match with some text either side, on one line.
    pub snippet: String,
    /// When it was said, as the engine keeps it.
    pub timestamp: Option<String>,
}

impl SearchHit {
    /// The speaker, as a row's badge reads.
    pub fn speaker(&self) -> &'static str {
        match self.kind.as_str() {
            "user" => "You",
            "assistant" => "Agent",
            "tool" => "Tool call",
            "result" => "Tool output",
            "command" => "Command",
            _ => "Message",
        }
    }
}

/// A `sessions.search` reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    /// The query the hub answered (trimmed).
    pub query: String,
    pub hits: Vec<SearchHit>,
}

impl Reply for SearchResults {
    fn parse(reply: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        Some(Self {
            query: text(&reply["query"]),
            hits: reply["results"]
                .as_array()?
                .iter()
                .filter_map(|hit| {
                    let session_id = hit["session_id"].as_str().filter(|s| !s.is_empty())?;
                    Some(SearchHit {
                        session_id: session_id.to_owned(),
                        cwd: text(&hit["cwd"]),
                        title: text(&hit["title"]),
                        kind: text(&hit["kind"]),
                        snippet: text(&hit["snippet"]),
                        timestamp: hit["timestamp"].as_str().map(str::to_owned),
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
}
