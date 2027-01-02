//! Session service over claudemon's in-process API and typed update stream.
mod carry_over;
mod codex;
mod finishing;
pub(crate) mod fleet_list;
mod handlers;
mod pace;
mod params;
mod pull_request_watch;
mod pull_requests;
mod queue;
mod references;
mod send;
mod sent;
pub(crate) use send::resume_params;
mod sidebar_fill;
mod ticket_decisions;
mod ticket_watch;
pub(crate) mod titles;
mod unstick;
mod usage_fill;
mod watch;
use crate::services::sessions::row::{SessionRow, SessionRows};
use crate::services::sessions::{
    fleet_hooks::{FleetHooks, ManagerLineage, TaskHistory, WakeObserver, WorkflowRows},
    snapshots,
};
use crate::{Handle, Registrar, protocol::Event};
use anyhow::{Result, anyhow, bail};
use claudemon::{
    daemon::embedded::{Command, CommandRejected, EmbeddedClient},
    session::store::SessionUpdate,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::broadcast;
use workspacer_kernel::SessionId;

struct Sessions {
    dismissals: crate::services::sessions::agent_ops::Dismissals,
    confirmed: Arc<crate::services::sessions::live_controls::ConfirmedControls>,
    tokens: Option<std::path::PathBuf>,
    config_dir: Option<std::path::PathBuf>,
    /// What `~` in a profile's folder means.
    home_dir: std::path::PathBuf,
    mutations: tokio::sync::Mutex<()>,
    /// Held while a snapshot is built and published, so one built before a
    /// change (a queued message, a link) cannot go out after the change's
    /// own: clients keep the last they were sent.
    publishing: tokio::sync::Mutex<()>,
    engine: EmbeddedClient,
    rows: crate::services::Rows,
    remote_proxies: crate::services::Rows,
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
    /// The resumes of stopped sessions messages started (see
    /// `send::resume_stopped`).
    idle_resumes: send::Resumes,
    /// Messages sent under their caller's UUID (see `sent`).
    sent: Arc<sent::Sent>,
    /// Pull request links (see `pull_requests`).
    pull_requests: Option<Arc<crate::services::workspace::pull_requests::Service>>,
    /// The ticket changes agents proposed (see `ticket_decisions`).
    ticket_proposals: Option<Arc<crate::services::workspace::tickets::proposals::Proposals>>,
    /// Tickets, pull requests and links attached to sessions (see `references`).
    references: Option<Arc<crate::services::sessions::session_references::SessionReferences>>,
    /// Sidebar sessions claudemon evicted from memory (see `sidebar_fill`).
    evicted: Arc<sidebar_fill::Evicted>,
    /// Sessions whose usage is still to be read (see `usage_fill`).
    usage_pending: usage_fill::Pending,
    /// Sessions whose turn ended, for the link watch.
    turn_ends: watch::TurnEnds,
    /// Sessions to move to Done once their pull request is merged.
    finishing: finishing::Finishing,
    /// What is done to a session, in its chat (see `chat_items`).
    chat_items: Arc<crate::services::sessions::chat_items::ChatItems>,
}

/// What of a session's messages and its row says that it is still needed.
fn wanted(service: &Arc<Sessions>, services: &crate::services::Services) {
    if let Some(directory) = &services.host.data_dir {
        let wanted = &services.wanted;
        wanted.add_file("the queued messages", directory.join("message-queues.json"));
        wanted.add_file("the sent messages", directory.join("sent-messages.json"));
    }
    let (queue, sent) = (service.queue.clone(), service.sent.clone());
    services
        .wanted
        .add("the queued messages", move || Ok(queue.unsent()));
    services
        .wanted
        .add("the sent messages", move || Ok(sent.unanswered()));
    let weak = Arc::downgrade(service);
    services.wanted.add("the sessions being resumed", move || {
        let service = weak.upgrade();
        Ok(service.map_or_else(Default::default, |s| s.idle_resumes.under_way()))
    });
    let (rows, proxies) = (service.rows.clone(), service.remote_proxies.clone());
    services.wanted.add("the running sessions", move || {
        let rows = rows.read().unwrap();
        let running = rows.iter().filter(|(_, row)| {
            !crate::services::sessions::roster::ended(row)
                || !row["pendingApproval"].is_null()
                || !row["pendingQuestions"].is_null()
        });
        let mut ids: std::collections::BTreeSet<String> =
            running.map(|(id, _)| id.to_string()).collect();
        ids.extend(proxies.read().unwrap().keys().map(ToString::to_string));
        Ok(ids)
    });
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
        sent: Arc::new(sent::Sent::open(
            options
                .data_dir
                .as_ref()
                .map(|directory| directory.join("sent-messages.json")),
        )),
        evicted: Default::default(),
        usage_pending: Default::default(),
        turn_ends: Default::default(),
        finishing: finishing::Finishing::new(
            services
                .view_sets
                .as_ref()
                .map(|sets| (sets.triage.clone(), sets.archive.clone())),
        ),
        pull_requests: services.pull_requests.clone(),
        ticket_proposals: services.ticket_proposals.clone(),
        references: services.session_references(),
        titles: title_offers,
        chat_items: services.chat_items.clone(),
        workflow_artifacts: services.fleet_hooks.workflow_artifacts(),
        dismissals: Default::default(),
        confirmed: services.confirmed_controls.clone(),
        tokens: options.scoped_tokens.clone(),
        config_dir: options.config_dir.clone(),
        home_dir: options.home_dir.clone().unwrap_or_default(),
        mutations: tokio::sync::Mutex::new(()),
        publishing: Default::default(),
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
    let queue = service.queue.clone();
    services.forgetters.add("its queued messages", move |gone| {
        let queue = queue.clone();
        async move { queue.forget(&gone.id).await }
    });
    let sent = service.sent.clone();
    services.forgetters.add("its sent messages", move |gone| {
        let sent = sent.clone();
        async move { sent.forget(&gone.id).await }
    });
    wanted(&service, services);
    // Fleet's wakes, watches and progress notes go out through this send.
    let weak = Arc::downgrade(&service);
    service.fleet.attach_send(Arc::new(move |id, text| {
        let weak = weak.clone();
        Box::pin(async move {
            match weak.upgrade() {
                Some(service) => service.send_from_hub(&id, &text).await,
                None => crate::services::sessions::fleet_hooks::HubSent::Refused(anyhow!(
                    "the session service has stopped"
                )),
            }
        })
    }));
    // The Lookout's fleet picture lists what the sidebar lists, the rows
    // read from the engine's history included.
    if let Some(lookout) = service.fleet.lookout() {
        let weak = Arc::downgrade(&service);
        lookout.attach_retained(Arc::new(move || {
            weak.upgrade()
                .map(|service| service.retained_rows())
                .unwrap_or_default()
        }));
    }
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
    handlers::install(registrar, &service);
    // A provider switch moves what belongs to the conversation.
    if let Some(coordinator) = &services.spawn_coordinator {
        let weak = Arc::downgrade(&service);
        coordinator.set_carry_over(Arc::new(move |from, to| {
            let weak = weak.clone();
            Box::pin(async move {
                let service = weak
                    .upgrade()
                    .ok_or_else(|| anyhow!("the session service has stopped"))?;
                service.carry_over(&from, &to).await
            })
        }));
    }
    // `pr.create {sessionId}` links what it opened through Sessions' checks.
    if let Some(pull_requests) = &service.pull_requests {
        let weak = Arc::downgrade(&service);
        let refreshed = weak.clone();
        let tickets = weak.clone();
        pull_requests.set_ticket_lookup(Arc::new(move |cwd| {
            tickets
                .upgrade()
                .map(|service| service.tickets_in(cwd))
                .unwrap_or_default()
        }));
        pull_requests.set_refreshed(Arc::new(move |session| {
            if let Some(service) = refreshed.upgrade() {
                tokio::spawn(async move { service.pull_request_changed(&session).await });
            }
        }));
        pull_requests.set_opened_linker(Arc::new(move |session, pull_request, source, created| {
            let weak = weak.clone();
            Box::pin(async move {
                let service = weak
                    .upgrade()
                    .ok_or_else(|| anyhow!("the session service has stopped"))?;
                service
                    .link_opened_pull_request(session, pull_request, source, created)
                    .await
            })
        }));
    }
    // The titler shares the observer's task, so stopping the session service
    // (or dropping the runtime) also cancels any title call in flight.
    let titles =
        title_worker.map(|(utilities, offers)| service.clone().run_titles(utilities, offers));
    let queue_worker = queue_kicks.map(|kicks| service.clone().run_queue(kicks));
    // A site an agent waits for, and where a session was moved to, is on its
    // row at once.
    let marked = [
        ("browser question", services.site_asks.take_changes()),
        ("move", services.move_marks.take_changes()),
    ]
    .map(|(why, changes)| {
        let service = service.clone();
        async move {
            if let Some(mut changes) = changes {
                while let Some(id) = changes.recv().await {
                    service.republish(&id, why).await;
                }
            }
            // Only the end of the hub drops the other side.
            std::future::pending::<()>().await
        }
    });
    // What sessions are linked to is watched for as long as the session
    // service runs. It contains its own panics (see `watch`). Boxed: held by
    // value, its state is copied through every layer of this task's future
    // and overflowed a worker's stack in debug builds.
    let pace = Arc::<pace::Pace>::default();
    let link_watch = (service.pull_requests.is_some() || services.tickets.is_some()).then(|| {
        Box::pin(
            service
                .clone()
                .run_link_watch(services.tickets.clone(), pace.clone()),
        )
    });
    let decisions = service
        .ticket_proposals
        .clone()
        .map(|proposals| Box::pin(service.clone().run_ticket_decisions(proposals, pace)));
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
                match link_watch {
                    Some(watch) => watch.await,
                    None => std::future::pending().await,
                }
            };
            let decisions = async move {
                match decisions {
                    Some(decisions) => decisions.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                result = service.observe(updates) => result,
                _ = futures_util::future::join_all(marked) => bail!("row mark delivery stopped"),
                () = queue => bail!("message queue worker stopped"),
                () = watch => bail!("link watch stopped"),
                () = decisions => bail!("ticket decision delivery stopped"),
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
        let Some(id) = crate::services::sessions::row::SessionRow::new(row).id_wire() else {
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
    fn recorded_all(&mut self, rows: &SessionRows) {
        self.pending.clear();
        self.recorded.retain(|id, _| rows.contains_key(id.as_str()));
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

pub(super) fn segment(raw: &str) -> Result<&str> {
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
/// One session's updates in a burst, as its single refresh needs them.
struct Changed {
    id: String,
    started: bool,
    worked: bool,
}
/// Whether an engine update shows its session working, as a row's
/// `ambientState` would (`snapshots`).
fn at_work(state: &claudemon::session::SessionState) -> bool {
    use claudemon::session::SessionMode;
    match state.mode {
        SessionMode::Responding => true,
        SessionMode::Input => state.background_tasks > 0,
        _ => false,
    }
}

impl Sessions {
    /// Whether `id` is a remote hub's session: a proxied row, or a local row
    /// marked remote. Its mutations run on its owning hub.
    fn is_remote(&self, id: &str) -> bool {
        self.remote_proxies.read().unwrap().contains_key(id)
            || self
                .rows
                .read()
                .unwrap()
                .get(id)
                .is_some_and(|row| SessionRow::new(row).is_remote())
    }
    /// Whether `id` is a session here that the user has not closed. The
    /// projection follows the engine's updates, so a session can be real (a
    /// launch answered with its id, `sessions.snapshot` reads it) before its
    /// row is here: the engine decides then, as it does for the snapshot.
    /// One that ended without a row is history, not a session to act on.
    async fn known(&self, id: &str) -> Result<bool> {
        if self.rows.read().unwrap().contains_key(id) {
            return Ok(true);
        }
        let row = match self
            .request("GET", format!("/sessions/{}", segment(id)?), None)
            .await
        {
            Ok(row) => snapshots::compat(row),
            Err(error) if error.is::<CommandRejected>() => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(!SessionRow::new(&row).ended() && self.dismissals.allows(id, &self.generation(id)))
    }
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
        // Never held back to read transcripts: see `usage_fill`.
        let path = if publish {
            "/sessions?ready_usage=true&include_archived=true&include_empty=true"
        } else {
            "/sessions?ready_usage=true"
        };
        let raw = self.request("GET", path.into(), None).await?;
        step("inventory");
        let mut known: std::collections::BTreeSet<String> = self
            .rows
            .read()
            .unwrap()
            .keys()
            .map(SessionId::to_string)
            .collect();
        if let Some(lifecycle) = &self.lifecycle {
            // A host-owned launch can finish while both its start and end
            // notifications are lost, before its first projected row exists.
            known.extend(lifecycle.session_ids());
        }
        let array = raw
            .as_array()
            .ok_or_else(|| anyhow!("daemon session seed is not an array"))?;
        let mut rows = SessionRows::new();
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
                    let row = self.ready_row(row.clone());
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
            let row = SessionRow::new(&row);
            if !row.ended()
                && let Some(parent) = row.parent()
            {
                retained.insert(parent.into());
            }
        }
        step("rows");
        self.dismissals.retain_inventory(&retained);
        self.confirmed
            .retain(&rows.keys().map(SessionId::to_string).collect());
        {
            let mut announced = self.announced.lock().unwrap();
            for (id, row) in &rows {
                if crate::services::sessions::roster::live(row) {
                    announced.insert(id.to_string());
                }
            }
        }
        let old = std::mem::replace(&mut *self.rows.write().unwrap(), rows.clone());
        let mut observations: Vec<_> = rows.values().cloned().collect();
        for (id, row) in &old {
            if !rows.contains_key(id) {
                let mut row = row.clone();
                row["mode"] = json!("stopped");
                row["status"] = json!(workspacer_kernel::SessionStatus::Ended);
                observations.push(row);
            }
        }
        step("projected");
        self.record_history(observations).await;
        step("history");
        if !publish && let Some(wakes) = &self.wakes {
            wakes.prime(
                &rows
                    .values()
                    .cloned()
                    .map(|row| self.enrich(row))
                    .collect::<Vec<_>>(),
            );
        }
        step("primed");
        if publish {
            for (id, mut row) in old {
                if !rows.contains_key(&id) {
                    row["mode"] = json!("stopped");
                    row["status"] = json!(workspacer_kernel::SessionStatus::Ended);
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
                        .publish_wait(Event::new("sessions.snapshot", "brain", self.enrich(row)))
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
        let row = mark_lookout(self.fleet.as_ref(), row);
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
        let row = match &self.references {
            Some(references) => references.enrich(row),
            None => row,
        };
        let row = match &self.workflow_artifacts {
            Some(service) => service.enrich(row),
            None => row,
        };
        self.roster.mark(row)
    }
    /// The row of `id`, or what its launch record says of it.
    fn local_row(&self, id: &str) -> Value {
        let row = self.rows.read().unwrap().get(id).cloned();
        self.enrich(row.unwrap_or_else(|| json!({"sessionId": id})))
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
        let _order = self.publishing.lock().await;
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
        // That may have marked it ended.
        let row = self.roster.mark_paused(row);
        let id = crate::services::sessions::row::SessionRow::new(&row)
            .id_str()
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
                .publish_wait(Event::new("sessions.snapshot", "brain", row))
                .await?;
        }
        Ok(())
    }
    /// Publish the session's snapshot again after what the hub adds to its
    /// row changed (`what`, for the log).
    async fn republish(&self, id: &str, what: &str) {
        let _order = self.publishing.lock().await;
        let Some(row) = self.rows.read().unwrap().get(id).cloned() else {
            return;
        };
        let row = self.enrich(row);
        if self.listed(&row)
            && let Err(error) = self
                .hub
                .publish_wait(Event::new("sessions.snapshot", "brain", row))
                .await
        {
            eprintln!("{what} snapshot was not published: {error}");
        }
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
        // Beside the updates, not before them: a slow engine holds back
        // neither the live rows nor the list (`Evicted::wait_filled`).
        let first_fill = self.first_fill();
        tokio::pin!(first_fill);
        let mut filling = true;
        let (usage_done, mut usage_read) = tokio::sync::mpsc::unbounded_channel();
        let read_usage = self.read_pending_usage(usage_done);
        tokio::pin!(read_usage);
        loop {
            tokio::select! {
                () = &mut first_fill, if filling => filling = false,
                () = &mut read_usage => {}
                Some(id) = usage_read.recv() => self.usage_read(&id).await?,
                _ = sidebar_fill.tick(), if !filling && self.roster.open.is_some() => self.fill_evicted().await,
                _ = lifecycle_retry.tick(), if self.lifecycle.is_some() || self.history.is_some() => {
                    if let Some(lifecycle) = &self.lifecycle
                        && let Err(error) = lifecycle.reconcile_soon().await {
                            eprintln!("session credential reconciliation failed; will retry: {error}");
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
                        // Except to wakes: a turn that began and ended since
                        // the last read shows only in the updates themselves.
                        let mut batch: Vec<Changed> = Vec::new();
                        let mut lagged = false;
                        let mut next = Some(update);
                        while let Some(update) = next.take() {
                            let started = update.event == "SessionStart";
                            let worked = at_work(&update.state);
                            match batch.iter_mut().find(|p| p.id == update.session_id) {
                                Some(pending) => {
                                    pending.started |= started;
                                    pending.worked |= worked;
                                }
                                None => batch.push(Changed { id: update.session_id, started, worked }),
                            }
                            next = match updates.try_recv() {
                                Ok(update) => Some(update),
                                Err(broadcast::error::TryRecvError::Lagged(_)) => { lagged = true; None }
                                Err(_) => None,
                            };
                        }
                        for pending in &batch {
                            if pending.started { self.confirmed.forget(&pending.id); }
                        }
                        if lagged {
                            for pending in &batch { self.note_worked(pending); }
                            self.seed(true).await?;
                            continue;
                        }
                        for (at, pending) in batch.iter().enumerate() {
                            if self.refresh(pending, &mut deferred).await? { continue; }
                            for pending in &batch[at..] { self.note_worked(pending); }
                            self.seed(true).await?;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_))=>self.seed(true).await?,
                    Err(broadcast::error::RecvError::Closed)=>bail!("embedded session update stream closed"),
                }
            }
        }
    }
    /// The whole sidebar read once at startup, over as many passes as it
    /// takes, for the roster reads waiting on it.
    async fn first_fill(&self) {
        let ids = self.roster.open.as_ref().map_or(0, |open| open.ids().len());
        for _ in 0..ids.div_ceil(sidebar_fill::MAX_READS_PER_PASS) {
            self.fill_evicted().await;
        }
        self.evicted.set_filled();
    }
    /// Read sidebar ids missing from the projection from claudemon's
    /// permanent history, so they stay listed after in-memory eviction.
    async fn fill_evicted(&self) {
        let Some(open) = &self.roster.open else {
            return;
        };
        let version = open.version();
        let ids = open.ids();
        let resident: std::collections::BTreeSet<String> = self
            .rows
            .read()
            .unwrap()
            .keys()
            .map(ToString::to_string)
            .collect();
        let read = self
            .evicted
            .fill(version, &ids, &resident, |id| async move {
                self.request("GET", format!("/sessions/{}", segment(&id)?), None)
                    .await
            })
            .await;
        // Triage and the Lookout learn them as they learn the projection's
        // rows at startup: a stopped sidebar session is one this hub has,
        // and plainly does not wait on the user.
        if read.is_empty() {
            return;
        }
        let found: std::collections::BTreeSet<String> = read
            .iter()
            .filter_map(|row| SessionRow::new(row).id_wire().map(str::to_owned))
            .collect();
        // With what only this hub knows of them, their parents above all.
        let read: Vec<Value> = read.into_iter().map(|row| self.enrich(row)).collect();
        let open = open.clone();
        let shells = self.roster.shells();
        let _ = tokio::task::spawn_blocking(move || open.learn_rows(&read, &shells)).await;
        // Learned first, so no observer takes one for news.
        if self.evicted.answered() {
            self.announce_found(&found).await;
        }
    }
    /// Tell clients that already read the roster about sidebar rows found
    /// since, which nothing else would before their next full read.
    ///
    /// A session resumed or closed since the read is not news: each is
    /// checked under the mutation lock as it is published, so its stopped
    /// row never follows what the resume or the close said. The lock is only
    /// tried, never waited for or held across an await: the first fill is
    /// polled beside the update handler, which takes the same lock, and
    /// would stop being polled with its place in the queue.
    async fn announce_found(&self, found: &std::collections::BTreeSet<String>) {
        for id in found {
            loop {
                let slot = match self.hub.publish_slot().await {
                    Ok(slot) => slot,
                    Err(error) => {
                        eprintln!("sidebar session could not be announced: {error}");
                        return;
                    }
                };
                if let Ok(_mutation) = self.mutations.try_lock() {
                    if let Some(row) = self.retained_row(id) {
                        slot.publish(Event::new("sessions.snapshot", "brain", row));
                    }
                    break;
                }
                drop(slot);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    }
    /// One session's enriched row from the engine's history, as the roster
    /// lists it now: `None` for one the projection holds, a closed one, or
    /// one off the sidebar.
    fn retained_row(&self, id: &str) -> Option<Value> {
        if self.rows.read().unwrap().contains_key(id)
            || !self.dismissals.allows(id, &self.generation(id))
        {
            return None;
        }
        let row = self.evicted.row(id)?;
        self.listed(&row).then(|| self.enrich(row))
    }
    /// Sidebar rows the projection does not hold (read from the engine's
    /// history), as `sessions.snapshots` lists them before the roster
    /// filter: never a closed (dismissed) session.
    pub(crate) fn retained_rows(&self) -> Vec<Value> {
        let resident: std::collections::BTreeSet<String> = self
            .rows
            .read()
            .unwrap()
            .keys()
            .map(ToString::to_string)
            .collect();
        self.evicted
            .listed(&resident)
            .into_iter()
            .filter(|row| {
                SessionRow::new(row)
                    .id_wire()
                    .is_some_and(|id| self.dismissals.allows(id, &self.generation(id)))
            })
            .collect()
    }
    /// Re-read one session's projection. False means it could not be read:
    /// the caller reseeds, which covers every other pending session too.
    async fn refresh(&self, pending: &Changed, deferred: &mut DeferredHistory) -> Result<bool> {
        let id = &pending.id;
        let path = format!("/sessions/{}?ready_usage=true", segment(id)?);
        // Read under the lock, as `seed` does: a row read before a resume
        // must not replace the one `catch_up` wrote after it.
        let _mutation = self.mutations.lock().await;
        let row = match self.request("GET", path, None).await {
            Ok(row) => row,
            Err(error) => {
                eprintln!("session projection refresh failed: {error}");
                return Ok(false);
            }
        };
        if row["mode"] == "stopped"
            && let Some(lifecycle) = &self.lifecycle
            && let Err(error) = lifecycle.reconcile_soon().await
        {
            eprintln!("session credential revocation failed; will retry: {error}");
        }
        let busy = |row: &Value| row["mode"] == "responding";
        let worked = pending.worked || {
            let rows = self.rows.read().unwrap();
            rows.get(id.as_str()).is_some_and(busy)
        };
        let Some(row) = self.project(id, row) else {
            return Ok(true);
        };
        if worked && !busy(&row) && self.pull_requests.is_some() {
            self.turn_ends.mark(id);
        }
        if deferred.urgent(&row) {
            self.record_history(vec![row.clone()]).await;
        }
        // Only now: until the projection held this row, another publish of
        // the one before the turn would have been taken for its end.
        self.note_worked(pending);
        self.publish(row).await?;
        Ok(true)
    }
    fn note_worked(&self, pending: &Changed) {
        if pending.worked
            && let Some(wakes) = &self.wakes
        {
            wakes.worked(&pending.id);
        }
    }
    /// Put the engine's `ready_usage` row for `id` in the projection, unless `id` was
    /// closed. The caller holds `mutations`.
    fn project(&self, id: &str, row: Value) -> Option<Value> {
        if !self.dismissals.allows(id, &self.generation(id)) {
            return None;
        }
        let row = self.ready_row(row);
        self.confirmed.observe(&row);
        let row = self.confirmed.enrich(row);
        self.rows.write().unwrap().insert(id.into(), row.clone());
        Some(row)
    }
    /// Show `id` running before its resume is answered. The engine's update
    /// is on its way, but a client that reads the session as soon as it has
    /// the answer would still find it stopped, and take that for its end.
    async fn catch_up(&self, id: &str) {
        let _mutation = self.mutations.lock().await;
        // The answer does not wait for a long transcript to be read.
        let path = format!("/sessions/{id}?ready_usage=true");
        let row = match self.request("GET", path, None).await {
            Ok(row) if !crate::services::sessions::roster::ended(&row) => row,
            // Over already, or unreadable: the update will tell.
            _ => return,
        };
        if let Some(row) = self.project(id, row)
            && let Err(error) = self.publish(row).await
        {
            eprintln!("resumed session snapshot was not published: {error}");
        }
    }
    /// `by_user`: an agent did not ask for it.
    async fn close_agent(&self, params: &handlers::Target, by_user: bool) -> Result<Value> {
        let id = handlers::session(&params.session_id)?;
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
            if let Some(wakes) = &self.wakes {
                wakes.report_leaving(id, None).await;
            }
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
                wakes.stopping(id, by_user);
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
        // One paused by the idle shutdown runs nothing, but its next message
        // would bring it back: closed, it stays so.
        if !was_live
            && self.waiting_stopped(id, false).await.is_some()
            && let Err(error) = self
                .request(
                    "POST",
                    format!("/sessions/{id}/signal"),
                    Some(json!({"signal":"SIGTERM"})),
                )
                .await
        {
            eprintln!("closed session {id} could not be ended; a message may resume it: {error:#}");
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
    async fn reparent(&self, params: &handlers::Reparent) -> Result<Value> {
        let from = handlers::session(&params.from_session_id)?;
        let to = handlers::session(&params.to_session_id)?;
        if from == to {
            bail!("successor is already the parent");
        }
        let _mutation = self.mutations.lock().await;
        let _lineage = self
            .lineage
            .as_ref()
            .map(|s| s.manual_admission(&[from, to]))
            .transpose()?;
        // An existence check only: never enrich under the rows lock.
        if !self.rows.read().unwrap().contains_key(to) {
            bail!("successor is not a known live manager");
        }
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
            .filter(|(_, r)| !SessionRow::new(r).ended())
            .map(|(id, _)| id.to_string())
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
            let row = SessionRow::new(row);
            if id != to
                && row.parent() == Some(from)
                && !row.ended()
                && !row.is_remote()
                && !planned.iter().any(|planned| id == planned.as_str())
            {
                planned.push(id.to_string());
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
                let view = SessionRow::new(row);
                let id = id.as_str();
                if id != to
                    && !view.is_remote()
                    && (changed.iter().any(|c| c == id) || view.parent() == Some(from))
                    && !view.ended()
                {
                    row["parentSessionId"] = json!(to);
                    moved.push(id.to_owned());
                    if !changed.iter().any(|c| c == id) {
                        changed.push(id.to_owned());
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
    /// `sessions.snapshots`: every listed row, enriched, then
    /// the remote proxy rows.
    fn listed_rows(&self) -> Value {
        let ctx = self.roster.ctx();
        let now = time::OffsetDateTime::now_utc();
        let mut rows: Vec<Value> = self
            .rows
            .read()
            .unwrap()
            .values()
            .filter(|row| crate::services::sessions::roster::listed(row, &ctx, now))
            .cloned()
            .collect();
        // Sidebar sessions the engine no longer holds in memory (a closed,
        // dismissed, session is never resurrected).
        rows.extend(
            self.retained_rows()
                .into_iter()
                .filter(|row| crate::services::sessions::roster::listed(row, &ctx, now)),
        );
        let mut rows: Vec<Value> = rows.into_iter().map(|row| self.enrich(row)).collect();
        // Not ended by anyone: the closing app stopped it, and its parent is
        // still waiting (`list_agents` shows it to that parent).
        if let Some(open) = &self.roster.open {
            for row in &mut rows {
                let view = SessionRow::new(row);
                if view.over() && open.closed_with_app(view.id_str()) {
                    row["pausedWithApp"] = true.into();
                }
            }
        }
        rows.extend(self.remote_proxies.read().unwrap().values().cloned());
        Value::Array(rows)
    }
}

/// A recorded Lookout conversation (the current one, or one a reset
/// replaced) is listed with `lookout: true` even when its launch record
/// lacks the mark (an older launch, a record lost), so the user's clients on
/// a linked machine show it read-only, as this hub refuses their controls on
/// it (`peer_lookout`). Takes only the Lookout's own lock, and callers never
/// hold a row lock while enriching (they clone rows out first).
fn mark_lookout(fleet: &dyn FleetHooks, mut row: Value) -> Value {
    if row["lookout"] == true {
        return row;
    }
    let view = SessionRow::new(&row);
    if view.is_remote() {
        return row;
    }
    let id = view.id_str().to_owned();
    if !id.is_empty()
        && fleet
            .lookout()
            .is_some_and(|lookout| lookout.is_conversation(&id))
        && let Some(map) = row.as_object_mut()
    {
        map.insert("lookout".into(), Value::Bool(true));
    }
    row
}
#[cfg(test)]
mod lookout_mark_tests {
    use super::*;
    use crate::services::sessions::fleet_hooks::{LookoutDelivery, LookoutObserver};

    /// A Lookout whose current conversation is `now` and whose replaced one
    /// is `before`; it counts how often it is asked.
    struct Conversations(std::sync::atomic::AtomicUsize);
    impl LookoutObserver for Conversations {
        fn observe(&self, _: &Value, _: &str) {}
        fn learn(&self, _: &Value) {}
        fn triaged(&self, _: &str, _: &str, _: &str, _: bool, _: Option<&str>, _: Option<&str>) {}
        fn forget(&self, _: &[String]) {}
        fn user_message(&self, _: &str, _: &str) -> Option<LookoutDelivery> {
            None
        }
        fn delivered(&self, _: &str, _: i64, _: &str) {}
        fn is_conversation(&self, id: &str) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            matches!(id, "now" | "before")
        }
    }
    struct Hooks(Option<Arc<Conversations>>);
    impl FleetHooks for Hooks {
        fn task_history(&self) -> Option<Arc<dyn TaskHistory>> {
            None
        }
        fn wakes(&self) -> Option<Arc<dyn WakeObserver>> {
            None
        }
        fn lineage(&self) -> Option<Arc<dyn ManagerLineage>> {
            None
        }
        fn workflow_artifacts(&self) -> Option<Arc<dyn WorkflowRows>> {
            None
        }
        fn sender_header(&self, _: &str, _: &str) -> String {
            String::new()
        }
        fn lookout(&self) -> Option<Arc<dyn LookoutObserver>> {
            self.0
                .clone()
                .map(|lookout| lookout as Arc<dyn LookoutObserver>)
        }
    }

    /// A recorded Lookout conversation is listed as one even when its
    /// launch record carried no mark, so a linked machine's clients show it
    /// read-only; any other row is left as it was.
    #[test]
    fn a_recorded_lookout_conversation_is_listed_as_one() {
        let lookout = Arc::new(Conversations(Default::default()));
        let hooks = Hooks(Some(lookout.clone()));
        for id in ["now", "before"] {
            let row = mark_lookout(&hooks, json!({"sessionId": id, "session_id": id}));
            assert_eq!(row["lookout"], true, "{id}");
        }
        let worker = mark_lookout(&hooks, json!({"sessionId":"worker","session_id":"worker"}));
        assert!(worker.get("lookout").is_none());
        // Already marked (by its launch record): left alone, not asked.
        let asked = lookout.0.load(std::sync::atomic::Ordering::Relaxed);
        let marked = mark_lookout(&hooks, json!({"sessionId":"x","lookout":true}));
        assert_eq!(marked["lookout"], true);
        assert_eq!(lookout.0.load(std::sync::atomic::Ordering::Relaxed), asked);
        // Another hub's row (its own hub marks its own Lookout).
        let remote = mark_lookout(&hooks, json!({"sessionId":"now","hub":"desk"}));
        assert!(remote.get("lookout").is_none());
        // No Lookout on this hub: nothing is marked.
        let row = mark_lookout(&Hooks(None), json!({"sessionId":"now"}));
        assert!(row.get("lookout").is_none());
    }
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
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let rows = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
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
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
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
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let service = Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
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

    /// The turn is over before its first read, so no row ever shows it.
    #[tokio::test]
    async fn a_turn_that_ends_before_its_read_still_reaches_wakes() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        struct Seen(tokio::sync::mpsc::UnboundedSender<String>);
        impl WakeObserver for Seen {
            fn prime(&self, _: &[Value]) {}
            fn worked(&self, id: &str) {
                let _ = self.0.send(format!("{id} worked"));
            }
            fn observe(&self, row: &Value, _: i64) {
                let _ = self.0.send(format!(
                    "{} {}",
                    row["sessionId"].as_str().unwrap(),
                    row["ambientState"].as_str().unwrap_or("unknown")
                ));
            }
            fn forget(&self, _: &str) {}
        }
        let (seen, mut calls) = tokio::sync::mpsc::unbounded_channel();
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
        let service = Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
            engine: client.clone(),
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: Default::default(),
            hub: hub.handle(),
            lifecycle: None,
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: Some(Arc::new(Seen(seen))),
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
        });
        let (updates, receiver) = broadcast::channel(16);
        for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
            reqwest::Client::new()
                .post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":"worker","cwd":dir.path()}))
                .send()
                .await?
                .error_for_status()?;
            let update =
                tokio::time::timeout(std::time::Duration::from_secs(5), actual_updates.recv())
                    .await??;
            assert_eq!(update.event, event);
            updates.send(update)?;
        }
        let observer = tokio::spawn(service.clone().observe(receiver));
        for expected in ["worker worked", "worker idle"] {
            let call =
                tokio::time::timeout(std::time::Duration::from_secs(5), calls.recv()).await?;
            assert_eq!(call.as_deref(), Some(expected));
        }
        observer.abort();
        let _ = observer.await;
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    /// Every session was stopped with no prompt or tool counted (as all are
    /// without Claude's hooks): the engine's default list, so the seed, holds
    /// none of them, and the sidebar comes from the fill alone.
    #[tokio::test]
    async fn a_roster_read_waits_for_the_first_fill_and_a_late_one_is_announced() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        use std::time::Duration;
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
        let http = reqwest::Client::new();
        for id in ["one", "two"] {
            for event in ["SessionStart", "SessionEnd"] {
                http.post(format!("http://{}/hook", ready.hook_addr))
                    // Names a transcript that is never written: unused.
                    .json(
                        &json!({"hook_event_name":event,"session_id":id,"cwd":dir.path(),
                        "transcript_path":dir.path().join(format!("{id}.jsonl"))}),
                    )
                    .send()
                    .await?
                    .error_for_status()?;
            }
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            while engine.client().request(Command::Sessions).await? != json!([]) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            anyhow::Ok(())
        })
        .await??;
        let hub = crate::Hub::start(Options::default())?;
        hub.ready().await?;
        let viewer = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = viewer.events();
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let make = |evicted: sidebar_fill::Evicted, sidebar: &[&str]| -> Result<Arc<Sessions>> {
            let open =
                crate::services::sessions::session_open::SessionOpen::open(None, None, None, None);
            for id in sidebar {
                open.set(json!({"sessionId":id,"open":true}))?;
            }
            Ok(Arc::new(Sessions {
                pull_requests: None,
                ticket_proposals: None,
                references: None,
                dismissals: Default::default(),
                confirmed: Default::default(),
                tokens: None,
                config_dir: None,
                home_dir: Default::default(),
                mutations: tokio::sync::Mutex::new(()),
                publishing: Default::default(),
                engine: engine.client(),
                rows: Default::default(),
                remote_proxies: Default::default(),
                roster: crate::services::sessions::roster::Sources {
                    open: Some(Arc::new(open)),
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
                sent: Default::default(),
                evicted: Arc::new(evicted),
                usage_pending: Default::default(),
                turn_ends: Default::default(),
                finishing: Default::default(),
                chat_items: Default::default(),
            }))
        };
        let ids = |rows: &Value| -> std::collections::BTreeSet<String> {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|row| row["sessionId"].as_str().unwrap().to_owned())
                .collect()
        };
        let both: std::collections::BTreeSet<String> = ["one".into(), "two".into()].into();
        let list = |service: &Arc<Sessions>| {
            tokio::spawn(service.clone().list(handlers::ListParams::default()))
        };

        // Asked after the seed and before the fill: no empty list goes out.
        let service = make(
            sidebar_fill::Evicted::waiting(Duration::from_secs(60)),
            &["one", "two"],
        )?;
        service.seed(false).await?;
        assert!(
            service.rows.read().unwrap().is_empty(),
            "seeded without them"
        );
        let read = list(&service);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!read.is_finished(), "answered before the sidebar was read");
        service.first_fill().await;
        assert_eq!(ids(&read.await??), both);
        assert!(events.try_recv().is_err(), "nobody missed anything");

        // An engine too slow for the wait: the list goes out as it is, and
        // what it lacked is announced when it is found.
        let service = make(
            sidebar_fill::Evicted::waiting(Duration::from_millis(50)),
            &["one", "two"],
        )?;
        service.seed(false).await?;
        let read = tokio::time::timeout(Duration::from_secs(5), list(&service)).await???;
        assert_eq!(read, json!([]));
        service.first_fill().await;
        let mut announced = std::collections::BTreeSet::new();
        while announced.len() < 2 {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv()).await??;
            let row = event.data.unwrap();
            assert_eq!(row["mode"], "stopped");
            announced.insert(row["sessionId"].as_str().unwrap().to_owned());
        }
        assert_eq!(announced, both);
        // Announced once: a later pass finds nothing new.
        service.fill_evicted().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), events.recv())
                .await
                .is_err()
        );

        // Resumed, or closed, between the read and its announcement: their
        // stopped rows would follow what the resume and the close said.
        let service = make(sidebar_fill::Evicted::default(), &["one", "two"])?;
        service.evicted.set_answered();
        let changing = service.mutations.lock().await;
        let fill = tokio::spawn({
            let service = service.clone();
            async move { service.fill_evicted().await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while service.retained_rows().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        service
            .rows
            .write()
            .unwrap()
            .insert("one".into(), json!({"sessionId":"one","mode":"input"}));
        service
            .dismissals
            .dismiss("two", String::new(), json!({"sessionId":"two"}));
        drop(changing);
        tokio::time::timeout(Duration::from_secs(5), fill).await??;
        let late = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        assert!(late.is_err(), "{late:?}");

        // Nothing on the sidebar: the empty list does not wait it out.
        let service = make(sidebar_fill::Evicted::waiting(Duration::from_secs(60)), &[])?;
        service.first_fill().await;
        let read = tokio::time::timeout(Duration::from_secs(2), list(&service)).await???;
        assert_eq!(read, json!([]));

        viewer.close();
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
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let layout = Arc::new(std::sync::RwLock::new(
            json!({"version":1,"data":{"agents":[{"sessionId":"curated-other"}]}}),
        ));
        let open = Arc::new(crate::services::sessions::session_open::SessionOpen::open(
            None, None, None, None,
        ));
        let service = Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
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
        let resident: std::collections::BTreeSet<String> = service
            .rows
            .read()
            .unwrap()
            .keys()
            .map(ToString::to_string)
            .collect();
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
        let listed = service.listed_rows();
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

    /// A stopped session listed only from the engine's history is still told
    /// to every client under its new name; one off the sidebar is named
    /// without a word.
    #[tokio::test]
    async fn renaming_a_session_out_of_the_projection_publishes_its_new_name() -> Result<()> {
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
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let record = json!({
            "generation":"life", "provider":"claude", "cwd":dir.path(),
            "metadata":{"label":"Old name"}, "phase":"stopped",
            "revocationPending":false, "receipt":null
        });
        let journal = dir.path().join("launches.json");
        std::fs::write(
            &journal,
            serde_json::to_vec(&json!({"evicted":record,"unlisted":record}))?,
        )?;
        let lifecycle = crate::services::launch::agent_lifecycle::Lifecycle::open(
            journal,
            Arc::new(client.clone()),
            Arc::new(NoPreparation),
        )?;
        let open = Arc::new(crate::services::sessions::session_open::SessionOpen::open(
            None, None, None, None,
        ));
        open.set(json!({"sessionId":"evicted","open":true}))?;
        let service = Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
            engine: client,
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: crate::services::sessions::roster::Sources {
                open: Some(open.clone()),
                ..Default::default()
            },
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
        });
        service
            .evicted
            .fill(
                open.version(),
                &open.ids(),
                &Default::default(),
                |id| async move { Ok(json!({"session_id":id,"mode":"stopped","history":true})) },
            )
            .await;
        for id in ["unlisted", "evicted"] {
            let params = serde_json::from_value(json!({"sessionId":id,"name":"New name"}))?;
            let reply = service.clone().rename(params).await?;
            assert_eq!(reply, json!({"ok":true,"label":"New name"}));
        }
        let told = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await??
            .data
            .unwrap();
        assert_eq!(told["sessionId"], "evicted");
        assert_eq!(told["label"], "New name");
        assert_eq!(told["mode"], "stopped");
        assert_eq!(service.listed_rows()[0]["label"], "New name");
        viewer.close();
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    /// `pr.create`'s link goes through the same checks as
    /// `sessions.linkPullRequest`.
    #[tokio::test]
    async fn an_opened_pull_request_links_only_with_the_link_checks() -> Result<()> {
        use crate::services::workspace::pull_requests::{
            Service as PullRequests,
            links::{Link, Links, Source},
            model::PullRequest,
        };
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
        let hub = crate::Hub::start(Options::default())?;
        hub.ready().await?;
        let pull_requests = Arc::new(PullRequests::for_tests(
            "http://127.0.0.1:9",
            Arc::new(Links::memory()),
        ));
        let rows: crate::services::Rows = Default::default();
        rows.write().unwrap().insert(
            workspacer_kernel::SessionId::new("local"),
            json!({"sessionId": "local", "status": "idle"}),
        );
        let remote_proxies: crate::services::Rows = Default::default();
        remote_proxies.write().unwrap().insert(
            workspacer_kernel::SessionId::new("remote"),
            json!({"sessionId": "remote", "hub": "peer"}),
        );
        let references =
            Arc::new(crate::services::sessions::session_references::SessionReferences::default());
        let (chat_items, mut kept) = crate::services::sessions::chat_items::ChatItems::kept(
            None,
            Some(pull_requests.clone()),
        );
        let mut said = || {
            let (session, item) = kept.try_recv().ok()?;
            let part = |key: &str| item[key].as_str().unwrap_or("-").to_owned();
            let who = item["by"]["who"].as_str().unwrap().to_owned();
            Some([session, part("id"), part("action"), who, part("title")].join(" "))
        };
        let service = Arc::new(Sessions {
            pull_requests: Some(pull_requests.clone()),
            ticket_proposals: None,
            references: Some(references.clone()),
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
            engine: engine.client(),
            rows,
            remote_proxies,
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items,
        });
        let pr = |number: u64| -> PullRequest {
            serde_json::from_value(json!({
                "provider": "github", "url": format!("https://github.com/o/r/pull/{number}"),
                "repo": "o/r", "number": number, "title": "Add login", "state": "open",
                "sourceBranch": "feature/login", "targetBranch": "main", "author": "dj",
            }))
            .unwrap()
        };
        let error = service
            .link_opened_pull_request("missing".into(), pr(1), Source::Agent, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown session"), "{error}");
        let error = service
            .link_opened_pull_request("remote".into(), pr(1), Source::Agent, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("owning hub"), "{error}");

        assert_eq!(said(), None, "neither chat is here");

        // The agent links its own session; the details come along.
        let linked = service
            .link_opened_pull_request("local".into(), pr(1), Source::Agent, true)
            .await?;
        assert_eq!(linked["ok"], true);
        assert_eq!(
            linked["pullRequest"]["url"],
            "https://github.com/o/r/pull/1"
        );
        assert_eq!(
            pull_requests
                .links
                .get("local")
                .and_then(|l| l.pull_request)
                .map(|p| p.number),
            Some(1)
        );

        assert_eq!(
            said().unwrap(),
            "local github.com/o/r#1 created agent Add login"
        );

        // A pull request the user chose is never replaced by the agent's.
        pull_requests.links.set(
            "local",
            Link::new("https://github.com/o/r/pull/5".into(), Source::User, None),
        )?;
        let refused = service
            .link_opened_pull_request("local".into(), pr(2), Source::Agent, true)
            .await?;
        assert_eq!(refused["ok"], false);
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("the user chose")
        );
        assert_eq!(
            pull_requests.links.get("local").and_then(|l| l.url),
            Some("https://github.com/o/r/pull/5".into())
        );
        // It was made all the same.
        assert_eq!(
            said().unwrap(),
            "local github.com/o/r#2 created agent Add login"
        );
        // One that was there already is not attached where it is refused.
        let refused = service
            .link_opened_pull_request("local".into(), pr(2), Source::Agent, false)
            .await?;
        assert_eq!(refused["ok"], false);
        assert_eq!(said(), None);
        // The user may replace their own choice.
        let moved = service
            .link_opened_pull_request("local".into(), pr(2), Source::User, false)
            .await?;
        assert_eq!(moved["ok"], true);
        assert_eq!(
            said().unwrap(),
            "local github.com/o/r#2 attached user Add login"
        );

        // Tickets, pull requests and links attach alongside, several at once.
        fn parse<P: serde::de::DeserializeOwned>(v: Value) -> P {
            crate::runtime::params::parse(v).unwrap()
        }
        let attached = service
            .clone()
            .attach_reference(
                parse(json!({"sessionId":"local","key":"PROJ-7","title":"Fix login"})),
                true,
            )
            .await?;
        assert_eq!(
            (attached["ok"].clone(), attached["outcome"].clone()),
            (json!(true), json!("added"))
        );
        assert_eq!(attached["reference"]["kind"], "ticket");
        service
            .clone()
            .attach_reference(
                parse(json!({"sessionId":"local","key":"#12","source":"agent"})),
                false,
            )
            .await?;
        let listed = service
            .clone()
            .references(parse(json!({"sessionId":"local"})))
            .await?;
        assert_eq!(listed["references"].as_array().unwrap().len(), 2);
        let row = service.enrich(json!({"sessionId":"local"}));
        assert_eq!(row["references"][0]["key"], "PROJ-7");
        assert_eq!(row["references"][1]["source"], "agent");
        // The agent cannot remove the user's ticket, only its own.
        let refused = service
            .clone()
            .detach_reference(parse(
                json!({"sessionId":"local","kind":"ticket","key":"proj-7","source":"agent"}),
            ))
            .await?;
        assert_eq!(refused["ok"], false);
        let removed = service
            .clone()
            .detach_reference(parse(
                json!({"sessionId":"local","kind":"ticket","key":"#12","source":"agent"}),
            ))
            .await?;
        assert_eq!(removed["removed"], true);
        assert!(
            service
                .clone()
                .attach_reference(parse(json!({"sessionId":"remote","key":"PROJ-7"})), true)
                .await
                .unwrap_err()
                .to_string()
                .contains("owning hub")
        );
        assert!(
            service
                .clone()
                .attach_reference(
                    parse(json!({"sessionId":"local","kind":"bogus","key":"x"})),
                    true
                )
                .await
                .is_err()
        );
        // A pull request attached to a session with no link becomes its link;
        // one with a link keeps it.
        service.rows.write().unwrap().insert(
            workspacer_kernel::SessionId::new("fresh"),
            json!({"sessionId": "fresh", "status": "idle"}),
        );
        let attached = service
            .clone()
            .attach_reference(
                parse(json!({"sessionId":"fresh","url":"https://github.com/o/r/pull/9"})),
                true,
            )
            .await?;
        assert_eq!(attached["reference"]["kind"], "pullRequest");
        assert_eq!(attached["reference"]["key"], "o/r#9");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while pull_requests.links.get("fresh").is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert_eq!(
            pull_requests.links.get("fresh").and_then(|l| l.url),
            Some("https://github.com/o/r/pull/9".into())
        );
        // Neither key above says where its page is.
        let attached = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match said() {
                    Some(said) => break said,
                    None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                }
            }
        });
        assert_eq!(
            attached.await?,
            "fresh github.com/o/r#9 attached user -",
            "its provider did not answer"
        );
        service
            .clone()
            .attach_reference(
                parse(json!({"sessionId":"local","url":"https://github.com/o/r/pull/9"})),
                true,
            )
            .await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            pull_requests.links.get("local").and_then(|l| l.url),
            Some("https://github.com/o/r/pull/2".into())
        );
        assert_eq!(said().unwrap(), "local github.com/o/r#9 attached user -");
        // The one it is linked to already has a title; asked for twice, it is
        // said twice, and the engine keeps one.
        for asked in [
            json!({"sessionId":"local","url":"https://github.com/o/r/pull/2","source":"agent"}),
            json!({"sessionId":"local","url":"https://github.com/o/r/pull/2","source":"agent"}),
        ] {
            service
                .clone()
                .attach_reference(parse(asked), false)
                .await?;
            assert_eq!(
                said().unwrap(),
                "local github.com/o/r#2 attached agent Add login"
            );
        }
        let refused = service
            .clone()
            .link_pull_request(parse(
                json!({"sessionId":"local","url":"https://github.com/o/r/pull/3","source":"agent"}),
            ))
            .await?;
        assert_eq!(refused["ok"], false);
        assert_eq!(said(), None, "nothing was attached");
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }
}
