//! Finding words in one conversation (`sessions.find`): the engine looks
//! through all of it and names each match by its place, so the chat can read
//! back to one it has not loaded.
use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::Value;
use workspacer_kernel::search_text::{Words, fold};

use super::transcript::Row;
use crate::requests::Reply;
use crate::sessions::search::SearchHit;

/// Which row shows a match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The row of the item at this sequence (see [`super::transcript::Item::place`]).
    Place(u64),
    /// The row with this key: found among the rows held.
    Key(u64),
}

/// One place the words were found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// The session that holds it: the one shown, or an earlier part of its
    /// conversation.
    pub session: String,
    pub at: At,
    /// The message or tool call that says it (`sessions.find`).
    pub item: Option<u64>,
    /// Items from it to the end of that session, both counted.
    pub from_end: usize,
    /// Who said it (see [`SearchHit::kind`]).
    pub kind: String,
    /// The words with some text either side, on one line.
    pub snippet: String,
    pub timestamp: Option<String>,
}

impl Match {
    /// The same words in the same message, though places may have moved
    /// between two answers (a session that stopped, or started again).
    pub fn same(&self, other: &Self) -> bool {
        self.session == other.session
            && (&self.kind, &self.snippet, &self.timestamp)
                == (&other.kind, &other.snippet, &other.timestamp)
    }

    /// Whether the palette's `hit` is this match. An older hub does not name
    /// the message: then by its words, which both cut by the same rule. A row
    /// held (see [`Found::in_rows`]) is it if it was said then.
    fn is_hit(&self, hit: &SearchHit) -> bool {
        if let At::Key(_) = self.at {
            let then = self.timestamp.is_some() && self.timestamp == hit.timestamp;
            return then || self.snippet == hit.snippet;
        }
        if self.session == hit.session_id && self.item.is_some() && hit.item.is_some() {
            return self.item == hit.item;
        }
        self.says(hit)
    }

    fn says(&self, hit: &SearchHit) -> bool {
        self.session == hit.session_id
            && (&self.kind, &self.snippet, &self.timestamp)
                == (&hit.kind, &hit.snippet, &hit.timestamp)
    }
}

/// Everywhere a conversation says something, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The newest of these: a long list leaves the oldest out.
    pub matches: Vec<Match>,
    pub total: usize,
    /// Some of the conversation's start could not be looked through.
    pub older_omitted: bool,
}

impl Found {
    /// What the rows held say, for a hub that cannot look through the whole
    /// conversation and for a sub-agent's.
    pub fn in_rows(session: &str, rows: &VecDeque<Arc<Row>>, words: &Words) -> Self {
        let mut matches = Vec::new();
        for (ix, row) in rows.iter().enumerate() {
            // Reasoning is folded to one line, so its words are not on screen.
            if row.role == "Thinking" {
                continue;
            }
            let text = row.copy_text();
            if !words.all_in(&fold(&text)) {
                continue;
            }
            matches.push(Match {
                session: session.to_owned(),
                at: At::Key(row.key),
                item: row.place,
                from_end: rows.len() - ix,
                kind: String::new(),
                snippet: words.snippet(&text),
                timestamp: row.timestamp.clone(),
            });
        }
        Self {
            total: matches.len(),
            matches,
            older_omitted: false,
        }
    }

    /// Which match the palette's `hit` is.
    pub fn of_hit(&self, hit: &SearchHit) -> Option<usize> {
        let mut matches = self.matches.iter();
        // A row held begins at its item, and may show later ones too.
        let row = |m: &Match| matches!(m.at, At::Key(_)).then_some(m.item)?;
        match hit.item {
            Some(item) if matches.clone().any(|m| row(m).is_some()) => {
                matches.rposition(|m| row(m).is_some_and(|first| first <= item))
            }
            _ => matches.clone().rposition(|m| m.is_hit(hit)).or_else(|| {
                // It has another number since its chat was put in order.
                matches.rposition(|m| m.timestamp.is_some() && m.says(hit))
            }),
        }
    }

    /// What number `ix` of the list is, counted from the oldest of all.
    pub fn number(&self, ix: usize) -> usize {
        self.total - self.matches.len() + ix + 1
    }
}

/// `{found: [reply of each part, oldest part first]}`, as
/// [`super::requests::Request::Find`] gathers them.
impl Reply for Found {
    fn parse(reply: &Value) -> Option<Self> {
        let mut all = Self::default();
        for part in reply["found"].as_array()? {
            let session = part["session_id"].as_str().unwrap_or_default();
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            let matches = part["matches"].as_array()?.iter().filter_map(|found| {
                Some(Match {
                    session: session.to_owned(),
                    at: At::Place(found["row"].as_u64()?),
                    item: found["item"].as_u64(),
                    from_end: found["from_end"].as_u64()? as usize,
                    kind: text(&found["kind"]),
                    snippet: text(&found["snippet"]),
                    timestamp: found["timestamp"].as_str().map(str::to_owned),
                })
            });
            all.matches.extend(matches);
            all.total += part["total"].as_u64().unwrap_or(0) as usize;
            all.older_omitted |= part["older_omitted"] == true;
        }
        all.total = all.total.max(all.matches.len());
        Some(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parts_join_oldest_first_and_count_what_was_left_out() {
        let found = Found::parse(&json!({"found":[
            {"session_id":"old","total":1,"older_omitted":true,"matches":[
                {"item":3,"row":2,"from_end":9,"kind":"result","snippet":"a b"}]},
            {"session_id":"new","total":12,"matches":[
                {"item":7,"row":7,"from_end":1,"kind":"user","snippet":"b a","timestamp":"t"}]},
        ]}))
        .unwrap();
        assert_eq!((found.total, found.older_omitted), (13, true));
        assert_eq!(found.matches[0].at, At::Place(2));
        assert_eq!((found.number(0), found.number(1)), (12, 13));
        let hit = SearchHit {
            session_id: "new".into(),
            kind: "user".into(),
            snippet: "b a".into(),
            timestamp: Some("t".into()),
            ..Default::default()
        };
        assert!(found.matches[1].is_hit(&hit));
        assert!(!found.matches[0].is_hit(&hit));
        let named = |item| SearchHit {
            item: Some(item),
            ..hit.clone()
        };
        assert!(found.matches[1].is_hit(&named(7)));
        assert!(!found.matches[1].is_hit(&named(8)));
        assert_eq!(found.of_hit(&named(8)), Some(1), "it was said then");
        let later = SearchHit {
            timestamp: Some("later".into()),
            ..named(8)
        };
        assert_eq!(found.of_hit(&later), None);
        assert!(Found::parse(&json!({"found":[{"error":"x"}]})).is_none());
    }

    #[test]
    fn rows_held_match_in_any_word_order_and_skip_reasoning() {
        let row = |key, role: &str, text: &str| {
            Arc::new(Row {
                key,
                role: role.into(),
                text: text.into(),
                ..Default::default()
            })
        };
        let rows = VecDeque::from([
            row(4, "You", "Webhook must RETRY"),
            row(5, "Thinking", "retry webhook"),
            row(6, "Assistant", "retry only"),
        ]);
        let found = Found::in_rows("s", &rows, &Words::new("retry webhook"));
        assert_eq!(found.total, 1);
        assert_eq!(found.matches[0].at, At::Key(4));
        let hit = |snippet: &str| SearchHit {
            snippet: snippet.into(),
            ..Default::default()
        };
        assert!(found.matches[0].is_hit(&hit("Webhook must RETRY")));
        assert!(!found.matches[0].is_hit(&hit("retry the webhook")));
    }

    /// A subagent is told the same thing again and again.
    #[test]
    fn a_hit_is_the_row_of_its_message_and_not_another_with_its_words() {
        let row = |key: u64, place: u64| {
            Arc::new(Row {
                key,
                role: "You".into(),
                text: "retry the webhook".into(),
                place: Some(place),
                ..Default::default()
            })
        };
        let rows = VecDeque::from([row(1, 10), row(2, 11), row(3, 400)]);
        let found = Found::in_rows("s", &rows, &Words::new("retry webhook"));
        let hit = |item: u64| {
            found.of_hit(&SearchHit {
                item: Some(item),
                snippet: "retry the webhook".into(),
                ..Default::default()
            })
        };
        assert_eq!([10, 11, 400].map(hit), [Some(0), Some(1), Some(2)]);
        // Further back than the rows go.
        assert_eq!(hit(9), None);
    }
}
