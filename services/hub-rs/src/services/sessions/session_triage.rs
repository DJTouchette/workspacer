//! Hub-owned triage of the sidebar: which lineages the user **pinned**, set
//! aside until a time (**Later**) or marked **Done**, and when the hub last
//! **resurfaced** one. Keys are lineage roots: the top-most session a client
//! lists, with its children grouped under it.
//!
//! Like `sessionSeen`, `sessionArchive` and `sessionOpen` this is shared VIEW
//! state: every client renders the same triage, and nothing here starts, stops
//! or changes a session. Done is not Archive: a Done session keeps running.
//!
//! The hub owns resurfacing, so clients agree without re-implementing it. It
//! watches the same local rows `sessionSeen` does, and the rows of linked
//! machines as the sidebar follows them (keyed `hub:<peer>/<id>`: where they
//! sit in this hub's list is this hub's to say), and clears:
//! Later and Done for the whole ancestry, when a session waits on a request
//! the user has not seen: a new approval or question, including one that
//! replaces another without a turn in between, or a new session whose first
//! row already waits. A request already pending in a row read at startup
//! counts only for entries made before this hub run started (it may have
//! arrived while the hub was down).
//! It clears the same marks when a session's turn ends in a way that needs
//! the user (`lastTurn`: it failed, was cut off, or was refused a permission
//! it needed), once no agent works for
//! it any more, as the sidebar's Needs you counts it. The turn's own end time
//! decides: a mark set after it stands, whoever restarts in between. An entry
//! also names the sessions at work when it was made (`running`): whatever end
//! those come to was not yet to be seen, so a failure of theirs clears it even
//! where the recorded time is older (a turn cut off by a crash dates from its
//! last sign of life; one that failed can wait on its agents).
//!
//! New turns never bring Done back here: most turns are driven by the hub or
//! by other agents (wakes, the message queue, jobs, orchestrators). A client
//! that sends the user's own message to a Done lineage calls
//! `sessionTriage.restore`.
//!
//! A normal finish does not end Later, so a long-running session can be left
//! alone until its time. Later's time itself is not enforced here: a `later`
//! entry whose `until` has passed reads as not Later to every client, and the
//! next accepted change moves it into `resurfaced`. There is no timer.
//!
//! `linked: true` in the document says that a linked machine's session may be
//! a key; older hubs do not say it.
//!
//! The document is
//! `{version, linked, pinned: {id: {order, at}}, later: {id: {until, at, running?}},
//! done: {id: {at, running?}}, resurfaced: {id: at}}`. `until` is null for "until
//! brought back by hand". Every accepted change bumps `version`, persists, and
//! publishes the whole document as `sessionTriage.changed`. Each mutation may
//! carry `ifVersion`: a different current version refuses the call, so two
//! clients cannot silently overwrite each other's pin order.
use super::fleet_hooks::LookoutObserver;
use super::session_seen::{Phase, phase, row_id, valid_id};
use crate::{Handle, protocol::Event, runtime::params::lenient};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::Mutex,
};
use workspacer_kernel::SessionId;
use workspacer_kernel::sidebar::MAX_DELEGATION_DEPTH;
use workspacer_kernel::turn::TurnEnd;

/// Upper bound on each of `later`, `done` and `resurfaced`; past it the
/// oldest entry goes first.
pub const MAX_ENTRIES: usize = 10_000;
/// Upper bound on pins: a new pin past it is refused.
pub const MAX_PINNED: usize = 1_000;
/// Rows whose phase and parent this hub run remembers.
const MAX_TRACKED: usize = 20_000;
/// How far up an ancestry a resurface walks.
const MAX_DEPTH: usize = 32;
/// How long a `resurfaced` stamp is kept: clients use it only to sort what
/// came back recently.
pub const RESURFACED_KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// The furthest ahead a Later may be set; past that, Later "until brought
/// back" (null) says what is meant.
pub const MAX_LATER_AHEAD_MS: i64 = 400 * 24 * 60 * 60 * 1000;
/// Largest `order` or `version` read from disk, so `+ 1` cannot overflow.
const MAX_COUNTER: i64 = 1 << 52;
/// Ids one `sessionTriage.doneMany` or `.restoreMany` call takes at most.
pub const MAX_BULK: usize = 1_000;
/// Sessions at work that an entry names at most.
const MAX_RUNNING: usize = 256;
/// Longest Lookout reason kept on an entry, in characters.
pub const MAX_REASON: usize = 200;
/// The `by` of an entry the Lookout wrote.
pub const BY_LOOKOUT: &str = "lookout";
/// The `by` of a Done the hub wrote because the session's pull request was
/// merged.
pub const BY_MERGE: &str = "merge";

/// `sessionTriage.pin` / `.unpin` / `.done` / `.restore` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Target {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    pub if_version: Option<i64>,
}

/// `sessionTriage.later` parameters. `until` absent or null: until the user
/// brings it back.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Later {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    pub until: Option<i64>,
    pub if_version: Option<i64>,
}

/// `sessionTriage.reorder` parameters: the new pinned order.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Reorder {
    pub session_ids: Vec<String>,
    pub if_version: Option<i64>,
}

/// `sessionTriage.doneMany` / `.restoreMany` parameters: the sessions whose
/// lineages to mark Done or bring back, in one change. Entries that are not
/// ids are skipped and reported, never refused.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Many {
    pub session_ids: Option<Vec<Value>>,
    pub if_version: Option<i64>,
}

/// Why a bulk call left an id alone (`skipped[].reason`).
pub mod skip {
    /// Not a session id.
    pub const INVALID: &str = "invalid";
    /// A Peer's (`hub:`-qualified) id: not moved in bulk.
    pub const PEER: &str = "peer";
    /// A session this hub run has no row for.
    pub const UNKNOWN: &str = "unknown";
    /// The Lookout's own session.
    pub const LOOKOUT: &str = "lookout";
    /// Its lineage came earlier in the same call.
    pub const DUPLICATE: &str = "duplicate";
    /// Pinned: the user chose to keep it in view.
    pub const PINNED: &str = "pinned";
    /// A live member waits on the user.
    pub const NEEDS_YOU: &str = "needsYou";
    /// The hub cannot tell yet whether a member waits on the user.
    pub const UNKNOWN_STATE: &str = "unknownState";
    /// Already in the requested state.
    pub const UNCHANGED: &str = "unchanged";
}

/// Who made a change: the user (the default), or a session acting for them
/// (the Lookout, through `lookout.triage`) with the reason it gave. Told to
/// the Lookout's event log; the document itself records no author.
#[derive(Clone, Copy, Debug, Default)]
pub struct By<'a> {
    pub session: Option<&'a str>,
    pub reason: Option<&'a str>,
}

const MAPS: [&str; 4] = ["pinned", "later", "done", "resurfaced"];

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A linked machine's session: its own hub's Lookout is told of it, not ours.
pub(crate) fn of_peer(id: &str) -> bool {
    id.starts_with("hub:")
}

fn target(id: Option<&SessionId>, method: &str) -> Result<String> {
    let Some(id) = id.map(SessionId::as_str) else {
        bail!("sessionTriage.{method} requires {{ sessionId }}");
    };
    if !valid_id(id) {
        bail!("sessionTriage.{method}: invalid sessionId");
    }
    Ok(id.to_owned())
}

/// Keep the newest `cap` entries of `map`, by the millisecond `at` reads.
fn cap_newest(map: &mut Map<String, Value>, cap: usize, at: impl Fn(&Value) -> i64) {
    if map.len() <= cap {
        return;
    }
    let mut entries: Vec<(String, i64)> = map.iter().map(|(id, v)| (id.clone(), at(v))).collect();
    entries.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    for (id, _) in entries.into_iter().skip(cap) {
        map.remove(&id);
    }
}

fn entry_at(entry: &Value) -> i64 {
    entry["at"].as_i64().unwrap_or(0)
}

/// Which entries a wake clears: those made before `at`, and those made while
/// `member` (whose turn failed) was still at work.
#[derive(Clone, Copy)]
struct Before<'a> {
    at: i64,
    member: Option<&'a str>,
}

impl Before<'_> {
    fn covers(&self, entry: &Value) -> bool {
        entry_at(entry) < self.at
            || self.member.is_some_and(|id| {
                entry["running"]
                    .as_array()
                    .is_some_and(|running| running.iter().any(|at_work| at_work == id))
            })
    }
}

impl From<i64> for Before<'_> {
    fn from(at: i64) -> Self {
        Self { at, member: None }
    }
}

/// `entry` naming the sessions at work while it was made.
fn with_running(mut entry: Value, running: Vec<String>) -> Value {
    if !running.is_empty() {
        entry["running"] = json!(running);
    }
    entry
}

/// The sessions a stored entry names as at work.
fn read_running(entry: &Value) -> Vec<String> {
    entry["running"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| valid_id(id))
        .take(MAX_RUNNING)
        .map(str::to_owned)
        .collect()
}

fn clip_reason(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_REASON) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// `entry` with the Lookout's attribution (`by: "lookout"` and its
/// reason) copied from `from`, when `from` carries it.
fn keep_attribution(mut entry: Value, from: &Value) -> Value {
    if from["by"] == BY_LOOKOUT {
        entry["by"] = json!(BY_LOOKOUT);
        if let Some(reason) = from["reason"]
            .as_str()
            .map(|r| clip_reason(&r.replace(char::is_control, " ")))
            .filter(|r| !r.is_empty())
        {
            entry["reason"] = json!(reason);
        }
    } else if from["by"] == BY_MERGE {
        entry["by"] = json!(BY_MERGE);
    }
    entry
}

/// `entry` as `by` writes it: the Lookout's carry `by` and its reason; the
/// user's carry neither.
fn stamped(entry: Value, by: By) -> Value {
    if by.session.is_none() {
        return entry;
    }
    let from = match by.reason {
        Some(reason) => json!({"by": BY_LOOKOUT, "reason": reason}),
        None => json!({"by": BY_LOOKOUT}),
    };
    keep_attribution(entry, &from)
}

/// A persisted or hand-edited document, reduced to well-formed entries.
fn sanitize(value: &Value) -> Value {
    let pick = |key: &str, keep: &dyn Fn(&Value) -> Option<Value>| -> Map<String, Value> {
        value[key]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, _)| valid_id(id))
            .filter_map(|(id, entry)| Some((id.clone(), keep(entry)?)))
            .collect()
    };
    let mut pinned = pick("pinned", &|e| {
        let order = e["order"].as_i64()?.clamp(0, MAX_COUNTER);
        Some(keep_attribution(
            json!({"order": order, "at": e["at"].as_i64()?}),
            e,
        ))
    });
    let mut later = pick("later", &|e| {
        let until = &e["until"];
        if !(until.is_null() || until.is_i64()) {
            return None;
        }
        Some(keep_attribution(
            with_running(
                json!({"until": until, "at": e["at"].as_i64()?}),
                read_running(e),
            ),
            e,
        ))
    });
    let mut done = pick("done", &|e| {
        Some(keep_attribution(
            with_running(json!({"at": e["at"].as_i64()?}), read_running(e)),
            e,
        ))
    });
    let mut resurfaced = pick("resurfaced", &|e| Some(json!(e.as_i64()?)));
    cap_newest(&mut pinned, MAX_PINNED, entry_at);
    cap_newest(&mut later, MAX_ENTRIES, entry_at);
    cap_newest(&mut done, MAX_ENTRIES, entry_at);
    cap_newest(&mut resurfaced, MAX_ENTRIES, |v| v.as_i64().unwrap_or(0));
    // Later and Done exclude each other; the newer decision wins.
    let both: Vec<String> = later
        .keys()
        .filter(|id| done.contains_key(*id))
        .cloned()
        .collect();
    for id in both {
        if entry_at(&later[&id]) >= entry_at(&done[&id]) {
            done.remove(&id);
        } else {
            later.remove(&id);
        }
    }
    json!({
        "version": value["version"].as_i64().unwrap_or(0).clamp(0, MAX_COUNTER),
        "linked": true,
        "pinned": pinned,
        "later": later,
        "done": done,
        "resurfaced": resurfaced,
    })
}

/// The maps of a document under edit.
struct Doc<'a> {
    value: &'a mut Value,
}

impl Doc<'_> {
    fn map(&mut self, key: &str) -> &mut Map<String, Value> {
        self.value[key].as_object_mut().expect("triage map")
    }

    fn resurface(&mut self, id: &str, at: i64) {
        let resurfaced = self.map("resurfaced");
        resurfaced.insert(id.to_owned(), json!(at));
        cap_newest(resurfaced, MAX_ENTRIES, |v| v.as_i64().unwrap_or(0));
    }

    /// Move Later entries whose time has passed into `resurfaced`.
    fn expire(&mut self, now: i64) -> bool {
        let expired: Vec<(String, i64)> = self
            .map("later")
            .iter()
            .filter_map(|(id, e)| {
                let until = e["until"].as_i64()?;
                (until <= now).then(|| (id.clone(), until))
            })
            .collect();
        for (id, until) in &expired {
            self.map("later").remove(id);
            self.resurface(id, *until);
        }
        !expired.is_empty()
    }

    /// Drop `resurfaced` stamps older than [`RESURFACED_KEEP_MS`].
    fn prune_resurfaced(&mut self, now: i64) {
        self.map("resurfaced")
            .retain(|_, at| at.as_i64().is_some_and(|at| now - at < RESURFACED_KEEP_MS));
    }

    /// Clear Later (when `later`) and Done for `id`, if `before` covers them.
    /// Returns whether anything was cleared.
    fn bring_back(&mut self, id: &str, later: bool, at: i64, before: Before) -> bool {
        let take = |doc: &mut Self, key: &str| {
            let map = doc.map(key);
            if map.get(id).is_some_and(|e| before.covers(e)) {
                map.remove(id);
                true
            } else {
                false
            }
        };
        let mut cleared = take(self, "done");
        if later {
            cleared |= take(self, "later");
        }
        if cleared {
            self.resurface(id, at);
        }
        cleared
    }

    fn renumber_pins(&mut self, order: &[String]) {
        let pinned = self.map("pinned");
        for (index, id) in order.iter().enumerate() {
            if let Some(entry) = pinned.get_mut(id) {
                entry["order"] = json!(index as i64);
            }
        }
    }

    fn pinned_order(&mut self) -> Vec<String> {
        let mut pins: Vec<(String, i64, i64)> = self
            .map("pinned")
            .iter()
            .map(|(id, e)| {
                (
                    id.clone(),
                    e["order"].as_i64().unwrap_or(i64::MAX),
                    entry_at(e),
                )
            })
            .collect();
        pins.sort_by(|a, b| (a.1, a.2, &a.0).cmp(&(b.1, b.2, &b.0)));
        pins.into_iter().map(|(id, ..)| id).collect()
    }
}

/// A session as this hub run last saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    phase: Phase,
    /// What it was blocked on, when blocked.
    request: Option<u64>,
}

/// What the last row of a session said, for "does this lineage wait on the
/// user": its phase (`None` when the row did not say) and whether it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    phase: Option<Phase>,
    ended: bool,
    /// Its process is gone, paused by the idle shutdown or for good.
    stopped: bool,
    /// When its last turn ended, for one that needs the user since (it
    /// failed, was cut off, or was blocked).
    failed: Option<i64>,
    /// Provider subagents or other agent tasks run for it.
    agents: bool,
}

impl Held {
    /// A turn runs, or its process is still starting (no phase to tell yet).
    fn works(&self) -> bool {
        !self.stopped && matches!(self.phase, Some(Phase::Working) | None)
    }
}

/// Whether a lineage may be hidden from the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// No live member waits on the user.
    Clear,
    /// A live member waits on the user.
    NeedsUser,
    /// A member's state is not known this hub run (no phase yet, or the
    /// tracking was reset past its bound): it might wait on the user.
    Unknown,
}

/// What became of a move to Done after a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    Moved,
    /// Not now: ask again.
    Wait,
    /// Never for this merge.
    Leave,
}

/// What this hub run has seen of each session: its last phase and parent.
#[derive(Default)]
struct Observed {
    sessions: BTreeMap<String, Seen>,
    parents: BTreeMap<String, String>,
    /// Ids read at startup ([`SessionTriage::learn`]) and not observed since.
    startup: std::collections::BTreeSet<String>,
    /// Every session this hub run has read a row for (at startup or since),
    /// so a bulk call can tell a session from a typo. Past [`MAX_TRACKED`]
    /// it stops counting: every id reads as known, and no lineage's state
    /// can be told.
    known: std::collections::BTreeSet<String>,
    known_full: bool,
    /// The last row's phase and end of every known session, read at startup
    /// or observed since. Reset past [`MAX_TRACKED`]: a known session
    /// without one is of unknown state.
    held: BTreeMap<String, Held>,
    /// The linked machines whose fleet this run has read.
    peers: BTreeSet<String>,
}

/// One answer of a linked machine: every session it lists, by the keys this
/// hub gives them.
pub(crate) struct PeerFleet<'a> {
    pub peer: &'a str,
    pub rows: Vec<Value>,
    /// Listed, and as last read.
    pub same: Vec<String>,
    /// Rows events brought while the answer was on its way.
    pub since: Vec<Value>,
}

impl Observed {
    fn note_row(&mut self, id: &str, row: &Value) {
        if !self.known_full && !self.known.contains(id) {
            if self.known.len() >= MAX_TRACKED {
                self.known_full = true;
                self.known.clear();
            } else {
                self.known.insert(id.to_owned());
            }
        }
        if self.held.len() >= MAX_TRACKED && !self.held.contains_key(id) {
            self.held.clear();
        }
        let stopped = crate::services::sessions::roster::ended(row);
        let ended = stopped && !crate::services::sessions::session_open::idle_stopped(row);
        // A paired worker's row can say only this, as while its machine is
        // away.
        let ambient = || phase(&json!({"mode": row["ambientState"]}));
        let phase = phase(row).or_else(ambient);
        let held = self.held.entry(id.to_owned()).or_insert(Held {
            phase: None,
            ended,
            stopped,
            failed: None,
            agents: false,
        });
        // A partial row that does not say keeps the last phase it said.
        held.phase = phase.or(held.phase);
        held.ended = ended;
        held.stopped = stopped;
        // A whole engine row (it always carries `compacting`) without a turn
        // end has none; a partial one does not say.
        if row.get("lastTurn").is_some() || row["compacting"].is_boolean() {
            held.failed = TurnEnd::read(&row["lastTurn"])
                .filter(|turn| turn.outcome.needs_you())
                .map(|turn| turn.at);
        }
        if let Some(agents) = crate::services::sessions::sidebar::agents_at_work(row) {
            held.agents = agents;
        }
    }

    /// When `id`'s last turn failed or was cut off, while that is what it is
    /// at.
    fn failed(&self, id: &str) -> Option<i64> {
        let held = self.held.get(id)?;
        held.failed.filter(|_| held.phase == Some(Phase::Done))
    }

    /// Other agents still do `id`'s work: its provider's, or a session it
    /// spawned (as the kernel's `delegated` reads a row).
    fn delegates(&self, id: &str, depth: usize) -> bool {
        let Some(held) = self
            .held
            .get(id)
            .filter(|held| !held.stopped && held.phase == Some(Phase::Done))
        else {
            return false;
        };
        held.agents
            || self
                .parents
                .iter()
                .filter(|(child, parent)| *parent == id && *child != id)
                .any(|(child, _)| {
                    self.held.get(child).is_some_and(Held::works)
                        || depth > 0 && self.delegates(child, depth - 1)
                })
    }

    /// For each session, those in the lineage under it (it included) whose
    /// turn is not over, themselves or through agents: how it ends is yet to
    /// be seen. One that waits on a request is mid-turn too: it can be cut
    /// off like any other, and its request with it.
    fn running(&self) -> BTreeMap<String, Vec<String>> {
        let mut at_work: BTreeSet<&str> = BTreeSet::new();
        for (id, held) in self.held.iter().filter(|(_, held)| !held.stopped) {
            let delegates = held.phase == Some(Phase::Done) && held.agents;
            if held.phase != Some(Phase::Done) || delegates {
                at_work.insert(id);
            }
            // As `delegates` reads it, from the working session up.
            if held.works() || delegates {
                let mut above = self.parents.get(id);
                for _ in 0..=MAX_DELEGATION_DEPTH {
                    let Some((id, held)) = above.and_then(|id| self.held.get_key_value(id)) else {
                        break;
                    };
                    if held.stopped || held.phase != Some(Phase::Done) {
                        break;
                    }
                    at_work.insert(id);
                    above = self.parents.get(id);
                }
            }
        }
        let mut running: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for id in at_work {
            for root in self.ancestry(id) {
                let named = running.entry(root).or_default();
                if named.len() < MAX_RUNNING {
                    named.push(id.to_owned());
                }
            }
        }
        running
    }

    /// `root` and every session under it.
    fn lineage(&self, root: &str) -> Vec<String> {
        let below = self
            .parents
            .keys()
            .filter(|id| *id != root && self.ancestry(id).iter().any(|above| above == root));
        std::iter::once(root.to_owned())
            .chain(below.cloned())
            .collect()
    }

    /// Nothing under `root` works, waits on the user or failed.
    fn at_rest(&self, root: &str) -> bool {
        self.is_known(root)
            && self.hold(root) == Hold::Clear
            && !self.running().contains_key(root)
            && !self
                .lineage(root)
                .iter()
                .any(|id| self.failed(id).is_some())
    }

    fn is_known(&self, id: &str) -> bool {
        self.known_full || self.known.contains(id)
    }

    /// Every lineage under which a live member waits on the user, and every
    /// one under which a member's state is unknown: each session marks its
    /// whole known ancestry. `None` when known sessions cannot be listed.
    fn holds(&self) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
        if self.known_full {
            return None;
        }
        let (mut blocked, mut unknown) = (BTreeSet::new(), BTreeSet::new());
        for id in &self.known {
            let target = match self.held.get(id) {
                Some(Held { ended: true, .. }) => continue,
                Some(Held {
                    phase: Some(Phase::Blocked),
                    ..
                }) => &mut blocked,
                Some(Held { phase: Some(_), .. }) => continue,
                _ => &mut unknown,
            };
            target.extend(self.ancestry(id));
        }
        Some((blocked, unknown))
    }

    /// Whether `root`'s lineage (every known session whose ancestry
    /// contains it) may be hidden.
    fn hold(&self, root: &str) -> Hold {
        match self.holds() {
            None => Hold::Unknown,
            Some((blocked, _)) if blocked.contains(root) => Hold::NeedsUser,
            Some((_, unknown)) if unknown.contains(root) => Hold::Unknown,
            Some(_) => Hold::Clear,
        }
    }

    fn record_parent(&mut self, id: &str, row: &Value) {
        let parent = crate::services::sessions::row::SessionRow::new(row)
            .parent()
            .filter(|parent| valid_id(parent) && *parent != id);
        if let Some(parent) = parent {
            if self.parents.len() >= MAX_TRACKED && !self.parents.contains_key(id) {
                self.parents.clear();
            }
            self.parents.insert(id.to_owned(), parent.to_owned());
        }
    }

    /// `id` and its known ancestors, nearest first.
    fn ancestry(&self, id: &str) -> Vec<String> {
        let mut chain = vec![id.to_owned()];
        while chain.len() < MAX_DEPTH {
            let Some(parent) = self.parents.get(chain.last().unwrap()) else {
                break;
            };
            if chain.contains(parent) {
                break;
            }
            chain.push(parent.clone());
        }
        chain
    }
}

/// What a request looks like, as a key that changes when the request does
/// and not when the same request is republished.
fn request_key(row: &Value) -> u64 {
    let id = [
        row["pendingRequestId"].as_str(),
        row["pendingApproval"]["requestId"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find(|id| !id.is_empty());
    let mut hasher = DefaultHasher::new();
    match id {
        Some(id) => ("id", id).hash(&mut hasher),
        None => {
            let approval = &row["pendingApproval"];
            (
                "request",
                approval["toolName"].to_string(),
                approval["toolInput"].to_string(),
                row["pendingQuestions"].to_string(),
            )
                .hash(&mut hasher)
        }
    }
    hasher.finish()
}

/// What a transition asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    /// Waits on a request the user has not seen: clear Later and Done for the
    /// whole ancestry.
    NeedsUser,
    /// Already waiting in a row read at startup: as `NeedsUser`, but only for
    /// entries set before this run started.
    WaitingAtStart,
}

fn wake(before: Option<&Seen>, now: &Seen, read_at_startup: bool) -> Option<Wake> {
    match (before.map(|seen| (seen.phase, seen.request)), now.phase) {
        (None, Phase::Blocked) if read_at_startup => Some(Wake::WaitingAtStart),
        (Some((Phase::Blocked, request)), Phase::Blocked) => {
            (request != now.request).then_some(Wake::NeedsUser)
        }
        (_, Phase::Blocked) => Some(Wake::NeedsUser),
        _ => None,
    }
}

pub struct SessionTriage {
    document: Mutex<Value>,
    path: Option<PathBuf>,
    hub: Option<Handle>,
    observed: Mutex<Observed>,
    /// When this hub run started (see [`Wake::WaitingAtStart`]).
    started: i64,
    /// The Lookout's event log: told of each accepted pin, Later, Done and
    /// restore, and of each lineage the hub brought back.
    lookout: Mutex<Option<std::sync::Arc<dyn LookoutObserver>>>,
}

impl SessionTriage {
    pub fn open(path: Option<PathBuf>, hub: Option<Handle>) -> Self {
        let mut document = sanitize(&json!({}));
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) if value.is_object() => document = sanitize(&value),
                    _ => eprintln!("session triage: persisted document is invalid; starting empty"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => eprintln!("session triage: could not read persisted document: {e}"),
            }
        }
        Self {
            document: Mutex::new(document),
            path,
            hub,
            observed: Mutex::new(Observed::default()),
            started: now_ms(),
            lookout: Mutex::new(None),
        }
    }

    /// Tell the Lookout about accepted triage changes from now on.
    pub(crate) fn set_lookout(&self, lookout: std::sync::Arc<dyn LookoutObserver>) {
        *self.lookout.lock().unwrap() = Some(lookout);
    }

    /// The lineage root of `id` as this hub run knows it: the top of the
    /// same ancestry walk that resurfacing uses (the session itself when it
    /// has no known parent).
    pub(crate) fn root(&self, id: &str) -> String {
        self.observed
            .lock()
            .unwrap()
            .ancestry(id)
            .pop()
            .unwrap_or_else(|| id.to_owned())
    }

    /// The roots the user pinned, or put off until later.
    pub(crate) fn kept_roots(&self) -> std::collections::BTreeSet<String> {
        let document = self.document.lock().unwrap();
        let now = now_ms();
        let pinned = document["pinned"].as_object().into_iter().flatten();
        let later = document["later"].as_object().into_iter().flatten();
        let later = later.filter(|(_, entry)| entry["until"].as_i64().is_none_or(|at| at > now));
        pinned.chain(later).map(|(id, _)| id.clone()).collect()
    }

    /// The sessions that wait on the user.
    pub(crate) fn waiting(&self) -> std::collections::BTreeSet<String> {
        let observed = self.observed.lock().unwrap();
        let held = observed.held.iter();
        held.filter(|(_, held)| !held.ended && held.phase == Some(Phase::Blocked))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Each session's parent, as far as this hub run has seen them.
    pub(crate) fn parents(&self) -> BTreeMap<String, String> {
        self.observed.lock().unwrap().parents.clone()
    }

    /// Tell the Lookout of `by`'s `action` on `id` when this call's edit
    /// applied.
    fn tell_lookout(&self, id: &str, action: &str, result: &Result<(Value, bool)>, by: By) {
        let applied = matches!(result, Ok((_, true))) && !of_peer(id);
        let lookout = self.lookout.lock().unwrap().clone();
        if applied && let Some(lookout) = lookout {
            lookout.triaged(id, &self.root(id), action, false, by.session, by.reason);
        }
    }

    /// Edit the document in place (tests that need a state no call makes).
    #[cfg(test)]
    pub(crate) fn document_for_tests(&self, edit: impl FnOnce(&mut Value)) {
        edit(&mut self.document.lock().unwrap());
    }

    /// Whether this hub run has read a row for `id`.
    pub(crate) fn knows(&self, id: &str) -> bool {
        self.observed.lock().unwrap().is_known(id)
    }

    /// See [`Observed::running`]. Called inside the write, as
    /// [`Self::guard_hide`] is, so an end that comes meanwhile either is seen
    /// here or finds the entry.
    fn running(&self, root: &str) -> Vec<String> {
        let mut running = self.observed.lock().unwrap().running();
        running.remove(root).unwrap_or_default()
    }

    /// Whether `root`'s lineage may be hidden from the user, as this hub run
    /// last saw its sessions.
    pub(crate) fn hold(&self, root: &str) -> Hold {
        self.observed.lock().unwrap().hold(root)
    }

    /// Refuse to hide `root`'s lineage unless no member may wait on the
    /// user. Called inside the write (the document lock held), so a request
    /// that arrives meanwhile either is seen here or sees the write and
    /// resurfaces it.
    fn guard_hide(&self, root: &str, method: &str) -> Result<()> {
        match self.hold(root) {
            Hold::Clear => Ok(()),
            Hold::NeedsUser => bail!(
                "{method}: this lineage waits on the user; it stays in view until they answer"
            ),
            Hold::Unknown => bail!(
                "{method}: this hub cannot tell yet whether this lineage waits on the user; it stays in view"
            ),
        }
    }

    pub fn get(&self) -> Value {
        self.document.lock().unwrap().clone()
    }

    pub fn pin(&self, params: Target) -> Result<Value> {
        self.pin_by(params, By::default()).map(|(doc, _)| doc)
    }

    /// Returns the document and whether this call's edit applied.
    pub fn pin_by(&self, params: Target, by: By) -> Result<(Value, bool)> {
        let id = target(params.session_id.as_ref(), "pin")?;
        let result = self.apply(params.if_version, |doc, now| {
            if doc.map("pinned").contains_key(&id) {
                return Ok(false);
            }
            if doc.map("pinned").len() >= MAX_PINNED {
                bail!("sessionTriage.pin: at most {MAX_PINNED} sessions can be pinned");
            }
            let next = doc
                .map("pinned")
                .values()
                .filter_map(|e| e["order"].as_i64())
                .max()
                .map_or(0, |order| order.saturating_add(1));
            doc.map("pinned")
                .insert(id.clone(), stamped(json!({"order": next, "at": now}), by));
            Ok(true)
        });
        self.tell_lookout(&id, "pin", &result, by);
        result
    }

    pub fn unpin(&self, params: Target) -> Result<Value> {
        self.unpin_by(params, By::default()).map(|(doc, _)| doc)
    }

    /// The user's unpin is not news to the Lookout (it was never logged);
    /// the Lookout's own is, so the user can see what it moved.
    pub fn unpin_by(&self, params: Target, by: By) -> Result<(Value, bool)> {
        let id = target(params.session_id.as_ref(), "unpin")?;
        let result = self.apply(params.if_version, |doc, _| {
            Ok(doc.map("pinned").remove(&id).is_some())
        });
        if by.session.is_some() {
            self.tell_lookout(&id, "unpin", &result, by);
        }
        result
    }

    /// The new pinned order. Ids that are not pinned are ignored; pinned ids
    /// the list leaves out keep their relative order after the named ones.
    pub fn reorder(&self, params: Reorder) -> Result<Value> {
        if params.session_ids.len() > MAX_PINNED {
            bail!("sessionTriage.reorder: at most {MAX_PINNED} sessionIds");
        }
        if params.session_ids.iter().any(|id| !valid_id(id)) {
            bail!("sessionTriage.reorder: invalid sessionId");
        }
        self.change(params.if_version, |doc, _| {
            let before = doc.pinned_order();
            let mut order: Vec<String> = Vec::new();
            for id in &params.session_ids {
                if before.contains(id) && !order.contains(id) {
                    order.push(id.clone());
                }
            }
            order.extend(
                before
                    .iter()
                    .filter(|id| !order.contains(id))
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            let numbered = |doc: &mut Doc, ids: &[String]| -> Vec<Option<i64>> {
                ids.iter()
                    .map(|id| doc.map("pinned")[id]["order"].as_i64())
                    .collect()
            };
            let expected: Vec<Option<i64>> = (0..order.len() as i64).map(Some).collect();
            if numbered(doc, &order) == expected {
                return Ok(false);
            }
            doc.renumber_pins(&order);
            Ok(true)
        })
    }

    pub fn later(&self, params: Later) -> Result<Value> {
        self.later_by(params, By::default()).map(|(doc, _)| doc)
    }

    /// The Lookout's Later (`by.session` set) is refused for a lineage that
    /// may wait on the user, checked inside the write.
    pub fn later_by(&self, params: Later, by: By) -> Result<(Value, bool)> {
        let id = target(params.session_id.as_ref(), "later")?;
        let result = self.apply(params.if_version, |doc, now| {
            if let Some(until) = params.until
                && until <= now
            {
                bail!("sessionTriage.later: `until` must be in the future");
            }
            if let Some(until) = params.until
                && until - now > MAX_LATER_AHEAD_MS
            {
                bail!("sessionTriage.later: `until` is too far ahead; send null for until brought back");
            }
            let entry = json!({"until": params.until, "at": now});
            let same = doc
                .map("later")
                .get(&id)
                .is_some_and(|e| e["until"] == entry["until"]);
            let was_done = doc.map("done").contains_key(&id);
            if same && !was_done {
                return Ok(false);
            }
            if by.session.is_some() {
                self.guard_hide(&id, "lookout.triage")?;
            }
            let entry = with_running(entry, self.running(&id));
            doc.map("done").remove(&id);
            doc.map("later").insert(id.clone(), stamped(entry, by));
            cap_newest(doc.map("later"), MAX_ENTRIES, entry_at);
            Ok(true)
        });
        self.tell_lookout(&id, "later", &result, by);
        result
    }

    pub fn done(&self, params: Target) -> Result<Value> {
        self.done_by(params, By::default()).map(|(doc, _)| doc)
    }

    /// The Lookout's Done (`by.session` set) is refused for a lineage that
    /// may wait on the user, checked inside the write.
    pub fn done_by(&self, params: Target, by: By) -> Result<(Value, bool)> {
        let id = target(params.session_id.as_ref(), "done")?;
        let result = self.apply(params.if_version, |doc, now| {
            let was_later = doc.map("later").contains_key(&id);
            if doc.map("done").contains_key(&id) && !was_later {
                return Ok(false);
            }
            if by.session.is_some() {
                self.guard_hide(&id, "lookout.triage")?;
            }
            doc.map("later").remove(&id);
            let entry = with_running(json!({"at": now}), self.running(&id));
            doc.map("done").insert(id.clone(), stamped(entry, by));
            cap_newest(doc.map("done"), MAX_ENTRIES, entry_at);
            Ok(true)
        });
        self.tell_lookout(&id, "done", &result, by);
        result
    }

    /// Whether `id` may move to Done because its pull request was merged:
    /// its lineage if so. Not where the user has said otherwise (a pin,
    /// Later or Done stands), and not yet while anything under it works,
    /// waits on the user or failed.
    pub(crate) fn may_finish(&self, id: &str) -> std::result::Result<Vec<String>, Finish> {
        let mut document = self.get();
        self.finishes(
            &mut Doc {
                value: &mut document,
            },
            id,
            now_ms(),
        )
    }

    fn finishes(
        &self,
        doc: &mut Doc,
        id: &str,
        now: i64,
    ) -> std::result::Result<Vec<String>, Finish> {
        doc.expire(now);
        if ["pinned", "later", "done"]
            .iter()
            .any(|key| doc.map(key).contains_key(id))
        {
            return Err(Finish::Leave);
        }
        let observed = self.observed.lock().unwrap();
        // Triage moves lineages: a worker's merge is its parent's business.
        if observed.parents.contains_key(id) {
            return Err(Finish::Leave);
        }
        match observed.at_rest(id) {
            true => Ok(observed.lineage(id)),
            false => Err(Finish::Wait),
        }
    }

    /// Mark `id` Done because its pull request was merged, if it still may
    /// (see [`Self::may_finish`]) and `ready`, asked inside the write with
    /// its lineage, agrees.
    pub(crate) fn finish_merged(
        &self,
        id: &str,
        ready: impl FnOnce(&[String]) -> bool,
    ) -> Result<Finish> {
        let lookout = self.lookout.lock().unwrap().clone();
        let itself = lookout
            .as_ref()
            .is_some_and(|lookout| lookout.lineage_root(id, id).is_none());
        if !valid_id(id) || itself {
            return Ok(Finish::Leave);
        }
        let mut finish = Finish::Leave;
        self.apply(None, |doc, now| {
            match self.finishes(doc, id, now) {
                Ok(lineage) if ready(&lineage) => {}
                Ok(_) => {
                    finish = Finish::Wait;
                    return Ok(false);
                }
                Err(not) => {
                    finish = not;
                    return Ok(false);
                }
            }
            finish = Finish::Moved;
            doc.map("done")
                .insert(id.to_owned(), json!({"at": now, "by": BY_MERGE}));
            cap_newest(doc.map("done"), MAX_ENTRIES, entry_at);
            Ok(true)
        })?;
        Ok(finish)
    }

    /// The user writes to `id`: a Done that only its merge made ends. (Their
    /// client ends their own, see `sessionTriage.restore`.)
    pub(crate) fn user_wrote(&self, id: &str) -> Result<()> {
        let root = self.root(id);
        self.change(None, |doc, now| {
            let merged = |entry: &Value| entry["by"] == BY_MERGE;
            Ok(doc.map("done").get(&root).is_some_and(merged)
                && doc.bring_back(&root, false, now, i64::MAX.into()))
        })?;
        Ok(())
    }

    pub fn restore(&self, params: Target) -> Result<Value> {
        self.restore_by(params, By::default()).map(|(doc, _)| doc)
    }

    pub fn restore_by(&self, params: Target, by: By) -> Result<(Value, bool)> {
        let id = target(params.session_id.as_ref(), "restore")?;
        let result = self.apply(params.if_version, |doc, now| {
            Ok(doc.bring_back(&id, true, now, i64::MAX.into()))
        });
        self.tell_lookout(&id, "restore", &result, by);
        result
    }

    /// `sessionTriage.doneMany`: mark many lineages Done in one change.
    pub fn done_many(&self, params: Many) -> Result<Value> {
        self.many(params, true)
    }

    /// `sessionTriage.restoreMany`: bring many lineages back in one change
    /// (the Undo of a bulk Done).
    pub fn restore_many(&self, params: Many) -> Result<Value> {
        self.many(params, false)
    }

    /// One compare-and-swap write for many ids, each resolved to its lineage
    /// root (as the Lookout counts roots). Ids that are not this hub's
    /// sessions are skipped; Done also skips pinned lineages and those that
    /// may wait on the user (checked inside the write). Returns the document
    /// with `applied` (the roots changed) and `skipped` (`{sessionId,
    /// rootId?, reason}`). At most one publish, and one Lookout event.
    fn many(&self, params: Many, done: bool) -> Result<Value> {
        let method = if done { "doneMany" } else { "restoreMany" };
        let Some(ids) = params.session_ids else {
            bail!("sessionTriage.{method} requires {{ sessionIds }}");
        };
        if ids.is_empty() || ids.len() > MAX_BULK {
            bail!("sessionTriage.{method}: sessionIds takes 1 to {MAX_BULK} ids");
        }
        let lookout = self.lookout.lock().unwrap().clone();
        let mut skipped: Vec<(usize, Value)> = Vec::new();
        let mut roots: Vec<(usize, String, String)> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let held_entry = |id: &str| {
            let document = self.document.lock().unwrap();
            ["later", "done"]
                .iter()
                .any(|key| document[*key].get(id).is_some())
        };
        for (index, value) in ids.iter().enumerate() {
            let Some(id) = value.as_str().map(str::trim).filter(|id| valid_id(id)) else {
                skipped.push((index, json!({"sessionId": value, "reason": skip::INVALID})));
                continue;
            };
            if id.starts_with("hub:") || id.contains(['/', '\\']) {
                skipped.push((index, json!({"sessionId": id, "reason": skip::PEER})));
                continue;
            }
            let walked = self.root(id);
            let root = match &lookout {
                Some(lookout) => lookout.lineage_root(id, &walked),
                None => Some(walked),
            };
            let Some(root) = root else {
                skipped.push((index, json!({"sessionId": id, "reason": skip::LOOKOUT})));
                continue;
            };
            // Restore also brings back an entry held for a session this run
            // has no row for (it may have ended long ago).
            if !self.knows(id) && !(!done && held_entry(id)) {
                skipped.push((index, json!({"sessionId": id, "reason": skip::UNKNOWN})));
                continue;
            }
            if !seen.insert(root.clone()) {
                skipped.push((
                    index,
                    json!({"sessionId": id, "rootId": root, "reason": skip::DUPLICATE}),
                ));
                continue;
            }
            roots.push((index, id.to_owned(), root));
        }
        let mut applied: Vec<String> = Vec::new();
        let (mut document, changed) = self.apply(params.if_version, |doc, now| {
            let (holds, mut running) = match done {
                true => {
                    let observed = self.observed.lock().unwrap();
                    (Some(observed.holds()), observed.running())
                }
                false => (None, BTreeMap::new()),
            };
            for (index, id, root) in &roots {
                let mut skip_as = |reason: &str| {
                    skipped.push((
                        *index,
                        json!({"sessionId": id, "rootId": root, "reason": reason}),
                    ));
                };
                if done {
                    if doc.map("pinned").contains_key(root) {
                        skip_as(skip::PINNED);
                        continue;
                    }
                    match holds.as_ref().unwrap() {
                        None => {
                            skip_as(skip::UNKNOWN_STATE);
                            continue;
                        }
                        Some((blocked, _)) if blocked.contains(root) => {
                            skip_as(skip::NEEDS_YOU);
                            continue;
                        }
                        Some((_, unknown)) if unknown.contains(root) => {
                            skip_as(skip::UNKNOWN_STATE);
                            continue;
                        }
                        Some(_) => {}
                    }
                    let was_later = doc.map("later").remove(root).is_some();
                    if doc.map("done").contains_key(root) && !was_later {
                        skip_as(skip::UNCHANGED);
                        continue;
                    }
                    let entry =
                        with_running(json!({"at": now}), running.remove(root).unwrap_or_default());
                    doc.map("done").insert(root.clone(), entry);
                    applied.push(root.clone());
                } else if doc.bring_back(root, true, now, i64::MAX.into()) {
                    applied.push(root.clone());
                } else {
                    skip_as(skip::UNCHANGED);
                }
            }
            if done {
                cap_newest(doc.map("done"), MAX_ENTRIES, entry_at);
            }
            Ok(!applied.is_empty())
        })?;
        if changed && let Some(lookout) = lookout {
            lookout.triaged_many(if done { "done" } else { "restore" }, &applied);
        }
        document["applied"] = json!(applied);
        // In the order the ids were given.
        skipped.sort_by_key(|(index, _)| *index);
        document["skipped"] = json!(skipped.into_iter().map(|(_, s)| s).collect::<Vec<_>>());
        Ok(document)
    }

    /// The sessions were archived or forgotten: drop every entry for them, so
    /// an invisible pin never counts against the cap.
    pub fn forget(&self, ids: &[String]) {
        if let Err(error) = self.delete(ids) {
            eprintln!("session triage: could not drop hidden sessions: {error}");
        }
    }

    /// As [`Self::forget`]; whether there was an entry. A change that cannot
    /// be saved is not made.
    pub fn delete(&self, ids: &[String]) -> Result<bool> {
        let ids: Vec<&String> = ids.iter().filter(|id| valid_id(id)).collect();
        if ids.is_empty() {
            return Ok(false);
        }
        let (_, changed) = self.apply(None, |doc, _| {
            let mut changed = false;
            for key in MAPS {
                for id in &ids {
                    changed |= doc.map(key).remove(id.as_str()).is_some();
                }
            }
            Ok(changed)
        })?;
        Ok(changed)
    }

    /// Remember a row read at startup without resurfacing anything: its parent,
    /// so an ended middle session still links its children to their root, and
    /// that it was there at startup (see [`Wake::WaitingAtStart`]).
    /// Failures read this way wake nothing until [`Self::wake_learned`], which
    /// needs every row of the lineage.
    pub fn learn(&self, row: &Value) {
        let Some(id) = row_id(row) else {
            return;
        };
        let mut observed = self.observed.lock().unwrap();
        observed.record_parent(id, row);
        observed.note_row(id, row);
        if observed.startup.len() < MAX_TRACKED {
            observed.startup.insert(id.to_owned());
        }
    }

    /// Fold one observed local session row in: a session that newly needs the
    /// user brings its ancestry back. Returns whether the document changed.
    pub fn observe(&self, row: &Value) -> bool {
        let Some(id) = row_id(row) else {
            return false;
        };
        let asked = self.observe_request(id, row);
        // The row may be the last agent a failed ancestor was waiting for.
        let lineage = self.observed.lock().unwrap().ancestry(id);
        self.wake_failed(&lineage) || asked
    }

    /// A linked machine's whole fleet, read rather than sent as it changed.
    ///
    /// What the first read of a run finds waiting may have waited before the
    /// run ([`Wake::WaitingAtStart`]). What a later one finds is news.
    pub(crate) fn read(&self, fleet: &PeerFleet) {
        let own = format!("hub:{}/", fleet.peer);
        // An event that overtook the answer has been observed already.
        let newer: BTreeSet<&str> = fleet
            .since
            .iter()
            .filter(|row| phase(row).is_some())
            .filter_map(row_id)
            .collect();
        {
            let mut observed = self.observed.lock().unwrap();
            let first = observed.peers.insert(fleet.peer.to_owned());
            let mut listed: BTreeSet<&str> = fleet.since.iter().filter_map(row_id).collect();
            listed.extend(fleet.same.iter().map(String::as_str));
            // Every parent before any request: a child can come first.
            for row in &fleet.rows {
                let Some(id) = row_id(row) else { continue };
                listed.insert(id);
                observed.record_parent(id, row);
                if first && !observed.is_known(id) && observed.startup.len() < MAX_TRACKED {
                    observed.startup.insert(id.to_owned());
                }
            }
            // It works for nobody and asks nothing any more. Its parent and
            // its last request stay known, should it be listed again.
            for (id, held) in &mut observed.held {
                if id.starts_with(&own) && !listed.contains(id.as_str()) {
                    (held.ended, held.stopped) = (true, true);
                }
            }
        }
        for row in &fleet.rows {
            if let Some(id) = row_id(row).filter(|id| !newer.contains(id)) {
                self.observe_request(id, row);
            }
        }
        // Once all of it is known: whose agents still work, and whose left.
        self.wake_failed(&self.failures(|id| id.starts_with(&own)));
    }

    /// The machine of each linked session set aside: somebody has to follow
    /// it, or it could not come back.
    pub(crate) fn peers_set_aside(&self) -> BTreeSet<String> {
        let document = self.document.lock().unwrap();
        ["later", "done"]
            .iter()
            .filter_map(|key| document[*key].as_object())
            .flat_map(|entries| entries.keys())
            .filter_map(|id| Some(id.strip_prefix("hub:")?.split_once('/')?.0.to_owned()))
            .collect()
    }

    /// [`Self::wake_failed`] for every session read so far: a row read later
    /// can name the parent an earlier one's lineage was missing.
    pub(crate) fn wake_learned(&self) -> bool {
        self.wake_failed(&self.failures(|_| true))
    }

    /// The sessions of `which` whose last turn needs the user since.
    fn failures(&self, which: impl Fn(&str) -> bool) -> Vec<String> {
        let observed = self.observed.lock().unwrap();
        let failed = |(id, held): (&String, &Held)| held.failed.map(|_| id.clone());
        let held = observed.held.iter().filter(|(id, _)| which(id));
        held.filter_map(failed).collect()
    }

    /// Bring back the ancestry of each of `ids` whose last turn failed or was
    /// cut off after it was set aside. Safe to repeat: a mark set since then
    /// stands. Returns whether the document changed.
    fn wake_failed(&self, ids: &[String]) -> bool {
        let failed: Vec<(String, Vec<String>, i64)> = {
            let observed = self.observed.lock().unwrap();
            ids.iter()
                .filter_map(|id| Some((id.clone(), observed.ancestry(id), observed.failed(id)?)))
                .collect()
        };
        let mut changed = false;
        for (id, chain, at) in failed {
            let before = Before {
                at,
                member: Some(&id),
            };
            if !self.set_aside(&chain, before)
                || self
                    .observed
                    .lock()
                    .unwrap()
                    .delegates(&id, MAX_DELEGATION_DEPTH)
            {
                continue;
            }
            match self.bring_back(&chain, before) {
                Ok(woke) => changed |= woke,
                // The next row of its lineage tries again.
                Err(error) => {
                    eprintln!("session triage: could not resurface a failed session: {error}")
                }
            }
        }
        changed
    }

    /// Whether `before` covers an entry (Later or Done) of any of `chain`: the
    /// write path is skipped when it covers none.
    fn set_aside(&self, chain: &[String], before: Before) -> bool {
        let document = self.document.lock().unwrap();
        ["done", "later"].iter().any(|key| {
            chain
                .iter()
                .any(|id| document[*key].get(id).is_some_and(|e| before.covers(e)))
        })
    }

    /// Clear the Later and Done `before` covers for each of `chain`, and tell
    /// the Lookout. Returns whether the document changed.
    fn bring_back(&self, chain: &[String], before: Before) -> Result<bool> {
        let mut cleared = Vec::new();
        let (_, changed) = self.apply(None, |doc, now| {
            for id in chain {
                if doc.bring_back(id, true, now, before) {
                    cleared.push(id.clone());
                }
            }
            Ok(!cleared.is_empty())
        })?;
        let lookout = self.lookout.lock().unwrap().clone();
        if changed && let Some(lookout) = lookout {
            for id in cleared.iter().filter(|id| !of_peer(id)) {
                lookout.triaged(id, &self.root(id), "resurfaced", true, None, None);
            }
        }
        Ok(changed)
    }

    /// [`Self::observe`] for a request the row waits on.
    fn observe_request(&self, id: &str, row: &Value) -> bool {
        let (wake, chain, before) = {
            let mut observed = self.observed.lock().unwrap();
            observed.record_parent(id, row);
            observed.note_row(id, row);
            let Some(phase) = phase(row) else {
                return false;
            };
            let now = Seen {
                phase,
                request: (phase == Phase::Blocked).then(|| request_key(row)),
            };
            if observed.sessions.len() >= MAX_TRACKED && !observed.sessions.contains_key(id) {
                observed.sessions.clear();
            }
            let read_at_startup = observed.startup.remove(id);
            let before = observed.sessions.insert(id.to_owned(), now.clone());
            let Some(wake) = wake(before.as_ref(), &now, read_at_startup) else {
                return false;
            };
            (wake, observed.ancestry(id), (before, read_at_startup))
        };
        let set_before = match wake {
            Wake::WaitingAtStart => self.started,
            _ => i64::MAX,
        };
        if !self.set_aside(&chain, set_before.into()) {
            return false;
        }
        match self.bring_back(&chain, set_before.into()) {
            Ok(changed) => changed,
            Err(error) => {
                // Not saved: forget this sighting so the next row retries it.
                let mut observed = self.observed.lock().unwrap();
                let (before, read_at_startup) = before;
                match before {
                    Some(before) => observed.sessions.insert(id.to_owned(), before),
                    None => observed.sessions.remove(id),
                };
                if read_at_startup {
                    observed.startup.insert(id.to_owned());
                }
                eprintln!("session triage: could not resurface a session: {error}");
                false
            }
        }
    }

    /// Apply `edit`; when it reports a change, bump the version, persist,
    /// then publish. Expired Later entries are folded in with any accepted
    /// change. Returns the current document either way.
    fn change(
        &self,
        if_version: Option<i64>,
        edit: impl FnOnce(&mut Doc, i64) -> Result<bool>,
    ) -> Result<Value> {
        self.apply(if_version, edit).map(|(document, _)| document)
    }

    /// [`Self::change`], also saying whether the edit was accepted.
    fn apply(
        &self,
        if_version: Option<i64>,
        edit: impl FnOnce(&mut Doc, i64) -> Result<bool>,
    ) -> Result<(Value, bool)> {
        let mut document = self.document.lock().unwrap();
        let version = document["version"].as_i64().unwrap_or(0);
        if let Some(expected) = if_version
            && expected != version
        {
            bail!("sessionTriage: version conflict (expected {expected}, current {version})");
        }
        let now = now_ms();
        let mut next = document.clone();
        for key in MAPS {
            if !next[key].is_object() {
                next[key] = json!({});
            }
        }
        let mut doc = Doc { value: &mut next };
        if !edit(&mut doc, now)? {
            return Ok((document.clone(), false));
        }
        // Prune first: an expiry stamps `until`, however old, for sorting.
        doc.prune_resurfaced(now);
        doc.expire(now);
        next["version"] = json!(version.saturating_add(1));
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &next, false)?;
        }
        *document = next;
        if let Some(hub) = &self.hub
            && let Err(error) =
                hub.publish(Event::new("sessionTriage.changed", "hub", document.clone()))
        {
            eprintln!(
                "session triage: version {} is committed but its change event could not be queued: {error}",
                document["version"]
            );
        }
        Ok((document.clone(), true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::params::parse;

    fn row(id: &str, mode: &str) -> Value {
        json!({"sessionId": id, "mode": mode})
    }

    fn child(id: &str, parent: &str, mode: &str) -> Value {
        json!({"sessionId": id, "parentSessionId": parent, "mode": mode})
    }

    fn blocked(id: &str) -> Value {
        json!({"sessionId": id, "mode": "input", "pendingApproval": {"toolName": "Bash"}})
    }

    fn target(id: &str) -> Target {
        parse(json!({"sessionId": id})).unwrap()
    }

    fn target_later(id: &str) -> Later {
        parse(json!({"sessionId": id, "until": now_ms() + 3_600_000})).unwrap()
    }

    fn version(t: &SessionTriage) -> i64 {
        t.get()["version"].as_i64().unwrap()
    }

    #[test]
    fn a_pinned_a_postponed_and_a_waiting_session_are_wanted() {
        let t = SessionTriage::open(None, None);
        t.pin(target("pinned")).unwrap();
        t.later(target_later("later")).unwrap();
        t.done(target("done")).unwrap();
        assert_eq!(
            t.kept_roots(),
            ["later", "pinned"].map(str::to_owned).into()
        );
        // Its time has come: the user is shown it again, and that is all.
        t.document.lock().unwrap()["later"]["later"]["until"] = json!(now_ms() - 1);
        assert_eq!(t.kept_roots(), ["pinned".to_owned()].into());
        t.observe(&blocked("asks"));
        t.observe(&child("works", "asks", "streaming"));
        assert_eq!(t.waiting(), ["asks".to_owned()].into());
        assert_eq!(t.parents()["works"], "asks");
    }

    #[test]
    fn pins_append_reorder_and_unpin() {
        let t = SessionTriage::open(None, None);
        t.pin(target("a")).unwrap();
        t.pin(target("b")).unwrap();
        t.pin(target("c")).unwrap();
        // Pinning again is a no-op.
        assert_eq!(t.pin(target("a")).unwrap()["version"], 3);
        let doc = t
            .reorder(parse(json!({"sessionIds": ["c", "ghost", "a"]})).unwrap())
            .unwrap();
        let order = |doc: &Value, id: &str| doc["pinned"][id]["order"].as_i64().unwrap();
        // Named first, the rest keep their order after them, unknown ids ignored.
        assert_eq!(
            (order(&doc, "c"), order(&doc, "a"), order(&doc, "b")),
            (0, 1, 2)
        );
        assert!(doc["pinned"].get("ghost").is_none());
        // The same order again changes nothing.
        let same = t
            .reorder(parse(json!({"sessionIds": ["c", "a", "b"]})).unwrap())
            .unwrap();
        assert_eq!(same["version"], doc["version"]);
        let doc = t.unpin(target("c")).unwrap();
        assert!(doc["pinned"].get("c").is_none());
        assert!(t.unpin(target("c")).is_ok());
        // A new pin goes after the current last one.
        let doc = t.pin(target("d")).unwrap();
        assert!(order(&doc, "d") > order(&doc, "b"));
    }

    #[test]
    fn later_and_done_exclude_each_other_and_restore_resurfaces() {
        let t = SessionTriage::open(None, None);
        let until = now_ms() + 3_600_000;
        t.later(parse(json!({"sessionId": "a", "until": until})).unwrap())
            .unwrap();
        assert_eq!(t.get()["later"]["a"]["until"], until);
        let doc = t.done(target("a")).unwrap();
        assert!(doc["later"].get("a").is_none() && doc["done"]["a"]["at"].is_i64());
        // Indefinite Later replaces Done.
        let doc = t
            .later(parse(json!({"sessionId": "a", "until": null})).unwrap())
            .unwrap();
        assert!(doc["done"].get("a").is_none() && doc["later"]["a"]["until"].is_null());
        let doc = t.restore(target("a")).unwrap();
        assert!(doc["later"].get("a").is_none());
        assert!(doc["resurfaced"]["a"].is_i64());
        // Restoring something not set aside is a no-op.
        let v = version(&t);
        t.restore(target("a")).unwrap();
        assert_eq!(version(&t), v);
        // A time centuries ahead is refused; null says "until brought back".
        assert!(
            t.later(parse(json!({"sessionId": "a", "until": i64::MAX})).unwrap())
                .is_err()
        );
        // A past time is refused.
        assert!(
            t.later(parse(json!({"sessionId": "a", "until": 1})).unwrap())
                .is_err()
        );
    }

    #[test]
    fn if_version_refuses_a_stale_writer() {
        let t = SessionTriage::open(None, None);
        t.pin(target("a")).unwrap();
        let error = t
            .pin(parse(json!({"sessionId": "b", "ifVersion": 0})).unwrap())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("sessionTriage: version conflict")
        );
        assert!(t.get()["pinned"].get("b").is_none());
        t.pin(parse(json!({"sessionId": "b", "ifVersion": 1})).unwrap())
            .unwrap();
        assert!(t.get()["pinned"]["b"].is_object());
    }

    #[test]
    fn a_new_request_brings_back_the_whole_ancestry() {
        let t = SessionTriage::open(None, None);
        let until = now_ms() + 3_600_000;
        t.later(parse(json!({"sessionId": "root", "until": until})).unwrap())
            .unwrap();
        t.done(target("other")).unwrap();
        t.observe(&row("root", "input"));
        t.observe(&child("mid", "root", "responding"));
        t.observe(&child("leaf", "mid", "responding"));
        // A worker asking for approval wakes its root's Later.
        assert!(t.observe(&json!({
            "sessionId": "leaf", "parentSessionId": "mid", "mode": "approval",
            "pendingApproval": {"toolName": "Bash"}
        })));
        let doc = t.get();
        assert!(doc["later"].get("root").is_none());
        assert!(doc["resurfaced"]["root"].is_i64());
        // Unrelated lineages stay put.
        assert!(doc["done"]["other"].is_object());
    }

    #[test]
    fn only_new_events_resurface() {
        let t = SessionTriage::open(None, None);
        let until = now_ms() + 3_600_000;
        // Already waiting when first seen, then set aside: "ask me later".
        t.observe(&blocked("a"));
        t.later(parse(json!({"sessionId": "a", "until": until})).unwrap())
            .unwrap();
        assert!(!t.observe(&blocked("a")));
        assert!(t.get()["later"]["a"].is_object());
        // A normal finish does not end Later.
        t.observe(&row("b", "responding"));
        t.later(parse(json!({"sessionId": "b", "until": until})).unwrap())
            .unwrap();
        assert!(!t.observe(&row("b", "input")));
        assert!(t.get()["later"]["b"].is_object());
        // ...nor does a new turn, and neither does it end Done: turns are
        // mostly hub- or agent-driven, and a client restores on a user send.
        assert!(!t.observe(&row("b", "responding")));
        assert!(t.get()["later"]["b"].is_object());
        t.observe(&row("c", "input"));
        t.done(target("c")).unwrap();
        assert!(!t.observe(&row("c", "responding")));
        assert!(t.get()["done"]["c"].is_object());
        // And when it newly needs the user.
        t.observe(&row("d", "responding"));
        t.done(target("d")).unwrap();
        assert!(t.observe(&blocked("d")));
        assert!(t.get()["done"].get("d").is_none());
    }

    /// `row` at rest after a turn that ended as `outcome` at `at`.
    fn ended_turn(mut row: Value, outcome: &str, at: i64) -> Value {
        row["lastTurn"] = json!({"outcome": outcome, "at": at});
        row
    }

    #[test]
    fn a_failure_brings_back_a_lineage_set_aside_before_it() {
        for (outcome, wakes) in [
            ("failed", true),
            ("sign_in", true),
            ("interrupted", true),
            ("blocked", true),
            // A limit lifts by itself, and a stop was somebody's choice.
            ("limit", false),
            ("stopped", false),
            ("finished", false),
        ] {
            let t = SessionTriage::open(None, None);
            t.observe(&row("root", "input"));
            t.observe(&child("leaf", "root", "responding"));
            t.later(target_later("root")).unwrap();
            t.done(target("leaf")).unwrap();
            t.observe(&ended_turn(
                child("leaf", "root", "input"),
                outcome,
                now_ms() + 1,
            ));
            let doc = t.get();
            assert_eq!(doc["later"].get("root").is_none(), wakes, "{outcome}");
            assert_eq!(doc["done"].get("leaf").is_none(), wakes, "{outcome}");
            assert_eq!(doc["resurfaced"].get("root").is_some(), wakes, "{outcome}");
        }
    }

    #[test]
    fn a_failure_set_aside_stays_there_until_the_next_one() {
        let t = SessionTriage::open(None, None);
        let failed = now_ms() - 10;
        t.observe(&row("a", "responding"));
        t.observe(&ended_turn(row("a", "input"), "failed", failed));
        t.later(target_later("a")).unwrap();
        // Republished, as a stopped row too, and read again at a restart.
        assert!(!t.observe(&ended_turn(row("a", "input"), "failed", failed)));
        assert!(!t.observe(&ended_turn(row("a", "stopped"), "failed", failed)));
        t.learn(&ended_turn(row("a", "stopped"), "failed", failed));
        assert!(!t.wake_failed(&["a".into()]));
        assert!(t.get()["later"]["a"].is_object());
        // It goes on, and fails again.
        assert!(!t.observe(&row("a", "responding")));
        assert!(t.observe(&ended_turn(row("a", "input"), "failed", now_ms() + 1)));
        assert!(t.get()["later"].get("a").is_none());
    }

    #[test]
    fn a_failure_waits_for_the_agents_still_at_work() {
        let t = SessionTriage::open(None, None);
        t.observe(&row("root", "responding"));
        t.observe(&child("mid", "root", "input"));
        t.observe(&child("leaf", "mid", "responding"));
        t.done(target("root")).unwrap();
        let mut failed = ended_turn(row("root", "input"), "failed", now_ms() + 1);
        failed["subagents"] = json!([{"id": "s", "status": "running"}]);
        assert!(!t.observe(&failed), "its own subagent");
        failed["subagents"] = json!([{"id": "s", "status": "completed"}]);
        assert!(!t.observe(&failed), "a session under it");
        // The last of them ends: its results may not have reached the root.
        assert!(t.observe(&child("leaf", "mid", "input")));
        assert!(t.get()["done"].get("root").is_none());
    }

    #[test]
    fn a_turn_cut_off_with_the_last_run_wakes_its_lineage_at_startup() {
        let t = SessionTriage::open(None, None);
        t.later(target_later("root")).unwrap();
        t.done(target("over")).unwrap();
        t.learn(&row("root", "stopped"));
        t.learn(&ended_turn(
            child("leaf", "root", "stopped"),
            "interrupted",
            now_ms() + 1,
        ));
        // The user ended this one: its row no longer says how a turn went.
        t.learn(&row("over", "stopped"));
        assert!(t.wake_learned());
        let doc = t.get();
        assert!(doc["later"].get("root").is_none() && doc["done"]["over"].is_object());
    }

    #[test]
    fn a_turn_running_when_set_aside_wakes_however_old_its_end_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("triage.json");
        let t = SessionTriage::open(Some(path.clone()), None);
        t.observe(&row("root", "input"));
        t.observe(&child("leaf", "root", "responding"));
        t.observe(&row("other", "input"));
        t.later(target_later("root")).unwrap();
        t.done(target("other")).unwrap();
        assert_eq!(t.get()["later"]["root"]["running"], json!(["leaf", "root"]));
        assert!(t.get()["done"]["other"].get("running").is_none());
        // The machine went down; the silent build had said nothing for an hour.
        let long_ago = now_ms() - 3_600_000;
        let restart = || {
            let t = SessionTriage::open(Some(path.clone()), None);
            t.learn(&ended_turn(row("other", "stopped"), "failed", long_ago));
            t.learn(&ended_turn(row("root", "stopped"), "finished", long_ago));
            let leaf = child("leaf", "root", "stopped");
            t.learn(&ended_turn(leaf, "interrupted", long_ago));
            let woke = t.wake_learned();
            (t, woke)
        };
        let (t, woke) = restart();
        assert!(woke && t.get()["later"].get("root").is_none());
        assert!(t.get()["done"]["other"].is_object(), "failed before it");
        // Nor does a request that went down with its session keep it hidden.
        t.observe(&row("asks", "approval"));
        t.later(target_later("asks")).unwrap();
        assert_eq!(t.get()["later"]["asks"]["running"], json!(["asks"]));
        // Set aside knowing it: no later restart brings it back.
        t.later(target_later("root")).unwrap();
        assert!(!restart().1);
    }

    #[test]
    fn a_paired_workers_row_counts_by_its_ambient_state() {
        let t = SessionTriage::open(None, None);
        t.done(target("root")).unwrap();
        // Its machine is away: no mode.
        t.learn(&json!({"sessionId": "leaf", "parentSessionId": "root", "ambientState": "idle"}));
        assert!(t.observe(&ended_turn(row("root", "input"), "failed", now_ms() + 1)));
        t.later(target_later("root")).unwrap();
        assert!(t.get()["later"]["root"].get("running").is_none());
    }

    #[test]
    fn a_failure_still_covered_by_agents_when_set_aside_shows_when_they_end() {
        let t = SessionTriage::open(None, None);
        let failed = || ended_turn(row("root", "input"), "failed", now_ms() - 60_000);
        t.observe(&failed());
        t.observe(&child("leaf", "root", "responding"));
        t.later(target_later("root")).unwrap();
        assert!(!t.observe(&failed()));
        assert!(t.observe(&child("leaf", "root", "input")));
        assert!(t.get()["later"].get("root").is_none());
    }

    #[test]
    fn a_parent_read_after_the_failure_still_wakes() {
        let t = SessionTriage::open(None, None);
        t.later(target_later("root")).unwrap();
        t.learn(&ended_turn(
            child("leaf", "mid", "stopped"),
            "interrupted",
            now_ms() + 1,
        ));
        assert!(!t.wake_learned());
        t.learn(&child("mid", "root", "stopped"));
        assert!(t.wake_learned());
    }

    #[test]
    fn a_whole_row_without_a_turn_end_forgets_the_failure() {
        let t = SessionTriage::open(None, None);
        let ahead = now_ms() + 60_000;
        t.observe(&ended_turn(row("a", "input"), "failed", ahead));
        // A partial row does not say; a whole one does.
        t.observe(&row("a", "input"));
        let settled = json!({"sessionId": "a", "mode": "stopped", "compacting": false});
        t.observe(&settled);
        t.done(target("a")).unwrap();
        assert!(!t.observe(&settled));
        assert!(t.get()["done"]["a"].is_object());
        t.observe(&ended_turn(row("a", "input"), "failed", ahead));
        assert!(t.get()["done"].get("a").is_none());
    }

    #[test]
    fn expired_later_moves_to_resurfaced_on_the_next_change() {
        let t = SessionTriage::open(None, None);
        {
            let mut doc = t.document.lock().unwrap();
            doc["later"]["old"] = json!({"until": now_ms() - 1_000, "at": 1});
        }
        let doc = t.pin(target("x")).unwrap();
        assert!(doc["later"].get("old").is_none());
        assert!(doc["resurfaced"]["old"].as_i64().unwrap() < now_ms());
    }

    #[test]
    fn persists_across_reopen_and_sanitizes_bad_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-triage.json");
        let t = SessionTriage::open(Some(path.clone()), None);
        t.pin(target("a")).unwrap();
        t.done(target("b")).unwrap();
        let reopened = SessionTriage::open(Some(path.clone()), None);
        assert_eq!(reopened.get(), t.get());
        assert!(reopened.pin(parse(json!({})).unwrap()).is_err());
        assert!(
            reopened
                .done(parse(json!({"sessionId": ""})).unwrap())
                .is_err()
        );
        assert!(
            reopened
                .reorder(parse(json!({"sessionIds": ["ok", ""]})).unwrap())
                .is_err()
        );
        std::fs::write(
            &path,
            br#"{"version":-2,"pinned":{"p":{"order":0,"at":1},"bad":{"order":"x"}},
                "later":{"l":{"until":null,"at":5},"both":{"until":9000000000000000,"at":7},"x":{"until":"soon","at":1}},
                "done":{"d":{"at":3},"both":{"at":6}},"resurfaced":{"r":4,"":1,"s":"no"}}"#,
        )
        .unwrap();
        let doc = SessionTriage::open(Some(path), None).get();
        assert_eq!(doc["version"], 0);
        assert_eq!(doc["pinned"], json!({"p":{"order":0,"at":1}}));
        // `both`: the newer decision (Later at 7) wins over Done at 6.
        assert!(doc["later"]["both"].is_object() && doc["done"].get("both").is_none());
        assert!(doc["later"].get("x").is_none() && doc["later"]["l"]["until"].is_null());
        assert_eq!(doc["resurfaced"], json!({"r":4}));
    }

    fn question(id: &str, text: &str) -> Value {
        json!({"sessionId": id, "mode": "question", "pendingQuestions": [{"question": text}]})
    }

    #[test]
    fn a_request_replacing_another_resurfaces_but_a_republish_does_not() {
        let t = SessionTriage::open(None, None);
        t.observe(&row("a", "responding"));
        t.observe(&question("a", "which branch?"));
        t.later(parse(json!({"sessionId": "a", "until": null})).unwrap())
            .unwrap();
        // The same question again is not new.
        assert!(!t.observe(&question("a", "which branch?")));
        assert!(t.get()["later"]["a"].is_object());
        // Answered, and the next question arrives with no turn in between.
        assert!(t.observe(&question("a", "which remote?")));
        assert!(t.get()["later"].get("a").is_none());
    }

    #[test]
    fn a_new_session_already_waiting_wakes_its_root() {
        let t = SessionTriage::open(None, None);
        t.observe(&row("root", "input"));
        t.later(parse(json!({"sessionId": "root", "until": null})).unwrap())
            .unwrap();
        // Spawned after the Later, its first row with a phase is a request.
        assert!(t.observe(&json!({
            "sessionId": "w", "parentSessionId": "root", "mode": "approval",
            "pendingApproval": {"toolName": "Bash", "requestId": "r1"}
        })));
        assert!(t.get()["later"].get("root").is_none());
    }

    #[test]
    fn a_request_pending_at_startup_wakes_only_older_entries() {
        let t = SessionTriage::open(None, None);
        {
            let mut doc = t.document.lock().unwrap();
            doc["later"]["old"] = json!({"until": null, "at": t.started - 1});
        }
        t.done(target("new")).unwrap();
        // Startup reads both rows (learn), then observes them, as prime does.
        for id in ["old", "new"] {
            t.learn(&blocked(id));
        }
        assert!(t.observe(&blocked("old")));
        assert!(!t.observe(&blocked("new")));
        let doc = t.get();
        assert!(doc["later"].get("old").is_none() && doc["done"]["new"].is_object());
        // Seen once, the same request again is not new.
        t.later(parse(json!({"sessionId": "old", "until": null})).unwrap())
            .unwrap();
        assert!(!t.observe(&blocked("old")));
    }

    #[test]
    fn learned_rows_link_an_ended_middle_session_to_its_root() {
        let t = SessionTriage::open(None, None);
        t.done(target("root")).unwrap();
        t.learn(&child("mid", "root", "stopped"));
        t.learn(&child("leaf", "mid", "input"));
        // Learning never resurfaces.
        assert!(t.get()["done"]["root"].is_object());
        assert!(!t.observe(&child("leaf", "mid", "input")));
        assert!(t.observe(&json!({
            "sessionId": "leaf", "parentSessionId": "mid", "mode": "question",
            "pendingQuestions": [{"question": "ok?"}]
        })));
        assert!(t.get()["done"].get("root").is_none());
    }

    #[test]
    fn forget_drops_every_entry_and_old_stamps_expire() {
        let t = SessionTriage::open(None, None);
        t.pin(target("a")).unwrap();
        t.done(target("a")).unwrap();
        t.pin(target("b")).unwrap();
        let v = version(&t);
        t.forget(&["a".into(), "ghost".into()]);
        let doc = t.get();
        assert_eq!(doc["version"], v + 1);
        assert!(doc["pinned"].get("a").is_none() && doc["done"].get("a").is_none());
        assert!(doc["pinned"]["b"].is_object());
        // Forgetting what is not there publishes nothing.
        t.forget(&["ghost".into()]);
        assert_eq!(version(&t), v + 1);
        {
            let mut doc = t.document.lock().unwrap();
            doc["resurfaced"]["stale"] = json!(now_ms() - RESURFACED_KEEP_MS - 1);
            doc["resurfaced"]["fresh"] = json!(now_ms());
        }
        let doc = t.pin(target("c")).unwrap();
        assert!(doc["resurfaced"].get("stale").is_none() && doc["resurfaced"]["fresh"].is_i64());
    }

    #[test]
    fn a_linked_machines_session_comes_back_when_it_needs_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let open = || SessionTriage::open(Some(dir.path().join("t.json")), None);
        let t = open();
        assert_eq!(t.get()["linked"], true);
        let kid = |mode| child("hub:desk/kid", "hub:desk/lead", mode);
        let asks = || {
            let mut row = blocked("hub:desk/kid");
            row["parentSessionId"] = json!("hub:desk/lead");
            row
        };
        let done = |t: &SessionTriage| t.get()["done"]["hub:desk/lead"].is_object();
        let lead = || row("hub:desk/lead", "idle");
        t.read(&desk([kid("working"), lead()]));
        t.done(target("hub:desk/lead")).unwrap();
        assert_eq!(t.peers_set_aside(), ["desk".to_owned()].into());
        // Another hub's session of the same id is another session.
        t.observe(&blocked("lead"));
        t.read(&desk([kid("working"), lead()]));
        assert!(done(&t));
        // Its worker asks, which a read after a lost link says too.
        t.read(&desk([asks(), lead()]));
        assert!(!done(&t));
        assert!(t.peers_set_aside().is_empty());
        // What it already asked when it was set aside is not news.
        t.done(target("hub:desk/lead")).unwrap();
        t.read(&desk([asks(), lead()]));
        assert!(done(&t));
        t.restore(target("hub:desk/lead")).unwrap();
        t.read(&desk([kid("working"), lead()]));
        t.done(target("hub:desk/lead")).unwrap();
        // It asks while this hub is off.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let t = open();
        assert!(done(&t));
        t.read(&desk([asks(), lead()]));
        assert!(!done(&t));
    }

    /// `desk`'s whole fleet, read with no event on the way.
    fn desk<const N: usize>(rows: [Value; N]) -> PeerFleet<'static> {
        PeerFleet {
            peer: "desk",
            rows: rows.into(),
            same: vec![],
            since: vec![],
        }
    }

    #[test]
    fn a_linked_worker_first_seen_asking_is_news_after_the_first_read() {
        let t = SessionTriage::open(None, None);
        let lead = || row("hub:desk/lead", "idle");
        let asks = |id: &str| {
            let mut row = blocked(id);
            row["parentSessionId"] = json!("hub:desk/lead");
            row
        };
        // Set aside this run, by a client that saw the question: it stays.
        t.done(target("hub:desk/lead")).unwrap();
        t.read(&desk([asks("hub:desk/old"), lead()]));
        assert!(t.get()["done"]["hub:desk/lead"].is_object());
        // Started and asking while the link was lost.
        t.read(&desk([asks("hub:desk/new"), asks("hub:desk/old"), lead()]));
        assert!(t.get()["done"]["hub:desk/lead"].is_null());
    }

    #[test]
    fn a_linked_worker_no_longer_listed_holds_no_failure_back() {
        let t = SessionTriage::open(None, None);
        let kid = || child("hub:desk/kid", "hub:desk/lead", "working");
        let failed = || {
            let at = now_ms() + 1_000;
            ended_turn(row("hub:desk/lead", "idle"), "failed", at)
        };
        let done = || t.get()["done"]["hub:desk/lead"].is_object();
        t.read(&desk([kid(), row("hub:desk/lead", "idle")]));
        t.done(target("hub:desk/lead")).unwrap();
        t.read(&desk([failed(), kid()]));
        assert!(done(), "its worker still works");
        // As it was, so named and not sent: still at work.
        t.read(&PeerFleet {
            same: vec!["hub:desk/kid".into(), "hub:desk/lead".into()],
            ..desk([])
        });
        assert!(done());
        t.read(&PeerFleet {
            same: vec!["hub:desk/lead".into()],
            ..desk([])
        });
        assert!(!done());
    }

    #[test]
    fn a_linked_read_older_than_an_event_undoes_nothing() {
        let t = SessionTriage::open(None, None);
        let lead = |mode| row("hub:desk/lead", mode);
        t.read(&desk([lead("working")]));
        t.observe(&blocked("hub:desk/lead"));
        t.done(target("hub:desk/lead")).unwrap();
        t.read(&PeerFleet {
            since: vec![blocked("hub:desk/lead")],
            ..desk([lead("working")])
        });
        t.read(&desk([blocked("hub:desk/lead")]));
        assert!(t.get()["done"]["hub:desk/lead"].is_object());
    }

    /// Writes down what the Lookout is told.
    #[derive(Default)]
    struct Told(Mutex<Vec<String>>);
    impl LookoutObserver for Told {
        fn observe(&self, _: &Value, _: &str) {}
        fn learn(&self, _: &Value) {}
        fn triaged(
            &self,
            id: &str,
            _: &str,
            action: &str,
            _: bool,
            _: Option<&str>,
            _: Option<&str>,
        ) {
            self.0.lock().unwrap().push(format!("{action} {id}"));
        }
        fn forget(&self, _: &[String]) {}
        fn user_message(
            &self,
            _: &str,
            _: &str,
        ) -> Option<crate::services::sessions::fleet_hooks::LookoutDelivery> {
            None
        }
        fn delivered(&self, _: &str, _: i64, _: &str) {}
    }

    #[test]
    fn the_lookout_is_not_told_of_a_linked_machines_marks() {
        let t = SessionTriage::open(None, None);
        let told = std::sync::Arc::new(Told::default());
        t.set_lookout(told.clone());
        for id in ["hub:desk/s", "s"] {
            t.observe(&row(id, "idle"));
            t.pin(target(id)).unwrap();
            t.done(target(id)).unwrap();
            t.observe(&blocked(id));
            assert!(t.get()["done"][id].is_null());
        }
        assert_eq!(*told.0.lock().unwrap(), ["pin s", "done s", "resurfaced s"]);
    }

    #[test]
    fn huge_counters_from_disk_cannot_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-triage.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"version":{max},"pinned":{{"p":{{"order":{max},"at":1}}}}}}"#,
                max = i64::MAX
            ),
        )
        .unwrap();
        let t = SessionTriage::open(Some(path), None);
        let doc = t.pin(target("q")).unwrap();
        assert!(
            doc["pinned"]["q"]["order"].as_i64().unwrap()
                > doc["pinned"]["p"]["order"].as_i64().unwrap()
        );
        assert_eq!(doc["version"], MAX_COUNTER + 1);
    }

    fn many(ids: Value) -> Many {
        parse(json!({"sessionIds": ids})).unwrap()
    }

    fn lookout_by() -> By<'static> {
        By {
            session: Some("lookout-1"),
            reason: Some("You said the docs work is finished."),
        }
    }

    fn reasons(doc: &Value) -> Vec<(String, String)> {
        doc["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["sessionId"]
                        .as_str()
                        .map_or_else(|| s["sessionId"].to_string(), str::to_owned),
                    s["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn done_many_resolves_roots_and_skips_what_it_must_not_hide() {
        let t = SessionTriage::open(None, None);
        for row in [
            row("a", "idle"),
            child("a1", "a", "idle"),
            row("b", "idle"),
            row("pinned", "idle"),
            row("asks", "idle"),
            child("asks-1", "asks", "approval"),
            row("old", "stopped"),
            row("held", "idle"),
        ] {
            t.observe(&row);
        }
        t.pin(target("pinned")).unwrap();
        t.done(target("held")).unwrap();
        let before = version(&t);
        let doc = t
            .done_many(many(json!([
                "a1",
                "a",
                "b",
                "pinned",
                "asks",
                "old",
                "held",
                "nobody",
                "hub:desk/x",
                7
            ])))
            .unwrap();
        // One write for the whole call.
        assert_eq!(doc["version"], before + 1);
        assert_eq!(doc["applied"], json!(["a", "b", "old"]));
        for root in ["a", "b", "old"] {
            assert!(doc["done"][root].is_object(), "{root}");
            // A user's Done carries no attribution.
            assert!(doc["done"][root].get("by").is_none());
        }
        assert!(doc["done"].get("a1").is_none());
        let skipped = reasons(&doc);
        for (id, reason) in [
            ("a", skip::DUPLICATE),
            ("pinned", skip::PINNED),
            ("asks", skip::NEEDS_YOU),
            ("held", skip::UNCHANGED),
            ("nobody", skip::UNKNOWN),
            ("hub:desk/x", skip::PEER),
            ("7", skip::INVALID),
        ] {
            assert!(
                skipped.contains(&(id.to_owned(), reason.to_owned())),
                "{id}: {skipped:?}"
            );
        }
        // The duplicate names the root it shares.
        let duplicate = doc["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["reason"] == skip::DUPLICATE)
            .unwrap();
        assert_eq!(duplicate["rootId"], "a");
        // Nothing to do: no write at all.
        let again = t.done_many(many(json!(["a", "nobody"]))).unwrap();
        assert_eq!(again["version"], doc["version"]);
        assert_eq!(again["applied"], json!([]));
    }

    #[test]
    fn bulk_calls_compare_and_swap_and_check_their_bounds() {
        let t = SessionTriage::open(None, None);
        t.observe(&row("a", "idle"));
        let stale = t
            .done_many(parse(json!({"sessionIds": ["a"], "ifVersion": 9})).unwrap())
            .unwrap_err();
        assert!(stale.to_string().contains("version conflict"), "{stale}");
        assert!(t.get()["done"].get("a").is_none());
        assert!(t.done_many(many(json!([]))).is_err());
        assert!(t.restore_many(Many::default()).is_err());
        let too_many: Vec<String> = (0..=MAX_BULK).map(|i| format!("s{i}")).collect();
        assert!(t.done_many(many(json!(too_many))).is_err());
        let doc = t
            .done_many(parse(json!({"sessionIds": ["a"], "ifVersion": 0})).unwrap())
            .unwrap();
        assert_eq!(doc["applied"], json!(["a"]));
    }

    #[test]
    fn restore_many_undoes_a_bulk_done_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-triage.json");
        let t = SessionTriage::open(Some(path.clone()), None);
        for id in ["a", "b", "c"] {
            t.observe(&row(id, "idle"));
        }
        let done = t.done_many(many(json!(["a", "b"]))).unwrap();
        let reopened = SessionTriage::open(Some(path.clone()), None);
        assert!(reopened.get()["done"]["a"].is_object() && reopened.get()["done"]["b"].is_object());
        // A later hub run has no row for `b`: its held entry still restores.
        reopened.observe(&row("a", "idle"));
        let undone = reopened
            .restore_many(many(done["applied"].clone()))
            .unwrap();
        assert_eq!(undone["applied"], json!(["a", "b"]));
        assert!(undone["done"].as_object().unwrap().is_empty());
        assert!(undone["resurfaced"]["a"].is_i64() && undone["resurfaced"]["b"].is_i64());
        assert_eq!(
            reasons(&reopened.restore_many(many(json!(["a", "c"]))).unwrap()),
            vec![
                ("a".to_owned(), skip::UNCHANGED.to_owned()),
                ("c".to_owned(), skip::UNKNOWN.to_owned())
            ]
        );
        let disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(disk["done"].as_object().unwrap().is_empty());
        assert!(
            disk.get("applied").is_none(),
            "the reply's lists are not stored"
        );
    }

    #[test]
    fn the_lookouts_entries_carry_its_reason_until_they_go() {
        let t = SessionTriage::open(None, None);
        for id in ["a", "b", "c"] {
            t.observe(&row(id, "idle"));
        }
        let (doc, applied) = t.done_by(target("a"), lookout_by()).unwrap();
        assert!(applied);
        assert_eq!(doc["done"]["a"]["by"], BY_LOOKOUT);
        assert_eq!(
            doc["done"]["a"]["reason"],
            "You said the docs work is finished."
        );
        let (doc, _) = t.pin_by(target("b"), lookout_by()).unwrap();
        assert_eq!(doc["pinned"]["b"]["by"], BY_LOOKOUT);
        let later: Later = parse(json!({"sessionId": "c", "until": null})).unwrap();
        let (doc, _) = t.later_by(later, lookout_by()).unwrap();
        assert_eq!(
            doc["later"]["c"]["reason"],
            "You said the docs work is finished."
        );
        // The user's own changes carry none.
        let doc = t
            .later(parse(json!({"sessionId": "c", "until": now_ms() + 60_000})).unwrap())
            .unwrap();
        assert!(doc["later"]["c"].get("by").is_none());
        // A reorder keeps it; an unpin and a restore drop the entry with it.
        let doc = t
            .reorder(parse(json!({"sessionIds": ["b"]})).unwrap())
            .unwrap();
        assert_eq!(doc["pinned"]["b"]["by"], BY_LOOKOUT);
        let doc = t.unpin(target("b")).unwrap();
        assert!(doc["pinned"].get("b").is_none());
        let (doc, applied) = t.restore_by(target("a"), By::default()).unwrap();
        assert!(applied && doc["done"].get("a").is_none());
        // Re-applying the same change reports it did not apply.
        assert!(!t.restore_by(target("a"), By::default()).unwrap().1);
        // Read leniently: only `by: "lookout"` is kept, with a bounded
        // reason; anything else is dropped, never refused.
        let read = sanitize(&json!({"done": {
            "x": {"at": 1, "by": "lookout", "reason": "r".repeat(MAX_REASON + 50)},
            "y": {"at": 1, "by": "someone", "reason": "forged"},
            "z": {"at": 1, "by": "lookout", "reason": 5},
        }}));
        assert!(
            read["done"]["x"]["reason"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= MAX_REASON + 1
        );
        assert!(read["done"]["y"].get("by").is_none() && read["done"]["y"].get("reason").is_none());
        assert!(read["done"]["z"]["by"] == BY_LOOKOUT && read["done"]["z"].get("reason").is_none());
    }

    #[test]
    fn the_lookout_cannot_hide_a_lineage_that_may_wait_on_the_user() {
        let t = SessionTriage::open(None, None);
        t.observe(&row("root", "idle"));
        t.observe(&child("w", "root", "approval"));
        let error = t.done_by(target("root"), lookout_by()).unwrap_err();
        assert!(error.to_string().contains("waits on the user"), "{error}");
        let later: Later = parse(json!({"sessionId": "root", "until": null})).unwrap();
        assert!(t.later_by(later, lookout_by()).is_err());
        // The user may (a deliberate choice); only the Lookout is refused.
        t.done(target("root")).unwrap();
        // A worker that ended waiting does not hold its lineage.
        let t = SessionTriage::open(None, None);
        t.observe(&row("root", "idle"));
        t.observe(&child("w", "root", "approval"));
        t.observe(&json!({"sessionId": "w", "parentSessionId": "root", "mode": "stopped"}));
        assert!(t.done_by(target("root"), lookout_by()).is_ok());
    }

    #[test]
    fn the_needs_user_check_runs_inside_the_write() {
        let t = std::sync::Arc::new(SessionTriage::open(None, None));
        t.observe(&row("root", "idle"));
        t.observe(&child("w", "root", "idle"));
        // The Lookout's Done waits for the document while the worker starts
        // asking: the check reads the state as it is once the write runs.
        let held = t.document.lock().unwrap();
        let writer = {
            let t = t.clone();
            std::thread::spawn(move || t.done_by(target("root"), lookout_by()))
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        t.observed
            .lock()
            .unwrap()
            .note_row("w", &child("w", "root", "approval"));
        drop(held);
        let error = writer.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("waits on the user"), "{error}");
        // The other order: Done lands first, then the request arrives and
        // brings the lineage back.
        let t = SessionTriage::open(None, None);
        t.observe(&row("root", "idle"));
        t.observe(&child("w", "root", "idle"));
        t.done_by(target("root"), lookout_by()).unwrap();
        assert!(t.observe(&child("w", "root", "approval")));
        assert!(t.get()["done"].get("root").is_none());
    }

    #[test]
    fn an_unknown_state_never_counts_as_not_waiting() {
        // After a restart: rows read at startup carry their state.
        let t = SessionTriage::open(None, None);
        t.learn(&row("root", "stopped"));
        t.learn(&child("w", "root", "approval"));
        assert_eq!(t.hold("root"), Hold::NeedsUser);
        t.learn(&row("quiet", "stopped"));
        assert_eq!(t.hold("quiet"), Hold::Clear);
        // A row that does not say its phase (still starting).
        t.learn(&row("starting", "unknown"));
        assert_eq!(t.hold("starting"), Hold::Unknown);
        let error = t.done_by(target("starting"), lookout_by()).unwrap_err();
        assert!(error.to_string().contains("cannot tell"), "{error}");
        let doc = t.done_many(many(json!(["starting", "quiet"]))).unwrap();
        assert_eq!(doc["applied"], json!(["quiet"]));
        assert_eq!(
            reasons(&doc),
            vec![("starting".to_owned(), skip::UNKNOWN_STATE.to_owned())]
        );
        // The state map was reset past its bound: known sessions without a
        // state are unknown, not fine.
        t.observed.lock().unwrap().held.clear();
        assert_eq!(t.hold("quiet"), Hold::Unknown);
        // Past the bound on known sessions, nothing can be told.
        let t = SessionTriage::open(None, None);
        t.observe(&row("a", "idle"));
        t.observed.lock().unwrap().known_full = true;
        assert_eq!(t.hold("a"), Hold::Unknown);
        let doc = t.done_many(many(json!(["a"]))).unwrap();
        assert_eq!(
            reasons(&doc),
            vec![("a".to_owned(), skip::UNKNOWN_STATE.to_owned())]
        );
    }
}
