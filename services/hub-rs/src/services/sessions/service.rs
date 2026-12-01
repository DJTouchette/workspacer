//! Session service over claudemon's in-process API and typed update stream.
mod codex;
mod params;
mod pull_request_watch;
mod pull_requests;
mod queue;
mod send;
mod sidebar_fill;
mod titles;
use crate::services::sessions::{
    fleet_hooks::{FleetHooks, ManagerLineage, TaskHistory, WakeObserver, WorkflowRows},
    snapshots,
};
use crate::{Handle, Registrar, protocol::Event};
use anyhow::{Result, anyhow, bail};
use claudemon::{
    daemon::embedded::{Command, EmbeddedClient},
    session::store::SessionUpdate,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};
use tokio::sync::broadcast;

struct Sessions {
    dismissals: crate::services::sessions::agent_ops::Dismissals,
    confirmed: Arc<crate::services::sessions::live_controls::ConfirmedControls>,
    tokens: Option<std::path::PathBuf>,
    config_dir: Option<std::path::PathBuf>,
    mutations: tokio::sync::Mutex<()>,
    engine: EmbeddedClient,
    rows: Arc<RwLock<BTreeMap<String, Value>>>,
    remote_proxies: Arc<RwLock<BTreeMap<String, Value>>>,
    /// Roster membership inputs (open set, layout curation, shells).
    roster: crate::services::sessions::roster::Sources,
    hub: Handle,
    lifecycle: Option<Arc<crate::services::launch::agent_lifecycle::Lifecycle>>,
    /// Fleet, through the port Sessions owns; the optional parts below are
    /// read from it once at install.
    fleet: Arc<dyn FleetHooks>,
    history: Option<Arc<dyn TaskHistory>>,
    lineage: Option<Arc<dyn ManagerLineage>>,
    wakes: Option<Arc<dyn WakeObserver>>,
    workflow_artifacts: Option<Arc<dyn WorkflowRows>>,
    /// Every context's host metadata for a row (launch, replacement lineage).
    enrichers: snapshots::SnapshotEnrichers,
    /// Offers for the hub-owned automatic titler (see `titles`).
    titles: Option<tokio::sync::mpsc::Sender<String>>,
    /// Hub-owned outbound message queues (see `queue`).
    queue: Arc<crate::services::sessions::message_queue::Queues>,
    /// Ids this run's projection held live (seeded or published). A stop for
    /// one of these is published once even if it is off the sidebar, so no
    /// client that read it as live keeps a ghost row.
    announced: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// Single-flight for resuming idle-stopped sessions on a message (see
    /// `send::resume_idle`): two messages racing to one paused session must
    /// produce one resume, never two lives fighting over its id.
    /// Held across the resume; maps ids resumed this way to when.
    idle_resumes: tokio::sync::Mutex<BTreeMap<String, std::time::Instant>>,
    /// Pull request links (see `pull_requests`).
    pull_requests: Option<Arc<crate::services::workspace::pull_requests::Service>>,
    /// Sidebar sessions claudemon evicted from memory (see `sidebar_fill`).
    evicted: sidebar_fill::Evicted,
}

pub(crate) async fn install(
    registrar: &mut Registrar,
    services: &crate::services::Services,
) -> Result<Option<tokio::task::JoinHandle<Result<()>>>> {
    let options = &services.host;
    let Some(engine) = options.engine.clone() else {
        return Ok(None);
    };
    let hub = services.handle.clone();
    let updates = engine.subscribe()?;
    let (title_offers, title_worker) = match (
        services.provider_utilities.clone(),
        services.lifecycle.is_some(),
    ) {
        (Some(utilities), true) => {
            let (tx, rx) = tokio::sync::mpsc::channel(256);
            (Some(tx), Some((utilities, rx)))
        }
        _ => (None, None),
    };
    let queues = Arc::new(match &options.data_dir {
        Some(directory) => crate::services::sessions::message_queue::Queues::open(
            directory.join("message-queues.json"),
        ),
        None => Default::default(),
    });
    let queue_kicks = queues.take_kicks();
    let service = Arc::new(Sessions {
        queue: queues,
        announced: Default::default(),
        idle_resumes: Default::default(),
        evicted: Default::default(),
        pull_requests: services.pull_requests.clone(),
        titles: title_offers,
        workflow_artifacts: services.fleet_hooks.workflow_artifacts(),
        dismissals: Default::default(),
        confirmed: services.confirmed_controls.clone(),
        tokens: options.scoped_tokens.clone(),
        config_dir: options.config_dir.clone(),
        mutations: tokio::sync::Mutex::new(()),
        engine,
        rows: services.session_snapshots.clone(),
        remote_proxies: services.remote_proxy_snapshots.clone(),
        roster: services.roster.clone(),
        hub,
        lifecycle: services.lifecycle.clone(),
        fleet: services.fleet_hooks.clone(),
        lineage: services.fleet_hooks.lineage(),
        wakes: services.fleet_hooks.wakes(),
        history: services.fleet_hooks.task_history(),
        enrichers: services.enrichers.clone(),
    });
    let started = std::time::Instant::now();
    if let Some(lifecycle) = &service.lifecycle {
        lifecycle.reconcile().await?;
    }
    tracing::info!(
        step = "reconcile",
        elapsed_ms = started.elapsed().as_millis() as u64,
        "sessions install"
    );
    service.seed(false).await?;
    tracing::info!(
        step = "seed",
        elapsed_ms = started.elapsed().as_millis() as u64,
        "sessions install"
    );
    if let Some(artifacts) = &service.workflow_artifacts {
        let weak = Arc::downgrade(&service);
        artifacts.set_sink(Arc::new(move |id, identity, update, events| {
            let weak = weak.clone();
            Box::pin(async move {
                if let Some(service) = weak.upgrade() {
                    service
                        .workflow_update(&id, &identity, &update, events)
                        .await?;
                }
                Ok(())
            })
        }));
    }
    for method in [
        "agents.close",
        "agents.orphans",
        "agents.reparent",
        "agents.list",
        "sessions.snapshots",
        "sessions.snapshot",
        "sessions.transcript",
        "sessions.conversation",
        "sessions.subagentConversation",
        "sessions.taskOutput",
        "sessions.taskStop",
        "agents.sendMessage",
        "claude.approve",
        "claude.answer",
        "claude.signal",
        "claude.gate",
        "claude.compact",
        "claude.rewindFiles",
        "claude.revert",
        "sessions.mcpStatus",
        "claude.mcpReconnect",
        "claude.setFastMode",
    ] {
        let service = service.clone();
        registrar.handler(method, move |_, params| {
            let service = service.clone();
            async move { service.call(method, params).await }
        });
    }
    for method in [
        "agents.review",
        "agents.setGoal",
        "agents.clearGoal",
        "agents.windowsSandboxSetup",
        "agents.rename",
    ] {
        let service = service.clone();
        registrar.handler(method, move |_, params| {
            let service = service.clone();
            async move { service.codex_call(method, params).await }
        });
    }
    for method in ["pr.link", "pr.unlink", "pr.session"] {
        let service = service.clone();
        registrar.handler(method, move |_, params| {
            let service = service.clone();
            async move { service.pull_request_call(method, params).await }
        });
    }
    for method in [
        "sessions.queueAdd",
        "sessions.queueUpdate",
        "sessions.queueRemove",
        "sessions.queueMove",
        "sessions.queueSendNow",
        "sessions.queueClear",
        "sessions.queueResume",
    ] {
        let service = service.clone();
        registrar.handler(method, move |_, params| {
            let service = service.clone();
            async move { service.queue_call(method, params).await }
        });
    }
    // The titler shares the observer's task, so stopping the session service
    // (or dropping the runtime) also cancels any title call in flight.
    let titles =
        title_worker.map(|(utilities, offers)| service.clone().run_titles(utilities, offers));
    let queue_worker = queue_kicks.map(|kicks| service.clone().run_queue(kicks));
    // Linked pull requests are watched for as long as the session service runs.
    let pull_request_watch = service
        .pull_requests
        .is_some()
        .then(|| service.clone().run_pull_request_watch());
    let task = tokio::spawn(async move {
        let observe = async move {
            // Either worker stopping is as fatal as the observer stopping.
            let queue = async move {
                match queue_worker {
                    Some(worker) => worker.await,
                    None => std::future::pending().await,
                }
            };
            let watch = async move {
                match pull_request_watch {
                    Some(watch) => watch.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                result = service.observe(updates) => result,
                () = queue => bail!("message queue worker stopped"),
                () = watch => bail!("pull request watch stopped"),
            }
        };
        let Some(titles) = titles else {
            return observe.await;
        };
        tokio::pin!(observe, titles);
        let mut titling = true;
        loop {
            tokio::select! {
                result = &mut observe => return result,
                _ = &mut titles, if titling => titling = false,
            }
        }
    });
    Ok(Some(task))
}

/// Task history rewrites (with fsync) on every metrics tick of a dispatched
/// worker. Lifecycle transitions are recorded at once; usage and statusLine
/// churn waits for the periodic full record, and is flushed if the observer
/// stops first.
struct DeferredHistory {
    history: Option<Arc<dyn TaskHistory>>,
    recorded: BTreeMap<String, Value>,
    pending: BTreeMap<String, Value>,
}
impl DeferredHistory {
    fn new(history: Option<Arc<dyn TaskHistory>>) -> Self {
        Self {
            history,
            recorded: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }
    fn lifecycle(row: &Value) -> Value {
        json!([
            row.get("status"),
            row.get("ambientState"),
            row.get("pendingApproval"),
            row.get("pendingQuestions"),
        ])
    }
    /// Whether `row` must be recorded now; otherwise it is held for the tick.
    fn urgent(&mut self, row: &Value) -> bool {
        if self.history.is_none() {
            return false;
        }
        let Some(id) = row["sessionId"].as_str() else {
            return true;
        };
        let lifecycle = Self::lifecycle(row);
        if self.recorded.get(id) == Some(&lifecycle) {
            self.pending.insert(id.to_owned(), row.clone());
            return false;
        }
        self.pending.remove(id);
        self.recorded.insert(id.to_owned(), lifecycle);
        true
    }
    /// The periodic full record covers everything pending.
    fn recorded_all(&mut self, rows: &BTreeMap<String, Value>) {
        self.pending.clear();
        self.recorded.retain(|id, _| rows.contains_key(id));
    }
}
impl Drop for DeferredHistory {
    fn drop(&mut self) {
        let rows: Vec<Value> = std::mem::take(&mut self.pending).into_values().collect();
        if let (Some(history), false) = (&self.history, rows.is_empty())
            && let Err(error) = history.observe_batch(&rows)
        {
            eprintln!("task history observation was not persisted: {error}");
        }
    }
}

fn segment(raw: &str) -> Result<&str> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        bail!("invalid session identifier");
    }
    Ok(raw)
}
impl Sessions {
    async fn request(&self, method: &str, path: String, payload: Option<Value>) -> Result<Value> {
        self.engine
            .request(Command::Request {
                method: method.into(),
                path,
                payload,
            })
            .await
    }
    fn generation(&self, id: &str) -> String {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.generation(id))
            .unwrap_or_default()
    }
    /// Whether the roster lists (and so publishes) this enriched row.
    pub(super) fn listed(&self, row: &Value) -> bool {
        self.roster.listed(row, time::OffsetDateTime::now_utc())
    }
    async fn seed(&self, publish: bool) -> Result<()> {
        let started = std::time::Instant::now();
        let step = |name: &str| {
            tracing::debug!(
                step = name,
                publish,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "sessions seed"
            )
        };
        let _mutation = self.mutations.lock().await;
        step("locked");
        let raw = if publish {
            self.request(
                "GET",
                "/sessions?include_archived=true&include_empty=true".into(),
                None,
            )
            .await?
        } else {
            self.engine.request(Command::Sessions).await?
        };
        step("inventory");
        let mut known: std::collections::BTreeSet<String> =
            self.rows.read().unwrap().keys().cloned().collect();
        if let Some(lifecycle) = &self.lifecycle {
            // A host-owned launch can finish while both its start and end
            // notifications are lost, before its first projected row exists.
            known.extend(lifecycle.session_ids());
        }
        let array = raw
            .as_array()
            .ok_or_else(|| anyhow!("daemon session seed is not an array"))?;
        let mut rows = BTreeMap::new();
        for row in array {
            if let Some(id) = row["session_id"].as_str() {
                // A lag recovery must recover known terminal edges without
                // importing unrelated retained history into the live fleet.
                if publish
                    && !known.contains(id)
                    && crate::services::sessions::agent_ops::ended(row)
                {
                    continue;
                }
                if self.dismissals.allows(id, &self.generation(id)) {
                    let row = snapshots::compat(row.clone());
                    self.confirmed.observe(&row);
                    rows.insert(id.into(), self.confirmed.enrich(row));
                }
            }
        }
        let mut retained: std::collections::BTreeSet<String> = array
            .iter()
            .filter_map(|row| row["session_id"].as_str().map(str::to_owned))
            .collect();
        for row in rows.values() {
            let row = self.enrich(row.clone());
            if !crate::services::sessions::agent_ops::ended(&row) {
                if let Some(parent) = row["parentSessionId"].as_str().filter(|s| !s.is_empty()) {
                    retained.insert(parent.into());
                }
            }
        }
        step("rows");
        self.dismissals.retain_inventory(&retained);
        self.confirmed.retain(&rows.keys().cloned().collect());
        {
            let mut announced = self.announced.lock().unwrap();
            for (id, row) in &rows {
                if crate::services::sessions::roster::live(row) {
                    announced.insert(id.clone());
                }
            }
        }
        let old = std::mem::replace(&mut *self.rows.write().unwrap(), rows.clone());
        let mut observations: Vec<_> = rows.values().cloned().collect();
        for (id, row) in &old {
            if !rows.contains_key(id) {
                let mut row = row.clone();
                row["mode"] = json!("stopped");
                row["status"] = json!("ended");
                observations.push(row);
            }
        }
        step("projected");
        self.record_history(observations).await;
        step("history");
        if !publish {
            if let Some(wakes) = &self.wakes {
                wakes.prime(
                    &rows
                        .values()
                        .cloned()
                        .map(|row| self.enrich(row))
                        .collect::<Vec<_>>(),
                );
            }
        }
        step("primed");
        if publish {
            for (id, mut row) in old {
                if !rows.contains_key(&id) {
                    row["mode"] = json!("stopped");
                    row["status"] = json!("ended");
                    if let Some(wakes) = &self.wakes {
                        wakes.observe(
                            &self.enrich(row.clone()),
                            chrono::Utc::now().timestamp_millis(),
                        );
                    }
                    if let Some(open) = &self.roster.open {
                        open.observe(&row, &self.roster.shells());
                    }
                    self.hub
                        .publish_wait(Event::new("agent.snapshot", "brain", self.enrich(row)))
                        .await?;
                }
            }
            for row in rows.values() {
                self.publish(row.clone()).await?;
            }
        }
        Ok(())
    }
    fn enrich(&self, row: Value) -> Value {
        let row = self.confirmed.enrich(row);
        let row = self.enrichers.apply(row);
        let row = if row.get("label").is_none() {
            let names = self
                .config_dir
                .as_ref()
                .filter(|path| path.is_absolute())
                .map(|path| {
                    crate::services::accounts::profile_accounts::read(&path.join("tui-names.json"))
                })
                .unwrap_or(Value::Null);
            snapshots::with_cwd_name(row, &names)
        } else {
            row
        };
        let row = snapshots::with_auto_title(row);
        let row = self.queue.enrich(row);
        let row = match &self.pull_requests {
            Some(service) => service.links.enrich(row),
            None => row,
        };
        let row = match &self.workflow_artifacts {
            Some(service) => service.enrich(row),
            None => row,
        };
        self.roster.mark(row)
    }
    fn sender_label(&self, id: &str) -> Option<String> {
        // Attribution names the recorded agent, never a cwd display rename.
        let row = self.enrichers.apply(json!({"sessionId":id}));
        row["label"]
            .as_str()
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
    }
    async fn workflow_update(
        &self,
        id: &str,
        identity: &Value,
        update: &Value,
        events: Vec<Value>,
    ) -> Result<()> {
        let _mutation = self.mutations.lock().await;
        let Some(artifacts) = &self.workflow_artifacts else {
            return Ok(());
        };
        if !self.dismissals.allows(id, &self.generation(id)) {
            return Ok(());
        }
        let next = {
            let mut rows = self.rows.write().unwrap();
            let Some(row) = rows.get_mut(id) else {
                return Ok(());
            };
            if !row["hub"].as_str().unwrap_or("").is_empty() || artifacts.identity(row) != *identity
            {
                return Ok(());
            }
            // Merge into the current row under the shared write lock, so other
            // observers' controls/status/usage cannot be overwritten by a scan.
            *row = artifacts.merge(row.clone(), update);
            row.clone()
        };
        self.publish(next).await?;
        for event in events {
            let Some(topic) = event["type"].as_str() else {
                continue;
            };
            self.hub
                .publish_wait(Event::new(topic, "brain", event["data"].clone()))
                .await?;
        }
        Ok(())
    }
    async fn record_history(&self, rows: Vec<Value>) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let rows: Vec<_> = rows.into_iter().map(|row| self.enrich(row)).collect();
        match tokio::task::spawn_blocking(move || history.observe_batch(&rows)).await {
            Ok(Ok(())) => (),
            Ok(Err(error)) => eprintln!("task history observation was not persisted: {error}"),
            Err(error) => eprintln!("task history observation task failed: {error}"),
        }
    }
    async fn publish(&self, row: Value) -> Result<()> {
        self.queue_observe(&row);
        let row = self.enrich(row);
        self.offer_title(&row);
        if let Some(wakes) = &self.wakes {
            wakes.observe(&row, chrono::Utc::now().timestamp_millis());
        }
        // Record sidebar membership (and an ended mark) BEFORE the gate, so a
        // session that goes live and stops quickly still publishes its stop,
        // and clients see the mark no later than the stopped snapshot.
        if let Some(open) = &self.roster.open {
            let open = open.clone();
            let shells = self.roster.shells();
            let observed = row.clone();
            if let Err(error) =
                tokio::task::spawn_blocking(move || open.observe(&observed, &shells)).await
            {
                eprintln!("session sidebar observation failed: {error}");
            }
        }
        let id = row["sessionId"]
            .as_str()
            .or_else(|| row["session_id"].as_str())
            .unwrap_or("")
            .to_owned();
        let announce_end = {
            let mut announced = self.announced.lock().unwrap();
            if crate::services::sessions::roster::live(&row) || row["starting"] == true {
                announced.insert(id);
                false
            } else if crate::services::sessions::roster::ended(&row) {
                announced.remove(&id)
            } else {
                false
            }
        };
        if self.listed(&row) || announce_end {
            self.hub
                .publish_wait(Event::new("agent.snapshot", "brain", row))
                .await?;
        }
        Ok(())
    }
    async fn observe(
        self: Arc<Self>,
        mut updates: broadcast::Receiver<SessionUpdate>,
    ) -> Result<()> {
        let mut status = self.engine.status();
        let mut lifecycle_retry = tokio::time::interval(std::time::Duration::from_secs(5));
        lifecycle_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut deferred = DeferredHistory::new(self.history.clone());
        let mut sidebar_fill = tokio::time::interval(std::time::Duration::from_secs(5));
        sidebar_fill.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = sidebar_fill.tick(), if self.roster.open.is_some() => self.fill_evicted().await,
                _ = lifecycle_retry.tick(), if self.lifecycle.is_some() || self.history.is_some() => {
                    if let Some(lifecycle) = &self.lifecycle {
                        if let Err(error) = lifecycle.reconcile().await {
                            eprintln!("session credential reconciliation failed; will retry: {error}");
                        }
                    }
                    // Every current row is recorded here, deferred metrics included.
                    let rows={let rows=self.rows.read().unwrap();deferred.recorded_all(&rows);rows.values().cloned().collect()};
                    self.record_history(rows).await;
                }
                changed=status.changed()=>{
                    if changed.is_err() || !matches!(*status.borrow(),claudemon::daemon::embedded::Status::Ready(_)){bail!("embedded session engine stopped");}
                }
                update=updates.recv()=>match update {
                    Ok(update)=>{
                        // Refresh each session once per burst: the projection is
                        // re-read from the engine, so intermediate frames add nothing.
                        let mut batch: Vec<(String, bool)> = Vec::new();
                        let mut lagged = false;
                        let mut next = Some(update);
                        while let Some(update) = next.take() {
                            let started = update.event == "SessionStart";
                            match batch.iter_mut().find(|(id, _)| *id == update.session_id) {
                                Some((_, start)) => *start |= started,
                                None => batch.push((update.session_id, started)),
                            }
                            next = match updates.try_recv() {
                                Ok(update) => Some(update),
                                Err(broadcast::error::TryRecvError::Lagged(_)) => { lagged = true; None }
                                Err(_) => None,
                            };
                        }
                        for (id, started) in &batch {
                            if *started { self.confirmed.forget(id); }
                        }
                        if lagged { self.seed(true).await?; continue; }
                        for (id, _) in batch {
                            if !self.refresh(id, &mut deferred).await? { break; }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_))=>self.seed(true).await?,
                    Err(broadcast::error::RecvError::Closed)=>bail!("embedded session update stream closed"),
                }
            }
        }
    }
    /// Read sidebar ids missing from the projection from claudemon's
    /// permanent history, so they stay listed after in-memory eviction.
    async fn fill_evicted(&self) {
        let Some(open) = &self.roster.open else {
            return;
        };
        let version = open.version();
        let ids = open.ids();
        let resident: std::collections::BTreeSet<String> =
            self.rows.read().unwrap().keys().cloned().collect();
        self.evicted
            .fill(version, &ids, &resident, |id| async move {
                self.request("GET", format!("/sessions/{}", segment(&id)?), None)
                    .await
            })
            .await;
    }
    /// Re-read one session's projection. False means the refresh fell back to
    /// a full reseed, which already covers every other pending session.
    async fn refresh(&self, id: String, deferred: &mut DeferredHistory) -> Result<bool> {
        let path = format!("/sessions/{}", segment(&id)?);
        let row = match self.request("GET", path, None).await {
            Ok(row) => row,
            Err(error) => {
                eprintln!("session projection refresh failed: {error}");
                self.seed(true).await?;
                return Ok(false);
            }
        };
        if row["mode"] == "stopped"
            && let Some(lifecycle) = &self.lifecycle
            && let Err(error) = lifecycle.reconcile().await
        {
            eprintln!("session credential revocation failed; will retry: {error}");
        }
        let _mutation = self.mutations.lock().await;
        if !self.dismissals.allows(&id, &self.generation(&id)) {
            return Ok(true);
        }
        let row = snapshots::compat(row);
        self.confirmed.observe(&row);
        let row = self.confirmed.enrich(row);
        self.rows.write().unwrap().insert(id, row.clone());
        if deferred.urgent(&row) {
            self.record_history(vec![row.clone()]).await;
        }
        self.publish(row).await?;
        Ok(true)
    }
    async fn close_agent(&self, params: Value) -> Result<Value> {
        let id = segment(params["sessionId"].as_str().unwrap_or(""))?;
        let _mutation = self.mutations.lock().await;
        let _lineage = self
            .lineage
            .as_ref()
            .map(|s| s.manual_admission(&[id]))
            .transpose()?;
        let _launch = match &self.lifecycle {
            Some(l) => Some(l.mutation_guard().await),
            None => None,
        };
        let generation = self.generation(id);
        let known = self.rows.read().unwrap().get(id).cloned();
        let removed = known.is_some();
        if known.is_none()
            && self.lifecycle.as_ref().is_some_and(|l| {
                l.record(id).is_some_and(|r| {
                    matches!(
                        r.phase,
                        crate::services::launch::agent_lifecycle::Phase::Preparing
                            | crate::services::launch::agent_lifecycle::Phase::Running
                    )
                })
            })
            && self.dismissals.allows(id, &generation)
        {
            bail!(
                "session launch has not reached the projection; retry close after its snapshot arrives"
            );
        }
        let mut daemon = "already-ended";
        let mut was_live = false;
        let mut label = None;
        if let Some(known) = known {
            let row = self.enrich(snapshots::compat(
                self.request("GET", format!("/sessions/{id}"), None).await?,
            ));
            crate::services::sessions::agent_ops::validate_close(&row)?;
            was_live = !crate::services::sessions::agent_ops::ended(&row);
            label = row.get("label").cloned();
            self.dismissals
                .dismiss(id, generation.clone(), self.enrich(known));
            self.rows.write().unwrap().remove(id);
            // Closed means gone from list_agents: it also leaves the shared
            // sidebar, or the evicted-row fill would list it again from
            // history. It stays in History.
            if let Some(open) = &self.roster.open {
                open.forget(id);
            }
            self.confirmed.forget(id);
            if let Some(wakes) = &self.wakes {
                wakes.forget(id);
            }
            self.queue_forget(id).await;
            if was_live {
                daemon = match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.request(
                        "POST",
                        format!("/sessions/{id}/signal"),
                        Some(json!({"signal":"SIGTERM"})),
                    ),
                )
                .await
                {
                    Ok(Ok(_)) => "stopped",
                    _ => "failed",
                };
            }
        }
        if let Some(tokens) = &self.tokens {
            let tokens = tokens.clone();
            let label = format!("session:{id}");
            tokio::task::spawn_blocking(move || {
                crate::auth::update_records(&tokens, |records| {
                    records.retain(|record| {
                        record.label != label
                            || (!generation.is_empty()
                                && record
                                    .metadata
                                    .get("generation")
                                    .is_some_and(|g| g != &Value::String(generation.clone())))
                    });
                    Ok(())
                })
            })
            .await
            .map_err(|e| anyhow!("session closed but token cleanup failed: {e}"))??;
        }
        let mut result = json!({"ok":true,"removed":removed,"wasLive":was_live,"daemon":daemon,"note":"The session is gone from list_agents. Its desktop pane remains the user's to close."});
        if let Some(label) = label {
            result["label"] = label;
        }
        Ok(result)
    }
    async fn reparent(&self, params: Value) -> Result<Value> {
        let from = segment(params["fromSessionId"].as_str().unwrap_or(""))?;
        let to = segment(params["toSessionId"].as_str().unwrap_or(""))?;
        if from == to {
            bail!("successor is already the parent");
        }
        let _mutation = self.mutations.lock().await;
        let _lineage = self
            .lineage
            .as_ref()
            .map(|s| s.manual_admission(&[from, to]))
            .transpose()?;
        let _known_successor = self
            .rows
            .read()
            .unwrap()
            .get(to)
            .cloned()
            .map(|r| self.enrich(r))
            .ok_or_else(|| anyhow!("successor is not a known live manager"))?;
        let successor = self.enrich(snapshots::compat(
            self.request("GET", format!("/sessions/{to}"), None).await?,
        ));
        if crate::services::sessions::agent_ops::ended(&successor)
            || successor["isWakeTarget"] != true
            || successor["hub"].as_str().is_some_and(|h| !h.is_empty())
        {
            bail!("successor must be a live local manager");
        }
        let lifecycle = self
            .lifecycle
            .as_ref()
            .ok_or_else(|| anyhow!("launch metadata unavailable"))?;
        if let Some(history) = &self.history {
            let history = history.clone();
            let from = from.to_owned();
            let to = to.to_owned();
            tokio::task::spawn_blocking(move || history.adopt(&from, &to)).await??;
        }
        let live: std::collections::BTreeSet<String> = self
            .rows
            .read()
            .unwrap()
            .iter()
            .filter(|(_, r)| !crate::services::sessions::agent_ops::ended(r))
            .map(|(id, _)| id.clone())
            .collect();
        let mut planned: Vec<String> = lifecycle
            .records()
            .into_iter()
            .filter(|(id, r)| {
                id != to
                    && r.metadata["parentSessionId"] == from
                    && (live.contains(id)
                        || r.phase == crate::services::launch::agent_lifecycle::Phase::Preparing)
            })
            .map(|(id, _)| id)
            .collect();
        for (id, row) in self.rows.read().unwrap().iter() {
            if id != to
                && row["parentSessionId"] == from
                && !crate::services::sessions::agent_ops::ended(row)
                && row["hub"].as_str().is_none_or(str::is_empty)
                && !planned.contains(id)
            {
                planned.push(id.clone());
            }
        }
        // Commit the overlay before awaiting lifecycle persistence: after task
        // adoption, any interrupted metadata write must converge on the new owner.
        if let Some(lineage) = &self.lineage {
            lineage.note_manual_reparent(from, to, &planned, successor)?;
        }
        let mut changed = lifecycle.reparent_current_children(from, to, &live).await?;
        let mut moved = Vec::new();
        {
            let mut rows = self.rows.write().unwrap();
            for (id, row) in rows.iter_mut() {
                if id != to
                    && row["hub"].as_str().is_none_or(str::is_empty)
                    && (changed.contains(id) || row["parentSessionId"] == from)
                    && !crate::services::sessions::agent_ops::ended(row)
                {
                    row["parentSessionId"] = json!(to);
                    moved.push(id.clone());
                    if !changed.contains(id) {
                        changed.push(id.clone());
                    }
                }
            }
        }
        let pending: Vec<_> = changed
            .into_iter()
            .filter(|id| !moved.contains(id))
            .collect();
        Ok(
            json!({"moved":moved,"pending":pending,"note":"Task ownership and local worker parentage transferred to the successor."}),
        )
    }
    async fn call(&self, method: &str, mut params: Value) -> Result<Value> {
        params::validate(method, &mut params)?;
        if method == "agents.orphans" {
            let mut rows: Vec<_> = self
                .rows
                .read()
                .unwrap()
                .values()
                .cloned()
                .map(|r| self.enrich(r))
                .collect();
            rows.extend(self.dismissals.tombstones());
            return Ok(crate::services::sessions::agent_ops::orphans(&rows));
        }
        if method == "agents.close" {
            return self.close_agent(params).await;
        }
        if method == "agents.reparent" {
            return self.reparent(params).await;
        }

        if matches!(method, "agents.list" | "sessions.snapshots") {
            let ctx = self.roster.ctx();
            let now = time::OffsetDateTime::now_utc();
            let (mut rows, resident): (Vec<Value>, std::collections::BTreeSet<String>) = {
                let held = self.rows.read().unwrap();
                (
                    held.values()
                        .filter(|row| crate::services::sessions::roster::listed(row, &ctx, now))
                        .cloned()
                        .collect(),
                    held.keys().cloned().collect(),
                )
            };
            // Sidebar sessions the engine no longer holds in memory.
            rows.extend(
                self.evicted
                    .listed(&resident)
                    .into_iter()
                    .filter(|row| crate::services::sessions::roster::listed(row, &ctx, now))
                    // A closed (dismissed) session is never resurrected.
                    .filter(|row| {
                        row["session_id"]
                            .as_str()
                            .or_else(|| row["sessionId"].as_str())
                            .is_some_and(|id| self.dismissals.allows(id, &self.generation(id)))
                    }),
            );
            let mut rows: Vec<Value> = rows.into_iter().map(|row| self.enrich(row)).collect();
            rows.extend(self.remote_proxies.read().unwrap().values().cloned());
            return Ok(Value::Array(rows));
        }
        if method == "sessions.snapshot" {
            if let Some(row) = self
                .remote_proxies
                .read()
                .unwrap()
                .get(params["sessionId"].as_str().unwrap_or(""))
                .cloned()
            {
                return Ok(row);
            }
        }
        let id = segment(params["sessionId"].as_str().unwrap_or(""))?;
        let root = format!("/sessions/{id}");
        match method {
            "sessions.snapshot" => {
                if let Some(row) = self.remote_proxies.read().unwrap().get(id).cloned() {
                    return Ok(row);
                }
                if let Some(row) = self.rows.read().unwrap().get(id).cloned() {
                    return Ok(self.enrich(row));
                }
                Ok(self.enrich(snapshots::compat(self.request("GET", root, None).await?)))
            }
            "sessions.transcript" => {
                let mut path = format!("{root}/transcript");
                if let Some(cwd) = params["cwd"].as_str().filter(|s| !s.is_empty()) {
                    path.push('?');
                    path.push_str(
                        &url::form_urlencoded::Serializer::new(String::new())
                            .append_pair("cwd", cwd)
                            .finish(),
                    );
                }
                self.request("GET", path, None).await
            }
            "sessions.conversation" => {
                let path = format!("{root}/conversation{}", conversation_query(&params));
                self.request("GET", path, None).await
            }
            "sessions.subagentConversation" => {
                self.request(
                    "GET",
                    format!(
                        "{root}/subagents/{}/conversation",
                        segment(params["agentId"].as_str().unwrap_or(""))?
                    ),
                    None,
                )
                .await
            }
            // A background task's log, read by claudemon from the CLI-named
            // output file of THAT task on THAT session. The caller names ids
            // only; claudemon resolves (and confines) the path.
            "sessions.taskOutput" => {
                let task = task_segment(&params)?;
                self.request(
                    "GET",
                    format!("{root}/tasks/{task}/output{}", task_output_query(&params)),
                    None,
                )
                .await
            }
            // Stop one background task through the CLI's own `stop_task`
            // control request; claudemon returns the CLI's verdict.
            "sessions.taskStop" => {
                let task = task_segment(&params)?;
                self.request("POST", format!("{root}/tasks/{task}/stop"), Some(json!({})))
                    .await
            }
            "agents.sendMessage" => {
                // Validated in `params`; absent (or null) is a plain steer.
                let delivery = params["delivery"]
                    .as_str()
                    .and_then(claudemon::session::Delivery::from_wire)
                    .unwrap_or_default();
                // Uploads only: anything else is refused before a send.
                let images = send::confined_images_off_thread(&params["images"]).await?;
                self.send_message(
                    id,
                    params["text"].as_str(),
                    delivery,
                    params["fromSessionId"].as_str(),
                    None,
                    &images,
                )
                .await
                .into_result()
            }
            "claude.approve" => {
                let decision = params["decision"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow!(
                            "claude.approve requires {{ sessionId, decision: 'yes'|'no'|'always' }}"
                        )
                    })?;
                let mut payload = json!({"decision":decision});
                if let Some(reason) = params["reason"]
                    .as_str()
                    .filter(|reason| !reason.is_empty())
                {
                    payload["reason"] = reason.into();
                }
                // `alwaysOption`: the `pendingApproval.alwaysOptions[].id` the
                // user picked — only with `decision:"yes"`, so the legacy
                // `"always"` can never be widened into a session grant.
                // `requestId`: the card the user saw (`pendingRequestId`).
                // claudemon refuses either when the card on screen differs.
                if let Some(option) = params["alwaysOption"]
                    .as_str()
                    .filter(|option| !option.is_empty())
                {
                    if decision != "yes" {
                        bail!("claude.approve alwaysOption requires decision 'yes'");
                    }
                    payload["alwaysOption"] = option.into();
                }
                if let Some(request) = params["requestId"]
                    .as_str()
                    .filter(|request| !request.is_empty())
                {
                    payload["requestId"] = request.into();
                }
                self.request("POST", format!("{root}/approve"), Some(payload))
                    .await?;
                Ok(json!({"ok":true}))
            }
            "claude.signal" => {
                let signal = params["signal"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("claude.signal requires {{ sessionId, signal }}"))?;
                let reply = self
                    .request(
                        "POST",
                        format!("{root}/signal"),
                        Some(json!({"signal":signal})),
                    )
                    .await?;
                Ok(signal_result(&reply))
            }
            // Refresh the session's MCP server list from the provider (Claude
            // `mcp_status`, Codex `mcpServerStatus/list`); the snapshot's
            // `mcpServers` follows.
            "sessions.mcpStatus" => {
                let reply = self
                    .request("POST", format!("{root}/mcp-status"), Some(json!({})))
                    .await?;
                Ok(json!({"ok":true,"mcpServers":reply["mcp_servers"]}))
            }
            "claude.mcpReconnect" => {
                let server = params["server"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow!("claude.mcpReconnect requires {{ sessionId, server }}")
                    })?;
                self.request(
                    "POST",
                    format!("{root}/mcp-reconnect"),
                    Some(json!({"server":server})),
                )
                .await?;
                Ok(json!({"ok":true,"server":server}))
            }
            // `ok` is the CLI accepting the setting; whether fast mode is ON
            // is the snapshot's `fastMode`, as the CLI reports it.
            "claude.setFastMode" => {
                let enabled = params["enabled"].as_bool().ok_or_else(|| {
                    anyhow!("claude.setFastMode requires {{ sessionId, enabled }}")
                })?;
                self.request(
                    "POST",
                    format!("{root}/fast-mode"),
                    Some(json!({"enabled":enabled})),
                )
                .await?;
                Ok(json!({"ok":true,"enabled":enabled}))
            }
            "claude.gate" => {
                self.request(
                    "POST",
                    format!("{root}/gate"),
                    Some(json!({"on":params["on"].as_bool().unwrap_or(false)})),
                )
                .await
            }
            // Conversation-history controls, carried out by the session's own
            // driver through its provider's protocol; claudemon answers
            // `{ok, result}` with the provider's own result object. The two
            // "go back" actions are distinct on purpose: rewindFiles restores
            // FILES to a user message (Claude), revert drops TURNS (Codex).
            "claude.compact" => {
                let mut payload = json!({});
                if let Some(text) = params["instructions"].as_str().filter(|t| !t.is_empty()) {
                    payload["instructions"] = json!(text);
                }
                self.request("POST", format!("{root}/compact"), Some(payload))
                    .await
            }
            "claude.rewindFiles" => {
                self.request(
                    "POST",
                    format!("{root}/rewind-files"),
                    Some(json!({
                        "user_message_id": params["userMessageId"],
                        "dry_run": params["preview"].as_bool().unwrap_or(false),
                    })),
                )
                .await
            }
            "claude.revert" => {
                let mut payload = json!({});
                for (wire, key) in [
                    ("user_message_id", "userMessageId"),
                    ("before_turn_id", "beforeTurnId"),
                ] {
                    if let Some(id) = params[key].as_str().filter(|id| !id.is_empty()) {
                        payload[wire] = json!(id);
                    }
                }
                self.request("POST", format!("{root}/revert"), Some(payload))
                    .await
            }
            "claude.answer" => {
                let option = params["option"].as_i64();
                let text = params["text"].as_str();
                let answers = params["answers"].as_array();
                if option.is_none() && text.is_none() && answers.is_none_or(Vec::is_empty) {
                    bail!("claude.answer requires one of {{ option, text, answers }}");
                }
                let row = self.request("GET", root.clone(), None).await?;
                // An MCP server's question on a PTY session is parked by the
                // engine itself (it holds the CLI's `Elicitation` hook open
                // and answers through it), so it is answered structurally
                // like a stream card. Typing the answers into the terminal
                // instead submitted them as prompts and left the MCP server
                // waiting. Only the engine sets the per-question mark.
                let elicitation = row["pending"]["questions"]
                    .as_array()
                    .is_some_and(|questions| {
                        !questions.is_empty()
                            && questions
                                .iter()
                                .all(|q| q["elicitation"].as_str().is_some_and(|s| !s.is_empty()))
                    });
                if row["transport"] == "stream" || elicitation {
                    let mut payload = params.clone();
                    payload.as_object_mut().unwrap().remove("sessionId");
                    self.request("POST", format!("{root}/answer"), Some(payload))
                        .await?;
                } else {
                    let texts = if let Some(option) = option {
                        vec![option.to_string()]
                    } else if let Some(text) = text {
                        vec![text.into()]
                    } else {
                        answers
                            .unwrap()
                            .iter()
                            .map(|v| {
                                v.as_str()
                                    .map(str::to_owned)
                                    .ok_or_else(|| anyhow!("answer must be text"))
                            })
                            .collect::<Result<Vec<_>>>()?
                    };
                    for text in texts {
                        self.request(
                            "POST",
                            format!("{root}/input"),
                            Some(json!({"text":format!("{text}\r"), "newline": false})),
                        )
                        .await?;
                    }
                }
                Ok(json!({"ok":true}))
            }
            _ => bail!("unknown session method"),
        }
    }
}

/// `claude.signal`'s result: `{ok}`, plus the interrupt receipt a Claude
/// stream SIGINT reports — `interrupt: {supported, stillQueued, cancelled}`
/// (uuids of OUR messages; `stillQueued` ones run after the interrupt and must
/// never be resent), or `interrupt: null` when the CLI sent none in time.
fn signal_result(reply: &Value) -> Value {
    let mut result = json!({"ok":true});
    match reply.get("interrupt") {
        Some(Value::Object(receipt)) => {
            result["interrupt"] = json!({
                "supported": receipt.get("supported").cloned().unwrap_or(json!(false)),
                "stillQueued": receipt.get("still_queued").cloned().unwrap_or(json!([])),
                "cancelled": receipt.get("cancelled").cloned().unwrap_or(json!([])),
            });
        }
        Some(Value::Null) => result["interrupt"] = Value::Null,
        _ => {}
    }
    if let Some(error) = reply.get("interrupt_error").filter(|e| !e.is_null()) {
        result["interruptError"] = error.clone();
    }
    result
}

#[cfg(test)]
mod deferred_history_tests {
    use super::*;

    #[test]
    fn metrics_churn_waits_but_lifecycle_records_at_once_and_drop_flushes() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let cwd = crate::services::platform::paths::canonicalize(&project).unwrap();
        let cwd = cwd.to_str().unwrap();
        let path = dir.path().join("history.json");
        let store =
            Arc::new(crate::services::fleet::task_store::TaskStore::open(path.clone()).unwrap());
        let receipt = store
            .accept(
                json!({"owner":{"sessionId":"manager","cwd":cwd,"isWakeTarget":true,"status":"active"},
                    "sessionId":"worker","projectCwd":cwd,"executionCwd":cwd}),
                || Ok(()),
            )
            .unwrap()
            .unwrap();
        let task = receipt["taskId"].as_str().unwrap().to_owned();
        let tokens = |store: &crate::services::fleet::task_store::TaskStore| {
            store.task(&task).unwrap().unwrap()["attempts"][0]["metrics"]["inputTokens"].clone()
        };
        let row = |status: &str, input: u64| {
            json!({"sessionId":"worker","status":status,"ambientState":"busy",
                "statusLine":{"totalInputTokens":input}})
        };
        let mut deferred = DeferredHistory::new(Some(store.clone() as Arc<dyn TaskHistory>));
        assert!(deferred.urgent(&row("active", 1)));
        store.observe_batch(&[row("active", 1)]).unwrap();
        let written = std::fs::read(&path).unwrap();
        assert!(!deferred.urgent(&row("active", 2)));
        assert!(!deferred.urgent(&row("active", 3)));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            written,
            "metrics wrote early"
        );
        drop(deferred);
        assert_eq!(tokens(&store), 3, "final metrics lost on stop");
        let mut deferred = DeferredHistory::new(Some(store.clone() as Arc<dyn TaskHistory>));
        assert!(deferred.urgent(&row("active", 3)));
        assert!(!deferred.urgent(&row("active", 4)));
        assert!(deferred.urgent(&row("ended", 4)), "transition deferred");
        assert!(deferred.pending.is_empty());
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test]
    fn signal_results_carry_the_interrupt_receipt_in_camel_case() {
        assert_eq!(
            signal_result(&json!({"ok":true,"signal":"SIGTERM"})),
            json!({"ok":true})
        );
        assert_eq!(
            signal_result(
                &json!({"ok":true,"interrupt":{"supported":true,"still_queued":["u1"],"cancelled":[]}})
            ),
            json!({"ok":true,"interrupt":{"supported":true,"stillQueued":["u1"],"cancelled":[]}})
        );
        assert_eq!(
            signal_result(&json!({"ok":true,"interrupt":null,"interrupt_error":"no"})),
            json!({"ok":true,"interrupt":null,"interruptError":"no"})
        );
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::Options;
    struct NoPreparation;
    impl crate::services::launch::agent_lifecycle::LaunchPreparation for NoPreparation {
        fn prepare<'a>(
            &'a self,
            _: &'a mut crate::services::launch::spawn_plan::Plan,
            _: &'a str,
        ) -> crate::services::launch::agent_lifecycle::Operation<'a, ()> {
            Box::pin(async { bail!("test does not launch providers") })
        }
        fn revoke<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> crate::services::launch::agent_lifecycle::Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    #[tokio::test]
    async fn typed_lag_reloads_canonical_terminal_state_without_importing_history() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        let client = engine.client();
        let mut actual_updates = client.subscribe()?;
        let hub = crate::Hub::start(Options::default())?;
        hub.ready().await?;
        let viewer = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = viewer.events();
        viewer.topics(["agent.snapshot".into()].into()).await?;
        let rows = Arc::new(RwLock::new(BTreeMap::new()));
        let journal = dir.path().join("launches.json");
        std::fs::write(
            &journal,
            serde_json::to_vec(&json!({"owned-fast":{
                "generation":"owned-life", "provider":"claude", "cwd":dir.path(),
                "metadata":{"label":"Owned fast worker"}, "phase":"running",
                "revocationPending":false, "receipt":null
            }}))?,
        )?;
        let lifecycle = crate::services::launch::agent_lifecycle::Lifecycle::open(
            journal,
            Arc::new(client.clone()),
            Arc::new(NoPreparation),
        )?;
        let service = Arc::new(Sessions {
            pull_requests: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            mutations: tokio::sync::Mutex::new(()),
            engine: client.clone(),
            rows: rows.clone(),
            remote_proxies: Default::default(),
            roster: Default::default(),
            hub: hub.handle(),
            lifecycle: Some(lifecycle.clone()),
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: None,
            workflow_artifacts: None,
            enrichers: {
                let mut enrichers = snapshots::SnapshotEnrichers::default();
                enrichers.register(lifecycle);
                enrichers
            },
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            evicted: Default::default(),
        });
        let http = reqwest::Client::new();
        for (id, event) in [("worker", "SessionStart"), ("worker", "UserPromptSubmit")] {
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":id,"cwd":dir.path()}))
                .send()
                .await?
                .error_for_status()?;
        }
        service.seed(false).await?;
        assert!(rows.read().unwrap().contains_key("worker"));
        assert!(events.try_recv().is_err(), "initial seed must be silent");
        for (id, event) in [
            ("worker", "SessionEnd"),
            ("old-history", "SessionStart"),
            ("old-history", "SessionEnd"),
            ("owned-fast", "SessionStart"),
            ("owned-fast", "SessionEnd"),
        ] {
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":id,"cwd":dir.path()}))
                .send()
                .await?
                .error_for_status()?;
        }
        let raw = service
            .request(
                "GET",
                "/sessions?include_archived=true&include_empty=true".into(),
                None,
            )
            .await?;
        assert!(
            raw.as_array()
                .unwrap()
                .iter()
                .any(|r| r["session_id"] == "old-history" && r["mode"] == "stopped")
        );
        // A bounded typed receiver has genuinely lost an edge. Its final queued
        // frame is deliberately stale: the observer must GET authoritative state.
        let stale = tokio::time::timeout(std::time::Duration::from_secs(2), actual_updates.recv())
            .await??;
        let (updates, receiver) = broadcast::channel(1);
        for _ in 0..4 {
            updates.send(stale.clone())?;
        }
        let observer = tokio::spawn(service.clone().observe(receiver));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let event = events.recv().await?;
                if event
                    .data
                    .as_ref()
                    .is_some_and(|r| r["sessionId"] == "worker" && r["status"] == "ended")
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await??;
        assert!(!rows.read().unwrap().contains_key("old-history"));
        assert_eq!(rows.read().unwrap()["worker"]["status"], "ended");
        assert_eq!(
            rows.read().unwrap()["owned-fast"]["status"],
            "ended",
            "owned launch cannot disappear when both lifecycle edges were lost"
        );
        observer.abort();
        let _ = observer.await;
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn queued_updates_for_one_session_refresh_it_once() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        let client = engine.client();
        let mut actual_updates = client.subscribe()?;
        let hub = crate::Hub::start(Options::default())?;
        hub.ready().await?;
        let viewer = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = viewer.events();
        viewer.topics(["agent.snapshot".into()].into()).await?;
        let service = Arc::new(Sessions {
            pull_requests: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            mutations: tokio::sync::Mutex::new(()),
            engine: client.clone(),
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: Default::default(),
            hub: hub.handle(),
            lifecycle: None,
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: None,
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            evicted: Default::default(),
        });
        reqwest::Client::new()
            .post(format!("http://{}/hook", ready.hook_addr))
            .json(&json!({"hook_event_name":"SessionStart","session_id":"worker","cwd":dir.path()}))
            .send()
            .await?
            .error_for_status()?;
        let update = tokio::time::timeout(std::time::Duration::from_secs(2), actual_updates.recv())
            .await??;
        let (updates, receiver) = broadcast::channel(16);
        for _ in 0..8 {
            updates.send(update.clone())?;
        }
        let observer = tokio::spawn(service.clone().observe(receiver));
        let snapshot =
            tokio::time::timeout(std::time::Duration::from_secs(3), events.recv()).await??;
        assert_eq!(snapshot.data.unwrap()["sessionId"], "worker");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), events.recv())
                .await
                .is_err(),
            "a burst for one session published more than one snapshot"
        );
        observer.abort();
        let _ = observer.await;
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    /// docs/session-roster.md: a layout that omits a session no longer
    /// swallows its stopped transition (the session is on the sidebar, marked
    /// ended before the stop is published), and a starting stream session is
    /// published marked `starting`.
    #[tokio::test]
    async fn roster_publishes_uncurated_ends_and_starting_sessions() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        engine.ready().await?;
        let client = engine.client();
        let hub = crate::Hub::start(Options::default())?;
        hub.ready().await?;
        let viewer = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = viewer.events();
        viewer.topics(["agent.snapshot".into()].into()).await?;
        let layout = Arc::new(RwLock::new(
            json!({"version":1,"data":{"agents":[{"sessionId":"curated-other"}]}}),
        ));
        let open = Arc::new(crate::services::sessions::session_open::SessionOpen::open(
            None, None, None, None,
        ));
        let service = Arc::new(Sessions {
            pull_requests: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            mutations: tokio::sync::Mutex::new(()),
            engine: client.clone(),
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: crate::services::sessions::roster::Sources {
                upstream_layout: Some(layout),
                open: Some(open.clone()),
                ..Default::default()
            },
            hub: hub.handle(),
            lifecycle: None,
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: None,
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            evicted: Default::default(),
        });
        let now = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)?;
        service
            .publish(snapshots::compat(json!({
                "session_id":"ended-uncurated","mode":"input","updated_at":now
            })))
            .await?;
        let live = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await??
            .data
            .unwrap();
        assert_eq!(live["mode"], "input");
        service
            .publish(snapshots::compat(json!({
                "session_id":"ended-uncurated","mode":"stopped","updated_at":now
            })))
            .await?;
        let ended = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await??
            .data
            .unwrap();
        assert_eq!(ended["sessionId"], "ended-uncurated");
        assert_eq!(ended["mode"], "stopped");
        let doc = open.get();
        assert!(doc["open"].get("ended-uncurated").is_some());
        assert!(doc["ended"].get("ended-uncurated").is_some());
        // Never seen live and not on the sidebar: no event at all.
        service
            .publish(snapshots::compat(json!({
                "session_id":"stranger","mode":"stopped","updated_at":now
            })))
            .await?;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv())
                .await
                .is_err()
        );
        service
            .publish(snapshots::compat(json!({
                "session_id":"starting","mode":"unknown","transport":"stream"
            })))
            .await?;
        let starting = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await??
            .data
            .unwrap();
        assert_eq!(starting["sessionId"], "starting");
        assert_eq!(starting["starting"], true);
        // A Claude PTY row in `unknown` may be a shell: still not published.
        service
            .publish(snapshots::compat(json!({
                "session_id":"maybe-shell","mode":"unknown","transport":"pty"
            })))
            .await?;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv())
                .await
                .is_err()
        );
        // A sidebar session the engine evicted from memory stays listed from
        // its history row; a sidebar id the engine has never heard of (404)
        // is not listed.
        open.set(json!({"sessionId":"evicted-old","open":true}))?;
        open.set(json!({"sessionId":"never-existed","open":true}))?;
        let resident: std::collections::BTreeSet<String> =
            service.rows.read().unwrap().keys().cloned().collect();
        service
            .evicted
            .fill(open.version(), &open.ids(), &resident, |id| async move {
                if id == "evicted-old" {
                    Ok(
                        json!({"session_id":"evicted-old","mode":"stopped","history":true,
                              "updated_at":"2026-01-01T00:00:00Z"}),
                    )
                } else {
                    Err(anyhow!("not this fake's id"))
                }
            })
            .await;
        // The real engine answers the unknown id with a 404.
        service.fill_evicted().await;
        let listed = service.call("sessions.snapshots", json!({})).await?;
        let ids: Vec<&str> = listed
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["sessionId"].as_str())
            .collect();
        assert!(ids.contains(&"evicted-old"), "{ids:?}");
        assert!(!ids.contains(&"never-existed"), "{ids:?}");
        let evicted = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == "evicted-old")
            .unwrap();
        assert_eq!(evicted["mode"], "stopped");
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }
}

/// A background-task id as claudemon mints them (short alphanumerics). It
/// becomes one URL path segment, so anything else is refused here.
fn task_segment(params: &Value) -> Result<&str> {
    let id = params["taskId"].as_str().unwrap_or("");
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("invalid task identifier");
    }
    Ok(id)
}

/// claudemon task-output query for `offset` (resume a follow) / `maxBytes` /
/// `source` (`redirect`: the file the command redirects into).
fn task_output_query(params: &Value) -> String {
    let query: Vec<String> = [
        params["source"]
            .as_str()
            .filter(|s| *s == "redirect")
            .map(|s| format!("source={s}")),
        params["offset"].as_u64().map(|o| format!("offset={o}")),
        params["maxBytes"]
            .as_u64()
            .filter(|m| *m > 0)
            .map(|m| format!("max={m}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    }
}

#[cfg(test)]
mod task_query_tests {
    use super::{task_output_query, task_segment};
    use serde_json::json;

    #[test]
    fn task_ids_are_one_plain_segment() {
        assert_eq!(
            task_segment(&json!({"taskId":"bgznz35pp"})).unwrap(),
            "bgznz35pp"
        );
        for bad in [
            json!({}),
            json!({"taskId":""}),
            json!({"taskId":"../x"}),
            json!({"taskId":"a/b"}),
            json!({"taskId":"a.b"}),
            json!({"taskId":7}),
            json!({"taskId":"a".repeat(65)}),
        ] {
            assert!(task_segment(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn forwards_offset_and_max() {
        assert_eq!(task_output_query(&json!({})), "");
        assert_eq!(task_output_query(&json!({"offset":0})), "?offset=0");
        assert_eq!(
            task_output_query(&json!({"offset":9,"maxBytes":4096})),
            "?offset=9&max=4096"
        );
        assert_eq!(task_output_query(&json!({"maxBytes":0})), "");
        assert_eq!(
            task_output_query(&json!({"source":"redirect","offset":4})),
            "?source=redirect&offset=4"
        );
        assert_eq!(task_output_query(&json!({"source":"task"})), "");
    }
}

/// claudemon `/conversation` query for `sinceSeq` / `limit`. `limit` asks for
/// the newest N items; the reply's `window_first_seq` says whether older
/// retained items remain.
/// `beforeSeq` pages back: the `limit` items older than that sequence.
/// `resultChars` clips each tool result and command output in the reply, for
/// a client that would only discard the rest.
fn conversation_query(params: &Value) -> String {
    let query: Vec<String> = [
        params["sinceSeq"]
            .as_i64()
            .map(|since| format!("since={since}")),
        params["limit"]
            .as_u64()
            .filter(|limit| *limit > 0)
            .map(|limit| format!("limit={limit}")),
        params["beforeSeq"]
            .as_u64()
            .map(|before| format!("before={before}")),
        params["resultChars"]
            .as_u64()
            .filter(|chars| *chars > 0)
            .map(|chars| format!("result_chars={chars}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    }
}

#[cfg(test)]
mod conversation_query_tests {
    use super::conversation_query;
    use serde_json::json;

    #[test]
    fn forwards_since_and_limit() {
        assert_eq!(conversation_query(&json!({})), "");
        assert_eq!(conversation_query(&json!({"sinceSeq":4})), "?since=4");
        assert_eq!(conversation_query(&json!({"limit":200})), "?limit=200");
        assert_eq!(
            conversation_query(&json!({"sinceSeq":4,"limit":200})),
            "?since=4&limit=200"
        );
        assert_eq!(conversation_query(&json!({"limit":0})), "");
        assert_eq!(
            conversation_query(&json!({"limit":200,"resultChars":4000})),
            "?limit=200&result_chars=4000"
        );
        assert_eq!(conversation_query(&json!({"resultChars":0})), "");
        assert_eq!(
            conversation_query(&json!({"beforeSeq":41,"limit":200,"resultChars":4000})),
            "?limit=200&before=41&result_chars=4000"
        );
    }
}
