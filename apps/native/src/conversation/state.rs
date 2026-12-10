//! The Conversation slice of the published view: the shown timeline and
//! whether it (or an earlier page) is being read.
use crate::conversation::transcript::{Row, Transcript};
use crate::requests::{ConversationRequest, Slot};

#[derive(Clone, Debug, Default)]
pub struct ConversationState {
    pub transcript: Transcript,
    /// The selected conversation is being read.
    pub loading: bool,
    /// An "earlier messages" page is in flight.
    pub loading_older: bool,
    /// The selected session's whole retained history, for its History page.
    pub history: Slot<HistoryRows, ConversationRequest>,
    /// A subagent's transcript; its request names the session and agent.
    pub subagent_history: Slot<HistoryRows, ConversationRequest>,
    /// The selected session's earlier parts: the sessions it continues in
    /// another provider, shown above its own timeline.
    pub earlier: Slot<EarlierParts, ConversationRequest>,
}

crate::typed_slots!(ConversationState {
    "history" => history,
    "subagent-history" => subagent_history,
    "earlier" => earlier,
});

/// The conversation a provider switch continued, oldest part first.
#[derive(Clone, Debug, Default)]
pub struct EarlierParts {
    /// The session whose earlier parts these are.
    pub session: String,
    pub parts: Vec<EarlierPart>,
}

/// One earlier session's rows (its newest, when `omitted`).
#[derive(Clone, Debug, Default)]
pub struct EarlierPart {
    pub session: String,
    pub rows: Vec<Row>,
    pub omitted: bool,
}

/// A conversation read once for a view: its rows, the first item's
/// sequence number (above 1 when earlier items were dropped) and whether
/// the engine trimmed earlier events.
#[derive(Clone, Debug, Default)]
pub struct HistoryRows {
    pub rows: Vec<HistoryPart>,
    pub first_seq: u64,
    pub omitted: bool,
}

/// One history row; a long message arrives as several literal parts.
#[derive(Clone, Debug)]
pub struct HistoryPart {
    pub row: Row,
    /// Which part of a long message this is (from 1), when it was split.
    pub part: Option<u64>,
}
