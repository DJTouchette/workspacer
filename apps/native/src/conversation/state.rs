//! The Conversation slice of the published view: the shown timeline and
//! whether it (or an earlier page) is being read.
use crate::conversation::find::Found;
use crate::conversation::transcript::{Row, Transcript};
use crate::requests::{ConversationRequest, Slot};

#[derive(Clone, Debug, Default)]
pub struct ConversationState {
    pub transcript: Transcript,
    /// The selected conversation is being read.
    pub loading: bool,
    /// An "earlier messages" page is in flight.
    pub loading_older: bool,
    /// The message far up the conversation that was asked for last.
    pub read_back: Option<ReadBack>,
    /// The selected session's whole retained history, for its History page.
    pub history: Slot<HistoryRows, ConversationRequest>,
    /// A subagent's transcript; its request names the session and agent.
    pub subagent_history: Slot<HistoryRows, ConversationRequest>,
    /// The selected session's earlier parts: the sessions it continues in
    /// another provider, shown above its own timeline.
    pub earlier: Slot<EarlierParts, ConversationRequest>,
    /// Where the conversation says what was typed into its find bar.
    pub find: Slot<Found, ConversationRequest>,
}

crate::typed_slots!(ConversationState {
    "history" => history,
    "subagent-history" => subagent_history,
    "earlier" => earlier,
    "find" => find,
});

/// A read back to one item, as [`crate::controller::Command::LoadBack`] asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadBack {
    /// The item, by its sequence.
    pub place: u64,
    /// Items from it to the end of the conversation.
    pub from_end: usize,
    /// Counts up with each one asked for, so that a new try is told from the
    /// end of the last.
    pub number: u64,
    pub end: Option<ReadBackEnd>,
    /// Where the last page was read from: each one starts further back.
    pub(crate) from: Option<u64>,
    /// Pages in a row that brought nothing.
    pub(crate) stalls: u32,
    /// The newest page was read again, to page back from.
    pub(crate) restarted: bool,
}

/// How a read back came to an end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadBackEnd {
    /// The rows held go back to the item.
    Reached,
    /// It is further back than a transcript can hold.
    TooFar,
    /// A read failed.
    Failed,
}

impl ReadBack {
    pub fn new(number: u64, place: u64, from_end: usize) -> Self {
        Self {
            place,
            from_end,
            number,
            end: None,
            from: None,
            stalls: 0,
            restarted: false,
        }
    }
}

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
