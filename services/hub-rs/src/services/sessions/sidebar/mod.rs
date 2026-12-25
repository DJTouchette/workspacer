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
mod document;
mod row;
mod shared;

use super::{ViewSets, session_archive, session_open, session_seen, session_triage};
use crate::{
    Handle, Registrar,
    client::Client,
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
use tokio::sync::{mpsc, watch};
use workspacer_kernel::model_name::{claude_parts, split_window};
use workspacer_kernel::sidebar::menu::Item;
use workspacer_kernel::sidebar::{
    clear_key_provider, clear_key_session, clear_lifted, provider_active,
};
use workspacer_kernel::{events, methods};

pub(crate) use shared::Shared;

/// How long one read keeps the list worked out and published.
const WANTED_FOR: Duration = Duration::from_secs(5 * 60);
/// Changes this close together go out as one.
const SETTLE: Duration = Duration::from_millis(120);
/// The whole feed is read again this often, for whatever an event missed.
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

/// The sessions followed, in the hub's order.
#[derive(Default)]
struct Fleet {
    sessions: Vec<Session>,
    index: BTreeMap<String, usize>,
    hosts: BTreeMap<String, bool>,
    /// The newest version each Claude alias was seen running as.
    aliases: BTreeMap<&'static str, Vec<u64>>,
}

impl Fleet {
    fn fold(&mut self, host: Option<&str>, row: &Value) -> Option<&Session> {
        let id = session_seen::row_id(row)?;
        let key = match host {
            Some(host) => format!("hub:{host}/{id}"),
            None => id.to_owned(),
        };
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

    /// `host`'s whole fleet: what it no longer lists is gone.
    fn replace(&mut self, host: Option<&str>, rows: &[Value]) {
        let mut listed = BTreeSet::new();
        for row in rows {
            if let Some(session) = self.fold(host, row) {
                listed.insert(session.key.clone());
            }
        }
        self.retain(|session| session.host.as_deref() != host || listed.contains(&session.key));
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

/// A hub's whole fleet, or nothing when it does not answer.
async fn fleet_rows(client: &Client, method: &str) -> Option<Vec<Value>> {
    match tokio::time::timeout(READ, client.call(method, json!({}))).await {
        Ok(Ok(Value::Array(rows))) => Some(rows),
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
            fleet: Mutex::default(),
            published: Mutex::new(Published {
                // Never a version an earlier run of this hub gave out.
                version: chrono::Utc::now().timestamp_millis(),
                ..Published::default()
            }),
            ready: watch::channel(false).0,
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

    /// Work the list out again, and publish what changed.
    fn refresh(&self) {
        let mut published = self.published.lock().unwrap();
        if published.wanted_until.is_none_or(|at| at < Instant::now()) {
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

    async fn get(self: Arc<Self>, params: Get) -> Result<Value> {
        self.published.lock().unwrap().wanted_until = Some(Instant::now() + WANTED_FOR);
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
            fleet
                .fold(host, row)
                .map(|session| self.outgrown(session))
                .unwrap_or_default()
        };
        if !lifted.is_empty()
            && let Err(error) = self.shared.lift(&lifted)
        {
            eprintln!("sidebar: could not bring a cleared child back: {error}");
        }
    }

    /// Read this hub's fleet whole, and ask each linked machine for its own.
    /// Those answer through `peers`, so a slow one holds nothing up; one that
    /// does not answer keeps the rows last seen, as every client does.
    async fn seed(&self, client: &Client, peers: &mpsc::Sender<(String, Vec<Value>)>) {
        if let Some(rows) = fleet_rows(client, methods::SESSIONS_SNAPSHOTS).await {
            self.fleet.lock().unwrap().replace(None, &rows);
            self.ready.send_replace(true);
        }
        let asked = client.call(methods::FEDERATION_PEERS, json!({}));
        let Ok(Ok(Value::Array(linked))) = tokio::time::timeout(READ, asked).await else {
            return;
        };
        let hosts: BTreeMap<String, bool> = linked
            .iter()
            .filter_map(|peer| {
                let name = peer["name"].as_str().filter(|name| !name.is_empty())?;
                Some((name.to_owned(), peer["connected"] == true))
            })
            .collect();
        for (name, _) in hosts.iter().filter(|(_, connected)| **connected) {
            let (client, name, peers) = (client.clone(), name.clone(), peers.clone());
            tokio::spawn(async move {
                let method = format!("hub:{name}/{}", methods::SESSIONS_SNAPSHOTS);
                if let Some(rows) = fleet_rows(&client, &method).await {
                    let _ = peers.send((name, rows)).await;
                }
            });
        }
        let mut fleet = self.fleet.lock().unwrap();
        // An unlinked machine is gone, not unreachable.
        fleet.retain(|s| s.host.as_ref().is_none_or(|host| hosts.contains_key(host)));
        fleet.hosts = hosts;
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
        let (peers, mut answered) = mpsc::channel::<(String, Vec<Value>)>(16);
        // Until the fleet has answered once, it is asked again soon: the
        // engine can come up after this.
        let mut retry = Duration::from_millis(500);
        loop {
            let mut seed = false;
            let due = settle.unwrap_or_else(|| tokio::time::Instant::now() + CLOCK);
            tokio::select! {
                event = feed.recv() => {
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    match event {
                        Ok(event) => seed = sidebar.follow(event),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => seed = true,
                        Err(_) => return Ok(()),
                    }
                    settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
                }
                Some((name, rows)) = answered.recv() => {
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    let mut fleet = sidebar.fleet.lock().unwrap();
                    // Unlinked while it answered: not listed any more.
                    if fleet.hosts.contains_key(&name) {
                        fleet.replace(Some(&name), &rows);
                        settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
                    }
                }
                _ = reseed.tick() => seed = true,
                _ = clock.tick() => {
                    settle.get_or_insert_with(tokio::time::Instant::now);
                }
                _ = tokio::time::sleep_until(due), if settle.is_some() => {
                    settle = None;
                    let Some(sidebar) = sidebar.upgrade() else { return Ok(()) };
                    tokio::task::spawn_blocking(move || sidebar.refresh()).await?;
                }
            }
            if seed {
                let Some(sidebar) = sidebar.upgrade() else {
                    return Ok(());
                };
                sidebar.seed(&client, &peers).await;
                if !*sidebar.ready.borrow() {
                    reseed.reset_after(retry);
                    retry = (retry * 2).min(RESEED);
                }
                settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
            }
        }
    }

    /// Take one event in. Says whether the whole feed must be read again.
    fn follow(&self, event: Event) -> bool {
        // Another hub's own sets are about its own list.
        let peer = Some(event.hub.as_str())
            .filter(|hub| !hub.is_empty() && *hub != session_open::PAIRED_HUB);
        match (event.topic.as_str(), event.data) {
            (events::SESSIONS_SNAPSHOT, Some(row)) => {
                self.observe(peer, &row);
                false
            }
            (topic, _) if topic.starts_with("hub.peer.") => true,
            // A session joining the open set may be one the feed never sent.
            ("sessionOpen.changed" | "sessionArchive.changed", _) if peer.is_none() => {
                let open = self.open.ids();
                let fleet = self.fleet.lock().unwrap();
                open.iter().any(|id| !fleet.index.contains_key(id))
            }
            _ => false,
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
            async move { tokio::task::spawn_blocking(move || sidebar.clear(params)).await? }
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
