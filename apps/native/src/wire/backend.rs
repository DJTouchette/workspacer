//! Shared native backend boundary. Hub projections and launch setup stay intact;
//! an owned local engine can execute session controls through in-process channels.
use crate::kernel::{Provider, methods};
use crate::{
    controller::Action,
    launch::CatalogKey,
    wire::bus::{Client, Config, Event},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

/// How long [`Backend::call`] waits for an answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(90);

/// How long [`Backend::call`] waits for a call the hub allows as long as a
/// launch (420 s), with a little over for the answer to arrive.
/// `lookout.open` is a launch, and the user's message to the assistant
/// may first start its fresh conversation (or wait for one being started):
/// given up on sooner, that still finishes, but the app says "outcome
/// unknown" and never learns where the message went. Every other send is
/// answered by the hub within its usual 30 s.
const LAUNCH_ANSWER_WITHIN: Duration = Duration::from_secs(425);

/// A change to a ticket: the hub gives it 150 s (it asks the tracker what the
/// change takes, sends it once and waits to hear). Given up on sooner, what
/// came of it would be lost.
const TICKET_ANSWER_WITHIN: Duration = Duration::from_secs(155);

/// A commit runs the repository's hooks (the hub gives it 600 s).
const COMMIT_ANSWER_WITHIN: Duration = Duration::from_secs(605);
/// A push or a pull, with its hooks (300 s).
const TRANSFER_ANSWER_WITHIN: Duration = Duration::from_secs(305);
/// `git.fetch`: the remote may be slow to answer (60 s).
const FETCH_ANSWER_WITHIN: Duration = Duration::from_secs(65);
/// `pr.create`: it may publish the branch and then asks the provider (420 s).
const CREATE_ANSWER_WITHIN: Duration = Duration::from_secs(425);
/// `pr.draft`: the model may be asked to write it (90 s).
const DRAFT_ANSWER_WITHIN: Duration = Duration::from_secs(95);

/// `pr.diff`: many pages from the provider (120 s).
const DIFF_ANSWER_WITHIN: Duration = Duration::from_secs(125);

/// A session's move and its check: two machines look at their folders, each
/// over the link (the hub gives them 120 s).
const MOVE_ANSWER_WITHIN: Duration = Duration::from_secs(125);

/// How long the Hosts page waits for one peer's graphs.
const PEER_HISTORY_WITHIN: Duration = Duration::from_secs(3);

fn answer_within(method: &str) -> Duration {
    match method {
        methods::GIT_COMMIT => COMMIT_ANSWER_WITHIN,
        methods::GIT_PUSH | methods::GIT_PULL | methods::GIT_UPDATE_DEFAULT => {
            TRANSFER_ANSWER_WITHIN
        }
        methods::GIT_FETCH => FETCH_ANSWER_WITHIN,
        methods::PR_CREATE => CREATE_ANSWER_WITHIN,
        methods::PR_DRAFT => DRAFT_ANSWER_WITHIN,
        methods::PR_DIFF => DIFF_ANSWER_WITHIN,
        methods::TICKETS_COMMENT
        | methods::TICKETS_TRANSITION
        | methods::TICKETS_CREATE
        | methods::TICKETS_APPROVE_PROPOSAL
        | methods::TICKETS_EDIT_PROPOSAL => TICKET_ANSWER_WITHIN,
        // A worktree's setup commands may run (300 s) after its checkout.
        methods::SESSIONS_SEND_MESSAGE
        | methods::SESSIONS_END_AND_RESUME
        | methods::LOOKOUT_OPEN
        | methods::LAUNCH_CONTINUE_OUTSIDE
        | methods::WORKTREES_RESTORE => LAUNCH_ANSWER_WITHIN,
        methods::SESSIONS_MOVE | methods::SESSIONS_MOVE_CHECK => MOVE_ANSWER_WITHIN,
        _ => ANSWER_WITHIN,
    }
}

#[derive(Clone)]
pub struct Backend {
    hub: HubClient,
    project_writes: Arc<tokio::sync::Mutex<u64>>,
    /// The hub is this app's own (in process) or answers on loopback: its
    /// host's files and programs may be this machine's. See [`Self::on_this_machine`].
    loopback: bool,
    door: Door,
}

/// How to connect to the same hub again.
#[derive(Clone)]
enum Door {
    Remote(Box<Config>),
    #[cfg(feature = "rust-hub")]
    Embedded(workspacer_hub::Handle),
}

/// One project transaction lock and snapshot revision per hub in this process.
/// Every window shares the host's controller, but a second controller (another host or fixture)
/// on the same bus URL must still queue behind the first: each write replaces
/// `config.projects` wholesale, so two overlapping read-patch-save rounds
/// would silently drop one change. Weak entries free a lock with its last
/// backend. Other processes are outside this lock (see `crate::workspace::projects`).
static PROJECT_WRITES: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<u64>>>>> =
    LazyLock::new(Default::default);

fn project_writes_for(url: &str) -> Arc<tokio::sync::Mutex<u64>> {
    let key = url::Url::parse(url).map_or_else(|_| url.to_owned(), |u| u.to_string());
    let mut locks = PROJECT_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(0));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// A random secret in a file only this process created, removed on drop. A
/// hub that returns it from `fs.read` reads this machine's files as this
/// user; a hub elsewhere can neither see the file nor guess its name or
/// contents.
struct IdentityProbe {
    path: std::path::PathBuf,
    nonce: String,
}

impl IdentityProbe {
    fn create() -> std::io::Result<Self> {
        use std::io::Write;
        let mut bytes = [0u8; 40];
        getrandom::getrandom(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let (name, nonce) = hex.split_at(16);
        let path = std::env::temp_dir().join(format!("wks-hub-identity-{name}"));
        let mut options = std::fs::OpenOptions::new();
        // `create_new` refuses an existing file or link at that name.
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let probe = Self {
            path,
            nonce: nonce.to_owned(),
        };
        file.write_all(probe.nonce.as_bytes())?;
        Ok(probe)
    }

    fn answered(&self, reply: &Value) -> bool {
        reply.get("ok") != Some(&Value::Bool(false))
            && reply["contents"].as_str() == Some(self.nonce.as_str())
    }
}

impl Drop for IdentityProbe {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Time an in-process hub call for `logs/perf.jsonl`, as the remote client
/// times its own ([`Client::call_with_timeout`]): the shipping app embeds its
/// hub, and its calls were otherwise never measured.
#[cfg_attr(not(feature = "rust-hub"), allow(dead_code))]
async fn timed<T>(method: &str, call: impl Future<Output = Result<T>>) -> Result<T> {
    let started = std::time::Instant::now();
    let result = call.await;
    crate::shell::perf::hub_call(method, started.elapsed(), result.is_ok());
    result
}

#[derive(Clone)]
enum HubClient {
    Remote(Client),
    #[cfg(feature = "rust-hub")]
    Embedded(EmbeddedClient),
}

/// The in-process hub client every clone of a [`Backend`] shares. The hub may
/// close one connection and stay up; the next one takes its place here.
#[cfg(feature = "rust-hub")]
#[derive(Clone)]
struct EmbeddedClient(Arc<std::sync::RwLock<workspacer_hub::client::Client>>);

#[cfg(feature = "rust-hub")]
impl EmbeddedClient {
    fn current(&self) -> workspacer_hub::client::Client {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn replace(&self, client: workspacer_hub::client::Client) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = client;
    }
}

impl HubClient {
    /// Every call passes [`crate::topology::federation::route`]: one naming a
    /// linked machine's session, or a folder or file there, goes to
    /// `hub:<peer>/<method>` with the id or path that machine knows, and its
    /// reply names them the way this client does. One the peer cannot take is
    /// refused before it is sent.
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.send(method, params, None).await
    }
    async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.send(method, params, Some(timeout)).await
    }
    async fn send(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value> {
        let mut routed = crate::topology::federation::route(method, params)?;
        let params = std::mem::take(&mut routed.params);
        let sent = match (self, timeout) {
            (Self::Remote(client), Some(timeout)) => {
                client
                    .call_with_timeout(&routed.method, params, timeout)
                    .await
            }
            (Self::Remote(client), None) => client.call(&routed.method, params).await,
            #[cfg(feature = "rust-hub")]
            (Self::Embedded(client), Some(timeout)) => {
                let client = client.current();
                timed(
                    &routed.method,
                    client.call_with_timeout(&routed.method, params, timeout),
                )
                .await
            }
            #[cfg(feature = "rust-hub")]
            (Self::Embedded(client), None) => {
                let client = client.current();
                timed(&routed.method, client.call(&routed.method, params)).await
            }
        };
        match sent {
            Ok(reply) => Ok(routed.answered(reply)),
            Err(error) => Err(routed.failed(error)),
        }
    }
    async fn topics(&self, topics: BTreeSet<String>) -> Result<()> {
        match self {
            Self::Remote(client) => client.topics(topics).await,
            #[cfg(feature = "rust-hub")]
            Self::Embedded(client) => client.current().topics(topics).await,
        }
    }
}

impl Backend {
    /// The methods this connection may call, as the hub's hello said; `None`
    /// for the in-process backend (this app owns it) and hubs that do not say.
    pub fn methods(&self) -> Option<Vec<String>> {
        match &self.hub {
            HubClient::Remote(client) => client.methods(),
            #[cfg(feature = "rust-hub")]
            HubClient::Embedded(_) => None,
        }
    }
    /// Whether the hub's host is this machine, so a path the hub reports can
    /// be checked and run here: always for the in-process hub; for a loopback
    /// hub only when it reads back a secret this process just wrote
    /// ([`IdentityProbe`]). A loopback port can be forwarded to another
    /// machine (`ssh -L`), and one laid out like this one would pass any
    /// check of paths that merely exist.
    pub async fn on_this_machine(&self) -> bool {
        match &self.hub {
            #[cfg(feature = "rust-hub")]
            HubClient::Embedded(_) => true,
            HubClient::Remote(_) if !self.loopback => false,
            HubClient::Remote(_) => {
                let Ok(probe) = IdentityProbe::create() else {
                    return false;
                };
                self.hub
                    .call_with_timeout(
                        methods::FS_READ,
                        json!({"path": probe.path}),
                        Duration::from_secs(10),
                    )
                    .await
                    .is_ok_and(|reply| probe.answered(&reply))
            }
        }
    }
    /// The hub sleeps when nothing is attached (its hello said server mode).
    pub fn sleeps_when_idle(&self) -> bool {
        match &self.hub {
            HubClient::Remote(client) => client.sleeps_when_idle(),
            #[cfg(feature = "rust-hub")]
            HubClient::Embedded(_) => false,
        }
    }
    /// Close (`true`) or reopen (`false`) a remote hub's connection, so a
    /// sleep-on-idle host can sleep while nobody is using this app.
    pub fn set_detached(&self, detached: bool) {
        if let HubClient::Remote(client) = &self.hub {
            client.set_detached(detached);
        }
    }
    pub fn can_resume_power_pause(&self) -> bool {
        matches!(&self.hub, HubClient::Remote(_))
    }
    pub fn resume_power_pause(&self) -> Result<()> {
        match &self.hub {
            HubClient::Remote(client) => client.resume_power_pause(),
            #[cfg(feature = "rust-hub")]
            HubClient::Embedded(_) => anyhow::bail!(
                "Local connection is paused; restart it through its owning host when ready"
            ),
        }
    }
    /// `app.diagnose`: the raw reply, `{ok:false}` included, so the
    /// caller can say which harness and model failed. The hub allows 120 s.
    pub async fn diagnose(&self, params: Value) -> Result<Value> {
        self.hub
            .call_with_timeout(methods::APP_DIAGNOSE, params, Duration::from_secs(125))
            .await
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let value = self
            .hub
            .call_with_timeout(method, params, answer_within(method))
            .await?;
        if value.get("ok") == Some(&Value::Bool(false)) {
            let why = value["error"].as_str().unwrap_or("Request was refused");
            return Err(crate::wire::bus::Refused(why.to_owned()).into());
        }
        Ok(value)
    }
    // ---- host work queue (docs/host-work-queue.md) ----------------------

    /// This hub's resource sample, gate and last ten minutes
    /// (`hosts.resources`).
    pub async fn host_resources(&self) -> Result<Value> {
        self.call(methods::HOSTS_RESOURCES, json!({"history": true}))
            .await
    }
    /// The same from each connected peer in a `queue.targets` answer, asked
    /// together. One that fails or takes too long is left out: the page
    /// still has its sample, and loses only its graph.
    async fn peer_resources(&self, targets: &Value) -> Value {
        let peers = targets["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["local"] != true && t["connected"] == true)
            .filter_map(|t| t["host"].as_str())
            .filter(|name| crate::topology::federation::peer_name(name));
        let reads = peers.map(|peer| async move {
            let method = format!("hub:{peer}/{}", methods::HOSTS_RESOURCES);
            let read = tokio::time::timeout(
                PEER_HISTORY_WITHIN,
                self.call(&method, json!({"history": true})),
            );
            Some((peer.to_owned(), read.await.ok()?.ok()?))
        });
        Value::Object(
            futures_util::future::join_all(reads)
                .await
                .into_iter()
                .flatten()
                .collect(),
        )
    }
    /// This hub's queue, and each peer's when `include_peers` (`queue.list`).
    pub async fn queue_list(&self, include_peers: bool) -> Result<Value> {
        self.call(methods::QUEUE_LIST, json!({"includePeers": include_peers}))
            .await
    }
    /// Where a spawn could run, scored (`queue.targets`); with `cwd`, each
    /// target also resolves that local folder to its own path.
    pub async fn queue_targets(&self, provider: Option<&str>, cwd: Option<&str>) -> Result<Value> {
        let mut params = json!({"kind": "spawn"});
        if let Some(provider) = provider.filter(|p| !p.is_empty()) {
            params["provider"] = json!(provider);
        }
        if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
            params["cwd"] = json!(cwd);
        }
        self.call(methods::QUEUE_TARGETS, params).await
    }
    // ---- project links (docs/host-work-queue.md, "Project links") -------

    /// The saved links (`projectLinks.list`).
    pub async fn project_links(&self) -> Result<Value> {
        self.call(methods::PROJECT_LINKS_LIST, json!({})).await
    }
    /// Every local project against every peer (`projectLinks.matrix`).
    pub async fn project_link_matrix(&self) -> Result<Value> {
        self.call(methods::PROJECT_LINKS_MATRIX, json!({})).await
    }
    /// Use `peer_path` on `peer` for `local_path` (owner only).
    pub async fn project_set_link(
        &self,
        local_path: &str,
        peer: &str,
        peer_path: &str,
    ) -> Result<Value> {
        self.call(
            methods::PROJECT_LINKS_SET,
            json!({"localPath": local_path, "peer": peer, "peerPath": peer_path}),
        )
        .await
    }
    /// Forget the link for (`local_path`, `peer`) (owner only).
    pub async fn project_remove_link(&self, local_path: &str, peer: &str) -> Result<Value> {
        self.call(
            methods::PROJECT_LINKS_REMOVE,
            json!({"localPath": local_path, "peer": peer}),
        )
        .await
    }
    /// The Hosts → Projects section's read: `{matrix, links}`, each the
    /// method's result or `{"error": "..."}` (an older hub has neither).
    pub async fn project_links_snapshot(&self) -> Value {
        let (matrix, links) = tokio::join!(self.project_link_matrix(), self.project_links());
        let part = |result: Result<Value>| {
            result.unwrap_or_else(|error| json!({"error": error.to_string()}))
        };
        json!({"matrix": part(matrix), "links": part(links)})
    }
    /// Enqueue an item here, on a peer, or wherever fits (`queue.submit`).
    pub async fn queue_submit(&self, params: Value) -> Result<Value> {
        self.call(methods::QUEUE_SUBMIT, params).await
    }
    /// Cancel a queued item on `host` (`local` or a peer).
    pub async fn queue_cancel(&self, id: &str, host: &str) -> Result<Value> {
        let mut params = json!({"id": id});
        if !host.is_empty() && host != crate::topology::hosts::LOCAL {
            params["host"] = json!(host);
        }
        self.call(methods::QUEUE_CANCEL, params).await
    }
    /// The effective `queue.*` limits (`queue.config`).
    pub async fn queue_config(&self) -> Result<Value> {
        self.call(methods::QUEUE_CONFIG, json!({})).await
    }
    /// Change some limits; answers the effective config (`queue.setConfig`).
    pub async fn queue_set_config(&self, patch: Value) -> Result<Value> {
        self.call(methods::QUEUE_SET_CONFIG, patch).await
    }
    /// Everything the Hosts view shows, read together; each part is the
    /// method's result or `{"error": "..."}`, so one failing (or missing on
    /// an older hub) does not hide the rest. See `hosts::Snapshot`.
    pub async fn hosts_snapshot(&self) -> Value {
        let (resources, list, (targets, peers), config) = tokio::join!(
            self.host_resources(),
            self.queue_list(true),
            async {
                let targets = self.queue_targets(None, None).await;
                let peers = match &targets {
                    Ok(targets) => self.peer_resources(targets).await,
                    Err(_) => json!({}),
                };
                (targets, peers)
            },
            self.queue_config(),
        );
        let part = |result: Result<Value>| {
            result.unwrap_or_else(|error| json!({"error": error.to_string()}))
        };
        json!({
            "resources": part(resources),
            "list": part(list),
            "targets": part(targets),
            "config": part(config),
            "peers": peers,
        })
    }
    /// Serializes one complete project transaction (fresh `config.get`,
    /// patch, `config.save`, readback) against every other on this hub. FIFO,
    /// shared with registry reads. The guarded counter orders snapshots by
    /// transaction completion, independently of request-start numbers. Waiting
    /// happens on the backend runtime, never the UI thread; a dropped job
    /// releases its turn.
    pub async fn project_write(&self) -> tokio::sync::OwnedMutexGuard<u64> {
        self.project_writes.clone().lock_owned().await
    }
    pub fn connect(config: Config) -> (Self, async_channel::Receiver<Event>) {
        let project_writes = project_writes_for(&config.url);
        let loopback = url::Url::parse(&config.url).is_ok_and(|url| match url.host() {
            Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        });
        let door = Door::Remote(Box::new(config.clone()));
        let (hub, events) = Client::start(config);
        (
            Self {
                hub: HubClient::Remote(hub),
                project_writes,
                loopback,
                door,
            },
            events,
        )
    }

    /// Another connection to the same hub, with events of its own. Project
    /// changes on either wait for each other.
    pub async fn another(&self) -> Result<(Self, async_channel::Receiver<Event>)> {
        let (mut backend, events) = match &self.door {
            Door::Remote(config) => Self::connect((**config).clone()),
            #[cfg(feature = "rust-hub")]
            Door::Embedded(handle) => Self::in_process(handle).await?,
        };
        backend.project_writes = self.project_writes.clone();
        Ok((backend, events))
    }

    #[cfg(feature = "rust-hub")]
    pub async fn in_process(
        handle: &workspacer_hub::Handle,
    ) -> Result<(Self, async_channel::Receiver<Event>)> {
        let client = workspacer_hub::client::Client::connect(handle).await?;
        let (sender, events) = async_channel::bounded(256);
        sender.send(Event::Connected).await?;
        let shared = EmbeddedClient(Arc::new(std::sync::RwLock::new(client.clone())));
        tokio::spawn(forward_embedded(
            handle.clone(),
            client,
            shared.clone(),
            sender,
        ));
        Ok((
            Self {
                hub: HubClient::Embedded(shared),
                // The first of an owned hub; [`Self::another`] shares it.
                project_writes: Default::default(),
                loopback: true,
                door: Door::Embedded(handle.clone()),
            },
            events,
        ))
    }

    /// Account usage windows for every provider; see [`crate::usage::accounts`].
    pub async fn usage_report(&self) -> Result<Value> {
        self.hub.call(methods::USAGE_REPORT, json!({})).await
    }

    /// The same report, after the hub has re-read every account now. A hub
    /// that predates `usage.refresh`, or a connection not allowed to call it,
    /// answers with its current report instead.
    pub async fn usage_refresh(&self) -> Result<Value> {
        match self
            .hub
            .call_with_timeout(methods::USAGE_REFRESH, json!({}), Duration::from_secs(35))
            .await
        {
            Ok(report) if report["providers"].is_array() => Ok(report),
            _ => self.usage_report().await,
        }
    }

    pub async fn snapshots(&self) -> Result<Value> {
        self.hub.call(methods::SESSIONS_SNAPSHOTS, json!({})).await
    }

    /// One session's row by id, including one the fleet list no longer shows.
    pub async fn snapshot(&self, id: &str) -> Result<Value> {
        self.hub
            .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId": id}))
            .await
    }

    /// The newest `limit` items, or everything retained when `None`.
    pub async fn conversation(&self, id: &str, limit: Option<usize>, clip: bool) -> Result<Value> {
        let mut params = json!({"sessionId":id});
        if let Some(limit) = limit {
            params["limit"] = json!(limit);
        }
        self.hub
            .call(methods::SESSIONS_CONVERSATION, clipped(params, clip))
            .await
    }

    /// [`Self::conversation`], also asking whether the provider's own
    /// transcript holds the message sent with `uuid` (`message_recorded` in
    /// the reply; a hub or daemon that cannot say leaves it out).
    pub async fn message_read(&self, id: &str, limit: usize, uuid: Option<&str>) -> Result<Value> {
        let mut params = json!({"sessionId":id,"limit":limit});
        if let Some(uuid) = uuid {
            params["messageUuid"] = json!(uuid);
        }
        self.hub.call(methods::SESSIONS_CONVERSATION, params).await
    }

    /// The items updated after sequence `since` (the newest `limit` of
    /// them): a poll where no push feed exists. Coalesced fragments advance
    /// their item's sequence, so the newest item held comes back grown.
    pub async fn conversation_since(
        &self,
        id: &str,
        since: u64,
        limit: usize,
        clip: bool,
    ) -> Result<Value> {
        self.hub
            .call(
                methods::SESSIONS_CONVERSATION,
                clipped(json!({"sessionId":id,"sinceSeq":since,"limit":limit}), clip),
            )
            .await
    }

    /// The `limit` items just older than sequence `before` (the first item of
    /// the window held). A hub or daemon that knows the cursor echoes it as
    /// `before`; one that does not answers with its newest page.
    pub async fn conversation_before(
        &self,
        id: &str,
        before: u64,
        limit: usize,
        clip: bool,
    ) -> Result<Value> {
        self.hub
            .call(
                methods::SESSIONS_CONVERSATION,
                clipped(
                    json!({"sessionId":id,"beforeSeq":before,"limit":limit}),
                    clip,
                ),
            )
            .await
    }

    pub async fn models(&self, key: &CatalogKey) -> Result<Value> {
        // Claude's catalog is the hub's alias object; any other provider's
        // is its Provider CLI's model rows for `cwd`.
        let params = if key.provider.is_claude() {
            match key.agent.as_str() {
                "" => json!({}),
                profile => json!({"profileId": profile}),
            }
        } else {
            let mut params = json!({"provider":key.provider,"cwd":key.cwd,
                "useHomeDirectory": matches!(key.provider, Provider::Codex | Provider::Antigravity | Provider::Acp) && key.cwd.is_empty()});
            // Which configured agent: the hub runs its command, never ours.
            if key.provider == Provider::Acp {
                params["acpAgent"] = json!(key.agent);
            }
            params
        };
        self.hub
            .call_with_timeout(methods::LAUNCH_MODELS, params, Duration::from_secs(60))
            .await
    }

    /// Start the configured agent `id` now and read what it offers. The hub
    /// gives it 45 seconds to start, as it gives a session.
    pub async fn test_acp_agent(&self, id: &str) -> Result<Value> {
        let params = json!({"provider": Provider::Acp, "acpAgent": id, "cwd": "",
            "useHomeDirectory": true, "test": true});
        self.hub
            .call_with_timeout(methods::LAUNCH_MODELS, params, Duration::from_secs(85))
            .await
    }

    /// Ask the owning hub for a handoff brief. The agent tier waits up to
    /// 150 s for the source's own brief, so this outlives the usual budget
    /// (the hub's own forwarding budget for it is 180 s); the summary tier
    /// gives its model 100 s inside a 150 s hub budget. A refusal is an
    /// `ok:false` reply, read by [`crate::launch::handoff::written`], not an error.
    pub async fn handoff_brief(
        &self,
        id: &str,
        brief: crate::launch::handoff::Brief,
    ) -> Result<Value> {
        let wait = match brief {
            crate::launch::handoff::Brief::Agent => 180,
            crate::launch::handoff::Brief::Summary => 150,
            crate::launch::handoff::Brief::Mechanical => 90,
        };
        self.hub
            .call_with_timeout(
                brief.method(),
                json!({"sessionId":id}),
                Duration::from_secs(wait),
            )
            .await
    }

    /// The brief of a provider switch whose source is still running: written,
    /// then the source's agent ended and seen to be gone, then written again
    /// to take in what it did meanwhile. Two agents never work in one folder,
    /// and a source whose brief cannot be written is not ended. The reply
    /// says `sourceEnded`.
    pub async fn handoff_brief_ending_source(
        &self,
        id: &str,
        brief: crate::launch::handoff::Brief,
    ) -> Result<Value> {
        let first = self.handoff_brief(id, brief).await?;
        if crate::launch::handoff::written(&first, brief).is_err() {
            return Ok(first);
        }
        self.end_and_wait(id).await?;
        // An ended session may no longer have its conversation at hand.
        let mut reply = match self.handoff_brief(id, brief).await {
            Ok(last) if crate::launch::handoff::written(&last, brief).is_ok() => last,
            _ => first,
        };
        reply["sourceEnded"] = json!(true);
        Ok(reply)
    }

    /// End a session's agent and wait until the hub says it is over.
    async fn end_and_wait(&self, id: &str) -> Result<()> {
        self.call(
            methods::SESSIONS_SIGNAL,
            json!({"sessionId":id,"signal":"SIGTERM"}),
        )
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "the running agent could not be stopped ({error}); no new one was started"
            )
        })?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            match self
                .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId":id}))
                .await
            {
                Ok(row) if row["mode"] == "stopped" || row["status"] == "ended" => return Ok(()),
                Err(error) if error.to_string().contains("session not found") => return Ok(()),
                _ => {}
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the running agent was told to stop but has not ended; no new one was started"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `pr.create`: it may publish the branch and then wait on the provider,
    /// so it gets longer than a plain call. Refusals are errors.
    pub async fn create_pull_request(&self, params: Value) -> Result<Value> {
        let value = self
            .hub
            .call_with_timeout(methods::PR_CREATE, params, CREATE_ANSWER_WITHIN)
            .await?;
        anyhow::ensure!(
            value.get("ok") != Some(&Value::Bool(false)),
            "{}",
            value["error"]
                .as_str()
                .unwrap_or("The pull request was not opened")
        );
        Ok(value)
    }

    /// `pr.submitReview`, `pr.merge` and `pr.markReady`: sent once and never
    /// again. When no answer came back it may be done, so that is an answer of its own
    /// (`{status: "uncertain"}`) and not a failure to try again. The hub
    /// allows 180 s for a review, and 120 s for the others.
    pub async fn send_as_user(&self, method: &str, params: Value) -> Result<Value> {
        let sent = self
            .hub
            .call_with_timeout(method, params, Duration::from_secs(190))
            .await;
        match sent {
            Err(error) if crate::workspace::pr_review::may_have_arrived(&error.to_string()) => {
                Ok(json!({"status": "uncertain", "message": error.to_string()}))
            }
            sent => sent,
        }
    }

    pub async fn spawn(&self, params: Value) -> Result<Value> {
        // Never bypass facade injection, worktrees, skills, or owner registration.
        self.hub
            .call_with_timeout(methods::LAUNCH_SPAWN, params, Duration::from_secs(360))
            .await
    }

    pub async fn topics(&self, topics: BTreeSet<String>) -> Result<()> {
        self.hub.topics(topics).await
    }

    /// `message_uuid`: this client's own id for a sent message.
    pub async fn action(
        &self,
        id: &str,
        action: &Action,
        message_uuid: Option<&str>,
    ) -> Result<Value> {
        let (method, mut params) = action.wire(id);
        if let Some(uuid) = message_uuid {
            params["messageUuid"] = json!(uuid);
        }
        let mut reply = self.call(method, params).await?;
        // Model then effort: the effort call only follows an accepted model
        // change, and its refusal is reported without hiding that the model
        // change went through.
        if let Action::SetModel {
            effort: Some(effort),
            ..
        } = action
            && reply["ok"] != false
        {
            let (method, params) = Action::SetEffort(effort.clone()).wire(id);
            let effort_reply = self.call(method, params).await;
            match effort_reply {
                Ok(value) if value["ok"] != false => reply["effort"] = value["effort"].clone(),
                Ok(value) => {
                    let error = value["error"].as_str().unwrap_or("refused");
                    return Ok(effort_after_model(format!("was refused: {error}")));
                }
                Err(error) => return Ok(effort_after_model(format!("failed: {error}"))),
            }
        }
        // Send again: the text is queued anew first, and only then is the
        // may-have-been-sent record dismissed, so a refused add keeps it.
        if let Action::Queue(crate::sessions::message_queue::Op::Resend { uncertain, .. }) = action
            && reply["ok"] != false
        {
            let (method, params) =
                crate::sessions::message_queue::Op::Remove(uncertain.clone()).wire(id);
            let dismissed = match self.call(method, params).await {
                Ok(value) if value["ok"] != false => return Ok(value),
                Ok(value) => value["error"].as_str().unwrap_or("refused").to_owned(),
                Err(error) => error.to_string(),
            };
            return Ok(serde_json::json!({
                "ok": false,
                "error": format!(
                    "Queued again, but the may-have-been-sent notice was not dismissed ({dismissed}); dismiss it yourself"
                ),
            }));
        }
        Ok(reply)
    }
}

/// The reply for a model change the hub accepted whose effort change then
/// did not go through.
fn effort_after_model(outcome: String) -> Value {
    serde_json::json!({
        "ok": false,
        "modelApplied": true,
        "error": format!("The model change was accepted, but the effort change {outcome}"),
    })
}

/// Carries the in-process hub's events to the controller until the hub stops
/// or the controller is gone. The controller takes the end of this stream for
/// the end of the backend, and its owner then shuts down the hub and every
/// agent: a view that fell behind, or a connection the hub closed, must not
/// end it.
#[cfg(feature = "rust-hub")]
async fn forward_embedded(
    handle: workspacer_hub::Handle,
    mut client: workspacer_hub::client::Client,
    shared: EmbeddedClient,
    sender: async_channel::Sender<Event>,
) {
    use super::bus::LateFrames;
    use tokio::sync::broadcast::error::RecvError;
    use workspacer_hub::{Status, client::EVENTS_MISSED};
    let mut status = handle.status();
    let mut incoming = client.events();
    let stopped = |status: &mut tokio::sync::watch::Receiver<Status>| {
        !matches!(*status.borrow_and_update(), Status::Ready { .. })
    };
    let mut late = LateFrames::default();
    loop {
        if let Some(frame) = late.due(sender.len())
            && sender.send(frame).await.is_err()
        {
            return;
        }
        // `None`: this connection is over.
        let event = tokio::select! {
            _ = sender.closed() => return,
            _ = tokio::time::sleep(LateFrames::RETRY), if late.waiting() => continue,
            changed = status.changed() => {
                if changed.is_err() || stopped(&mut status) {
                    let _ = sender
                        .send(Event::Disconnected("Local Rust backend stopped".into()))
                        .await;
                    return;
                }
                continue;
            }
            _ = client.disconnected() => None,
            event = incoming.recv() => match event {
                Ok(event) if event.topic == EVENTS_MISSED => Some(Event::Missed),
                Ok(event) => Some(Event::Data {
                    topic: event.topic,
                    data: event.data.unwrap_or(Value::Null),
                    hub: (!event.hub.is_empty()).then_some(event.hub),
                }),
                // The oldest events went to make room; what follows is newer.
                Err(RecvError::Lagged(_)) => Some(Event::Missed),
                Err(RecvError::Closed) => None,
            },
        };
        if let Some(event) = event {
            let Some(event) = late.pass(event, sender.len()) else {
                continue;
            };
            if sender.send(event).await.is_err() {
                return;
            }
            continue;
        }
        if client.disconnected_reason().await.is_power_paused() {
            if sender.send(Event::PowerPaused).await.is_err() {
                return;
            }
            // A paused viewer is not a request to shut down its embedded
            // engine. Keep the controller channel alive without polling or
            // constructing a new peer.
            loop {
                tokio::select! {
                    _ = sender.closed() => return,
                    changed = status.changed() => if changed.is_err() || stopped(&mut status) {
                        return;
                    }
                }
            }
        }
        let closed = Event::Disconnected("Local hub connection closed".into());
        if sender.send(closed).await.is_err() {
            return;
        }
        client = loop {
            if stopped(&mut status) {
                return;
            }
            match workspacer_hub::client::Client::connect(&handle).await {
                Ok(client) => break client,
                Err(error) => tracing::warn!("could not rejoin the local hub: {error:#}"),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        incoming = client.events();
        shared.replace(client.clone());
        if sender.send(Event::Connected).await.is_err() {
            return;
        }
    }
}

/// How much of a tool result or command output the transcript reads: its
/// last [`RESULT_CHARS`] characters (`clip: "end"`), which is all a row
/// ever keeps of one (the newest output, within the row budget in bytes),
/// with the cut ones listed in the reply so their rows are labelled. A
/// multi-megabyte result is then never sent whole only to be cut here.
///
/// Tool inputs are still asked for whole: an input's strings are cut at
/// their start, and diff cards and turn-change estimates read whole inputs.
fn clipped(mut params: Value, clip: bool) -> Value {
    if clip {
        params["resultChars"] = json!(RESULT_CHARS);
        params["clip"] = json!("end");
    }
    params
}

/// Characters, where the row budget is bytes: never fewer than a row keeps.
pub const RESULT_CHARS: usize = crate::conversation::transcript::MAX_ROW_BYTES;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_process_calls_are_timed_whether_they_succeed_or_fail() {
        let ok = timed("perf.test.embedded", async { Ok(1) }).await;
        assert_eq!(ok.unwrap(), 1);
        let failed: Result<()> =
            timed("perf.test.embedded", async { anyhow::bail!("refused") }).await;
        assert!(failed.is_err(), "the call's own result is passed through");
        assert_eq!(crate::shell::perf::held_calls("perf.test.embedded"), 2);
    }
}

#[cfg(test)]
mod answer_tests {
    use super::*;

    #[test]
    fn a_send_waits_as_long_as_the_hub_may_take_to_start_the_assistant_afresh() {
        for method in [
            methods::SESSIONS_SEND_MESSAGE,
            methods::SESSIONS_END_AND_RESUME,
            methods::LOOKOUT_OPEN,
        ] {
            assert!(answer_within(method) > Duration::from_secs(420), "{method}");
            #[cfg(feature = "rust-hub")]
            assert!(
                answer_within(method)
                    > workspacer_hub::protocol::provider_timeout(
                        method,
                        workspacer_hub::protocol::CALL_BUDGET
                    ),
                "{method}"
            );
        }
        assert_eq!(answer_within(methods::HOSTS_RESOURCES), ANSWER_WITHIN);
    }

    #[cfg(feature = "rust-hub")]
    #[test]
    fn a_git_write_or_a_move_waits_longer_than_the_hub_gives_it() {
        use workspacer_hub::protocol::{CALL_BUDGET, provider_timeout};
        for method in [
            methods::GIT_COMMIT,
            methods::GIT_PUSH,
            methods::GIT_PULL,
            methods::PR_CREATE,
            methods::PR_DRAFT,
            methods::PR_DIFF,
            methods::SESSIONS_MOVE_CHECK,
            methods::SESSIONS_MOVE,
        ] {
            let hub = provider_timeout(method, CALL_BUDGET);
            assert!(hub > CALL_BUDGET && answer_within(method) > hub, "{method}");
        }
    }
}
