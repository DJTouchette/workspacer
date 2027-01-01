//! The engine saving the chats of earlier sessions from their transcripts
//! (`sessions.chatImport`, and `sessions.importChats` to look again now).

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatImport {
    /// More are being saved, or will be in a moment: worth another look.
    pub going: bool,
    /// The hub's own words for how far it is; empty when no session has a
    /// transcript to read.
    pub summary: String,
    /// The sessions whose transcript could not be read.
    pub failed: Vec<Failed>,
    /// Some transcripts are gone.
    pub gone: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failed {
    pub title: String,
    pub why: String,
}
