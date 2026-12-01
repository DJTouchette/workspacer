//! Conversation replies read into the Conversation slice's slots.
use serde_json::Value;

use crate::conversation::state::{HistoryPart, HistoryRows};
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
