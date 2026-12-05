//! Turn checkpoints: a git snapshot of a session's work tree when each agent
//! turn starts and when it ends, for every provider, so any turn's file
//! changes can be shown as a diff and the files put back to how they were
//! before it.
//!
//! **Turn boundaries.** One task follows the store's update broadcast (every
//! provider drives it) and feeds one worker per session, which captures in
//! order. A turn starts when the session enters `Responding`, `Approval` or
//! `Question`, and ends when it leaves them. Approval and question pauses
//! are inside that set, so they never split a turn. Leaving it only opens a
//! settle window: a re-entry within [`Timing::settle`] continues the same
//! turn (mode flapping, a queued message sent the moment the prompt
//! returns), and the end capture waits until the session's updates have
//! been quiet for the window (bounded by [`Timing::settle_max`]) so it does
//! not race the agent's last writes.
//!
//! **Refs.** `refs/workspacer/checkpoints/<session>/<turn>/{start,end}`, and
//! `refs/workspacer/checkpoints/<session>/restore/<ms>` for the safety
//! snapshot a restore takes first. Each is a commit whose parent is HEAD at
//! capture time; the session, turn, phase and times ride in its message (see
//! [`git::Meta`]). Session ids must match [`valid_session_ref`] to be named
//! in a ref. A turn that changed nothing keeps no refs. Refs are bounded per
//! session by `maxPerSession` turns and [`MAX_RESTORE_SNAPSHOTS`]; `git gc`
//! packs them into `packed-refs` and keeps their objects reachable, and
//! `fetch --prune` only prunes the remote-tracking namespace, so neither
//! drops them. Nothing pushes them: Workspacer's push names an explicit
//! `refs/heads/...` refspec.
//!
//! **Capture** never touches the user's index, HEAD, branch or stash (see
//! [`git`]) and is skipped, with the reason recorded, outside a git work
//! tree, during a merge/rebase/cherry-pick/revert, while another git process
//! holds `index.lock`, or when it would exceed the file, size or time
//! budget (checked before any hashing).
//!
//! **Restore** previews first; it is refused while the session works (and
//! re-checked under the session's capture lock just before applying, which
//! a new turn's start capture also takes). Applying takes a safety snapshot
//! (returned as `undo`), deletes the files the target lacks, and writes the
//! rest through a temporary index. Ignored files, submodules, `.git`, paths
//! below a symbolic link or a nested repository, and anything outside the
//! work tree are never touched; a symbolic link is replaced or removed as a
//! link, never followed.

pub(crate) mod git;
#[cfg(test)]
mod tests;
/// The temporary-repository fixture, for the route tests.
#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) use super::tests::Fixture;
    /// Every checkpoint ref in the fixture's repository.
    pub(crate) fn refs_of(fx: &Fixture) -> Vec<String> {
        fx.refs()
    }
}

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use dashmap::DashMap;
use serde_json::{json, Value};
use tokio::sync::{broadcast::error::RecvError, mpsc};
use tokio::time::Instant;

use self::git::{Budget, Meta, RefRecord, Repo, Skip, REF_ROOT};
use super::conversation::ConversationStore;
use super::state::SessionMode;
use super::store::SessionStore;

/// Restore safety snapshots kept per session.
pub const MAX_RESTORE_SNAPSHOTS: usize = 10;
/// Longest patch a turn diff returns.
pub const MAX_PATCH_BYTES: usize = 1024 * 1024;
/// Skip records kept per session.
const MAX_SKIPS: usize = 20;
/// Time a read (list, diff) may take, whatever the capture budget is.
const READ_BUDGET: Duration = Duration::from_secs(15);

/// `sessions.checkpoints.*` as the engine reads it, already clamped by the
/// host (`checkpoint_settings` in the hub).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CheckpointSettings {
    pub enabled: bool,
    pub max_per_session: usize,
    pub max_files: u64,
    pub max_megabytes: u64,
    pub timeout: Duration,
}

impl Default for CheckpointSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_per_session: 50,
            max_files: 20_000,
            max_megabytes: 100,
            timeout: Duration::from_secs(5),
        }
    }
}

/// The host's live source for [`CheckpointSettings`], read at every capture.
pub type CheckpointSettingsSource = Arc<dyn Fn() -> CheckpointSettings + Send + Sync>;

/// Whether `id` may be named in a ref: `[A-Za-z0-9._-]`, no `..`, and none of
/// git's other refname rules broken (no leading or trailing `.`, no
/// `.lock` suffix). Anything else gets no checkpoints rather than an
/// escaped name.
pub fn valid_session_ref(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.ends_with(".lock")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn session_prefix(id: &str) -> String {
    format!("{REF_ROOT}/{id}")
}

fn turn_ref(id: &str, turn: u64, phase: &str) -> String {
    format!("{REF_ROOT}/{id}/{turn}/{phase}")
}

fn restore_ref(id: &str, at: i64) -> String {
    format!("{REF_ROOT}/{id}/restore/{at}")
}

pub(crate) fn now_ms() -> i64 {
    let now = time::OffsetDateTime::now_utc();
    now.unix_timestamp() * 1000 + i64::from(now.millisecond())
}

fn is_working(mode: SessionMode) -> bool {
    matches!(
        mode,
        SessionMode::Responding | SessionMode::Approval | SessionMode::Question
    )
}

/// How the turn tracker waits. Fields, not constants, so tests run fast.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// Quiet time after the session leaves its working modes before the
    /// turn counts as ended (a re-entry inside it continues the turn).
    pub settle: Duration,
    /// Longest the end capture waits for quiet.
    pub settle_max: Duration,
    /// A start observed later than this (an earlier capture held the
    /// worker) would snapshot a state the agent already changed: skipped.
    pub start_late: Duration,
    /// `index.lock` retries before a capture gives up.
    pub lock_tries: u32,
    pub lock_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            settle: Duration::from_millis(1500),
            settle_max: Duration::from_secs(10),
            start_late: Duration::from_secs(5),
            lock_tries: 10,
            lock_every: Duration::from_millis(100),
        }
    }
}

/// What a route reports when it cannot answer.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckpointError {
    BadRequest(String),
    NotFound(String),
    /// The session is working, a git operation is in progress, or the
    /// checkpoint belongs to another work tree.
    Conflict(String),
    /// The work could not be done (no repository, over budget, git failed).
    /// `undo` names the safety snapshot when a restore failed part way.
    Failed {
        message: String,
        undo: Option<String>,
    },
}

impl CheckpointError {
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
            undo: None,
        }
    }
}

impl From<Skip> for CheckpointError {
    fn from(skip: Skip) -> Self {
        Self::failed(skip.0)
    }
}

/// What `POST /sessions/:id/checkpoints/restore` asks for.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct RestoreRequest {
    /// Put the files back to how they were before this turn started.
    #[serde(default)]
    pub turn: Option<u64>,
    /// Undo an earlier restore: its `undo` id.
    #[serde(default)]
    pub undo: Option<String>,
    /// Without it, only the preview.
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug)]
enum Obs {
    Mode { active: bool, at: i64 },
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    Active,
    Settling,
}

#[derive(Debug, Clone)]
struct ActiveTurn {
    turn: u64,
    repo: Repo,
    start_ref: String,
    start_tree: String,
    start_head: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    conv_seq: Option<u64>,
}

#[derive(Debug, Clone)]
struct SkipRecord {
    turn: Option<u64>,
    phase: &'static str,
    reason: String,
    at: i64,
}

#[derive(Default)]
struct SlotState {
    phase: Phase,
    active: Option<ActiveTurn>,
    /// The highest turn number handed out this daemon life.
    last_turn: u64,
    skipped: VecDeque<SkipRecord>,
    /// The dispatcher's last forwarded working flag.
    last_working: Option<bool>,
}

#[derive(Default)]
struct Slot {
    /// Serializes this session's captures, restores and prunes.
    lock: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
    touch_queued: AtomicBool,
    tx: Mutex<Option<mpsc::UnboundedSender<Obs>>>,
}

impl Slot {
    fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase
    }
    fn set_phase(&self, phase: Phase) {
        self.state.lock().unwrap().phase = phase;
    }
    fn skip(&self, turn: Option<u64>, phase: &'static str, reason: &Skip) {
        tracing::debug!(turn, phase, reason = %reason, "turn checkpoint skipped");
        let mut state = self.state.lock().unwrap();
        state.skipped.push_back(SkipRecord {
            turn,
            phase,
            reason: reason.0.clone(),
            at: now_ms(),
        });
        while state.skipped.len() > MAX_SKIPS {
            state.skipped.pop_front();
        }
    }
}

#[derive(Default)]
struct Inner {
    source: RwLock<Option<CheckpointSettingsSource>>,
    slots: DashMap<String, Arc<Slot>>,
    timing: RwLock<Timing>,
}

/// The turn checkpoint service, owned by the [`SessionStore`].
#[derive(Clone, Default)]
pub struct Checkpoints {
    inner: Arc<Inner>,
}

impl Checkpoints {
    /// Read settings live from `source` (the host's config) from now on.
    pub fn set_settings_source(&self, source: CheckpointSettingsSource) {
        *self.inner.source.write().unwrap() = Some(source);
    }

    pub fn settings(&self) -> CheckpointSettings {
        let source = self.inner.source.read().unwrap().clone();
        source.map(|source| source()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_timing(&self, timing: Timing) {
        *self.inner.timing.write().unwrap() = timing;
    }

    fn timing(&self) -> Timing {
        *self.inner.timing.read().unwrap()
    }

    fn slot(&self, id: &str) -> Arc<Slot> {
        self.inner
            .slots
            .entry(id.to_owned())
            .or_default()
            .value()
            .clone()
    }

    /// Whether `id` is mid-turn: in a working mode, or its last turn not yet
    /// captured.
    pub fn working(&self, store: &SessionStore, id: &str) -> bool {
        store.get(id).is_some_and(|s| is_working(s.mode))
            || self
                .inner
                .slots
                .get(id)
                .is_some_and(|slot| slot.phase() != Phase::Idle)
    }

    /// Feed one session update to that session's worker.
    fn observe(&self, store: &SessionStore, conv: &ConversationStore, id: &str, mode: SessionMode) {
        if !valid_session_ref(id) {
            return;
        }
        let working = is_working(mode);
        let slot = self.slot(id);
        let changed = {
            let mut state = slot.state.lock().unwrap();
            let changed = state.last_working != Some(working);
            state.last_working = Some(working);
            changed
        };
        let tx = {
            let mut tx = slot.tx.lock().unwrap();
            if tx.as_ref().is_none_or(|tx| tx.is_closed()) {
                let (sender, receiver) = mpsc::unbounded_channel();
                tokio::spawn(worker(
                    self.clone(),
                    store.clone(),
                    conv.clone(),
                    id.to_owned(),
                    slot.clone(),
                    receiver,
                ));
                *tx = Some(sender);
            }
            tx.clone().expect("set above")
        };
        if changed {
            let _ = tx.send(Obs::Mode {
                active: working,
                at: now_ms(),
            });
        } else if !slot.touch_queued.swap(true, Ordering::AcqRel) {
            let _ = tx.send(Obs::Touch);
        }
    }

    /// The session is gone from the store: its worker stops (a turn in
    /// flight is dropped uncaptured).
    fn close(&self, id: &str) {
        if let Some((_, slot)) = self.inner.slots.remove(id) {
            slot.tx.lock().unwrap().take();
        }
    }

    async fn start_turn(
        &self,
        store: &SessionStore,
        conv: &ConversationStore,
        id: &str,
        slot: &Slot,
        at: i64,
    ) {
        let settings = self.settings();
        if !settings.enabled {
            return;
        }
        let timing = self.timing();
        let Some(cwd) = store.get(id).and_then(|s| s.cwd) else {
            slot.skip(None, "start", &Skip::new("the session has no folder"));
            return;
        };
        let _guard = slot.lock.lock().await;
        if now_ms() - at > timing.start_late.as_millis() as i64 {
            slot.skip(
                None,
                "start",
                &Skip::new("the turn started while an earlier capture was still running"),
            );
            return;
        }
        let deadline = Instant::now() + settings.timeout;
        let result = async {
            let repo = Repo::discover(Path::new(&cwd), deadline).await?;
            let budget = budget(&settings, deadline);
            let tree = repo
                .snapshot_tree(&budget, timing.lock_tries, timing.lock_every)
                .await?;
            let head = repo.head(deadline).await?;
            let turn = self.allocate_turn(&repo, id, slot, deadline).await?;
            let meta = Meta {
                session: id.to_owned(),
                turn,
                phase: "start".into(),
                at: now_ms(),
                worktree: repo.top.to_string_lossy().into_owned(),
                head: head.clone(),
                started_at: Some(at),
                ..Meta::default()
            };
            let commit = repo.commit(&tree, head.as_deref(), &meta, deadline).await?;
            let start_ref = turn_ref(id, turn, "start");
            repo.set_ref(&start_ref, &commit, deadline).await?;
            Ok::<_, Skip>(ActiveTurn {
                turn,
                repo,
                start_ref,
                start_tree: tree,
                start_head: head,
                started_at: at,
                ended_at: None,
                conv_seq: conv
                    .snapshot_window(id, None, None, Some(0))
                    .map(|window| window.seq),
            })
        }
        .await;
        match result {
            Ok(active) => slot.state.lock().unwrap().active = Some(active),
            Err(skip) => slot.skip(None, "start", &skip),
        }
    }

    async fn end_turn(&self, conv: &ConversationStore, id: &str, slot: &Slot) {
        let Some(active) = slot.state.lock().unwrap().active.take() else {
            return;
        };
        let settings = self.settings();
        let timing = self.timing();
        let _guard = slot.lock.lock().await;
        let deadline = Instant::now() + settings.timeout;
        let repo = &active.repo;
        let drop_start = |repo: &Repo| {
            let repo = repo.clone();
            let name = active.start_ref.clone();
            async move {
                let _ = repo
                    .delete_refs(&[name], Instant::now() + READ_BUDGET)
                    .await;
            }
        };
        if !settings.enabled {
            drop_start(repo).await;
            return;
        }
        let result = async {
            let tree = repo
                .snapshot_tree(
                    &budget(&settings, deadline),
                    timing.lock_tries,
                    timing.lock_every,
                )
                .await?;
            if tree == active.start_tree {
                return Ok(None);
            }
            let (files, insertions, deletions) =
                repo.stats(&active.start_tree, &tree, deadline).await?;
            let head = repo.head(deadline).await?;
            let meta = Meta {
                session: id.to_owned(),
                turn: active.turn,
                phase: "end".into(),
                at: now_ms(),
                worktree: repo.top.to_string_lossy().into_owned(),
                head: head.clone(),
                started_at: Some(active.started_at),
                ended_at: active.ended_at,
                start_head: active.start_head.clone(),
                files: Some(files),
                insertions: Some(insertions),
                deletions: Some(deletions),
                anchor_at: anchor(conv, id, active.conv_seq),
                restored_tree: None,
            };
            let commit = repo.commit(&tree, head.as_deref(), &meta, deadline).await?;
            repo.set_ref(&turn_ref(id, active.turn, "end"), &commit, deadline)
                .await?;
            Ok::<_, Skip>(Some(()))
        }
        .await;
        match result {
            Ok(Some(())) => {
                let _ = prune_repo(
                    repo,
                    id,
                    settings.max_per_session,
                    None,
                    Instant::now() + READ_BUDGET,
                )
                .await;
            }
            // Nothing changed: the turn keeps no refs.
            Ok(None) => drop_start(repo).await,
            Err(skip) => {
                slot.skip(Some(active.turn), "end", &skip);
                drop_start(repo).await;
            }
        }
    }

    /// The next turn number: past every turn in the refs and every number
    /// handed out this life (a turn that changed nothing leaves no ref).
    async fn allocate_turn(
        &self,
        repo: &Repo,
        id: &str,
        slot: &Slot,
        deadline: Instant,
    ) -> Result<u64, Skip> {
        let highest = repo
            .refs(&session_prefix(id), deadline)
            .await?
            .iter()
            .filter_map(|record| parse_ref(id, &record.name))
            .filter_map(|kind| match kind {
                RefKind::Turn(turn, _) => Some(turn),
                RefKind::Restore(_) => None,
            })
            .max()
            .unwrap_or(0);
        let mut state = slot.state.lock().unwrap();
        state.last_turn = state.last_turn.max(highest) + 1;
        Ok(state.last_turn)
    }

    /// `GET /sessions/:id/checkpoints`.
    pub async fn list(
        &self,
        store: &SessionStore,
        db: Option<&crate::store::Db>,
        id: &str,
    ) -> Result<Value, CheckpointError> {
        let cwd = session_cwd(store, db, id)?;
        let settings = self.settings();
        let skipped: Vec<Value> = self
            .inner
            .slots
            .get(id)
            .map(|slot| {
                slot.state
                    .lock()
                    .unwrap()
                    .skipped
                    .iter()
                    .map(|s| {
                        json!({"turn": s.turn, "phase": s.phase, "reason": s.reason, "at": s.at})
                    })
                    .collect()
            })
            .unwrap_or_default();
        let base = json!({
            "sessionId": id,
            "enabled": settings.enabled,
            "working": self.working(store, id),
            "skipped": skipped,
        });
        let deadline = Instant::now() + READ_BUDGET;
        let repo = match Repo::discover(&cwd, deadline).await {
            Ok(repo) => repo,
            Err(skip) => {
                return Ok(merge(
                    base,
                    json!({"available": false, "reason": skip.0, "turns": [], "restores": []}),
                ));
            }
        };
        let records = repo.refs(&session_prefix(id), deadline).await?;
        let (turns, restores) = group(id, &records);
        let turns: Vec<Value> = turns
            .iter()
            .map(|(turn, pair)| turn_json(*turn, pair))
            .collect();
        let restores: Vec<Value> = restores
            .iter()
            .rev()
            .map(|(at, record)| {
                json!({
                    "id": at.to_string(),
                    "at": at,
                    "turn": record.meta.as_ref().map(|m| m.turn),
                })
            })
            .collect();
        Ok(merge(
            base,
            json!({
                "available": true,
                "repo": repo.top.to_string_lossy(),
                "turns": turns,
                "restores": restores,
            }),
        ))
    }

    /// `GET /sessions/:id/checkpoints/:turn/diff`.
    pub async fn turn_diff(
        &self,
        store: &SessionStore,
        db: Option<&crate::store::Db>,
        id: &str,
        turn: u64,
    ) -> Result<Value, CheckpointError> {
        let cwd = session_cwd(store, db, id)?;
        let deadline = Instant::now() + READ_BUDGET;
        let repo = Repo::discover(&cwd, deadline).await?;
        let records = repo.refs(&session_prefix(id), deadline).await?;
        let (turns, _) = group(id, &records);
        let pair = turns
            .get(&turn)
            .ok_or_else(|| CheckpointError::NotFound(format!("no checkpoint for turn {turn}")))?;
        let (Some(start), Some(end)) = (&pair.start, &pair.end) else {
            return Err(CheckpointError::NotFound(format!(
                "turn {turn} has not finished recording"
            )));
        };
        let files = repo.changes(&start.tree, &end.tree, true, deadline).await?;
        let (patch, truncated) = repo
            .patch(&start.tree, &end.tree, MAX_PATCH_BYTES, deadline)
            .await?;
        let mut out = turn_json(turn, pair);
        out["sessionId"] = json!(id);
        out["files"] = json!(files);
        out["fileCount"] = json!(files.len());
        out["patch"] = json!(patch);
        out["truncated"] = json!(truncated);
        Ok(out)
    }

    /// `POST /sessions/:id/checkpoints/restore`: preview, or apply.
    pub async fn restore(
        &self,
        store: &SessionStore,
        db: Option<&crate::store::Db>,
        id: &str,
        request: RestoreRequest,
    ) -> Result<Value, CheckpointError> {
        if request.turn.is_some() == request.undo.is_some() {
            return Err(CheckpointError::BadRequest(
                "name exactly one of turn or undo".into(),
            ));
        }
        let undo_at = match &request.undo {
            Some(undo) => Some(
                undo.parse::<i64>()
                    .map_err(|_| CheckpointError::BadRequest("undo must be a restore id".into()))?,
            ),
            None => None,
        };
        if self.working(store, id) {
            return Err(working_conflict());
        }
        let cwd = session_cwd(store, db, id)?;
        let settings = self.settings();
        let timing = self.timing();
        let slot = self.slot(id);
        // A preview changes nothing; applying holds the session's capture
        // lock, so no turn's start capture interleaves with the writes.
        let _guard = if request.apply {
            Some(slot.lock.lock().await)
        } else {
            None
        };
        if request.apply && self.working(store, id) {
            return Err(working_conflict());
        }
        let deadline = Instant::now() + settings.timeout.max(Duration::from_secs(10));
        let repo = Repo::discover(&cwd, deadline).await?;
        if let Some(reason) = repo.in_progress() {
            return Err(CheckpointError::Conflict(format!(
                "{reason}; finish it first"
            )));
        }
        let records = repo.refs(&session_prefix(id), deadline).await?;
        let (turns, restores) = group(id, &records);
        let (target, from_turn) = match (request.turn, undo_at) {
            (Some(turn), _) => {
                let start = turns
                    .get(&turn)
                    .and_then(|pair| pair.start.clone())
                    .ok_or_else(|| {
                        CheckpointError::NotFound(format!("no checkpoint for turn {turn}"))
                    })?;
                (start, Some(turn))
            }
            (None, Some(at)) => (
                restores.get(&at).cloned().ok_or_else(|| {
                    CheckpointError::NotFound("that restore can no longer be undone".into())
                })?,
                None,
            ),
            _ => unreachable!("checked above"),
        };
        let target_meta = target.meta.clone().unwrap_or_default();
        if !same_dir(Path::new(&target_meta.worktree), &repo.top) {
            return Err(CheckpointError::Conflict(format!(
                "this checkpoint was taken in another work tree ({}); the session now works in {}",
                target_meta.worktree,
                repo.top.display()
            )));
        }
        let budget = budget(&settings, deadline);
        let current = repo
            .snapshot_tree(&budget, timing.lock_tries, timing.lock_every)
            .await
            .map_err(|skip| {
                CheckpointError::failed(format!("cannot take the safety snapshot first: {skip}"))
            })?;
        let plan = plan(&repo, &current, &target.tree, deadline).await?;
        let outside = match from_turn {
            Some(turn) => outside_changes(&repo, &turns, turn, &current, deadline).await?,
            None => match &target_meta.restored_tree {
                Some(tree) => repo.changed_paths(tree, &current, deadline).await?,
                None => Vec::new(),
            },
        };
        let touched = plan.touched();
        let outside: Vec<String> = outside
            .into_iter()
            .filter(|path| touched.contains(path))
            .map(|path| git::lossy(&path))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let head = repo.head(deadline).await?;
        let mut out = plan.to_json();
        out["sessionId"] = json!(id);
        out["turn"] = json!(from_turn);
        out["undoing"] = json!(request.undo);
        out["outsideChanges"] = json!(outside);
        out["headMoved"] = json!(head != target_meta.head);
        out["applied"] = json!(false);
        if !request.apply {
            return Ok(out);
        }
        // The safety snapshot: what Undo puts back.
        let mut at = now_ms();
        while restores.contains_key(&at) {
            at += 1;
        }
        let meta = Meta {
            session: id.to_owned(),
            turn: from_turn.unwrap_or(target_meta.turn),
            phase: "restore".into(),
            at,
            worktree: repo.top.to_string_lossy().into_owned(),
            head: head.clone(),
            restored_tree: Some(target.tree.clone()),
            ..Meta::default()
        };
        let commit = repo
            .commit(&current, head.as_deref(), &meta, deadline)
            .await?;
        repo.set_ref(&restore_ref(id, at), &commit, deadline)
            .await?;
        let undo = at.to_string();
        // Last look before writing: a turn that began meanwhile wins.
        if store.get(id).is_some_and(|s| is_working(s.mode)) {
            return Err(working_conflict());
        }
        let applied = apply(&repo, &plan, &target.tree, deadline).await;
        let _ = prune_repo(
            &repo,
            id,
            settings.max_per_session,
            None,
            Instant::now() + READ_BUDGET,
        )
        .await;
        match applied {
            Ok(late_skips) => {
                out["applied"] = json!(true);
                out["undo"] = json!(undo);
                if !late_skips.is_empty() {
                    let skipped = out["skipped"].as_array_mut().expect("array");
                    for (path, reason) in late_skips {
                        skipped.push(json!({"path": git::lossy(&path), "reason": reason}));
                    }
                }
                Ok(out)
            }
            Err(skip) => Err(CheckpointError::Failed {
                message: format!("restoring stopped part way: {skip}"),
                undo: Some(undo),
            }),
        }
    }

    /// `POST /sessions/:id/checkpoints/prune`: keep the newest
    /// `maxPerSession` turns and [`MAX_RESTORE_SNAPSHOTS`] restores, or (`all`)
    /// drop every ref of the session.
    pub async fn prune(
        &self,
        store: &SessionStore,
        db: Option<&crate::store::Db>,
        id: &str,
        all: bool,
    ) -> Result<Value, CheckpointError> {
        let cwd = session_cwd(store, db, id)?;
        self.prune_at(store, &cwd, id, all).await
    }

    /// [`Self::prune`] for a session whose folder the caller already knows
    /// (one being forgotten has no row left to look it up in).
    pub async fn prune_at(
        &self,
        store: &SessionStore,
        cwd: &Path,
        id: &str,
        all: bool,
    ) -> Result<Value, CheckpointError> {
        if !valid_session_ref(id) {
            return Err(CheckpointError::BadRequest("invalid session id".into()));
        }
        let slot = self.slot(id);
        let _guard = slot.lock.lock().await;
        let deadline = Instant::now() + READ_BUDGET;
        let repo = match Repo::discover(cwd, deadline).await {
            Ok(repo) => repo,
            Err(skip) => return Ok(json!({"deleted": 0, "reason": skip.0})),
        };
        let deleted = if all {
            let names: Vec<String> = repo
                .refs(&session_prefix(id), deadline)
                .await?
                .into_iter()
                .map(|record| record.name)
                .filter(|name| parse_ref(id, name).is_some())
                .collect();
            repo.delete_refs(&names, deadline).await?;
            names.len()
        } else {
            let active = slot
                .state
                .lock()
                .unwrap()
                .active
                .as_ref()
                .map(|turn| turn.turn);
            let _ = store;
            prune_repo(&repo, id, self.settings().max_per_session, active, deadline).await?
        };
        Ok(json!({"deleted": deleted}))
    }
}

fn working_conflict() -> CheckpointError {
    CheckpointError::Conflict(
        "the session is working; wait for its turn to finish (and be recorded) first".into(),
    )
}

fn budget(settings: &CheckpointSettings, deadline: Instant) -> Budget {
    Budget {
        max_files: settings.max_files,
        max_bytes: settings.max_megabytes.saturating_mul(1024 * 1024),
        deadline,
    }
}

fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    base
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// The session's folder: its live row's cwd, else its History row's.
fn session_cwd(
    store: &SessionStore,
    db: Option<&crate::store::Db>,
    id: &str,
) -> Result<PathBuf, CheckpointError> {
    if !valid_session_ref(id) {
        return Err(CheckpointError::BadRequest("invalid session id".into()));
    }
    if let Some(state) = store.get(id) {
        return state
            .cwd
            .map(PathBuf::from)
            .ok_or_else(|| CheckpointError::NotFound("the session has no folder".into()));
    }
    db.and_then(|db| db.history_row(id).ok().flatten())
        .map(|row| PathBuf::from(row.cwd))
        .filter(|cwd| !cwd.as_os_str().is_empty())
        .ok_or_else(|| CheckpointError::NotFound("session not found".into()))
}

/// The timestamp of the last conversation item added since `since`, on the
/// provider's own clock: where a client anchors the turn.
fn anchor(conv: &ConversationStore, id: &str, since: Option<u64>) -> Option<i64> {
    let window = conv.snapshot_window(id, since, None, Some(400))?;
    window.items.iter().rev().find_map(|item| {
        let value = serde_json::to_value(item).ok()?;
        let kind = value["kind"].as_str()?;
        if !matches!(
            kind,
            "user_message" | "assistant_text" | "tool_use" | "tool_result" | "command_output"
        ) {
            return None;
        }
        let stamp = value["timestamp"].as_str()?;
        let parsed =
            time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
                .ok()?;
        Some((parsed.unix_timestamp_nanos() / 1_000_000) as i64)
    })
}

enum RefKind {
    Turn(u64, bool),
    Restore(i64),
}

/// `<session>/<turn>/{start,end}` or `<session>/restore/<ms>`.
fn parse_ref(id: &str, name: &str) -> Option<RefKind> {
    let rest = name.strip_prefix(&session_prefix(id))?.strip_prefix('/')?;
    let (first, second) = rest.split_once('/')?;
    if first == "restore" {
        return second.parse().ok().map(RefKind::Restore);
    }
    let turn = first.parse().ok()?;
    match second {
        "start" => Some(RefKind::Turn(turn, true)),
        "end" => Some(RefKind::Turn(turn, false)),
        _ => None,
    }
}

#[derive(Default, Clone)]
struct TurnPair {
    start: Option<RefRecord>,
    end: Option<RefRecord>,
}

fn group(id: &str, records: &[RefRecord]) -> (BTreeMap<u64, TurnPair>, BTreeMap<i64, RefRecord>) {
    let mut turns: BTreeMap<u64, TurnPair> = BTreeMap::new();
    let mut restores = BTreeMap::new();
    for record in records {
        match parse_ref(id, &record.name) {
            Some(RefKind::Turn(turn, true)) => {
                turns.entry(turn).or_default().start = Some(record.clone())
            }
            Some(RefKind::Turn(turn, false)) => {
                turns.entry(turn).or_default().end = Some(record.clone())
            }
            Some(RefKind::Restore(at)) => {
                restores.insert(at, record.clone());
            }
            None => {}
        }
    }
    (turns, restores)
}

fn turn_json(turn: u64, pair: &TurnPair) -> Value {
    let start = pair
        .start
        .as_ref()
        .and_then(|r| r.meta.clone())
        .unwrap_or_default();
    let end = pair.end.as_ref().and_then(|r| r.meta.clone());
    let complete = pair.start.is_some() && pair.end.is_some();
    json!({
        "turn": turn,
        "startedAt": start.started_at.unwrap_or(start.at),
        "endedAt": end.as_ref().map(|e| e.ended_at.unwrap_or(e.at)),
        "capturedAt": end.as_ref().map(|e| e.at),
        "anchorAt": end.as_ref().and_then(|e| e.anchor_at),
        "files": end.as_ref().and_then(|e| e.files).unwrap_or(0),
        "insertions": end.as_ref().and_then(|e| e.insertions).unwrap_or(0),
        "deletions": end.as_ref().and_then(|e| e.deletions).unwrap_or(0),
        "headMoved": end.as_ref().is_some_and(|e| e.head != e.start_head),
        "complete": complete,
        "startCommit": pair.start.as_ref().map(|r| r.commit.clone()),
        "endCommit": pair.end.as_ref().map(|r| r.commit.clone()),
    })
}

/// Delete what exceeds the bounds: turns past the newest `keep_turns`,
/// restore snapshots past [`MAX_RESTORE_SNAPSHOTS`], and starts whose turn
/// never finished (except `active`'s). Returns how many refs went.
async fn prune_repo(
    repo: &Repo,
    id: &str,
    keep_turns: usize,
    active: Option<u64>,
    deadline: Instant,
) -> Result<usize, Skip> {
    let records = repo.refs(&session_prefix(id), deadline).await?;
    let (turns, restores) = group(id, &records);
    let mut doomed = Vec::new();
    let mut kept = 0usize;
    for (turn, pair) in turns.iter().rev() {
        if Some(*turn) == active {
            continue;
        }
        let complete = pair.start.is_some() && pair.end.is_some();
        if complete && kept < keep_turns.max(1) {
            kept += 1;
            continue;
        }
        doomed.extend(pair.start.iter().map(|r| r.name.clone()));
        doomed.extend(pair.end.iter().map(|r| r.name.clone()));
    }
    doomed.extend(
        restores
            .values()
            .rev()
            .skip(MAX_RESTORE_SNAPSHOTS)
            .map(|r| r.name.clone()),
    );
    repo.delete_refs(&doomed, deadline).await?;
    Ok(doomed.len())
}

/// Files changed outside the agent's turns from `from` on: between one
/// turn's end and the next one's start, and since the last turn ended.
async fn outside_changes(
    repo: &Repo,
    turns: &BTreeMap<u64, TurnPair>,
    from: u64,
    current: &str,
    deadline: Instant,
) -> Result<Vec<Vec<u8>>, Skip> {
    let complete: Vec<(&RefRecord, &RefRecord)> = turns
        .range(from..)
        .filter_map(|(_, pair)| Some((pair.start.as_ref()?, pair.end.as_ref()?)))
        .collect();
    let mut paths = Vec::new();
    for window in complete.windows(2) {
        let (_, end) = window[0];
        let (next_start, _) = window[1];
        paths.extend(
            repo.changed_paths(&end.tree, &next_start.tree, deadline)
                .await?,
        );
    }
    if let Some((_, last_end)) = complete.last() {
        paths.extend(
            repo.changed_paths(&last_end.tree, current, deadline)
                .await?,
        );
    }
    Ok(paths)
}

/// What a restore would do to the work tree.
#[derive(Debug, Default)]
struct Plan {
    restore: Vec<Vec<u8>>,
    delete: Vec<Vec<u8>>,
    recreate: Vec<Vec<u8>>,
    skipped: Vec<(Vec<u8>, &'static str)>,
}

impl Plan {
    fn touched(&self) -> BTreeSet<Vec<u8>> {
        self.restore
            .iter()
            .chain(&self.delete)
            .chain(&self.recreate)
            .cloned()
            .collect()
    }
    fn to_json(&self) -> Value {
        let names =
            |paths: &[Vec<u8>]| -> Vec<String> { paths.iter().map(|p| git::lossy(p)).collect() };
        json!({
            "restore": names(&self.restore),
            "delete": names(&self.delete),
            "recreate": names(&self.recreate),
            "skipped": self
                .skipped
                .iter()
                .map(|(path, reason)| json!({"path": git::lossy(path), "reason": reason}))
                .collect::<Vec<_>>(),
        })
    }
}

/// Compare the current snapshot with the target and sort every difference
/// into restore / delete / recreate, or skipped with a reason.
async fn plan(repo: &Repo, current: &str, target: &str, deadline: Instant) -> Result<Plan, Skip> {
    let mut plan = Plan::default();
    for entry in repo.raw(current, target, deadline).await? {
        if entry.is_gitlink() {
            plan.skipped.push((entry.path, "a submodule"));
            continue;
        }
        let full = match safe_path(&repo.top, &entry.path) {
            Ok(full) => full,
            Err(reason) => {
                plan.skipped.push((entry.path, reason));
                continue;
            }
        };
        let on_disk = std::fs::symlink_metadata(&full).ok();
        let is_real_dir = on_disk.as_ref().is_some_and(|m| m.is_dir());
        match entry.status {
            b'A' if on_disk.is_some() => plan
                .skipped
                .push((entry.path, "an ignored file is in the way")),
            b'A' => plan.recreate.push(entry.path),
            _ if is_real_dir => plan.skipped.push((entry.path, "a folder is in the way")),
            b'D' => plan.delete.push(entry.path),
            _ => plan.restore.push(entry.path),
        }
    }
    Ok(plan)
}

/// `top/rel` if writing or deleting it can only affect that entry inside the
/// work tree: no empty, `.`, `..` or `.git` component, and no existing
/// parent that is a symbolic link, a file, or a nested repository.
fn safe_path(top: &Path, rel: &[u8]) -> Result<PathBuf, &'static str> {
    if rel.is_empty() || rel.starts_with(b"/") {
        return Err("not a path inside the work tree");
    }
    let parts: Vec<&[u8]> = rel.split(|b| *b == b'/').collect();
    for part in &parts {
        if part.is_empty() || *part == b"." || *part == b".." {
            return Err("not a path inside the work tree");
        }
        if part.eq_ignore_ascii_case(b".git") {
            return Err("inside .git");
        }
        if cfg!(windows) && part.iter().any(|b| matches!(b, b'\\' | b':')) {
            return Err("not a path inside the work tree");
        }
    }
    let relative = git::rel_path(rel).ok_or("the file name cannot be written on this system")?;
    let mut dir = top.to_path_buf();
    for part in &parts[..parts.len() - 1] {
        dir =
            dir.join(git::rel_path(part).ok_or("the file name cannot be written on this system")?);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err("a parent folder is a symbolic link")
            }
            Ok(meta) if !meta.is_dir() => return Err("a file is in the way of its folder"),
            Ok(_) => {
                if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
                    return Err("inside a nested repository or submodule");
                }
            }
            // Missing: the rest of the chain is missing too.
            Err(_) => break,
        }
    }
    Ok(top.join(relative))
}

/// Carry out a plan: deletions first (each re-checked), then every file to
/// restore or recreate written from `target` through a temporary index.
/// Returns entries skipped at the last moment.
async fn apply(
    repo: &Repo,
    plan: &Plan,
    target: &str,
    deadline: Instant,
) -> Result<Vec<(Vec<u8>, &'static str)>, Skip> {
    let mut late = Vec::new();
    for path in &plan.delete {
        let full = match safe_path(&repo.top, path) {
            Ok(full) => full,
            Err(reason) => {
                late.push((path.clone(), reason));
                continue;
            }
        };
        match std::fs::symlink_metadata(&full) {
            // A link goes as a link; its target is never touched.
            Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
                std::fs::remove_file(&full).map_err(|e| {
                    Skip::new(format!("could not delete {}: {e}", git::lossy(path)))
                })?;
                let mut parent = full.parent();
                while let Some(dir) = parent {
                    if dir == repo.top
                        || !dir.starts_with(&repo.top)
                        || std::fs::remove_dir(dir).is_err()
                    {
                        break;
                    }
                    parent = dir.parent();
                }
            }
            Ok(_) => late.push((path.clone(), "a folder is in the way")),
            Err(_) => {}
        }
    }
    let mut writes = Vec::new();
    for path in plan.restore.iter().chain(&plan.recreate) {
        match safe_path(&repo.top, path) {
            Ok(full) if std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_dir()) => {
                late.push((path.clone(), "a folder is in the way"))
            }
            Ok(_) => writes.push(path.clone()),
            Err(reason) => late.push((path.clone(), reason)),
        }
    }
    repo.checkout(target, &writes, deadline).await?;
    Ok(late)
}

/// Follow the store's update broadcast and drive each session's worker.
/// Called once by the daemon at startup.
pub fn spawn(store: SessionStore, conv: ConversationStore) {
    let checkpoints = store.checkpoints().clone();
    // Subscribed before returning, so no update sent after this is missed.
    let mut updates = store.subscribe();
    tokio::spawn(async move {
        loop {
            match updates.recv().await {
                Ok(update) if update.event == "SessionRemoved" => {
                    checkpoints.close(&update.session_id)
                }
                Ok(update) => {
                    checkpoints.observe(&store, &conv, &update.session_id, update.state.mode)
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "turn checkpoints lagged; re-reading modes");
                    for state in store.list() {
                        checkpoints.observe(&store, &conv, &state.session_id, state.mode);
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// One session's turn tracker. Captures run here, in order.
async fn worker(
    checkpoints: Checkpoints,
    store: SessionStore,
    conv: ConversationStore,
    id: String,
    slot: Arc<Slot>,
    mut rx: mpsc::UnboundedReceiver<Obs>,
) {
    let mut quiet = Instant::now();
    let mut hard = Instant::now();
    loop {
        let phase = slot.phase();
        let next = if phase == Phase::Settling {
            tokio::select! {
                obs = rx.recv() => obs,
                _ = tokio::time::sleep_until(quiet.min(hard)) => {
                    checkpoints.end_turn(&conv, &id, &slot).await;
                    slot.set_phase(Phase::Idle);
                    continue;
                }
            }
        } else {
            rx.recv().await
        };
        let Some(obs) = next else { break };
        let timing = checkpoints.timing();
        match obs {
            Obs::Touch => {
                slot.touch_queued.store(false, Ordering::Release);
                if phase == Phase::Settling {
                    quiet = Instant::now() + timing.settle;
                }
            }
            Obs::Mode { active: true, at } => match phase {
                Phase::Idle => {
                    slot.set_phase(Phase::Active);
                    checkpoints.start_turn(&store, &conv, &id, &slot, at).await;
                }
                Phase::Settling => {
                    if let Some(turn) = slot.state.lock().unwrap().active.as_mut() {
                        turn.ended_at = None;
                    }
                    slot.set_phase(Phase::Active);
                }
                Phase::Active => {}
            },
            Obs::Mode { active: false, at } => {
                if phase == Phase::Active {
                    if let Some(turn) = slot.state.lock().unwrap().active.as_mut() {
                        turn.ended_at = Some(at);
                    }
                    slot.set_phase(Phase::Settling);
                    quiet = Instant::now() + timing.settle;
                    hard = Instant::now() + timing.settle_max;
                }
            }
        }
    }
    slot.state.lock().unwrap().active = None;
    slot.set_phase(Phase::Idle);
}
