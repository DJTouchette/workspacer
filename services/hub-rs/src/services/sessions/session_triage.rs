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
//! watches the same local rows `sessionSeen` does (never a Peer's, which its
//! own hub triages) and clears:
//! Later and Done for the whole ancestry, when a session waits on a request
//! the user has not seen: a new approval or question, including one that
//! replaces another without a turn in between, or a new session whose first
//! row already waits. A request already pending in a row read at startup
//! counts only for entries made before this hub run started (it may have
//! arrived while the hub was down).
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
//! The document is
//! `{version, pinned: {id: {order, at}}, later: {id: {until, at}},
//! done: {id: {at}}, resurfaced: {id: at}}`. `until` is null for "until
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
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::Mutex,
};
use workspacer_kernel::SessionId;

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
        Some(json!({"order": order, "at": e["at"].as_i64()?}))
    });
    let mut later = pick("later", &|e| {
        let until = &e["until"];
        if !(until.is_null() || until.is_i64()) {
            return None;
        }
        Some(json!({"until": until, "at": e["at"].as_i64()?}))
    });
    let mut done = pick("done", &|e| Some(json!({"at": e["at"].as_i64()?})));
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

    /// Clear Later (when `later`) and Done for `id`, if set before
    /// `set_before`. Returns whether anything was cleared.
    fn bring_back(&mut self, id: &str, later: bool, at: i64, set_before: i64) -> bool {
        let take = |doc: &mut Self, key: &str| {
            let map = doc.map(key);
            if map.get(id).is_some_and(|e| entry_at(e) < set_before) {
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

/// What this hub run has seen of each session: its last phase and parent.
#[derive(Default)]
struct Observed {
    sessions: BTreeMap<String, Seen>,
    parents: BTreeMap<String, String>,
    /// Ids read at startup ([`SessionTriage::learn`]) and not observed since.
    startup: std::collections::BTreeSet<String>,
}

impl Observed {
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

    /// `by`'s `action` on `id` was accepted when the version moved.
    fn tell_lookout(&self, id: &str, action: &str, before: i64, result: &Result<Value>, by: By) {
        let moved = result
            .as_ref()
            .is_ok_and(|doc| doc["version"].as_i64().unwrap_or(0) != before);
        let lookout = self.lookout.lock().unwrap().clone();
        if moved && let Some(lookout) = lookout {
            lookout.triaged(id, &self.root(id), action, false, by.session, by.reason);
        }
    }

    fn version_now(&self) -> i64 {
        self.document.lock().unwrap()["version"]
            .as_i64()
            .unwrap_or(0)
    }

    pub fn get(&self) -> Value {
        self.document.lock().unwrap().clone()
    }

    pub fn pin(&self, params: Target) -> Result<Value> {
        self.pin_by(params, By::default())
    }

    pub fn pin_by(&self, params: Target, by: By) -> Result<Value> {
        let id = target(params.session_id.as_ref(), "pin")?;
        let before = self.version_now();
        let result = self.change(params.if_version, |doc, now| {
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
                .insert(id.clone(), json!({"order": next, "at": now}));
            Ok(true)
        });
        self.tell_lookout(&id, "pin", before, &result, by);
        result
    }

    pub fn unpin(&self, params: Target) -> Result<Value> {
        self.unpin_by(params, By::default())
    }

    /// The user's unpin is not news to the Lookout (it was never logged);
    /// the Lookout's own is, so the user can see what it moved.
    pub fn unpin_by(&self, params: Target, by: By) -> Result<Value> {
        let id = target(params.session_id.as_ref(), "unpin")?;
        let before = self.version_now();
        let result = self.change(params.if_version, |doc, _| {
            Ok(doc.map("pinned").remove(&id).is_some())
        });
        if by.session.is_some() {
            self.tell_lookout(&id, "unpin", before, &result, by);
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
        self.later_by(params, By::default())
    }

    pub fn later_by(&self, params: Later, by: By) -> Result<Value> {
        let id = target(params.session_id.as_ref(), "later")?;
        let before = self.version_now();
        let result = self.change(params.if_version, |doc, now| {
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
            let was_done = doc.map("done").remove(&id).is_some();
            if same && !was_done {
                return Ok(false);
            }
            doc.map("later").insert(id.clone(), entry);
            cap_newest(doc.map("later"), MAX_ENTRIES, entry_at);
            Ok(true)
        });
        self.tell_lookout(&id, "later", before, &result, by);
        result
    }

    pub fn done(&self, params: Target) -> Result<Value> {
        self.done_by(params, By::default())
    }

    pub fn done_by(&self, params: Target, by: By) -> Result<Value> {
        let id = target(params.session_id.as_ref(), "done")?;
        let before = self.version_now();
        let result = self.change(params.if_version, |doc, now| {
            let was_later = doc.map("later").remove(&id).is_some();
            if doc.map("done").contains_key(&id) && !was_later {
                return Ok(false);
            }
            doc.map("done").insert(id.clone(), json!({"at": now}));
            cap_newest(doc.map("done"), MAX_ENTRIES, entry_at);
            Ok(true)
        });
        self.tell_lookout(&id, "done", before, &result, by);
        result
    }

    pub fn restore(&self, params: Target) -> Result<Value> {
        self.restore_by(params, By::default())
    }

    pub fn restore_by(&self, params: Target, by: By) -> Result<Value> {
        let id = target(params.session_id.as_ref(), "restore")?;
        let before = self.version_now();
        let result = self.change(params.if_version, |doc, now| {
            Ok(doc.bring_back(&id, true, now, i64::MAX))
        });
        self.tell_lookout(&id, "restore", before, &result, by);
        result
    }

    /// The sessions were archived or forgotten: drop every entry for them, so
    /// an invisible pin never counts against the cap.
    pub fn forget(&self, ids: &[String]) {
        let ids: Vec<&String> = ids.iter().filter(|id| valid_id(id)).collect();
        if ids.is_empty() {
            return;
        }
        if let Err(error) = self.change(None, |doc, _| {
            let mut changed = false;
            for key in MAPS {
                for id in &ids {
                    changed |= doc.map(key).remove(id.as_str()).is_some();
                }
            }
            Ok(changed)
        }) {
            eprintln!("session triage: could not drop hidden sessions: {error}");
        }
    }

    /// Remember a row read at startup without resurfacing anything: its parent,
    /// so an ended middle session still links its children to their root, and
    /// that it was there at startup (see [`Wake::WaitingAtStart`]).
    pub fn learn(&self, row: &Value) {
        let Some(id) = row_id(row) else {
            return;
        };
        let mut observed = self.observed.lock().unwrap();
        observed.record_parent(id, row);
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
        let (wake, chain, before) = {
            let mut observed = self.observed.lock().unwrap();
            observed.record_parent(id, row);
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
        // Skip the write path when nothing in the ancestry is set aside.
        {
            let document = self.document.lock().unwrap();
            let held = |key: &str| {
                chain.iter().any(|id| {
                    document[key]
                        .get(id)
                        .is_some_and(|e| entry_at(e) < set_before)
                })
            };
            if !(held("done") || held("later")) {
                return false;
            }
        }
        let mut cleared = Vec::new();
        match self.apply(None, |doc, now| {
            let mut changed = false;
            for id in &chain {
                if doc.bring_back(id, true, now, set_before) {
                    cleared.push(id.clone());
                    changed = true;
                }
            }
            Ok(changed)
        }) {
            Ok((_, changed)) => {
                let lookout = self.lookout.lock().unwrap().clone();
                if changed && let Some(lookout) = lookout {
                    for id in &cleared {
                        lookout.triaged(id, &self.root(id), "resurfaced", true, None, None);
                    }
                }
                changed
            }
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

    fn version(t: &SessionTriage) -> i64 {
        t.get()["version"].as_i64().unwrap()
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
}
