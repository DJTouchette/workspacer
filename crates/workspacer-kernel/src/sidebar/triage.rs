//! The user's own marks on lineages (pins, Later and Done), as the hub's
//! `sessionTriage` document keeps them, and what they mean now.
use crate::SessionId;
use std::collections::{BTreeMap, BTreeSet};

/// A pinned lineage: where it sits among the pins, and when it was pinned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pin {
    /// Ascending: lower sits higher. `None` when the hub sent no integer.
    pub order: Option<i64>,
    /// When it was pinned (ms).
    pub at: i64,
}

/// A lineage set aside until `until` (ms), or until brought back by hand
/// (`None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Later {
    /// When it comes back (ms).
    pub until: Option<i64>,
    /// When it was set aside (ms).
    pub at: i64,
}

/// Where the user's own decisions put a lineage, by precedence: Later
/// (unexpired) wins over Done, which wins over Pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Triage {
    /// Set aside.
    Later(Later),
    /// Marked done at (ms).
    Done(i64),
    /// Kept at the top.
    Pinned(Pin),
}

/// `sessionTriage`: the user's pins, Later and Done marks, keyed by lineage
/// root. Shared view state: it never starts, stops or changes a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriageSet {
    /// The document's version.
    pub version: i64,
    /// The hub keeps marks for the sessions of linked machines too, keyed
    /// `hub:<peer>/<id>`. One up to 0.171 does not.
    pub linked: bool,
    /// Root → its pin.
    pub pinned: BTreeMap<SessionId, Pin>,
    /// Root → until when it is set aside.
    pub later: BTreeMap<SessionId, Later>,
    /// Root → doneAt (ms).
    pub done: BTreeMap<SessionId, i64>,
    /// Root → when the hub (or a restore) last brought it back (ms).
    pub resurfaced: BTreeMap<SessionId, i64>,
    /// Entries the Lookout made (`by: "lookout"`), with the reason it gave.
    /// The user's own entries carry no author.
    pub by_lookout: LookoutMarks,
    /// Roots the hub marked done because their pull request was merged
    /// (`by: "merge"`).
    pub by_merge: BTreeSet<SessionId>,
}

/// Why a session [`TriageSet::merged`] names is in Done.
pub const MERGED_NOTE: &str = "Moved to Done: its pull request was merged";
/// The tag on its row.
pub const MERGED_TAG: &str = "Merged";

/// The pins, Later and Done marks the Lookout made, each with its reason
/// (`None` when it gave none).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookoutMarks {
    /// Its pins.
    pub pinned: BTreeMap<SessionId, Option<String>>,
    /// What it set aside.
    pub later: BTreeMap<SessionId, Option<String>>,
    /// What it marked done.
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

    /// `root` is in Done because its pull request was merged.
    pub fn merged(&self, root: &str, now: i64) -> bool {
        matches!(self.state(root, now), Some(Triage::Done(_))) && self.by_merge.contains(root)
    }

    /// The pinned roots in their order (ties by when pinned, then id).
    pub fn pin_order(&self) -> Vec<SessionId> {
        let mut pins: Vec<_> = self.pinned.iter().collect();
        pins.sort_by_key(|(id, pin)| (pin.order.unwrap_or(i64::MAX), pin.at, (*id).clone()));
        pins.into_iter().map(|(id, _)| id.clone()).collect()
    }
}
