//! The broker ([`Core`]): connected peers, topic demand, pending calls and
//! launch admission, owned by the runtime thread.
use super::*;

#[derive(Clone)]
pub(super) enum ConnectMode {
    User,
    UserIdentity,
    Service,
    Facade,
    /// The upstream caller, the relay's scope, and the caller's name when the
    /// upstream hub has verified that it may decide ticket changes.
    Delegated(Identity, crate::provider_relay::Scope, String),
    EphemeralFacade(crate::mcp::access::Lease),
}
pub(super) enum Command {
    LiveStream(crate::services::sessions::live_streams::Delivery),
    ProviderConnection(String, oneshot::Sender<Option<u64>>),
    EvictProvider(String, u64, oneshot::Sender<bool>),
    MachineStop(oneshot::Sender<Vec<watch::Receiver<bool>>>),
    QuiescenceClients(oneshot::Sender<Vec<crate::services::topology::quiescence::ClientInfo>>),
    BeginLaunch(
        Caller,
        String,
        String,
        oneshot::Sender<Result<LaunchPermit>>,
    ),
    CheckLaunch(LaunchPermit, bool, oneshot::Sender<Result<()>>),
    PluginTokenMatches(String, String, oneshot::Sender<bool>),
    Plugin {
        token: String,
        identity: Option<(String, Vec<String>)>,
        reply: oneshot::Sender<Result<()>>,
    },
    Publish(Event),
    Connect(
        Option<(crate::auth::Credential, bool)>,
        ConnectMode,
        oneshot::Sender<Result<Connection>>,
    ),
    Health(oneshot::Sender<Value>),
    RegisteredHandlers(oneshot::Sender<BTreeMap<String, String>>),
    RegisteredContexts(
        oneshot::Sender<BTreeMap<String, Option<crate::services::namespaces::Context>>>,
    ),
    Frame(u64, Box<Frame>),
}
pub(super) const REVALIDATE_EVERY: Duration = Duration::from_secs(5);
pub(super) struct Peer {
    pub(super) facade_access: Option<crate::mcp::access::Lease>,
    /// The provider relay scope of a delegated (relayed) connection.
    pub(super) delegated: Option<crate::provider_relay::Scope>,
    /// Of a delegated connection only: who the upstream hub says decides.
    pub(super) ticket_decider: Option<String>,
    pub(super) wants_caller_context: bool,
    pub(super) close_code: Arc<AtomicU16>,
    pub(super) network: Arc<AtomicBool>,
    pub(super) close_done: watch::Receiver<bool>,
    pub(super) local_facade: bool,
    pub(super) internal: bool,
    pub(super) activity_seq: u64,
    pub(super) last_active_ms: i64,
    pub(super) last_interaction_ms: i64,
    pub(super) reports_interaction: bool,
    pub(super) identity: Identity,
    pub(super) credential: Option<crate::auth::Credential>,
    pub(super) reliable: mpsc::Sender<Frame>,
    pub(super) events: mpsc::Sender<Arc<SharedEvent>>,
    pub(super) closed: watch::Sender<bool>,
    pub(super) topics: Vec<String>,
    pub(super) demand: Vec<String>,
    pub(super) held_demand: BTreeSet<String>,
    pub(super) desynced: Arc<Mutex<BTreeSet<String>>>,
}
impl Peer {
    /// Whether this connection subscribed to `topic`. A linked hub gets a
    /// conversation only by naming one: its links ask for `sessions.*`, whose
    /// text fragments nobody there reads (open chats of a Peer are polled) and
    /// which push the session rows out of its queue.
    fn takes(&self, topic: &str) -> bool {
        let prefix = workspacer_kernel::events::SESSIONS_CONVERSATION_PREFIX;
        let named_only = self.identity.federated && topic.starts_with(prefix);
        self.topics
            .iter()
            .any(|asked| matches(asked, topic) && (!named_only || asked.starts_with(prefix)))
    }
}
pub(super) struct Pending {
    pub(super) caller: u64,
    pub(super) provider: Option<u64>,
    pub(super) correlation: String,
    pub(super) method: String,
    pub(super) deadline: Instant,
    pub(super) selected_integration: Option<String>,
    pub(super) launch_permit: Option<LaunchPermit>,
    pub(super) launch_prepared: bool,
    /// Ends the local handler with the call, for [`STOPS_WITH_ITS_CALL`].
    pub(super) work: Option<tokio::task::AbortHandle>,
}
/// Methods whose handler stops when nobody waits for its answer any more:
/// the caller cancelled or went away, or the call expired. Only reads whose
/// work is worth stopping belong here; everything else runs to its end, as
/// a write must once it has begun.
const STOPS_WITH_ITS_CALL: &[&str] = &[workspacer_kernel::methods::SEARCH_PROJECT];
/// Events a client may have waiting and still be sent a browser's picture.
const FRAMES_WAITING: usize = 8;
/// The same for a link, which is slower and carries everything else too.
const LINK_FRAMES_WAITING: usize = 2;

/// What a linked hub is told that may not show this machine's browsers: how
/// the owner lets it, here.
fn browsers_not_shown(link: &crate::auth::Identity) -> String {
    match &link.kind {
        Kind::Scoped(record) if record.scope() == Some(crate::auth::Scope::Operator) => format!(
            "this machine does not show its browsers to linked machines yet; to let this one, run `workspacer token browsers {}` on it",
            link.token_id.chars().take(12).collect::<String>()
        ),
        Kind::Scoped(_) => "this machine shows its browsers only to a link with Full control".into(),
        _ => "this link uses the machine's own token, which cannot be let show browsers; link with one from `workspacer token create --scope operator --browsers`".into(),
    }
}

pub(super) struct Core {
    pub(super) federation: crate::federation::Routes,
    pub(super) peers: HashMap<u64, Peer>,
    pub(super) providers: BTreeMap<String, u64>,
    pub(super) missing_reported: BTreeSet<String>,
    pub(super) pending: HashMap<u64, Pending>,
    pub(super) demand_counts: BTreeMap<String, usize>,
    pub(super) seq: u64,
    pub(super) event_seq: u64,
    /// The host configuration the hub started with (read-only).
    pub(super) options: Arc<Options>,
    /// The shared service handles the contexts were installed with.
    pub(super) services: crate::services::Services,
    /// Every host-owned handler, by method.
    pub(super) registrar: Registrar,
    /// What Topology's remote dispatch started (paired workers, origin,
    /// receiver), for routing `launch.spawn` and `fleet.dispatch*`.
    pub(super) remote: crate::services::topology::Remote,
    pub(super) plugins: BTreeMap<String, (String, Vec<String>)>,
    pub(super) mcp_ready: Arc<AtomicBool>,
    pub(super) jobs: tokio::task::JoinSet<(u64, Result<Value>)>,
    pub(super) last_revalidation: Instant,
    /// The token file as it was when the open connections were last held to it.
    pub(super) tokens_read: Option<(std::time::SystemTime, u64)>,
}

#[cfg(test)]
impl Core {
    /// A broker with no installed contexts over `options`, for tests that
    /// drive `Core` directly. Its handle reaches no runtime.
    pub(super) fn fixture(options: Options) -> Self {
        let (tx, _) = mpsc::channel(1);
        let (_, status) = watch::channel(Status::Starting);
        let services = crate::services::Services::build(
            options,
            Handle { tx, status },
            crate::services::Endpoints {
                address: None,
                mcp_address: None,
                trusted_hosts: Default::default(),
            },
        )
        .expect("an unconfigured hub builds no services");
        Self {
            federation: Default::default(),
            peers: HashMap::new(),
            providers: BTreeMap::new(),
            missing_reported: BTreeSet::new(),
            pending: HashMap::new(),
            demand_counts: BTreeMap::new(),
            seq: 0,
            event_seq: 0,
            options: services.host.clone(),
            services,
            registrar: Registrar::default(),
            remote: Default::default(),
            plugins: BTreeMap::new(),
            mcp_ready: Arc::new(AtomicBool::new(false)),
            jobs: tokio::task::JoinSet::new(),
            last_revalidation: Instant::now(),
            tokens_read: None,
        }
    }
}

impl Core {
    pub(super) fn launch_ready(&self) -> bool {
        self.services.spawn_coordinator.is_some()
            && self.services.wakes.is_some()
            && (self.options.mcp_listen.is_none() || self.mcp_ready.load(Ordering::Acquire))
            && self.options.engine.as_ref().is_some_and(|engine| {
                matches!(
                    *engine.status().borrow(),
                    claudemon::daemon::embedded::Status::Ready(_)
                )
            })
            && crate::mcp::supports_owned_launch()
    }
    pub(super) fn begin_launch(
        &mut self,
        caller: &Caller,
        session_id: String,
        plugin_id: String,
    ) -> Result<LaunchPermit> {
        let peer = self
            .peers
            .get(&caller.connection_id)
            .ok_or_else(|| anyhow!("launch caller disconnected"))?;
        anyhow::ensure!(!*peer.closed.borrow(), "launch caller disconnected");
        anyhow::ensure!(
            peer.identity.authenticated_host(),
            "launch preparation requires authenticated host authority"
        );
        let pending = self
            .pending
            .get_mut(&caller.call_id)
            .ok_or_else(|| anyhow!("launch call is no longer pending"))?;
        anyhow::ensure!(
            pending.caller == caller.connection_id
                && pending.provider.is_none()
                && pending.method == "launch.spawn"
                && pending.deadline > Instant::now(),
            "launch preparation does not belong to this pending local spawn"
        );
        anyhow::ensure!(
            pending.selected_integration.as_deref() == Some(plugin_id.as_str()),
            "launch integration was not selected by this caller"
        );
        anyhow::ensure!(
            !session_id.is_empty() && session_id.len() <= 256,
            "invalid launch session identity"
        );
        anyhow::ensure!(
            pending.launch_permit.is_none() && !pending.launch_prepared,
            "launch preparation already used for this call"
        );
        let permit = LaunchPermit {
            call_id: caller.call_id,
            connection_id: caller.connection_id,
            session_id,
            plugin_id,
            nonce: uuid::Uuid::new_v4().to_string(),
        };
        pending.launch_permit = Some(permit.clone());
        Ok(permit)
    }
    pub(super) fn check_launch(&mut self, permit: &LaunchPermit, finish: bool) -> Result<()> {
        let peer = self
            .peers
            .get(&permit.connection_id)
            .ok_or_else(|| anyhow!("launch caller disconnected"))?;
        anyhow::ensure!(!*peer.closed.borrow(), "launch caller disconnected");
        anyhow::ensure!(
            peer.identity.authenticated_host(),
            "launch caller no longer has host authority"
        );
        let pending = self
            .pending
            .get_mut(&permit.call_id)
            .ok_or_else(|| anyhow!("launch call is no longer pending"))?;
        anyhow::ensure!(
            pending.caller == permit.connection_id
                && pending.method == "launch.spawn"
                && pending.deadline > Instant::now()
                && pending.launch_permit.as_ref() == Some(permit),
            "launch preparation proof is stale or mismatched"
        );
        if finish {
            pending.launch_permit = None;
            pending.launch_prepared = true;
        }
        Ok(())
    }
    pub(super) fn publish(&mut self, mut event: Event) {
        if event.id.is_empty() {
            self.event_seq += 1;
            event.id = format!("ev-{}", self.event_seq);
        }
        if event.time.is_empty() || event.time == "0001-01-01T00:00:00Z" {
            event.time = now();
        }
        if event.topic.starts_with("browser.") {
            self.hold_links_to_their_tokens();
        }
        let shared = SharedEvent::new(event);
        let event = &shared.event;
        for peer in self.peers.values() {
            // Revocation/overflow marks a peer closed before the actor removes
            // it. Do not enqueue protected data or desync metadata in that gap.
            if *peer.closed.borrow()
                || !peer.identity.may_consume(&event.topic)
                || !peer.takes(&event.topic)
                || !peer.identity.may_receive(event)
            {
                continue;
            }
            // Pictures are only worth the latest: a client that has not taken
            // the ones before skips this one, keeps the room for its other
            // events, and is not told that it missed something.
            let frames = match peer.identity.federated {
                true => LINK_FRAMES_WAITING,
                false => FRAMES_WAITING,
            };
            if event
                .topic
                .starts_with(workspacer_kernel::events::BROWSER_FRAME_PREFIX)
                && peer.events.max_capacity() - peer.events.capacity() >= frames
            {
                continue;
            }
            // Marked under the lock the reader drains its backlog under, so
            // what is told in place of this event comes after every older one.
            let mut marks = peer.desynced.lock().unwrap();
            // A link carries everything of this hub, so a noisy terminal shown
            // over it leaves half the room to the sessions. What follows a gap
            // is of no use: it is told to start over once the rest is out.
            let crowds = peer.identity.federated
                && event.topic.starts_with("pty.bytes.")
                && (peer.events.capacity() <= peer.events.max_capacity() / 2
                    || marks.contains(&event.topic));
            if crowds || peer.events.try_send(shared.clone()).is_err() {
                let repaired = event.topic.starts_with("pty.bytes.")
                    || (event.hub.is_empty() && event.topic.starts_with("sessions.conversation."));
                if repaired && (marks.len() < 64 || marks.contains(&event.topic)) {
                    marks.insert(event.topic.clone());
                } else {
                    marks.insert(MISSED.to_owned());
                }
            }
        }
    }
    pub(super) fn send(&mut self, id: u64, frame: Frame) {
        if let Some(peer) = self.peers.get(&id)
            && peer.reliable.try_send(frame).is_err()
        {
            peer.closed.send_replace(true);
        }
    }
    pub(super) fn count_demand(&self, topic: &str) -> usize {
        self.demand_counts.get(topic).copied().unwrap_or(0)
    }
    fn release_demand(&mut self, topic: &str) {
        if let Some(count) = self.demand_counts.get_mut(topic) {
            *count -= 1;
            if *count == 0 {
                self.demand_counts.remove(topic);
                self.demand_change(topic, false);
            }
        }
    }
    fn demand_change(&mut self, topic: &str, wanted: bool) {
        if let Some(streams) = &self.services.live_streams {
            streams.set_demand(topic, wanted);
        }
        let ids: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| {
                p.identity.may_publish(topic)
                    && p.demand
                        .iter()
                        .any(|prefix| !prefix.is_empty() && topic.starts_with(prefix))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.send(
                id,
                Frame {
                    topic: topic.into(),
                    demand: wanted,
                    ..Frame::op("demand")
                },
            );
        }
    }
    pub(super) fn disconnect(&mut self, id: u64) {
        let Some(peer) = self.peers.remove(&id) else {
            return;
        };
        peer.closed.send_replace(true);
        // A client's pre-warms go with its connection: a reconnect has a new
        // id, so nothing could name them again until their TTL. Recorded
        // here, synchronously, so one still on its way lands discarded.
        if let Some(lifecycle) = self.services.lifecycle.clone()
            && lifecycle.connection_closed(id)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                lifecycle.discard_prewarms_of(id).await;
            });
        }
        // Negotiated relays retain per-caller local connections for terminal
        // leases. Release that identity even when no RPC is currently pending.
        let relays: Vec<_> = self
            .peers
            .iter()
            .filter(|(owner, peer)| {
                peer.wants_caller_context
                    && self.providers.values().any(|provider| provider == *owner)
            })
            .map(|(owner, _)| *owner)
            .collect();
        for relay in relays {
            self.send(
                relay,
                Frame {
                    id: id.to_string(),
                    caller_context_version: 1,
                    ..Frame::op("callerClosed")
                },
            );
        }
        self.providers.retain(|_, owner| *owner != id);
        let lost: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.caller == id || p.provider == Some(id))
            .map(|(key, _)| *key)
            .collect();
        for key in lost {
            if let Some(p) = self.pending.get(&key) {
                if p.caller == id {
                    self.cancel_pending(key, None);
                } else {
                    self.finish(key, Err(anyhow!("provider for {} disconnected", p.method)));
                }
            }
        }
        for topic in peer.held_demand {
            self.release_demand(&topic);
        }
    }
    /// When `sweep` next has work: a peer the actor closed, a call deadline,
    /// or credential revalidation. An idle actor then sleeps instead of polling.
    pub(super) fn next_sweep(&self) -> Instant {
        if self.peers.values().any(|p| *p.closed.borrow()) {
            return Instant::now();
        }
        self.pending
            .values()
            .map(|p| p.deadline)
            .fold(self.last_revalidation + REVALIDATE_EVERY, Instant::min)
    }
    /// The name of the paired device behind `caller` when it may decide what
    /// `method` decides ([`crate::auth::Record::decides_by`]), read from its stored record now rather
    /// than from what the connection opened with. A relayed call was read so
    /// by the hub that holds the record, and is told of ticket changes only:
    /// no browser is behind a relay.
    fn decider(&self, caller: u64, method: &str) -> Option<String> {
        use crate::auth::DecisionRight;
        if !crate::auth::needs_decider(method) {
            return None;
        }
        let peer = &self.peers[&caller];
        if peer.identity.federated || peer.local_facade || peer.facade_access.is_some() {
            return None;
        }
        if peer.delegated.is_some() {
            return (crate::auth::decision_right(method) == Some(DecisionRight::Tickets))
                .then(|| peer.ticket_decider.clone())
                .flatten();
        }
        let (Kind::Scoped(_), Some(credential)) = (&peer.identity.kind, &peer.credential) else {
            return None;
        };
        let records = crate::auth::load(self.options.scoped_tokens.as_ref()?).ok()?;
        credential
            .find(&records)
            .filter(|record| record.decides_by(method))
            .map(crate::auth::Record::device_name)
    }
    /// Whether `caller` is a linked hub the owner lets call `method` of an
    /// agent's browser, read from its stored record now.
    fn shows_browsers(&self, caller: u64, method: &str) -> bool {
        let peer = &self.peers[&caller];
        if !crate::auth::LINKED_BROWSER.contains(&method) || !peer.identity.federated {
            return false;
        }
        let (Kind::Scoped(_), Some(credential)) = (&peer.identity.kind, &peer.credential) else {
            return false;
        };
        let store = self.options.scoped_tokens.as_ref();
        store
            .and_then(|path| crate::auth::load(path).ok())
            .is_some_and(|records| {
                credential
                    .find(&records)
                    .is_some_and(|record| record.shows_browsers())
            })
    }
    /// Whether `caller`, which holds Triage, may message sessions that run
    /// with their permission checks off; `None` for any other scope. Read
    /// from the stored record now, like [`Core::decider`].
    fn drives_full_access(&self, caller: u64) -> Option<bool> {
        let peer = &self.peers[&caller];
        let Kind::Scoped(record) = &peer.identity.kind else {
            return None;
        };
        if record.scope() != Some(crate::auth::Scope::Triage) {
            return None;
        }
        if peer.delegated.is_some() {
            return Some(record.drives_full_access());
        }
        Some(
            peer.credential
                .as_ref()
                .zip(self.options.scoped_tokens.as_ref())
                .and_then(|(credential, path)| Some((credential, crate::auth::load(path).ok()?)))
                .is_some_and(|(credential, records)| {
                    crate::auth::drives_full_access(&records, credential)
                }),
        )
    }
    /// What a browser shows goes to a linked hub only while the owner lets it:
    /// taken away, it ends with the next event rather than the next pass.
    fn hold_links_to_their_tokens(&mut self) {
        let link =
            |peer: &Peer| peer.identity.federated && matches!(peer.identity.kind, Kind::Scoped(_));
        if self.peers.values().any(link) && self.tokens_now() != self.tokens_read {
            self.revalidate_tokens();
        }
    }
    fn tokens_now(&self) -> Option<(std::time::SystemTime, u64)> {
        let file = std::fs::metadata(self.options.scoped_tokens.as_ref()?).ok()?;
        Some((file.modified().ok()?, file.len()))
    }
    /// Close the connections whose credential is gone or no longer the same.
    fn revalidate_tokens(&mut self) {
        // Before the read: a change during it is seen as one next time.
        self.tokens_read = self.tokens_now();
        if let Some(path) = &self.options.scoped_tokens {
            // One read of the token file per pass, not one per scoped peer.
            let records = self
                .peers
                .values()
                .any(|p| matches!(p.identity.kind, Kind::Scoped(_)))
                .then(|| crate::auth::load(path).ok())
                .flatten()
                .unwrap_or_default();
            for peer in self.peers.values() {
                if let (Kind::Scoped(original), Some(credential)) =
                    (&peer.identity.kind, &peer.credential)
                {
                    let valid = credential.find(&records).is_some_and(|r| {
                        r.scope == original.scope
                            && r.facade_authority == original.facade_authority
                            && r.provides() == original.provides()
                            && r.shows_browsers() == original.shows_browsers()
                    });
                    if !valid {
                        peer.closed.send_replace(true);
                    }
                }
            }
        }
    }
    pub(super) fn sweep(&mut self) {
        if self.last_revalidation.elapsed() >= REVALIDATE_EVERY {
            self.last_revalidation = Instant::now();
            self.revalidate_tokens();
            for peer in self.peers.values() {
                if peer
                    .facade_access
                    .as_ref()
                    .is_some_and(|lease| !lease.valid())
                {
                    peer.closed.send_replace(true);
                }
            }
        }
        let closed: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| *p.closed.borrow() || p.reliable.is_closed())
            .map(|(id, _)| *id)
            .collect();
        for id in closed {
            self.disconnect(id);
        }
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.deadline <= Instant::now())
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.cancel_pending(id, Some(crate::protocol::CALL_TIMED_OUT));
        }
    }
    // Cancellation revokes pending admission/proofs, not an already accepted
    // engine effect. Local owned handlers finish their bookkeeping normally,
    // except the few reads in STOPS_WITH_ITS_CALL, which end here.
    fn cancel_pending(&mut self, id: u64, error: Option<&str>) {
        if let Some(p) = self.pending.remove(&id) {
            if let Some(work) = p.work {
                work.abort();
            }
            if let Some(provider) = p.provider
                && self
                    .peers
                    .get(&provider)
                    .is_some_and(|peer| peer.wants_caller_context)
            {
                self.send(
                    provider,
                    Frame {
                        id: id.to_string(),
                        caller_context_version: 1,
                        ..Frame::op("cancel")
                    },
                );
            }
            if let Some(error) = error {
                self.send(p.caller, Frame::error(p.correlation, error));
            }
        }
    }
    pub(super) fn cancel_call(&mut self, caller: u64, correlation: &str) {
        // The numeric broker ID and any supplied providerCaller are irrelevant
        // on caller ingress: only this connection's own original ID can cancel.
        let matching: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.caller == caller && p.correlation == correlation)
            .map(|(id, _)| *id)
            .collect();
        for id in matching {
            self.cancel_pending(id, None);
        }
    }
    pub(super) fn finish(&mut self, id: u64, result: Result<Value>) {
        if let Some(p) = self.pending.remove(&id) {
            let frame = match result {
                Ok(value) => Frame {
                    id: p.correlation,
                    result: Some(value),
                    ..Frame::op("result")
                },
                Err(error) => Frame::failure(p.correlation, &error),
            };
            self.send(p.caller, frame);
        }
    }
    pub(super) fn frame(&mut self, id: u64, frame: Frame) {
        if !self.peers.contains_key(&id) || *self.peers[&id].closed.borrow() {
            return;
        }
        if self.peers[&id]
            .facade_access
            .as_ref()
            .is_some_and(|lease| !lease.valid())
        {
            self.disconnect(id);
            return;
        }
        if matches!(frame.op.as_str(), "call" | "publish" | "activity") {
            let peer = self.peers.get_mut(&id).unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            peer.activity_seq = peer.activity_seq.saturating_add(1);
            peer.last_active_ms = now;
            if frame.op == "activity" {
                peer.reports_interaction = true;
            }
            if frame.op != "call"
                || !crate::services::topology::quiescence::passive_request(
                    &frame.method,
                    frame.params.as_ref(),
                )
            {
                peer.last_interaction_ms = now;
            }
        }
        match frame.op.as_str() {
            "subscribe" | "unsubscribe" | "demand" => self.topics(id, frame),
            "activity" => (),
            "register" => {
                // A Node's relay registers its `brain.info` health probe; one
                // that speaks another hub protocol would answer and call the
                // other build's method names, so it is refused, saying why.
                if frame.methods.iter().any(|method| method == "brain.info")
                    && let Some(mismatch) =
                        crate::protocol::hub_protocol_mismatch("a Node relay", frame.hub_protocol)
                {
                    eprintln!("hub: refused a Node relay's registration: {mismatch}");
                    self.send(id, Frame::error(frame.id, mismatch.to_string()));
                    return;
                }
                let mut accepted = Vec::new();
                for method in frame.methods {
                    if method.is_empty()
                        || !self.peers[&id].identity.may_provide(&method)
                        || self.registrar.contains(&method)
                    {
                        continue;
                    }
                    if self
                        .providers
                        .get(&method)
                        .is_some_and(|owner| *owner != id)
                    {
                        continue;
                    }
                    self.providers.insert(method.clone(), id);
                    self.missing_reported.remove(&method);
                    accepted.push(method);
                }
                if frame.wants_caller_context {
                    self.peers.get_mut(&id).unwrap().wants_caller_context = true;
                }
                self.send(
                    id,
                    Frame {
                        caller_context_version: if self.peers[&id].wants_caller_context {
                            1
                        } else {
                            0
                        },
                        methods: accepted,
                        ..Frame::op("registered")
                    },
                );
            }
            "call" => self.call(id, frame),
            "cancel" => self.cancel_call(id, &frame.id),
            "result" | "error" => {
                if let Ok(key) = frame.id.parse::<u64>()
                    && self
                        .pending
                        .get(&key)
                        .is_some_and(|p| p.provider == Some(id))
                {
                    let result = if frame.op == "error" {
                        Err(frame.failed())
                    } else {
                        Ok(frame.result.unwrap_or(Value::Null))
                    };
                    self.finish(key, result);
                }
            }
            "publish" => {
                if let Some(mut event) = frame.event {
                    // Only the trusted federation adapter can establish the
                    // owning peer; a wire publisher cannot stamp its own hub.
                    if event.topic.starts_with("agent.dispatch.") && !event.hub.is_empty() {
                        self.send(
                            id,
                            Frame::error("", "dispatch events cannot assert a hub identity"),
                        );
                        return;
                    }
                    event.hub.clear();
                    if !self.peers[&id].identity.may_publish(&event.topic) {
                        self.send(id, Frame::error("", format!("not authorized: publishing events is outside this token's {:?} scope", self.peers[&id].identity.scope())));
                        return;
                    }
                    // Receipt observations require the opted-in current execution
                    // provider, in addition to the credential's publish grant.
                    if event.topic.starts_with("agent.dispatch.")
                        && !(event.topic == "agent.dispatch.update"
                            && self.peers[&id].wants_caller_context
                            && self.providers.get("launch.spawn") == Some(&id))
                    {
                        self.send(
                            id,
                            Frame::error(
                                "",
                                "dispatch updates require the current negotiated spawn provider",
                            ),
                        );
                        return;
                    }
                    self.publish(event);
                } else {
                    self.send(id, Frame::error("", "publish missing event"));
                }
            }
            _ => self.send(id, Frame::error("", format!("unknown op: {}", frame.op))),
        }
    }
    fn topics(&mut self, id: u64, frame: Frame) {
        if frame.topics.len() > MAX_FRAME_TOPICS {
            self.send(
                id,
                Frame::error(
                    "",
                    format!(
                        "{} carries {} topics, over the {} limit for one frame",
                        frame.op,
                        frame.topics.len(),
                        MAX_FRAME_TOPICS
                    ),
                ),
            );
            return;
        }
        if frame.op == "demand" {
            self.peers.get_mut(&id).unwrap().demand = frame.topics;
            let demanded: Vec<_> = self.demand_counts.keys().cloned().collect();
            for topic in demanded {
                if self.count_demand(&topic) > 0
                    && self.peers[&id].identity.may_publish(&topic)
                    && self.peers[&id]
                        .demand
                        .iter()
                        .any(|p| !p.is_empty() && topic.starts_with(p))
                {
                    self.send(
                        id,
                        Frame {
                            topic,
                            demand: true,
                            ..Frame::op("demand")
                        },
                    );
                }
            }
            return;
        }
        let peer = self.peers.get_mut(&id).unwrap();
        if frame.op == "subscribe" {
            for t in &frame.topics {
                if peer.topics.len() == MAX_TOPICS {
                    break;
                }
                if !peer.topics.contains(t) {
                    peer.topics.push(t.clone());
                }
            }
        } else {
            peer.topics.retain(|t| !frame.topics.contains(t));
        }
        let topics = peer.topics.clone();
        for topic in frame.topics {
            if frame.op == "subscribe" {
                let peer = self.peers.get_mut(&id).unwrap();
                if topic.is_empty()
                    || topic.contains('*')
                    || !peer.topics.contains(&topic)
                    || !peer.identity.may_consume(&topic)
                    || peer.held_demand.contains(&topic)
                {
                    continue;
                }
                if !self.demand_counts.contains_key(&topic)
                    && self.demand_counts.len() >= MAX_DEMAND_TOPICS
                {
                    continue;
                }
                peer.held_demand.insert(topic.clone());
                let count = self.demand_counts.entry(topic.clone()).or_default();
                *count += 1;
                if *count == 1 {
                    self.demand_change(&topic, true);
                }
            } else if self.peers.get_mut(&id).unwrap().held_demand.remove(&topic) {
                self.release_demand(&topic);
            }
        }
        self.send(
            id,
            Frame {
                topics,
                ..Frame::op(if frame.op == "subscribe" {
                    "subscribed"
                } else {
                    "unsubscribed"
                })
            },
        );
    }
    fn call(&mut self, caller: u64, mut frame: Frame) {
        if frame.method.is_empty() {
            self.send(caller, Frame::error(frame.id, "call missing method"));
            return;
        }
        let qualified = if let Some(rest) = frame.method.strip_prefix("hub:") {
            match rest.split_once('/') {
                Some((peer, bare))
                    if !peer.is_empty() && !bare.is_empty() && !bare.starts_with("hub:") =>
                {
                    Some((peer.to_owned(), bare.to_owned()))
                }
                _ => {
                    self.send(caller, Frame::error(frame.id, "invalid qualified method"));
                    return;
                }
            }
        } else {
            None
        };
        let bare = qualified
            .as_ref()
            .map(|(_, bare)| bare.as_str())
            .unwrap_or(&frame.method)
            .to_owned();
        let bare = bare.as_str();
        if qualified.is_some() && !self.peers[&caller].identity.plugin_id().is_empty() {
            self.send(
                caller,
                Frame::error(frame.id, "plugins may not call federated capabilities"),
            );
            return;
        }
        // Federation is one hop. A Peer hub's call forwarded on this hub's own
        // link would reach the next hub as this hub: it would spend our
        // `lookout.tell` budget there, choose its own depth, pass on an ask
        // that must never travel, and borrow our operator authority.
        if qualified.is_some() && self.peers[&caller].identity.federated {
            self.send(
                caller,
                Frame::error(frame.id, "a peer hub may not relay federated calls"),
            );
            return;
        }
        let decider = qualified
            .is_none()
            .then(|| self.decider(caller, bare))
            .flatten();
        let shows_browsers = qualified.is_none() && self.shows_browsers(caller, bare);
        if !self.peers[&caller].identity.may_call(bare)
            && !shows_browsers
            && !crate::auth::may_decide_tickets(bare, decider.as_deref())
            && !crate::auth::may_decide_sites(bare, decider.as_deref())
            && !crate::auth::may_finish_pull_requests(bare, decider.as_deref())
            && !(qualified.is_none()
                && self.peers[&caller]
                    .facade_access
                    .as_ref()
                    .is_some_and(|lease| lease.allows_plugin(bare)))
        {
            // The captured bus corpus (contracts/hub-bus-cases.json) pins the
            // `desktop.*` refusal text.
            let error = if frame.method.starts_with("desktop.") {
                "desktop services require the authenticated server owner's connection".into()
            } else if qualified.is_none()
                && self.peers[&caller].identity.federated
                && crate::auth::LINKED_BROWSER.contains(&bare)
            {
                browsers_not_shown(&self.peers[&caller].identity)
            } else if crate::auth::owner_service(bare) {
                "owner-only methods require the authenticated server owner's connection".into()
            } else {
                format!(
                    "not authorized: method {:?} is outside this token's {:?} scope (mint a broader token with `workspacer token create`)",
                    frame.method,
                    self.peers[&caller].identity.scope()
                )
            };
            self.send(caller, Frame::error(frame.id, error));
            return;
        }
        // The hub's own services hold the owner's authority, and act for agents.
        // A relayed connection is internal too, but carries its own caller.
        let peer = &self.peers[&caller];
        if peer.internal && peer.delegated.is_none() && crate::auth::personal(bare) {
            let error = format!("{bare} is only the user's to call, never the hub's own");
            self.send(caller, Frame::error(frame.id, error));
            return;
        }
        let external_provider = qualified.is_none()
            && self.options.control_plane_only
            && self.providers.contains_key(bare)
            && !self.registrar.contains(bare);
        let had_params = frame.params.is_some();
        let mut admission_identity = self.peers[&caller].identity.clone();
        if self.peers[&caller].local_facade
            && let Kind::Scoped(record) = &mut admission_identity.kind
        {
            record.facade_authority = true;
        }
        match crate::admission::sanitize(
            &admission_identity,
            bare,
            frame.params.take().unwrap_or(Value::Null),
        ) {
            Ok(params) => {
                frame.params = (had_params || !params.is_null()).then_some(params);
            }
            Err(error) => {
                self.send(caller, Frame::error(frame.id, error.to_string()));
                return;
            }
        }
        // These operations require the remaining admission and routing stages. Do
        // not expose an unsafe transparent substitute during the migration.
        let paired_spawn = qualified.is_none()
            && bare == "launch.spawn"
            && self.remote.paired.is_some()
            && frame
                .params
                .as_ref()
                .is_some_and(|params| params["executionTarget"] == "paired");
        let remote_forward =
            qualified.is_some() && bare == "launch.spawn" && self.remote.origin.is_some();
        let remote_spawn = qualified.is_none()
            && bare == "launch.spawn"
            && admission_identity.federated
            && self.remote.receiver.is_some()
            && frame
                .params
                .as_ref()
                .is_some_and(|params| params.get("remoteOrigin").is_some());
        if ((remote_spawn
            || paired_spawn
            || (qualified.is_none() && bare == "agents.dispatchPrepare"))
            && self.services.spawn_coordinator.is_some()
            && !self.launch_ready())
            || (matches!(bare, "agents.dispatchPrepare" | "agents.dispatchReplay")
                && if qualified.is_some() {
                    bare != "agents.dispatchReplay"
                } else {
                    self.remote.receiver.is_none() && !external_provider
                })
            || (bare == "workflows.request"
                && (qualified.is_some()
                    || (self.services.workflow_runtime.is_none() && !external_provider)))
            || (bare == "launch.spawn"
                && !remote_spawn
                && !remote_forward
                && !paired_spawn
                && !external_provider
                && (qualified.is_some() || !self.launch_ready()))
            // A fork is a local launch only: never forwarded to another hub,
            // and held to the same readiness as a spawn.
            || (bare == "launch.fork"
                && !external_provider
                && (qualified.is_some() || !self.launch_ready()))
            // Nor is a conversation from outside continued anywhere but here.
            || (bare == "launch.continueOutside"
                && !external_provider
                && (qualified.is_some() || !self.launch_ready()))
            // A pre-warm likewise: only for this hub's own launches.
            || (bare == "launch.prewarm"
                && !external_provider
                && (qualified.is_some() || !self.launch_ready()))
        {
            self.send(
                caller,
                Frame::error(
                    frame.id,
                    if bare == "workflows.request" {
                        "fleet workflows require this hub's own workflow runtime"
                    } else {
                        "operation requires a configured execution service"
                    },
                ),
            );
            return;
        }
        // A Peer hub reaches this hub's Lookout only through `lookout.tell`:
        // its session controls, launches and threshold watches that would
        // act on (or deliver into) one of the Lookout's conversations are
        // refused before the handler runs
        // (`sessions::peer_lookout`), in the call's own task.
        let peer_guarded = (qualified.is_none()
            && admission_identity.federated
            && crate::services::sessions::peer_lookout::guards(bare))
        .then(|| bare.to_owned());
        // A Triage device's message to a session that runs with its permission
        // checks off is refused before the handler runs
        // (`sessions::full_access`), in the call's own task; one a provider
        // will run is refused there.
        let drives_full_access = crate::services::sessions::full_access::guards(
            bare,
            frame.params.as_ref().unwrap_or(&Value::Null),
        )
        .then(|| self.drives_full_access(caller))
        .flatten();
        let triage_guarded = (drives_full_access == Some(false)).then(|| {
            (
                qualified.as_ref().map(|(peer, _)| peer.clone()),
                bare.to_owned(),
            )
        });
        let handler: Option<Handler> = if paired_spawn {
            let paired = self.remote.paired.clone().unwrap();
            Some(Arc::new(move |caller, params| {
                let paired = paired.clone();
                Box::pin(async move { paired.spawn(caller, params).await })
            }))
        } else if remote_spawn {
            let receiver = self.remote.receiver.clone().unwrap();
            Some(Arc::new(move |caller, params| {
                let receiver = receiver.clone();
                Box::pin(async move { receiver.spawn(caller, params).await })
            }))
        } else if remote_forward {
            let origin = self.remote.origin.clone().unwrap();
            let peer = qualified.as_ref().unwrap().0.clone();
            Some(Arc::new(move |caller, params| {
                let (origin, peer) = (origin.clone(), peer.clone());
                Box::pin(async move { origin.forward_sanitized(&caller, &peer, params).await })
            }))
        } else if let Some((peer, method)) = qualified {
            let routes = self.federation.clone();
            // A session deleted there leaves this hub's own marks for it.
            let marks = (method == workspacer_kernel::methods::SESSIONS_FORGET)
                .then(|| self.services.linked_forgetters.clone());
            // An agent here stops or answers one that was started there: what
            // that one reports is read accordingly.
            let origin = self.remote.origin.clone().filter(|_| {
                matches!(
                    method.as_str(),
                    workspacer_kernel::methods::SESSIONS_CLOSE
                        | workspacer_kernel::methods::SESSIONS_SIGNAL
                        | workspacer_kernel::methods::SESSIONS_SEND_MESSAGE
                )
            });
            let agent = self.peers[&caller].identity.session().map(str::to_owned);
            Some(Arc::new(move |caller: Caller, params: Value| {
                let (routes, peer, method) = (routes.clone(), peer.clone(), method.clone());
                let marks = marks.clone();
                let (origin, agent) = (origin.clone(), agent.clone());
                Box::pin(async move {
                    let viewer = caller.connection_id;
                    let id = params["sessionId"].as_str().unwrap_or("").to_owned();
                    let answer = match origin {
                        Some(origin) => {
                            let call = |params| routes.forward_for(viewer, &peer, &method, params);
                            origin
                                .controlling(agent.as_deref(), &peer, &method, params, call)
                                .await?
                        }
                        None => routes.forward_for(viewer, &peer, &method, params).await?,
                    };
                    if let Some(marks) = marks {
                        let gone = crate::services::sessions::forget::Gone {
                            id: format!("hub:{peer}/{id}"),
                            known: true,
                        };
                        let left = marks.run(&gone).await.left;
                        if !left.is_empty() {
                            // It is deleted all the same.
                            tracing::warn!(peer, ?left, "marks of a deleted linked session remain");
                        }
                    }
                    Ok(answer)
                })
            }))
        } else {
            self.registrar.get(&frame.method).cloned()
        };
        let handler = match (handler, peer_guarded) {
            (Some(handler), Some(method)) => {
                let fleet = self.services.fleet_hooks.clone();
                let reader = crate::services::sessions::peer_lookout::Reader {
                    lookup: self.services.local_lookup(),
                    lifecycle: self.services.lifecycle.clone(),
                };
                Some(Arc::new(move |caller, params: Value| {
                    match crate::services::sessions::peer_lookout::check(
                        fleet.as_ref(),
                        &reader,
                        &method,
                        &params,
                    ) {
                        Ok(()) => handler(caller, params),
                        Err(error) => Box::pin(async move { Err(error) }),
                    }
                }) as Handler)
            }
            (handler, _) => handler,
        };
        let handler = match (handler, triage_guarded) {
            (Some(handler), Some((Some(peer), method))) => {
                let routes = self.federation.clone();
                Some(Arc::new(move |caller, params: Value| {
                    let (routes, handler) = (routes.clone(), handler.clone());
                    let (peer, method) = (peer.clone(), method.clone());
                    Box::pin(async move {
                        let session = json!({"sessionId": params["sessionId"]});
                        let row = routes
                            .forward(
                                &peer,
                                workspacer_kernel::methods::SESSIONS_SNAPSHOT,
                                session,
                            )
                            .await?;
                        crate::services::sessions::full_access::check_row(&method, &row)?;
                        handler(caller, params).await
                    }) as BoxFuture<'static, Result<Value>>
                }) as Handler)
            }
            (Some(handler), Some((None, method))) => {
                let fleet = self.services.fleet_hooks.clone();
                let config = self.services.config.clone();
                let reader = crate::services::sessions::peer_lookout::Reader {
                    lookup: self.services.local_lookup(),
                    lifecycle: self.services.lifecycle.clone(),
                };
                Some(Arc::new(move |caller, params: Value| {
                    match crate::services::sessions::full_access::check_local(
                        fleet.as_ref(),
                        &reader,
                        // A hub that cannot read the setting takes its default.
                        || {
                            config.as_ref().is_none_or(|config| {
                                crate::services::shell::config::lookout_full_access(&config.get())
                            })
                        },
                        &method,
                        &params,
                    ) {
                        Ok(()) => handler(caller, params),
                        Err(error) => Box::pin(async move { Err(error) }),
                    }
                }) as Handler)
            }
            (handler, _) => handler,
        };
        let provider = if handler.is_some() {
            None
        } else {
            self.providers.get(&frame.method).copied()
        };
        if handler.is_none() && provider.is_none() {
            // One diagnostic per ordinary method per outage, reset by an
            // accepted registration. Never log request params or credentials.
            // Bound retained diagnostic keys independently of RPC admission.
            if frame.method.len() <= 512
                && self.missing_reported.len() < 4096
                && self.missing_reported.insert(frame.method.clone())
            {
                eprintln!("hub: NO PROVIDER for {:?}", frame.method);
            }
            self.send(
                caller,
                Frame::error(frame.id, format!("no provider for {}", frame.method)),
            );
            return;
        }
        // One that is not told who is calling could not refuse for us.
        if drives_full_access == Some(false)
            && provider.is_some_and(|provider| !self.peers[&provider].wants_caller_context)
        {
            let error = crate::services::sessions::full_access::unverifiable(bare);
            self.send(caller, Frame::error(frame.id, error.to_string()));
            return;
        }
        if self.pending.len() >= MAX_PENDING {
            self.send(
                caller,
                Frame::error(frame.id, "too many pending calls; call was not submitted"),
            );
            return;
        }
        self.seq += 1;
        let key = self.seq;
        let budget = crate::protocol::provider_timeout(&frame.method, self.options.call_timeout);
        let stops = STOPS_WITH_ITS_CALL.contains(&frame.method.as_str());
        self.pending.insert(
            key,
            Pending {
                caller,
                provider,
                correlation: frame.id,
                method: frame.method.clone(),
                deadline: Instant::now() + budget,
                selected_integration: frame
                    .params
                    .as_ref()
                    .and_then(|params| params["launchIntegrationId"].as_str())
                    .map(str::to_owned),
                launch_permit: None,
                launch_prepared: false,
                work: None,
            },
        );
        if let Some(handler) = handler {
            let timeout = budget;
            let identity = &self.peers[&caller].identity;
            let caller = Caller {
                call_id: key,
                activity_seq: self.peers[&caller].activity_seq,
                federated: identity.federated,
                connection_id: caller,
                authenticated_host: identity.authenticated_host(),
                trusted: identity.trusted(),
                scope: identity.scope().into(),
                plugin_id: identity.plugin_id().into(),
                token_id: identity.token_id.clone(),
                relay_scope: self.peers[&caller].delegated,
                decider,
                shows_browsers,
                hub_service: self.peers[&caller].internal
                    && self.peers[&caller].delegated.is_none(),
            };
            let work = self.jobs.spawn(async move {
                let result = tokio::time::timeout(
                    timeout,
                    handler(caller, frame.params.unwrap_or(Value::Null)),
                )
                .await
                .unwrap_or_else(|_| Err(anyhow!("call timed out")));
                (key, result)
            });
            if stops && let Some(pending) = self.pending.get_mut(&key) {
                pending.work = Some(work);
            }
        } else {
            self.send(
                provider.unwrap(),
                Frame {
                    id: key.to_string(),
                    method: frame.method,
                    params: frame.params,
                    provider_caller: self.peers[&provider.unwrap()].wants_caller_context.then(
                        || crate::protocol::ProviderCaller {
                            // Said of ticket changes alone: this hub answers
                            // for sites itself.
                            ticket_decider: decider
                                .filter(|_| {
                                    crate::auth::decision_right(bare)
                                        == Some(crate::auth::DecisionRight::Tickets)
                                })
                                .unwrap_or_default(),
                            drives_full_access,
                            ..admission_identity.provider_caller(caller)
                        },
                    ),
                    ..Frame::op("call")
                },
            );
        }
    }
}
