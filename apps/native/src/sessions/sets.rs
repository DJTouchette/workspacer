//! The hub's shared per-session sets, as typed read models: which sessions
//! are archived (`sessionArchive`), open on some sidebar (`sessionOpen`) and
//! ended a turn nobody has opened since (`sessionSeen`). Each is a versioned
//! document; [`crate::wire::dto::session_sets`] parses the wire shapes.
use std::collections::BTreeMap;

use crate::kernel::SessionId;

/// `sessionArchive`: the sessions hidden from the sidebar, with when.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveSet {
    pub version: i64,
    /// Archived session → archivedAt (ms).
    pub archived: BTreeMap<SessionId, i64>,
}

impl ArchiveSet {
    /// Whether this set hides `session`.
    pub fn contains(&self, session: &str) -> bool {
        self.archived.contains_key(session)
    }
}

/// `sessionOpen`: sessions open on a sidebar, the ones among them ended on
/// purpose, and the hub's cleanup prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenSet {
    pub version: i64,
    /// Open session → since (ms).
    pub open: BTreeMap<SessionId, i64>,
    /// Open sessions marked ended → endedAt (ms).
    pub ended: BTreeMap<SessionId, i64>,
    /// How many ended sessions sit on the sidebar, when the hub suggests
    /// tidying them; `None` for no prompt (or an older hub).
    pub cleanup_suggested: Option<u64>,
}

impl OpenSet {
    /// Whether `session` stopped while open without ending on purpose: it is
    /// open and not marked ended. Such a stopped session is Paused; an open
    /// one marked ended still sits on the sidebar as Ended.
    pub fn paused(&self, session: &str) -> bool {
        self.open.contains_key(session) && !self.ended.contains_key(session)
    }
}

/// `sessionSeen`: sessions that ended a turn nobody has opened since.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnseenSet {
    pub version: i64,
    /// Session → finishedAt (ms).
    pub unseen: BTreeMap<SessionId, i64>,
}

impl UnseenSet {
    /// When `session` ended a turn nobody has opened since.
    pub fn since(&self, session: &str) -> Option<i64> {
        self.unseen.get(session).copied()
    }
}
