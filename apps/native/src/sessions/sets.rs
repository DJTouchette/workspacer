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

/// A pinned lineage: where it sits among the pins, and when it was pinned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pin {
    /// Ascending: lower sits higher. `None` when the hub sent no integer.
    pub order: Option<i64>,
    pub at: i64,
}

/// A lineage set aside until `until` (ms), or until brought back by hand
/// (`None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Later {
    pub until: Option<i64>,
    pub at: i64,
}

/// Where the user's own decisions put a lineage, by precedence: Later
/// (unexpired) wins over Done, which wins over Pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Triage {
    Later(Later),
    /// Marked done at (ms).
    Done(i64),
    Pinned(Pin),
}

/// `sessionTriage`: the user's pins, Later and Done marks, keyed by lineage
/// root. Shared view state: it never starts, stops or changes a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriageSet {
    pub version: i64,
    pub pinned: BTreeMap<SessionId, Pin>,
    pub later: BTreeMap<SessionId, Later>,
    /// Root → doneAt (ms).
    pub done: BTreeMap<SessionId, i64>,
    /// Root → when the hub (or a restore) last brought it back (ms).
    pub resurfaced: BTreeMap<SessionId, i64>,
    /// Entries the Lookout made (`by: "lookout"`), with the reason it gave.
    /// The user's own entries carry no author.
    pub by_lookout: LookoutMarks,
}

/// The pins, Later and Done marks the Lookout made, each with its reason
/// (`None` when it gave none).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookoutMarks {
    pub pinned: BTreeMap<SessionId, Option<String>>,
    pub later: BTreeMap<SessionId, Option<String>>,
    pub done: BTreeMap<SessionId, Option<String>>,
}

impl TriageSet {
    /// `root`'s Later mark, unless its time has come (`until <= now`).
    pub fn later(&self, root: &str, now: i64) -> Option<Later> {
        self.later
            .get(root)
            .copied()
            .filter(|later| later.until.is_none_or(|until| until > now))
    }

    /// The triage state that decides `root`'s section, by precedence. An
    /// expired Later is no state at all (the hub runs no timer; clients
    /// read the time themselves).
    pub fn state(&self, root: &str, now: i64) -> Option<Triage> {
        if let Some(later) = self.later(root, now) {
            return Some(Triage::Later(later));
        }
        if let Some(at) = self.done.get(root) {
            return Some(Triage::Done(*at));
        }
        self.pinned.get(root).map(|pin| Triage::Pinned(*pin))
    }

    /// When `root` last came back by itself or by hand: the hub's
    /// `resurfaced` stamp, or an expired Later's time.
    pub fn resurfaced(&self, root: &str, now: i64) -> Option<i64> {
        let expired = self
            .later
            .get(root)
            .and_then(|later| later.until)
            .filter(|until| *until <= now);
        self.resurfaced.get(root).copied().max(expired)
    }

    /// "Moved by Juno: why" (or "Pinned by Juno: why"), `name` being the
    /// assistant's display name, when the entry that decides `root`'s
    /// section now is one the Lookout made.
    pub fn lookout_note(&self, root: &str, now: i64, name: &str) -> Option<String> {
        let (verb, reason) = match self.state(root, now)? {
            Triage::Later(_) => ("Moved", self.by_lookout.later.get(root)?),
            Triage::Done(_) => ("Moved", self.by_lookout.done.get(root)?),
            Triage::Pinned(_) => ("Pinned", self.by_lookout.pinned.get(root)?),
        };
        Some(match reason {
            Some(reason) => format!("{verb} by {name}: {reason}"),
            None => format!("{verb} by {name}"),
        })
    }

    /// The pinned roots in their order (ties by when pinned, then id).
    pub fn pin_order(&self) -> Vec<SessionId> {
        let mut pins: Vec<_> = self.pinned.iter().collect();
        pins.sort_by_key(|(id, pin)| (pin.order.unwrap_or(i64::MAX), pin.at, (*id).clone()));
        pins.into_iter().map(|(id, _)| id.clone()).collect()
    }
}
