//! `sidebar.*`: the session list as every client shows it.
//!
//! The native app works its list out itself, with the rules in
//! `workspacer_kernel::sidebar`, because it draws while the hub is away. The
//! phone page asks here: this service follows the session feed the way a
//! client does, runs the same rules, and serves sections, rows, words and
//! menus ready to draw. Neither side has a rule of its own.
//!
//! - `sidebar.get` answers the whole list with the words of its menus, or `{version, same: true}` to a
//!   caller that names the version it holds;
//! - `sidebar.changed` carries what changed since `base`: the sections, the
//!   rows that differ and the ids that left. A client that does not hold
//!   `base` reads the list again;
//! - `sidebar.settings`, `sidebar.set` and `sidebar.clear` keep what the
//!   clients share ([`shared`]): the view, the first tidy's answer and the
//!   cleared children.
//!
//! The list is worked out only while a client reads it: each `sidebar.get`
//! keeps it live for [`WANTED_FOR`]. Following the feed costs a small fold
//! per row either way, and is what lifts a cleared child's mark when it works
//! again.
//!
//! The feed can miss an event, so fleets are also read whole ([`Read`]): each
//! [`RESEED`] while a client reads the list, and when the hub says events were
//! lost. With nobody reading it, that waits until somebody does, or until a
//! `sidebar.clear` names one of that machine's children: a linked machine that
//! sleeps when idle is not woken for a list no one looks at. A linked machine
//! sends only the rows that changed since the last read, without the detail no
//! row of this list shows.
mod document;
mod row;
mod shared;

use super::{ViewSets, session_archive, session_open, session_seen, session_triage};
use crate::{
    Handle, Registrar,
    client::{Client, EVENTS_MISSED},
    protocol::Event,
    services::{Services, sessions::fleet_hooks::LookoutObserver, shell::config::Config},
};
use anyhow::{Result, bail};
use document::{Built, Context, build, clearable, project_key, triage_set};
use row::Session;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, watch};
use workspacer_kernel::model_name::{claude_parts, split_window};
use workspacer_kernel::sidebar::menu::Item;
use workspacer_kernel::sidebar::{
    clear_key_provider, clear_key_session, clear_lifted, provider_active,
};
use workspacer_kernel::{events, methods};

pub(crate) use shared::Shared;

/// Whether `row` says other agents work for its session (subagents,
/// teammates, workflows), as the list reads it. `None` when it does not say.
pub(crate) fn agents_at_work(row: &Value) -> Option<bool> {
    let says = [
        "subagents",
        "background_tasks",
        "backgroundTasks",
        "background_task_list",
    ]
    .iter()
    .any(|key| row.get(*key).is_some());
    says.then(|| {
        let mut session = Session::default();
        session.merge(row);
        workspacer_kernel::sidebar::Row::work(&session).agents
    })
}

/// How long one read keeps the list worked out and published.
const WANTED_FOR: Duration = Duration::from_secs(5 * 60);
/// Changes this close together go out as one.
const SETTLE: Duration = Duration::from_millis(120);
/// While the list is wanted, every fleet is read again this often, for
/// whatever an event missed.
const RESEED: Duration = Duration::from_secs(60);
/// The clock alone changes the list (a Later comes due) this often at most.
const CLOCK: Duration = Duration::from_secs(15);
/// How long a first read waits for the feed.
const FIRST_READ: Duration = Duration::from_secs(8);
/// How long any one fleet has to answer.
const READ: Duration = Duration::from_secs(10);
/// Most sessions followed.
const MAX_SESSIONS: usize = 20_000;
/// Most children one `sidebar.clear` names.
const MAX_CLEAR: usize = 1_000;

const TOPICS: [&str; 7] = [
    events::SESSIONS_SNAPSHOT,
    "sessionArchive.changed",
    "sessionOpen.changed",
    "sessionSeen.changed",
    "sessionTriage.changed",
    "lookout.changed",
    "hub.peer.*",
];

/// This hub's own name in [`Fleet::reads`].
const OWN: &str = "";

/// What is known of one machine's whole fleet: this hub's, or a linked one's.
#[derive(Default)]
struct Read {
    /// It may hold what the feed did not say.
    due: bool,
    /// A read is on its way.
    running: bool,
    /// Read it once even while nobody looks at the list.
    asked: bool,
    /// When it last answered.
    at: Option<Instant>,
    /// Session id -> the hash its hub gave the row held. A row an event
    /// changed has none, so the next read sends it: a later event that put it
    /// back may be the one that was lost.
    known: BTreeMap<String, String>,
    /// Rows events brought while a read was on its way: its answer may be
    /// older than they are.
    since: Vec<Value>,
}

/// One `sessions.snapshots` answer.
#[derive(Default)]
struct Listed {
    rows: Vec<Value>,
    /// Rows still as `known` said, not sent again.
    same: BTreeSet<String>,
    hashes: BTreeMap<String, String>,
}

impl Listed {
    fn parse(reply: Value) -> Option<Self> {
        match reply {
            // Every row: this hub's own, or a peer from before `known`.
            Value::Array(rows) => Some(Self {
                rows,
                ..Self::default()
            }),
            Value::Object(mut reply) => {
                let mut take = |key: &str| reply.remove(key);
                Some(Self {
                    rows: serde_json::from_value(take("rows")?).ok()?,
                    same: serde_json::from_value(take("same")?).ok()?,
                    hashes: serde_json::from_value(take("hashes")?).ok()?,
                })
            }
            _ => None,
        }
    }
}

/// `id` on `host`, as the list keys it.
fn session_key(host: Option<&str>, id: &str) -> String {
    match host {
        Some(host) => super::linked_key(host, id),
        None => id.to_owned(),
    }
}

/// Whether other agents still do `id`'s work, as its row would say ("Agents
/// working"). `rows` is one hub's whole list.
pub fn agents_working(id: &str, rows: &[Value]) -> bool {
    use workspacer_kernel::sidebar::{Delegated, delegated};
    let fleet: Vec<Session> = rows
        .iter()
        .filter_map(|row| {
            let id = session_seen::row_id(row)?;
            let mut session = Session::new(id.to_owned(), id, None);
            session.merge(row);
            Some(session)
        })
        .collect();
    fleet
        .iter()
        .find(|session| session.id == id)
        .is_some_and(|session| delegated(session, &fleet) == Some(Delegated::Agents))
}

/// What one engine row says its session is doing.
pub(in crate::services) struct Activity {
    /// Producing a turn, with nothing waiting on the user.
    pub working: bool,
    /// Provider subagents run, whether or not its own turn does.
    pub agents: bool,
    /// It waits on the user's decision or answer.
    pub blocked: bool,
    pub stopped: bool,
}

pub(in crate::services) fn activity(row: &Value) -> Activity {
    use workspacer_kernel::sidebar::{Row, provider_running};
    let mut session = Session::new(String::new(), "", None);
    session.merge(row);
    let life = session.life();
    Activity {
        working: life.working(),
        agents: session.children.iter().any(|c| provider_running(&c.status)),
        blocked: life.blocked(),
        stopped: life.stopped(),
    }
}

/// The sessions followed, in the hub's order.
#[derive(Default)]
struct Fleet {
    sessions: Vec<Session>,
    index: BTreeMap<String, usize>,
    hosts: BTreeMap<String, bool>,
    /// The links may have changed since `hosts` was read.
    hosts_due: bool,
    /// By machine: [`OWN`], and every linked one.
    reads: BTreeMap<String, Read>,
    /// The newest version each Claude alias was seen running as.
    aliases: BTreeMap<&'static str, Vec<u64>>,
}

impl Fleet {
    fn fold(&mut self, host: Option<&str>, row: &Value) -> Option<&Session> {
        let id = session_seen::row_id(row)?;
        let key = session_key(host, id);
        let at = match self.index.get(&key) {
            Some(at) => *at,
            None if self.sessions.len() >= MAX_SESSIONS => return None,
            None => {
                self.sessions.push(Session::new(key.clone(), id, host));
                self.index.insert(key, self.sessions.len() - 1);
                self.sessions.len() - 1
            }
        };
        self.sessions[at].merge(row);
        let session = &self.sessions[at];
        if let Some((family, version)) = alias_run(&session.model, &session.observed)
            && self.aliases.get(family).is_none_or(|held| *held < version)
        {
            self.aliases.insert(family, version);
        }
        Some(&self.sessions[at])
    }

    /// `host`'s whole fleet: what it no longer lists is gone, unless events
    /// brought it `since` it was asked.
    fn replace(&mut self, host: Option<&str>, listed: &Listed, since: &[Value]) {
        let mut kept: BTreeSet<_> = listed.same.iter().map(|id| session_key(host, id)).collect();
        for row in listed.rows.iter().chain(since) {
            if let Some(session) = self.fold(host, row) {
                kept.insert(session.key.clone());
            }
        }
        self.retain(|session| session.host.as_deref() != host || kept.contains(&session.key));
    }

    /// `host`'s answer, or none. Says whether it changed anything here.
    fn answered(&mut self, host: &str, listed: Option<Listed>) -> bool {
        // Unlinked while it answered: not listed any more.
        let Some(read) = self.reads.get_mut(host) else {
            return false;
        };
        read.running = false;
        let since = std::mem::take(&mut read.since);
        let Some(mut listed) = listed else {
            // The rows last seen stay, as in every client. Not due at once
            // again: the next round, or the next look, asks again.
            read.at = None;
            return false;
        };
        read.at = Some(Instant::now());
        let mut known = std::mem::take(&mut read.known);
        known.retain(|id, _| listed.same.contains(id));
        known.append(&mut listed.hashes);
        for id in since.iter().filter_map(session_seen::row_id) {
            known.remove(id);
        }
        let host = Some(host).filter(|host| *host != OWN);
        self.replace(host, &listed, &since);
        // Only what is held can be told to be the same.
        known.retain(|id, _| self.index.contains_key(&session_key(host, id)));
        if let Some(read) = self.reads.get_mut(host.unwrap_or(OWN)) {
            read.known = known;
        }
        true
    }

    /// The machines linked now.
    fn linked(&mut self, hosts: BTreeMap<String, bool>) {
        // An unlinked machine is gone, not unreachable.
        self.retain(|s| s.host.as_ref().is_none_or(|host| hosts.contains_key(host)));
        self.reads
            .retain(|name, _| name == OWN || hosts.contains_key(name));
        for name in hosts.keys() {
            self.reads.entry(name.clone()).or_insert_with(|| Read {
                due: true,
                ..Read::default()
            });
        }
        self.hosts = hosts;
    }

    /// Read again whatever is not being read now and last answered `ago`.
    fn older_due(&mut self, ago: Duration) {
        for read in self.reads.values_mut() {
            read.due |= !read.running && read.at.is_none_or(|at| at.elapsed() >= ago);
        }
    }

    /// Read `names` again where the last read got no answer.
    fn unanswered_due(&mut self, names: &BTreeSet<String>) {
        for (_, read) in self.reads.iter_mut().filter(|(n, _)| names.contains(*n)) {
            read.due |= !read.running && read.at.is_none();
        }
    }

    /// Events were lost: any fleet may have moved unseen, one being read now
    /// too.
    fn all_due(&mut self) {
        self.hosts_due = true;
        self.reads.values_mut().for_each(|read| read.due = true);
    }

    /// The reads to start now, each with the hashes it names.
    fn start(
        &mut self,
        wanted: bool,
        followed: &BTreeSet<String>,
    ) -> Vec<(String, BTreeMap<String, String>)> {
        let hosts = &self.hosts;
        self.reads
            .iter_mut()
            .filter(|(name, read)| {
                let needed = wanted || read.asked || followed.contains(*name);
                read.due && !read.running && needed && reachable(hosts, name)
            })
            .map(|(name, read)| {
                (read.due, read.asked, read.running) = (false, false, true);
                (name.clone(), read.known.clone())
            })
            .collect()
    }

    fn retain(&mut self, keep: impl FnMut(&Session) -> bool) {
        self.sessions.retain(keep);
        self.index = self
            .sessions
            .iter()
            .enumerate()
            .map(|(at, session)| (session.key.clone(), at))
            .collect();
    }
}

fn reachable(hosts: &BTreeMap<String, bool>, name: &str) -> bool {
    name == OWN || hosts.get(name) == Some(&true)
}

/// A machine's whole fleet, or nothing when it does not answer. A linked one
/// sends slim rows, and only those that are not as `known` says.
async fn fleet_rows(
    client: &Client,
    name: &str,
    known: BTreeMap<String, String>,
) -> Option<Listed> {
    let list = methods::SESSIONS_SNAPSHOTS;
    let (method, params) = if name == OWN {
        (list.to_owned(), json!({}))
    } else {
        let params = json!({"view": "fleet", "known": known});
        (format!("hub:{name}/{list}"), params)
    };
    match tokio::time::timeout(READ, client.call(&method, params)).await {
        Ok(Ok(reply)) => Listed::parse(reply),
        _ => None,
    }
}

/// A bare alias and the version it runs as: (`opus`, `claude-opus-5-5`).
fn alias_run(alias: &str, running: &str) -> Option<(&'static str, Vec<u64>)> {
    let (family, chosen) = claude_parts(&split_window(alias).0)?;
    let (ran, version) = claude_parts(&split_window(running).0)?;
    (chosen.is_empty() && !version.is_empty() && family == ran).then_some((family, version))
}

/// The list as last worked out.
#[derive(Default)]
struct Published {
    version: i64,
    built: Built,
    wanted_until: Option<Instant>,
}

impl Published {
    fn wanted(&self) -> bool {
        self.wanted_until.is_some_and(|at| at >= Instant::now())
    }
}

pub(crate) struct Sidebar {
    shared: Arc<Shared>,
    archive: Arc<session_archive::SessionArchive>,
    open: Arc<session_open::SessionOpen>,
    seen: Arc<session_seen::SessionSeen>,
    triage: Arc<session_triage::SessionTriage>,
    lookout: Option<Arc<dyn LookoutObserver>>,
    config: Option<Arc<Config>>,
    hub: Handle,
    fleet: Mutex<Fleet>,
    published: Mutex<Published>,
    ready: watch::Sender<bool>,
    /// A read became due, or asked for, outside the loop that starts them.
    kick: Arc<Notify>,
    /// Told whenever a read ends.
    ended: watch::Sender<()>,
}

/// `sidebar.get` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Get {
    /// The version the caller holds.
    known: Option<i64>,
}

/// `sidebar.clear` parameters: children by the keys the list names them with.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Clear {
    keys: Vec<String>,
    /// False brings them back.
    cleared: Option<bool>,
}

fn ids(document: &Value, key: &str) -> BTreeSet<String> {
    document[key]
        .as_object()
        .into_iter()
        .flat_map(|held| held.keys().cloned())
        .collect()
}

impl Sidebar {
    fn new(sets: &ViewSets, services: &Services) -> Self {
        Self {
            shared: sets.sidebar.clone(),
            archive: sets.archive.clone(),
            open: sets.open.clone(),
            seen: sets.unseen.clone(),
            triage: sets.triage.clone(),
            lookout: services.fleet_hooks.lookout(),
            config: services.config.clone(),
            hub: services.handle.clone(),
            fleet: Mutex::new(Fleet {
                reads: BTreeMap::from([(OWN.to_owned(), Read::default())]),
                ..Fleet::default()
            }),
            published: Mutex::new(Published {
                // Never a version an earlier run of this hub gave out.
                version: chrono::Utc::now().timestamp_millis(),
                ..Published::default()
            }),
            ready: watch::channel(false).0,
            kick: Arc::default(),
            ended: watch::channel(()).0,
        }
    }

    fn context(&self, fleet: &Fleet) -> Context {
        let open = self.open.get();
        let ended = ids(&open, "ended");
        let config = self.config.as_ref().map(|config| config.get());
        let status = self.lookout.as_ref().map(|lookout| lookout.status());
        let text = |key: &str| Some(status.as_ref()?[key].as_str()?.to_owned());
        Context {
            settings: self.shared.document(),
            archived: ids(&self.archive.get(), "archived"),
            unseen: self.seen.get()["unseen"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, at)| Some((id.clone(), at.as_i64()?)))
                .collect(),
            paused: ids(&open, "open").difference(&ended).cloned().collect(),
            triage: triage_set(&self.triage.get()),
            assistant: text("sessionId").filter(|_| text("state").as_deref() != Some("off")),
            assistant_name: text("name").unwrap_or_default(),
            projects: config
                .as_ref()
                .and_then(|config| config["projects"].as_object())
                .into_iter()
                .flatten()
                .filter_map(|(path, entry)| {
                    let label = entry["label"].as_str()?.trim();
                    (!label.is_empty()).then(|| (project_key(path), label.to_owned()))
                })
                .collect(),
            hosts: fleet.hosts.clone(),
            aliases: fleet.aliases.clone(),
            now: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// Whether a client reads the list.
    fn wanted(&self) -> bool {
        self.published.lock().unwrap().wanted()
    }

    /// Work the list out again, and publish what changed.
    fn refresh(&self) {
        let mut published = self.published.lock().unwrap();
        if !published.wanted() {
            return;
        }
        let built = {
            let fleet = self.fleet.lock().unwrap();
            build(&fleet.sessions, &self.context(&fleet))
        };
        if built == published.built {
            return;
        }
        let mut change = built.head.clone();
        change.insert("base".into(), json!(published.version));
        published.version += 1;
        change.insert("version".into(), json!(published.version));
        let changed: BTreeMap<_, _> = built
            .rows
            .iter()
            .filter(|(id, row)| published.built.rows.get(*id) != Some(row))
            .collect();
        let gone: Vec<_> = published
            .built
            .rows
            .keys()
            .filter(|id| !built.rows.contains_key(*id))
            .collect();
        change.insert("rows".into(), json!(changed));
        change.insert("gone".into(), json!(gone));
        published.built = built;
        if *self.ready.borrow()
            && let Err(error) = self.hub.publish(Event::new(
                events::SIDEBAR_CHANGED,
                "hub",
                Value::Object(change),
            ))
        {
            // The next read finds the version the event would have named.
            eprintln!("sidebar: could not queue its change event: {error}");
        }
    }

    /// A linked machine's session `key` was deleted there. Its row goes at
    /// once: that machine only sends what changed, and says nothing of it.
    fn forget(&self, key: &str) -> Result<bool> {
        let gone = {
            let mut fleet = self.fleet.lock().unwrap();
            let gone = fleet.index.contains_key(key);
            fleet.retain(|session| session.key != key);
            if let Some((host, id)) = super::linked_session(key)
                && let Some(read) = fleet.reads.get_mut(host)
            {
                read.known.remove(id);
                read.since
                    .retain(|row| session_seen::row_id(row) != Some(id));
                // An answer on its way may still have it.
                read.due |= read.running;
            }
            gone
        };
        self.refresh();
        Ok(gone)
    }

    async fn get(self: Arc<Self>, params: Get) -> Result<Value> {
        self.published.lock().unwrap().wanted_until = Some(Instant::now() + WANTED_FOR);
        // Nobody looked for a while: what that left unread is read now, and
        // reaches the caller as a change.
        self.fleet.lock().unwrap().older_due(RESEED);
        self.kick.notify_one();
        let mut ready = self.ready.subscribe();
        // Not ready by then: what is known so far, marked as such.
        let _ = tokio::time::timeout(FIRST_READ, ready.wait_for(|ready| *ready)).await;
        let loaded = *ready.borrow();
        let sidebar = self.clone();
        tokio::task::spawn_blocking(move || {
            sidebar.refresh();
            let published = sidebar.published.lock().unwrap();
            if loaded && params.known == Some(published.version) {
                return json!({"version": published.version, "same": true});
            }
            let mut out = published.built.head.clone();
            out.insert("version".into(), json!(published.version));
            out.insert("rows".into(), json!(published.built.rows));
            out.insert("menuItems".into(), menu_items());
            if !loaded {
                out.insert("loading".into(), json!(true));
            }
            Value::Object(out)
        })
        .await
        .map_err(Into::into)
    }

    /// Wait until what the feed missed of the machines `keys` name has been
    /// read, at most [`READ`]. A clear is judged by the rows held here, which
    /// are not kept up to date while nobody reads the list.
    async fn catch_up(&self, keys: &[String]) {
        let named = |name: &str| {
            let key = format!("hub:{name}/");
            name == OWN || keys.iter().any(|asked| asked.contains(&key))
        };
        let mut ended = self.ended.subscribe();
        let caught_up = async {
            let _ = self.ready.subscribe().wait_for(|ready| *ready).await;
            for (name, read) in &mut self.fleet.lock().unwrap().reads {
                read.due |= !read.running && read.at.is_none() && named(name);
            }
            loop {
                ended.borrow_and_update();
                let waiting = {
                    let mut fleet = self.fleet.lock().unwrap();
                    let Fleet { reads, hosts, .. } = &mut *fleet;
                    let mut waiting = false;
                    for (name, read) in reads {
                        if named(name) && reachable(hosts, name) && (read.due || read.running) {
                            read.asked = read.due;
                            waiting = true;
                        }
                    }
                    waiting
                };
                if !waiting {
                    return;
                }
                self.kick.notify_one();
                if ended.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(READ, caught_up).await;
    }

    /// Hide finished children, or bring them back. Only what is still
    /// finished is hidden: a click can outlive the list it was made on.
    fn clear(&self, params: Clear) -> Result<Value> {
        if params.keys.is_empty() || params.keys.len() > MAX_CLEAR {
            bail!("sidebar.clear requires {{ keys }}, at most {MAX_CLEAR}");
        }
        if !params.keys.iter().all(|key| shared::valid_key(key)) {
            bail!("sidebar.clear: invalid key");
        }
        if params.cleared == Some(false) {
            self.shared.lift(&params.keys)?;
        } else {
            let asked: BTreeSet<_> = params.keys.into_iter().collect();
            let settings = self.shared.document();
            let archived = ids(&self.archive.get(), "archived");
            let now = chrono::Utc::now().timestamp_millis();
            let marks = {
                let fleet = self.fleet.lock().unwrap();
                fleet
                    .sessions
                    .iter()
                    .flat_map(|s| clearable(s, &fleet.sessions, &settings, &archived, now))
                    .filter(|(key, _)| asked.contains(key))
                    .collect()
            };
            self.shared.clear(marks)?;
        }
        self.refresh();
        Ok(self.shared.get())
    }

    /// The keys of clears `session` has outgrown: it, or one of its
    /// subagents, works again or has worked since.
    fn outgrown(&self, session: &Session) -> Vec<String> {
        let held = self.shared.document().cleared;
        if held.is_empty() {
            return Vec::new();
        }
        let active = |status: &str| provider_active(status);
        let own = clear_key_session(&session.key);
        let mut out = Vec::new();
        if held.get(&own).is_some_and(|mark| {
            clear_lifted(
                session,
                session.children.iter().any(|c| active(&c.status)),
                mark,
            )
        }) {
            out.push(own);
        }
        for child in &session.children {
            let key = clear_key_provider(&session.key, &child.id);
            if held.get(&key).is_some_and(|mark| {
                active(&child.status) || !mark.covers(&document::child_mark(child, 0))
            }) {
                out.push(key);
            }
        }
        out
    }

    fn observe(&self, host: Option<&str>, row: &Value) {
        let lifted = {
            let mut fleet = self.fleet.lock().unwrap();
            if let Some(id) = session_seen::row_id(row)
                && let Some(read) = fleet.reads.get_mut(host.unwrap_or(OWN))
            {
                read.known.remove(id);
                if read.running {
                    read.since.push(row.clone());
                }
            }
            fleet
                .fold(host, row)
                .map(|session| self.outgrown(session))
                .unwrap_or_default()
        };
        if let Some(row) = host.and_then(|host| Self::triage_row(host, row)) {
            self.seen.observe(&row);
            self.triage.observe(&row);
        }
        if !lifted.is_empty()
            && let Err(error) = self.shared.lift(&lifted)
        {
            eprintln!("sidebar: could not bring a cleared child back: {error}");
        }
    }

    /// A linked machine's row, for the pins, Later and Done kept here.
    fn triage_row(host: &str, row: &Value) -> Option<Value> {
        let key = |id: &str| session_key(Some(host), id);
        let mut told = row.clone();
        let id = key(session_seen::row_id(row)?);
        let parent = super::row::SessionRow::new(row).parent().map(key);
        let fields = told.as_object_mut()?;
        for name in ["session_id", "id", "parent_session_id"] {
            fields.remove(name);
        }
        fields.insert("sessionId".into(), json!(id));
        fields.insert("parentSessionId".into(), json!(parent));
        Some(told)
    }

    /// A linked machine's answer, for the same marks. Called before
    /// [`Fleet::answered`] takes what events said meanwhile.
    fn triage_fleet(&self, host: &str, listed: &Listed) {
        let since = match self.fleet.lock().unwrap().reads.get(host) {
            Some(read) => read.since.clone(),
            // Unlinked while it answered.
            None => return,
        };
        let told = |rows: &[Value]| -> Vec<Value> {
            rows.iter()
                .filter_map(|row| Self::triage_row(host, row))
                .collect()
        };
        // What events said since is newer, and was told then.
        let newer: BTreeSet<_> = since.iter().filter_map(session_seen::row_id).collect();
        let (rows, since) = (told(&listed.rows), told(&since));
        for row in &rows {
            let id = session_seen::row_id(row).and_then(super::linked_session);
            if id.is_some_and(|(_, id)| !newer.contains(id)) {
                self.seen.observe(row);
            }
        }
        self.triage.read(&session_triage::PeerFleet {
            peer: host,
            rows,
            same: listed
                .same
                .iter()
                .map(|id| session_key(Some(host), id))
                .collect(),
            since,
        });
    }

    /// The linked machines this hub follows whether or not anybody looks: what
    /// is set aside there can come back, and what works there can finish.
    fn peers_followed(&self) -> BTreeSet<String> {
        let mut names = self.triage.peers_set_aside();
        names.extend(self.seen.peers_working());
        names
    }

    /// Start the reads that are due and that somebody needs. The machines
    /// answer through `answers`, so a slow one holds nothing up.
    async fn read_due(&self, client: &Client, answers: &mpsc::Sender<(String, Option<Listed>)>) {
        if std::mem::take(&mut self.fleet.lock().unwrap().hosts_due) {
            // Asked of this hub alone, so it is asked whoever looks.
            let asked = client.call(methods::FEDERATION_PEERS, json!({}));
            if let Ok(Ok(Value::Array(linked))) = tokio::time::timeout(READ, asked).await {
                let hosts = linked.iter().filter_map(|peer| {
                    let name = peer["name"].as_str().filter(|name| !name.is_empty())?;
                    Some((name.to_owned(), peer["connected"] == true))
                });
                self.fleet.lock().unwrap().linked(hosts.collect());
            }
        }
        let wanted = self.wanted();
        let followed = self.peers_followed();
        let reads = self.fleet.lock().unwrap().start(wanted, &followed);
        for (name, known) in reads {
            let (client, answers) = (client.clone(), answers.clone());
            tokio::spawn(async move {
                let listed = fleet_rows(&client, &name, known).await;
                let _ = answers.send((name, listed)).await;
            });
        }
    }

    async fn run(sidebar: Weak<Self>, hub: Handle) -> Result<()> {
        hub.ready().await?;
        let client = Client::connect_service(&hub).await?;
        let mut feed = client.events();
        let topics = TOPICS.map(str::to_owned).into_iter();
        client
            .topics(topics.chain([events::CONFIG_CHANGED.to_owned()]).collect())
            .await?;
        let mut reseed = tokio::time::interval(RESEED);
        reseed.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut clock = tokio::time::interval(CLOCK);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut settle: Option<tokio::time::Instant> = None;
        let (answers, mut answered) = mpsc::channel(16);
        // Until this hub's own fleet has answered once, it is asked again
        // soon: the engine can come up after this.
        let mut retry = Duration::from_millis(500);
        loop {
            let Some(held) = sidebar.upgrade() else {
                return Ok(());
            };
            held.read_due(&client, &answers).await;
            let kick = held.kick.clone();
            // Not held through the wait: the handlers own it.
            drop(held);
            let due = settle.unwrap_or_else(|| tokio::time::Instant::now() + CLOCK);
            tokio::select! {
                event = feed.recv() => {
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    match event {
                        Ok(event) => sidebar.follow(event),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            sidebar.fleet.lock().unwrap().all_due();
                        }
                        Err(_) => return Ok(()),
                    }
                    settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
                }
                Some((name, listed)) = answered.recv() => {
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    if name != OWN && let Some(listed) = &listed {
                        sidebar.triage_fleet(&name, listed);
                    }
                    let changed = sidebar.fleet.lock().unwrap().answered(&name, listed);
                    if changed && name == OWN {
                        sidebar.ready.send_replace(true);
                    }
                    if !*sidebar.ready.borrow() {
                        reseed.reset_after(retry);
                        retry = (retry * 2).min(RESEED);
                    }
                    sidebar.ended.send_replace(());
                    settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
                }
                _ = reseed.tick() => {
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    let wanted = sidebar.wanted();
                    let followed = sidebar.peers_followed();
                    let mut fleet = sidebar.fleet.lock().unwrap();
                    fleet.unanswered_due(&followed);
                    if wanted {
                        fleet.hosts_due = true;
                        fleet.older_due(Duration::ZERO);
                    } else if !*sidebar.ready.borrow() {
                        fleet.hosts_due = true;
                        if let Some(own) = fleet.reads.get_mut(OWN) {
                            (own.due, own.asked) = (true, true);
                        }
                    }
                }
                _ = kick.notified() => {}
                _ = clock.tick() => {
                    settle.get_or_insert_with(tokio::time::Instant::now);
                }
                _ = tokio::time::sleep_until(due), if settle.is_some() => {
                    settle = None;
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    tokio::task::spawn_blocking(move || sidebar.refresh()).await?;
                }
            }
        }
    }

    /// Take one event in, or note which fleets must be read again.
    fn follow(&self, event: Event) {
        // Another hub's own sets are about its own list.
        let peer = Some(event.hub.as_str())
            .filter(|hub| !hub.is_empty() && *hub != session_open::PAIRED_HUB);
        match (event.topic.as_str(), event.data) {
            (events::SESSIONS_SNAPSHOT, Some(row)) => {
                self.observe(peer, &row);
            }
            (EVENTS_MISSED, _) => self.fleet.lock().unwrap().all_due(),
            // Connected, or its link fell behind: events of that machine
            // were missed.
            (topic, data) if topic.starts_with("hub.peer.") => {
                let mut fleet = self.fleet.lock().unwrap();
                fleet.hosts_due = true;
                if let Some(read) = data
                    .as_ref()
                    .and_then(|data| data["peer"].as_str())
                    .and_then(|name| fleet.reads.get_mut(name))
                {
                    read.due = true;
                }
            }
            // A session joining the open set may be one the feed never sent.
            ("sessionOpen.changed" | "sessionArchive.changed", _) if peer.is_none() => {
                let open = self.open.ids();
                let mut fleet = self.fleet.lock().unwrap();
                let unseen = open.iter().any(|id| !fleet.index.contains_key(id));
                if unseen && let Some(own) = fleet.reads.get_mut(OWN) {
                    own.due = true;
                }
            }
            _ => {}
        }
    }
}

/// How each menu row reads, by the id the rows name it with.
fn menu_items() -> Value {
    Item::ALL
        .iter()
        .map(|item| {
            let row = json!({
                "label": item.label(),
                "icon": item.icon(),
                "group": item.group(),
                "danger": item.danger(),
            });
            (item.id().to_owned(), row)
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Registers `sidebar.*` and starts following the feed.
pub(super) fn install(registrar: &mut Registrar, sets: &ViewSets, services: &Services) {
    let sidebar = Arc::new(Sidebar::new(sets, services));
    let (get, clear) = (sidebar.clone(), sidebar.clone());
    let (settings, set) = (sets.sidebar.clone(), sidebar.clone());
    registrar
        .typed(methods::SIDEBAR_GET, move |_, params: Get| {
            get.clone().get(params)
        })
        .handler(methods::SIDEBAR_SETTINGS, move |_, _| {
            let shared = settings.clone();
            async move { Ok(shared.get()) }
        })
        .typed(methods::SIDEBAR_SET, move |_, params: shared::Set| {
            let sidebar = set.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let document = sidebar.shared.set(params)?;
                    sidebar.refresh();
                    Ok(document)
                })
                .await?
            }
        })
        .typed(methods::SIDEBAR_CLEAR, move |_, params: Clear| {
            let sidebar = clear.clone();
            async move {
                if params.cleared != Some(false) {
                    sidebar.catch_up(&params.keys).await;
                }
                tokio::task::spawn_blocking(move || sidebar.clear(params)).await?
            }
        });
    services
        .linked_forgetters
        .add_blocking("its row on the sidebar", &sidebar, |sidebar, key| {
            sidebar.forget(key)
        });
    let hub = services.handle.clone();
    // Held weakly: the handlers own it, and it ends with them.
    let following = Arc::downgrade(&sidebar);
    tokio::spawn(async move {
        if let Err(error) = Sidebar::run(following, hub).await {
            eprintln!("sidebar: stopped following the session feed: {error}");
        }
    });
}

#[cfg(test)]
mod tests;
