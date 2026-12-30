//! Persisted Web Push identities and subscriptions, and delivery with bounded
//! retries (see `.rivet/context/modules/hub-web-push.md`). Tests inject the
//! transport, or point the real one at a local server; no live sends.
mod crypto;
mod delivery;
mod tickets;
mod watch;
use crate::{Caller, Handle, Options, client::Client};
use anyhow::{Result, anyhow, bail};
use delivery::{Attempt, Failure, History, Policy, Reply, Verdict};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use workspacer_kernel::methods;
/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}
/// `push.revoke { endpoint? , tokenId? }`: drop the subscriptions at an
/// endpoint or of a paired token.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Revoke {
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    endpoint: Option<String>,
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    token_id: Option<String>,
}
/// `push.test { endpoint? }`: every device, or only the one at `endpoint`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct TestParams {
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    endpoint: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Needs,
    Finished,
    /// A turn that ended on an error, a usage limit or its process dying.
    Failed,
    /// Carried on by the hub when its usage limit reset.
    Resumed,
    Ended,
    Checkpoint,
    /// A ticket change an agent proposes, for devices that may decide it.
    Ticket,
    Test,
}
#[derive(Clone, Debug)]
struct Notification {
    kind: Kind,
    title: String,
    body: String,
    detail: String,
    session: String,
    ran_for: i64,
    /// When the hub saw the change (epoch ms); the phone shows this time and
    /// never lets an older notification replace a newer one.
    at: i64,
    /// The request a needs-you is about; the proposal's id of a ticket change.
    request: String,
    /// The session's notification count when this one was made.
    generation: u64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    needs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_after_sec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoints: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tickets: Option<bool>,
    /// Off: the phone shows notifications without a sound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sound: Option<bool>,
    /// Sessions this phone hears nothing about, the latest muted last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quiet: Option<Quiet>,
    /// Linked machines, by this hub's names for them, whose own hubs send
    /// this phone their sessions' news.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skip_hosts: Option<Vec<String>>,
}
/// Hours of the day, on the phone's clock, in which nothing is sent to it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Quiet {
    /// Minutes of the day; `to` may be on the next day. The same: never.
    from: u32,
    to: u32,
    /// The phone's IANA time zone, so that summer time is followed, and its
    /// minutes east of UTC for a zone this hub does not know.
    tz: String,
    offset_min: i32,
}
impl Quiet {
    fn covers(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        use chrono::Timelike;
        let seconds = match self.tz.parse::<chrono_tz::Tz>() {
            Ok(zone) => now.with_timezone(&zone).num_seconds_from_midnight(),
            Err(_) => {
                (i64::from(now.num_seconds_from_midnight()) + i64::from(self.offset_min) * 60)
                    .rem_euclid(86_400) as u32
            }
        };
        let minute = seconds / 60;
        if self.from <= self.to {
            (self.from..self.to).contains(&minute)
        } else {
            minute >= self.from || minute < self.to
        }
    }
}
/// Muted sessions kept for a device; older ones are let go first.
const MUTED: usize = 200;
/// Linked machines a device may name in `skipHosts`.
const SKIPPED: usize = 32;
impl Preferences {
    /// Bounded as stored. `/m` shares a phone's subscription and does not
    /// know the newer preferences: what it leaves out stays as it was.
    fn over(mut self, old: Option<&Self>) -> Self {
        if let Some(muted) = &mut self.muted {
            muted.retain(|id| !id.is_empty() && id.len() <= 200);
            muted.drain(..muted.len().saturating_sub(MUTED));
        }
        if let Some(hosts) = &mut self.skip_hosts {
            hosts.retain(|name| !name.is_empty() && name.len() <= 200);
            hosts.truncate(SKIPPED);
        }
        if let Some(quiet) = &mut self.quiet
            && quiet.tz.len() > 64
        {
            quiet.tz.clear();
        }
        if let Some(old) = old {
            self.sound = self.sound.or(old.sound);
            self.muted = self.muted.or_else(|| old.muted.clone());
            self.quiet = self.quiet.or_else(|| old.quiet.clone());
            self.skip_hosts = self.skip_hosts.or_else(|| old.skip_hosts.clone());
        }
        self
    }
    /// Whether a linked machine's own hub tells this phone of its sessions.
    fn skips(&self, host: &str) -> bool {
        !host.is_empty()
            && self
                .skip_hosts
                .as_ref()
                .is_some_and(|hosts| hosts.iter().any(|name| name == host))
    }
    fn wants(&self, event: &Notification, now: chrono::DateTime<chrono::Utc>) -> bool {
        // A test is asked for: it is sent whatever the hour.
        if event.kind != Kind::Test
            && (self.quiet.as_ref().is_some_and(|quiet| quiet.covers(now))
                || self
                    .muted
                    .as_ref()
                    .is_some_and(|muted| muted.contains(&event.session)))
        {
            return false;
        }
        match event.kind {
            Kind::Needs => self.needs.unwrap_or(true),
            Kind::Finished => {
                self.finished.unwrap_or(true)
                    && event.ran_for
                        >= self
                            .finished_after_sec
                            .filter(|seconds| *seconds >= 0)
                            .unwrap_or(60)
                            .saturating_mul(1000)
            }
            // However short it was: nothing goes on until somebody looks.
            Kind::Failed | Kind::Resumed => {
                self.needs.unwrap_or(true) || self.finished.unwrap_or(true)
            }
            Kind::Ended => self.ended.unwrap_or(true),
            Kind::Checkpoint => self.checkpoints.unwrap_or(false),
            Kind::Ticket => self.tickets.unwrap_or(true),
            Kind::Test => true,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}
/// What a client sends to `push.subscribe`: the browser's
/// `PushSubscription.toJSON()` plus its preferences and labels. The stored
/// row's identity, scope and delivery history are the hub's, never the
/// caller's.
#[derive(Deserialize)]
struct SubscribeParams {
    endpoint: String,
    keys: SubscriptionKeys,
    #[serde(default)]
    prefs: Preferences,
    /// e.g. "/m · iPhone": which client on which kind of device.
    #[serde(default, deserialize_with = "crate::runtime::params::lenient")]
    client: Option<String>,
    /// A random id the browser keeps for itself (shared by `/m` and
    /// `/m-next`), so a re-subscription replaces that browser's old row.
    #[serde(default, deserialize_with = "crate::runtime::params::lenient")]
    device: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    endpoint: String,
    keys: SubscriptionKeys,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    scope: String,
    /// Subscribed with this hub's own host token, not a pairing.
    #[serde(default, skip_serializing_if = "is_false")]
    host: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<String>,
    #[serde(default)]
    prefs: Preferences,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    client: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    device: String,
    #[serde(default)]
    delivery: History,
    /// 401/403 answers in a row; see [`AUTH_STRIKES`].
    #[serde(default, skip_serializing_if = "is_zero")]
    refused: u32,
}
fn is_zero(value: &u32) -> bool {
    *value == 0
}
fn is_false(value: &bool) -> bool {
    !*value
}
impl Subscription {
    fn same(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint
            && self.keys == other.keys
            && self.token_id == other.token_id
    }
}
/// A push service that refuses this hub's credentials this many times in a
/// row will not change its mind (the device subscribed under another key, or
/// the service revoked it): the row is removed instead of failing forever.
/// The phone subscribes again the next time its page connects.
const AUTH_STRIKES: u32 = 5;
/// How long delivery-history changes wait to be written together.
const FLUSH_DELAY: Duration = Duration::from_secs(2);
fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
/// The push service's host, as shown to the owner (`fcm.googleapis.com`).
fn service(endpoint: &str) -> String {
    url::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| "push service".into())
}
trait Sender: Send + Sync + 'static {
    fn send<'a>(
        &'a self,
        keys: &'a crypto::Keys,
        subscription: &'a Subscription,
        payload: Vec<u8>,
        delivery: &'a crypto::Delivery<'a>,
    ) -> Attempt<'a>;
}
struct Network {
    client: reqwest::Client,
    /// Tests only: post to this origin instead of the endpoint's (the VAPID
    /// audience still names the endpoint's).
    origin: Option<String>,
}
impl Sender for Network {
    fn send<'a>(
        &'a self,
        keys: &'a crypto::Keys,
        subscription: &'a Subscription,
        payload: Vec<u8>,
        delivery: &'a crypto::Delivery<'a>,
    ) -> Attempt<'a> {
        Box::pin(async move {
            let request = crypto::request(keys, subscription, payload, delivery)
                .map_err(|error| Failure::Build(error.to_string()))?;
            let (parts, body) = request.into_parts();
            let mut target = parts.uri.to_string();
            if let Some(origin) = &self.origin
                && let Ok(url) = url::Url::parse(&target)
            {
                target = format!(
                    "{origin}{}{}",
                    url.path(),
                    url.query().map(|q| format!("?{q}")).unwrap_or_default()
                );
            }
            let response = self
                .client
                .post(target)
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|error| {
                    Failure::Transport(
                        if error.is_timeout() {
                            "the push service did not answer in time"
                        } else if error.is_connect() {
                            "could not connect to the push service"
                        } else {
                            "the connection to the push service failed"
                        }
                        .into(),
                    )
                })?;
            Ok(Reply {
                status: response.status().as_u16(),
                retry_after: response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
            })
        })
    }
}
/// How one device's delivery ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ending {
    Delivered,
    Gone,
    Failed,
    /// A retry found the session had moved on; nothing more was sent.
    Superseded,
    /// The device's pairing was revoked before an attempt.
    Revoked,
}
#[derive(Clone, Debug)]
struct Outcome {
    ending: Ending,
    status: Option<u16>,
    reason: String,
}
/// Asks the token store about a credential's fingerprint.
type Credentials = Arc<dyn Fn(&str) -> bool + Send + Sync>;
pub(crate) struct Manager {
    path: PathBuf,
    keys: crypto::Keys,
    subscriptions: Mutex<BTreeMap<String, Subscription>>,
    /// Bumped by every change; `writer` holds the version last written.
    version: AtomicU64,
    writer: tokio::sync::Mutex<u64>,
    flush_pending: AtomicBool,
    valid: Credentials,
    /// Whether a credential's record may decide ticket changes, now.
    decides: Credentials,
    tickets: Mutex<tickets::Proposals>,
    sender: Arc<dyn Sender>,
    policy: Policy,
    /// Attempts in flight (held only while a request is out, never during a
    /// backoff), for observed notifications and for `push.test`.
    sends: Arc<tokio::sync::Semaphore>,
    test_sends: Arc<tokio::sync::Semaphore>,
    /// Notifications being delivered, and `push.test` calls: separate pools,
    /// so a push-service outage that fills the first cannot refuse a test.
    broadcasts: Arc<tokio::sync::Semaphore>,
    tests: Arc<tokio::sync::Semaphore>,
    watcher: Mutex<watch::Watcher>,
    sequence: AtomicU64,
    stop: tokio::sync::watch::Sender<bool>,
}
impl Manager {
    fn open(
        root: PathBuf,
        valid: Credentials,
        decides: Credentials,
        sender: Arc<dyn Sender>,
        policy: Policy,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&root)?;
        let _identity = crate::auth::StoreLock::take(&root.join("vapid.json"))?;
        let path = root.join("push-subscriptions.json");
        let list: Vec<Subscription> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => return Err(error.into()),
        };
        anyhow::ensure!(list.len() <= 512, "push subscription capacity exceeded");
        let mut subscriptions: BTreeMap<_, _> = list
            .into_iter()
            .map(|row| (row.endpoint.clone(), row))
            .collect();
        let key_path = root.join("vapid.json");
        let keys = std::fs::read(&key_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<crypto::Keys>(&bytes).ok())
            .filter(|keys| keys.validate().is_ok());
        let keys = if let Some(keys) = keys {
            keys
        } else {
            let lost = subscriptions.len();
            let keys = crypto::Keys::generate();
            if lost > 0 {
                eprintln!(
                    "push: VAPID key state loss; {lost} old subscriptions cannot receive and must subscribe again"
                );
                crate::services::platform::atomic_json(&path, &json!([]), true)?;
                subscriptions.clear();
            }
            crate::services::platform::atomic_json(&key_path, &serde_json::to_value(&keys)?, true)?;
            keys
        };
        let (stop, _) = tokio::sync::watch::channel(false);
        Ok(Arc::new(Self {
            path,
            keys,
            subscriptions: Mutex::new(subscriptions),
            version: AtomicU64::new(0),
            writer: tokio::sync::Mutex::new(0),
            flush_pending: AtomicBool::new(false),
            valid,
            decides,
            tickets: Mutex::default(),
            sender,
            policy,
            sends: Arc::new(tokio::sync::Semaphore::new(8)),
            test_sends: Arc::new(tokio::sync::Semaphore::new(4)),
            broadcasts: Arc::new(tokio::sync::Semaphore::new(64)),
            tests: Arc::new(tokio::sync::Semaphore::new(4)),
            watcher: Mutex::new(watch::Watcher::default()),
            sequence: AtomicU64::new(0),
            stop,
        }))
    }
    /// Change the rows in memory (all or nothing). Never does I/O: the lock
    /// is a std mutex shared with async tasks. Persist with [`Self::persist`]
    /// or [`Self::schedule_flush`].
    fn change<T>(
        &self,
        mutate: impl FnOnce(&mut BTreeMap<String, Subscription>) -> Result<T>,
    ) -> Result<T> {
        let mut current = self.subscriptions.lock().unwrap();
        let mut next = current.clone();
        let result = mutate(&mut next)?;
        *current = next;
        self.version.fetch_add(1, Ordering::SeqCst);
        Ok(result)
    }
    /// Write the rows if anything changed since the last write, on the
    /// blocking pool. Writers queue on an async mutex, so they land in order.
    async fn persist(&self) -> Result<()> {
        let mut written = self.writer.lock().await;
        let (version, value) = {
            let rows = self.subscriptions.lock().unwrap();
            (
                self.version.load(Ordering::SeqCst),
                serde_json::to_value(rows.values().collect::<Vec<_>>())?,
            )
        };
        if version <= *written {
            return Ok(());
        }
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            crate::services::platform::atomic_json(&path, &value, true)
        })
        .await
        .map_err(|error| anyhow!("push subscription write stopped: {error}"))??;
        *written = version;
        Ok(())
    }
    /// Delivery history changes often: write it a little later, together.
    fn schedule_flush(self: &Arc<Self>) {
        if self.flush_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let manager = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_DELAY).await;
            manager.flush_pending.store(false, Ordering::SeqCst);
            if let Err(error) = manager.persist().await {
                eprintln!("push: delivery history could not be saved: {error}");
            }
        });
    }
    async fn subscribe(&self, caller: Caller, params: Value) -> Result<Value> {
        let params: SubscribeParams = serde_json::from_value(params)?;
        crypto::endpoint(&params.endpoint)?;
        crypto::subscription_keys(&params.keys)?;
        anyhow::ensure!(params.endpoint.len() <= 8192, "push endpoint too long");
        let device = params
            .device
            .filter(|id| {
                id.len() <= 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .unwrap_or_default();
        let mut row = Subscription {
            endpoint: params.endpoint,
            keys: params.keys,
            token_id: caller.token_id,
            scope: caller.scope,
            host: caller.authenticated_host,
            created: Some(now_text()),
            prefs: params.prefs,
            client: watch::clip_to(params.client.as_deref().unwrap_or(""), 80),
            device,
            delivery: History::default(),
            refused: 0,
        };
        let replaced = self.change(|rows| {
            let known = |old: &&Subscription| {
                old.same(&row)
                    || (!row.device.is_empty()
                        && old.device == row.device
                        && old.token_id == row.token_id)
            };
            let old = rows.values().find(known).map(|old| old.prefs.clone());
            row.prefs = std::mem::take(&mut row.prefs).over(old.as_ref());
            // The same subscription sent again (every page connect does)
            // keeps its history; new keys at the same endpoint start afresh.
            if let Some(old) = rows.get(&row.endpoint).filter(|old| old.same(&row)) {
                row.delivery = old.delivery.clone();
                row.refused = old.refused;
                row.created = old.created.clone();
            }
            // The same browser under the same pairing subscribed again, at a
            // new endpoint (its subscription changed, or its other client
            // took over): its old rows would only duplicate or fail.
            let before = rows.len();
            if !row.device.is_empty() {
                rows.retain(|endpoint, old| {
                    *endpoint == row.endpoint
                        || old.device != row.device
                        || old.token_id != row.token_id
                });
            }
            let replaced = before - rows.len();
            anyhow::ensure!(
                rows.contains_key(&row.endpoint) || rows.len() < 512,
                "push subscription capacity exceeded"
            );
            rows.insert(row.endpoint.clone(), row);
            Ok(replaced)
        })?;
        self.persist().await?;
        Ok(json!({"ok":true,"replaced":replaced}))
    }
    fn list(&self) -> Value {
        let rows: Vec<_> = self
            .subscriptions
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        json!({"subscriptions":rows.iter().map(|row|json!({
            "endpoint":row.endpoint,
            "tokenId":row.token_id,
            "scope":row.scope,
            "host":row.host,
            "created":row.created.as_deref().unwrap_or("0001-01-01T00:00:00Z"),
            "revoked":!row.token_id.is_empty()&&!(self.valid)(&row.token_id),
            "service":service(&row.endpoint),
            "client":row.client,
            "prefs":row.prefs,
            "delivery":row.delivery.json(),
        })).collect::<Vec<_>>()})
    }
    async fn revoke(&self, params: Revoke) -> Result<Value> {
        let endpoint = params.endpoint.as_deref().unwrap_or("");
        let token = params.token_id.as_deref().unwrap_or("");
        anyhow::ensure!(
            !endpoint.is_empty() || !token.is_empty(),
            "push.revoke requires endpoint or tokenId"
        );
        let removed = self.change(|rows| {
            let before = rows.len();
            rows.retain(|_, row| {
                !((!endpoint.is_empty() && row.endpoint == endpoint)
                    || (!token.is_empty() && row.token_id == token))
            });
            Ok(before - rows.len())
        })?;
        self.persist().await?;
        Ok(json!({"ok":true,"removed":removed}))
    }
    /// Whether a retry of `event` still says something true: a needs-you
    /// only while the session is blocked on the same request and has
    /// produced nothing newer, a checkpoint only while nothing newer exists,
    /// a ticket change only while it waits for a decision.
    fn current(&self, event: &Notification) -> bool {
        if event.kind == Kind::Ticket {
            return self.tickets.lock().unwrap().waits(&event.request);
        }
        let watcher = self.watcher.lock().unwrap();
        match event.kind {
            Kind::Needs => {
                watcher.blocked_on(&event.session) == Some(event.request.as_str())
                    && watcher.generation(&event.session) == Some(event.generation)
            }
            Kind::Checkpoint => watcher.generation(&event.session) == Some(event.generation),
            _ => true,
        }
    }
    fn observe(&self, row: &Value) -> Vec<Notification> {
        self.watcher
            .lock()
            .unwrap()
            .snapshot(row, chrono::Utc::now().timestamp_millis())
    }
    /// The event stream lagged, so transitions may have been missed: read
    /// every session again and feed each row, as if its event had arrived.
    async fn catch_up<F, Fut>(&self, read: F) -> Vec<Notification>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Value>>,
    {
        match read().await {
            Ok(rows) => self
                .watcher
                .lock()
                .unwrap()
                .resync(&rows, chrono::Utc::now().timestamp_millis()),
            Err(error) => {
                eprintln!("push: sessions could not be re-read after a lag: {error}");
                vec![]
            }
        }
    }
    /// Record how a delivery ended on the row it was sent to (if that row is
    /// still the same subscription), prune what is gone or keeps refusing.
    fn record(self: &Arc<Self>, row: &Subscription, outcome: &Outcome) {
        let at = now_text();
        let host = service(&row.endpoint);
        let removed = self.change(|rows| {
            let Some(current) = rows.get_mut(&row.endpoint).filter(|c| c.same(row)) else {
                return Ok(false);
            };
            match outcome.ending {
                Ending::Delivered => {
                    current.delivery.success(outcome.status.unwrap_or(201), &at);
                    current.refused = 0;
                }
                Ending::Gone => {
                    rows.remove(&row.endpoint);
                    return Ok(true);
                }
                Ending::Failed => {
                    current
                        .delivery
                        .failure(outcome.status, &outcome.reason, &at);
                    if matches!(outcome.status, Some(401 | 403)) {
                        current.refused += 1;
                    } else {
                        current.refused = 0;
                    }
                    if current.refused >= AUTH_STRIKES {
                        rows.remove(&row.endpoint);
                        return Ok(true);
                    }
                }
                Ending::Superseded | Ending::Revoked => return Ok(false),
            }
            Ok(false)
        });
        match removed {
            Ok(true) if outcome.ending == Ending::Gone => {
                eprintln!(
                    "push: {host} says the subscription is gone (status {}); removed it",
                    outcome.status.unwrap_or(0)
                );
            }
            Ok(true) => eprintln!(
                "push: {host} refused {AUTH_STRIKES} deliveries in a row ({}); removed the subscription, the device must enable notifications again",
                outcome.reason
            ),
            Ok(false) => {}
            Err(error) => eprintln!("push: delivery to {host} could not be recorded: {error}"),
        }
        if outcome.ending == Ending::Gone {
            // Pruning is worth writing now; history can wait.
            let manager = self.clone();
            tokio::spawn(async move {
                if let Err(error) = manager.persist().await {
                    eprintln!("push: dead endpoint could not be pruned on disk: {error}");
                }
            });
        } else {
            self.schedule_flush();
        }
    }
    /// One device: attempts with backoff until delivered, gone, refused for
    /// good, out of attempts, or superseded. The permit covers an attempt
    /// only, never the wait between attempts.
    async fn deliver(
        self: &Arc<Self>,
        row: &Subscription,
        event: &Notification,
        payload: Vec<u8>,
        policy: &Policy,
        permits: &Arc<tokio::sync::Semaphore>,
    ) -> Outcome {
        let topic = delivery::topic(event.kind, &event.session);
        let options = crypto::Delivery {
            ttl: delivery::ttl(event.kind),
            urgency: delivery::urgency(event.kind),
            topic: topic.as_deref(),
        };
        let host = service(&row.endpoint);
        let mut stopping = self.stop.subscribe();
        let mut attempt = 0;
        let outcome = loop {
            attempt += 1;
            if attempt > 1 && !self.current(event) {
                break Outcome {
                    ending: Ending::Superseded,
                    status: None,
                    reason: "the session moved on before a retry".into(),
                };
            }
            if !self.may_receive(row, event) {
                break Outcome {
                    ending: Ending::Revoked,
                    status: None,
                    reason: "the device's pairing or its right was revoked".into(),
                };
            }
            let result = {
                let Ok(_permit) = permits.clone().acquire_owned().await else {
                    break Outcome {
                        ending: Ending::Failed,
                        status: None,
                        reason: "push is shutting down".into(),
                    };
                };
                match tokio::time::timeout(
                    policy.timeout,
                    self.sender.send(&self.keys, row, payload.clone(), &options),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(Failure::Transport(
                        "the push service did not answer in time".into(),
                    )),
                }
            };
            match delivery::judge(&result, attempt, policy, chrono::Utc::now()) {
                Verdict::Delivered(status) => {
                    break Outcome {
                        ending: Ending::Delivered,
                        status: Some(status),
                        reason: String::new(),
                    };
                }
                Verdict::Gone(status) => {
                    break Outcome {
                        ending: Ending::Gone,
                        status: Some(status),
                        reason: "the subscription no longer exists".into(),
                    };
                }
                Verdict::Failed { status, reason } => {
                    break Outcome {
                        ending: Ending::Failed,
                        status,
                        reason,
                    };
                }
                Verdict::Retry {
                    wait,
                    status,
                    reason,
                } => {
                    eprintln!(
                        "push: delivery to {host} will be retried in {}s (attempt {attempt}, status {}): {reason}",
                        wait.as_secs(),
                        status.map_or("none".into(), |s| s.to_string())
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = stopping.wait_for(|stop| *stop) => break Outcome {
                            ending: Ending::Failed,
                            status,
                            reason: "push stopped before a retry".into(),
                        },
                    }
                }
            }
        };
        if outcome.ending == Ending::Failed {
            eprintln!(
                "push: delivery to {host} failed (status {}): {}",
                outcome.status.map_or("none".into(), |s| s.to_string()),
                outcome.reason
            );
        }
        self.record(row, &outcome);
        outcome
    }
    /// Deliver to `rows`, all at once (bounded by `permits`), each with its
    /// own payload: the preview follows that device's preference.
    async fn fan_out(
        self: &Arc<Self>,
        rows: Vec<Subscription>,
        event: &Notification,
        policy: &Policy,
        permits: &Arc<tokio::sync::Semaphore>,
    ) -> Vec<(Subscription, Outcome)> {
        use futures_util::StreamExt;
        let id = format!(
            "{}-{}",
            event.at,
            self.sequence.fetch_add(1, Ordering::Relaxed)
        );
        futures_util::stream::iter(rows)
            .map(|row| {
                let payload = delivery::payload(event, &row.prefs, &id);
                async move {
                    let outcome = self.deliver(&row, event, payload, policy, permits).await;
                    (row, outcome)
                }
            })
            .buffer_unordered(64)
            .collect()
            .await
    }
    /// Read from the token store each time: a device unpaired, or no longer
    /// allowed to decide ticket changes, hears no more of them.
    fn may_receive(&self, row: &Subscription, event: &Notification) -> bool {
        if event.kind == Kind::Ticket {
            return (self.decides)(&row.token_id);
        }
        row.token_id.is_empty() || (self.valid)(&row.token_id)
    }
    /// `host`: the linked machine the session is on, empty for this one.
    fn recipients(&self, event: &Notification, host: &str) -> Vec<Subscription> {
        let now = chrono::Utc::now();
        self.subscriptions
            .lock()
            .unwrap()
            .values()
            .filter(|row| {
                self.may_receive(row, event)
                    && row.prefs.wants(event, now)
                    && !row.prefs.skips(host)
            })
            .cloned()
            .collect()
    }
    fn counts(outcomes: &[(Subscription, Outcome)]) -> Value {
        let count = |ending: Ending| {
            outcomes
                .iter()
                .filter(|(_, outcome)| outcome.ending == ending)
                .count()
        };
        json!({
            "ok":true,
            "devices":outcomes.len(),
            "delivered":count(Ending::Delivered),
            "gone":count(Ending::Gone),
            "failed":count(Ending::Failed) + count(Ending::Revoked),
            "superseded":count(Ending::Superseded),
        })
    }
    async fn broadcast(self: &Arc<Self>, event: Notification, host: &str) -> Result<Value> {
        let _permit = self
            .broadcasts
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("push delivery queue is full"))?;
        let rows = self.recipients(&event, host);
        let outcomes = self.fan_out(rows, &event, &self.policy, &self.sends).await;
        Ok(Self::counts(&outcomes))
    }
    /// `push.test`: a canned notification to every device, or to the one at
    /// `endpoint`, which a paired phone may name only for its own pairing.
    /// Only the endpoint-scoped answer carries per-device detail.
    async fn test(self: &Arc<Self>, caller: &Caller, endpoint: Option<String>) -> Result<Value> {
        let _permit = self
            .tests
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("too many test notifications are being sent; try again"))?;
        let event = Notification {
            kind: Kind::Test,
            title: "Workspacer".into(),
            body: "Test notification — push is working".into(),
            detail: String::new(),
            session: String::new(),
            ran_for: 0,
            at: chrono::Utc::now().timestamp_millis(),
            request: String::new(),
            generation: 0,
        };
        let endpoint = endpoint.filter(|endpoint| !endpoint.is_empty());
        let rows = match &endpoint {
            None => self.recipients(&event, ""),
            Some(endpoint) => {
                // Fails closed: any caller but the host reaches only rows
                // stored under its own, non-empty credential.
                let own = |row: &&Subscription| {
                    caller.authenticated_host
                        || (!caller.token_id.is_empty() && row.token_id == caller.token_id)
                };
                let row = self
                    .subscriptions
                    .lock()
                    .unwrap()
                    .get(endpoint)
                    .filter(own)
                    .cloned()
                    .ok_or_else(|| anyhow!("this device is not subscribed to notifications"))?;
                vec![row]
            }
        };
        let outcomes = self
            .fan_out(rows, &event, &self.policy.for_test(), &self.test_sends)
            .await;
        let mut reply = Self::counts(&outcomes);
        if endpoint.is_some() {
            reply["results"] = outcomes
                .iter()
                .map(|(row, outcome)| {
                    json!({
                        "service":service(&row.endpoint),
                        "delivered":outcome.ending==Ending::Delivered,
                        "status":outcome.status,
                        "reason":outcome.reason,
                    })
                })
                .collect();
        }
        Ok(reply)
    }
    fn handlers(self: &Arc<Self>, registrar: &mut crate::Registrar) {
        let service = self.clone();
        registrar.typed(methods::PUSH_KEY, move |_, _: NoParams| {
            let key = service.keys.public_key.clone();
            async move { Ok(json!({"publicKey":key})) }
        });
        // The subscription is parsed strictly, as `SubscribeParams`.
        let service = self.clone();
        registrar.handler(methods::PUSH_SUBSCRIBE, move |caller, params| {
            let service = service.clone();
            async move { service.subscribe(caller, params).await }
        });
        let service = self.clone();
        registrar.typed(methods::PUSH_LIST, move |_, _: NoParams| {
            let list = service.list();
            async move { Ok(list) }
        });
        let service = self.clone();
        registrar.typed(methods::PUSH_REVOKE, move |_, params: Revoke| {
            let service = service.clone();
            async move { service.revoke(params).await }
        });
        let service = self.clone();
        registrar.typed(methods::PUSH_TEST, move |caller, params: TestParams| {
            let service = service.clone();
            async move { service.test(&caller, params.endpoint).await }
        });
    }
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
    fn dispatch(
        self: &Arc<Self>,
        deliveries: &mut tokio::task::JoinSet<()>,
        notification: Notification,
        host: String,
    ) {
        if deliveries.len() >= 64 {
            eprintln!("push: snapshot delivery queue full; notification skipped");
            return;
        }
        let manager = self.clone();
        deliveries.spawn(async move {
            if let Err(error) = manager.broadcast(notification, &host).await {
                eprintln!("push: notification failed: {error}");
            }
        });
    }
    async fn run(self: Arc<Self>, hub: Handle) -> Result<()> {
        let mut stopping = self.stop.subscribe();
        tokio::select! {_=stopping.changed()=>return Ok(()),ready=hub.ready()=>{ready?;}}
        let client = Client::connect_service(&hub).await?;
        let mut events = client.events();
        client
            .topics(BTreeSet::from(["sessions.snapshot".into()]))
            .await?;
        let mut deliveries = tokio::task::JoinSet::new();
        loop {
            tokio::select! {biased;
                _ = stopping.changed() => {
                    client.close();
                    deliveries.abort_all();
                    while deliveries.join_next().await.is_some() {}
                    if let Err(error) = self.persist().await {
                        eprintln!("push: delivery history could not be saved: {error}");
                    }
                    return Ok(());
                }
                Some(_) = deliveries.join_next() => {}
                event = events.recv() => {
                    let mut host = String::new();
                    let notifications = match event {
                        Ok(event) => {
                            host = event.hub;
                            event.data.map(|data| self.observe(&data)).unwrap_or_default()
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                            eprintln!("push: missed {missed} session events; re-reading every session");
                            self.catch_up(|| client.call(methods::SESSIONS_SNAPSHOTS, json!({}))).await
                        }
                        Err(_) => bail!("push observer disconnected"),
                    };
                    for notification in notifications {
                        self.dispatch(&mut deliveries, notification, host.clone());
                    }
                }
            }
        }
    }
}
pub(crate) struct Observer {
    manager: Arc<Manager>,
    pub task: tokio::task::JoinHandle<Result<()>>,
}
impl Observer {
    pub fn stop(&self) {
        self.manager.stop();
    }
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    options: &Options,
    hub: Handle,
) -> Option<Observer> {
    let root = options
        .push_dir
        .clone()
        .or_else(|| options.config_dir.clone())?;
    if root.as_os_str().is_empty() {
        return None;
    }
    let host = crate::auth::fingerprint(&options.token);
    let scoped = options.scoped_tokens.clone();
    let store = options.scoped_tokens.clone();
    let decides = Arc::new(move |fingerprint: &str| {
        let now = chrono::Utc::now();
        !fingerprint.is_empty()
            && store
                .as_ref()
                .and_then(|path| crate::auth::load(path).ok())
                .is_some_and(|records| {
                    records.iter().any(|record| {
                        record.id() == fingerprint
                            && !record.expired(now)
                            && record.decides(crate::auth::DecisionRight::Tickets)
                    })
                })
    });
    let valid = Arc::new(move |fingerprint: &str| {
        fingerprint.is_empty()
            || (!host.is_empty() && fingerprint == host)
            || scoped
                .as_ref()
                .and_then(|path| crate::auth::load(path).ok())
                .is_some_and(|records| {
                    // `id()` is the stored hash of a paired device's session
                    // (whose `token` is empty) and the fingerprint of a
                    // legacy bearer: the same `tokenId` the bus reports.
                    let now = chrono::Utc::now();
                    records.iter().any(|record| {
                        record.scope().is_some()
                            && !record.expired(now)
                            && record.id() == fingerprint
                    })
                })
    });
    let opened = (|| {
        let sender = Network {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .https_only(true)
                .build()?,
            origin: None,
        };
        Manager::open(root, valid, decides, Arc::new(sender), Policy::default())
    })();
    match opened {
        Ok(manager) => {
            manager.handlers(registrar);
            let running = manager.clone();
            let task = tokio::spawn(async move {
                tokio::select! {
                    done = running.clone().run(hub.clone()) => done,
                    () = running.watch_tickets(hub) => Ok(()),
                }
            });
            Some(Observer { manager, task })
        }
        Err(error) => {
            eprintln!("push: disabled ({error})");
            None
        }
    }
}
#[cfg(test)]
mod delivery_tests;
#[cfg(test)]
mod tests;
