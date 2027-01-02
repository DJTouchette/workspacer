//! Conversation replies read into the Conversation slice's slots.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{lenient, object};

use crate::conversation::state::{EarlierPart, EarlierParts, HistoryPart, HistoryRows};
use crate::conversation::transcript::Row;
use crate::requests::Reply;

/// `ConversationRequest::History` / `SubagentHistory`: `{rows, first_seq,
/// omitted}`; a row that is not a transcript row is skipped.
impl Reply for HistoryRows {
    fn parse(reply: &Value) -> Option<Self> {
        Some(HistoryRows {
            rows: reply["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| {
                    let row = serde_json::from_value::<Row>(value.clone()).ok()?;
                    let part = (value["continued"] == true)
                        .then(|| value["part"].as_u64())
                        .flatten();
                    Some(HistoryPart { row, part })
                })
                .collect(),
            first_seq: reply["first_seq"].as_u64().unwrap_or(0),
            omitted: reply["omitted"] == true,
        })
    }
}

/// `ConversationRequest::Earlier`: `{session_id, parts: [{session_id, rows,
/// omitted}]}`; a row that is not a transcript row is skipped.
impl Reply for EarlierParts {
    fn parse(reply: &Value) -> Option<Self> {
        Some(EarlierParts {
            session: reply["session_id"].as_str()?.to_owned(),
            parts: reply["parts"]
                .as_array()?
                .iter()
                .map(|part| EarlierPart {
                    session: part["session_id"].as_str().unwrap_or_default().to_owned(),
                    rows: part["rows"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|row| serde_json::from_value::<Row>(row.clone()).ok())
                        .collect(),
                    omitted: part["omitted"] == true,
                })
                .collect(),
        })
    }
}

/// What a conversation page says about itself beside its items: whose it is
/// (a subagent transcript names its session and agent), the `beforeSeq`
/// cursor it answers, and the first seq of the window it was cut from.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PageHeader {
    #[serde(default, deserialize_with = "lenient")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub before: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    pub window_first_seq: Option<u64>,
    /// The engine vouches that the session never wrote a transcript (see
    /// [`crate::conversation::transcript::Transcript::never_written`]).
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    pub never_written: bool,
    /// The session neither runs nor is in History any more.
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    pub deleted: bool,
}

impl PageHeader {
    pub fn parse(page: &Value) -> Self {
        object(page)
    }

    /// The page is `agent`'s transcript under `session`, or does not say.
    pub fn belongs_to(&self, session: &str, agent: &str) -> bool {
        self.session_id.as_deref().is_none_or(|id| id == session)
            && self.agent_id.as_deref().is_none_or(|id| id == agent)
    }
}
