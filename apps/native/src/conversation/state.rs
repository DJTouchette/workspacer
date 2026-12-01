//! The Conversation slice of the published view: the shown timeline and
//! whether it (or an earlier page) is being read.
use crate::conversation::transcript::Transcript;

#[derive(Clone, Debug, Default)]
pub struct ConversationState {
    pub transcript: Transcript,
    /// The selected conversation is being read.
    pub loading: bool,
    /// An "earlier messages" page is in flight.
    pub loading_older: bool,
}
