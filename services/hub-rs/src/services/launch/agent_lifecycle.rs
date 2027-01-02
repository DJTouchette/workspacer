//! Durable launch attribution and generation-fenced teardown.
//!
//! Admission (remote dispatch, workflows, worktrees and plugin ownership) must
//! precede this module. A `LaunchPreparation` implementation is mandatory: the
//! coordinator cannot silently launch without the configured facade/skills.
use crate::services::{
    launch::{agent_task, result_contracts::REPORTS_TO_LOOKOUT, spawn_plan::Plan},
    platform::{atomic_bytes, paths},
    workspace::worktrees::artifact_cleanup::CleanupState,
};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
};
use workspacer_kernel::ProjectPath;

mod forget;
mod prewarm;
pub use forget::Forgotten;
pub use prewarm::{MAX_CLOSED, MAX_PREWARMS, Owner as PrewarmOwner, PREWARM_TTL};

fn has_label(metadata: &Value) -> bool {
    metadata["label"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
}

pub type Operation<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Implementations own exact facade health checks, credentials, instruction and
/// MCP injection. Revoke must be idempotent and generation scoped, including
/// partially completed preparation. No bearer is written to this journal.
pub trait LaunchPreparation: Send + Sync + 'static {
    /// Sweep old session credentials only against an authoritative current live
    /// set. Needed when upgrading a store that predates the launch journal.
    fn sweep<'a>(&'a self, _live: &'a std::collections::BTreeSet<String>) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn prepare<'a>(&'a self, plan: &'a mut Plan, generation: &'a str) -> Operation<'a, ()>;
    fn revoke<'a>(&'a self, session: &'a str, generation: &'a str) -> Operation<'a, ()>;
}
pub trait LaunchEngine: Send + Sync + 'static {
    fn sessions(&self) -> Operation<'_, Value> {
        Box::pin(async { bail!("engine session reconciliation is unavailable") })
    }
    /// Every session's row, archived and empty ones too, and the folders
    /// pre-warmed CLIs run in: who is in a folder.
    fn occupants(&self) -> Operation<'_, (Value, Value)> {
        Box::pin(async { Ok((self.sessions().await?, json!([]))) })
    }
    /// The engine's row for one session, in memory or in its history.
    fn session<'a>(&'a self, _session: &'a str) -> Operation<'a, Value> {
        Box::pin(async { bail!("engine session lookup is unavailable") })
    }
    fn spawn<'a>(&'a self, plan: &'a Plan) -> Operation<'a, Value>;
    fn stop<'a>(&'a self, session: &'a str) -> Operation<'a, ()>;
    fn message<'a>(&'a self, _session: &'a str, _content: &'a str) -> Operation<'a, ()> {
        Box::pin(async { bail!("initial message delivery is unavailable") })
    }
    /// Start `plan`'s CLI ahead of its first message, held until a spawn
    /// presents `plan.request["warm"]` (see `agent_lifecycle::prewarm`).
    fn prewarm<'a>(&'a self, _plan: &'a Plan) -> Operation<'a, Value> {
        Box::pin(async { Ok(json!({"prewarmed": false, "reason": "engine"})) })
    }
    /// Stop the pre-warmed CLI of `session` started with `token`, unless a
    /// spawn has claimed it. A token the engine does not hold (yet) is
    /// remembered there, so that pre-warm is refused if it arrives later.
    fn discard_prewarm<'a>(&'a self, _session: &'a str, _token: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
impl LaunchEngine for EmbeddedClient {
    fn sessions(&self) -> Operation<'_, Value> {
        // Reconciliation reads only identity and mode, so skip the
        // transcript-derived usage the full list folds for every session.
        Box::pin(async move {
            self.request(Command::Request {
                method: "GET".into(),
                path: "/sessions?state_only=true".into(),
                payload: None,
            })
            .await
        })
    }
    fn occupants(&self) -> Operation<'_, (Value, Value)> {
        Box::pin(async move {
            let read = |path: &str| {
                self.request(Command::Request {
                    method: "GET".into(),
                    path: path.into(),
                    payload: None,
                })
            };
            tokio::try_join!(
                read("/sessions?state_only=true&include_archived=true&include_empty=true"),
                read("/sessions/prewarm/held")
            )
        })
    }
    fn session<'a>(&'a self, session: &'a str) -> Operation<'a, Value> {
        Box::pin(async move {
            self.request(Command::Request {
                method: "GET".into(),
                path: format!("/sessions/{session}"),
                payload: None,
            })
            .await
        })
    }
    fn spawn<'a>(&'a self, plan: &'a Plan) -> Operation<'a, Value> {
        Box::pin(async move {
            self.request(Command::Request {
                method: "POST".into(),
                path: plan.endpoint.into(),
                payload: Some(plan.request.clone()),
            })
            .await
        })
    }
    fn prewarm<'a>(&'a self, plan: &'a Plan) -> Operation<'a, Value> {
        Box::pin(async move {
            self.request(Command::Request {
                method: "POST".into(),
                path: "/sessions/prewarm".into(),
                payload: Some(plan.request.clone()),
            })
            .await
        })
    }
    fn discard_prewarm<'a>(&'a self, session: &'a str, token: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.request(Command::Request {
                method: "POST".into(),
                path: "/sessions/prewarm/discard".into(),
                payload: Some(json!({"session_id": session, "token": token})),
            })
            .await?;
            Ok(())
        })
    }
    fn message<'a>(&'a self, session: &'a str, content: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.request(Command::Message {
                id: session.into(),
                text: content.into(),
                delivery: Default::default(),
                sender: Default::default(),
                images: Vec::new(),
            })
            .await?;
            Ok(())
        })
    }
    fn stop<'a>(&'a self, session: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.request(Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{session}/signal"),
                payload: Some(json!({"signal":"SIGTERM"})),
            })
            .await?;
            Ok(())
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Preparing,
    Running,
    Stopped,
    Failed,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchRecord {
    pub generation: String,
    pub provider: String,
    pub cwd: ProjectPath,
    pub metadata: Value,
    pub phase: Phase,
    /// Credentials still require eventual teardown; true is normal while running.
    pub revocation_pending: bool,
    pub receipt: Option<Value>,
    #[serde(default)]
    pub engine_attempted: bool,
    #[serde(default)]
    pub definitive_rejection: bool,
}

/// The journal in memory. A copy shares every record with the original, and
/// each record keeps its own JSON until it changes: a launch rewrites the file
/// several times, and there is a record for every launch ever made, so only
/// the ones that changed may cost anything beyond the write itself.
#[derive(Clone, Default)]
struct Records(BTreeMap<String, Entry>);
#[derive(Clone)]
struct Entry {
    record: Arc<LaunchRecord>,
    json: Arc<std::sync::OnceLock<String>>,
}
impl From<LaunchRecord> for Entry {
    fn from(record: LaunchRecord) -> Self {
        Self {
            record: Arc::new(record),
            json: Default::default(),
        }
    }
}
impl Records {
    fn get(&self, session: &str) -> Option<&LaunchRecord> {
        self.0.get(session).map(|entry| &*entry.record)
    }
    fn get_mut(&mut self, session: &str) -> Option<&mut LaunchRecord> {
        self.0.get_mut(session).map(|entry| {
            entry.json = Default::default();
            Arc::make_mut(&mut entry.record)
        })
    }
    fn insert(&mut self, session: String, record: LaunchRecord) {
        self.0.insert(session, record.into());
    }
    fn iter(&self) -> impl Iterator<Item = (&String, &LaunchRecord)> {
        self.0.iter().map(|(id, entry)| (id, &*entry.record))
    }
    /// The journal file: what serializing the whole map would write.
    fn document(&self) -> Result<Vec<u8>> {
        let mut out = vec![b'{'];
        for (id, entry) in &self.0 {
            if out.len() > 1 {
                out.push(b',');
            }
            serde_json::to_writer(&mut out, id)?;
            out.push(b':');
            let json = match entry.json.get() {
                Some(json) => json,
                None => {
                    let json = serde_json::to_string(&*entry.record)?;
                    entry.json.get_or_init(|| json)
                }
            };
            out.extend_from_slice(json.as_bytes());
        }
        out.extend_from_slice(b"}\n");
        Ok(out)
    }
}

pub struct Lifecycle {
    path: PathBuf,
    rows: Mutex<Records>,
    engine: Arc<dyn LaunchEngine>,
    preparation: Arc<dyn LaunchPreparation>,
    // Serializes all side effects, including stop versus resume. This is kept
    // separate from the read lock so snapshots can observe Preparing metadata.
    operations: tokio::sync::Mutex<()>,
    /// A reconcile is already waiting for `operations` (see
    /// [`Self::reconcile_soon`]).
    reconcile_waiting: std::sync::atomic::AtomicBool,
    closing: std::sync::atomic::AtomicBool,
    stopping: tokio::sync::Notify,
    /// The resume pre-warms held, per client (see [`prewarm`]).
    warm: Mutex<prewarm::Warms>,
}
/// Launch's facts on a session row: its lifecycle phase and launch settings.
impl crate::services::sessions::snapshots::SnapshotEnricher for Lifecycle {
    fn enrich_snapshot(&self, row: Value) -> Value {
        self.enrich(row)
    }
}

/// See [`crate::services::workspace::worktrees::reuse::taken_over`].
fn worktree_taken_over(plan: &Plan) -> Option<String> {
    let text = |value: &'_ Value| value.as_str().unwrap_or("").to_owned();
    let from = [
        plan.session_id.clone(),
        // A fork's source, and the session a handoff continues.
        text(&plan.request["resume"]),
        text(&plan.metadata["continuesFrom"]),
    ];
    let from: Vec<&str> = from.iter().map(String::as_str).collect();
    let cwd = std::path::Path::new(plan.request["cwd"].as_str()?);
    crate::services::workspace::worktrees::reuse::taken_over(cwd, &from)
}

impl Lifecycle {
    pub fn open(
        path: PathBuf,
        engine: Arc<dyn LaunchEngine>,
        preparation: Arc<dyn LaunchPreparation>,
    ) -> Result<Arc<Self>> {
        let mut rows: BTreeMap<String, LaunchRecord> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        for metadata in rows.values_mut().map(|record| &mut record.metadata) {
            if !agent_task::is_mark(&metadata[agent_task::KEY])
                && let Some(metadata) = metadata.as_object_mut()
            {
                metadata.remove(agent_task::KEY);
            }
        }
        Ok(Arc::new(Self {
            path,
            rows: Mutex::new(Records(
                rows.into_iter()
                    .map(|(session, record)| (session, record.into()))
                    .collect(),
            )),
            engine,
            preparation,
            operations: tokio::sync::Mutex::new(()),
            reconcile_waiting: std::sync::atomic::AtomicBool::new(false),
            closing: std::sync::atomic::AtomicBool::new(false),
            stopping: tokio::sync::Notify::new(),
            warm: Mutex::new(Default::default()),
        }))
    }
    /// Serializes explicit session teardown with launch and resume.
    pub(crate) async fn mutation_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.operations.lock().await
    }
    /// Every record, shared rather than copied. The journal holds hundreds of
    /// them, so one-session lookups still use [`Self::record`] or
    /// [`Self::generation`] instead.
    /// The sessions that run, start, or are kept ready to start.
    pub(crate) fn running(&self) -> std::collections::BTreeSet<String> {
        let records = self.records();
        let running = records
            .iter()
            .filter(|(_, record)| matches!(record.phase, Phase::Preparing | Phase::Running));
        let running = running.map(|(id, _)| id.clone());
        running.chain(self.prewarmed_sessions()).collect()
    }
    /// Who started each session this hub launched.
    pub(crate) fn parents(&self) -> BTreeMap<String, String> {
        self.named("parentSessionId")
    }
    /// The session that each one launched here carries on, after a handoff.
    pub(crate) fn predecessors(&self) -> BTreeMap<String, String> {
        self.named("continuesFrom")
    }
    fn named(&self, key: &str) -> BTreeMap<String, String> {
        let records = self.records();
        let parent = |record: &LaunchRecord| {
            let parent = record.metadata[key].as_str()?;
            (!parent.is_empty()).then(|| parent.to_owned())
        };
        records
            .iter()
            .filter_map(|(id, record)| Some((id.clone(), parent(record)?)))
            .collect()
    }
    pub fn records(&self) -> BTreeMap<String, Arc<LaunchRecord>> {
        let rows = self.rows.lock().unwrap();
        rows.0
            .iter()
            .map(|(session, entry)| (session.clone(), entry.record.clone()))
            .collect()
    }
    /// Put back what `session` was launched with (`metadata`), after a launch
    /// with other settings failed: a resume reads them from the record.
    pub async fn restore_launch(&self, session: &str, metadata: Value) -> Result<()> {
        let _operation = self.operations.lock().await;
        self.update(|rows| {
            match rows.get_mut(session) {
                Some(row) if matches!(row.phase, Phase::Preparing | Phase::Running) => {
                    bail!("the session was started meanwhile")
                }
                Some(row) if !row.forgotten() => row.metadata = metadata,
                _ => {}
            }
            Ok(())
        })
    }
    pub fn record(&self, session: &str) -> Option<LaunchRecord> {
        self.rows.lock().unwrap().get(session).cloned()
    }
    pub fn generation(&self, session: &str) -> Option<String> {
        self.rows
            .lock()
            .unwrap()
            .get(session)
            .map(|record| record.generation.clone())
    }
    pub fn contains(&self, session: &str) -> bool {
        self.rows.lock().unwrap().get(session).is_some()
    }
    /// Whether the execution engine holds a row for `session`, live or
    /// stopped. An inventory that cannot be read is an error, never "no".
    pub async fn engine_knows(&self, session: &str) -> Result<bool> {
        let inventory = self
            .phase("engine inventory", self.engine.sessions())
            .await?;
        let rows = inventory
            .as_array()
            .ok_or_else(|| anyhow!("daemon session inventory must be an array"))?;
        Ok(rows.iter().any(|row| row["session_id"] == session))
    }
    /// Whether the engine has no session `session`, running or in its history.
    /// An answer that cannot be had is an error.
    pub async fn engine_lost(&self, session: &str) -> Result<bool> {
        match self
            .phase("engine session", self.engine.session(session))
            .await
        {
            Ok(_) => Ok(false),
            Err(error)
                if error
                    .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
                    .is_some_and(|rejected| rejected.status == 404) =>
            {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }
    /// Which folders sessions are in, for [`Worktrees::create_for_job`].
    ///
    /// [`Worktrees::create_for_job`]: crate::services::workspace::worktrees::Worktrees::create_for_job
    pub async fn occupants(&self) -> Result<CleanupState> {
        let (sessions, held) = self
            .phase("engine inventory", self.engine.occupants())
            .await?;
        CleanupState::read(sessions, &held)
    }
    /// Whether `session` ran in a terminal, as the engine that ran it
    /// recorded: a resume that names no transport of one this hub did not
    /// launch stays in one. A row nothing recorded a transport for only
    /// reads as `pty`, and leaves the choice to the config.
    pub async fn ran_in_a_terminal(&self, session: &str) -> bool {
        let Ok(id) = uuid::Uuid::parse_str(session) else {
            return false;
        };
        let id = id.to_string();
        self.phase("engine session", self.engine.session(&id))
            .await
            .is_ok_and(|row| {
                row["provider"] == "claude"
                    && row["transport"] == "pty"
                    && row["transport_assumed"] != true
            })
    }
    /// The sessions launched here, without those deleted from History.
    pub fn session_ids(&self) -> Vec<String> {
        let rows = self.rows.lock().unwrap();
        rows.iter()
            .filter(|(_, record)| !record.forgotten())
            .map(|(id, _)| id.clone())
            .collect()
    }
    fn update(&self, change: impl FnOnce(&mut Records) -> Result<()>) -> Result<()> {
        self.commit(change, true)
    }
    /// Apply `change` to the records, all or nothing. `durable` also rewrites
    /// the journal file (fsync, rename) before the change is visible; without
    /// it the change is in memory only and rides the next durable write.
    ///
    /// Every caller holds `operations`, so no other change can interleave:
    /// the records lock is released across the file write, and readers keep
    /// seeing the previous state until the write has landed.
    fn commit(&self, change: impl FnOnce(&mut Records) -> Result<()>, durable: bool) -> Result<()> {
        debug_assert!(
            self.operations.try_lock().is_err(),
            "launch records change only under the operations lock"
        );
        let started = std::time::Instant::now();
        let mut next = self.rows.lock().unwrap().clone();
        change(&mut next)?;
        if durable {
            // Off the async worker: the journal is megabytes and each write
            // is an fsync, during which this hub's other requests would wait.
            let mut bytes = 0;
            let written = crate::services::platform::blocking(|| {
                let document = next.document()?;
                bytes = document.len();
                atomic_bytes(&self.path, &document, true)
            });
            tracing::info!(
                phase = "journal write",
                elapsed_ms = started.elapsed().as_millis() as u64,
                records = next.0.len(),
                bytes,
                ok = written.is_ok(),
                "agent launch"
            );
            written?;
        }
        *self.rows.lock().unwrap() = next;
        Ok(())
    }
    /// Persist only daemon-confirmed live controls for the exact launch generation.
    pub async fn note_live_control(
        &self,
        session: &str,
        generation: &str,
        patch: &Value,
    ) -> Result<bool> {
        let _operation = self.operations.lock().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(false);
        }
        let mut changed = false;
        self.update(|rows| {
            let Some(row) = rows
                .get_mut(session)
                .filter(|r| r.generation == generation && r.phase == Phase::Running)
            else {
                return Ok(());
            };
            merge_controls(&mut row.metadata, patch);
            if let Some(effort) = patch["settings"]["effort"].as_str() {
                // Only this confirmed-control path supplies liveEffort;
                // configured/requested launch effort is not observation.
                row.metadata["liveEffort"] = effort.into();
            }
            if let Some(value) = patch["livePermissionMode"].as_str() {
                row.metadata["livePermissionMode"] = value.into();
            }
            changed = true;
            Ok(())
        })?;
        Ok(changed)
    }
    /// Record the model or effort a stopped session starts with next: what its
    /// resume inherits ([`super::agent_spawn`]'s `resume_selection`). `false`
    /// when that launch is no longer the session's last, or is starting.
    pub async fn note_next_start(
        &self,
        session: &str,
        generation: &str,
        patch: &Value,
    ) -> Result<bool> {
        let _operation = self.operations.lock().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(false);
        }
        let mut changed = false;
        self.update(|rows| {
            let Some(row) = rows
                .get_mut(session)
                .filter(|r| r.generation == generation && r.phase != Phase::Preparing)
                .filter(|r| !r.forgotten())
            else {
                return Ok(());
            };
            merge_controls(&mut row.metadata, patch);
            if patch["settings"]["effort"].is_string()
                && let Some(metadata) = row.metadata.as_object_mut()
            {
                // What the ended process ran at; no longer what is shown.
                metadata.remove("liveEffort");
            }
            changed = true;
            Ok(())
        })?;
        Ok(changed)
    }
    /// Record a person's name for `session` (`sessions.rename`) as its launch
    /// label — the top of the label precedence, so it also ends any pending
    /// automatic title. Any phase and generation: a name is not a live control.
    pub async fn note_label(&self, session: &str, label: &str) -> Result<bool> {
        let _operation = self.operations.lock().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(false);
        }
        let mut changed = false;
        self.update(|rows| {
            let Some(row) = rows.get_mut(session).filter(|r| !r.forgotten()) else {
                return Ok(());
            };
            if row.metadata["label"].as_str() != Some(label) {
                row.metadata["label"] = json!(label);
                changed = true;
            }
            Ok(())
        })?;
        Ok(changed)
    }
    /// The pending automatic-title request for `session`, when one is owed:
    /// `(generation, provider, opening request)`. Only a launch that opted in
    /// with no user label carries one (see `spawn_plan`).
    pub fn auto_title_pending(&self, session: &str) -> Option<(String, String, String)> {
        let rows = self.rows.lock().unwrap();
        let row = rows.get(session)?;
        (row.metadata["autoTitle"]["state"] == "pending" && !has_label(&row.metadata)).then(|| {
            (
                row.generation.clone(),
                row.provider.clone(),
                row.metadata["autoTitle"]["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
            )
        })
    }
    /// Commit an automatic title for exactly the launch generation that asked
    /// for it. A resumed/replaced generation, a title already recorded, or a
    /// user label (launch label) all win over a late result: nothing is
    /// written and `false` is returned.
    pub async fn note_auto_title(
        &self,
        session: &str,
        generation: &str,
        outcome: Value,
    ) -> Result<bool> {
        let _operation = self.operations.lock().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(false);
        }
        let mut changed = false;
        self.update(|rows| {
            let Some(row) = rows.get_mut(session).filter(|r| {
                r.generation == generation
                    && r.metadata["autoTitle"]["state"] == "pending"
                    && !has_label(&r.metadata)
            }) else {
                return Ok(());
            };
            row.metadata["autoTitle"] = outcome;
            changed = true;
            Ok(())
        })?;
        Ok(changed)
    }
    /// Overlay attribution only. Persisted records never assert process liveness
    /// and never enrich a remote session with coincidentally identical identity.
    pub fn enrich(&self, mut snapshot: Value) -> Value {
        let view = crate::services::sessions::row::SessionRow::new(&snapshot);
        if view.is_remote() {
            return snapshot;
        }
        let id = view.id_str();
        if let Some(record) = self.rows.lock().unwrap().get(id) {
            for key in [
                "label",
                "parentSessionId",
                "jobId",
                "continuesFrom",
                // The project the session is about, where its folder is a
                // worktree made from it.
                "projectCwd",
                "isWakeTarget",
                "settings",
                "livePermissionMode",
                "liveEffort",
                "requestedSelection",
                "taskId",
                "dispatchId",
                "stage",
                "workflowStepId",
                "afterDispatchId",
                "resultSchema",
                "remoteOrigin",
                "autoTitle",
                "lookout",
                REPORTS_TO_LOOKOUT,
            ] {
                if let Some(value) = record.metadata.get(key) {
                    if key == "settings" {
                        if !snapshot[key].is_object() {
                            snapshot[key] = json!({});
                        }
                        if let Some(values) = value.as_object() {
                            for (key, value) in values {
                                snapshot["settings"][key] = value.clone();
                            }
                        }
                    } else if key == "projectCwd" {
                        // Recorded resolved, which Windows spells `\\?\C:\…`;
                        // clients match it against the project folders people
                        // registered.
                        snapshot[key] =
                            json!(paths::plain_path(value.as_str().unwrap_or_default()));
                    } else if key == "autoTitle" {
                        // State and result only; the recorded opening request
                        // stays in the private journal.
                        let mut value = value.clone();
                        if let Some(map) = value.as_object_mut() {
                            map.remove("prompt");
                        }
                        snapshot[key] = value;
                    } else {
                        snapshot[key] = value.clone();
                    }
                }
            }
        }
        snapshot
    }
    /// Own the operation in a task: disconnecting an RPC waiter cannot abandon
    /// a minted credential or a launched process midway through bookkeeping.
    pub async fn launch(self: &Arc<Self>, plan: Plan) -> Result<Value> {
        let service = self.clone();
        tokio::spawn(async move { service.launch_owned(plan).await }).await?
    }
    /// Keep the creation reservation alive across metadata/token preparation and
    /// the daemon's own reference-counted admission. The task owns its lifetime
    /// even when the client abandons the reply.
    pub async fn launch_reserved(
        self: &Arc<Self>,
        plan: Plan,
        reservation: crate::services::workspace::worktrees::Reservation,
    ) -> Result<Value> {
        if plan.request["cwd"].as_str().map(std::path::Path::new) != Some(reservation.cwd.as_path())
        {
            bail!("worktree reservation differs from launch cwd");
        }
        let service = self.clone();
        tokio::spawn(async move {
            let _reservation = reservation;
            service.launch_owned(plan).await
        })
        .await?
    }
    /// Attach the committed task receipt without allowing a late admission
    /// callback to overwrite attribution from a resumed generation.
    pub async fn bind_dispatch(
        &self,
        session: &str,
        operation: &str,
        binding: &Value,
    ) -> Result<()> {
        let _operation = self.operations.lock().await;
        self.update(|rows| {
            let row = rows
                .get_mut(session)
                .ok_or_else(|| anyhow!("launch metadata unavailable"))?;
            if row.metadata["launchOperationId"] != operation {
                bail!("launch generation changed before task binding");
            }
            for key in ["taskId", "dispatchId"] {
                if let Some(value) = binding.get(key) {
                    row.metadata[key] = value.clone();
                    if let Some(receipt) = row.receipt.as_mut() {
                        receipt[key] = value.clone();
                    }
                }
            }
            Ok(())
        })
    }
    pub async fn finish_dispatch(&self, session: &str, operation: &str) -> Result<()> {
        self.settle_dispatch(session, operation, None, true).await
    }
    /// The bookkeeping that follows an accepted launch, in one journal write:
    /// attach the committed task receipt (`binding`, as [`Self::bind_dispatch`])
    /// and, with `finish`, drop the admission evidence recovery replays from.
    /// Nothing is written when neither changes the record: a resume carries
    /// no admission evidence at all.
    pub async fn settle_dispatch(
        &self,
        session: &str,
        operation: &str,
        binding: Option<&Value>,
        finish: bool,
    ) -> Result<()> {
        const EVIDENCE: [&str; 2] = ["dispatchAdmission", "workflowReservationToken"];
        let _operation = self.operations.lock().await;
        {
            let rows = self.rows.lock().unwrap();
            let row = rows
                .get(session)
                .ok_or_else(|| anyhow!("launch metadata unavailable"))?;
            if row.metadata["launchOperationId"] != operation {
                bail!("launch generation changed before admission completion");
            }
            let binds = binding.is_some_and(|binding| {
                ["taskId", "dispatchId"]
                    .iter()
                    .any(|key| binding.get(*key).is_some())
            });
            let finishes = finish && EVIDENCE.iter().any(|key| row.metadata.get(*key).is_some());
            if !binds && !finishes {
                if finish && !row.metadata.is_object() {
                    bail!("invalid launch metadata");
                }
                return Ok(());
            }
        }
        self.update(|rows| {
            let row = rows
                .get_mut(session)
                .ok_or_else(|| anyhow!("launch metadata unavailable"))?;
            if let Some(binding) = binding {
                for key in ["taskId", "dispatchId"] {
                    if let Some(value) = binding.get(key) {
                        row.metadata[key] = value.clone();
                        if let Some(receipt) = row.receipt.as_mut() {
                            receipt[key] = value.clone();
                        }
                    }
                }
            }
            if finish {
                let metadata = row
                    .metadata
                    .as_object_mut()
                    .ok_or_else(|| anyhow!("invalid launch metadata"))?;
                for key in EVIDENCE {
                    metadata.remove(key);
                }
            }
            Ok(())
        })
    }
    /// Manual adoption moves only current live rows and genuine pending launches.
    pub async fn reparent_current_children(
        &self,
        from: &str,
        to: &str,
        live: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<String>> {
        let _operation = self.operations.lock().await;
        let mut changed = Vec::new();
        self.update(|rows| {
            changed = rows
                .iter()
                .filter(|(id, row)| {
                    *id != to
                        && row.metadata["parentSessionId"] == from
                        && (live.contains(*id) || row.phase == Phase::Preparing)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in &changed {
                rows.get_mut(id).unwrap().metadata["parentSessionId"] = json!(to);
            }
            Ok(())
        })?;
        Ok(changed)
    }
    /// `to` continues `from` in another provider: it takes the place of
    /// `from` in the lineage, its parent's child and its children's parent.
    /// One write. Answers with the parent and the children.
    pub async fn continue_session(
        &self,
        from: &str,
        to: &str,
    ) -> Result<(Option<String>, Vec<String>)> {
        let _operation = self.operations.lock().await;
        let mut parent = None;
        let mut children = Vec::new();
        self.update(|rows| {
            if rows.get(to).is_none() {
                bail!("the new session has no launch record");
            }
            parent = rows
                .get_mut(from)
                .and_then(|row| row.metadata.as_object_mut())
                .and_then(|metadata| metadata.remove("parentSessionId"))
                .and_then(|parent| parent.as_str().map(str::to_owned))
                .filter(|parent| !parent.is_empty() && parent != to);
            children = rows
                .iter()
                .filter(|(id, row)| *id != to && row.metadata["parentSessionId"] == from)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &children {
                rows.get_mut(id).unwrap().metadata["parentSessionId"] = json!(to);
            }
            if let Some(parent) = &parent {
                rows.get_mut(to).unwrap().metadata["parentSessionId"] = json!(parent);
            }
            // What the Lookout started goes on reporting to it.
            if rows.get_mut(from).is_some_and(|row| {
                let metadata = row.metadata.as_object_mut();
                metadata.and_then(|metadata| metadata.remove(REPORTS_TO_LOOKOUT))
                    == Some(json!(true))
            }) {
                rows.get_mut(to).unwrap().metadata[REPORTS_TO_LOOKOUT] = json!(true);
            }
            Ok(())
        })?;
        Ok((parent, children))
    }
    /// Stop admission and join operations already accepted before engine teardown.
    pub fn request_close(&self) {
        self.closing
            .store(true, std::sync::atomic::Ordering::Release);
        self.stopping.notify_waiters();
    }
    async fn cancelled(&self) {
        let notified = self.stopping.notified();
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        notified.await;
    }
    async fn phase<T>(&self, name: &str, future: impl Future<Output = Result<T>>) -> Result<T> {
        let started = std::time::Instant::now();
        let result = tokio::select! {
            biased;
            _=self.cancelled()=>bail!("launch service is closing during {name}"),
            result=tokio::time::timeout(std::time::Duration::from_secs(30),future)=>result.map_err(|_|anyhow!("launch {name} timed out"))?,
        };
        tracing::info!(
            phase = name,
            elapsed_ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "agent launch"
        );
        result
    }
    pub async fn close(&self) {
        self.request_close();
        let _operation = self.operations.lock().await;
        self.discard_prewarm(None).await;
    }
    async fn launch_owned(&self, mut plan: Plan) -> Result<Value> {
        let _operation = self.operations.lock().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            bail!("agent launch service is closing");
        }
        validate(&plan)?;
        let _worktree_admission =
            claudemon::daemon::WorktreeAdmission::acquire(plan.request["cwd"].as_str().unwrap())?;
        if let Some(why) = worktree_taken_over(&plan) {
            bail!("{why}");
        }
        let inventory = self
            .phase("engine inventory", self.engine.sessions())
            .await?;
        let rows = inventory
            .as_array()
            .ok_or_else(|| anyhow!("daemon session inventory must be an array"))?;
        for row in rows {
            let id = row["session_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| anyhow!("daemon session inventory lacks identity"))?;
            if id == plan.session_id && row["mode"] != "stopped" {
                bail!("session is already live in the execution engine");
            }
        }
        let session = plan.session_id.clone();
        let endpoint = plan.endpoint;
        let provider = plan.provider.clone();
        let cwd = plan.request["cwd"].clone();
        // A resume pre-warmed for exactly this launch is already prepared and
        // its CLI already running: it keeps that generation's credential.
        let warm = self.adopt_prewarm(&plan).await;
        let generation = warm.as_ref().map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |warm| warm.generation().to_owned(),
        );
        // What a restart replays from a launch that never reached the engine
        // is its admission evidence (`recover_tracking` releases the workflow
        // reservation and settles the task). A launch carrying none, a resume,
        // leaves nothing to recover: its credential is swept against the live
        // set and the session's earlier record still stands on disk. So only
        // a launch with evidence pays a journal write here; every launch is
        // written before the engine is asked (below).
        let evidence = ["dispatchAdmission", "workflowReservationToken"]
            .iter()
            .any(|key| plan.metadata.get(*key).is_some());
        let committed = self.commit(
            |rows| {
                if rows.get(&session).is_some_and(|r| {
                    matches!(r.phase, Phase::Preparing | Phase::Running) || r.revocation_pending
                }) {
                    bail!("session launch already active or awaiting credential revocation");
                }
                rows.insert(
                    session.clone(),
                    LaunchRecord {
                        generation: generation.clone(),
                        provider: plan.provider.clone(),
                        cwd: plan.request["cwd"].as_str().unwrap().into(),
                        metadata: plan.metadata.clone(),
                        phase: Phase::Preparing,
                        revocation_pending: true,
                        receipt: None,
                        engine_attempted: false,
                        definitive_rejection: false,
                    },
                );
                Ok(())
            },
            evidence,
        );
        if let Err(error) = committed {
            // Taken from the hub's set above: nothing else would retire it.
            self.retire_warm(warm).await;
            return Err(error);
        }
        let mut engine_started = false;
        let mut engine_attempted = false;
        let result = async {
            match &warm {
                Some(warm) => {
                    plan.request = warm.request(&plan.request);
                    tracing::info!(session = %session, "agent launch adopts its pre-warm");
                }
                None => {
                    self.phase(
                        "preparation",
                        self.preparation.prepare(&mut plan, &generation),
                    )
                    .await?
                }
            }
            // Preparation may add arguments and environment, but must not switch
            // the identity or endpoint whose attribution was preregistered.
            validate(&plan)?;
            if plan.session_id != session
                || plan.endpoint != endpoint
                || plan.provider != provider
                || plan.request["cwd"] != cwd
            {
                bail!("preparation changed launch identity or destination");
            }
            self.update(|rows| {
                let row = rows.get_mut(&session).unwrap();
                row.metadata = plan.metadata.clone();
                row.engine_attempted = true;
                Ok(())
            })?;
            engine_attempted = true;
            let response = self
                .phase("engine admission", self.engine.spawn(&plan))
                .await?;
            engine_started = true;
            if response["session_id"] != session {
                bail!("spawn response changed session identity");
            }
            let receipt = plan.receipt(&response)?;
            self.update(|rows| {
                let row = rows.get_mut(&session).unwrap();
                row.phase = Phase::Running;
                row.receipt = Some(receipt.clone());
                Ok(())
            })?;
            Ok(receipt)
        }
        .await;
        match result {
            Ok(mut receipt) => {
                // A definitive spawn acknowledgement may say the engine did not
                // queue its initial prompt (including older response shapes).
                // Deliver once inside this owned launch task. Never enter this
                // branch after a lost spawn acknowledgement, and never turn a
                // message failure into a failed spawn inviting another process.
                if let Some(message) = plan.request["first_message"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    && receipt["messageQueued"] != true
                {
                    match self
                        .phase("initial message", self.engine.message(&session, message))
                        .await
                    {
                        Ok(()) => {
                            receipt["messageQueued"] = json!(true);
                        }
                        Err(error) => {
                            receipt["messageQueued"] = json!(false);
                            receipt["messageError"] = json!(format!(
                                "Initial message acknowledgement unavailable; do not retry automatically: {error}"
                            ));
                        }
                    }
                    if let Err(error) = self.update(|rows| {
                        rows.get_mut(&session).unwrap().receipt = Some(receipt.clone());
                        Ok(())
                    }) {
                        receipt["messageError"] = json!(format!(
                            "Initial message receipt could not be retained; do not retry automatically: {error}"
                        ));
                    }
                }
                Ok(receipt)
            }
            Err(error) => {
                let definitive_rejection = error
                    .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
                    .is_some()
                    && !engine_started;
                let error = if engine_attempted && !definitive_rejection {
                    anyhow!(
                        "launch admission may have executed for session {session}: {error}; inspect its outcome before retrying"
                    )
                } else {
                    error
                };
                let stop = if engine_started || (engine_attempted && !definitive_rejection) {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        self.engine.stop(&session),
                    )
                    .await
                    .map_err(|_| anyhow!("engine cleanup timed out"))
                    .and_then(|r| r)
                } else {
                    Ok(())
                };
                if let Some(warm) = warm.as_ref().filter(|_| !engine_started) {
                    // Never accepted, so not claimed (an engine refusal comes
                    // before its claim, and discards it there too) or, after
                    // a lost answer, claimed by a spawn the stop above ends:
                    // a discard by its token takes it only if still held.
                    self.discard_engine_warm(warm).await;
                }
                let revoke = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.preparation.revoke(&session, &generation),
                )
                .await
                .map_err(|_| anyhow!("credential cleanup timed out"))
                .and_then(|r| r);
                let journal = self.update(|rows| {
                    let row = rows.get_mut(&session).unwrap();
                    row.phase = if stop.is_ok() {
                        Phase::Failed
                    } else {
                        Phase::Running
                    };
                    row.revocation_pending = revoke.is_err();
                    row.definitive_rejection = definitive_rejection;
                    Ok(())
                });
                let details = [stop.err(), revoke.err(), journal.err()]
                    .into_iter()
                    .flatten()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>();
                if details.is_empty() {
                    Err(error)
                } else {
                    Err(anyhow!("{error}; cleanup: {}", details.join("; ")))
                }
            }
        }
    }
    /// Reconcile from a fresh daemon inventory while holding the launch lock.
    /// This avoids treating a queued old stopped event as evidence against a
    /// resumed generation. Missing/stopped rows revoke credentials; active rows
    /// recover a launch interrupted between engine acceptance and journal commit.
    /// A failed inventory request changes nothing and is retried by the observer.
    pub async fn reconcile(&self) -> Result<()> {
        let operation = self.operations.lock().await;
        self.reconcile_held(&operation).await
    }
    /// [`Self::reconcile`] for the session observer, which publishes every
    /// session's snapshots: it never waits there behind a launch. With one in
    /// progress the reconcile takes its place in line and runs on its own
    /// (`Ok` then says only that it is due). A resume asked for later queues
    /// behind it, so it still finds the stopped life's credential revoked.
    pub async fn reconcile_soon(self: &Arc<Self>) -> Result<()> {
        use std::{sync::atomic::Ordering, task::Poll};
        if let Ok(operation) = self.operations.try_lock() {
            return self.reconcile_held(&operation).await;
        }
        // One still waiting reads the inventory after this call, so it
        // covers whatever this caller saw.
        if self.reconcile_waiting.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let this = self.clone();
        let mut due = Box::pin(async move {
            let operation = this.operations.lock().await;
            this.reconcile_waiting.store(false, Ordering::Release);
            this.reconcile_held(&operation).await
        });
        // Polled here once: the lock is fair, so this fixes its place in line.
        if let Poll::Ready(result) = futures_util::poll!(&mut due) {
            return result;
        }
        tokio::spawn(async move {
            if let Err(error) = due.await {
                eprintln!("session credential reconciliation failed; will retry: {error}");
            }
        });
        Ok(())
    }
    async fn reconcile_held(&self, _operation: &tokio::sync::MutexGuard<'_, ()>) -> Result<()> {
        let inventory = self
            .phase("engine inventory", self.engine.sessions())
            .await?;
        let rows = inventory
            .as_array()
            .ok_or_else(|| anyhow!("daemon session inventory must be an array"))?;
        let mut active = std::collections::BTreeSet::new();
        // A pre-warm's credential is in use by its CLI, though no session is
        // live yet.
        active.extend(self.prewarmed_sessions());
        for row in rows {
            let id = row["session_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("daemon session inventory lacks identity"))?;
            if row["mode"] != "stopped" {
                active.insert(id.to_owned());
            }
        }
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            bail!("launch service closing during reconciliation");
        }
        // One journal write for every phase change, and one for every settled
        // revocation, rather than an fsync'd rewrite per record: a restart
        // reconciles every launch the last run left behind.
        // Read in place: this runs every few seconds over every launch ever
        // made, and almost always finds nothing to do.
        let (phases, revocations) = {
            let records = self.rows.lock().unwrap();
            let phases: Vec<(String, Phase)> = records
                .iter()
                .filter_map(|(session, row)| {
                    let next = if active.contains(session) {
                        (row.phase == Phase::Preparing).then_some(Phase::Running)
                    } else {
                        (row.phase != Phase::Stopped).then_some(Phase::Stopped)
                    };
                    next.map(|phase| (session.clone(), phase))
                })
                .collect();
            let revocations: Vec<(String, String)> = records
                .iter()
                .filter(|(session, row)| row.revocation_pending && !active.contains(*session))
                .map(|(session, row)| (session.clone(), row.generation.clone()))
                .collect();
            (phases, revocations)
        };
        if !phases.is_empty() {
            self.update(|rows| {
                for (session, phase) in &phases {
                    if let Some(row) = rows.get_mut(session) {
                        row.phase = phase.clone();
                    }
                }
                Ok(())
            })?;
        }
        let mut failures = Vec::new();
        let mut revoked = Vec::new();
        for (session, generation) in revocations {
            if self.closing.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.preparation.revoke(&session, &generation),
            )
            .await
            .map_err(|_| anyhow!("credential reconciliation timed out"))
            .and_then(|r| r)
            {
                Ok(()) => revoked.push((session, generation)),
                Err(error) => failures.push(format!("{session}: {error}")),
            }
        }
        if !revoked.is_empty() {
            // A relaunch during the revokes gets a new generation; leave its
            // pending revocation alone.
            self.update(|rows| {
                for (session, generation) in &revoked {
                    if let Some(row) = rows.get_mut(session)
                        && row.generation == *generation
                    {
                        row.revocation_pending = false;
                    }
                }
                Ok(())
            })?;
        }
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            bail!("launch service closing during reconciliation");
        }
        if let Err(error) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.preparation.sweep(&active),
        )
        .await
        .map_err(|_| anyhow!("credential sweep timed out"))
        .and_then(|r| r)
        {
            failures.push(error.to_string());
        }
        if !failures.is_empty() {
            bail!("credential reconciliation failed: {}", failures.join("; "));
        }
        Ok(())
    }
    /// The observer must supply the generation it saw, never guess it from a
    /// late stopped update after resume. Duplicate observations retry revocation.
    pub async fn stopped(&self, session: &str, generation: &str) -> Result<bool> {
        let _operation = self.operations.lock().await;
        let Some(row) = self.record(session) else {
            return Ok(false);
        };
        if row.generation != generation {
            return Ok(false);
        }
        self.update(|rows| {
            rows.get_mut(session).unwrap().phase = Phase::Stopped;
            Ok(())
        })?;
        if row.revocation_pending {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.preparation.revoke(session, generation),
            )
            .await
            .map_err(|_| anyhow!("credential cleanup timed out"))??;
            self.update(|rows| {
                rows.get_mut(session).unwrap().revocation_pending = false;
                Ok(())
            })?;
        }
        Ok(true)
    }
}
/// Fold a model, effort or access change into a launch record: `settings` and
/// `requestedSelection` for display, `launchSelection` for the next resume or
/// fork, which would otherwise pair the new model with the old one's window
/// and identity.
fn merge_controls(metadata: &mut Value, patch: &Value) {
    for key in ["model", "effort", "permissionMode"] {
        if let Some(value) = patch["settings"][key].as_str() {
            if !metadata["settings"].is_object() {
                metadata["settings"] = json!({});
            }
            metadata["settings"][key] = value.into();
        }
    }
    let requested = &patch["requestedSelection"];
    if requested.is_object() {
        metadata["requestedSelection"] = requested.clone();
    }
    let mut selection = metadata["launchSelection"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if patch["settings"]["model"].is_string() {
        if selection.get("modelIdentity") != requested.get("model") {
            selection.remove("exactModel");
        }
        for (key, value) in [
            ("modelIdentity", &requested["model"]),
            ("contextWindow", &requested["contextWindow"]),
        ] {
            if value.is_null() {
                selection.remove(key);
            } else {
                selection.insert(key.into(), value.clone());
            }
        }
    }
    if let Some(effort) = patch["settings"]["effort"].as_str() {
        selection.insert("effort".into(), effort.into());
    }
    if !selection.is_empty() {
        metadata["launchSelection"] = selection.into();
    }
}
fn validate(plan: &Plan) -> Result<()> {
    if plan.session_id.is_empty()
        || !plan
            .session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || matches!(plan.session_id.as_str(), "." | "..")
    {
        bail!("invalid session identifier");
    }
    if plan.request["session_id"] != plan.session_id {
        bail!("request session identity differs from launch plan");
    }
    if !matches!(plan.endpoint, "/sessions/spawn" | "/sessions/spawn-managed") {
        bail!("invalid launch endpoint");
    }
    let cwd = plan.request["cwd"]
        .as_str()
        .ok_or_else(|| anyhow!("launch requires cwd"))?;
    if !std::path::Path::new(cwd).is_absolute() || !std::fs::metadata(cwd)?.is_dir() {
        bail!("launch cwd must be an existing absolute directory");
    }
    Ok(())
}
