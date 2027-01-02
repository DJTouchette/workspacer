//! Owned finish/block wake scheduling over the shared engine projection.
use super::{
    child_finishes::{self, Children, Ledger, Owed},
    delivery,
    lookout::reports,
};
use crate::services::sessions::row::SessionRow;
use crate::services::{
    fleet::fleet_messages,
    fleet::manager_replacements::ReplacementState,
    fleet::task_store::{OwnerLookup, TaskStore},
    fleet::worker_results,
};
use anyhow::{Result, anyhow};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_kernel::chat_item::{Pieces, is_beside};
pub type Capture = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value>> + Send + Sync>;
pub type Delivery = Arc<
    dyn Fn(String, String, Vec<(String, String)>) -> BoxFuture<'static, Result<()>> + Send + Sync,
>;
pub type Inventory = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn ended(row: &Value) -> bool {
    SessionRow::new(row).ended()
}
/// Over for good. One paused for idleness had finished and can go on, so it is
/// not reported as stopped.
fn over(row: &Value) -> bool {
    SessionRow::new(row).over()
}
fn idle(row: &Value) -> bool {
    ended(row) || matches!(text(row, "ambientState"), "" | "idle")
}
fn working(mode: &str) -> bool {
    matches!(mode, "thinking" | "streaming" | "background")
}
fn blocked(mode: &str) -> bool {
    matches!(mode, "waiting_approval" | "waiting_input")
}
fn label(row: &Value) -> String {
    if !text(row, "label").is_empty() {
        return text(row, "label").into();
    }
    let cwd = text(row, "cwd");
    if cwd.is_empty() {
        return "Agent".into();
    }
    cwd.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .into()
}
#[derive(Clone)]
struct Pending {
    at: i64,
    workers: Vec<(String, u64)>,
    /// How often this delivery was refused already.
    refused: u32,
}
#[derive(Clone)]
struct Block {
    at: i64,
    generation: u64,
}
#[derive(Clone)]
struct Action {
    remote: bool,
    kind: String,
    parent: String,
    workers: Vec<(String, u64)>,
    refused: u32,
}
#[derive(Default)]
struct State {
    previous: BTreeMap<String, String>,
    /// Sessions that worked since their last observed row (`Wakes::worked`).
    worked: BTreeSet<String>,
    generations: BTreeMap<String, u64>,
    sequence: u64,
    groups: BTreeMap<(String, String, bool), Pending>,
    blocks: BTreeMap<String, Block>,
    signatures: BTreeMap<String, String>,
    finishes: BTreeMap<String, Value>,
    /// What parents have yet to hear of their children ([`child_finishes`]).
    owed: Children,
    /// Sessions last seen running, to notice a parent coming back.
    running: BTreeSet<String>,
    /// Who asked for a session's stop: the user, or (`false`) an agent.
    stops: BTreeMap<String, bool>,
    /// Parents whose user's message carries [`Wakes::children_note`] now, and
    /// the children it names as interrupted.
    noting: BTreeMap<String, Vec<String>>,
    /// Finishes the Lookout is not told yet ([`Wakes::holds`]).
    held: BTreeMap<String, Held>,
    /// Sessions closed for good in this run.
    closed: BTreeSet<String>,
    primed_at: i64,
    /// Dispatched workers that were idle when this run started, without a
    /// record of how their turn ended: how each one's chat last looked, and
    /// since when.
    unsure: BTreeMap<String, (u64, i64)>,
    /// The app is closing: what it stops now has not ended.
    closing: bool,
}
/// A session of the Lookout's that ended its turn while agents of its own work.
struct Held {
    activity: Value,
    /// It said itself that it cannot go on.
    escalated: bool,
    /// Since when none of its agents is in a turn.
    still: Option<i64>,
}
pub struct Wakes {
    /// The way back to the hub that dispatched a worker here
    /// ([`Self::attach_returns`]).
    remote: std::sync::OnceLock<
        Arc<dyn crate::services::topology::remote_dispatch::return_channel::ReturnChannel>,
    >,
    lookup: OwnerLookup,
    list: Inventory,
    capture: Capture,
    delivery: Delivery,
    history: Option<Arc<TaskStore>>,
    replacements: Option<Arc<ReplacementState>>,
    /// Where news for the Lookout goes ([`reports::PARENT`]).
    reports: Option<Arc<reports::Reports>>,
    state: Mutex<State>,
    serial: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    stop: tokio::sync::watch::Sender<bool>,
    ledger: Ledger,
}
/// How long after a start, or after a parent comes back, its children are
/// reported: a session picked up again first replays what it missed.
const SETTLE_MS: i64 = 10_000;
const RETURNED_MS: i64 = 3_000;
/// How long a finish waits for agents that are in no turn: they wait on
/// somebody, or left something running (a dev server) that may never end.
const HELD_MS: i64 = 5 * 60_000;
/// A child seen again this soon after a start was never interrupted: its
/// process outlived the hub.
const PICKED_UP_MS: i64 = 20_000;
/// How long to wait before a report to the dispatching hub that could not be
/// written down is tried again.
const RETURN_AGAIN_MS: i64 = 30_000;
/// A dispatched worker that has rested longer is no news: it was dispatched
/// before this hub reported any.
const RETURN_STALE_MS: i64 = 24 * 60 * 60 * 1000;
/// A dispatched worker that was idle when this hub started, with no record of
/// how its turn ended, may still be at it (see `State::unsure`). It is done
/// when its chat stays as it is for this long: one that ends in its own words,
/// and one that does not, which may wait for a tool.
const SAID_MS: i64 = 20_000;
const UNSAID_MS: i64 = 10 * 60_000;
fn long_at_rest(row: &Value, now: i64) -> bool {
    let at = row["lastActivity"].as_i64().unwrap_or(0);
    idle(row) && at > 0 && now.saturating_sub(at) >= RETURN_STALE_MS
}
fn schedule(
    state: &mut State,
    kind: &str,
    parent: &str,
    id: &str,
    generation: u64,
    now: i64,
    delay: i64,
) {
    schedule_for(state, kind, parent, id, generation, now, delay, false);
}
// The wake group key (kind, parent, remote) plus the member and its timing;
// `schedule` is the local-parent shorthand.
#[allow(clippy::too_many_arguments)]
fn schedule_for(
    state: &mut State,
    kind: &str,
    parent: &str,
    id: &str,
    generation: u64,
    now: i64,
    delay: i64,
    remote: bool,
) {
    let pending = state
        .groups
        .entry((kind.into(), parent.into(), remote))
        .or_insert_with(|| Pending {
            at: now + delay,
            workers: Vec::new(),
            refused: 0,
        });
    // A new finish does not wait out an earlier one's refusals.
    pending.at = pending.at.min(now + delay);
    if let Some(existing) = pending.workers.iter_mut().find(|(worker, _)| worker == id) {
        existing.1 = generation;
    } else {
        pending.workers.push((id.into(), generation));
    }
}
impl Wakes {
    pub fn new(
        lookup: OwnerLookup,
        list: Inventory,
        capture: Capture,
        delivery: Delivery,
        history: Option<Arc<TaskStore>>,
        replacements: Option<Arc<ReplacementState>>,
    ) -> Arc<Self> {
        let (stop, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            remote: std::sync::OnceLock::new(),
            lookup,
            list,
            capture,
            delivery,
            history,
            replacements,
            reports: None,
            state: Mutex::new(State::default()),
            serial: Mutex::new(BTreeMap::new()),
            stop,
            ledger: Ledger::default(),
        })
    }
    /// Report the workers another hub dispatched here through `returns`: their
    /// parent is on that hub, and their rows here name none. Before the first
    /// [`Self::prime`].
    pub(crate) fn attach_returns(
        &self,
        returns: Arc<dyn crate::services::topology::remote_dispatch::return_channel::ReturnChannel>,
    ) {
        let _ = self.remote.set(returns);
    }
    /// Keep what parents are owed in `path`, starting from what an earlier run
    /// left there. Before the first [`Self::prime`].
    pub fn persist(self: &mut Arc<Self>, path: std::path::PathBuf) {
        let wakes = Arc::get_mut(self).expect("persisted before it is shared");
        let (ledger, mut owed) = Ledger::open(path);
        child_finishes::trim(&mut owed, chrono::Utc::now().timestamp_millis());
        wakes.ledger = ledger;
        wakes.state.get_mut().unwrap().owed = owed;
    }
    /// Sessions the Lookout started report to it, through `reports`.
    pub(crate) fn report_to(self: &mut Arc<Self>, reports: Arc<reports::Reports>) {
        let wakes = Arc::get_mut(self).expect("attached before it is shared");
        wakes.reports = Some(reports);
    }
    /// Save what parents are owed, when it changed. Blocks.
    pub fn save(&self) {
        let owed = self.state.lock().unwrap().owed.clone();
        self.ledger.save(owed);
    }
    /// The app is closing: the sessions it stops from now on were interrupted,
    /// they did not finish.
    pub fn begin_close(&self) {
        self.state.lock().unwrap().closing = true;
    }
    /// `id` was closed for good in this run.
    pub(crate) fn closed(&self, id: &str) -> bool {
        self.state.lock().unwrap().closed.contains(id)
    }
    /// `id`, or its turn, is about to be stopped, by the user or by an agent.
    pub fn stopping(&self, id: &str, by_user: bool) {
        self.state.lock().unwrap().stops.insert(id.into(), by_user);
    }
    /// How `row`'s session ended, when that is known ([`child_finishes::ending`]).
    pub(crate) fn ending(&self, row: &Value) -> Option<String> {
        let stops = &self.state.lock().unwrap().stops;
        let by_user = stops.get(SessionRow::new(row).id_str()) == Some(&true);
        child_finishes::ending(row, by_user)
    }
    /// The last words of `id`, empty when they cannot be read.
    pub(crate) async fn last_reply(&self, id: &str) -> String {
        self.final_turn(id).await.1
    }
    async fn final_turn(&self, id: &str) -> (Option<String>, String) {
        final_turn(self.chat(id).await)
    }
    async fn chat(&self, id: &str) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(10), (self.capture)(id.into()))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result)
    }
    /// Whether `row`, idle when this hub started, may still be at its turn.
    fn may_be_at_work(&self, row: &Value, chat: &Result<Value>) -> bool {
        use std::hash::{Hash, Hasher};
        let id = text(row, "sessionId");
        let now = chrono::Utc::now().timestamp_millis();
        let mut state = self.state.lock().unwrap();
        let Some((before, since)) = state.unsure.get(id).copied() else {
            return false;
        };
        let items = chat.as_ref().ok().and_then(|chat| chat["items"].as_array());
        let mut look = std::hash::DefaultHasher::new();
        items.map(|items| json!(items).to_string()).hash(&mut look);
        let look = look.finish();
        let of_turn = |item: &&Value| !is_beside(item["kind"].as_str().unwrap_or(""));
        let said = items
            .and_then(|items| items.iter().rev().find(of_turn))
            .is_some_and(|item| item["kind"] == "assistant_text");
        let wait = if said { SAID_MS } else { UNSAID_MS };
        if row["lastTurn"].is_object() || look == before && now.saturating_sub(since) >= wait {
            state.unsure.remove(id);
            return false;
        }
        if look != before {
            state.unsure.insert(id.into(), (look, now));
        }
        true
    }
    /// The row of `id`, or what is left of a child an earlier run knew.
    fn child(&self, id: &str) -> Option<Value> {
        let row = (self.lookup)(id);
        let owed = self.state.lock().unwrap().owed.get(id).cloned();
        match (row, owed) {
            (Some(mut row), Some(owed)) if owed.interrupted => {
                row["interrupted"] = true.into();
                Some(row)
            }
            (Some(row), _) => Some(row),
            (None, Some(owed)) if owed.finished || owed.interrupted => {
                let mut row = owed.row(id);
                row["interrupted"] = owed.interrupted.into();
                Some(row)
            }
            (None, _) => None,
        }
    }
    /// The sessions with something still to tell or to be told.
    pub(crate) fn owing(&self) -> BTreeSet<String> {
        let state = self.state.lock().unwrap();
        let mut ids: BTreeSet<String> = state.held.keys().cloned().collect();
        for (child, owed) in &state.owed {
            ids.extend([child.clone(), owed.parent.clone()]);
        }
        for ((_, parent, _), pending) in &state.groups {
            ids.insert(parent.clone());
            ids.extend(pending.workers.iter().map(|(id, _)| id.clone()));
        }
        ids
    }
    /// How many children of `id` have work under way: working or waiting on
    /// someone, with children of their own that do, or done and about to tell
    /// `id`, which then works again.
    pub(crate) fn children_running(&self, id: &str) -> usize {
        self.children(id, |row| !idle(row))
    }
    /// Whether the finish of `row`'s session, which the Lookout started, has
    /// to wait: its work goes on in agents of its own. The Lookout is not
    /// their parent, so it is told once all of it is done. An escalation does
    /// not wait, nor does anything for ever.
    async fn holds(&self, row: &Value) -> bool {
        let id = text(row, "sessionId");
        if over(row) || self.children_running(id) == 0 {
            self.state.lock().unwrap().held.remove(id);
            return false;
        }
        let activity = &row["lastActivity"];
        let known = {
            let state = self.state.lock().unwrap();
            let held = state.held.get(id);
            held.is_some_and(|held| held.activity == *activity)
        };
        if !known {
            let (_, reply) = self.final_turn(id).await;
            let held = Held {
                activity: activity.clone(),
                escalated: worker_results::read_escalation(&reply).is_some(),
                still: None,
            };
            self.state.lock().unwrap().held.insert(id.into(), held);
        }
        let in_turn = |row: &Value| {
            !ended(row) && matches!(text(row, "ambientState"), "thinking" | "streaming")
        };
        let active = self.children(id, in_turn) > 0;
        let now = chrono::Utc::now().timestamp_millis();
        let mut state = self.state.lock().unwrap();
        let Some(held) = state.held.get_mut(id) else {
            return false;
        };
        held.still = (!active).then(|| held.still.unwrap_or(now));
        let waits = !held.escalated && held.still.is_none_or(|since| now - since < HELD_MS);
        if !waits {
            state.held.remove(id);
        }
        waits
    }
    /// As if none of `id`'s agents had been in a turn for `ms`.
    #[cfg(test)]
    pub(crate) fn still_since(&self, id: &str, ms: i64) {
        let mut state = self.state.lock().unwrap();
        let since = chrono::Utc::now().timestamp_millis() - ms;
        state.held.get_mut(id).unwrap().still = Some(since);
    }
    /// The children of `id` that are `at_work`, about to tell it that they
    /// are done, or have such children of their own.
    fn children(&self, id: &str, at_work: impl Fn(&Value) -> bool) -> usize {
        let rows: Vec<_> = (self.list)()
            .into_iter()
            .filter(|row| {
                !SessionRow::new(row).is_remote() || self.is_remote(text(row, "sessionId"))
            })
            .collect();
        let telling: BTreeSet<String> = {
            let state = self.state.lock().unwrap();
            let owed = state.owed.iter();
            owed.filter(|(_, owed)| owed.finished && !owed.gave_up)
                .map(|(id, _)| id.clone())
                .collect()
        };
        fn count(
            id: &str,
            rows: &[Value],
            told: &BTreeSet<String>,
            at_work: &dyn Fn(&Value) -> bool,
            seen: &mut BTreeSet<String>,
        ) -> usize {
            rows.iter()
                .filter(|row| {
                    let child = text(row, "sessionId");
                    reports::parent(row) == id
                        && seen.insert(child.to_owned())
                        && (at_work(row)
                            || told.contains(child)
                            || count(child, rows, told, at_work, seen) > 0)
                })
                .count()
        }
        count(
            id,
            &rows,
            &telling,
            &at_work,
            &mut BTreeSet::from([id.to_owned()]),
        )
    }
    /// Report every child that `parent` is still owed, `wait` ms from now.
    fn schedule_owed(&self, state: &mut State, parent: &str, now: i64, wait: i64) {
        let noted = state.noting.get(parent).cloned().unwrap_or_default();
        let due: Vec<_> = state
            .owed
            .iter_mut()
            .filter(|(id, owed)| {
                (owed.finished || owed.interrupted)
                    && !noted.contains(id)
                    && !self.is_remote(id)
                    && self.target(&owed.parent, id).is_ok_and(|to| to == parent)
            })
            .map(|(id, owed)| {
                owed.gave_up = false;
                id.clone()
            })
            .collect();
        for id in due {
            schedule(state, "worker-finished", parent, &id, 0, now, wait);
        }
    }
    /// Report every dispatched worker whose end its own hub is still owed,
    /// `wait` ms from now. That hub keeps the report until its parent takes it.
    fn schedule_returns(&self, state: &mut State, now: i64, wait: i64) {
        state
            .owed
            .retain(|id, _| !self.is_remote(id) || self.expected(id));
        let due: Vec<_> = state
            .owed
            .iter()
            .filter(|(id, owed)| (owed.finished || owed.interrupted) && self.is_remote(id))
            .map(|(id, owed)| (id.clone(), owed.parent.clone()))
            .collect();
        for (id, parent) in due {
            schedule_for(state, "worker-finished", &parent, &id, 0, now, wait, true);
        }
    }
    /// How the children of `id` stand, when the closing app cut some of their
    /// work short: what the user's next message to it starts with.
    pub fn children_note(&self, id: &str) -> Option<String> {
        let rows = (self.list)();
        let mut state = self.state.lock().unwrap();
        if state.noting.contains_key(id) {
            return None;
        }
        let mut cut = Vec::new();
        let mut lines = Vec::new();
        for (child, owed) in &state.owed {
            if self.is_remote(child) || self.target(&owed.parent, child).ok().as_deref() != Some(id)
            {
                continue;
            }
            let (label, how) = if owed.interrupted {
                cut.push(child.clone());
                (&owed.label, child_finishes::INTERRUPTED)
            } else if owed.finished {
                (&owed.label, "finished; its report follows")
            } else if rows
                .iter()
                .any(|row| text(row, "sessionId") == child && !idle(row))
            {
                (&owed.label, "still running")
            } else {
                continue;
            };
            lines.push(format!("- {how}: {label} (session:{child})"));
        }
        if cut.is_empty() {
            return None;
        }
        state.noting.insert(id.into(), cut);
        Some(fleet_messages::children_note(&lines))
    }
    /// The message that carried [`Self::children_note`] was delivered, or not.
    pub fn children_told(&self, id: &str, delivered: bool) {
        let mut state = self.state.lock().unwrap();
        let Some(cut) = state.noting.remove(id) else {
            return;
        };
        if delivered {
            for child in cut {
                // One that works again since is a new wait.
                if state.owed.get(&child).is_some_and(|owed| owed.interrupted) {
                    state.owed.remove(&child);
                }
            }
        } else if state.running.contains(id) {
            let now = chrono::Utc::now().timestamp_millis();
            self.schedule_owed(&mut state, id, now, RETURNED_MS);
        }
    }
    /// The dispatched worker `id` is about to be closed here, or goes on as
    /// `switched`: no later row will show its end, so its hub hears it now.
    /// Before [`Self::forget`].
    pub(crate) async fn report_leaving(&self, id: &str, switched: Option<&str>) {
        let Some(receiver) = self.remote.get().filter(|_| self.expected(id)) else {
            return;
        };
        if let Some(to) = switched {
            match receiver.moved(id, to) {
                // That hub hears the rest from the session that goes on.
                Ok(true) => return self.report_moved(receiver.as_ref(), id, to).await,
                Ok(false) => (),
                Err(error) => eprintln!("dispatched worker {id} did not move to {to}: {error:#}"),
            }
        }
        // One that rests already said how it ended.
        if !self.awaited(id) && !self.owes(id) {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let Some(row) = self.child(id).filter(|row| !long_at_rest(row, now)) else {
            return;
        };
        let reply = tokio::time::timeout(Duration::from_secs(3), self.final_turn(id))
            .await
            .map(|(_, reply)| reply)
            .unwrap_or_default();
        // Its finish may have been told while that was read.
        if !self.awaited(id) && !self.owes(id) {
            return;
        }
        let mut entry = json!({"label":label(&row),"sessionId":id,"cwd":row["cwd"]});
        let ended = switched
            .map(|to| format!("{}session:{to}", child_finishes::SWITCHED))
            .or_else(|| over(&row).then(|| self.ending(&row)).flatten())
            .or_else(|| {
                let state = self.state.lock().unwrap();
                state.owed.get(id).and_then(|owed| owed.ended.clone())
            });
        match ended {
            Some(how) => entry["ended"] = how.into(),
            None => entry["stopped"] = (!idle(&row) || over(&row)).into(),
        }
        let mut kind = crate::services::topology::remote_dispatch::Kind::WorkerFinished;
        if let Some(escalation) = worker_results::read_escalation(&reply) {
            if let Some(json) = escalation.json {
                entry["escalation"] = json.into();
                kind = crate::services::topology::remote_dispatch::Kind::WorkerEscalated;
            }
            if let Some(error) = escalation.error {
                entry["escalationError"] = error.into();
            }
        }
        if let Some(reason) = failure_reason(&row, &reply) {
            entry["failed"] = reason.into();
        }
        if !reply.is_empty() {
            let excerpt = fleet_messages::excerpt(&reply);
            if excerpt != reply.trim() {
                entry["fullReply"] = reply.into();
            }
            entry["lastReply"] = excerpt.into();
        }
        if let Err(error) = receiver.report(id.into(), kind, entry).await {
            eprintln!("the end of dispatched worker {id} was not reported: {error:#}");
        }
    }
    /// The work of the dispatched worker `from` goes on as `to`.
    async fn report_moved(
        &self,
        receiver: &dyn crate::services::topology::remote_dispatch::return_channel::ReturnChannel,
        from: &str,
        to: &str,
    ) {
        let row = (self.lookup)(to).unwrap_or_default();
        let note = reports::moved_note(from, &row);
        let entry = json!({"label":label(&row),"sessionId":to,"cwd":row["cwd"],"note":note});
        let kind = crate::services::topology::remote_dispatch::Kind::Progress;
        if let Err(error) = receiver.report(to.into(), kind, entry).await {
            eprintln!("the new session of dispatched worker {from} was not reported: {error:#}");
        }
    }
    /// `author` writes `text` to `to`, the assistant of the linked machine that
    /// started it here. `false`: that is not what `to` is.
    pub(crate) async fn tell_assistant(&self, author: &str, to: &str, text: &str) -> Result<bool> {
        let Some(receiver) = self.remote.get().filter(|_| self.followed(author)) else {
            return Ok(false);
        };
        if !receiver.assisted(author, to) {
            return Ok(false);
        }
        let text = reports::checked(text)?;
        let row = (self.lookup)(author).unwrap_or_default();
        let entry = json!({"label":label(&row),"sessionId":author,"cwd":row["cwd"],"note":text,"sent":true});
        receiver.say(author.into(), entry).await
    }
    /// `id` is at work, or ended a turn that is not told yet.
    pub(crate) fn owes(&self, id: &str) -> bool {
        self.state.lock().unwrap().owed.contains_key(id)
    }
    /// `id` was closed or deleted. Whether anyone was still owed news of it
    /// or by it.
    pub fn forget(&self, id: &str) -> bool {
        self.drop_session(id, None)
    }
    /// `from` was closed because its work goes on as the session of `row`.
    pub(crate) fn continued(&self, from: &str, row: &Value) {
        self.drop_session(from, Some(row));
    }
    fn drop_session(&self, id: &str, continues: Option<&Value>) -> bool {
        let mut state = self.state.lock().unwrap();
        state.held.remove(id);
        // Work of the Lookout's that ends here: news when the user ended it.
        let stopped = state.owed.get(id).cloned();
        let stopped = stopped.filter(|owed| owed.parent == reports::PARENT);
        let by_user = state.stops.get(id).copied();
        state.previous.remove(id);
        state.worked.remove(id);
        state.generations.remove(id);
        state.blocks.remove(id);
        state.signatures.remove(id);
        state.finishes.remove(id);
        state.running.remove(id);
        state.stops.remove(id);
        state.noting.remove(id);
        state.unsure.remove(id);
        let owed = state.owed.len();
        state
            .owed
            // A replaced manager's children belong to its successor.
            .retain(|child, owed| {
                child != id
                    && (owed.parent != id
                        || self
                            .target(&owed.parent, child)
                            .is_ok_and(|parent| parent != id))
            });
        if state.closed.len() >= 4096 {
            state.closed.clear();
        }
        state.closed.insert(id.into());
        for pending in state.groups.values_mut() {
            pending.workers.retain(|(worker, _)| worker != id);
        }
        state
            .groups
            .retain(|(_, parent, _), pending| parent != id && !pending.workers.is_empty());
        let forgot = state.owed.len() < owed;
        drop(state);
        if let Some(reports) = &self.reports {
            match (stopped, by_user) {
                _ if continues.is_some() => {
                    if let Some(row) = continues.filter(|row| reports::marked(row)) {
                        reports.continued(id, row);
                    }
                }
                (Some(owed), Some(true)) => reports.closed_by_user(id, &owed.label, &owed.cwd),
                (_, Some(false)) => reports.forget(id),
                _ => (),
            }
        }
        forgot
    }
    /// The rows this run starts from. Nothing in them is news, except what a
    /// parent was still owed when the last run stopped.
    pub fn prime(&self, rows: &[Value]) {
        let now = chrono::Utc::now().timestamp_millis();
        let mut state = self.state.lock().unwrap();
        state.primed_at = now;
        // Its reports wait for it themselves.
        state.running.insert(reports::PARENT.into());
        for row in rows {
            let id = text(row, "sessionId");
            if !id.is_empty() {
                state
                    .previous
                    .insert(id.into(), text(row, "ambientState").into());
                if !ended(row) {
                    state.running.insert(id.into());
                }
            }
        }
        for row in rows.iter().filter(|row| !idle(row)) {
            // Working already: its finish is owed even if this run never sees
            // it start.
            self.owe(&mut state, row, now);
        }
        let State {
            owed,
            running,
            unsure,
            ..
        } = &mut *state;
        for (id, owed) in owed.iter_mut().filter(|(_, owed)| !owed.finished) {
            owed.interrupted = !running.contains(id);
            // Idle with its process still there: it finished meanwhile.
            let row = rows
                .iter()
                .find(|row| text(row, "sessionId") == id && idle(row));
            owed.finished = !owed.interrupted && row.is_some();
            if let Some(row) = row.filter(|_| owed.finished && self.is_remote(id)) {
                doubt(unsure, row);
            }
        }
        let parents: BTreeSet<_> = state
            .owed
            .iter()
            .filter_map(|(id, owed)| self.target(&owed.parent, id).ok())
            .filter(|parent| state.running.contains(parent))
            .collect();
        for parent in parents {
            self.schedule_owed(&mut state, &parent, now, SETTLE_MS);
        }
        self.schedule_returns(&mut state, now, SETTLE_MS);
    }
    /// `row`'s session is working: its parent is owed how that ends.
    fn owe(&self, state: &mut State, row: &Value, now: i64) {
        let id = text(row, "sessionId");
        let parent = reports::parent(row);
        let nobody = if self.is_remote(id) {
            !self.expected(id)
        } else {
            parent.is_empty() || parent == id
        };
        if nobody {
            state.owed.remove(id);
            return;
        }
        let at = state.owed.get(id).map(|owed| owed.at);
        if at.is_none() {
            child_finishes::trim(&mut state.owed, now);
        }
        state.owed.insert(
            id.into(),
            Owed {
                parent: parent.into(),
                label: label(row),
                cwd: text(row, "cwd").into(),
                // To the minute: a working session's every row would
                // otherwise be a change to save.
                at: at.filter(|at| now - at < 60_000).unwrap_or(now),
                ..Owed::default()
            },
        );
    }
    /// `id` worked since its last observed row. The next row is a finish if it
    /// is idle, though no row ever showed the turn.
    pub fn worked(&self, id: &str) {
        self.state.lock().unwrap().worked.insert(id.into());
    }
    /// Another hub dispatched `worker` here.
    fn is_remote(&self, worker: &str) -> bool {
        self.remote
            .get()
            .is_some_and(|receiver| receiver.owns(worker))
    }
    /// ... and has yet to hear how that ended.
    fn awaited(&self, worker: &str) -> bool {
        self.remote
            .get()
            .is_some_and(|receiver| receiver.awaits(worker))
    }
    /// ... and hears how each later turn of it ends, too.
    fn followed(&self, worker: &str) -> bool {
        self.remote
            .get()
            .is_some_and(|receiver| receiver.follows(worker))
    }
    /// ... and hears how its turn ends.
    fn expected(&self, worker: &str) -> bool {
        self.awaited(worker) || self.followed(worker)
    }
    fn target(&self, parent: &str, worker: &str) -> Result<String> {
        if parent == reports::PARENT || self.is_remote(worker) {
            return Ok(parent.into());
        }
        match &self.replacements {
            Some(state) => state.worker_wake_target(parent, worker),
            None => Ok(parent.into()),
        }
    }
    fn available(&self, parent: &str) -> bool {
        if parent == reports::PARENT {
            return self.reports.is_some();
        }
        self.replacements
            .as_ref()
            .is_some_and(|state| state.held(parent).is_some())
            || (self.lookup)(parent).is_some_and(|row| !SessionRow::new(&row).over())
    }
    fn block_targets(&self, row: &Value) -> Vec<(String, bool)> {
        let id = text(row, "sessionId");
        let mode = text(row, "ambientState");
        let parent = self.target(reports::parent(row), id).unwrap_or_default();
        let remote = self.is_remote(id);
        let parent_available =
            remote || (!parent.is_empty() && parent != id && self.available(&parent));
        let mut targets = BTreeSet::new();
        if blocked(mode) {
            for manager in (self.list)() {
                // A paused manager is brought back for its own workers (its
                // `parent` below), never for the rest of the fleet.
                if SessionRow::new(&manager).is_wake_target()
                    && !SessionRow::new(&manager).ended()
                    && text(&manager, "sessionId") != id
                {
                    let target = self
                        .replacements
                        .as_ref()
                        .map(|state| state.wake_target(text(&manager, "sessionId")))
                        .unwrap_or_else(|| Ok(text(&manager, "sessionId").into()));
                    if let Ok(target) = target
                        && self.available(&target)
                    {
                        targets.insert((target, false));
                    }
                }
            }
            if parent_available {
                targets.insert((parent.clone(), remote));
            }
        }
        targets.into_iter().collect()
    }
    pub fn observe(&self, row: &Value, now: i64) {
        let id = text(row, "sessionId");
        if id.is_empty() || !text(row, "hub").is_empty() {
            return;
        }
        let mode = text(row, "ambientState");
        let parent = self.target(reports::parent(row), id).unwrap_or_default();
        let remote = self.is_remote(id);
        let parent_available =
            remote || (!parent.is_empty() && parent != id && self.available(&parent));
        let targets = if blocked(mode) {
            self.block_targets(row)
        } else {
            Vec::new()
        };
        let mut state = self.state.lock().unwrap();
        if state.closing {
            return;
        }
        if ended(row) {
            state.running.remove(id);
        } else if state.running.insert(id.into()) {
            // Back (or new): it hears what happened while it was away.
            self.schedule_owed(&mut state, id, now, RETURNED_MS);
            let primed = state.primed_at;
            if let Some(owed) = state.owed.get_mut(id)
                && owed.interrupted
                && now - primed < PICKED_UP_MS
            {
                (owed.interrupted, owed.finished) = (false, true);
                let parent = owed.parent.clone();
                if remote {
                    doubt(&mut state.unsure, row);
                    self.schedule_returns(&mut state, now, SETTLE_MS);
                } else if state.running.contains(&parent) {
                    self.schedule_owed(&mut state, &parent, now, SETTLE_MS);
                }
            }
        }
        let previous = state.previous.insert(id.into(), mode.into());
        let worked = state.worked.remove(id) || previous.as_deref().is_some_and(working);
        let continuous_block = previous.as_deref().is_some_and(blocked) && blocked(mode);
        if previous.as_deref() != Some(mode) && !continuous_block {
            state.sequence += 1;
            let generation = state.sequence;
            state.generations.insert(id.into(), generation);
            state.blocks.remove(id);
            for ((kind, _, _), group) in &mut state.groups {
                if kind == "blocked" {
                    group.workers.retain(|(worker, _)| worker != id);
                }
            }
            state.groups.retain(|_, group| !group.workers.is_empty());
            if blocked(mode) && !targets.is_empty() {
                state.blocks.insert(
                    id.into(),
                    Block {
                        at: now + 20000,
                        generation,
                    },
                );
            }
        }
        // A blocked worker that is stopped never gets back to working, so its
        // end is the edge. One that merely unblocks to idle is not a finish.
        // Nor does one dispatched here that ends before it did anything, say
        // because its CLI is not signed in: nobody on its own hub sees that.
        let finished = mode == "idle"
            && (worked || (previous.as_deref().is_some_and(blocked) && ended(row)))
            || remote && over(row) && self.awaited(id) && !long_at_rest(row, now);
        if working(mode) || blocked(mode) || worked {
            self.owe(&mut state, row, now);
        }
        if working(mode) && !previous.as_deref().is_some_and(working) {
            // At work again: whoever stopped it before is history. (One that
            // just works on may be about to stop.)
            state.stops.remove(id);
        }
        if finished {
            let by_user = state.stops.get(id) == Some(&true);
            if let Some(owed) = state.owed.get_mut(id) {
                owed.finished = true;
                owed.ended = over(row)
                    .then(|| child_finishes::ending(row, by_user))
                    .flatten();
            }
        }
        if finished && parent_available {
            schedule_for(
                &mut state,
                "worker-finished",
                &parent,
                id,
                0,
                now,
                1500,
                remote,
            );
        }
        if worked || working(mode) {
            state.finishes.remove(id);
            state.unsure.remove(id);
        }
    }
    fn due(&self, now: i64, limit: usize) -> Vec<Action> {
        // Look up current recipients outside the scheduler lock. Go's blocked
        // broadcast includes managers appearing during the survival window;
        // the initial recipient list is only a cheap admission check.
        let due_blocks: Vec<_> = {
            let state = self.state.lock().unwrap();
            state
                .blocks
                .iter()
                .filter(|(_, block)| block.at <= now)
                .map(|(id, block)| (id.clone(), block.clone()))
                .collect()
        };
        let recipients: Vec<_> = due_blocks
            .into_iter()
            .map(|(id, block)| {
                let targets = (self.lookup)(&id)
                    .filter(|row| !ended(row) && blocked(text(row, "ambientState")))
                    .map(|row| self.block_targets(&row))
                    .unwrap_or_default();
                (id, block, targets)
            })
            .collect();
        let mut state = self.state.lock().unwrap();
        for (id, block, targets) in recipients {
            // A clear/re-block during lookup invalidates this timer generation.
            if state
                .blocks
                .get(&id)
                .is_none_or(|current| current.generation != block.generation)
            {
                continue;
            }
            state.blocks.remove(&id);
            for (parent, remote) in targets {
                schedule_for(
                    &mut state,
                    "blocked",
                    &parent,
                    &id,
                    block.generation,
                    now,
                    1500,
                    remote,
                );
            }
        }
        let keys: Vec<_> = state
            .groups
            .iter()
            .filter(|(_, group)| group.at <= now)
            .take(limit)
            .map(|(key, _)| key.clone())
            .collect();
        keys.into_iter()
            .map(|(kind, parent, remote)| {
                let pending = state
                    .groups
                    .remove(&(kind.clone(), parent.clone(), remote))
                    .unwrap();
                Action {
                    remote,
                    kind,
                    parent,
                    workers: pending.workers,
                    refused: pending.refused,
                }
            })
            .collect()
    }
    pub fn backstop(&self, now: i64) {
        let rows = (self.list)();
        let mut state = self.state.lock().unwrap();
        for child in &rows {
            if self.awaited(text(child, "sessionId")) && idle(child) {
                let at = child["lastActivity"].as_i64().unwrap_or(0);
                if at > 0 && (180_001..RETURN_STALE_MS).contains(&now.saturating_sub(at)) {
                    schedule_for(
                        &mut state,
                        "worker-finished",
                        text(child, "parentSessionId"),
                        text(child, "sessionId"),
                        0,
                        now,
                        0,
                        true,
                    );
                }
            }
        }
        for parent in &rows {
            if over(parent) || parent["ambientState"] != "idle" {
                continue;
            }
            let parent_id = SessionRow::new(parent).id_wire();
            for child in &rows {
                let child_id = SessionRow::new(child).id_wire();
                if child["parentSessionId"].as_str() != parent_id
                    || child_id == parent_id
                    || self.is_remote(child_id.unwrap_or(""))
                    || !idle(child)
                {
                    continue;
                }
                let at = child["lastActivity"].as_i64().unwrap_or(0);
                let parent_at = parent["lastActivity"].as_i64().unwrap_or(0);
                if at > parent_at && at > 0 && now.saturating_sub(at) > 180000 {
                    schedule(
                        &mut state,
                        "catch-up",
                        parent_id.unwrap_or(""),
                        child_id.unwrap_or(""),
                        0,
                        now,
                        0,
                    );
                }
            }
        }
    }
    async fn deliver_action(&self, action: Action) -> Result<()> {
        let serial = self
            .serial
            .lock()
            .unwrap()
            .entry(action.parent.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _serial = serial.lock().await;
        // One nobody can tell stays owed, until its parent runs again.
        if !action.remote && !self.available(&action.parent) {
            return Ok(());
        }
        let parent = (self.lookup)(&action.parent);
        let ordinary = !action.remote
            && parent
                .as_ref()
                .is_none_or(|row| !SessionRow::new(row).is_wake_target());
        let mut completed = Vec::new();
        let mut escalated = Vec::new();
        for (id, generation) in action.workers {
            let Some(row) = self.child(&id) else {
                continue;
            };
            if action.kind == "blocked" {
                if ended(&row)
                    || !blocked(text(&row, "ambientState"))
                    || self.state.lock().unwrap().generations.get(&id) != Some(&generation)
                {
                    continue;
                }
                if ordinary && self.target(reports::parent(&row), &id)? != action.parent {
                    continue;
                }
                completed.push((json!({"label":label(&row),"sessionId":id,"_wakeGeneration":generation,"blockedOn":if row["ambientState"]=="waiting_approval"{"approval"}else{"question"}}),String::new(),String::new()));
                continue;
            }
            if !idle(&row) {
                continue;
            }
            let target = self.target(reports::parent(&row), &id)?;
            if target != action.parent {
                if !target.is_empty() {
                    schedule_for(
                        &mut self.state.lock().unwrap(),
                        &action.kind,
                        &target,
                        &id,
                        0,
                        chrono::Utc::now().timestamp_millis(),
                        1500,
                        action.remote,
                    );
                }
                continue;
            }
            let followed = action.remote && self.followed(&id);
            if (action.parent == reports::PARENT || followed) && self.holds(&row).await {
                let now = chrono::Utc::now().timestamp_millis();
                let mut state = self.state.lock().unwrap();
                let remote = action.remote;
                schedule_for(&mut state, &action.kind, &target, &id, 0, now, 5000, remote);
                continue;
            }
            let chat = self.chat(&id).await;
            let Some(current) = self.child(&id) else {
                continue;
            };
            if action.remote && !over(&current) && self.may_be_at_work(&current, &chat) {
                schedule_for(
                    &mut self.state.lock().unwrap(),
                    &action.kind,
                    &action.parent,
                    &id,
                    0,
                    chrono::Utc::now().timestamp_millis(),
                    5_000,
                    true,
                );
                continue;
            }
            let (task, reply) = final_turn(chat);
            // Cut off before its CLI wrote anything down, it still had a task.
            let cut_off = current["interrupted"] == true
                || over(&current) && (action.remote || current["user_prompts"].as_u64() > Some(0));
            // So had a dispatched one that is owed for: it was at work.
            let had = cut_off || action.remote && self.state.lock().unwrap().owed.contains_key(&id);
            let Some(task) = task.or_else(|| had.then(String::new)) else {
                // It was never given anything to do.
                self.state.lock().unwrap().owed.remove(&id);
                continue;
            };
            if !idle(&current) {
                continue;
            }
            if current["lastActivity"] != row["lastActivity"]
                || self.target(reports::parent(&current), &id)? != action.parent
            {
                schedule_for(
                    &mut self.state.lock().unwrap(),
                    &action.kind,
                    &action.parent,
                    &id,
                    0,
                    chrono::Utc::now().timestamp_millis(),
                    1500,
                    action.remote,
                );
                continue;
            }
            let interrupted = current["interrupted"] == true;
            let how = if interrupted {
                Some(child_finishes::INTERRUPTED.to_owned())
            } else if over(&current) {
                self.ending(&current)
            } else {
                // The user stopped only its turn: no finish either.
                let stopped = current["lastTurn"]["outcome"]
                    == workspacer_kernel::turn::TurnOutcome::Stopped.as_str();
                let by_user = self.state.lock().unwrap().stops.get(&id) == Some(&true);
                (stopped && by_user).then(|| child_finishes::STOPPED_BY_USER.into())
            }
            .or_else(|| {
                let state = self.state.lock().unwrap();
                state.owed.get(&id).and_then(|owed| owed.ended.clone())
            });
            let mut entry = json!({"label":label(&current),"sessionId":id,"cwd":current["cwd"],"stopped":over(&current)&&how.is_none(),"_wakeActivity":current["lastActivity"]});
            if let Some(how) = &how {
                entry["ended"] = how.clone().into();
            }
            let running = self.children_running(&id);
            if action.remote && !followed && running > 0 && !interrupted && !over(&current) {
                // A dispatch has one result, and this is not it: the worker
                // goes on when its own children report. If they never do, the
                // backstop comes back to it.
                continue;
            }
            if running > 0 {
                entry["running"] = running.into();
            }
            if !reply.is_empty() {
                let excerpt = fleet_messages::excerpt(&reply);
                entry["lastReply"] = excerpt.clone().into();
                if excerpt != reply.trim() {
                    entry["fullReply"] = reply.clone().into();
                }
            }
            if let Some(reason) = failure_reason(&current, &reply) {
                entry["failed"] = reason.into();
            }
            let mut contract = "absent";
            let mut outcome = None;
            if let Some(escalation) = worker_results::read_escalation(&reply) {
                if let Some(json) = escalation.json {
                    outcome = Some(json.clone().into());
                    entry["escalation"] = json.into();
                    contract = "escalated";
                }
                if let Some(error) = escalation.error {
                    entry["escalationError"] = error.into();
                }
            }
            if contract != "escalated" && !interrupted && current["resultSchema"].is_object() {
                let report = worker_results::read_result(&reply, &current["resultSchema"]);
                if let Some(json) = report.json {
                    outcome = serde_json::from_str(&json).ok();
                    entry["result"] = json.into();
                    contract = "valid";
                }
                if let Some(error) = report.error {
                    entry["resultError"] = error.into();
                    contract = "invalid";
                }
            }
            // The task is part of it: the same words ("Done.") answering a new
            // message are a new finish, not a repeat of the last one.
            let signature = format!(
                "{reply} {task} {} {} {}",
                if interrupted {
                    2
                } else if over(&current) {
                    1
                } else {
                    0
                },
                text(&entry, "failed"),
                if !text(&entry, "escalation").is_empty() {
                    "escalated"
                } else if !text(&entry, "escalationError").is_empty() {
                    "invalid-escalation"
                } else {
                    ""
                }
            );
            let prior = { self.state.lock().unwrap().signatures.get(&id).cloned() };
            let prior = prior.or_else(|| {
                self.replacements
                    .as_ref()
                    .and_then(|state| state.signature(&id))
            });
            if prior.as_deref() == Some(&signature) {
                self.settle(&id);
                continue;
            }
            self.state.lock().unwrap().finishes.insert(
                id.clone(),
                json!({"reply":reply,"stopped":over(&current),"parentSessionId":action.parent}),
            );
            if !action.remote
                && let Some(state) = &self.replacements
            {
                state.record_finish(&action.parent, &id, &reply, over(&current))?;
            }
            if !action.remote
                && !interrupted
                && let Some(history) = self.history.clone()
            {
                let session = id.clone();
                tokio::task::spawn_blocking(move || history.validated(&session, contract, outcome))
                    .await??;
            }
            if action.remote {
                // Its hub is told once, also when this one restarts meanwhile.
                entry["_told"] = signature.clone().into();
            }
            let item = (entry, signature, reply);
            if contract == "escalated" {
                escalated.push(item);
            } else {
                completed.push(item);
            }
        }
        let mut delivery_error = None;
        for (kind, items) in [
            ("worker-escalated", escalated),
            (action.kind.as_str(), completed),
        ] {
            let items: Vec<_> = items
                .into_iter()
                .filter(|(entry, _, _)| {
                    let id = text(entry, "sessionId");
                    let Some(row) = self.child(id) else {
                        return false;
                    };
                    if kind == "blocked" {
                        return !ended(&row)
                            && blocked(text(&row, "ambientState"))
                            && self.state.lock().unwrap().generations.get(id).copied()
                                == entry["_wakeGeneration"].as_u64();
                    }
                    let valid = idle(&row)
                        && row["lastActivity"] == entry["_wakeActivity"]
                        && self
                            .target(reports::parent(&row), id)
                            .is_ok_and(|parent| parent == action.parent);
                    if !valid
                        && idle(&row)
                        && let Ok(parent) = self.target(reports::parent(&row), id)
                    {
                        schedule_for(
                            &mut self.state.lock().unwrap(),
                            kind,
                            &parent,
                            id,
                            0,
                            chrono::Utc::now().timestamp_millis(),
                            1500,
                            action.remote,
                        );
                    }
                    valid
                })
                .collect();
            if items.is_empty() || (!action.remote && !self.available(&action.parent)) {
                continue;
            }
            let signatures: Vec<_> = items
                .iter()
                .filter(|(_, sig, _)| !sig.is_empty())
                .map(|(entry, sig, _)| (text(entry, "sessionId").to_owned(), sig.clone()))
                .collect();
            if action.remote {
                let receiver = self
                    .remote
                    .get()
                    .ok_or_else(|| anyhow!("remote wake return channel unavailable"))?;
                for (entry, signature, _) in items {
                    let id = text(&entry, "sessionId").to_owned();
                    let kind = match kind {
                        "blocked" => crate::services::topology::remote_dispatch::Kind::Blocked,
                        "worker-escalated" => {
                            crate::services::topology::remote_dispatch::Kind::WorkerEscalated
                        }
                        _ => crate::services::topology::remote_dispatch::Kind::WorkerFinished,
                    };
                    match receiver.report(id.clone(), kind, entry).await {
                        Ok(_) if !kind.terminal() => (),
                        // Written down, now or before: its hub gets it, however
                        // long the link is down.
                        Ok(reported) => {
                            self.settle(&id);
                            let mut state = self.state.lock().unwrap();
                            if reported {
                                state.signatures.insert(id.clone(), signature);
                            }
                            state.finishes.remove(&id);
                        }
                        Err(error) => {
                            if kind.terminal() {
                                schedule_for(
                                    &mut self.state.lock().unwrap(),
                                    "worker-finished",
                                    &action.parent,
                                    &id,
                                    0,
                                    chrono::Utc::now().timestamp_millis(),
                                    RETURN_AGAIN_MS,
                                    true,
                                );
                            }
                            delivery_error.get_or_insert(error);
                        }
                    }
                }
                continue;
            }
            let mut entries: Vec<_> = items.iter().map(|(entry, _, _)| entry.clone()).collect();
            if !ordinary
                && kind != "blocked"
                && let Some(history) = self.history.clone()
            {
                // Read after validation commits; use current durable ownership,
                // not a task pin cached when the worker was dispatched.
                let tasks = tokio::task::spawn_blocking(move || history.list()).await??;
                // The disk read yields. A resume, reparent or manager role
                // change must not deliver the old task instructions.
                if !self.available(&action.parent)
                    || (self.lookup)(&action.parent)
                        .is_none_or(|row| !SessionRow::new(&row).is_wake_target())
                    || entries.iter().any(|entry| {
                        let id = text(entry, "sessionId");
                        self.child(id).is_none_or(|row| {
                            !idle(&row)
                                || row["lastActivity"] != entry["_wakeActivity"]
                                || !self
                                    .target(reports::parent(&row), id)
                                    .is_ok_and(|parent| parent == action.parent)
                        })
                    })
                {
                    continue;
                }
                for entry in &mut entries {
                    let session = text(entry, "sessionId");
                    let instructions: Vec<_> = tasks
                        .iter()
                        .filter(|task| {
                            task["ownerSessionId"] == action.parent
                                && task["workflow"].is_object()
                                && task["workflow"]["steps"].as_array().is_some_and(|steps| {
                                    steps.iter().any(|step| step["sessionId"] == session)
                                })
                        })
                        .map(|task| {
                            crate::services::fleet::workflow_runtime::instructions(task, &tasks)
                        })
                        .collect();
                    if !instructions.is_empty() {
                        entry["workflowInstructions"] = instructions.join("\n\n").into();
                    }
                }
            }
            let sent = if action.parent == reports::PARENT {
                self.report(kind, entries.clone()).await
            } else {
                let message = fleet_messages::build(kind, &entries, ordinary)?;
                (self.delivery)(action.parent.clone(), message, signatures.clone()).await
            };
            if let Err(error) = sent {
                if !delivery::refused(&error) {
                    // It may have arrived: not told again, not even later.
                    for entry in entries.iter().filter(|_| kind != "blocked") {
                        self.settle(text(entry, "sessionId"));
                    }
                } else if let Some(wait) = delivery::retry_after(action.refused + 1) {
                    self.retry(&action.parent, kind, &entries, wait, action.refused + 1);
                } else {
                    let mut state = self.state.lock().unwrap();
                    for entry in &entries {
                        if let Some(owed) = state.owed.get_mut(text(entry, "sessionId")) {
                            owed.gave_up = true;
                        }
                    }
                }
                delivery_error.get_or_insert(error);
                continue;
            }
            if kind != "blocked" {
                for (entry, signature, reply) in items {
                    let id = text(&entry, "sessionId");
                    self.settle(id);
                    {
                        let mut state = self.state.lock().unwrap();
                        state.signatures.insert(id.into(), signature.clone());
                        if state
                            .finishes
                            .get(id)
                            .is_some_and(|finish| finish["reply"] == reply)
                        {
                            state.finishes.remove(id);
                        }
                    }
                    if let Some(state) = &self.replacements {
                        state.record_signature_for_finish(
                            id,
                            &signature,
                            &reply,
                            entry["stopped"] == true,
                        )?;
                    }
                }
            }
        }
        match delivery_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    /// News for the Lookout, which [`reports`] keeps until it can hear it.
    async fn report(&self, kind: &str, entries: Vec<Value>) -> Result<()> {
        let reports = self.reports.clone();
        let reports = reports.ok_or_else(|| anyhow!("this hub has no assistant"))?;
        let kind = kind.to_owned();
        Ok(tokio::task::spawn_blocking(move || reports.wake(&kind, &entries)).await?)
    }
    /// The parent knows how `id`'s work ended, unless it works again.
    fn settle(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if state
            .owed
            .get(id)
            .is_some_and(|owed| owed.finished || owed.interrupted)
        {
            state.owed.remove(id);
        }
    }
    /// The parent did not take this: tell it again in `wait` ms, from what the
    /// workers' rows say by then.
    fn retry(&self, parent: &str, kind: &str, entries: &[Value], wait: i64, refused: u32) {
        let at = chrono::Utc::now().timestamp_millis();
        let mut state = self.state.lock().unwrap();
        for entry in entries {
            schedule(
                &mut state,
                // Read again, a finish says itself whether it escalated.
                if kind == "worker-escalated" {
                    "worker-finished"
                } else {
                    kind
                },
                parent,
                text(entry, "sessionId"),
                entry["_wakeGeneration"].as_u64().unwrap_or(0),
                at,
                wait,
            );
        }
        for kind in ["worker-finished", "catch-up", "blocked"] {
            if let Some(group) = state.groups.get_mut(&(kind.into(), parent.into(), false)) {
                group.refused = group.refused.max(refused);
            }
        }
    }
    pub async fn tick(&self, now: i64) -> Result<()> {
        let mut first_error = None;
        for action in self.due(now, 16) {
            if let Err(error) = self.deliver_action(action).await {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    pub async fn run(self: Arc<Self>) -> Result<()> {
        let mut stop = self.stop.subscribe();
        if *stop.borrow() {
            return Ok(());
        }
        // Due wakes go out within half a second of their time.
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        let mut backstop = tokio::time::interval(Duration::from_secs(120));
        backstop.tick().await;
        let mut tasks = tokio::task::JoinSet::new();
        // One save at a time, off this loop: each is a file written whole.
        let mut saves = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _=stop.changed()=>break,
                _=backstop.tick()=>self.backstop(chrono::Utc::now().timestamp_millis()),
                _=interval.tick()=>{if saves.is_empty(){let service=self.clone();saves.spawn_blocking(move||service.save());}let now=chrono::Utc::now().timestamp_millis();for action in self.due(now,16usize.saturating_sub(tasks.len())){let service=self.clone();tasks.spawn(async move{service.deliver_action(action).await});}},
                Some(_)=saves.join_next()=>(),
                Some(result)=tasks.join_next()=>match result{Ok(Ok(()))=>(),Ok(Err(error))=>eprintln!("fleet wake was not confirmed: {error}"),Err(error)=>eprintln!("fleet wake task failed: {error}")},
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        while saves.join_next().await.is_some() {}
        tokio::task::spawn_blocking(move || self.save()).await?;
        Ok(())
    }
    pub fn close(&self) {
        self.stop.send_replace(true);
    }
}
impl Wakes {
    /// Re-queue the completions a handoff journal recorded, addressed to
    /// whichever manager owns the fleet now. Delivery dedups by signature.
    pub(crate) fn recover_handoff(&self, operation: &Value) {
        let parent = if operation["committed"] == true {
            text(operation, "successorSessionId")
        } else {
            text(operation, "sourceSessionId")
        };
        let mut state = self.state.lock().unwrap();
        for (id, signature) in operation["signatures"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.iter())
        {
            if let Some(signature) = signature.as_str() {
                state
                    .signatures
                    .entry(id.clone())
                    .or_insert_with(|| signature.into());
            }
        }
        let ids: BTreeSet<_> = operation["workerIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .chain(
                operation["finishes"]
                    .as_object()
                    .into_iter()
                    .flat_map(|map| map.keys().map(String::as_str)),
            )
            .collect();
        for id in ids {
            schedule(
                &mut state,
                "worker-finished",
                parent,
                id,
                0,
                chrono::Utc::now().timestamp_millis(),
                0,
            );
        }
    }
}
/// Which message a session last worked on (`None`: it was never given one),
/// and what it last said. The message is named by its place in the
/// conversation, so an unreadable conversation names it only as unknown.
/// An engine that started again says idle of a worker whose process went on
/// meanwhile, also in the middle of its turn.
fn doubt(unsure: &mut BTreeMap<String, (u64, i64)>, row: &Value) {
    if !row["lastTurn"].is_object() {
        let now = chrono::Utc::now().timestamp_millis();
        unsure.insert(text(row, "sessionId").into(), (0, now));
    }
}
pub(crate) fn final_turn(result: Result<Value>) -> (Option<String>, String) {
    let unknown = || (Some("?".to_owned()), String::new());
    let Ok(value) = result else {
        return unknown();
    };
    let Some(items) = value.get("items").filter(|items| !items.is_null()) else {
        return (None, String::new());
    };
    let Some(items) = items.as_array() else {
        return unknown();
    };
    let (mut task, mut reply) = (None, String::new());
    let (mut messages, mut pieces) = (0, Pieces::default());
    for (index, item) in items.iter().enumerate() {
        let kind = text(item, "kind");
        let is_more = pieces.is_more(kind, item["message_id"].as_str());
        match kind {
            "user_message" => {
                messages += 1;
                // An item's id outlives the retained window moving; the count
                // stands in for an engine that sends none.
                task = Some(match value["item_ids"][index].as_u64() {
                    Some(id) => format!("@{id}"),
                    None => format!("#{messages}"),
                });
            }
            // Workspacer's notices are not the agent's words.
            "assistant_text" if item["notice"] != true => {
                if !is_more {
                    reply.clear();
                }
                reply.push_str(text(item, "text"));
            }
            _ => (),
        }
    }
    (task, reply)
}
/// Why the last turn of `row` failed, when it did: what the row records about
/// it (`lastTurn`), or for a row without that, what `reply` says.
pub fn failure_reason(row: &Value, reply: &str) -> Option<String> {
    use workspacer_kernel::turn::TurnEnd;
    // Once the session is over, the record may be of that end (a process that
    // died failed its turn), which is told as one.
    let turn = TurnEnd::read(&row["lastTurn"]).filter(|_| !over(row));
    let raw = match &turn {
        Some(turn) if turn.outcome.fell_short() => {
            let why = turn.why();
            // "Error:" is the transcript's marker, "API Error:" the provider's.
            why.strip_prefix("⚠️ Error: ").unwrap_or(why)
        }
        Some(_) => return None,
        None => reply
            .trim_start_matches(crate::services::fleet::progress::js_space)
            .strip_prefix("⚠️ Error: ")?,
    };
    let raw = raw.split('\n').next().unwrap_or("");
    let flat = crate::services::fleet::progress::flatten_note(raw);
    let flattened = regex::Regex::new(r" [—–-]{1,2} ")
        .unwrap()
        .replace_all(&flat, " - ");
    let reason = if flattened.is_empty() {
        "the provider reported an error with no message".into()
    } else {
        fleet_messages::clip(&flattened, 200, "…")
    };
    let usage=regex::Regex::new(r"(?i)out of (?:usage )?credits|credit balance|insufficient credits?|\b(?:session|usage|weekly|monthly|daily) limit\b").unwrap();
    Some(
        if row["statusLine"]["overageOutOfCredits"] == true && usage.is_match(&reason) {
            format!("out of credits (overage disabled) - {reason}")
        } else {
            reason
        },
    )
}

/// The wakes of an engine-owning hub (`Services::build`), delivered through
/// the session service's own send ([`super::delivery`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    engine: claudemon::daemon::embedded::EmbeddedClient,
    lookup: OwnerLookup,
    rows: crate::services::Rows,
    enrichers: crate::services::sessions::snapshots::SnapshotEnrichers,
    tasks: Option<Arc<TaskStore>>,
    lineage: Option<&crate::services::fleet::hooks::Lineage>,
    delivery: &Arc<crate::services::fleet::delivery::FleetDelivery>,
    directory: Option<&std::path::Path>,
    reports: Option<Arc<reports::Reports>>,
) -> Arc<Wakes> {
    let list: Inventory = Arc::new(move || {
        let rows: Vec<_> = rows.read().unwrap().values().cloned().collect();
        rows.into_iter().map(|row| enrichers.apply(row)).collect()
    });
    let capture_engine = engine.clone();
    let capture: Capture = Arc::new(move |id| {
        let engine = capture_engine.clone();
        Box::pin(async move {
            let id = url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>();
            engine
                .request(claudemon::daemon::embedded::Command::Request {
                    method: "GET".into(),
                    path: format!("/sessions/{id}/conversation"),
                    payload: None,
                })
                .await
        })
    });
    let mut wakes = Wakes::new(
        lookup,
        list,
        capture,
        delivery.wakes(),
        tasks,
        lineage.map(|lineage| lineage.state.clone()),
    );
    if let Some(directory) = directory {
        wakes.persist(directory.join("child-finishes.json"));
    }
    if let Some(reports) = reports {
        wakes.report_to(reports);
    }
    wakes
}

#[cfg(test)]
mod remote_tests {
    use super::*;
    use crate::services::topology::remote_dispatch::{Kind, return_channel::TestReturns};
    /// The service, its return channel, the session rows it reads, and the sends.
    type Fixture = (
        Arc<Wakes>,
        Arc<TestReturns>,
        Arc<Mutex<BTreeMap<String, Value>>>,
        Arc<Mutex<Vec<String>>>,
    );
    fn fixture() -> Fixture {
        let rows = Arc::new(Mutex::new(BTreeMap::from([
            (
                "worker".into(),
                json!({"sessionId":"worker","parentSessionId":"remote-parent","cwd":"/execution/repo","ambientState":"streaming","lastActivity":1}),
            ),
            // Deliberately shares the foreign parent's ID. A finish must not be
            // routed here just because two hubs chose the same session string.
            (
                "remote-parent".into(),
                json!({"sessionId":"remote-parent","isWakeTarget":true,"ambientState":"idle"}),
            ),
        ])));
        let lookup = rows.clone();
        let inventory = rows.clone();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let deliveries = sent.clone();
        let service = Wakes::new(
            Arc::new(move |id| lookup.lock().unwrap().get(id).cloned()),
            Arc::new(move || inventory.lock().unwrap().values().cloned().collect()),
            Arc::new(|_| {
                Box::pin(async {
                    Ok(
                        json!({"items":[{"kind":"user_message","text":"task"},{"kind":"assistant_text","text":"done"},
                            {"kind":"assistant_text","text":"Pi stopped.","notice":true},
                            {"kind":"board","id":"b","title":"Report"}]}),
                    )
                })
            }),
            Arc::new(move |id, _, _| {
                let deliveries = deliveries.clone();
                Box::pin(async move {
                    deliveries.lock().unwrap().push(id);
                    Ok(())
                })
            }),
            None,
            None,
        );
        let returns = TestReturns::new();
        service.attach_returns(returns.clone());
        (service, returns, rows, sent)
    }
    /// Its rows never showed the turn, so what the engine's updates said does.
    #[tokio::test]
    async fn a_turn_between_two_rows_is_a_finish_and_an_idle_row_alone_is_not() {
        let (service, returns, rows, _) = fixture();
        let idle = {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["ambientState"] = json!("idle");
            worker.clone()
        };
        service.observe(&idle, 0);
        service.observe(&idle, 10);
        service.tick(10_000).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
        service.worked("worker");
        service.observe(&idle, 20_000);
        service.observe(&idle, 20_010);
        service.tick(30_000).await.unwrap();
        assert_eq!(returns.entries.lock().unwrap().len(), 1);
        // Still at work when read: its end is a later row's.
        let mut busy = idle.clone();
        busy["ambientState"] = json!("streaming");
        service.worked("worker");
        service.observe(&busy, 40_000);
        assert!(service.state.lock().unwrap().groups.is_empty());
    }
    /// Its hub was killed in its turn. The engine that came back calls it idle
    /// at once, and its chat may still be empty.
    #[tokio::test]
    async fn a_worker_still_at_its_turn_after_a_restart_is_not_reported_yet() {
        for recorded in [true, false] {
            let (service, returns, rows, _) = fixture();
            let now = chrono::Utc::now().timestamp_millis();
            let mut row = rows.lock().unwrap()["worker"].clone();
            row["lastActivity"] = json!(now - 60_000);
            service.prime(&[row.clone()]);
            row["ambientState"] = json!("idle");
            rows.lock().unwrap().insert("worker".into(), row.clone());
            service.prime(&[row.clone()]);
            for at in [now + 20_000, now + 40_000] {
                service.tick(at).await.unwrap();
                assert!(returns.entries.lock().unwrap().is_empty());
                assert!(service.state.lock().unwrap().owed.contains_key("worker"));
                assert!(service.owing().contains("worker"));
            }
            if recorded {
                row["lastTurn"] = json!({"outcome":"finished","at":now});
                rows.lock().unwrap().insert("worker".into(), row);
            } else {
                // Its chat ends in its own words, and nothing was added since.
                let mut state = service.state.lock().unwrap();
                state.unsure.get_mut("worker").unwrap().1 -= SAID_MS;
            }
            service.tick(now + 60_000).await.unwrap();
            assert_eq!(returns.entries.lock().unwrap().len(), 1);
        }
    }
    #[tokio::test]
    async fn boot_idle_remote_finish_backstop_reports_once_without_local_delivery() {
        let (service, returns, rows, sent) = fixture();
        let restored = {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["ambientState"] = json!("idle");
            worker["lastActivity"] = json!(1);
            worker.clone()
        };
        // This observer has never seen a working→idle transition. The row was
        // already idle when the host restarted; only backstop can recover it.
        service.prime(&[restored]);
        service.backstop(180_001);
        service.tick(180_001).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
        for at in [180_002, 240_002] {
            service.backstop(at);
            service.tick(at).await.unwrap();
        }
        let entries = returns.entries.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, Kind::WorkerFinished);
        assert_eq!(entries[0].1["sessionId"], "worker");
        assert_eq!(entries[0].1["lastReply"], "done");
        assert!(sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn terminal_wake_uses_owned_remote_channel_despite_local_identity_collision() {
        let (service, returns, rows, sent) = fixture();
        let before = rows.lock().unwrap()["worker"].clone();
        service.prime(&[before]);
        let after = {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["ambientState"] = json!("idle");
            worker["lastActivity"] = json!(2);
            worker.clone()
        };
        service.observe(&after, 1000);
        service.tick(2500).await.unwrap();
        assert!(sent.lock().unwrap().is_empty());
        {
            let entries = returns.entries.lock().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, Kind::WorkerFinished);
            assert_eq!(entries[0].1["lastReply"], "done");
        }
        service.backstop(200_000);
        service.tick(200_000).await.unwrap();
        assert_eq!(returns.entries.lock().unwrap().len(), 1);
    }
    /// It ended before it did a thing (its CLI is not signed in, say): nobody
    /// on its own hub sees that, so it hears, and once.
    #[tokio::test]
    async fn a_dispatched_worker_that_is_over_at_once_is_reported() {
        let (service, returns, rows, sent) = fixture();
        let row = {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["ambientState"] = json!("idle");
            worker["status"] = json!("ended");
            worker.clone()
        };
        for at in [1_000, 10_000] {
            service.observe(&row, at);
            service.tick(at + 5_000).await.unwrap();
        }
        let entries = returns.entries.lock().unwrap();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].0, Kind::WorkerFinished);
        assert!(sent.lock().unwrap().is_empty());
    }
    /// One that ended long ago, before this hub reported any, is no news.
    #[tokio::test]
    async fn a_dispatched_worker_long_over_is_not_reported() {
        let (service, returns, rows, _) = fixture();
        let mut row = rows.lock().unwrap()["worker"].clone();
        row["ambientState"] = json!("idle");
        row["status"] = json!("ended");
        rows.lock().unwrap().insert("worker".into(), row.clone());
        service.prime(&[row.clone()]);
        let now = RETURN_STALE_MS + 1_000;
        service.observe(&row, now);
        service.tick(now + 60_000).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
    }
    /// Closed, or continued as another session: no later row shows its end.
    #[tokio::test]
    async fn a_dispatched_worker_that_leaves_is_reported_first() {
        for switched in [None, Some("other")] {
            let (service, returns, rows, _) = fixture();
            let row = rows.lock().unwrap()["worker"].clone();
            service.prime(&[row]);
            service.report_leaving("worker", switched).await;
            service.report_leaving("remote-parent", switched).await;
            service.forget("worker");
            let entries = returns.entries.lock().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, Kind::WorkerFinished);
            let entry = &entries[0].1;
            assert_eq!(entry["lastReply"], "done");
            match switched {
                None => assert_eq!(entry["stopped"], true),
                Some(_) => assert!(entry["ended"].as_str().unwrap().ends_with("session:other")),
            }
        }
    }
    /// Its user stopped it, then closed it: that is what its hub hears. One
    /// long at rest is no news on its way out either.
    #[tokio::test]
    async fn a_stopped_worker_that_is_closed_is_said_to_be_stopped() {
        for (age, reports) in [(1_000, 1), (RETURN_STALE_MS + 1_000, 0)] {
            let (service, returns, rows, _) = fixture();
            let row = rows.lock().unwrap()["worker"].clone();
            service.prime(&[row]);
            service.stopping("worker", true);
            {
                let mut rows = rows.lock().unwrap();
                let worker = rows.get_mut("worker").unwrap();
                worker["ambientState"] = json!("idle");
                worker["status"] = json!("ended");
                worker["lastActivity"] = json!(chrono::Utc::now().timestamp_millis() - age);
            }
            service.report_leaving("worker", None).await;
            let entries = returns.entries.lock().unwrap();
            assert_eq!(entries.len(), reports);
            for (_, entry) in entries.iter() {
                assert_eq!(entry["ended"], child_finishes::STOPPED_BY_USER);
            }
        }
    }
    /// The user stopped its turn, and the session stays: it did not finish.
    #[tokio::test]
    async fn a_worker_whose_turn_the_user_stopped_did_not_finish() {
        for by_user in [true, false] {
            let (service, returns, rows, _) = fixture();
            let mut row = rows.lock().unwrap()["worker"].clone();
            row["ambientState"] = json!("streaming");
            service.prime(&[row.clone()]);
            service.stopping("worker", by_user);
            row["ambientState"] = json!("idle");
            row["lastTurn"] = json!({"at":1,"outcome":"stopped"});
            rows.lock().unwrap().insert("worker".into(), row.clone());
            let now = chrono::Utc::now().timestamp_millis();
            service.observe(&row, now);
            service.tick(now + 2_000).await.unwrap();
            let entries = returns.entries.lock().unwrap();
            let ended = by_user.then_some(child_finishes::STOPPED_BY_USER);
            assert_eq!(entries[0].1["ended"].as_str(), ended);
        }
    }
    /// Its hub hears of each turn: the answer to a later message too, and once
    /// its own agents are done, however it was started.
    #[tokio::test]
    async fn a_followed_worker_reports_each_turn_once_its_children_are_done() {
        let (service, returns, rows, sent) = fixture();
        let follows = std::sync::atomic::Ordering::SeqCst;
        returns.follows.store(true, follows);
        let turn = |id: &str, mode: &str, at: i64| {
            let row = {
                let mut rows = rows.lock().unwrap();
                let parent = if id == "worker" { "far" } else { "worker" };
                let row = rows
                    .entry(id.into())
                    .or_insert_with(|| json!({"sessionId":id,"parentSessionId":parent}));
                row["ambientState"] = json!(mode);
                row["lastActivity"] = json!(at);
                row.clone()
            };
            service.observe(&row, at);
        };
        let count = || returns.entries.lock().unwrap().len();
        let now = chrono::Utc::now().timestamp_millis();
        turn("worker", "streaming", now);
        turn("worker", "idle", now + 1_000);
        service.tick(now + 3_000).await.unwrap();
        assert_eq!(count(), 1);
        assert!(!service.owes("worker"));

        turn("worker", "streaming", now + 4_000);
        assert!(service.owes("worker"));
        turn("child", "streaming", now + 5_000);
        turn("worker", "idle", now + 6_000);
        service.tick(now + 8_000).await.unwrap();
        // It waits for its child, for as long as that works.
        assert_eq!(count(), 1);
        turn("child", "idle", now + 60_000);
        service.tick(now + 62_000).await.unwrap();
        sent.lock().unwrap().clear();
        turn("worker", "streaming", now + 63_000);
        // The same words: the task is another one.
        service.state.lock().unwrap().signatures.clear();
        turn("worker", "idle", now + 64_000);
        service.tick(now + 70_000).await.unwrap();
        assert_eq!(count(), 2);
        assert!(returns.entries.lock().unwrap()[1].1["_told"].is_string());
        // Closed while it rests: that is no news.
        service.report_leaving("worker", None).await;
        assert_eq!(count(), 2);
    }
    /// A dispatch has one result: not the turn it hands work on in.
    #[tokio::test]
    async fn a_dispatched_worker_is_not_finished_while_its_children_run() {
        let (service, returns, rows, _) = fixture();
        rows.lock().unwrap().insert(
            "grandchild".into(),
            json!({"sessionId":"grandchild","parentSessionId":"worker","ambientState":"streaming","lastActivity":1}),
        );
        let turn = |id: &str, mode: &str, at: i64| {
            let row = {
                let mut rows = rows.lock().unwrap();
                let row = rows.get_mut(id).unwrap();
                row["ambientState"] = json!(mode);
                row["lastActivity"] = json!(at);
                row.clone()
            };
            service.observe(&row, at);
        };
        turn("grandchild", "streaming", 500);
        turn("worker", "streaming", 600);
        turn("worker", "idle", 1_000);
        service.tick(10_000).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
        turn("grandchild", "idle", 20_000);
        service.tick(20_500 + SETTLE_MS).await.unwrap();
        turn("worker", "streaming", 21_000);
        turn("worker", "idle", 22_000);
        service.tick(40_000).await.unwrap();
        assert_eq!(returns.entries.lock().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn remote_block_wakes_origin_and_local_managers_only_after_surviving_delay() {
        let (service, returns, rows, sent) = fixture();
        let blocked = {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["ambientState"] = json!("waiting_approval");
            worker.clone()
        };
        service.observe(&blocked, 1000);
        service.tick(20_999).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
        service.tick(21_000).await.unwrap();
        service.tick(22_500).await.unwrap();
        let entries = returns.entries.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, Kind::Blocked);
        assert_eq!(entries[0].1["blockedOn"], "approval");
        assert_eq!(*sent.lock().unwrap(), vec!["remote-parent"]);
    }
    #[tokio::test]
    async fn resumed_remote_activity_cancels_block_and_finished_notifications() {
        let (service, returns, rows, sent) = fixture();
        for (mode, at) in [
            ("waiting_approval", 1000),
            ("streaming", 2000),
            ("idle", 3000),
            ("streaming", 4000),
        ] {
            let row = {
                let mut rows = rows.lock().unwrap();
                let row = rows.get_mut("worker").unwrap();
                row["ambientState"] = json!(mode);
                row["lastActivity"] = json!(at);
                row.clone()
            };
            service.observe(&row, at);
        }
        service.tick(30_000).await.unwrap();
        assert!(returns.entries.lock().unwrap().is_empty());
        assert!(sent.lock().unwrap().is_empty());
    }
}
