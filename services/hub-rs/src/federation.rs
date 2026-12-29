//! Owned outbound peer links. Local routing authorization stays in the broker;
//! the destination additionally enforces the configured peer credential.
use crate::{
    Handle,
    client::{Client, DisconnectReason, EVENTS_MISSED},
    protocol::{CALL_BUDGET, Event, forwarded_timeout, matches},
    services::launch::codex_access,
    socket::Patience,
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinSet;
use workspacer_kernel::{events, methods};

/// How long a peer may take to say which Codex access levels it knows.
const ACCESS_CHECK_BUDGET: Duration = Duration::from_secs(10);

/// The session feed, hub-to-hub dispatch results, workflows and the host
/// work queue. `agent.dispatch.*` keeps its name: older peers publish it.
/// Not `sessions.conversation.*`: a hub leaves those out of a link's
/// `sessions.*`, and [`forward_event`] drops what an older one still sends.
pub const FORWARD_TOPICS: [&str; 5] = [
    "sessions.*",
    "agent.dispatch.*",
    "workflow.*",
    "hosts.*",
    "queue.*",
];

/// At least this long between two times a link tells the clients to read its
/// peer again. Each reads that peer's whole list, so a link that keeps falling
/// behind must not be kept behind by its own repair.
const RESYNC_GAP: Duration = Duration::from_secs(5);

pub mod config;
pub mod parts;
mod shown;

/// The peers in `path` (`peers.json`). A row may name its credential by
/// `tokenFile` (a file in the same directory) instead of an inline `token`;
/// a row whose token file cannot be used is left out, with a warning that
/// never names the token, so one missing file does not stop the hub.
pub fn load_peers(path: &std::path::Path) -> Result<Vec<Peer>> {
    let rows = config::read_rows(path)?;
    let directory = config::directory(path);
    let mut peers = Vec::new();
    let mut names = HashSet::new();
    for row in rows {
        let mut peer: Peer = serde_json::from_value(row.clone())?;
        peer.name = peer.name.trim().to_owned();
        peer.url = peer.url.trim().to_owned();
        peer.validate()?;
        if !names.insert(peer.name.clone()) {
            bail!("duplicate peer name");
        }
        if let Some(file) = config::token_file(&row) {
            match config::read_token_file(&directory, &file) {
                Ok(token) => peer.token = token,
                Err(error) => {
                    eprintln!(
                        "federation: peer {} left unlinked: its token file is unusable ({error:#})",
                        peer.name
                    );
                    continue;
                }
            }
        }
        peers.push(peer);
    }
    Ok(peers)
}

// Deliberately no Debug: peer credentials must not reach diagnostic logs.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Peer {
    pub name: String,
    pub url: String,
    pub token: String,
    pub dispatch: bool,
}
/// The longest peer name: it keys the peer's sessions (`hub:<name>/…`) in
/// every client, which accept no longer one.
pub const MAX_PEER_NAME: usize = 128;

impl Peer {
    pub fn validate(&self) -> Result<()> {
        if self.name.len() > MAX_PEER_NAME {
            bail!("peer name must be at most {MAX_PEER_NAME} characters");
        }
        if self.name.is_empty()
            || !self
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            bail!("peer name must use letters, digits, - or _");
        }
        let url = url::Url::parse(&self.url).map_err(|_| anyhow!("invalid peer URL"))?;
        if !matches!(url.scheme(), "ws" | "wss") || url.host_str().is_none() {
            bail!("peer URL must be ws:// or wss:// with a host");
        }
        Ok(())
    }
    /// Where the link dials. It asks for deflated frames and for session rows
    /// without their repeated bulk (`server/wire.rs`), wherever the peer is:
    /// one on a loopback address is usually the end of a tunnel. A hub that
    /// knows neither sends whole rows as text, which the link reads too.
    pub fn link_url(&self) -> Result<String> {
        self.validate()?;
        let mut url = url::Url::parse(&self.url).map_err(|_| anyhow!("invalid peer URL"))?;
        // A row written by hand, or before the editor filled this in.
        config::default_path(&mut url);
        // Replace existing peer flags: Go's query decoder uses the first value.
        let pairs: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| !matches!(key.as_ref(), "peer" | "hubProtocol" | "z" | "rows"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        url.query_pairs_mut()
            .extend_pairs(pairs)
            .append_pair("peer", "1")
            .append_pair("hubProtocol", &crate::protocol::HUB_PROTOCOL.to_string())
            .append_pair("z", "deflate")
            .append_pair("rows", "parts");
        Ok(url.into())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub name: String,
    pub connected: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub power_paused: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub last_seen: i64,
    pub dispatch: bool,
    /// Why the link is down, when the last try to connect said: the peer
    /// speaks another hub protocol (see [`crate::protocol::HUB_PROTOCOL`]),
    /// refused the token, was not there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The release the peer said it runs, the last time it connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}
fn is_zero(value: &i64) -> bool {
    *value == 0
}
struct State {
    info: PeerInfo,
    client: Option<Client>,
    stopped: bool,
}
struct Link {
    peer: Peer,
    state: Mutex<State>,
    resume: tokio::sync::watch::Sender<u64>,
    /// Its terminals and browsers shown here.
    shown: Arc<shown::Shown>,
}
pub struct Manager {
    routes: Routes,
    shared: Arc<Shared>,
}
/// What replacing the peer set needs: the owner's peer editor holds one
/// (see [`Manager::reloader`]) so a saved `peers.json` applies without a
/// restart.
struct Shared {
    hub: Handle,
    routes: Routes,
    workers: Mutex<Workers>,
    /// When a silent peer is pinged and given up.
    patience: Patience,
}
#[derive(Default)]
struct Workers {
    by_name: HashMap<String, tokio::task::AbortHandle>,
    tasks: JoinSet<()>,
    /// Shut down: a late reload must not start links again.
    closed: bool,
}
/// Replaces the running peer set; see [`Manager::replace`].
#[derive(Clone)]
pub struct Reloader {
    shared: Arc<Shared>,
}
impl Reloader {
    pub fn replace(&self, peers: Vec<Peer>) -> Result<()> {
        self.shared.replace(peers)
    }
    /// The running links, as `federation.peers` answers.
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.shared.routes.peers()
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        {
            let mut workers = self.shared.workers.lock().unwrap();
            workers.closed = true;
            workers.tasks.abort_all();
        }
        for link in self.routes.links.lock().unwrap().iter() {
            close_link(link);
        }
    }
}
fn close_link(link: &Link) {
    let mut state = link.state.lock().unwrap();
    state.stopped = true;
    if let Some(client) = state.client.take() {
        client.close();
    }
    state.info.connected = false;
}
#[derive(Clone, Default)]
pub struct Routes {
    links: Arc<Mutex<Vec<Arc<Link>>>>,
}
impl Routes {
    pub fn dispatch_enabled(&self, peer: &str) -> bool {
        self.links
            .lock()
            .unwrap()
            .iter()
            .any(|link| link.peer.name == peer && link.peer.dispatch)
    }
    /// The configured peer whose link credential has this fingerprint (a
    /// pairing that uses one credential both ways), if any.
    pub fn peer_presenting(&self, fingerprint: &str) -> Option<String> {
        if fingerprint.is_empty() {
            return None;
        }
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|link| {
                !link.peer.token.is_empty()
                    && crate::auth::credential_eq(
                        &crate::auth::fingerprint(&link.peer.token),
                        fingerprint,
                    )
            })
            .map(|link| link.peer.name.clone())
    }
    /// Links to `peers` that never connect (tests that name Peers).
    #[cfg(test)]
    pub(crate) fn unconnected(peers: Vec<Peer>) -> Self {
        let links = peers
            .into_iter()
            .map(|peer| {
                Arc::new(Link {
                    state: Mutex::new(State {
                        info: PeerInfo {
                            name: peer.name.clone(),
                            connected: false,
                            power_paused: false,
                            last_seen: 0,
                            dispatch: peer.dispatch,
                            error: None,
                            version: None,
                        },
                        client: None,
                        stopped: true,
                    }),
                    resume: tokio::sync::watch::channel(0).0,
                    shown: Arc::default(),
                    peer,
                })
            })
            .collect();
        Self {
            links: Arc::new(Mutex::new(links)),
        }
    }
    /// Whether a peer of this name is configured.
    pub fn has_peer(&self, name: &str) -> bool {
        self.links
            .lock()
            .unwrap()
            .iter()
            .any(|link| link.peer.name == name)
    }
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .map(|link| link.state.lock().unwrap().info.clone())
            .collect()
    }
    /// Explicit host wake intent. Merely forwarding a call must never resume it.
    pub fn resume_peer(&self, peer: &str) -> Result<bool> {
        let link = self
            .links
            .lock()
            .unwrap()
            .iter()
            .find(|link| link.peer.name == peer)
            .cloned()
            .ok_or_else(|| anyhow!("unknown federation peer"))?;
        let mut state = link.state.lock().unwrap();
        if state.stopped {
            bail!("federation link is stopped");
        }
        let resumed = state.info.power_paused;
        if resumed {
            state.info.power_paused = false;
            link.resume
                .send_modify(|generation| *generation = generation.wrapping_add(1));
        }
        Ok(resumed)
    }
    pub async fn forward(&self, peer: &str, method: &str, params: Value) -> Result<Value> {
        let link = self
            .links
            .lock()
            .unwrap()
            .iter()
            .find(|link| link.peer.name == peer)
            .cloned()
            .ok_or_else(|| anyhow!("unknown federation peer"))?;
        let client = {
            let state = link.state.lock().unwrap();
            if state.info.power_paused {
                bail!(
                    "federation peer is paused after machine stop; explicit owner resume is required; call was not submitted"
                );
            }
            if state.client.is_none()
                && let Some(error) = &state.info.error
            {
                bail!("federation peer not connected: {error}; call was not submitted");
            }
            state
                .client
                .clone()
                .ok_or_else(|| anyhow!("federation peer disconnected; call was not submitted"))?
        };
        // A peer that does not know the level would start the agent with more.
        if let Some(level) = codex_access::needs(method, &params) {
            let answer = client
                .call_with_timeout(
                    methods::FLEET_DISPATCH_CAPABILITIES,
                    json!({}),
                    ACCESS_CHECK_BUDGET,
                )
                .await
                .map_err(|error| {
                    anyhow!(
                        "could not check that machine knows the Codex access level {level} ({error}); nothing was started"
                    )
                })?;
            codex_access::admits(&answer, level)?;
        }
        client
            .call_with_timeout(method, params, forwarding_budget(method))
            .await
    }
}
impl Manager {
    pub fn routes(&self) -> Routes {
        self.routes.clone()
    }
    pub fn start(hub: Handle, peers: Vec<Peer>) -> Result<Self> {
        Self::start_with(hub, peers, Patience::default())
    }
    pub(crate) fn start_with(hub: Handle, peers: Vec<Peer>, patience: Patience) -> Result<Self> {
        let routes = Routes::default();
        let mut manager = Self {
            routes: routes.clone(),
            shared: Arc::new(Shared {
                hub,
                routes,
                workers: Mutex::default(),
                patience,
            }),
        };
        manager.replace(peers)?;
        Ok(manager)
    }
    /// A handle that replaces the peer set while this manager runs.
    pub fn reloader(&self) -> Reloader {
        Reloader {
            shared: self.shared.clone(),
        }
    }
    /// Replace only changed links. Existing in-flight calls retain their old
    /// connection; closing it fails those calls instead of routing them elsewhere.
    pub fn replace(&mut self, peers: Vec<Peer>) -> Result<()> {
        self.shared.replace(peers)
    }
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.routes.peers()
    }
    pub fn dispatch_enabled(&self, peer: &str) -> bool {
        self.routes.dispatch_enabled(peer)
    }
    pub async fn forward(&self, peer: &str, method: &str, params: Value) -> Result<Value> {
        self.routes().forward(peer, method, params).await
    }
    pub async fn shutdown(&mut self) {
        let mut tasks = {
            let mut workers = self.shared.workers.lock().unwrap();
            workers.closed = true;
            workers.by_name.clear();
            std::mem::take(&mut workers.tasks)
        };
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        for link in self.routes.links.lock().unwrap().iter() {
            close_link(link);
        }
    }
}
impl Shared {
    fn replace(&self, peers: Vec<Peer>) -> Result<()> {
        let mut names = HashSet::new();
        for peer in &peers {
            peer.validate()?;
            if !names.insert(&peer.name) {
                bail!("duplicate peer name");
            }
        }
        let mut workers = self.workers.lock().unwrap();
        if workers.closed {
            bail!("federation is shut down");
        }
        while workers.tasks.try_join_next().is_some() {}
        // Editing a name, dispatch flag or credential is not a wake request.
        // Carry the pause across replacement links for the same endpoint.
        let paused_endpoints: HashSet<String> = self
            .routes
            .links
            .lock()
            .unwrap()
            .iter()
            .filter(|link| link.state.lock().unwrap().info.power_paused)
            .map(|link| link.peer.url.clone())
            .collect();
        let mut previous: HashMap<_, _> = self
            .routes
            .links
            .lock()
            .unwrap()
            .iter()
            .map(|link| (link.peer.name.clone(), link.clone()))
            .collect();
        let mut next = Vec::new();
        for peer in peers {
            if let Some(old) = previous.remove(&peer.name) {
                if old.peer == peer {
                    next.push(old);
                    continue;
                }
                self.stop_link(&mut workers, &old);
            }
            let link = Arc::new(Link {
                state: Mutex::new(State {
                    info: PeerInfo {
                        name: peer.name.clone(),
                        connected: false,
                        power_paused: paused_endpoints.contains(&peer.url),
                        last_seen: 0,
                        dispatch: peer.dispatch,
                        error: None,
                        version: None,
                    },
                    client: None,
                    stopped: false,
                }),
                resume: tokio::sync::watch::channel(0).0,
                shown: Arc::default(),
                peer,
            });
            let worker =
                workers
                    .tasks
                    .spawn(run_link(self.hub.clone(), link.clone(), self.patience));
            workers.by_name.insert(link.peer.name.clone(), worker);
            next.push(link);
        }
        for old in previous.values() {
            self.stop_link(&mut workers, old);
        }
        *self.routes.links.lock().unwrap() = next;
        Ok(())
    }
    fn stop_link(&self, workers: &mut Workers, link: &Link) {
        if let Some(worker) = workers.by_name.remove(&link.peer.name) {
            worker.abort();
        }
        close_link(link);
        let last = link.state.lock().unwrap().info.last_seen;
        let last = if last == 0 {
            "0001-01-01T00:00:00Z".to_owned()
        } else {
            chrono::DateTime::from_timestamp_millis(last)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let _ = self.hub.publish(Event::new(
            "hub.peer.disconnected",
            "federation",
            json!({"peer":link.peer.name,"lastSeen":last}),
        ));
    }
}

pub fn forwarding_budget(method: &str) -> Duration {
    forwarded_timeout(method, CALL_BUDGET) - Duration::from_secs(5)
}

fn forward_event(peer: &str, mut event: Event) -> Option<Event> {
    if !event.hub.is_empty()
        || event
            .topic
            .starts_with(events::SESSIONS_CONVERSATION_PREFIX)
        || !FORWARD_TOPICS
            .iter()
            .any(|pattern| matches(pattern, &event.topic))
    {
        return None;
    }
    event.hub = peer.into();
    event.id.clear();
    Some(event)
}

fn next_resync(last: Option<tokio::time::Instant>) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    last.map_or(now, |last| now.max(last + RESYNC_GAP))
}

/// `lastSeen` is when the peer last sent anything, not when we last looked.
fn note_heard(state: &mut State) {
    if let Some(heard) = state.client.as_ref().and_then(Client::last_heard) {
        state.info.last_seen = heard;
    }
}

async fn pause(hub: &Handle, link: &Link) -> bool {
    let last_seen = {
        let mut state = link.state.lock().unwrap();
        note_heard(&mut state);
        if state.stopped {
            return false;
        }
        state.info.power_paused = true;
        state.info.connected = false;
        if let Some(client) = state.client.take() {
            client.close();
        }
        state.info.last_seen
    };
    let last_seen = if last_seen == 0 {
        "0001-01-01T00:00:00Z".into()
    } else {
        chrono::DateTime::from_timestamp_millis(last_seen)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    hub.publish_wait(Event::new(
        "hub.peer.disconnected",
        "federation",
        json!({"peer":link.peer.name,"lastSeen":last_seen,"powerPaused":true}),
    ))
    .await
    .is_ok()
}
async fn wait_unpaused(link: &Link) -> bool {
    let mut resume = link.resume.subscribe();
    loop {
        {
            let state = link.state.lock().unwrap();
            if state.stopped {
                return false;
            }
            if !state.info.power_paused {
                return true;
            }
        }
        if resume.changed().await.is_err() {
            return false;
        }
    }
}
/// Record why the link could not connect; whether that is news.
fn note_failure(link: &Link, reason: &str) -> bool {
    let mut state = link.state.lock().unwrap();
    let news = state.info.error.as_deref() != Some(reason);
    state.info.error = Some(reason.to_owned());
    news
}
async fn run_link(hub: Handle, link: Arc<Link>, patience: Patience) {
    let address = link.peer.link_url().expect("validated peer URL");
    let mut backoff = Duration::from_millis(250);
    loop {
        if !wait_unpaused(&link).await {
            return;
        }
        let who = format!("peer {}", link.peer.name);
        let token = &link.peer.token;
        let dialled = Client::connect_hub_with(&address, token, &who, false, patience).await;
        let client = match dialled {
            Ok((client, _)) => {
                let mut state = link.state.lock().unwrap();
                state.info.error = None;
                state.info.version = client.version().map(str::to_owned);
                client
            }
            Err(error) => {
                if error
                    .downcast_ref::<DisconnectReason>()
                    .is_some_and(DisconnectReason::is_power_paused)
                {
                    if !pause(&hub, &link).await {
                        return;
                    }
                    continue;
                }
                // Said once per change, not once per try.
                let reason = error.to_string();
                if note_failure(&link, &reason) {
                    eprintln!("federation: no link to {who}: {reason}");
                }
                if error.is::<crate::protocol::HubProtocolMismatch>() {
                    // It keeps refusing until one side is updated.
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    continue;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
        };
        let mut events = client.events();
        // The peer dropped the leases with the last link: who still shows a
        // terminal there attaches again when a keepalive says so, and who
        // shows a browser asks for it again as often as that.
        link.shown.clear();
        if link.shown.ask(&client).await.is_err() {
            let reason = client.disconnected_reason().await;
            if reason.is_power_paused() {
                if !pause(&hub, &link).await {
                    return;
                }
            } else {
                client.close();
                tokio::time::sleep(backoff).await;
            }
            continue;
        }
        backoff = Duration::from_millis(250);
        {
            let mut state = link.state.lock().unwrap();
            if state.stopped {
                client.close();
                return;
            }
            state.client = Some(client.clone());
            state.info.connected = true;
            note_heard(&mut state);
        }
        if hub
            .publish_wait(Event::new(
                "hub.peer.connected",
                "federation",
                json!({"peer":link.peer.name}),
            ))
            .await
            .is_err()
        {
            client.close();
            return;
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
        // When to say that events were lost, here or at the peer, and when
        // that was last said.
        let mut resync: Option<tokio::time::Instant> = None;
        let mut resynced: Option<tokio::time::Instant> = None;
        let reason = loop {
            tokio::select! {
                biased;
                reason=client.disconnected_reason()=>break reason,
                // Reseed fleet consumers on the existing socket. Closing it
                // here could discard a queued 4001 and turn repair into an
                // unintended wake through a new network handshake.
                _=tokio::time::sleep_until(resync.unwrap_or_else(tokio::time::Instant::now)), if resync.is_some()=>{
                    resync=None;
                    resynced=Some(tokio::time::Instant::now());
                    if hub.publish_wait(Event::new("hub.peer.connected","federation",json!({"peer":link.peer.name,"resync":true}))).await.is_err(){client.close();return;}
                },
                event=events.recv()=>match event {
                    Ok(event) if event.topic==EVENTS_MISSED=>{resync.get_or_insert_with(||next_resync(resynced));},
                    Ok(event)=>{
                        let event=link.shown.forward(&link.peer.name,&event).or_else(||forward_event(&link.peer.name,event));
                        if let Some(event)=event && hub.publish_wait(event).await.is_err(){client.close();return;}
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{
                        resync.get_or_insert_with(||next_resync(resynced));
                        for event in link.shown.desynced(&link.peer.name){if hub.publish_wait(event).await.is_err(){client.close();return;}}
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed)=>break client.disconnect_reason().unwrap_or(DisconnectReason::TransportLost),
                },
                _=heartbeat.tick()=>{
                    note_heard(&mut link.state.lock().unwrap());
                    shown::sweep(&link,&client);
                },
            }
        };
        if reason.is_power_paused() {
            if !pause(&hub, &link).await {
                return;
            }
            client.close();
            continue;
        }
        if reason == DisconnectReason::Silent {
            eprintln!("federation: dropped the link to {who}: {reason}");
        }
        let last_seen = {
            let mut state = link.state.lock().unwrap();
            note_heard(&mut state);
            state.client = None;
            state.info.connected = false;
            chrono::DateTime::from_timestamp_millis(state.info.last_seen)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        client.close();
        client.disconnected().await;
        if hub
            .publish_wait(Event::new(
                "hub.peer.disconnected",
                "federation",
                json!({"peer":link.peer.name,"lastSeen":last_seen}),
            ))
            .await
            .is_err()
        {
            return;
        }
        tokio::time::sleep(backoff).await;
    }
}
/// Registration is internal; the public entry point independently checks actual
/// owner provenance rather than treating a scoped operator as wake authority.
pub(crate) fn install_resume(registrar: &mut crate::Registrar, routes: Routes) {
    registrar.handler(methods::FEDERATION_RESUME_PEER, move |caller, params| {
        let routes = routes.clone();
        async move {
            if !caller.authenticated_host
                || !caller.trusted
                || caller.federated
                || caller.scope != "operator"
            {
                bail!("resuming a paused federation link requires the server owner");
            }
            let peer = params["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("federation.resumePeer requires name"))?;
            Ok(json!({"ok":true,"resumed":routes.resume_peer(peer)?}))
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peer_names_are_short_keys() {
        let peer = |name: String| Peer {
            name,
            url: "ws://box/bus".into(),
            ..Default::default()
        };
        assert!(peer("a".repeat(MAX_PEER_NAME)).validate().is_ok());
        assert!(peer("a".repeat(MAX_PEER_NAME + 1)).validate().is_err());
        assert!(peer("a b".into()).validate().is_err());
    }
    #[test]
    fn forwarding_is_one_hop_and_excludes_remote_control_topics() {
        let event = Event::new("sessions.updated", "brain", json!({"cwd":"/remote/path"}));
        let forwarded = forward_event("worker", event.clone()).unwrap();
        assert_eq!(forwarded.data, event.data);
        assert_eq!(forwarded.hub, "worker");
        assert!(forwarded.id.is_empty());
        assert!(forward_event("other", forwarded).is_none());
        assert!(forward_event("worker", Event::new("layout.changed", "hub", json!({}))).is_none());
        // The forwarded set is pinned: a topic joins it only on purpose.
        assert_eq!(
            FORWARD_TOPICS,
            [
                "sessions.*",
                "agent.dispatch.*",
                "workflow.*",
                "hosts.*",
                "queue.*"
            ]
        );
        for topic in ["hosts.resources", "queue.changed"] {
            let forwarded = forward_event("worker", Event::new(topic, "queue", json!({}))).unwrap();
            assert_eq!(
                forwarded.hub, "worker",
                "{topic} carries the configured peer name"
            );
        }
        for topic in [
            "sessions.conversation.a",
            EVENTS_MISSED,
            "hub.peer.connected",
            "jobs.changed",
            "notifications.posted",
            "config.changed",
        ] {
            assert!(forward_event("worker", Event::new(topic, "hub", json!({}))).is_none());
        }
    }
    #[test]
    fn peer_marker_cannot_be_shadowed_by_existing_query_or_fragment() {
        let peer = Peer {
            name: "worker".into(),
            url: "ws://localhost/bus?peer=0&x=1#fragment".into(),
            ..Peer::default()
        };
        let parsed = url::Url::parse(&peer.link_url().unwrap()).unwrap();
        assert_eq!(
            parsed
                .query_pairs()
                .filter(|(key, _)| key == "peer")
                .collect::<Vec<_>>(),
            vec![("peer".into(), "1".into())]
        );
        assert_eq!(forwarding_budget("launch.spawn"), Duration::from_secs(355));
        assert_eq!(
            forwarding_budget("launch.handoffAgentBrief"),
            Duration::from_secs(175)
        );
        assert_eq!(
            forwarding_budget("launch.handoffSummaryBrief"),
            Duration::from_secs(145)
        );
        assert_eq!(
            forwarding_budget("sessions.snapshots"),
            Duration::from_secs(25)
        );
        // A Peer's send never starts this hub's Lookout conversation.
        assert_eq!(
            forwarding_budget("sessions.sendMessage"),
            Duration::from_secs(25)
        );
    }

    #[tokio::test]
    async fn replacement_preserves_unchanged_link_and_retires_only_changed_or_removed_peers() {
        let hub = crate::Hub::start(crate::Options::default()).unwrap();
        hub.ready().await.unwrap();
        let a = Peer {
            name: "a".into(),
            url: "ws://127.0.0.1:1/bus".into(),
            token: "credential".into(),
            dispatch: false,
        };
        let b = Peer {
            name: "b".into(),
            url: "ws://127.0.0.1:2/bus".into(),
            ..Peer::default()
        };
        let mut manager = Manager::start(hub.handle(), vec![a.clone()]).unwrap();
        let original = manager.routes.links.lock().unwrap()[0].clone();
        manager.replace(vec![a.clone(), b.clone()]).unwrap();
        assert!(Arc::ptr_eq(
            &original,
            &manager.routes.links.lock().unwrap()[0]
        ));
        let removed = manager.routes.links.lock().unwrap()[1].clone();
        assert!(manager.replace(vec![a.clone(), a.clone()]).is_err());
        assert_eq!(manager.peers().len(), 2);
        assert!(!original.state.lock().unwrap().stopped);
        let mut rotated = a;
        rotated.token = "rotated".into();
        rotated.dispatch = true;
        manager.replace(vec![rotated]).unwrap();
        assert!(!Arc::ptr_eq(
            &original,
            &manager.routes.links.lock().unwrap()[0]
        ));
        assert!(original.state.lock().unwrap().stopped);
        assert!(removed.state.lock().unwrap().stopped);
        assert_eq!(manager.peers().len(), 1);
        assert!(manager.dispatch_enabled("a"));
        assert!(!manager.dispatch_enabled("b"));
        manager.shutdown().await;
        hub.shutdown().unwrap();
    }
}

#[cfg(test)]
mod pause_tests {
    use super::*;
    use crate::{
        Hub, Options,
        auth::{self, Scope},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    async fn paused(client: &Client) -> Value {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let peers = client.call("federation.peers", json!({})).await.unwrap();
                if peers[0]["powerPaused"] == true {
                    return peers;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }
    #[tokio::test]
    async fn two_hubs_pause_without_redial_and_only_owner_resumes_without_replaying_mutation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut options = Options::default()
            .handler("fixture.mutate", move |_, _| {
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    std::future::pending::<Result<Value>>().await
                }
            })
            .handler("config.get", |_, _| async { Ok(json!({"ready":true})) });
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.token = "peer-owner".into();
        let remote = Hub::start(options).unwrap();
        let address = remote.ready().await.unwrap().unwrap();
        let root = tempfile::tempdir().unwrap();
        let tokens = root.path().join("tokens.json");
        let operator = auth::mint(&tokens, Scope::Operator, "scoped-operator").unwrap();
        let mut options = Options::default();
        options.scoped_tokens = Some(tokens);
        options.federation_peers = vec![Peer {
            name: "worker".into(),
            url: format!("ws://{address}/bus"),
            token: "peer-owner".into(),
            dispatch: false,
        }];
        let local = Hub::start(options).unwrap();
        local.ready().await.unwrap();
        let owner = Client::connect(&local.handle()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if owner.call("federation.peers", json!({})).await.unwrap()[0]["connected"] == true
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let caller = owner.clone();
        let pending = tokio::spawn(async move {
            caller
                .call("hub:worker/fixture.mutate", json!({"once":true}))
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        remote.handle().disconnect_for_machine_stop().await.unwrap();
        assert!(
            pending
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("unknown")
        );
        paused(&owner).await;
        tokio::time::sleep(Duration::from_millis(850)).await;
        assert!(
            remote
                .handle()
                .quiescence_clients()
                .await
                .unwrap()
                .iter()
                .all(|c| c.internal || c.provider || c.plugin),
            "timer reconnected and could wake stopped machine"
        );
        assert!(
            owner
                .call("hub:worker/config.get", json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("paused")
        );
        let scoped = Client::from_connection(
            local
                .handle()
                .connect_authenticated(operator.token, false)
                .await
                .unwrap(),
        );
        assert!(
            scoped
                .call("federation.resumePeer", json!({"name":"worker"}))
                .await
                .is_err()
        );
        assert_eq!(
            owner
                .call("federation.resumePeer", json!({"name":"worker"}))
                .await
                .unwrap()["resumed"],
            true
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if owner.call("hub:worker/config.get", json!({})).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a pending mutation was replayed"
        );
        assert!(
            owner.call("federation.peers", json!({})).await.unwrap()[0]
                .get("powerPaused")
                .is_none()
        );
        owner.close();
        scoped.close();
        local.shutdown().unwrap();
        remote.shutdown().unwrap();
    }
    #[tokio::test]
    async fn prehello_pause_survives_unchanged_peer_reload_until_explicit_resume() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{Message, protocol::CloseFrame};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let dials = Arc::new(AtomicUsize::new(0));
        let count = dials.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                socket
                    .send(Message::Close(Some(CloseFrame {
                        code: 4001.into(),
                        reason: "machine stopping".into(),
                    })))
                    .await
                    .unwrap();
                let _ = socket.next().await;
            }
        });
        let local = Hub::start(Options::default()).unwrap();
        local.ready().await.unwrap();
        let peer = Peer {
            name: "sleeping".into(),
            url: format!("ws://{address}"),
            token: "fixture".into(),
            dispatch: false,
        };
        let mut manager = Manager::start(local.handle(), vec![peer.clone()]).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !manager.peers()[0].power_paused {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        manager.replace(vec![peer.clone()]).unwrap();
        let mut edited = peer;
        edited.dispatch = true;
        edited.token = "rotated-owner-token".into();
        manager.replace(vec![edited]).unwrap();
        tokio::time::sleep(Duration::from_millis(850)).await;
        assert_eq!(dials.load(Ordering::SeqCst), 1);
        assert!(manager.routes().resume_peer("sleeping").unwrap());
        tokio::time::timeout(Duration::from_secs(3), async {
            while dials.load(Ordering::SeqCst) < 2 || !manager.peers()[0].power_paused {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(dials.load(Ordering::SeqCst), 2);
        manager.shutdown().await;
        server.abort();
        local.shutdown().unwrap();
    }
}

#[cfg(test)]
mod link_tests;
