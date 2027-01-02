//! Concrete local spawn orchestration. Network adapters must apply the shared
//! provenance sanitizer before calling `spawn_sanitized`. Remote dispatch and
//! plugin launch callbacks remain explicit admission adapters, not fallbacks.
use super::{agent_task, codex_access, result_contracts::REPORTS_TO_LOOKOUT};
use crate::services::{
    accounts::profiles::{Profile, Profiles},
    launch::agent_lifecycle::Lifecycle,
    launch::dispatch_templates,
    launch::fleet_hooks::{DispatchAdmission, LaunchLineage, ReturningParent, WorkflowClaim},
    launch::review::ReviewSource,
    launch::spawn_plan::{self, Plan},
    platform::paths,
    sessions::{
        chat_items::{self, ChatItems},
        session_references::{self, SessionReferences},
        wanted::Holds,
    },
    shell::config::Config,
    workspace::git::foreign_code_guard,
    workspace::library::Library,
    workspace::worktrees::{Reservation, Worktrees, review_worktree},
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use workspacer_kernel::{
    ProjectPath, methods,
    remote::{Kind as Host, parse_pull_request},
};
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
/// What an `launch.fork` launch resumes: the source session, and the user
/// message it continues before (absent = the whole conversation).
#[derive(Clone, Debug)]
pub(super) struct ForkSource {
    pub(super) session: String,
    pub(super) before: Option<String>,
    /// The source's recorded project (`metadata.projectCwd`).
    pub(super) project: Option<ProjectPath>,
    /// The source's execution cwd, which the fork runs in.
    pub(super) cwd: ProjectPath,
    /// The transcript of a source that is no session of this hub (see
    /// `continue_outside`).
    pub(super) outside: Option<PathBuf>,
}
/// A session or message id as `launch.fork` accepts it: bounded and plain,
/// never a path segment that could climb.
pub(super) fn plain_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        && value != "."
        && value != ".."
}
/// Client-proposed session ids of launches in flight. Admission checks what
/// the hub and engine already know, but a launch records its session only
/// once it reaches the lifecycle, after its worktree and lineage: until
/// then this set is what makes a second proposal of the same id a refusal.
#[derive(Clone, Default)]
struct ProposedIds(Arc<Mutex<std::collections::HashSet<String>>>);

impl ProposedIds {
    /// Claim `id` until the returned guard drops; `None` while another
    /// launch holds it.
    fn reserve(&self, id: &str) -> Option<ProposedId> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_owned())
            .then(|| ProposedId {
                ids: self.clone(),
                id: id.to_owned(),
            })
    }
}

/// One launch's claim on its proposed id, released when the launch settles:
/// success (the lifecycle knows the id by then), failure, or a dropped call.
struct ProposedId {
    ids: ProposedIds,
    id: String,
}

impl Drop for ProposedId {
    fn drop(&mut self) {
        self.ids
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
    }
}

pub struct SpawnCoordinator {
    config: Arc<Config>,
    profiles: Profiles,
    library: Library,
    home: PathBuf,
    pub lifecycle: Arc<Lifecycle>,
    /// Fleet's dispatch records and workflow runtime, behind Launch's port.
    workflow: Arc<dyn DispatchAdmission>,
    worktrees: Arc<Worktrees>,
    /// Fleet's manager replacement journal, behind Launch's port.
    replacements: Mutex<Option<Arc<dyn LaunchLineage>>>,
    returning: std::sync::OnceLock<Arc<dyn ReturningParent>>,
    /// Client-proposed session ids whose launches have not settled yet.
    proposing: ProposedIds,
    launch_integrations: Mutex<Option<(crate::Handle, Arc<crate::plugins::launch::Preparation>)>>,
    /// The recorded Lookout's session, behind Fleet's port: no launch is
    /// ever its child.
    lookout_session: Mutex<Option<LookoutSession>>,
    /// Where a launch's `references` are kept (Sessions' store).
    references: Mutex<Option<Arc<SessionReferences>>>,
    /// Finds and links the pull request a `reviewPullRequest` launch is about.
    reviews: Mutex<Option<Arc<dyn ReviewSource>>>,
    /// Moves what belongs to a conversation to the session continuing it.
    carry_over: Mutex<Option<CarryOver>>,
    /// Where a chat says what was started from it, and a new one what it is about.
    chat_items: std::sync::OnceLock<Arc<ChatItems>>,
    /// Keeps the sessions a launch reads from expiring under it.
    holds: std::sync::OnceLock<Holds>,
    /// Where a slow launch says what it is doing (`launch.progress`).
    events: Mutex<Option<crate::Handle>>,
    accepting: Mutex<bool>,
    active: AtomicUsize,
    idle: tokio::sync::Notify,
    stopping: tokio::sync::Notify,
}
/// Which launch this is: an ordinary one, the Lookout's own, or a resume
/// that must rejoin its conversation (never start fresh).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    User,
    Lookout,
    Rejoin,
    /// `launch.prewarm`: resolve a resume exactly as `launch.spawn` would,
    /// then pre-warm it instead of launching it, for this client.
    Prewarm(crate::services::launch::agent_lifecycle::PrewarmOwner),
}
/// Names the recorded Lookout's session, if there is one.
pub type LookoutSession = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// A provider switch's new session (second) has started: it takes over what
/// belongs to the one it continues (first), all of it or nothing (Sessions).
pub type CarryOver = Arc<
    dyn Fn(String, String) -> futures_util::future::BoxFuture<'static, Result<()>> + Send + Sync,
>;

/// Sessions the Lookout starts belong to the user: a launch that names the
/// Lookout (`lookout`) as its parent or dispatch owner loses that claim.
/// Returns whether it changed anything.
pub fn unparent_from_lookout(params: &mut Value, lookout: &str) -> bool {
    let Some(map) = params.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for key in ["parentSessionId", "dispatchOwnerSessionId"] {
        if !lookout.is_empty() && map.get(key).and_then(Value::as_str) == Some(lookout) {
            map.remove(key);
            changed = true;
        }
    }
    changed
}

impl SpawnCoordinator {
    /// Name the recorded Lookout, whose session is never a launch's parent.
    pub fn set_lookout_session(&self, lookout: LookoutSession) {
        *self.lookout_session.lock().unwrap() = Some(lookout);
    }
    /// Keep the tickets and links a launch brings in `store`.
    pub fn set_references(&self, store: Arc<SessionReferences>) {
        *self.references.lock().unwrap() = Some(store);
    }
    /// Sessions moves what a continued session has through `carry_over`.
    pub fn set_carry_over(&self, carry_over: CarryOver) {
        *self.carry_over.lock().unwrap() = Some(carry_over);
    }
    /// Hold the sessions a launch reads in `holds`.
    pub(crate) fn set_holds(&self, holds: Holds) {
        let _ = self.holds.set(holds);
    }
    /// Let launches review pull requests `source` finds.
    pub fn set_reviews(&self, source: Arc<dyn ReviewSource>) {
        *self.reviews.lock().unwrap() = Some(source);
    }
    pub fn new(
        directory: PathBuf,
        home: PathBuf,
        config: Arc<Config>,
        lifecycle: Arc<Lifecycle>,
        workflow: Arc<dyn DispatchAdmission>,
        worktrees: Arc<Worktrees>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            profiles: Profiles::new(directory.clone()),
            library: Library::new(directory),
            home,
            lifecycle,
            workflow,
            worktrees,
            replacements: Mutex::new(None),
            returning: std::sync::OnceLock::new(),
            proposing: ProposedIds::default(),
            launch_integrations: Mutex::new(None),
            lookout_session: Mutex::new(None),
            references: Mutex::new(None),
            carry_over: Mutex::new(None),
            holds: std::sync::OnceLock::new(),
            reviews: Mutex::new(None),
            chat_items: std::sync::OnceLock::new(),
            events: Mutex::new(None),
            accepting: Mutex::new(true),
            active: AtomicUsize::new(0),
            idle: tokio::sync::Notify::new(),
            stopping: tokio::sync::Notify::new(),
        })
    }
    pub(crate) fn set_chat_items(&self, chat_items: Arc<ChatItems>) {
        let _ = self.chat_items.set(chat_items);
    }
    pub fn set_events(&self, hub: crate::Handle) {
        *self.events.lock().unwrap() = Some(hub);
    }
    /// Tell the launch's clients that session `id` is running setup command
    /// `index` of `total` in its new worktree.
    fn report_setup(&self, id: &str, command: &str, index: usize, total: usize) {
        let Some(hub) = self.events.lock().unwrap().clone() else {
            return;
        };
        let event = crate::protocol::Event::new(
            workspacer_kernel::events::LAUNCH_PROGRESS,
            "hub",
            json!({"sessionId":id,"stage":"setup","command":command,"index":index,"total":total}),
        );
        if let Err(error) = hub.publish(event) {
            tracing::debug!(%error, "a launch's setup progress was not published");
        }
    }
    pub(crate) fn set_replacements(&self, state: Arc<dyn LaunchLineage>) {
        *self.replacements.lock().unwrap() = Some(state);
    }
    pub(crate) fn set_returning(&self, parents: Arc<dyn ReturningParent>) {
        let _ = self.returning.set(parents);
    }
    /// Put the state of its children before the message `params` resume a
    /// session with. The session told, for [`ReturningParent::children_told`].
    fn note_children(&self, params: &mut Value) -> Option<(Arc<dyn ReturningParent>, String)> {
        let id = text(params, "resumeSessionId").to_owned();
        let message = text(params, "message");
        // A command stays one.
        if id.is_empty() || message.trim().is_empty() || message.starts_with('/') {
            return None;
        }
        let parents = self.returning.get()?;
        let note = parents.children_note(&id)?;
        params["message"] = format!("{note}{message}").into();
        Some((parents.clone(), id))
    }
    pub fn set_launch_integrations(
        &self,
        hub: crate::Handle,
        preparation: Arc<crate::plugins::launch::Preparation>,
    ) {
        *self.launch_integrations.lock().unwrap() = Some((hub, preparation));
    }
    pub async fn spawn_for(
        self: &Arc<Self>,
        caller: crate::Caller,
        params: Value,
    ) -> Result<Value> {
        self.spawn_admitted(params, Some(caller), None, None, Role::User)
            .await
    }
    /// `launch.prewarm`: with `launch.spawn`'s params for resuming a paused
    /// Claude stream session (no message), start its CLI now so the message
    /// that resumes it does not wait for the CLI to boot; the `launch.spawn`
    /// that follows with the same params adopts it. `{cancel: true,
    /// resumeSessionId?}` discards it instead. Off unless
    /// `sessions.prewarmResume` is on. Answers `{prewarmed, reason?}` or
    /// `{discarded}`. Each client (bus connection) holds its own: its next
    /// pre-warm replaces only its own, and its cancel discards only its own.
    pub async fn prewarm_for(
        self: &Arc<Self>,
        caller: crate::Caller,
        params: Value,
    ) -> Result<Value> {
        self.prewarm_sanitized_by(caller.connection_id, params)
            .await
    }
    /// [`Self::prewarm_for`] for params already sanitized. A pre-warm never
    /// takes a launch integration, the one thing the caller decides.
    pub async fn prewarm_sanitized(self: &Arc<Self>, params: Value) -> Result<Value> {
        self.prewarm_sanitized_by(0, params).await
    }
    /// [`Self::prewarm_sanitized`] for client `owner`.
    pub async fn prewarm_sanitized_by(
        self: &Arc<Self>,
        owner: crate::services::launch::agent_lifecycle::PrewarmOwner,
        mut params: Value,
    ) -> Result<Value> {
        let map = params
            .as_object_mut()
            .ok_or_else(|| anyhow!("launch.prewarm parameters must be an object"))?;
        if map.remove("cancel").is_some_and(|c| c == true) {
            let session = match map.get("resumeSessionId") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.clone()),
                Some(_) => bail!("resumeSessionId must be a string"),
            };
            return Ok(
                json!({"discarded": self.lifecycle.discard_prewarm_by(owner, session.as_deref()).await}),
            );
        }
        if !crate::services::shell::config::prewarm_resume(&self.config.get()) {
            return Ok(json!({"prewarmed": false, "reason": "off"}));
        }
        if text(&params, "resumeSessionId").is_empty() {
            return Ok(json!({"prewarmed": false, "reason": "unsupported"}));
        }
        if params.get("message").is_some_and(|m| !m.is_null()) {
            bail!("launch.prewarm carries no message");
        }
        self.spawn_admitted(params, None, None, None, Role::Prewarm(owner))
            .await
    }
    /// `launch.fork {sessionId, atMessageId?, label?}`: launch a NEW stream
    /// session that continues a session this hub launched — the whole
    /// conversation, or only what came before the user message `atMessageId`
    /// (the `uuid` its conversation item carries). Claude resumes the source
    /// with `--fork-session`; Codex opens `thread/fork` on the source thread.
    ///
    /// The fork takes the source's launch record as its template: provider,
    /// working directory, profile, library MCP servers, parent and model.
    /// Never its manager role, label, permission bypass or launch
    /// integration, and the fork source rides out of band — no launch.spawn
    /// caller can name one.
    pub async fn fork_for(self: &Arc<Self>, caller: crate::Caller, params: Value) -> Result<Value> {
        let (spawn, fork) = self.fork_plan(&params)?;
        // A Peer may not carry the Lookout's conversation into a session
        // it can then steer (see `sessions::peer_lookout`).
        if caller.federated
            && self
                .lifecycle
                .record(&fork.session)
                .is_some_and(|source| source.metadata["lookout"] == true)
        {
            return Err(crate::services::sessions::peer_lookout::refusal(
                methods::LAUNCH_FORK,
            ));
        }
        self.spawn_admitted(spawn, Some(caller), None, Some(fork), Role::User)
            .await
    }
    fn fork_plan(&self, params: &Value) -> Result<(Value, ForkSource)> {
        if !params.is_object() {
            bail!("launch.fork parameters must be an object");
        }
        let id = |key: &str, required: bool| -> Result<Option<String>> {
            match params.get(key) {
                None | Some(Value::Null) if !required => Ok(None),
                Some(Value::String(value)) if plain_id(value) => Ok(Some(value.clone())),
                _ => bail!("launch.fork requires {{ sessionId, atMessageId? }} as plain ids"),
            }
        };
        let session = id("sessionId", true)?.unwrap_or_default();
        let before = id("atMessageId", false)?;
        let label = match params.get("label") {
            None | Some(Value::Null) => None,
            Some(Value::String(label)) => Some(label.clone()),
            Some(_) => bail!("label must be a string"),
        };
        let source = self
            .lifecycle
            .record(&session)
            .filter(|source| !source.forgotten())
            .ok_or_else(|| {
                anyhow!("launch.fork: this hub has no launch record for that session")
            })?;
        if !matches!(source.provider.as_str(), "claude" | "codex") {
            bail!("launch.fork supports Claude and Codex sessions");
        }
        if !text(&source.metadata["settings"], "launchIntegrationId").is_empty() {
            bail!("launch.fork: a session launched through a launch integration cannot be forked");
        }
        // Never more permissive than the source: its own permission mode,
        // with a bypass demoted to the provider default, and skipPermissions
        // stated false so no config default can widen it (the lineage grants
        // are switched off in `routed`).
        let settings = &source.metadata["settings"];
        let mut spawn = json!({
            "provider": source.provider,
            "cwd": source.cwd,
            "transport": "stream",
            "manager": false,
            "skipPermissions": false,
        });
        let mode = text(settings, "permissionMode");
        if source.provider == "claude" {
            spawn["permissionMode"] = json!(match mode {
                "" | "bypassPermissions" | "yolo" => "default",
                mode => mode,
            });
        } else {
            codex_access::hold_to(&mut spawn, &source.metadata);
        }
        let selection = &source.metadata["launchSelection"];
        for (key, value) in [
            ("profileId", &settings["profileId"]),
            ("mcpItemIds", &settings["mcpItemIds"]),
            ("model", &settings["model"]),
            ("modelIdentity", &selection["modelIdentity"]),
            ("effort", &selection["effort"]),
            ("contextWindow", &selection["contextWindow"]),
            ("exactModel", &selection["exactModel"]),
            ("parentSessionId", &source.metadata["parentSessionId"]),
            ("toolsAsk", &settings["toolsAsk"]),
        ] {
            if !value.is_null() {
                spawn[key] = value.clone();
            }
        }
        if let Some(label) = label.filter(|l| !l.trim().is_empty()) {
            spawn["label"] = json!(label);
        }
        // The project identity is the source's PROJECT, not the worktree it
        // executed in (as for a resume).
        let project = source.metadata["projectCwd"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(ProjectPath::from);
        Ok((
            spawn,
            ForkSource {
                session,
                before,
                project,
                cwd: source.cwd.clone(),
                outside: None,
            },
        ))
    }
    /// Only the lease receiver can construct this non-cloneable admission.
    /// A failed/unknown execution never makes its durable lease reusable.
    pub async fn spawn_remote(
        self: &Arc<Self>,
        caller: crate::Caller,
        admission: crate::services::topology::remote_dispatch::RemoteAdmission,
        input: Value,
    ) -> Result<Value> {
        if !input.is_object()
            || input["provider"] != admission.provider()
            || input["cwd"] != admission.cwd()
        {
            bail!("remote launch differs from its consumed lease");
        }
        // An ACP agent is this hub owner's own config entry; a peer cannot
        // name one, so its launches stay on the hub that configures it.
        if admission.provider() == "acp" {
            bail!("ACP agents launch only on the hub whose config lists them, not from a peer");
        }
        // The lease names this launch's session; nothing else may.
        if input.get("sessionId").is_some_and(|id| !id.is_null()) {
            bail!("sessionId cannot be proposed for a leased remote launch");
        }
        let mut params = json!({"provider":admission.provider(),"cwd":admission.cwd(),"transport":"stream","manager":false,"trackTask":false,"toolScope":"operator"});
        // Remote provenance is deliberately not a local parent authority. Shared
        // caller sanitization has already attenuated model and permission fields.
        for key in [
            "message",
            "label",
            "model",
            "modelIdentity",
            "effort",
            "contextWindow",
            "exactModel",
            "permissionMode",
            "skipPermissions",
            "fullAccess",
            "resultSchema",
        ] {
            if let Some(value) = input.get(key) {
                params[key] = value.clone();
            }
        }
        self.spawn_admitted(params, Some(caller), Some(admission), None, Role::User)
            .await
    }
    pub fn launch_configuration(&self, options: &Value) -> Result<String> {
        let profile = self.profiles.get(text(options, "profileId"));
        let encoded = format!(
            "{{\"profile\":{},\"launchIntegrationId\":{}}}",
            serde_json::to_string(&profile)?,
            serde_json::to_string(options.get("launchIntegrationId").unwrap_or(&Value::Null))?
        );
        Ok(format!("{:x}", Sha256::digest(encoded.as_bytes())))
    }
    /// Own all admitted work, including checkout/setup, beyond RPC cancellation.
    pub async fn spawn_sanitized(self: &Arc<Self>, params: Value) -> Result<Value> {
        self.spawn_admitted(params, None, None, None, Role::User)
            .await
    }
    /// Resume a stopped session (`resumeSessionId`) that must rejoin its own
    /// conversation: the engine refuses it, or ends it with an error, rather
    /// than start a fresh conversation under the old id (`require_resume`).
    /// An ordinary launch otherwise (`lookout.resume` picks threads back up
    /// this way): never the Lookout's role.
    pub async fn spawn_rejoin(self: &Arc<Self>, params: Value) -> Result<Value> {
        if text(&params, "resumeSessionId").is_empty() {
            bail!("a rejoin names the session it resumes");
        }
        self.spawn_admitted(params, None, None, None, Role::Rejoin)
            .await
    }
    /// Launch (or resume) the hub's Lookout session: the internal `lookout`
    /// role, which no wire caller can name (see `spawn_plan::lookout_role`).
    pub async fn spawn_lookout(self: &Arc<Self>, params: Value) -> Result<Value> {
        self.spawn_admitted(params, None, None, None, Role::Lookout)
            .await
    }
    pub(super) async fn spawn_admitted(
        self: &Arc<Self>,
        params: Value,
        caller: Option<crate::Caller>,
        remote: Option<crate::services::topology::remote_dispatch::RemoteAdmission>,
        fork: Option<ForkSource>,
        role: Role,
    ) -> Result<Value> {
        {
            let accepting = self.accepting.lock().unwrap();
            if !*accepting {
                bail!("spawn coordinator is closing");
            }
            self.active.fetch_add(1, Ordering::AcqRel);
        }
        struct Active(Arc<SpawnCoordinator>);
        impl Drop for Active {
            fn drop(&mut self) {
                if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
                    self.0.idle.notify_waiters();
                }
            }
        }
        let active = Active(self.clone());
        tokio::spawn(async move {
            // The whole of what a `launch.spawn` caller waits for; the
            // lifecycle's own phases log beside it under the same message.
            let started = std::time::Instant::now();
            let mut params = params;
            // A client's own launch: the hub's sends say it themselves.
            let told = caller
                .is_some()
                .then(|| active.0.note_children(&mut params))
                .flatten();
            let result = active
                .0
                .spawn_owned(params, caller, remote, fork, role)
                .await;
            if let Some((parents, id)) = told {
                parents.children_told(&id, result.is_ok());
            }
            launch_timing("spawn total", started, result.is_ok());
            drop(active);
            result
        })
        .await?
    }
    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
    pub async fn close(&self) {
        *self.accepting.lock().unwrap() = false;
        self.stopping.notify_waiters();
        self.lifecycle.request_close();
        loop {
            let notified = self.idle.notified();
            if self.active.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
    async fn cancelled(&self) {
        let notified = self.stopping.notified();
        if !*self.accepting.lock().unwrap() {
            return;
        }
        notified.await;
    }
    async fn preparation<T>(
        &self,
        future: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        tokio::select! {
            biased;
            _=self.cancelled()=>bail!("spawn coordinator is closing"),
            result=tokio::time::timeout(std::time::Duration::from_secs(900),future)=>result.map_err(|_|anyhow!("spawn preparation timed out"))?,
        }
    }
    fn dispatch_owner(&self, params: &Value) -> Value {
        let parent = text(params, "parentSessionId");
        if !parent.is_empty() && text(params, "dispatchOwnerSessionId") == parent {
            self.workflow.owner_snapshot(parent).unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    }
    fn tracking_input(&self, params: &Value, project: &str) -> Value {
        let mut input = json!({"owner":self.dispatch_owner(params),"projectCwd":project});
        for key in [
            "trackTask",
            "taskId",
            "stage",
            "afterDispatchId",
            "retrySourceSessionId",
            "workflowStepId",
        ] {
            if let Some(value) = params.get(key) {
                input[key] = value.clone();
            }
        }
        input
    }
    /// Whether `id` names a session this hub recorded (live or ended) rather
    /// than a federated peer's or an unknown one.
    fn is_local_session(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        let row = self
            .workflow
            .owner_snapshot(id)
            .or_else(|| self.lifecycle.record(id).map(|record| record.metadata));
        let row = row.or_else(|| {
            self.replacements
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|state| state.metadata(id))
        });
        row.is_some_and(|row| row["hub"].as_str().is_none_or(str::is_empty))
    }
    /// A client-proposed id for a NEW session: exactly the form this hub
    /// mints (a version 4 UUID, lowercase and hyphenated, so one session has
    /// one spelling), and naming nothing this hub or its engine has seen. An
    /// id is never a way to adopt, replace or resume a session.
    async fn admit_proposed_id(&self, id: &str) -> Result<ProposedId> {
        let fresh = uuid::Uuid::parse_str(id).is_ok_and(|uuid| {
            uuid.get_version_num() == 4 && uuid.as_hyphenated().to_string() == id
        });
        if !fresh {
            bail!("sessionId must be a new version 4 UUID in lowercase hyphenated form");
        }
        // Taken before anything is looked up, and held until this launch
        // settles: a second launch proposing the same id is refused here,
        // before it has a worktree, lineage metadata or a reservation.
        let Some(reserved) = self.proposing.reserve(id) else {
            bail!("sessionId is already in use; propose a new one");
        };
        let known = self.lifecycle.contains(id)
            || self.workflow.owner_snapshot(id).is_some()
            || self
                .replacements
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|state| state.metadata(id).is_some())
            || self.lifecycle.engine_knows(id).await?;
        if known {
            bail!("sessionId is already in use; propose a new one");
        }
        Ok(reserved)
    }
    /// [`unparent_from_lookout`] for the recorded Lookout, and for a former
    /// one (its launch record says so) still finishing a turn.
    fn unparent_from_any_lookout(&self, params: &mut Value) -> bool {
        let recorded = self
            .lookout_session
            .lock()
            .unwrap()
            .clone()
            .and_then(|session| session());
        let mut lookouts: Vec<String> = recorded.into_iter().collect();
        for key in ["parentSessionId", "dispatchOwnerSessionId"] {
            let named = text(params, key);
            if !named.is_empty()
                && self
                    .lifecycle
                    .record(named)
                    .is_some_and(|record| record.metadata["lookout"] == true)
            {
                lookouts.push(named.to_owned());
            }
        }
        let mut changed = false;
        for lookout in &lookouts {
            changed |= unparent_from_lookout(params, lookout);
        }
        changed
    }
    /// The chat a new session is started from, and whether its agent does it
    /// rather than the user: the parent the launch names, which admission let it
    /// name. Read before the Lookout is dropped as one, as its chat has it too.
    ///
    /// None for a session that goes on from another (a resume, a provider
    /// switch): nothing was started. Nor for another hub's call, or a parent on
    /// another machine: that chat is not here.
    fn asked_in(&self, params: &Value, caller: Option<&crate::Caller>) -> Option<(String, bool)> {
        let parent = text(params, "parentSessionId");
        if caller.is_some_and(|caller| caller.federated)
            || !text(params, "resumeSessionId").is_empty()
            || !text(params, "continuesFrom").is_empty()
            || !self.is_local_session(parent)
        {
            return None;
        }
        // The facade names the owner for an agent alone. Without one, only the
        // user's own connection is the user: an agent's shell has its token.
        let agent = text(params, "dispatchOwnerSessionId") == parent
            || !caller.is_some_and(crate::services::workspace::tickets::write::in_person);
        Some((parent.to_owned(), agent))
    }
    fn has_fleet_ancestor(&self, parent: &str) -> bool {
        // Most launches name no parent: nothing to walk, nothing to copy.
        if parent.is_empty() {
            return false;
        }
        let replacements = self.replacements.lock().unwrap().clone();
        // This coordinator's own lifecycle and replacement state, in the
        // order `Services` registers them.
        let mut enrichers = crate::services::sessions::snapshots::SnapshotEnrichers::default();
        enrichers.register(self.lifecycle.clone());
        if let Some(state) = &replacements {
            enrichers
                .register(state.clone()
                    as Arc<dyn crate::services::sessions::snapshots::SnapshotEnricher>);
        }
        let mut next = parent.to_owned();
        let mut seen = std::collections::BTreeSet::new();
        // Permission preference only: no token scope/host authority is inferred.
        // Follow host-recorded ancestry even if a parent's live row has ended,
        // as the Go meta store did. Bound concurrent lineage churn as well as
        // ordinary cycles; raw caller-supplied role or grant flags are not read.
        while !next.is_empty() && seen.len() < 4096 && seen.insert(next.clone()) {
            let row = self
                .workflow
                .owner_snapshot(&next)
                .or_else(|| {
                    // One record per step, never the whole journal.
                    self.lifecycle.record(&next).map(|record| {
                        let mut row = record.metadata;
                        row["sessionId"] = json!(next);
                        row
                    })
                })
                .or_else(|| {
                    replacements
                        .as_ref()
                        .and_then(|state| state.metadata(&next))
                });
            let Some(row) = row else {
                return false;
            };
            if row["hub"].as_str().is_some_and(|hub| !hub.is_empty()) {
                return false;
            }
            let row = enrichers.apply(row);
            if row["isWakeTarget"] == true {
                return true;
            }
            next = text(&row, "parentSessionId").to_owned();
        }
        false
    }
    fn resolve(
        &self,
        params: &Value,
        config: &Value,
        id: &str,
        fork: bool,
        assistant: Option<spawn_plan::Assistant>,
        implied: bool,
    ) -> Result<Plan> {
        let started = std::time::Instant::now();
        let plan = self.resolve_untimed(params, config, id, fork, assistant, implied);
        launch_timing("resolve", started, plan.is_ok());
        plan
    }
    /// The account `launch.models` lists for: the profile the caller names,
    /// else the one `sessionId` runs on (none recorded: the default login),
    /// else the one a new session would take.
    pub fn models_profile(&self, params: &Value) -> Option<Profile> {
        let named = text(params, "profileId");
        if !named.is_empty() {
            return self.profiles.get(named);
        }
        let session = text(params, "sessionId");
        if let Some(record) = (!session.is_empty())
            .then(|| self.lifecycle.record(session))
            .flatten()
            .filter(|record| !record.forgotten())
        {
            return self
                .profiles
                .get(text(&record.metadata["settings"], "profileId"));
        }
        self.profiles.default_for("claude")
    }
    /// The Claude config folder profile `id` signs in from, as a launch on it
    /// is given it: blank for the default login, `None` for no such profile.
    pub fn claude_root(&self, id: &str) -> Option<String> {
        let profile = self.profiles.get(id).filter(|p| p.serves("claude"))?;
        Some(
            crate::services::accounts::profiles::config_root(&profile, &self.home)
                .map(|root| root.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    }
    /// The launch profile a new session runs on: the one the launch names,
    /// else the one its source or parent session runs on, else the user's
    /// default. Written into `params`, so the plan records it on the session
    /// and a resume keeps it. `true` when the launch did not name it.
    ///
    /// A resume or a fork is left alone: its conversation lives in the
    /// account it ran on, and its record already says which.
    fn choose_profile(&self, params: &mut Value, config: &Value) -> Result<bool> {
        if !text(params, "resumeSessionId").is_empty() {
            return Ok(false);
        }
        let named = text(params, "profileId").to_owned();
        if !named.is_empty() {
            if self.profiles.get(&named).is_none() {
                bail!("launch profile {named:?} no longer exists; choose another account");
            }
            return Ok(false);
        }
        let provider = spawn_plan::launch_provider(params, config);
        let inherited = [
            text(params, "accountFrom"),
            text(params, "continuesFrom"),
            text(params, "parentSessionId"),
            text(params, "dispatchOwnerSessionId"),
        ]
        .into_iter()
        .filter(|id| !id.is_empty())
        .filter_map(|id| self.lifecycle.record(id))
        .filter_map(|record| {
            self.profiles
                .get(text(&record.metadata["settings"], "profileId"))
        })
        .find(|profile| profile.serves(&provider));
        let chosen = inherited.or_else(|| self.profiles.default_for(&provider));
        let Some(profile) = chosen else {
            return Ok(false);
        };
        params["profileId"] = json!(profile.id);
        Ok(true)
    }
    fn resolve_untimed(
        &self,
        params: &Value,
        config: &Value,
        id: &str,
        fork: bool,
        assistant: Option<spawn_plan::Assistant>,
        implied: bool,
    ) -> Result<Plan> {
        let mut profile = self.profiles.get(text(params, "profileId"));
        if implied && let Some(profile) = &mut profile {
            spawn_plan::yield_to_launch(profile, params);
        }
        let parent = text(params, "parentSessionId");
        // A fork is never more permissive than its source: the lineage-based
        // grants (fleetFullAccess / childFullAccess / lookout.fullAccess) are
        // not applied to it, nor to a launch in somebody else's code.
        let fleet = if fork {
            spawn_plan::Lineage::default()
        } else {
            spawn_plan::Lineage {
                fleet: self.has_fleet_ancestor(parent),
                local_child: self.is_local_session(parent),
                assistant,
            }
        };
        spawn_plan::resolve(params, config, profile.as_ref(), &self.home, id, fleet)
    }
    /// Replay only bookkeeping for positively acknowledged launches. Never
    /// repeat provider execution or infer first-message delivery from liveness.
    pub async fn recover_tracking(&self) -> Result<()> {
        let mut failures = Vec::new();
        for (session, record) in self.lifecycle.records() {
            let Some(mut input) = record.metadata.get("dispatchAdmission").cloned() else {
                continue;
            };
            let operation = text(&record.metadata, "launchOperationId");
            let token = text(&record.metadata, "workflowReservationToken");
            let task = text(&record.metadata, "taskId");
            let result = async {
                if record.receipt.is_none() {
                    if record.engine_attempted && !record.definitive_rejection {
                        return Ok(());
                    }
                    if !matches!(
                        record.phase,
                        crate::services::launch::agent_lifecycle::Phase::Stopped
                            | crate::services::launch::agent_lifecycle::Phase::Failed
                    ) {
                        return Ok(());
                    }
                } else {
                    let owner = text(&record.metadata, "parentSessionId");
                    input["owner"] = self.workflow.owner_snapshot(owner).unwrap_or(Value::Null);
                    let receipt = self.workflow.accept(input, &mut || {
                        if !token.is_empty() {
                            self.workflow.require_manager(
                                &self.workflow.owner_snapshot(owner).unwrap_or(Value::Null),
                            )?;
                        }
                        Ok(())
                    })?;
                    if let Some(receipt) = receipt {
                        self.lifecycle
                            .bind_dispatch(&session, operation, &receipt)
                            .await?;
                    }
                }
                if !token.is_empty() {
                    self.workflow.release_workflow_dispatch(task, token)?;
                }
                self.lifecycle.finish_dispatch(&session, operation).await
            }
            .await;
            if let Err(error) = result {
                failures.push(format!("{session}: {error}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            bail!(
                "launch bookkeeping recovery failed: {}",
                failures.join("; ")
            )
        }
    }
    /// Refuse to resume a session that was deleted from History. One that ran
    /// in a terminal since is a session again. An id that neither this hub nor
    /// the engine ever saw may be a conversation of the provider's own, but
    /// only a caller that names its folder knows that.
    async fn assert_not_deleted(
        &self,
        params: &Value,
        previous: Option<&crate::services::launch::agent_lifecycle::LaunchRecord>,
    ) -> Result<()> {
        let id = text(params, "resumeSessionId");
        let asked = match previous {
            Some(record) => record.forgotten(),
            None => !id.is_empty() && text(params, "cwd").trim().is_empty(),
        };
        if !asked || !plain_id(id) {
            return Ok(());
        }
        match (self.lifecycle.engine_lost(id).await, previous) {
            (Ok(false), _) => Ok(()),
            (Ok(true), Some(_)) => {
                bail!("This session was deleted from History and cannot be resumed.")
            }
            (Ok(true), None) => bail!(
                "Workspacer does not know this session: it was deleted from History, or the folder it ran in (cwd) must be named."
            ),
            (Err(error), Some(_)) => Err(error.context("the session could not be looked up")),
            // Nothing says that it was deleted.
            (Err(_), None) => Ok(()),
        }
    }
    async fn spawn_owned(
        &self,
        mut params: Value,
        caller: Option<crate::Caller>,
        remote: Option<crate::services::topology::remote_dispatch::RemoteAdmission>,
        fork: Option<ForkSource>,
        role: Role,
    ) -> Result<Value> {
        let lookout = role == Role::Lookout;
        let rejoin = role == Role::Rejoin;
        let prewarm = match role {
            Role::Prewarm(owner) => Some(owner),
            _ => None,
        };
        let map = params
            .as_object_mut()
            .ok_or_else(|| anyhow!("spawn parameters must be an object"))?;
        // Internal claims originate only from this operation, never wire JSON.
        map.remove("workflowReservationToken");
        map.remove("projectCwd");
        // The id a client proposes for the session it is about to launch,
        // so it can show the thread before this call answers.
        let proposed = match map.remove("sessionId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(id),
            Some(_) => bail!("sessionId must be a string"),
        };
        // What the launch takes up or reads stays while it runs.
        let _held = match self.holds.get() {
            Some(holds) => Some(holds.hold(&[
                text(&params, "resumeSessionId"),
                text(&params, "continuesFrom"),
                text(&params, "accountFrom"),
                text(&params, "parentSessionId"),
                fork.as_ref().map_or("", |fork| fork.session.as_str()),
            ])?),
            None => None,
        };
        // A wire `lookout` key is no spawn key and reaches nothing: the role
        // rides out of band, and a resume keeps it.
        let previous = self.lifecycle.record(text(&params, "resumeSessionId"));
        self.assert_not_deleted(&params, previous.as_ref()).await?;
        let lookout = lookout
            || previous
                .as_ref()
                .is_some_and(|prior| prior.metadata["lookout"] == true);
        if rejoin && lookout {
            bail!("an assistant's own session is not picked back up as a thread");
        }
        // A Peer hub reaches this hub's Lookout only through `lookout.tell`:
        // resuming one of its conversations would make the Peer's message
        // the Lookout's unlabelled first turn. The broker refused this
        // already (`sessions::peer_lookout`); the launch record says it here.
        if lookout && role == Role::User && caller.as_ref().is_some_and(|caller| caller.federated) {
            return Err(crate::services::sessions::peer_lookout::refusal(
                methods::LAUNCH_SPAWN,
            ));
        }
        // Only a plain resume is pre-warmed: nothing that admits, reserves
        // or creates anything before the launch, and never the assistant.
        if prewarm.is_some()
            && (lookout
                || remote.is_some()
                || fork.is_some()
                // A session another hub dispatched here answers to that hub.
                || previous
                    .as_ref()
                    .is_some_and(|prior| prior.metadata.get("remoteOrigin").is_some())
                || [
                    "worktree",
                    "template",
                    "workflowStepId",
                    "launchIntegrationId",
                    "reviewPullRequest",
                ]
                .iter()
                .any(|key| {
                    params
                        .get(*key)
                        .is_some_and(|v| !v.is_null() && v != false && v != "")
                }))
        {
            return Ok(json!({"prewarmed": false, "reason": "unsupported"}));
        }
        if lookout && (remote.is_some() || fork.is_some()) {
            bail!("the assistant launches only on its own hub, never as a fork");
        }
        if let Some(previous) = &previous {
            let prior_integration = text(&previous.metadata["settings"], "launchIntegrationId");
            if !prior_integration.is_empty() && text(&params, "launchIntegrationId").is_empty() {
                bail!(
                    "resuming this session requires an explicit authenticated-owner launch integration selection; the previous proxy will not be silently dropped"
                );
            }
            for (key, value) in [
                ("provider", json!(previous.provider)),
                (
                    "acpAgent",
                    previous.metadata["settings"]["acpAgent"].clone(),
                ),
                (
                    "profileId",
                    previous.metadata["settings"]["profileId"].clone(),
                ),
                (
                    "mcpItemIds",
                    previous.metadata["settings"]["mcpItemIds"].clone(),
                ),
                // Blank once the session was deleted from History.
                (
                    "cwd",
                    json!((!previous.forgotten()).then_some(&previous.cwd)),
                ),
                ("transport", previous.metadata["transport"].clone()),
                ("label", previous.metadata["label"].clone()),
                ("jobId", previous.metadata["jobId"].clone()),
                ("continuesFrom", previous.metadata["continuesFrom"].clone()),
                (
                    "parentSessionId",
                    previous.metadata["parentSessionId"].clone(),
                ),
                ("manager", previous.metadata["isWakeTarget"].clone()),
                ("resultSchema", previous.metadata["resultSchema"].clone()),
            ] {
                if params.get(key).is_none_or(Value::is_null) && !value.is_null() {
                    params[key] = value;
                }
            }
            resume_selection(&mut params, &previous.metadata);
            if previous.provider == "codex" {
                codex_access::hold_to(&mut params, &previous.metadata);
            }
        }
        // The session a provider switch continues here. Its schema and its job
        // describe the work, which goes on; a resume only repeats the link.
        let continued = (previous.is_none() && fork.is_none() && remote.is_none() && !lookout)
            .then(|| self.lifecycle.record(text(&params, "continuesFrom")))
            .flatten()
            .filter(|source| {
                source.metadata["isWakeTarget"] != true && source.metadata["lookout"] != true
            });
        if let Some(source) = &continued {
            for key in ["jobId", "resultSchema"] {
                let value = &source.metadata[key];
                if params.get(key).is_none_or(Value::is_null) && !value.is_null() {
                    params[key] = value.clone();
                }
            }
        }
        // A handoff or a respawn: the source's sandboxed level goes with the
        // work, so a client that could not read it does not widen it. A
        // resumed session has its own, whatever it once went on from.
        if previous.is_none() && params["provider"] == "codex" {
            for key in ["accountFrom", "continuesFrom"] {
                if let Some(source) = self
                    .lifecycle
                    .record(text(&params, key))
                    .filter(|source| source.provider == "codex")
                {
                    codex_access::hold_to(&mut params, &source.metadata);
                }
            }
        }
        // What strangers wrote stays in the conversation, and a handoff or a
        // respawn passes it on: its tools go on asking, whatever the caller
        // says.
        let before = [
            text(&params, "resumeSessionId"),
            text(&params, "continuesFrom"),
            text(&params, "accountFrom"),
        ];
        if before
            .into_iter()
            .filter_map(|id| self.lifecycle.record(id))
            .any(|before| before.metadata["settings"]["toolsAsk"] == true)
        {
            params["toolsAsk"] = json!(true);
        }
        // The planner's own fallback is stream, so a resume that names no
        // transport asks what the session ran in. One that names it (the
        // native app and the phone pages always say stream) decides.
        let resumed = text(&params, "resumeSessionId").to_owned();
        if !resumed.is_empty()
            && text(&params, "transport").is_empty()
            && self.lifecycle.ran_in_a_terminal(&resumed).await
        {
            params["transport"] = json!("pty");
        }
        if text(&params, "provider").is_empty() {
            super::models::look_for_claude(&self.config.get()).await;
        }
        // Before the Lookout is dropped as a parent below: what it starts
        // still runs on its account.
        let mut implied_profile = match &fork {
            None => self.choose_profile(&mut params, &self.config.get())?,
            // The account its transcript is in: nobody picked its pins.
            Some(fork) => fork.outside.is_some(),
        };
        let asked_in = (previous.is_none() && fork.is_none() && remote.is_none() && !lookout)
            .then(|| self.asked_in(&params, caller.as_ref()))
            .flatten();
        // Every launcher (spawn_agent, dispatch_workflow_step, respawn_with, a
        // job, a resume of an older child) passes here: none makes a child of
        // the Lookout. The Lookout's own launch names no parent.
        // Checked before the claim goes: it is how a launch the Lookout asked
        // for is known, for `agents.lookout.fullAccess`.
        let assistant = if lookout {
            Some(spawn_plan::Assistant::Own)
        } else {
            let federated = caller.as_ref().is_some_and(|caller| caller.federated);
            (self.unparent_from_any_lookout(&mut params) && !federated)
                .then_some(spawn_plan::Assistant::Started)
        };
        // It reports to the assistant (Fleet's `lookout::reports`), and goes
        // on doing so when it is resumed, whoever resumes it. A thread the
        // assistant picks back up is the user's own.
        let reports = match &previous {
            Some(previous) => previous.metadata[REPORTS_TO_LOOKOUT] == true,
            None => assistant == Some(spawn_plan::Assistant::Started),
        };
        let replacements = self.replacements.lock().unwrap().clone();
        let _lineage_guard = if let Some(state) = &replacements {
            state.assert_resume(text(&params, "resumeSessionId"))?;
            Some(state.admit_spawn(&[
                text(&params, "resumeSessionId"),
                text(&params, "dispatchOwnerSessionId"),
                text(&params, "parentSessionId"),
            ])?)
        } else {
            None
        };
        for key in ["remoteOrigin", "executionTarget", "targetHub"] {
            if params
                .get(key)
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
            {
                bail!("{key} requires its complete launch admission adapter");
            }
        }
        if params
            .get("launchIntegrationId")
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            bail!("invalid launch integration selection");
        }
        let integration = text(&params, "launchIntegrationId").to_owned();
        if !integration.is_empty()
            && (params["launchIntegrationGranted"] != true || caller.is_none())
        {
            bail!("launch integrations require an authenticated pending owner call");
        }
        for key in ["worktree", "trackTask", "reuseWorktree"] {
            if params
                .get(key)
                .is_some_and(|v| !v.is_null() && !v.is_boolean())
            {
                bail!("{key} must be a boolean");
            }
        }
        if params
            .get("template")
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            bail!("template must be a string");
        }
        if let Some(base) = params.get("worktreeBase").filter(|v| !v.is_null()) {
            if !base.is_string() {
                bail!("worktreeBase must be a string");
            }
            if params["worktree"] != true {
                bail!("worktreeBase goes with worktree: true");
            }
        }
        if params["reuseWorktree"] == true
            && (params["worktree"] != true || text(&params, "jobId").is_empty())
        {
            bail!("reuseWorktree goes with worktree: true and a jobId");
        }
        if params
            .get("templateParams")
            .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            bail!("templateParams must be an object");
        }
        // What the session is about, checked before anything starts. A launch
        // an agent makes attaches as the agent, like `attach_reference`.
        let source = if text(&params, "parentSessionId").is_empty()
            && text(&params, "dispatchOwnerSessionId").is_empty()
        {
            session_references::Source::User
        } else {
            session_references::Source::Agent
        };
        let references = session_references::admit_launch(
            &params["references"],
            source,
            chrono::Utc::now().timestamp_millis(),
        )?;
        // Only the user turns a ticket's updates to the agent on, and a
        // session's token can leave its parent out, as can a job.
        let known = source != session_references::Source::User
            || caller
                .as_ref()
                .is_some_and(crate::services::workspace::tickets::write::in_person);
        let references: Vec<_> = references
            .into_iter()
            .map(|r| if known { r } else { r.unconfirmed() })
            .collect();
        let reference_store =
            if references.is_empty() {
                None
            } else {
                Some(
                    self.references.lock().unwrap().clone().ok_or_else(|| {
                        anyhow!("session references are not available on this hub")
                    })?,
                )
            };
        let requested =
            text(&params, "cwd").trim_matches([' ', '\t', '\r', '\n', '\u{b}', '\u{c}']);
        let project = paths::canonicalize(if requested.is_empty() {
            &self.home
        } else {
            std::path::Path::new(requested)
        })?;
        if !project.is_dir() {
            bail!("the folder {} does not exist", project.display());
        }
        let project = project.to_string_lossy().into_owned();
        params["cwd"] = json!(project);
        if let Some(remote) = &remote
            && (project != remote.cwd()
                || paths::canonicalize(std::path::Path::new(remote.repo_cwd()))?.to_string_lossy()
                    != remote.repo_cwd())
        {
            bail!("leased remote directory changed before launch");
        }
        let reviewing = params
            .get("reviewPullRequest")
            .is_some_and(|v| !v.is_null());
        if reviewing
            && (previous.is_some()
                || remote.is_some()
                || fork.is_some()
                || lookout
                || params["manager"] == true
                || !text(&params, "resumeSessionId").is_empty()
                || !text(&params, "workflowStepId").is_empty())
        {
            bail!("reviewPullRequest starts a new, ordinary session of its own");
        }
        // Somebody else's code: started without loading its settings, and
        // with no more access than the caller spells out.
        let foreign = reviewing || review_worktree(std::path::Path::new(&project));
        if foreign && !params["skipPermissions"].is_boolean() {
            params["skipPermissions"] = json!(false);
        }
        let config = self.config.get();
        let operation = uuid::Uuid::new_v4().to_string();
        // Held to the end of this launch, whichever way it leaves.
        let mut _proposed_id = None;
        let id = if let Some(remote) = &remote {
            if proposed.is_some() {
                bail!("sessionId cannot be proposed for a leased remote launch");
            }
            remote.session_id().to_owned()
        } else if text(&params, "resumeSessionId").is_empty() {
            match proposed {
                Some(proposed) => {
                    _proposed_id = Some(self.admit_proposed_id(&proposed).await?);
                    proposed
                }
                None => uuid::Uuid::new_v4().to_string(),
            }
        } else {
            if proposed.is_some() {
                bail!("sessionId names a new session; a resume keeps the id it resumes");
            }
            text(&params, "resumeSessionId").into()
        };
        self.workflow
            .validate_admission(&self.tracking_input(&params, &project))?;
        super::models::look_again_for(&spawn_plan::launch_provider(&params, &config), &config)
            .await;
        // Validate provider/profile/model before any checkout or reservation.
        let preliminary = self.resolve(
            &params,
            &config,
            &id,
            fork.is_some() || foreign,
            assistant,
            implied_profile,
        )?;
        if foreign {
            spawn_plan::can_isolate(&preliminary.provider)?;
        }
        let review_source = if reviewing {
            let selection: super::review::Selection =
                serde_json::from_value(params["reviewPullRequest"].clone()).map_err(|error| {
                    anyhow!("reviewPullRequest must be {{ url, provider? }}: {error}")
                })?;
            let source = self
                .reviews
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| anyhow!("pull requests are not available on this hub"))?;
            Some((source, selection))
        } else {
            None
        };
        let resolved = params.clone();
        if let Some(remote) = &remote
            && preliminary.provider != remote.provider()
        {
            bail!("the launch resolved to another provider than the leased remote one");
        }
        let integrations = self.launch_integrations.lock().unwrap().clone();
        let _integration_lease = if !integration.is_empty() {
            let (hub, preparation) = integrations
                .as_ref()
                .ok_or_else(|| anyhow!("launch integration runtime unavailable"))?;
            let permit = self
                .preparation(hub.begin_launch_preparation(
                    caller.as_ref().unwrap(),
                    id.clone(),
                    integration.clone(),
                ))
                .await?;
            Some(preparation.admit(permit)?)
        } else {
            None
        };
        let mut admission: Option<WorkflowClaim> = None;
        let mut template = None;
        if !text(&params, "workflowStepId").is_empty() {
            let owner = text(&params, "dispatchOwnerSessionId").to_owned();
            let claim = self.workflow.claim_workflow_step(&params, &owner)?;
            template = Some(claim.template.clone());
            params = claim.params.clone();
            // The step may name another provider than the caller did.
            if implied_profile {
                params["profileId"] = Value::Null;
            }
            implied_profile = match self.choose_profile(&mut params, &config) {
                Ok(implied) => implied,
                Err(error) => {
                    self.workflow
                        .release_workflow_dispatch(&claim.task_id, &claim.token)?;
                    return Err(error);
                }
            };
            admission = Some(claim);
        } else if !text(&params, "template").is_empty() {
            if !text(&params, "message").trim().is_empty() {
                bail!("launch.spawn: pass template OR message, not both");
            }
            let items = self
                .library
                .list(&json!({"cwd":project,"id":params["template"]}))?;
            let item = items
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["scope"] != "claude")
                .ok_or_else(|| {
                    anyhow!("launch.spawn: requested library template is unavailable")
                })?;
            if item["kind"] != "dispatch" {
                bail!("only dispatch templates render into a spawn");
            }
            dispatch_templates::render(text(item, "body"), &params["templateParams"], "", "")?;
            if !params.as_object().unwrap().contains_key("resultSchema")
                && let Some(schema) = item.get("resultSchema")
            {
                params["resultSchema"] = schema.clone();
            }
            template = Some(item.clone());
        } else if params["templateParams"]
            .as_object()
            .is_some_and(|p| !p.is_empty())
        {
            bail!("templateParams was passed without a template to fill");
        }
        let result=async {
            if let Some(template)=&template&& admission.is_some()&&!template["resultSchema"].is_null(){params["resultSchema"]=template["resultSchema"].clone();}
            if let Some(schema)=params.get("resultSchema").filter(|v|!v.is_null()){super::result_contracts::check_schema(schema).map_err(|error|anyhow!(error))?;}
            let mut reservation:Option<Reservation>=None;let mut worktree=None;let mut execution=project.clone();
            let mut review=None;
            if let Some((reviews,selection))=&review_source{
                let directory=PathBuf::from(&project);
                let found=self.preparation(reviews.find(&directory,selection)).await?;
                let name=match text(&params,"label").trim(){""=>format!("review-{}",found.number),label=>label.to_owned()};
                // Unlike an ordinary worktree launch there is no falling back
                // to the project's folder: the review would read other code.
                let created=self.preparation(self.worktrees.create_review(&directory,&name,&found.head)).await?;
                if !*self.accepting.lock().unwrap(){bail!("spawn coordinator is closing");}
                let result=created.result;
                if result["ok"]!=true{bail!("the pull request could not be checked out: {}",text(&result,"error"));}
                reservation=created.reservation;execution=text(&result,"path").into();
                worktree=Some(json!({"projectCwd":project,"executionCwd":execution,"requested":true,"allocated":true,"fallback":false,"branch":result["branch"],"commit":result["commit"]}));
                review=Some((found,text(&result,"commit").to_owned()));
            }else if params["worktree"]==true{
                let started=std::time::Instant::now();
                let base=text(&params,"worktreeBase").trim();
                let report=|command:&str,index:usize,total:usize|self.report_setup(&id,command,index,total);
                let request=json!({"repoCwd":project,"name":worktree_name(&params),"base":base});
                let created=if params["reuseWorktree"]==true{
                    self.preparation(self.worktrees.create_for_job(request,text(&params,"jobId"),||self.lifecycle.occupants(),&report)).await
                }else{self.preparation(self.worktrees.create_reported(request,&report)).await};
                launch_timing("worktree",started,created.is_ok());
                if !*self.accepting.lock().unwrap(){bail!("spawn coordinator is closing");}
                let result=match created{Ok(created)=>{reservation=created.reservation;created.result},Err(error)=>json!({"ok":false,"error":error.to_string()})};
                if result["ok"]==true{execution=text(&result,"path").into();}
                let mut metadata=json!({"projectCwd":project,"executionCwd":execution,"requested":true,"allocated":result["ok"]==true,"fallback":result["ok"]!=true});
                for key in ["branch","base","error","setup","reused"]{if let Some(value)=result.get(key){metadata[key]=value.clone();}}
                if admission.is_some()&&result["ok"]!=true{bail!("Workflow ship step requires successful worktree allocation");}
                // Neither the project's folder nor another commit is what a
                // caller that named one asked for.
                if !base.is_empty()&&result["ok"]!=true{bail!("no worktree could be made from {base}: {}",text(&result,"error"));}
                // The caller has nobody to read a fallback notice.
                if params["requireWorktree"]==true&&result["ok"]!=true{bail!("no worktree could be made, and this launch requires one: {}",text(&result,"error"));}
                worktree=Some(metadata);
            }
            if let Some(template)=&template{params["message"]=json!(dispatch_templates::render(text(template,"body"),&params["templateParams"],&execution,&project)?);}
            // Resolve again after slow setup: a template or workflow claim may
            // have changed the params.
            // Nothing ran between the two when no worktree was made and no
            // integration was awaited, so unchanged params resolve the same.
            let mut plan=if params==resolved&&params["worktree"]!=true&&integration.is_empty()&&review.is_none(){preliminary.clone()}else{self.resolve(&params,&config,&id,fork.is_some()||foreign,assistant,implied_profile)?};plan.request["cwd"]=json!(execution);
            // The task another agent started it with. A resume and a fork have it
            // in their chat.
            let from=previous.clone().or_else(||fork.as_ref().and_then(|fork|self.lifecycle.record(&fork.session)));
            let by_agent=reports||remote.is_some()||!text(&params,"parentSessionId").is_empty();
            let task=match &from {
                Some(from)=>from.metadata[agent_task::KEY].clone(),
                None if by_agent&&!text(&params,"message").is_empty()=>json!(agent_task::mark(text(&params,"message"))),
                None=>Value::Null,
            };
            if task.is_string() {
                plan.metadata[agent_task::KEY]=task;
            }
            // Asked again of the folder it really runs in.
            let runs_in=PathBuf::from(&execution);
            if foreign||review_worktree(&runs_in){
                spawn_plan::isolate(&mut plan,&runs_in,&foreign_code_guard(&runs_in).await?)?;
            }
            if lookout {
                let name = crate::services::shell::config::lookout_name(&config);
                spawn_plan::lookout_role(&mut plan, &name)?;
            }
            // A managed resume must rejoin its conversation or fail; a Claude
            // PTY resume (`--resume`) already refuses an unknown session.
            // The assistant too: a new one starts with what the hub kept.
            let strict = rejoin
                || (role == Role::Lookout && !text(&params, "resumeSessionId").is_empty());
            if strict && plan.endpoint != "/sessions/spawn" {
                plan.request["require_resume"] = json!(true);
            }
            // A fork resumes the SOURCE into this new session (claudemon's
            // spawn-managed `{resume, fork, fork_before}`); only a managed
            // stream launch of the source's own provider can do that.
            if let Some(fork)=&fork{
                if plan.endpoint=="/sessions/spawn"||plan.provider!=text(&params,"provider"){bail!("launch.fork needs a stream launch of the source session's provider");}
                plan.request["resume"]=json!(fork.session);plan.request["fork"]=json!(true);
                if let Some(before)=&fork.before{plan.request["fork_before"]=json!(before);}
                plan.metadata["forkedFrom"]=json!({"sessionId":fork.session,"atMessageId":fork.before});
                if let Some(transcript)=&fork.outside{super::continue_outside::mark(&mut plan,&fork.session,transcript);}
            }
            // Until something is said in it, a copy of an outside conversation
            // has nothing of its own: the engine copies the original again.
            if let Some(previous)=&previous{super::continue_outside::carry(&mut plan,previous);}
            // Its parent is not named to the launch: it comes with what the
            // session has once this one runs, and grants nothing here.
            if let Some(source)=&continued&&!text(&source.metadata,"parentSessionId").is_empty(){
                plan.require_contract(super::result_contracts::ESCALATION_CONTRACT)?;
            }
            if reports {
                plan.metadata[REPORTS_TO_LOOKOUT]=json!(true);
            }
            // The mark of a session this one continues moves when it runs.
            if reports||continued.as_ref().is_some_and(|source|source.metadata[REPORTS_TO_LOOKOUT]==true) {
                plan.require_contract(super::result_contracts::ESCALATION_CONTRACT)?;
                let assistant=self.lookout_session.lock().unwrap().clone().and_then(|session|session());
                if let Some(assistant)=assistant {
                    let name=crate::services::shell::config::lookout_name(&config);
                    plan.require_contract(&super::result_contracts::assistant_contract(&name,&assistant))?;
                }
            }
            if let Some(remote)=&remote {
                if plan.session_id != remote.session_id() || plan.provider != remote.provider() || execution != remote.cwd() {bail!("resolved launch differs from the consumed remote lease");}
                plan.metadata["remoteOrigin"]=remote.origin();
                plan.metadata["projectCwd"]=json!(remote.repo_cwd());
                // Through the channel this launch reads: a Claude PTY worker
                // never sees `instructions`, only its argv's system prompt.
                plan.require_contract(super::result_contracts::ESCALATION_CONTRACT)?;
                if let Some(assistant)=remote.assistant() {
                    plan.require_contract(&super::result_contracts::assistant_contract(&assistant.name,&assistant.session_id))?;
                }
                if remote.worktree() {worktree=Some(json!({"projectCwd":remote.repo_cwd(),"executionCwd":remote.cwd(),"requested":true,"allocated":true,"fallback":false,"branch":remote.branch()}));}
            }
            if let Some(previous)=&previous {
                for key in ["taskId","dispatchId","workflowStepId","afterDispatchId","stage"] {
                    if plan.metadata.get(key).is_none()&& let Some(value)=previous.metadata.get(key){plan.metadata[key]=value.clone();}
                }
                if plan.metadata["settings"].get("model").is_none()&& let Some(model)=previous.metadata["settings"].get("model"){plan.metadata["settings"]["model"]=model.clone();}
                // A session is named once: a resume keeps the recorded title (or
                // its still-pending original request), never re-titles from the
                // resume message.
                if let Some(prior)=previous.metadata.get("autoTitle").filter(|v|v.is_object()){plan.metadata["autoTitle"]=prior.clone();}
            }
            plan.metadata["transport"]=json!(if plan.endpoint=="/sessions/spawn" {"pty"}else{plan.request["transport"].as_str().unwrap_or("stream")});
            let mut tracking=self.tracking_input(&params,&project);
            tracking["sessionId"]=json!(id);tracking["title"]=params["label"].clone();tracking["executionCwd"]=json!(execution);tracking["requestedProvider"]=params["provider"].clone();tracking["provider"]=json!(plan.provider);tracking["requestedModel"]=plan.request["model_identity"].clone();tracking["role"]=params["role"].clone();
            if let Some(worktree)=&worktree{tracking["worktree"]=worktree.clone();}
            if let Some(admission)=&admission{tracking["workflowReservationToken"]=json!(admission.token);}
            if text(&params,"resumeSessionId").is_empty(){plan.metadata["dispatchAdmission"]=tracking.clone();}
            if !integration.is_empty() {
                plan.metadata["settings"]["launchIntegrationId"]=json!(integration);
                plan.metadata["launchIntegrationResume"]=json!(!text(&params,"resumeSessionId").is_empty());
            }
            plan.metadata["launchOperationId"]=json!(operation);
            if let Some(admission)=&admission { plan.metadata["workflowReservationToken"]=json!(admission.token); }
            plan.metadata["projectCwd"]=remote.as_ref().map(|r|json!(r.repo_cwd())).or_else(||previous.as_ref().and_then(|prior|prior.metadata.get("projectCwd")).cloned()).or_else(||fork.as_ref().filter(|f|f.cwd==project).and_then(|f|f.project.clone()).map(|p|json!(p))).or_else(||continued.as_ref().filter(|source|paths::canonicalize(std::path::Path::new(source.cwd.as_str())).is_ok_and(|cwd|cwd.to_string_lossy()==project)).and_then(|source|source.metadata.get("projectCwd")).filter(|p|p.is_string()).cloned()).unwrap_or(json!(project));if let Some(worktree)=&worktree{plan.metadata["worktree"]=worktree.clone();}
            // A pre-warm stops here: nothing is remembered, journaled or
            // published until the launch that adopts it.
            if let Some(owner) = prewarm {
                return self
                    .lifecycle
                    .prewarm_by(owner, plan, crate::services::launch::agent_lifecycle::PREWARM_TTL)
                    .await;
            }
            // Attached before the process starts, under the id it will run
            // as: its first snapshot carries them, and a launch that cannot
            // record them does not start.
            if let Some(store)=&reference_store {
                let (store,id,references)=(store.clone(),id.clone(),references.clone());
                tokio::task::spawn_blocking(move||store.attach_all(&id,&references)).await??;
            }
            // Linked before it starts too: a review that lost its link would be
            // told to fix what it only reads.
            if let (Some((reviews,_)),Some((found,commit)))=(&review_source,&review){
                reviews.link(&id,found,commit,source==session_references::Source::Agent)?;
            }
            if let Some(state)=&replacements {
                let mut metadata=plan.metadata.clone();metadata["sessionId"]=json!(id);metadata["cwd"]=json!(execution);metadata["provider"]=json!(plan.provider);
                state.remember_child(metadata)?;
            }
            let receipt=if let Some(reservation)=reservation{self.lifecycle.launch_reserved(plan.clone(),reservation).await}else{self.lifecycle.launch(plan.clone()).await};
            let mut receipt=receipt?;
            if let Some(chat)=self.chat_items.get() {
                if let Some((parent,agent))=&asked_in {
                    let item=chat_items::agent(&id,text(&plan.metadata,"label"),text(&params,"message"),&plan.provider,chat_items::by(*agent));
                    chat.put(parent,item);
                }
                // What a resume brings is attached already, or comes again.
                if text(&params,"resumeSessionId").is_empty() {
                    let by=match &asked_in {
                        Some((parent,true))=>chat_items::by_agent_of(parent),
                        _=>chat_items::by(source==session_references::Source::Agent),
                    };
                    for reference in &references {chat.attached(&id,reference,Some(std::path::Path::new(&project)),by.clone());}
                    if let Some((found,_))=&review {
                        let provider=found.details["provider"].as_str().and_then(Host::from_id);
                        if let Some(pr)=parse_pull_request(&found.url,provider) {
                            chat.put(&id,chat_items::pull_request(&pr,found.details["title"].as_str(),"attached",by));
                        }
                    }
                }
            }
            // Only now: a start that failed leaves the session as it was.
            if let Some(from)=continued.as_ref().map(|_|text(&params,"continuesFrom").to_owned()) {
                let carry_over=self.carry_over.lock().unwrap().clone();
                if let Some(carry_over)=carry_over&&let Err(error)=carry_over(from,id.clone()).await{
                    tracing::warn!(%error,session=%id,"a continued session's queue and links stay with the earlier one");
                    receipt["carryOverError"]=json!(format!("{error:#}"));
                }
            }
            if params["manager"]==true
                && let Some(state)=&replacements {
                    let mut options=json!({"manager":true,"toolScope":"operator","provider":plan.provider,"transport":plan.metadata["transport"],"cwd":execution,"permissionMode":plan.metadata["settings"]["permissionMode"],"skipPermissions":plan.full_access});
                    for key in ["label","parentSessionId","profileId","mcpItemIds","launchIntegrationId","contextWindow"] {if let Some(value)=params.get(key){options[key]=value.clone();}}
                    for (target,source) in [("model","model_identity"),("contextWindow","context_window"),("effort","effort")] {if let Some(value)=plan.request.get(source){options[target]=value.clone();}}
                    if options.get("model").is_none()&& let Some(value)=plan.request.get("model"){options["model"]=value.clone();}
                    let launch=json!({"configuration":self.launch_configuration(&options)?,"options":options,"grants":format!("{:x}",Sha256::digest(b"{\"scope\":\"operator\",\"role\":\"manager\"}"))});
                    if let Err(error)=state.remember_launch(&id,launch){receipt["historyError"]=json!(error.to_string());}
                }
            if let Some(worktree)=worktree{receipt["worktree"]=worktree;}
            if template.is_some(){let message=text(&params,"message");let (echo,truncated)=truncate(message,16_000);receipt["renderedMessage"]=json!(echo);if truncated{receipt["renderedMessageTruncated"]=json!(true);}}
            let mut bound:Option<Value>=None;
            if params["trackTask"]==false{receipt["taskTracking"]=json!(false);}
            else if text(&params,"resumeSessionId").is_empty(){
                let mut input=tracking;
                input["owner"]=self.dispatch_owner(&params);
                let accepted=self.workflow.accept(input,&mut ||{
                    let owner=self.dispatch_owner(&params);
                    if admission.is_some(){self.workflow.require_manager(&owner)?;}Ok(())
                });
                match accepted{
                    Ok(Some(ids))=>{
                        for(key,value)in ids.as_object().unwrap(){receipt[key]=value.clone();}
                        bound=Some(ids);
                    },
                    Ok(None)=>(),
                    Err(error)=>{
                        // Provider acceptance is irreversible. Preserve the receipt
                        // and uncertainty instead of reporting a failed spawn that
                        // would encourage the caller to launch a duplicate worker.
                        receipt["dispatchHistoryUnavailable"]=json!(true);receipt["dispatchHistoryError"]=json!(error.to_string());
                        if admission.is_some(){receipt["workflowAdmissionPending"]=json!(true);}return Ok(receipt);
                    }
                }
            }
            if let Some(admission)=&admission&& let Err(error)=self.workflow.release_workflow_dispatch(&admission.task_id,&admission.token){receipt["workflowAdmissionPending"]=json!(true);receipt["dispatchHistoryError"]=json!(error.to_string());}
            // One journal write binds the task receipt and drops the admission
            // evidence, after the reservation is released: a restart in between
            // still finds the evidence and replays this bookkeeping.
            if let Err(error)=self.lifecycle.settle_dispatch(&id,&operation,bound.as_ref(),receipt["workflowAdmissionPending"]!=true).await {receipt["dispatchMetadataUnavailable"]=json!(true);receipt["dispatchHistoryError"]=json!(error.to_string());}
            Ok(receipt)
        }.await;
        // A session that certainly never started is about nothing. One that
        // may be running keeps its references, and so does a resumed one.
        let never_started = result.is_err()
            && text(&params, "resumeSessionId").is_empty()
            && !self
                .lifecycle
                .record(&id)
                .is_some_and(|r| r.engine_attempted && !r.definitive_rejection);
        if never_started
            && let Some((reviews, _)) = &review_source
            && let Err(error) = reviews.unlink(&id)
        {
            tracing::debug!(%error, "a failed launch's pull request link was not cleared");
        }
        if never_started && let Some(store) = &reference_store {
            let (store, id) = (store.clone(), id.clone());
            if let Ok(Err(error)) = tokio::task::spawn_blocking(move || store.forget(&id)).await {
                tracing::debug!(%error, "a failed launch's references were not cleared");
            }
        }
        if result.is_err()
            && let Some(admission) = &admission
        {
            let attempted = self
                .lifecycle
                .record(&id)
                .is_some_and(|r| r.engine_attempted && !r.definitive_rejection);
            if !attempted {
                if let Some(state) = &replacements {
                    let _ = state.forget_unclaimed_metadata(&id);
                }
                if let Err(error) = self
                    .workflow
                    .release_workflow_dispatch(&admission.task_id, &admission.token)
                {
                    return Err(anyhow!(
                        "{}; admission cleanup failed: {error}",
                        result.unwrap_err()
                    ));
                }
            } else {
                return Err(anyhow!(
                    "{}; launch admission may have executed for session {id}; reservation retained, do not retry blindly",
                    result.unwrap_err()
                ));
            }
        }
        result
    }
}
/// What a new worktree and its branch are called: the session's name, else
/// the first words of its task. Empty (then `agent`) for a launch with
/// neither.
fn worktree_name(params: &Value) -> String {
    const WORDS: usize = 6;
    const LENGTH: usize = 36;
    let label = text(params, "label").trim();
    if !label.is_empty() {
        return label.to_owned();
    }
    let task = text(params, "message")
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("");
    let mut name = String::new();
    for word in task
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(WORDS)
    {
        if !name.is_empty() && name.len() + 1 + word.len() > LENGTH {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(word);
    }
    name
}
#[cfg(test)]
mod worktree_name_tests {
    use super::worktree_name;
    use serde_json::json;

    #[test]
    fn a_worktree_is_named_after_the_session_or_its_task() {
        let named = |params| worktree_name(&params);
        assert_eq!(
            named(json!({"label":"Login fix","message":"x"})),
            "Login fix"
        );
        assert_eq!(
            named(json!({"message":"\n## Fix the login bug: users can't sign in after reset"})),
            "Fix-the-login-bug-users-can"
        );
        // Whole words only, and never longer than a readable branch.
        assert_eq!(
            named(json!({"message":"Internationalization of the notification preferences"})),
            "Internationalization-of-the"
        );
        assert_eq!(named(json!({"message":"修复登录"})), "");
        assert_eq!(named(json!({})), "");
    }
}
/// One `agent launch` timing line, shaped like `Lifecycle::phase`'s.
fn launch_timing(phase: &str, started: std::time::Instant, ok: bool) {
    tracing::info!(
        phase,
        elapsed_ms = started.elapsed().as_millis() as u64,
        ok,
        "agent launch"
    );
}
fn truncate(value: &str, max: usize) -> (String, bool) {
    // The retiring Go receipt limits []rune (Unicode scalar values), not UTF-16
    // units or UTF-8 bytes. The engine always receives the full rendered prompt.
    let mut chars = value.chars();
    let out = chars.by_ref().take(max).collect();
    (out, chars.next().is_some())
}

/// A resume continues the session it names, so what the caller leaves out
/// comes from that session's launch: its model selection (context window,
/// effort, exact identity) and its access. Without this a client that only
/// knows the model (native's composer, the idle-shutdown auto-resume) came
/// back at the configured default window, and a conversation that had grown
/// past it could not be resumed at all. Selection fields are only inherited
/// for the same model: a resume onto a different model takes that model's
/// defaults, never the old model's window.
fn resume_selection(params: &mut Value, previous: &Value) {
    let absent = |params: &Value, key: &str| params.get(key).is_none_or(Value::is_null);
    let prior_model = text(&previous["settings"], "model").to_owned();
    if absent(params, "model") && !prior_model.is_empty() {
        params["model"] = json!(prior_model);
    }
    let requested = text(params, "model").trim().to_owned();
    let selection = &previous["launchSelection"];
    // Clients name the model by its identity (`opus`), the record by its
    // launch spelling (`opus[1m]`): the same model either way.
    if requested.is_empty()
        || requested == prior_model
        || requested == text(selection, "modelIdentity")
    {
        for key in ["contextWindow", "effort", "modelIdentity", "exactModel"] {
            let value = &selection[key];
            if absent(params, key) && !value.is_null() && value.as_str() != Some("") {
                params[key] = value.clone();
            }
        }
    }
    // Access: only when the caller states none at all, so an explicit choice
    // (narrower or wider) always wins.
    if absent(params, "permissionMode") && absent(params, "skipPermissions") {
        let settings = &previous["settings"];
        if let Some(mode) = settings["permissionMode"]
            .as_str()
            .filter(|m| !m.is_empty())
        {
            params["permissionMode"] = json!(mode);
        }
        // `bypassAvailable` is what it was launched with. Claude needs it to
        // switch back; the others' own mode says what they run with now.
        if matches!(text(settings, "permissionMode"), "ask" | "yolo") {
            params["skipPermissions"] = json!(text(settings, "permissionMode") == "yolo");
        } else if let Some(skip) = settings["bypassAvailable"].as_bool() {
            params["skipPermissions"] = json!(skip);
        }
    }
}

#[cfg(test)]
mod proposed_id_tests {
    use super::ProposedIds;

    #[test]
    fn a_proposed_id_is_held_by_one_launch_until_it_settles() {
        let ids = ProposedIds::default();
        let first = ids.reserve("a").expect("the first launch takes the id");
        assert!(ids.reserve("a").is_none(), "a second is refused meanwhile");
        let other = ids.reserve("b").expect("another id is its own claim");
        drop(first);
        assert!(ids.reserve("a").is_some(), "released when the launch ends");
        drop(other);
        assert!(ids.0.lock().unwrap().is_empty());
    }
}

#[cfg(test)]
mod resume_selection_tests {
    use super::*;

    fn launched() -> Value {
        json!({
            "settings": {"model": "opus", "permissionMode": "acceptEdits", "bypassAvailable": false},
            "launchSelection": {"contextWindow": 1000000, "effort": "high", "modelIdentity": "opus"}
        })
    }

    #[test]
    fn a_resume_keeps_the_window_and_effort_it_launched_with() {
        let mut params = json!({"resumeSessionId": "s", "model": "opus"});
        resume_selection(&mut params, &launched());
        assert_eq!(params["contextWindow"], 1000000);
        assert_eq!(params["effort"], "high");
        assert_eq!(params["permissionMode"], "acceptEdits");
        assert_eq!(params["skipPermissions"], false);

        // Nothing named at all (an auto-resume): the whole selection.
        let mut params = json!({"resumeSessionId": "s"});
        resume_selection(&mut params, &launched());
        assert_eq!(params["model"], "opus");
        assert_eq!(params["contextWindow"], 1000000);
    }

    #[test]
    fn explicit_choices_win_and_another_model_takes_its_own_defaults() {
        let mut params =
            json!({"model": "opus", "contextWindow": 200000, "permissionMode": "plan"});
        resume_selection(&mut params, &launched());
        assert_eq!(params["contextWindow"], 200000);
        assert_eq!(params["permissionMode"], "plan");
        assert!(
            params.get("skipPermissions").is_none(),
            "access is all or nothing"
        );

        // The identity of a model launched as `opus[1m]` is that model.
        let mut previous = launched();
        previous["settings"]["model"] = json!("opus[1m]");
        let mut params = json!({"model": "opus"});
        resume_selection(&mut params, &previous);
        assert_eq!(params["contextWindow"], 1000000);

        let mut params = json!({"model": "sonnet"});
        resume_selection(&mut params, &launched());
        assert!(params.get("contextWindow").is_none());
        assert!(params.get("effort").is_none());
    }
}
