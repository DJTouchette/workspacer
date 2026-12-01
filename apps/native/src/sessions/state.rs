//! The Sessions slice of the published view: the live roster, the
//! selection, sends in flight, receipts, the hub's shared open/unseen/archive
//! sets and each session's shell.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use serde_json::Value;

use crate::controller::Action;
use crate::kernel::{AgentId, SessionId};
use crate::sessions::{session::Session, terminal};

#[derive(Clone, Debug, Default)]
pub struct SessionsState {
    pub roster: Arc<Vec<Session>>,
    pub selected: Option<SessionId>,
    /// The roster is being (re-)read.
    pub loading: bool,
    pub pending_messages: Vec<PendingMessage>,
    pub receipt: Option<ActionReceipt>,
    /// When set, the conversation shows this subagent, not the selected
    /// session; the parent stays `selected`.
    pub child: Option<ChildTarget>,
    /// The hub's shared archived-session document (newest version seen), or
    /// `None` while unknown or when this hub predates shared archives.
    pub archive: Option<Arc<Value>>,
    /// Last 128 completed archive/restore requests.
    pub archive_receipts: VecDeque<ArchiveReceipt>,
    /// The hub's shared open-session document (`sessionOpen.get`, newest
    /// version seen): `{version, open: {sessionId: sinceMs}}`. A stopped
    /// session listed here is Paused. `None` until a read succeeds, and for
    /// hubs that predate the shared open set (then nothing reads as Paused).
    pub open: Option<Arc<Value>>,
    /// The hub's shared finished-turn document (`sessionSeen.get`, newest
    /// version seen): `{version, unseen: {sessionId: finishedAtMs}}`. `None`
    /// until a read succeeds, and for hubs that predate it (then no session
    /// reads as finished-unseen).
    pub unseen: Option<Arc<Value>>,
    /// Each agent's shell, by agent session id. Shell sessions themselves
    /// never appear in `roster`.
    pub terminals: BTreeMap<SessionId, terminal::Terminal>,
    /// Shell output waiting for the window (shared, not snapshotted).
    pub terminal_feed: Arc<terminal::Feed>,
}

/// A provider-native subagent of a session (Claude's Task/Agent children).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildTarget {
    pub parent: SessionId,
    pub agent: AgentId,
}

#[derive(Clone, Debug)]
pub struct ActionReceipt {
    pub number: u64,
    pub session: SessionId,
    pub action: Action,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PendingMessage {
    pub number: u64,
    pub session: SessionId,
    pub text: String,
    /// Sent while the agent was busy: read inside the running turn, not
    /// held for its end.
    pub steered: bool,
    /// Sent with `delivery: "now"`.
    pub now: bool,
    /// The daemon itself reported holding it until the turn ends (a
    /// provider that cannot steer).
    pub queued: bool,
    pub accepted: bool,
    /// The uuid the hub stamped on it (`messageUuid`, Claude stream).
    pub uuid: Option<String>,
    pub before: Option<crate::conversation::reading::Anchor>,
}

/// A completed archive/restore, including failures, so the UI can settle the
/// exact change it optimistically showed (not a later one for the session).
#[derive(Clone, Debug)]
pub struct ArchiveReceipt {
    pub number: u64,
    pub session: String,
    pub archived: bool,
    pub error: Option<String>,
}
