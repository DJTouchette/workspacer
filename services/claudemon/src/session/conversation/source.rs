//! Where a driver is in what its agent said, so that nothing an agent said
//! enters a saved chat twice, or never.
//!
//! An agent can outlive the engine. The next engine then hears it all again
//! (a shim's journal, a session file read from its start) and needs to: the
//! driver rebuilds its own state from it. But most of it is in the saved chat
//! already. So a driver works on a handle of its own and tells it what it is
//! taking in:
//!
//! ```ignore
//! let conv = conv.from_source(&session_id, &life);  // before the first record
//! loop {
//!     conv.begin(Step::Said);                       // a record the agent wrote
//!     apply_updates(&store, &conv, …);              // push as ever
//!     conv.end();
//! }
//! conv.begin(Step::Sent);                           // a message to the agent
//! apply_updates(&store, &conv, …UserText…);
//! conv.end();
//! ```
//!
//! What it pushes for a record or message this same life of the agent already
//! gave the chat is dropped; everything after is pushed as usual. The chat's
//! place in the source is saved in the same transaction as the items, and
//! never in the middle of a record.
//!
//! Rules for the caller:
//!
//! - `life` names one life of one source: the shim's directory for a process,
//!   the turn's for a process per turn, the path for a file. Another life than
//!   the saved one starts at zero, and everything of it is pushed.
//! - Records are counted, so a replay has to hand over the same ones in the
//!   same order, also those that mean nothing ([`agent_shim::journal_lines`]
//!   gives the lines a live driver read). One that pushes nothing is still
//!   announced.
//! - A record that is read later than it was made says when that was
//!   ([`ConversationStore::happened_at`]).
//! - Messages to the agent have a count of their own: nobody can know between
//!   which of its records one arrived.
//! - Once a replay is over, [`ConversationStore::caught_up`].
//! - Only the driver uses the handle. What others push meanwhile (a decision
//!   from a card, a notice) goes through theirs, and is not of the source.
//!
//! [`agent_shim::journal_lines`]: crate::agent_shim::journal_lines

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dashmap::DashMap;
use serde::{Deserialize, Serialize};

use super::{file, ConversationItem, ConversationStore, TailLog};

#[cfg(test)]
mod tests;

/// What a driver takes in as one: all of it is saved, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// One record of the agent's output.
    Said,
    /// One message sent to the agent, shown as the user's.
    Sent,
}

/// How much of its source a chat holds, saved with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Cursor {
    pub(super) life: String,
    /// The chat's last sequence when this life began.
    pub(super) from: u64,
    said: u64,
    sent: u64,
    /// How much of the provider's own files the chat holds (see
    /// [`super::file`]). Not of one life.
    #[serde(skip_serializing_if = "file::Place::is_none")]
    pub(super) files: file::Place,
    /// What waits for the end of a message ([`super::beside`]): nobody says it
    /// again. The writer puts it here, and an engine takes it from here again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) waiting: Vec<serde_json::Value>,
}

impl Cursor {
    pub(super) fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a cursor is plain data")
    }

    /// `None` for one this version cannot read: its life is then an unknown
    /// one.
    pub(super) fn from_json(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    /// Of no life yet, for a chat that holds its files up to `files`.
    pub(super) fn of_files(files: file::Place) -> Self {
        Self {
            files,
            ..Self::default()
        }
    }

    fn count(&mut self, step: Step) -> &mut u64 {
        match step {
            Step::Said => &mut self.said,
            Step::Sent => &mut self.sent,
        }
    }
}

impl TailLog {
    /// The last item of the turns that were over as the chat was brought in
    /// order with its files.
    fn settled_to(&self) -> u64 {
        let cursor = self.saved.as_ref().and_then(|saved| saved.cursor.as_ref());
        cursor.and_then(|cursor| cursor.files.at).unwrap_or(0)
    }
}

/// A driver's place in its source.
pub(super) struct Source {
    session_id: String,
    had_messages: bool,
    place: Mutex<Place>,
    logs: Arc<DashMap<String, TailLog>>,
}

struct Place {
    /// What was taken in by this driver.
    now: Cursor,
    /// What the chat held of this life when the driver began, while it is
    /// being replayed.
    saved: Option<Cursor>,
    step: Option<Step>,
    muted: bool,
    /// When it says the record being taken in happened.
    at: Option<String>,
    /// The conversation it heard last, which is a file of its own.
    conversation: Option<String>,
}

impl Source {
    fn place(&self) -> MutexGuard<'_, Place> {
        self.place.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A driver that went away in the middle of a record: its log is not to wait
/// for the rest.
impl Drop for Source {
    fn drop(&mut self) {
        // An engine that leaves its agents running hears the record again.
        if crate::agent_shim::detaching() {
            return;
        }
        let place = self.place.get_mut().unwrap_or_else(PoisonError::into_inner);
        if place.step.is_some() && !place.muted {
            if let Some(mut log) = self.logs.get_mut(&self.session_id) {
                if let Some(saved) = &mut log.saved {
                    saved.mid_record = false;
                }
            }
        }
    }
}

impl ConversationStore {
    /// The handle for the driver of `session_id`, whose agent's present life
    /// is `life`. See the module.
    pub fn from_source(&self, session_id: &str, life: &str) -> ConversationStore {
        let mut place = Place {
            now: Cursor {
                life: life.to_owned(),
                ..Cursor::default()
            },
            saved: None,
            step: None,
            muted: false,
            at: None,
            conversation: None,
        };
        let mut had_messages = false;
        if let Some(mut log) = self.logs.get_mut(session_id) {
            let log = &mut *log;
            had_messages = log.items.iter().any(|item| item.message_id().is_some());
            if let Some(saved) = &mut log.saved {
                match &saved.cursor {
                    Some(cursor) if cursor.life == life => {
                        place.now.from = cursor.from;
                        place.now.files = cursor.files.clone();
                        place.saved = Some(cursor.clone());
                        saved.life_from = cursor.from;
                        // The agent goes on with what it was saying.
                        log.sealed = false;
                        log.beside.replays(&log.items);
                    }
                    before => {
                        place.now.files =
                            before.as_ref().map(|b| b.files.clone()).unwrap_or_default();
                        place.now.from = log.seq;
                        saved.life_from = log.seq;
                        saved.messages_before_life = saved.messages;
                        saved.cursor = Some(place.now.clone());
                        saved.cursor_saved = false;
                    }
                }
                had_messages = saved.messages_before_life;
            }
        }
        Self {
            source: Some(Arc::new(Source {
                session_id: session_id.to_owned(),
                had_messages,
                place: Mutex::new(place),
                logs: self.logs.clone(),
            })),
            ..self.clone()
        }
    }

    /// Whether the chat already held something of this life.
    pub fn goes_on(&self) -> bool {
        let source = self.source.as_ref();
        source.is_some_and(|source| source.place().saved.is_some())
    }

    /// The chat holds this much of a life it never heard: it was read from the
    /// provider's own file. Before the first record.
    pub fn holds_already(&self, said: u64, sent: u64) {
        if let Some(source) = &self.source {
            let mut place = source.place();
            place.saved = Some(Cursor {
                said,
                sent,
                ..place.now.clone()
            });
        }
    }

    /// A handle that adds nothing to the chat of `session_id`: for telling the
    /// rest of the engine again what the chat holds already.
    pub fn silent(&self, session_id: &str) -> ConversationStore {
        let place = Place {
            now: Cursor::default(),
            saved: None,
            step: None,
            muted: true,
            at: None,
            conversation: None,
        };
        Self {
            source: Some(Arc::new(Source {
                session_id: session_id.to_owned(),
                had_messages: true,
                place: Mutex::new(place),
                logs: self.logs.clone(),
            })),
            ..self.clone()
        }
    }

    /// The life of an agent the chat last heard ([`Self::from_source`]), for
    /// a driver that can go on where it was.
    pub fn source_life(&self, session_id: &str) -> Option<String> {
        let log = self.logs.get(session_id)?;
        Some(log.saved.as_ref()?.cursor.as_ref()?.life.clone())
    }

    /// Whether the chat held anything the user or the agent said before this
    /// life of the agent. An agent that recites an earlier conversation
    /// (`session/load`) is only listened to when it did not.
    pub fn had_messages(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.had_messages)
    }

    /// Whether the chat has the record after the next `records` already.
    pub fn has_record(&self, records: usize) -> bool {
        self.source.as_ref().is_some_and(|source| {
            let place = source.place();
            let nth = place.now.said + records as u64;
            place.saved.as_ref().is_some_and(|saved| nth < saved.said)
        })
    }

    /// The driver starts taking in the next record or message.
    pub fn begin(&self, step: Step) {
        let Some(source) = &self.source else { return };
        let mut place = source.place();
        debug_assert!(place.step.is_none(), "one record at a time");
        place.step = Some(step);
        *place.now.count(step) += 1;
        let now = *place.now.count(step);
        place.muted = place
            .saved
            .as_mut()
            .is_some_and(|saved| now <= *saved.count(step));
        if !place.muted {
            if let Some(mut log) = self.logs.get_mut(&source.session_id) {
                if let Some(saved) = &mut log.saved {
                    saved.mid_record = true;
                }
            }
        }
    }

    /// The record being taken in says when it happened: what is pushed for it
    /// from here on carries that time, not the one it is read at.
    pub fn happened_at(&self, at: Option<String>) {
        if let Some(source) = &self.source {
            source.place().at = at;
        }
    }

    /// The record being taken in is of this conversation of the agent's, each
    /// of which has a file of its own.
    pub fn is_in(&self, conversation: &str) {
        if let Some(source) = &self.source {
            let mut place = source.place();
            if !place.muted && place.conversation.as_deref() != Some(conversation) {
                place.conversation = Some(conversation.to_owned());
                place.now.files.leaves_file();
            }
        }
    }

    /// The record being taken in is this one of the provider's own file, which
    /// need not be read up to there any more.
    pub fn heard(&self, record: &str) {
        if let Some(source) = &self.source {
            let mut place = source.place();
            if !place.muted {
                place.now.files.tip = Some(file::record_id(record));
                place.now.files.at = self.last_item(&source.session_id);
            }
        }
    }

    /// The chat of `session_id` may lack what its files say before this, which
    /// could not be read.
    pub fn lacks_some(&self, session_id: &str) {
        let Some(mut log) = self.logs.get_mut(session_id) else {
            return;
        };
        if let Some(saved) = &mut log.saved {
            saved.cursor.get_or_insert_default().files.lacks = true;
            saved.cursor_saved = false;
            self.save_soon(session_id, &mut log, None);
        }
    }

    /// Whether a call is without a result of which the chat was not brought in
    /// order with its files since: they may say what came of it.
    pub fn has_loose_ends(&self, session_id: &str) -> bool {
        let Some(log) = self.logs.get(session_id) else {
            return false;
        };
        let since = log.item_ids.partition_point(|id| *id <= log.settled_to());
        // By id those that were open then, and those since: a model may use an
        // id again in the next turn.
        let mut open = HashMap::<&str, (usize, usize)>::new();
        for (at, item) in log.items.iter().enumerate() {
            match item {
                ConversationItem::ToolUse { id, .. } => {
                    let (before, later) = open.entry(id).or_default();
                    *(if at < since { before } else { later }) += 1;
                }
                ConversationItem::ToolResult { tool_use_id, .. } => {
                    match open.entry(tool_use_id).or_default() {
                        // It may be of either.
                        (1.., 1..) => return true,
                        (before, 0) => *before = before.saturating_sub(1),
                        (0, later) => *later -= 1,
                    }
                }
                _ => {}
            }
        }
        open.values().any(|(_, later)| *later > 0)
    }

    /// Whether the chat has the user's message `text` since it was last brought
    /// in order with its files.
    pub fn has_sent(&self, session_id: &str, text: &str) -> bool {
        let Some(log) = self.logs.get(session_id) else {
            return false;
        };
        let since = log.item_ids.partition_point(|id| *id <= log.settled_to());
        log.items[since..].iter().any(|item| {
            matches!(item, ConversationItem::UserMessage { text: sent, .. } if sent.trim() == text.trim())
        })
    }

    /// The id of the last item of the chat's log.
    pub(super) fn last_item(&self, session_id: &str) -> Option<u64> {
        self.logs.get(session_id)?.item_ids.last().copied()
    }

    /// The chat of `session_id` was read from its provider's files up to
    /// `files`.
    pub(super) fn reads_files(&self, session_id: &str, files: &file::Place) {
        let source = self.source.as_ref();
        if let Some(source) = source.filter(|source| source.session_id == session_id) {
            source.place().now.files = files.clone();
        }
    }

    /// It took all of it in.
    pub fn end(&self) {
        let Some(source) = &self.source else { return };
        let mut place = source.place();
        place.at = None;
        if place.step.take().is_some() && !std::mem::take(&mut place.muted) {
            self.note_place(source, &place);
        }
    }

    /// `records` of the agent's output are left out of what is taken in.
    pub fn skip(&self, records: usize) {
        if let Some(source) = &self.source {
            let mut place = source.place();
            place.now.said += records as u64;
            self.note_place(source, &place);
        }
    }

    /// The replay is over: from here on everything is new.
    ///
    /// The counts go on from what was replayed, whatever was saved: a message
    /// saved but not sent when the engine died is on no journal, and one the
    /// journal lost (its disk was full) will be missing from the next replay
    /// too.
    pub fn caught_up(&self) {
        let Some(source) = &self.source else { return };
        {
            let mut place = source.place();
            if place.saved.take().is_some() {
                self.note_place(source, &place);
            }
        }
        self.all_heard_again(&source.session_id);
    }

    /// The log holds the source up to `place`.
    fn note_place(&self, source: &Source, place: &Place) {
        // Records of a replay beyond what was saved: the message count of the
        // chat is still ahead of the replay's.
        let mut now = place.now.clone();
        if let Some(saved) = &place.saved {
            now.said = now.said.max(saved.said);
            now.sent = now.sent.max(saved.sent);
        }
        let Some(mut log) = self.logs.get_mut(&source.session_id) else {
            return;
        };
        let Some(saved) = &mut log.saved else { return };
        saved.mid_record = false;
        saved.cursor = Some(now);
        saved.cursor_saved = false;
        self.save_soon(&source.session_id, &mut log, None);
    }

    /// When the record being taken in on this handle happened, if it says so.
    pub(super) fn said_at(&self) -> Option<String> {
        self.source.as_ref()?.place().at.clone()
    }

    /// Whether a push on this handle is of a record the chat already holds.
    pub(super) fn replays_what_is_saved(&self, session_id: &str) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.session_id == session_id && source.place().muted)
    }
}
