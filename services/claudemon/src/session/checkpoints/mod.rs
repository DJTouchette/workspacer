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
//! turn (mode flapping), unless a message sent from the prompt caused it (a
//! queued message goes out the moment the prompt returns): that ends the turn
//! there and starts its own ([`SessionState::previous_turn_ended_at`]).
//! Otherwise the end capture waits until the session's updates have
//! been quiet for the window (bounded by [`Timing::settle_max`]) so it does
//! not race the agent's last writes.
//!
//! **Refs.** `refs/workspacer/checkpoints/<session>/<turn>/{start,end}`, and
//! `refs/workspacer/checkpoints/<session>/restore/<ms>` for the safety
//! snapshot a restore takes first. Each points at a small tree holding the
//! snapshot and its metadata (see [`git`]; not a commit, which would slow
//! every `git fetch` down). Session ids must match [`valid_session_ref`] to be
//! named in a ref. A turn that changed nothing keeps no refs. `git gc` packs
//! them into `packed-refs` and keeps their objects reachable, and
//! `fetch --prune` only prunes the remote-tracking namespace, so neither
//! drops them. A plain branch push does not send them; a `--mirror` push or a
//! `refs/*` push refspec would.
//!
//! **Bounds.** A session keeps its newest `maxPerSession` turns and
//! [`MAX_RESTORE_SNAPSHOTS`] restores. A repository, all its sessions
//! together, ended ones and ones whose folder is gone included, keeps
//! [`MAX_PER_REPOSITORY`] of them, none older than [`MAX_AGE`]; but the
//! newest [`RECENT_KEPT`] turns of a session in use always stay ([`expired`]).
//! [`Checkpoints::sweep`] applies that after a recorded turn, at most once per
//! [`SWEEP_EVERY`] and repository, from whichever work tree the turn ran in
//! (all of a repository's work trees share its refs). It also rewrites
//! checkpoints an earlier version stored as commits.
//!
//! **More than one engine** can work in one repository. Each knows only its
//! own live sessions, so "in use" also covers any session with a checkpoint
//! newer than [`IN_USE_FOR`]. The sweep deletes and rewrites a ref only if it
//! still points where it did when it was read, so two sweeps at once cannot
//! undo each other's work. A restore never depends on the ref it started
//! from: its safety snapshot holds the target's tree too.
//!
//! **Capture** never touches the user's index, HEAD, branch or stash (see
//! [`git`]) and is skipped, with the reason recorded, outside a git work
//! tree, during a merge/rebase/cherry-pick/revert, while another git process
//! holds `index.lock`, or when it would exceed the file, size or time
//! budget (checked before any hashing). No git hook runs; clean and smudge
//! filters (Git LFS) do. An untracked nested repository with no commit is
//! left out rather than failing the capture. Captures skipped
//! [`STALLED_AFTER`] times in a row are reported as `stalled` in the list.
//! A snapshot is of the whole work tree: when two sessions work in the same
//! one at once, each turn also holds what the other session changed during
//! it. Which file is whose cannot be told, so the turn names the sessions
//! (`sharedWith`), and so does a restore's preview, for every one that worked
//! there since the turn began.
//!
//! **Files for the chat.** A turn that changed something also tells the chat
//! which files no tool call named ([`turn_files`]): what commands did. They are
//! "changed during this turn", by whomever. They are added once for each turn,
//! after it is recorded and beside the captures: a failure there costs the turn
//! nothing, and the next turn's start does not wait for it.
//!
//! **Ignored files.** A start snapshot (and a restore's safety snapshot)
//! records the paths git ignored then ([`git::Untracked`]). The end snapshot
//! leaves those out even if the turn changed a `.gitignore` so they are no
//! longer ignored, so a turn never shows them as added; and a restore never
//! deletes a file its target had recorded as ignored. A record with more
//! entries than the file budget names none and says it overflowed, keeping
//! instead the ignore rules then in force that the tree cannot hold
//! (`info/exclude`, `core.excludesFile`, ignored `.gitignore` files); the
//! snapshot is still taken, and the end snapshot and a restore then ask the
//! earlier snapshot's tree and those rules (a restore deletes nothing it
//! cannot confirm was not ignored). An unreadable record refuses the
//! restore.
//!
//! **Pulled code.** A turn's changes leave it out: the end is compared with
//! the start as the pull alone would have left it, kept as
//! [`Meta::before_tree`]. A turn that only pulled changed nothing. A restore takes back what was done here, not what a pull,
//! a rebase or a merge brought from a remote since: it goes to the snapshot
//! with upstream's changes carried onto it (see [`upstream`]). A file both
//! changed in the same place is left as it is and listed as skipped.
//!
//! **Restore** previews first; it is refused while the session works (and
//! re-checked under the session's capture lock just before applying, which
//! a new turn's start capture also takes). The preview returns a confirm
//! token (`previewTree`): a hash of the snapshot it compared and the files
//! it would delete. Applying must name it back and is refused (409) if the
//! files, or what restoring would delete, changed since. Applying takes a safety snapshot
//! (returned as `undo`), deletes the files the target lacks (and the folders
//! that leaves empty, except those already empty when the target was taken),
//! and then writes the rest through a temporary index, re-checking each
//! against what the deletions cleared: a folder of the turn's files is
//! replaced by the file it was, and a name that differs only in letter case
//! is put back once its twin is deleted. Ignored files, submodules, `.git`,
//! paths below a symbolic link or a nested repository, and anything outside
//! the work tree are never touched; a symbolic link is replaced or removed as
//! a link, never followed.

pub(crate) mod git;
#[cfg(test)]
mod tests;
mod turn_files;
#[cfg(test)]
mod turn_files_tests;
mod upstream;
#[cfg(test)]
mod upstream_tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use dashmap::DashMap;
use serde_json::{json, Value};
use tokio::sync::{broadcast::error::RecvError, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use self::git::{
    Budget, Capture, Earlier, Meta, RawEntry, RefRecord, Repo, Save, Skip, Snapshot, Stored,
    Untracked, REF_ROOT,
};
use self::upstream::{Carried, Since};
use super::conversation::ConversationStore;
use super::state::{SessionMode, SessionState};
use super::store::SessionStore;

/// Restore safety snapshots kept per session.
pub const MAX_RESTORE_SNAPSHOTS: usize = 10;
/// Longest patch a turn diff returns.
pub const MAX_PATCH_BYTES: usize = 1024 * 1024;
/// Turns and restore snapshots kept per repository, all its sessions together
/// (more if `maxPerSession` is set higher): ten sessions' worth at the default
/// 50 turns each. A checkpoint is at most two refs, so about a thousand, which
/// git still reads in milliseconds.
pub const MAX_PER_REPOSITORY: usize = 500;
/// Oldest checkpoint kept. An undo is for what an agent just did; after a
/// month the files have moved on, and the work is in a commit or abandoned.
pub const MAX_AGE: Duration = Duration::from_secs(30 * DAY);
/// The newest turns of a session in use that the repository's bounds never
/// take.
pub const RECENT_KEPT: usize = 10;
/// A session with a checkpoint newer than this counts as in use, whether or
/// not this engine runs it.
const IN_USE_FOR: Duration = Duration::from_secs(7 * DAY);
/// Old-format checkpoints are rewritten once they are this old: until then an
/// older version running beside this one can still undo with them.
const CONVERT_AFTER: Duration = Duration::from_secs(DAY);
/// How often one repository is swept, and how long a sweep may take. What it
/// does not get to is left for the next.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);
const SWEEP_BUDGET: Duration = Duration::from_secs(60);
/// Refs deleted per transaction, which holds git's lock on its packed refs.
const SWEEP_BATCH: usize = 500;
const DAY: u64 = 24 * 60 * 60;
/// Skip records kept per session.
const MAX_SKIPS: usize = 20;
/// Captures skipped in a row before the list reports checkpoints as stalled.
const STALLED_AFTER: u32 = 3;
/// Spells of work remembered, all sessions together, to tell which sessions
/// shared a work tree. One is a hundred bytes or so.
const MAX_SPELLS: usize = 2_000;
/// Other sessions a turn or a preview names.
const MAX_SHARED: usize = 20;
/// Time a read (list, diff) may take, whatever the capture budget is.
const READ_BUDGET: Duration = Duration::from_secs(15);
const OFF: &str = "turn checkpoints are off";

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

pub(super) fn is_working(mode: SessionMode) -> bool {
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
    /// Applying: the `previewTree` token of the preview being confirmed. The
    /// work tree, and what restoring would delete, must still be exactly as
    /// they were then.
    #[serde(default, rename = "previewTree")]
    pub preview_tree: Option<String>,
}

#[derive(Debug)]
enum Obs {
    /// `message`: a message sent from the prompt began this turn.
    Mode {
        active: bool,
        at: i64,
        message: bool,
    },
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
    /// The session's folder, as the session names it.
    cwd: String,
    repo: Repo,
    start_ref: String,
    start_tree: String,
    /// What the start snapshot recorded as ignored: left out of the end.
    start_untracked: Untracked,
    start_head: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    conv_seq: Option<u64>,
}

/// A turn that changed something and is recorded.
struct Ended {
    turn: ActiveTurn,
    /// The trees it is compared by.
    before: String,
    after: String,
    /// When `after` was begun: what a tool did later is of another turn.
    taken_at: i64,
    /// Other sessions worked in the folder too.
    shared: bool,
}

/// A turn whose files are being told, until that is done or has failed.
struct Telling<'a>(&'a Slot);

impl Drop for Telling<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().telling -= 1;
    }
}

/// One session at work (in a turn, or paused inside it) in a folder. Kept
/// apart from the turns: a session whose captures are skipped changes files
/// all the same.
#[derive(Debug, Clone)]
struct Spell {
    session: String,
    cwd: String,
    /// `None` while it lasts.
    until: Option<i64>,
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
    /// The session's `previous_turn_ended_at` when it last went to work.
    last_ended: Option<i64>,
    /// Captures skipped since the last one that worked.
    in_a_row: u32,
    /// When the first turn captured this daemon life began.
    captured_from: Option<i64>,
    /// Why the turn that runs has no start capture.
    no_start: Option<String>,
    /// Turns whose files are still to be told.
    telling: u32,
    /// The last turn whose files could not be told: when it ended, and why.
    files_unknown: Option<(i64, String)>,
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
        state.in_a_row = state.in_a_row.saturating_add(1);
        if state.in_a_row == STALLED_AFTER {
            tracing::warn!(reason = %reason, "turn checkpoints keep being skipped");
        }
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
    /// The next turn number: past `highest` (every turn in the refs) and
    /// every number handed out this life (a turn that changed nothing leaves
    /// no ref).
    fn next_turn(&self, highest: u64) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.last_turn = state.last_turn.max(highest) + 1;
        state.last_turn
    }
    fn captured(&self) {
        self.state.lock().unwrap().in_a_row = 0;
    }
    /// The turn that begins has no start capture.
    fn no_start(&self, skip: &Skip) {
        self.state.lock().unwrap().no_start = Some(skip.0.clone());
        self.skip(None, "start", skip);
    }
    /// The chat does not have what commands changed in the turn that ended
    /// `at`.
    fn files_unknown(&self, at: Option<i64>, why: String) {
        let at = at.unwrap_or_else(now_ms);
        let mut state = self.state.lock().unwrap();
        let last = state.files_unknown.as_ref().map(|(at, _)| *at);
        if last <= Some(at) {
            state.files_unknown = Some((at, why));
        }
    }
}

#[derive(Default)]
struct Inner {
    source: RwLock<Option<CheckpointSettingsSource>>,
    slots: DashMap<String, Arc<Slot>>,
    timing: RwLock<Timing>,
    /// When each repository (its common git dir) was last swept.
    swept: Mutex<HashMap<PathBuf, Instant>>,
    /// Who worked where, oldest first; at most [`MAX_SPELLS`].
    spells: Mutex<VecDeque<Spell>>,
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
    fn observe(&self, store: &SessionStore, conv: &ConversationStore, now: &SessionState) {
        let id = now.session_id.as_str();
        if !valid_session_ref(id) {
            return;
        }
        let working = is_working(now.mode);
        let slot = self.slot(id);
        let (changed, message) = {
            let mut state = slot.state.lock().unwrap();
            let changed = state.last_working != Some(working);
            state.last_working = Some(working);
            let ended = now.previous_turn_ended_at;
            let message = working && changed && state.last_ended != ended;
            if working {
                state.last_ended = ended;
            }
            (changed, message)
        };
        if changed {
            self.note_spell(id, now.cwd.as_deref().filter(|_| working));
        }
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
                message,
            });
        } else if !slot.touch_queued.swap(true, Ordering::AcqRel) {
            let _ = tx.send(Obs::Touch);
        }
    }

    /// The session is gone from the store: its worker stops (a turn in
    /// flight is dropped uncaptured).
    pub(crate) fn close(&self, id: &str) {
        self.note_spell(id, None);
        if let Some((_, slot)) = self.inner.slots.remove(id) {
            slot.tx.lock().unwrap().take();
        }
    }

    /// `id` went to work in `cwd`, or (`None`) stopped.
    fn note_spell(&self, id: &str, cwd: Option<&str>) {
        let now = now_ms();
        let mut spells = self.inner.spells.lock().unwrap();
        for spell in spells.iter_mut() {
            if spell.session == id && spell.until.is_none() {
                spell.until = Some(now);
            }
        }
        let Some(cwd) = cwd else { return };
        if spells.len() >= MAX_SPELLS {
            let over = spells.iter().position(|spell| spell.until.is_some());
            spells.remove(over.unwrap_or(0));
        }
        spells.push_back(Spell {
            session: id.to_owned(),
            cwd: cwd.to_owned(),
            until: None,
        });
    }

    /// The other sessions this engine saw at work in `repo`'s work tree since
    /// `from`, in the order they began.
    async fn others_at_work(
        &self,
        repo: &Repo,
        id: &str,
        from: i64,
        deadline: Instant,
    ) -> Vec<String> {
        let spells: Vec<(String, String)> = {
            let spells = self.inner.spells.lock().unwrap();
            spells
                .iter()
                .filter(|s| s.session != id && s.until.is_none_or(|until| until >= from))
                .map(|s| (s.session.clone(), s.cwd.clone()))
                .collect()
        };
        let top = std::fs::canonicalize(&repo.top).unwrap_or_else(|_| repo.top.clone());
        let mut ours: HashMap<String, bool> = HashMap::new();
        let mut others = Vec::new();
        for (session, cwd) in spells {
            if others.contains(&session) || others.len() == MAX_SHARED {
                continue;
            }
            let same = match ours.get(&cwd) {
                Some(same) => *same,
                None => {
                    // A folder below this tree can be in one of its own (a
                    // linked worktree inside the checkout): git says.
                    let same = std::fs::canonicalize(&cwd).is_ok_and(|dir| dir.starts_with(&top))
                        && Repo::discover(Path::new(&cwd), deadline)
                            .await
                            .is_ok_and(|other| same_dir(&other.top, &top));
                    ours.insert(cwd, same);
                    same
                }
            };
            if same {
                others.push(session);
            }
        }
        others
    }

    /// The other sessions whose changes a restore to `from` may take away:
    /// those `known` from the turns it goes back over, those at work here
    /// since, and those with a recorded turn here since (from before this
    /// engine started, or another engine's).
    async fn others_since(
        &self,
        repo: &Repo,
        id: &str,
        from: i64,
        known: impl Iterator<Item = String>,
        deadline: Instant,
    ) -> Vec<String> {
        let mut others: Vec<String> = known.collect();
        others.extend(self.others_at_work(repo, id, from, deadline).await);
        // A note beside the restore: it goes on without what cannot be read.
        let records = repo.refs(REF_ROOT, false, deadline).await;
        for record in records.unwrap_or_default() {
            let Some((session, RefKind::Turn(_, false))) = split_ref(&record.name) else {
                continue;
            };
            if record
                .meta
                .as_ref()
                .is_some_and(|m| m.at >= from && same_dir(Path::new(&m.worktree), &repo.top))
            {
                others.push(session.to_owned());
            }
        }
        let mut seen = HashSet::new();
        others.retain(|other| other != id && seen.insert(other.clone()));
        others.truncate(MAX_SHARED);
        others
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
        slot.state.lock().unwrap().no_start = None;
        if !settings.enabled {
            slot.state.lock().unwrap().no_start = Some(OFF.into());
            return;
        }
        let timing = self.timing();
        let Some(cwd) = store.get(id).and_then(|s| s.cwd) else {
            slot.no_start(&Skip::new("the session has no folder"));
            return;
        };
        let _guard = slot.lock.lock().await;
        if now_ms() - at > timing.start_late.as_millis() as i64 {
            slot.no_start(&Skip::new(
                "the turn started while an earlier capture was still running",
            ));
            return;
        }
        let deadline = Instant::now() + settings.timeout;
        let result = async {
            let repo = Repo::discover(Path::new(&cwd), deadline).await?;
            let budget = budget(&settings, deadline);
            let (snapshot, highest) = tokio::try_join!(
                repo.snapshot_tree(
                    &budget,
                    timing.lock_tries,
                    timing.lock_every,
                    Capture {
                        record: true,
                        forget: None,
                    },
                ),
                highest_turn(&repo, id, deadline),
            )?;
            let head = snapshot.head;
            let turn = slot.next_turn(highest);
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
            let start_ref = turn_ref(id, turn, "start");
            repo.save(
                Save {
                    name: &start_ref,
                    tree: &snapshot.tree,
                    meta: &meta.to_json(),
                    untracked: snapshot.record.as_deref(),
                    keep: None,
                    replaces: None,
                },
                deadline,
            )
            .await?;
            Ok::<_, Skip>(ActiveTurn {
                turn,
                cwd: cwd.clone(),
                repo,
                start_ref,
                start_tree: snapshot.tree,
                start_untracked: snapshot.untracked,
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
            Ok(active) => {
                slot.captured();
                let mut state = slot.state.lock().unwrap();
                state.captured_from.get_or_insert(active.started_at);
                state.active = Some(active);
            }
            Err(skip) => slot.no_start(&skip),
        }
    }

    /// Gives what the chat is to be told of the turn ([`Self::tell_soon`]).
    /// `at`: when the turn ended.
    async fn end_turn(
        &self,
        store: &SessionStore,
        conv: &ConversationStore,
        id: &str,
        slot: &Slot,
        at: Option<i64>,
    ) -> Option<Ended> {
        let (active, no_start) = {
            let mut state = slot.state.lock().unwrap();
            (state.active.take(), state.no_start.take())
        };
        let Some(active) = active else {
            if let Some(why) = no_start {
                slot.files_unknown(at, why);
            }
            return None;
        };
        let repo = active.repo.clone();
        let ended = self.capture_end(conv, id, slot, active).await;
        self.sweep_soon(store, repo);
        if ended.is_some() {
            slot.state.lock().unwrap().telling += 1;
        }
        ended
    }

    /// Tell the chat of `id` the files of `ended`, once `before`, the same for
    /// the turn before it, is done.
    fn tell_soon(
        conv: &ConversationStore,
        id: &str,
        slot: &Arc<Slot>,
        ended: Ended,
        before: Option<JoinHandle<()>>,
    ) -> JoinHandle<()> {
        let (conv, id, slot) = (conv.clone(), id.to_owned(), slot.clone());
        tokio::spawn(async move {
            let _telling = Telling(&slot);
            if let Some(before) = before {
                let _ = before.await;
            }
            if let Err(skip) = turn_files::tell(&conv, &id, &ended).await {
                tracing::debug!(reason = %skip, "the files of a turn are not in its chat");
                slot.files_unknown(ended.turn.ended_at, skip.0);
            }
        })
    }

    async fn capture_end(
        &self,
        conv: &ConversationStore,
        id: &str,
        slot: &Slot,
        active: ActiveTurn,
    ) -> Option<Ended> {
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
            slot.files_unknown(active.ended_at, OFF.into());
            drop_start(repo).await;
            return None;
        }
        let taken_at = now_ms();
        let result = async {
            let Snapshot { tree, head, .. } = repo
                .snapshot_tree(
                    &budget(&settings, deadline),
                    timing.lock_tries,
                    timing.lock_every,
                    Capture {
                        record: false,
                        forget: Some(Earlier {
                            untracked: &active.start_untracked,
                            tree: &active.start_tree,
                        }),
                    },
                )
                .await?;
            // What the turn pulled is not its work: compare with its start as
            // the pull alone would have left it.
            let since = Since {
                tree: &active.start_tree,
                head: active.start_head.as_deref(),
                at: active.started_at,
            };
            // At most half of the time left: without it, the turn is still
            // recorded, with the pulled code in it.
            let left = deadline.saturating_duration_since(Instant::now());
            let half = Instant::now() + left / 2;
            let start = &active.start_tree;
            let carried = match upstream::carry(repo, since, head.as_deref(), start, half).await {
                Ok(carried) => upstream::landed(repo, start, carried, &tree, half).await,
                failed => failed,
            };
            let pulled_unknown = carried.is_err();
            let carried = carried.unwrap_or_else(|skip| {
                tracing::debug!(reason = %skip, "pulled code is counted with the turn's");
                Carried {
                    tree: active.start_tree.clone(),
                    ..Carried::default()
                }
            });
            if tree == carried.tree {
                return Ok(None);
            }
            let (files, insertions, deletions) = repo.stats(&carried.tree, &tree, deadline).await?;
            let before = carried.tree.clone();
            let before_tree = (carried.tree != active.start_tree).then_some(carried.tree);
            let shared_with = self
                .others_at_work(repo, id, active.started_at, deadline)
                .await;
            let shared = !shared_with.is_empty();
            let meta = Meta {
                session: id.to_owned(),
                turn: active.turn,
                phase: "end".into(),
                at: now_ms(),
                worktree: repo.top.to_string_lossy().into_owned(),
                head,
                started_at: Some(active.started_at),
                ended_at: active.ended_at,
                start_head: active.start_head.clone(),
                files: Some(files),
                insertions: Some(insertions),
                deletions: Some(deletions),
                anchor_at: anchor(conv, id, active.conv_seq, active.ended_at),
                shared_with,
                before_tree: before_tree.clone(),
                pulled_files: carried.pulled.len() as u64,
                mixed_files: carried.overlaps.len() as u64,
                pulled_unknown,
                restored_tree: None,
            };
            repo.save(
                Save {
                    name: &turn_ref(id, active.turn, "end"),
                    tree: &tree,
                    meta: &meta.to_json(),
                    untracked: None,
                    keep: before_tree.as_deref(),
                    replaces: None,
                },
                deadline,
            )
            .await?;
            Ok::<_, Skip>(Some((before, tree, shared)))
        }
        .await;
        if result.is_ok() {
            slot.captured();
        }
        match result {
            Ok(Some((before, after, shared))) => {
                let _ = prune_repo(
                    repo,
                    id,
                    settings.max_per_session,
                    None,
                    Instant::now() + READ_BUDGET,
                )
                .await;
                Some(Ended {
                    turn: active,
                    before,
                    after,
                    taken_at,
                    shared,
                })
            }
            // Nothing changed: the turn keeps no refs.
            Ok(None) => {
                drop_start(repo).await;
                None
            }
            Err(skip) => {
                slot.skip(Some(active.turn), "end", &skip);
                drop_start(repo).await;
                slot.files_unknown(active.ended_at, skip.0);
                None
            }
        }
    }

    /// Whether the chat of `id` has the files that commands changed from `from`
    /// on, and why not; `None` when that is not known. Runs no git. "Has" means
    /// what a turn's checkpoint sees: not what git ignores, nor what is outside
    /// the folder's repository or in one inside it, nor what a command that
    /// went on in the background wrote between two turns.
    pub fn files_checked(&self, id: &str, from: Option<i64>) -> (Option<bool>, Option<String>) {
        /// A turn is seen a moment after the message it begins with.
        const MOMENT: i64 = 5_000;
        let no = |why: &str| (Some(false), Some(why.to_owned()));
        if !self.settings().enabled {
            return no(OFF);
        }
        let Some(slot) = self.inner.slots.get(id).map(|slot| slot.clone()) else {
            return (None, Some("not known for a chat that does not run".into()));
        };
        let state = slot.state.lock().unwrap();
        if let Some(why) = &state.no_start {
            return no(why);
        }
        if let Some((ended, why)) = &state.files_unknown {
            if from.is_none_or(|from| *ended >= from) {
                return no(why);
            }
        }
        if state.phase != Phase::Idle {
            return no("the turn is not over");
        }
        if state.telling > 0 {
            return no("the files of the last turn are still looked through");
        }
        match (state.captured_from, from) {
            (Some(_), None) => (Some(true), None),
            (Some(first), Some(from)) if first <= from + MOMENT => (Some(true), None),
            _ => (
                None,
                Some("not known for turns before this engine ran".into()),
            ),
        }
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
        let stalled = self.inner.slots.get(id).and_then(|slot| {
            let state = slot.state.lock().unwrap();
            (state.in_a_row >= STALLED_AFTER).then(|| {
                json!({
                    "count": state.in_a_row,
                    "reason": state.skipped.back().map(|s| s.reason.clone()),
                })
            })
        });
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
            "stalled": stalled,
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
        let records = repo.refs(&session_prefix(id), false, deadline).await?;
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
        // Only this turn's refs.
        let prefix = format!("{}/{turn}", session_prefix(id));
        let records = repo.refs(&prefix, true, deadline).await?;
        let (turns, _) = group(id, &records);
        let pair = turns
            .get(&turn)
            .ok_or_else(|| CheckpointError::NotFound(format!("no checkpoint for turn {turn}")))?;
        let (Some(start), Some(end)) = (&pair.start, &pair.end) else {
            return Err(CheckpointError::NotFound(format!(
                "turn {turn} has not finished recording"
            )));
        };
        let (start, end) = (start.readable()?, end.readable()?);
        let before = end
            .meta
            .as_ref()
            .and_then(|meta| meta.before_tree.as_deref());
        let before = before
            .filter(|tree| git::is_hash(tree))
            .unwrap_or(&start.tree);
        let (files, (patch, truncated)) = tokio::try_join!(
            repo.changes(before, &end.tree, true, deadline),
            repo.patch(before, &end.tree, MAX_PATCH_BYTES, deadline),
        )?;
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
        if request.apply && !request.preview_tree.as_deref().is_some_and(git::is_hash) {
            return Err(CheckpointError::BadRequest(
                "applying needs the previewTree of a preview; preview the restore first".into(),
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
        let records = repo.refs(&session_prefix(id), true, deadline).await?;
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
        let target_meta = target.readable()?.meta.clone().unwrap_or_default();
        if !same_dir(Path::new(&target_meta.worktree), &repo.top) {
            return Err(CheckpointError::Conflict(format!(
                "this checkpoint was taken in another work tree ({}); the session now works in {}",
                target_meta.worktree,
                repo.top.display()
            )));
        }
        let target_untracked = repo.untracked(&target, deadline).await?;
        let budget = budget(&settings, deadline);
        let snapshot = repo
            .snapshot_tree(
                &budget,
                timing.lock_tries,
                timing.lock_every,
                Capture {
                    record: true,
                    forget: None,
                },
            )
            .await
            .map_err(|skip| {
                CheckpointError::failed(format!("cannot take the safety snapshot first: {skip}"))
            })?;
        let current = snapshot.tree.clone();
        // Code pulled since the snapshot is not the agent's to take back: go
        // to the snapshot with it on top. Where the two cannot be split, the
        // file stays as it is.
        let since = Since {
            tree: &target.tree,
            head: target_meta.head.as_deref(),
            at: target_meta.started_at.unwrap_or(target_meta.at),
        };
        let carried = upstream::carry(&repo, since, snapshot.head.as_deref(), &current, deadline)
            .await
            .map_err(|skip| {
                CheckpointError::failed(format!("cannot tell pulled code apart: {skip}"))
            })?;
        let goal = carried.tree.as_str();
        let mut plan = plan(
            &repo,
            &current,
            goal,
            (&target.tree, &target_untracked),
            deadline,
        )
        .await?;
        let overlaps = carried.overlaps.iter().cloned();
        plan.skipped
            .extend(overlaps.map(|path| (path, PULLED_OVER)));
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
        // From the snapshot restored to: a turn's start, or an earlier restore.
        let known = turns
            .range(from_turn.unwrap_or(u64::MAX)..)
            .filter_map(|(_, pair)| pair.end.as_ref()?.meta.as_ref())
            .flat_map(|meta| meta.shared_with.iter().cloned());
        let shared = self
            .others_since(&repo, id, target_meta.at, known, deadline)
            .await;
        let head = snapshot.head.clone();
        let mut out = plan.to_json();
        out["sessionId"] = json!(id);
        out["turn"] = json!(from_turn);
        out["undoing"] = json!(request.undo);
        out["outsideChanges"] = json!(outside);
        out["sharedWith"] = json!(shared);
        out["headMoved"] = json!(head != target_meta.head);
        out["pulledFiles"] = json!(carried.pulled.len());
        out["switched"] = json!(carried
            .switched
            .as_ref()
            .map(|(from, to)| json!({"from": from, "to": to})));
        // The confirm token (named for the tree it began as): the snapshot
        // compared, the one to go to and the files the plan deletes.
        let token = repo
            .preview_token(&current, goal, &plan.delete, deadline)
            .await?;
        out["previewTree"] = json!(token);
        out["applied"] = json!(false);
        if !request.apply {
            return Ok(out);
        }
        // Apply only what was previewed: any change to the files since (a
        // file the agent or the user wrote), or to what the plan would
        // delete (ignore rules that could not be read then and can now),
        // needs a fresh look.
        if request.preview_tree.as_deref() != Some(token.as_str()) {
            return Err(CheckpointError::Conflict(
                "the files changed since the preview, or what restoring would delete did; preview the restore again".into(),
            ));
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
            head,
            restored_tree: Some(goal.to_owned()),
            ..Meta::default()
        };
        // It keeps the target's tree too: the target may be pruned, and
        // collected, by another engine while this restore writes from it, and
        // Undo compares with it.
        repo.save(
            Save {
                name: &restore_ref(id, at),
                tree: &current,
                meta: &meta.to_json(),
                untracked: snapshot.record.as_deref(),
                keep: Some(goal),
                replaces: None,
            },
            deadline,
        )
        .await?;
        let undo = at.to_string();
        // Last look before writing: a turn that began meanwhile wins.
        if store.get(id).is_some_and(|s| is_working(s.mode)) {
            return Err(working_conflict());
        }
        let applied = apply(&repo, &plan, goal, &target_untracked, deadline).await;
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
                .ref_names(&session_prefix(id), deadline)
                .await?
                .into_iter()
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
            prune_repo(&repo, id, self.settings().max_per_session, active, deadline).await?
        };
        drop(_guard);
        // A session that is not live keeps no slot behind.
        if store.get(id).is_none() {
            self.close(id);
        }
        Ok(json!({"deleted": deleted}))
    }

    /// Drop every checkpoint of a session being forgotten. When its folder
    /// `cwd` is gone or no longer a work tree (a removed worktree), its refs
    /// are still in the repository the folder belonged to: they are looked
    /// for in each of the repositories `others` are in, whatever work tree of
    /// it that is.
    pub async fn forget(&self, store: &SessionStore, cwd: &Path, id: &str, others: Vec<PathBuf>) {
        let deadline = Instant::now() + SWEEP_BUDGET;
        let remove = async |folder: &Path| {
            if let Err(err) = self.prune_at(store, folder, id, true).await {
                tracing::warn!(?err, session = %id, "a deleted session's checkpoints are left");
            }
        };
        if Repo::discover(cwd, deadline).await.is_ok() {
            return remove(cwd).await;
        }
        let live = store.list().into_iter().filter_map(|s| s.cwd);
        // The nearest folder above it that is left: a worktree inside its
        // repository's main checkout.
        let above = cwd.ancestors().skip(1).find(|dir| dir.is_dir());
        let mut looked = HashSet::new();
        let folders = above
            .map(Path::to_path_buf)
            .into_iter()
            .chain(live.map(PathBuf::from))
            .chain(others)
            .filter(|folder| looked.insert(folder.clone()) && folder.is_dir());
        let mut repositories = HashSet::new();
        for folder in folders {
            if Instant::now() >= deadline {
                break;
            }
            let Ok(repo) = Repo::discover(&folder, deadline).await else {
                continue;
            };
            if repositories.insert(repo.common_dir) {
                remove(&folder).await;
            }
        }
    }

    /// [`Self::sweep`] `repo` in the background, unless it was swept lately.
    fn sweep_soon(&self, store: &SessionStore, repo: Repo) {
        {
            let mut swept = self.inner.swept.lock().unwrap();
            let last = swept.get(&repo.common_dir);
            if last.is_some_and(|last| last.elapsed() < SWEEP_EVERY) {
                return;
            }
            swept.insert(repo.common_dir.clone(), Instant::now());
        }
        let (checkpoints, store) = (self.clone(), store.clone());
        tokio::spawn(async move {
            match checkpoints.sweep(&store, &repo, now_ms()).await {
                Ok(done) => tracing::debug!(?done, repo = %repo.top.display(), "swept checkpoints"),
                Err(skip) => tracing::debug!(reason = %skip, "checkpoint sweep stopped"),
            }
        });
    }

    /// Bring every session's checkpoints in `repo` within the repository's
    /// bounds as of `now` (see [`expired`]), then rewrite those still in the
    /// old format.
    async fn sweep(&self, store: &SessionStore, repo: &Repo, now: i64) -> Result<Swept, Skip> {
        let deadline = Instant::now() + SWEEP_BUDGET;
        let stored = repo.stored(deadline).await?;
        let live = |id: &str| {
            store
                .get(id)
                .is_some_and(|s| s.mode != SessionMode::Stopped)
        };
        let cap = MAX_PER_REPOSITORY.max(self.settings().max_per_session);
        let mut doomed = expired(&stored, live, cap, now);
        // Not under a capture or a restore: a session busy with one keeps
        // its checkpoints until the next sweep, and none starts meanwhile.
        let slots: BTreeMap<&str, Arc<Slot>> = doomed
            .iter()
            .filter_map(|one| split_ref(&one.name))
            .filter_map(|(id, _)| Some((id, self.inner.slots.get(id)?.value().clone())))
            .collect();
        let mut held = Vec::new();
        let mut busy = HashSet::new();
        for (id, slot) in &slots {
            match slot.lock.try_lock() {
                Ok(guard) => held.push(guard),
                Err(_) => drop(busy.insert(*id)),
            }
        }
        doomed.retain(|one| split_ref(&one.name).is_some_and(|(id, _)| !busy.contains(id)));
        let mut done = Swept::default();
        // Each write has time of its own: a git stopped while it writes a ref
        // leaves its lock files behind.
        let write_by = || Instant::now() + READ_BUDGET;
        for batch in doomed.chunks(SWEEP_BATCH) {
            match repo.delete_stored(batch, write_by()).await {
                Ok(()) => done.deleted += batch.len(),
                // One changed since it was read: another engine is at it.
                Err(skip) => tracing::debug!(reason = %skip, "checkpoints not deleted"),
            }
        }
        drop(held);
        let gone: HashSet<&str> = doomed.iter().map(|one| one.name.as_str()).collect();
        let settled = now - CONVERT_AFTER.as_millis() as i64;
        for old in &stored {
            if !old.commit || old.at.is_none_or(|at| at > settled) || gone.contains(&*old.name) {
                continue;
            }
            if Instant::now() >= deadline {
                return Err(Skip::new("old checkpoints are left to rewrite"));
            }
            match repo.convert(old, write_by()).await {
                Ok(()) => done.converted += 1,
                Err(skip) => {
                    tracing::debug!(name = old.name, reason = %skip, "old checkpoint kept as it is")
                }
            }
        }
        Ok(done)
    }
}

/// What a sweep did, in refs.
#[derive(Debug, Default, PartialEq)]
struct Swept {
    deleted: usize,
    converted: usize,
}

/// The refs a repository no longer keeps: every checkpoint (a turn's start
/// and end, or a restore snapshot) older than [`MAX_AGE`], then the oldest
/// ones until `cap` are left. Never taken: the newest [`RECENT_KEPT`] turns
/// and the restore snapshots of a session in use (`live`, or with a checkpoint
/// newer than [`IN_USE_FOR`]), and a checkpoint whose age cannot be read,
/// which a newer version may have written.
fn expired(stored: &[Stored], live: impl Fn(&str) -> bool, cap: usize, now: i64) -> Vec<&Stored> {
    #[derive(Default)]
    struct Session<'a> {
        turns: BTreeMap<u64, Vec<&'a Stored>>,
        restores: Vec<&'a Stored>,
    }
    let mut sessions: BTreeMap<&str, Session> = BTreeMap::new();
    for one in stored {
        let Some((id, kind)) = split_ref(&one.name) else {
            continue;
        };
        let session = sessions.entry(id).or_default();
        match kind {
            RefKind::Turn(turn, _) => session.turns.entry(turn).or_default().push(one),
            RefKind::Restore(_) => session.restores.push(one),
        }
    }
    let older = |at: i64, than: Duration| now.saturating_sub(at) > than.as_millis() as i64;
    let mut kept = 0;
    // (when, refs)
    let mut spare: Vec<(i64, Vec<&Stored>)> = Vec::new();
    for (id, session) in sessions {
        let mut all = session.turns.values().flatten().chain(&session.restores);
        let in_use = live(id) || all.any(|r| r.at.is_some_and(|at| !older(at, IN_USE_FOR)));
        let turns = session.turns.into_values().rev().enumerate();
        let restores = session.restores.into_iter().map(|one| (0, vec![one]));
        for (nth, refs) in turns.chain(restores) {
            let ages: Option<Vec<i64>> = refs.iter().map(|one| one.at).collect();
            match ages.and_then(|ages| ages.into_iter().max()) {
                Some(at) if !(in_use && nth < RECENT_KEPT) => spare.push((at, refs)),
                _ => kept += 1,
            }
        }
    }
    spare.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let room = cap.saturating_sub(kept);
    spare
        .into_iter()
        .enumerate()
        .filter(|(nth, (at, _))| *nth >= room || older(*at, MAX_AGE))
        .flat_map(|(_, (_, refs))| refs)
        .collect()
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
/// provider's own clock: where a client anchors the turn. A message sent
/// after the turn ended is the next turn's, and so is what follows it.
fn anchor(
    conv: &ConversationStore,
    id: &str,
    since: Option<u64>,
    ended: Option<i64>,
) -> Option<i64> {
    let window = conv.snapshot_window(id, since, None, Some(400))?;
    let mut last = None;
    for item in window.items.iter() {
        let Ok(value) = serde_json::to_value(item) else {
            continue;
        };
        let kind = value["kind"].as_str().unwrap_or("");
        if !matches!(
            kind,
            "user_message" | "assistant_text" | "tool_use" | "tool_result" | "command_output"
        ) {
            continue;
        }
        let Some(at) = value["timestamp"].as_str().and_then(|stamp| {
            time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339).ok()
        }) else {
            continue;
        };
        let at = (at.unix_timestamp_nanos() / 1_000_000) as i64;
        if kind == "user_message" && last.is_some() && ended.is_some_and(|ended| at > ended) {
            break;
        }
        last = Some(at);
    }
    last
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

/// The session a checkpoint ref belongs to, and which of its refs it is.
fn split_ref(name: &str) -> Option<(&str, RefKind)> {
    let id = name.strip_prefix(REF_ROOT)?.strip_prefix('/')?;
    let id = id.split_once('/')?.0;
    Some((id, parse_ref(id, name)?))
}

/// The highest turn number the session's refs name, 0 for none.
async fn highest_turn(repo: &Repo, id: &str, deadline: Instant) -> Result<u64, Skip> {
    let names = repo.ref_names(&session_prefix(id), deadline).await?;
    let turns = names.iter().filter_map(|name| match parse_ref(id, name)? {
        RefKind::Turn(turn, _) => Some(turn),
        RefKind::Restore(_) => None,
    });
    Ok(turns.max().unwrap_or(0))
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
        "pulledFiles": end.as_ref().map_or(0, |e| e.pulled_files),
        "mixedFiles": end.as_ref().map_or(0, |e| e.mixed_files),
        "pulledUnknown": end.as_ref().is_some_and(|e| e.pulled_unknown),
        "sharedWith": end.as_ref().map(|e| e.shared_with.clone()).unwrap_or_default(),
        "complete": complete,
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
    let mut turns: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    let mut restores: BTreeMap<i64, String> = BTreeMap::new();
    for name in repo.ref_names(&session_prefix(id), deadline).await? {
        match parse_ref(id, &name) {
            Some(RefKind::Turn(turn, _)) => turns.entry(turn).or_default().push(name),
            Some(RefKind::Restore(at)) => {
                restores.insert(at, name);
            }
            None => {}
        }
    }
    let mut doomed = Vec::new();
    let mut kept = 0usize;
    for (turn, names) in turns.into_iter().rev() {
        if Some(turn) == active {
            continue;
        }
        // Its start and its end.
        let complete = names.len() == 2;
        if complete && kept < keep_turns.max(1) {
            kept += 1;
            continue;
        }
        doomed.extend(names);
    }
    doomed.extend(restores.into_values().rev().skip(MAX_RESTORE_SNAPSHOTS));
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

/// Why an entry is left alone.
const IGNORED_BEFORE: &str = "it was already there, ignored by git, when the snapshot was taken";
const FOLDER_IN_THE_WAY: &str = "a folder is in the way";
const CASE_IN_THE_WAY: &str = "a file whose name differs only in letter case is in the way";
const IGNORED_IN_THE_WAY: &str = "an ignored file is in the way";
const IGNORED_BY_ITS_RULES: &str =
    "the snapshot's ignore rules cover it, so it may have been there, ignored, when the snapshot was taken";
const PULLED_OVER: &str =
    "code pulled since then changed it too, and the two cannot be told apart, so it stays as it is now";
const IGNORE_UNCHECKED: &str =
    "the snapshot's ignore rules could not be read to confirm it was not there, ignored, when the snapshot was taken";

/// Deletions held back for a target whose record overflowed (it names no
/// ignored paths): those the rules in force when it was taken cover, or all of
/// them when those rules cannot be read.
enum Held {
    Ignored(HashSet<Vec<u8>>),
    All,
}

impl Held {
    fn reason(&self, path: &[u8]) -> Option<&'static str> {
        match self {
            Self::Ignored(paths) => paths.contains(path).then_some(IGNORED_BY_ITS_RULES),
            Self::All => Some(IGNORE_UNCHECKED),
        }
    }
}

/// Compare the current snapshot with the target and sort every difference
/// into restore / delete / recreate, or skipped with a reason. `before` is the
/// snapshot itself (its tree, without what was pulled since) and its record: a
/// file ignored then is never deleted.
async fn plan(
    repo: &Repo,
    current: &str,
    target: &str,
    before: (&str, &Untracked),
    deadline: Instant,
) -> Result<Plan, Skip> {
    let (snapshot, untracked) = before;
    let entries = repo.raw(current, target, deadline).await?;
    // A record too long to keep names nothing: ask the ignore rules in
    // force when the target was taken (its tree's and what its record kept)
    // about every file the restore would delete.
    let held = if untracked.overflow() {
        let deleting: Vec<Vec<u8>> = entries
            .iter()
            .filter(|entry| entry.status == b'D' && !entry.is_gitlink())
            .map(|entry| entry.path.clone())
            .collect();
        match repo
            .ignored_by(snapshot, untracked.rules(), &deleting, deadline)
            .await
        {
            Ok(ignored) => Held::Ignored(ignored),
            Err(_) => Held::All,
        }
    } else {
        Held::Ignored(HashSet::new())
    };
    let top = repo.top.clone();
    let untracked = untracked.clone();
    tokio::task::spawn_blocking(move || classify(&top, entries, &untracked, &held))
        .await
        .map_err(|e| Skip::new(format!("could not plan the restore: {e}")))
}

fn classify(top: &Path, entries: Vec<RawEntry>, untracked: &Untracked, held: &Held) -> Plan {
    let mut plan = Plan::default();
    let mut rest = Vec::new();
    // The deletions first: what they clear makes way for the rest.
    for entry in entries {
        if entry.is_gitlink() {
            plan.skipped.push((entry.path, "a submodule"));
            continue;
        }
        if entry.status != b'D' {
            rest.push(entry);
            continue;
        }
        let full = match safe_path(top, &entry.path) {
            Ok(full) => full,
            Err(reason) => {
                plan.skipped.push((entry.path, reason));
                continue;
            }
        };
        if untracked.was_ignored(&entry.path) {
            plan.skipped.push((entry.path, IGNORED_BEFORE));
        } else if let Some(reason) = held.reason(&entry.path) {
            plan.skipped.push((entry.path, reason));
        } else if std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_dir()) {
            plan.skipped.push((entry.path, FOLDER_IN_THE_WAY));
        } else {
            plan.delete.push(entry.path);
        }
    }
    // A file the target has goes where the deletions clear the way: a
    // folder holding only files that go (`x/y.txt` back to a file `x`), a
    // file that goes where the target has a folder (`x` back to `x/y.txt`),
    // or a name that differs only in case on a case-insensitive file system.
    let deleting: HashSet<&[u8]> = plan.delete.iter().map(Vec::as_slice).collect();
    let mut restore = Vec::new();
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for entry in rest {
        let full = match safe_path_past(top, &entry.path, Some(&deleting)) {
            Ok(full) => full,
            Err(reason) => {
                skipped.push((entry.path, reason));
                continue;
            }
        };
        let on_disk = std::fs::symlink_metadata(&full).ok();
        match entry.status {
            b'A' => added.push((entry.path, on_disk)),
            _ if on_disk.as_ref().is_some_and(|m| m.is_dir()) => {
                skipped.push((entry.path, FOLDER_IN_THE_WAY))
            }
            _ => restore.push(entry.path),
        }
    }
    let mut recreate = Vec::new();
    let mut skipped = Vec::new();
    for (path, on_disk) in added {
        let Some(meta) = on_disk else {
            recreate.push(path);
            continue;
        };
        match spelled_on_disk(top, &path) {
            Some(actual) if actual != path => {
                if clears(top, &actual, &deleting) {
                    recreate.push(path);
                } else {
                    skipped.push((path, CASE_IN_THE_WAY));
                }
            }
            _ if meta.is_dir() => {
                if clears(top, &path, &deleting) {
                    recreate.push(path);
                } else {
                    skipped.push((path, FOLDER_IN_THE_WAY));
                }
            }
            _ => skipped.push((path, IGNORED_IN_THE_WAY)),
        }
    }
    plan.restore = restore;
    plan.recreate = recreate;
    plan.skipped.extend(skipped);
    plan
}

/// Whether deleting `deleting` removes everything at `rel` (a file, or a
/// folder and all it holds; at most a few thousand entries are looked at).
fn clears(top: &Path, rel: &[u8], deleting: &HashSet<&[u8]>) -> bool {
    fn walk(top: &Path, rel: &[u8], deleting: &HashSet<&[u8]>, budget: &mut usize) -> bool {
        let Some(full) = git::rel_path(rel).map(|r| top.join(r)) else {
            return false;
        };
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            return true;
        };
        if !meta.is_dir() {
            return deleting.contains(rel);
        }
        let Ok(entries) = std::fs::read_dir(&full) else {
            return false;
        };
        for entry in entries {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let Ok(entry) = entry else { return false };
            let Some(name) = name_bytes(&entry.file_name()) else {
                return false;
            };
            let mut child = rel.to_vec();
            child.push(b'/');
            child.extend_from_slice(&name);
            if !walk(top, &child, deleting, budget) {
                return false;
            }
        }
        true
    }
    let mut budget = 5_000;
    walk(top, rel, deleting, &mut budget)
}

/// `rel` as the file system spells it: each component matched exactly, or
/// else by letter case alone. `None` when nothing there matches.
fn spelled_on_disk(top: &Path, rel: &[u8]) -> Option<Vec<u8>> {
    let mut dir = top.to_path_buf();
    let mut out: Vec<u8> = Vec::with_capacity(rel.len());
    for part in rel.split(|b| *b == b'/') {
        let mut exact = None;
        let mut folded = None;
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let Some(name) = name_bytes(&entry.file_name()) else {
                continue;
            };
            if name == part {
                exact = Some(name);
                break;
            }
            if folded.is_none() && same_but_case(&name, part) {
                folded = Some(name);
            }
        }
        let name = exact.or(folded)?;
        dir = dir.join(git::rel_path(&name)?);
        if !out.is_empty() {
            out.push(b'/');
        }
        out.extend_from_slice(&name);
    }
    Some(out)
}

fn same_but_case(a: &[u8], b: &[u8]) -> bool {
    match (std::str::from_utf8(a), std::str::from_utf8(b)) {
        (Ok(a), Ok(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => a.eq_ignore_ascii_case(b),
    }
}

fn name_bytes(name: &std::ffi::OsStr) -> Option<Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(name.as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        name.to_str().map(|s| s.as_bytes().to_vec())
    }
}

/// `top/rel` if writing or deleting it can only affect that entry inside the
/// work tree: no empty, `.`, `..` or `.git` component, and no existing
/// parent that is a symbolic link, a file, or a nested repository.
fn safe_path(top: &Path, rel: &[u8]) -> Result<PathBuf, &'static str> {
    safe_path_past(top, rel, None)
}

/// [`safe_path`], where a parent that is a file or a link about to be
/// deleted (in `deleting`) counts as already gone. A plan only: the writes
/// re-check with [`safe_path`] once the deletions are done.
fn safe_path_past(
    top: &Path,
    rel: &[u8],
    deleting: Option<&HashSet<&[u8]>>,
) -> Result<PathBuf, &'static str> {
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
    let mut prefix_len = 0usize;
    for part in &parts[..parts.len() - 1] {
        dir =
            dir.join(git::rel_path(part).ok_or("the file name cannot be written on this system")?);
        prefix_len += part.len() + usize::from(prefix_len > 0);
        let goes = deleting.is_some_and(|set| set.contains(&rel[..prefix_len]));
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if goes && !meta.is_dir() => break,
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
/// restore or recreate, re-checked against what the deletions cleared,
/// written from `target` through a temporary index. Returns entries skipped
/// at the last moment.
async fn apply(
    repo: &Repo,
    plan: &Plan,
    target: &str,
    untracked: &Untracked,
    deadline: Instant,
) -> Result<Vec<(Vec<u8>, &'static str)>, Skip> {
    let top = repo.top.clone();
    let delete = plan.delete.clone();
    let restore = plan.restore.clone();
    let recreate = plan.recreate.clone();
    let untracked = untracked.clone();
    let (writes, late) = tokio::task::spawn_blocking(move || {
        clear_and_check(&top, &delete, &restore, &recreate, &untracked)
    })
    .await
    .map_err(|e| Skip::new(format!("could not restore: {e}")))??;
    repo.checkout(target, &writes, deadline).await?;
    Ok(late)
}

type Late = Vec<(Vec<u8>, &'static str)>;

fn clear_and_check(
    top: &Path,
    delete: &[Vec<u8>],
    restore: &[Vec<u8>],
    recreate: &[Vec<u8>],
    untracked: &Untracked,
) -> Result<(Vec<Vec<u8>>, Late), Skip> {
    let mut late = Vec::new();
    for path in delete {
        let full = match safe_path(top, path) {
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
                remove_emptied_parents(top, path, untracked);
            }
            Ok(_) => late.push((path.clone(), FOLDER_IN_THE_WAY)),
            Err(_) => {}
        }
    }
    let mut writes = Vec::new();
    let wanted = restore
        .iter()
        .map(|path| (path, false))
        .chain(recreate.iter().map(|path| (path, true)));
    for (path, fresh) in wanted {
        let full = match safe_path(top, path) {
            Ok(full) => full,
            Err(reason) => {
                late.push((path.clone(), reason));
                continue;
            }
        };
        // `checkout-index -f` replaces whatever is there, a folder included:
        // only a file of the same name may be.
        match std::fs::symlink_metadata(&full) {
            Err(_) => writes.push(path.clone()),
            Ok(meta) if !fresh && meta.is_dir() => late.push((path.clone(), FOLDER_IN_THE_WAY)),
            Ok(_) if !fresh => writes.push(path.clone()),
            // Something is where a file the target has is to be recreated.
            Ok(_) if spelled_on_disk(top, path).is_some_and(|actual| actual != *path) => {
                late.push((path.clone(), CASE_IN_THE_WAY))
            }
            Ok(meta) if meta.is_dir() => late.push((path.clone(), FOLDER_IN_THE_WAY)),
            Ok(_) => late.push((path.clone(), IGNORED_IN_THE_WAY)),
        }
    }
    Ok((writes, late))
}

/// After deleting `rel`, remove the folders above it that are now empty,
/// up to the work tree, but not one that was already empty (and untracked)
/// when the target snapshot was taken. A record that overflowed cannot say
/// which were, so every folder stays.
fn remove_emptied_parents(top: &Path, rel: &[u8], untracked: &Untracked) {
    if untracked.overflow() {
        return;
    }
    let mut end = rel.len();
    while let Some(slash) = rel[..end].iter().rposition(|b| *b == b'/') {
        let dir = &rel[..slash];
        if untracked.was_empty(dir) {
            return;
        }
        let Some(full) = git::rel_path(dir).map(|d| top.join(d)) else {
            return;
        };
        if std::fs::remove_dir(&full).is_err() {
            return;
        }
        end = slash;
    }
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
                Ok(update) => checkpoints.observe(&store, &conv, &update.state),
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "turn checkpoints lagged; re-reading modes");
                    for state in store.list() {
                        checkpoints.observe(&store, &conv, &state);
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
    let mut told = None;
    let mut ended_at = None;
    loop {
        let phase = slot.phase();
        let next = if phase == Phase::Settling {
            tokio::select! {
                obs = rx.recv() => obs,
                _ = tokio::time::sleep_until(quiet.min(hard)) => {
                    if let Some(ended) = checkpoints.end_turn(&store, &conv, &id, &slot, ended_at).await {
                        told = Some(Checkpoints::tell_soon(&conv, &id, &slot, ended, told.take()));
                    }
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
            Obs::Mode {
                active: true,
                at,
                message,
            } => match phase {
                Phase::Idle => {
                    slot.set_phase(Phase::Active);
                    checkpoints.start_turn(&store, &conv, &id, &slot, at).await;
                }
                Phase::Settling if message => {
                    let ended = checkpoints
                        .end_turn(&store, &conv, &id, &slot, ended_at)
                        .await;
                    slot.set_phase(Phase::Active);
                    checkpoints.start_turn(&store, &conv, &id, &slot, at).await;
                    // It can take a while, and the agent works already.
                    if let Some(ended) = ended {
                        told = Some(Checkpoints::tell_soon(
                            &conv,
                            &id,
                            &slot,
                            ended,
                            told.take(),
                        ));
                    }
                }
                Phase::Settling => {
                    if let Some(turn) = slot.state.lock().unwrap().active.as_mut() {
                        turn.ended_at = None;
                    }
                    slot.set_phase(Phase::Active);
                }
                Phase::Active => {}
            },
            Obs::Mode {
                active: false, at, ..
            } => {
                if phase == Phase::Active {
                    ended_at = Some(at);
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

/// The temporary-repository fixture, for the route tests.
#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) use super::tests::Fixture;
    /// Every checkpoint ref in the fixture's repository.
    pub(crate) fn refs_of(fx: &Fixture) -> Vec<String> {
        fx.refs()
    }
}
