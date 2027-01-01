//! What the agents the Lookout started report to it.
//!
//! A session the Lookout starts is the user's: it has no parent, so none of a
//! parent's wakes name it. The hub marks its launch ([`MARK`]) instead. The
//! mark names the role and not a session, so a reset of the Lookout's
//! conversation, a restart of the hub and a resume of the session all keep
//! it, and a caller can neither claim nor forge it.
//!
//! The scheduling is the ordinary one: [`crate::services::fleet::wakes`] and
//! `progress` take [`PARENT`] for the parent of a marked session. What they
//! would send to a parent they put here. [`Reports`] saves it
//! (`lookout-reports.json`) and tells the Lookout when it is free to hear,
//! several reports in one message. Nothing here wakes the Lookout, or even
//! runs a timer, while there is nothing to tell.
use super::{Lookout, now_ms};
use crate::services::{
    fleet::{
        child_finishes, delivery, fleet_messages,
        progress::{self, Deliver, flatten_note},
        task_store::OwnerLookup,
    },
    sessions::row::SessionRow,
};
use anyhow::{Result, bail};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

/// On the launch record, and so the row, of a session the Lookout started.
pub(crate) use crate::services::launch::result_contracts::REPORTS_TO_LOOKOUT as MARK;
/// The parent of a marked session, for the wakes. Never a session's id.
pub(crate) const PARENT: &str = "@lookout";
const FILE: &str = "lookout-reports.json";

/// How long the first report waits for others to go with it.
const TOGETHER_MS: i64 = 2_000;
/// The longest a report waits for the Lookout to finish its turn.
const MAX_WAIT_MS: i64 = 5 * 60 * 1000;
/// How often a waiting report looks whether the Lookout is free.
const LOOK: Duration = Duration::from_secs(1);
/// The same while it is not running at all.
const LOOK_AWAY: Duration = Duration::from_secs(5);
/// How long a closing hub waits for a delivery under way.
const CLOSING: Duration = Duration::from_secs(3);
/// What is shown of an agent's last message; the rest is one read away.
const LAST_MESSAGE: usize = 1_500;
/// Of a message shown whole below its line, what the line repeats.
const LINE: usize = 160;
/// The longest message an agent sends the Lookout.
const MAX_MESSAGE: usize = 1_500;
/// Reports in one message, and roughly its longest.
const MESSAGE_REPORTS: usize = 12;
const MESSAGE_CHARS: usize = 12_000;
/// Reports kept for a Lookout nobody brings back, and notes of one session.
const MAX_KEPT: usize = 200;
const MAX_NOTES: usize = 10;
/// Dispatches to linked machines whose last report is known.
const MAX_HEARD: usize = 1_024;
/// How long a linked machine has to say whether a session still waits.
const AFAR: Duration = Duration::from_secs(5);

/// `row`'s session was started by the Lookout and has no parent of its own.
pub(crate) fn marked(row: &Value) -> bool {
    parent(row) == PARENT
}
/// The parent `row`'s session reports to: its own, or [`PARENT`].
pub(crate) fn parent(row: &Value) -> &str {
    match row["parentSessionId"].as_str().unwrap_or("") {
        "" if row[MARK] == true => PARENT,
        // Nothing but the mark says so.
        PARENT => "",
        parent => parent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Finished,
    Blocked,
    Note,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Report {
    id: u64,
    kind: Kind,
    at: i64,
    entry: Value,
}
impl Report {
    fn session(&self) -> &str {
        self.entry["sessionId"].as_str().unwrap_or("")
    }
}
#[derive(Default)]
struct State {
    reports: Vec<Report>,
    next: u64,
    /// The last report of each dispatch to a linked machine that was put here,
    /// and when: the other hub sends again what it is not sure of.
    heard: BTreeMap<String, (u64, i64)>,
    /// When the next delivery may go.
    due: i64,
    refused: u32,
}
/// The row of a session on a linked machine: `hub`, `sessionId`.
pub(crate) type Afar =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Result<Value>> + Send + Sync>;
struct Host {
    lookout: Weak<Lookout>,
    lookup: OwnerLookup,
    deliver: Deliver,
}
pub struct Reports {
    path: Option<PathBuf>,
    state: Mutex<State>,
    /// One save at a time, in order.
    saving: Mutex<()>,
    host: OnceLock<Host>,
    afar: OnceLock<Afar>,
    changed: tokio::sync::Notify,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Reports {
    /// The reports an earlier run left in `directory` (none: kept in memory).
    /// A file that cannot be read starts empty.
    pub(crate) fn open(directory: Option<PathBuf>) -> Arc<Self> {
        let path = directory.map(|directory| directory.join(FILE));
        let saved = path
            .as_deref()
            .map(|path| super::read(path, "the reports for the assistant"))
            .unwrap_or_default();
        let reports: Vec<Report> =
            serde_json::from_value(saved["reports"].clone()).unwrap_or_default();
        Arc::new(Self {
            path,
            state: Mutex::new(State {
                next: reports.iter().map(|report| report.id).max().unwrap_or(0) + 1,
                reports,
                heard: serde_json::from_value(saved["heard"].clone()).unwrap_or_default(),
                ..State::default()
            }),
            saving: Mutex::new(()),
            host: OnceLock::new(),
            afar: OnceLock::new(),
            changed: tokio::sync::Notify::new(),
            stop: tokio::sync::watch::channel(false).0,
        })
    }
    /// Who hears the reports, and how.
    pub(crate) fn attach(&self, lookout: Weak<Lookout>, lookup: OwnerLookup, deliver: Deliver) {
        let _ = self.host.set(Host {
            lookout,
            lookup,
            deliver,
        });
    }
    /// How to ask for a session on a linked machine.
    pub(crate) fn attach_afar(&self, afar: Afar) {
        let _ = self.afar.set(afar);
    }
    /// Blocks.
    fn save(&self) {
        if let Err(error) = self.saved() {
            eprintln!("the reports for the assistant could not be saved: {error:#}");
        }
    }
    fn saved(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let _saving = self.saving.lock().unwrap();
        let (reports, heard) = {
            let state = self.state.lock().unwrap();
            (state.reports.clone(), state.heard.clone())
        };
        let mut document = json!({"version": 1, "reports": reports});
        if !heard.is_empty() {
            document["heard"] = json!(heard);
        }
        crate::services::platform::atomic_json(path, &document, true)
    }
    /// Report `seq` of `dispatch`, an agent the Lookout started on the linked
    /// machine `hub`; `seq` 0 is this hub's own word about it. Each is put here
    /// once, however often it is sent. An error: it is not saved, and has to be
    /// sent again. Blocks.
    pub(crate) fn hear_from_afar(
        &self,
        dispatch: &str,
        hub: &str,
        seq: u64,
        kind: crate::services::topology::remote_dispatch::Kind,
        entry: &Value,
    ) -> Result<()> {
        use crate::services::topology::remote_dispatch::Kind as Sent;
        let mut entry = entry.clone();
        entry["hub"] = hub.into();
        let (kind, entry) = match kind {
            Sent::Progress => (Kind::Note, entry),
            Sent::Blocked => (Kind::Blocked, kept(&entry)),
            Sent::WorkerFinished | Sent::WorkerEscalated => (Kind::Finished, short(&entry)),
        };
        if seq > 0 {
            let mut state = self.state.lock().unwrap();
            let heard = state.heard.get(dispatch);
            if heard.is_some_and(|(last, _)| *last >= seq) {
                drop(state);
                // It may not have been saved the last time.
                return self.saved();
            }
            if state.heard.len() >= MAX_HEARD
                && let Some(oldest) = state
                    .heard
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(id, _)| id.clone())
            {
                state.heard.remove(&oldest);
            }
            state.heard.insert(dispatch.into(), (seq, now_ms()));
            add(&mut state, kind, vec![entry]);
        } else {
            add(&mut self.state.lock().unwrap(), kind, vec![entry]);
        }
        let saved = self.saved();
        self.changed.notify_one();
        saved
    }
    fn put(&self, kind: Kind, entries: Vec<Value>) {
        add(&mut self.state.lock().unwrap(), kind, entries);
        self.save();
        self.changed.notify_one();
    }
    /// What `wakes` would tell a parent: finishes and escalations, or
    /// (`blocked`) sessions that wait on someone. Blocks.
    pub(crate) fn wake(&self, kind: &str, entries: &[Value]) {
        let (kind, entries) = if kind == "blocked" {
            (Kind::Blocked, entries.iter().map(kept).collect())
        } else {
            (Kind::Finished, entries.iter().map(short).collect())
        };
        self.put(kind, entries);
    }
    /// A progress note of `row`'s session. Blocks.
    pub(crate) fn note(&self, row: &Value, note: &str, decision: bool) {
        self.put(Kind::Note, vec![said(row, note, decision, false)]);
    }
    /// `send_message` to the Lookout from the session of `row`. Blocks.
    pub(crate) fn message(&self, row: &Value, text: &str) -> Result<()> {
        if !marked(row) {
            let parent = row["parentSessionId"].as_str().unwrap_or("");
            if parent.is_empty() {
                bail!(
                    "sessions.sendMessage: the user's assistant hears only from the agents it started, and it did not start you. Nothing was sent. Tell the user in your reply instead."
                );
            }
            bail!(
                "sessions.sendMessage: the user's assistant hears only from the agents it started. Nothing was sent. You report to your own parent, session {parent}."
            );
        }
        checked(text)?;
        let id = SessionRow::new(row).id_wire().unwrap_or("").to_owned();
        let untold = {
            let state = self.state.lock().unwrap();
            let mine = |r: &&Report| r.kind == Kind::Note && r.session() == id;
            state.reports.iter().filter(mine).count()
        };
        if untold >= MAX_NOTES {
            bail!(
                "sessions.sendMessage: the assistant is busy and has {untold} messages of yours to read first. Nothing was sent. Go on, or end your turn with what it must know: your last message reaches it too."
            );
        }
        self.put(Kind::Note, vec![said(row, text, false, true)]);
        Ok(())
    }
    /// The user closed a session whose work was not over.
    pub(crate) fn closed_by_user(&self, id: &str, label: &str, cwd: &str) {
        self.put(
            Kind::Finished,
            vec![json!({"label": label, "sessionId": id, "cwd": cwd,
                "ended": child_finishes::STOPPED_BY_USER})],
        );
    }
    /// The work of `from` goes on as the session of `row`, in another
    /// provider. `from` was stopped for that, which may have been told as a
    /// stop: this puts it right. Blocks.
    pub(crate) fn continued(&self, from: &str, row: &Value) {
        let view = SessionRow::new(row);
        {
            let mut state = self.state.lock().unwrap();
            state
                .reports
                .retain(|report| report.session() != from || report.kind == Kind::Note);
            for report in &mut state.reports {
                if report.session() == from {
                    report.entry["sessionId"] = view.id_wire().into();
                }
            }
        }
        self.note(row, &moved_note(from, row), false);
    }
    /// An agent closed `id`: the Lookout itself, as a rule. Nothing it still
    /// had to say matters. Blocks.
    pub(crate) fn forget(&self, id: &str) {
        let forgot = {
            let mut state = self.state.lock().unwrap();
            let before = state.reports.len();
            state.reports.retain(|report| report.session() != id);
            state.reports.len() < before
        };
        if forgot {
            self.save();
        }
    }
    pub(crate) fn close(&self) {
        self.stop.send_replace(true);
    }
    /// Tell the Lookout what is due, until [`Self::close`].
    pub(crate) async fn run(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        while !*stop.borrow_and_update() {
            let step = self.clone().step(now_ms());
            tokio::pin!(step);
            let wait = tokio::select! {
                _ = stop.changed() => {
                    // One under way may arrive: wait for it, or it would be
                    // told again after the restart.
                    let _ = tokio::time::timeout(CLOSING, step).await;
                    return;
                }
                wait = &mut step => wait,
            };
            tokio::select! {
                _ = stop.changed() => return,
                _ = self.changed.notified() => (),
                () = async {
                    match wait {
                        Some(wait) => tokio::time::sleep(wait).await,
                        // Nothing to tell: nothing runs until there is.
                        None => std::future::pending().await,
                    }
                } => (),
            }
        }
    }
    /// Deliver what can go now. How long until it is worth trying again;
    /// `None` when nothing is waiting.
    pub(super) async fn step(self: Arc<Self>, now: i64) -> Option<Duration> {
        let since = {
            let state = self.state.lock().unwrap();
            let first = state.reports.iter().map(|report| report.at).min()?;
            if state.due > now {
                return Some(Duration::from_millis((state.due - now) as u64));
            }
            first
        };
        let Some((host, lookout)) = self
            .host
            .get()
            .and_then(|host| Some((host, host.lookout.upgrade()?)))
        else {
            return Some(LOOK_AWAY);
        };
        let free = |id: &str| free(&(host.lookup)(id)?, now - since);
        match lookout.session_id().map(|id| free(&id)) {
            Some(Some(true)) => (),
            Some(Some(false)) => return Some(LOOK),
            _ => return Some(LOOK_AWAY),
        }
        // A reset waits for this, as for the user's message, so the reports
        // go into the conversation that goes on.
        let _hold = lookout.hold_conversation().await;
        let Some(id) = lookout.session_id().filter(|id| free(id) == Some(true)) else {
            return Some(LOOK);
        };
        if *self.stop.borrow() {
            return None;
        }
        let away = self.blocked_afar().await;
        let (batch, mut entries) = self.batch(&host.lookup, &away);
        if lookout.unbriefed(&id)
            && let Some(entry) = entries.first_mut()
        {
            entry["fresh"] = true.into();
        }
        let settle = |refused: bool| {
            let now = now.max(now_ms());
            let mut state = self.state.lock().unwrap();
            if refused {
                state.refused += 1;
                let wait = delivery::retry_after(state.refused).unwrap_or(MAX_WAIT_MS);
                state.due = now + wait;
            } else {
                state.reports.retain(|report| !batch.contains(&report.id));
                state.refused = 0;
                state.due = now + TOGETHER_MS;
            }
        };
        if entries.is_empty() {
            settle(false);
        } else {
            let text = fleet_messages::build("report", &entries, true)
                .expect("a kind of message the hub sends");
            let sent = (host.deliver)(id, text).await;
            if let Err(error) = &sent {
                eprintln!("the assistant was not told of its agents: {error:#}");
            }
            // One that may have arrived is not told twice.
            settle(sent.is_err_and(|error| delivery::refused(&error)));
        }
        let me = self.clone();
        let _ = tokio::task::spawn_blocking(move || me.save()).await;
        Some(Duration::ZERO)
    }
    /// The reports the next message settles, and what it says of them.
    /// The rows of the sessions on linked machines that a report says wait on
    /// someone. `None` where the machine does not answer.
    async fn blocked_afar(&self) -> BTreeMap<String, Option<Value>> {
        let blocked: Vec<(String, String)> = {
            let state = self.state.lock().unwrap();
            let blocked = state.reports.iter().filter(|r| r.kind == Kind::Blocked);
            blocked
                .filter_map(|r| Some((r.entry["hub"].as_str()?.into(), r.session().into())))
                .take(MESSAGE_REPORTS)
                .collect()
        };
        let Some(afar) = self.afar.get() else {
            return BTreeMap::new();
        };
        let rows = blocked.into_iter().map(|(hub, id)| async move {
            let row = tokio::time::timeout(AFAR, afar(hub, id.clone())).await;
            (id, row.ok().and_then(Result::ok))
        });
        futures_util::future::join_all(rows)
            .await
            .into_iter()
            .collect()
    }
    fn batch(
        &self,
        lookup: &OwnerLookup,
        away: &BTreeMap<String, Option<Value>>,
    ) -> (Vec<u64>, Vec<Value>) {
        let reports = self.state.lock().unwrap().reports.clone();
        let (mut ids, mut entries, mut size) = (Vec::new(), Vec::new(), 0);
        for report in reports {
            let entry = if report.kind == Kind::Blocked {
                let row = if report.entry["hub"].is_string() {
                    away.get(report.session()).cloned().flatten()
                } else {
                    lookup(report.session())
                };
                // Settled meanwhile: no longer news. What cannot be asked now
                // is told as it was reported.
                let told = match row {
                    Some(row) => waiting(&row, &report.entry),
                    None if report.entry["hub"].is_string() => Some(report.entry.clone()),
                    None => None,
                };
                match told {
                    Some(entry) => entry,
                    None => {
                        ids.push(report.id);
                        continue;
                    }
                }
            } else {
                report.entry
            };
            size += entry.to_string().len();
            if entries.len() >= MESSAGE_REPORTS || (size > MESSAGE_CHARS && !entries.is_empty()) {
                break;
            }
            ids.push(report.id);
            entries.push(entry);
        }
        (ids, entries)
    }
}

/// A message to the Lookout as it is shown, on one line, when it may be sent.
pub(crate) fn checked(text: &str) -> Result<String> {
    let text = flatten_note(text);
    let length = text.encode_utf16().count();
    if length == 0 {
        bail!("sessions.sendMessage: the message is empty");
    }
    if length > MAX_MESSAGE {
        bail!(
            "sessions.sendMessage: the message is {length} characters; the assistant takes at most {MAX_MESSAGE}. Nothing was sent. Say what it must know or decide, and leave the detail in your own conversation, where it can read it."
        );
    }
    Ok(text)
}
/// What is said when the work of `from` goes on as the session of `row`.
pub(crate) fn moved_note(from: &str, row: &Value) -> String {
    let provider = row["provider"].as_str().unwrap_or("another one");
    format!(
        "[workspacer] The user moved this agent to another provider ({provider}). Its work was not cancelled: it goes on as this session. session:{from} is over and does not report again, so use the new id."
    )
}
/// Put `entries` with what the Lookout is not told yet.
fn add(state: &mut State, kind: Kind, entries: Vec<Value>) {
    let now = now_ms();
    for entry in entries {
        let session = entry["sessionId"].clone();
        let same = |report: &Report| report.entry["sessionId"] == session;
        match kind {
            // How it stands now replaces how it stood.
            Kind::Finished => state
                .reports
                .retain(|report| !same(report) || report.kind == Kind::Note),
            Kind::Blocked => state
                .reports
                .retain(|report| !same(report) || report.kind != Kind::Blocked),
            Kind::Note => {
                let notes = |report: &Report| same(report) && report.kind == Kind::Note;
                // Only progress makes room: a message was accepted, and
                // a decision is waited for. Both are few by themselves.
                let progress = |r: &Report| {
                    notes(r) && r.entry["needsDecision"] != true && r.entry["sent"] != true
                };
                if state.reports.iter().filter(|r| notes(r)).count() >= MAX_NOTES
                    && let Some(oldest) = state.reports.iter().position(progress)
                {
                    state.reports.remove(oldest);
                }
            }
        }
        if state.reports.is_empty() {
            state.due = now + TOGETHER_MS;
            state.refused = 0;
        }
        let id = state.next;
        state.next += 1;
        state.reports.push(Report {
            id,
            kind,
            at: now,
            entry,
        });
    }
    let extra = state.reports.len().saturating_sub(MAX_KEPT);
    state.reports.drain(..extra);
}
/// The entry of a note, or of a message (`sent`), from `row`'s session.
fn said(row: &Value, text: &str, decision: bool, sent: bool) -> Value {
    let view = SessionRow::new(row);
    json!({"label": progress::label(row), "sessionId": view.id_wire(), "cwd": view.cwd(),
        "note": flatten_note(text), "needsDecision": decision, "sent": sent})
}
/// Whether the Lookout of `row` can be told something now; `None` when it is
/// not running and only the user brings it back.
fn free(row: &Value, waited: i64) -> Option<bool> {
    if SessionRow::new(row).over() {
        return None;
    }
    Some(match row["ambientState"].as_str().unwrap_or("") {
        // The user is being asked something.
        "waiting_approval" | "waiting_input" => false,
        "thinking" | "streaming" => waited >= MAX_WAIT_MS,
        _ => true,
    })
}
/// `entry` for a session that still waits on someone, with what it asks.
fn waiting(row: &Value, entry: &Value) -> Option<Value> {
    let on = match row["ambientState"].as_str() {
        Some("waiting_approval") => "approval",
        Some("waiting_input") => "question",
        _ => return None,
    };
    if SessionRow::new(row).ended() {
        return None;
    }
    let mut entry = entry.clone();
    entry["blockedOn"] = on.into();
    let asks = if let Some(questions) = row["pendingQuestions"].as_array() {
        questions
            .iter()
            .filter_map(|asked| asked["question"].as_str().or(asked["header"].as_str()))
            .collect::<Vec<_>>()
            .join(" / ")
    } else {
        let pending = &row["pendingApproval"];
        match (
            pending["toolName"].as_str(),
            pending["toolInput"]["command"].as_str(),
        ) {
            (Some(tool), Some(command)) => format!("wants to use {tool}: {command}"),
            (Some(tool), None) => format!("wants to use {tool}"),
            _ => String::new(),
        }
    };
    if !asks.is_empty() {
        entry["note"] = fleet_messages::excerpt(&asks).into();
    }
    Some(entry)
}
/// The parts of a wake's entry a report shows.
fn kept(entry: &Value) -> Value {
    const KEPT: [&str; 11] = [
        "label",
        "hub",
        "sessionId",
        "cwd",
        "blockedOn",
        "stopped",
        "ended",
        "running",
        "failed",
        "escalation",
        "lastReply",
    ];
    let mut out = json!({});
    for key in KEPT {
        if let Some(value) = entry.get(key) {
            out[key] = value.clone();
        }
    }
    out
}
/// [`kept`], with the start of its last message.
fn short(entry: &Value) -> Value {
    let mut out = kept(entry);
    if entry["escalation"].is_string() {
        out["needsDecision"] = true.into();
    }
    let Some(reply) = entry["fullReply"].as_str().map(str::trim) else {
        return out;
    };
    let length = reply.encode_utf16().count();
    out["lastReply"] = fleet_messages::clip(&flatten_note(reply), LINE, "…").into();
    out["fullReply"] = fleet_messages::clip(
        reply,
        LAST_MESSAGE,
        &format!(
            "…\n[cut: the first {LAST_MESSAGE} of {length} characters; get_conversation with lastMessage:true has the rest]"
        ),
    )
    .into();
    out
}
