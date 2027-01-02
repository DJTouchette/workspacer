//! The background transcript tailer: incremental reads of each live session's
//! JSONL transcript into the conversation log.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;

use crate::session::background_tasks;
use crate::session::state::{Plan, SessionState, Transport};
use crate::session::transcript::path_is_allowed;
use crate::session::{SessionMode, SessionStore};

use super::claude_file::{ClaudeFile, StillThere};
use super::file::{for_each_line, record_id, Gain, Joining};
use super::follow::ReadsAlong;
use super::import::History;
use super::rows::{plan_from_row, ApiErrorMarking};
use super::tasks::TaskFold;
use super::ConversationStore;

const TAIL_INTERVAL: Duration = Duration::from_millis(400);
pub(super) const MAX_TAIL_READ_BYTES: u64 = 256 * 1024;
const TAIL_CONCURRENCY: usize = 8;
/// How long a pass may spend reading on for sessions that are behind (see
/// [`tail_catching_up`]), shared by every session in the pass. Under the tick
/// interval, so a pass with any number of sessions behind still ends close to
/// when the next one is due.
const CATCH_UP_BUDGET: Duration = Duration::from_millis(250);
const CHILD_SCAN_INTERVAL: Duration = Duration::from_secs(2);
/// Keep draining a stopped session's transcript briefly — the final
/// assistant message can flush to disk after the Stop/SessionEnd hook fires.
pub(super) const STOPPED_DRAIN_SECS: i64 = 30;
// A disappearing/unreadable file must not retain a stopped backlog forever.
// Allow bounded catch-up longer than the ordinary final-output drain, then
// release the in-memory copy (the durable transcript remains the source).
pub(super) const STOPPED_MAX_DRAIN_SECS: i64 = 300;

/// Whether a tail pass could still read, broadcast or forget anything for
/// this session: a stopped one past its drain window matters only while it
/// still holds a log.
pub(super) fn needs_tail_pass(
    state: &SessionState,
    now: time::OffsetDateTime,
    has_log: impl FnOnce() -> bool,
) -> bool {
    state.mode != SessionMode::Stopped
        || (now - state.updated_at).whole_seconds() <= STOPPED_DRAIN_SECS
        || has_log()
}

pub(super) fn stopped_drain_finished(age_secs: i64, backlog: bool) -> bool {
    age_secs > STOPPED_DRAIN_SECS && (!backlog || age_secs > STOPPED_MAX_DRAIN_SECS)
}

/// Spawn the background tail loop: every tick, read whatever new bytes each
/// live session's transcript has gained and broadcast the parsed items.
pub fn spawn_tailer(sessions: SessionStore, conv: ConversationStore) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TAIL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Which of the sessions behind starts the pass: moved on every pass,
        // so the same ones are not always last to their slots and budget.
        let mut rotation = 0usize;
        loop {
            interval.tick().await;
            let started = std::time::Instant::now();
            // One pass per session, with bounded file reads. Independent
            // sessions can advance while another awaits slow filesystem I/O;
            // never overlap two passes for the same session.
            // Hydrated history can hold a hundred stopped rows. One past its
            // drain window with no log has nothing left to tail or forget, so
            // skip it before cloning it or touching the filesystem.
            let now = time::OffsetDateTime::now_utc();
            let targets = sessions.list_where(|state| {
                needs_tail_pass(state, now, || conv.logs.contains_key(&state.session_id))
            });
            if !conv.searches.is_empty() {
                let ids: std::collections::HashSet<&str> =
                    targets.iter().map(|t| t.session_id.as_str()).collect();
                conv.searches.retain(|id, _| ids.contains(id.as_str()));
            }
            if !conv.tails.is_empty() || !conv.children_scanned.is_empty() {
                let ids: std::collections::HashSet<&str> =
                    targets.iter().map(|t| t.session_id.as_str()).collect();
                conv.tails.retain(|id, _| ids.contains(id.as_str()));
                conv.children_scanned
                    .retain(|id, _| ids.contains(id.as_str()));
            }
            tail_pass(
                &sessions,
                &conv,
                targets,
                started + CATCH_UP_BUDGET,
                rotation,
            )
            .await;
            rotation = rotation.wrapping_add(1);
            conv.end_what_rests(&sessions);
            if started.elapsed() > TAIL_INTERVAL {
                tracing::warn!(
                    duration_ms = started.elapsed().as_millis(),
                    "transcript tail pass exceeded interval"
                );
            }
        }
    });
}

/// One tail pass over `targets`, at most [`TAIL_CONCURRENCY`] at once.
///
/// Every session gets its bounded read; a session still behind after it
/// reads on only until `deadline`, which the whole pass shares, so the
/// pass's catch-up costs at most that much however many sessions are behind.
/// Sessions that are not behind go first: their reads are what live readers
/// wait on, and a catch-up must not hold a slot ahead of them. The sessions
/// behind start at `rotation` (see [`order_for_pass`]).
pub(super) async fn tail_pass(
    sessions: &SessionStore,
    conv: &ConversationStore,
    mut targets: Vec<SessionState>,
    deadline: std::time::Instant,
    rotation: usize,
) {
    order_for_pass(conv, &mut targets, rotation);
    futures::stream::iter(targets)
        .for_each_concurrent(TAIL_CONCURRENCY, |state| {
            tail_session(sessions, conv, state, deadline)
        })
        .await;
}

/// Sessions that are not behind first, in the store's order; then those
/// behind, in the store's order rotated by `rotation`, so that across passes
/// each of them is first in turn rather than the same ones always last.
///
/// A session whose transcript this tailer reads but has no log yet is behind:
/// its first read starts at byte 0, and a large transcript is many reads.
pub(super) fn order_for_pass(
    conv: &ConversationStore,
    targets: &mut [SessionState],
    rotation: usize,
) {
    let behind = |state: &SessionState| match conv.tails.get(&state.session_id) {
        Some(tail) => tail.behind,
        // A stream session's log is its driver's; this tailer never reads
        // its main transcript.
        None => state.transport != Transport::Stream,
    };
    // One lookup per session: the sort compares each one many times.
    targets.sort_by_cached_key(|state| behind(state));
    let first_behind = targets.partition_point(|state| !behind(state));
    let behind = &mut targets[first_behind..];
    if !behind.is_empty() {
        let len = behind.len();
        behind.rotate_left(rotation % len);
    }
}

/// The least time between two looks through every project folder for one
/// session's transcript, and the most while the session does nothing.
const SEARCH_MIN: Duration = Duration::from_secs(2);
const SEARCH_MAX: Duration = Duration::from_secs(30);

/// The last look through every project folder for a transcript not found yet.
pub(super) struct Search {
    at: std::time::Instant,
    /// Doubles with every look that finds an unchanged session still without.
    wait: Duration,
    /// The session's `updated_at` then: one that did something since may have
    /// written its first line, so it is not left to the longer waits.
    updated: time::OffsetDateTime,
}

impl Search {
    pub(super) fn first(state: &SessionState, now: std::time::Instant) -> Self {
        Self {
            at: now,
            wait: SEARCH_MIN,
            updated: state.updated_at,
        }
    }

    pub(super) fn due(&self, state: &SessionState, now: std::time::Instant) -> bool {
        let wait = if state.updated_at == self.updated {
            self.wait
        } else {
            SEARCH_MIN
        };
        now.duration_since(self.at) >= wait
    }

    /// The one to keep after another look found nothing.
    pub(super) fn again(&self, state: &SessionState, now: std::time::Instant) -> Self {
        let mut next = Self::first(state, now);
        if state.updated_at == self.updated {
            next.wait = (self.wait * 2).min(SEARCH_MAX);
        }
        next
    }
}

/// The session's transcript. Where the cwd predicts it, every pass; through
/// every project folder (hundreds of them, for a file a chat with no message
/// yet does not have) only as often as [`Search`] allows.
async fn find_transcript(conv: &ConversationStore, state: &SessionState) -> Option<String> {
    let id = &state.session_id;
    let now = std::time::Instant::now();
    let everywhere = conv
        .searches
        .get(id)
        .is_none_or(|search| search.due(state, now));
    let found = crate::session::claude_subagents::discover_parent_within(state, everywhere).await;
    if found.is_some() {
        conv.searches.remove(id);
    } else if everywhere {
        let next = match conv.searches.get(id) {
            Some(search) => search.again(state, now),
            None => Search::first(state, now),
        };
        conv.searches.insert(id.clone(), next);
    }
    found
}

/// One session's share of a tail pass (see [`tail_pass`]).
async fn tail_session(
    sessions: &SessionStore,
    conv: &ConversationStore,
    mut state: SessionState,
    deadline: std::time::Instant,
) {
    let Some(path) = (if state.transcript_path.is_some() {
        state.transcript_path.clone()
    } else {
        find_transcript(conv, &state).await
    }) else {
        return;
    };
    if state.mode == SessionMode::Stopped {
        let age = time::OffsetDateTime::now_utc() - state.updated_at;
        if age.whole_seconds() > STOPPED_DRAIN_SECS {
            // Past the drain window the session is done, and its log goes:
            // its chat is saved, and the delta stream is finished.
            // Idempotent.
            // Bounded reads may still be draining a resumed large
            // transcript; don't discard its unread final chunks.
            let backlog = conv
                .tails
                .get(&state.session_id)
                .is_some_and(|tail| tail.behind);
            if stopped_drain_finished(age.whole_seconds(), backlog) {
                conv.forget(&state.session_id);
                return;
            }
        }
    }
    // Stream driver owns the parent conversation. Artifact discovery
    // must not replay it over the live driver log.
    if state.transport == Transport::Stream {
        conv.tails.remove(&state.session_id);
    } else {
        if let Err(err) = tail_catching_up(sessions, conv, &state.session_id, &path, deadline).await
        {
            tracing::debug!(?err, session = %state.session_id, "transcript tail failed");
        }
    }
    // A child's own transcript is read for its card here and for the session's
    // spend in `session::usage`; nothing of it enters the parent's log.
    let scan_children = conv
        .children_scanned
        .get(&state.session_id)
        .is_none_or(|at| at.elapsed() >= CHILD_SCAN_INTERVAL);
    if !scan_children {
        return;
    }
    if state.provider.is_claude() {
        // `state` is this pass's own copy: nothing below reads its
        // transcript path, and the enrich reads only its id, epoch
        // and children — so no second clone of the whole session.
        state.transcript_path = Some(path.clone());
        let children = crate::session::claude_subagents::artifacts(&state).await;
        sessions.enrich_claude_artifacts(&state, &path, children);
    }
    conv.children_scanned
        .insert(state.session_id, std::time::Instant::now());
}

/// Somebody opens the session `state`. At rest it has no tail passes, so what
/// Claude wrote of its children since it was last looked at (the engine was
/// killed, or did not know them) is listed now, once, behind the reader's back.
pub(crate) fn list_children(
    sessions: &SessionStore,
    conv: &ConversationStore,
    state: SessionState,
) {
    if state.mode != SessionMode::Stopped || !state.provider.is_claude() {
        return;
    }
    let Some(path) = state.transcript_path.clone() else {
        return;
    };
    let id = state.session_id.clone();
    let stamp = std::fs::metadata(&path).and_then(|meta| Ok((meta.len(), meta.modified()?)));
    // One that cannot be read now may be later, or went on elsewhere.
    let Ok(stamp) = stamp else { return };
    if conv.children_listed.insert(id, stamp) == Some(stamp) {
        return;
    }
    let sessions = sessions.clone();
    let root = state.config_root.as_deref().map(str::trim);
    if let Some(root) = root.filter(|root| !root.is_empty()) {
        // Who registered it may have been an earlier engine.
        crate::session::transcript::allow_root(Path::new(root).join("projects"));
    }
    tokio::spawn(async move {
        let children = crate::session::claude_subagents::artifacts(&state).await;
        sessions.enrich_claude_artifacts(&state, &path, children);
    });
}

/// One tail pass for a session, continued while it is behind.
///
/// Each read stays bounded ([`MAX_TAIL_READ_BYTES`]), but a session that is
/// more than one read behind (a resumed PTY session's whole transcript, read
/// from its first byte) is read again at once instead of a tick later: at one
/// bounded read per tick a 20 MB transcript took half a minute to catch up,
/// and `/conversation` served its oldest part meanwhile. The reads are still
/// from the top and in order, because the plan, task and background-task
/// folds are built from every row; only the waiting between them goes.
/// The first read always happens; reading on stops at `deadline`, the pass's
/// shared catch-up budget, so the others still run and the next tick carries
/// on where this one stopped.
pub(super) async fn tail_catching_up(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: &str,
    deadline: std::time::Instant,
) -> std::io::Result<()> {
    let behind = || conv.tails.get(session_id).is_some_and(|tail| tail.behind);
    loop {
        // The disk does not keep up: the file waits, its rows would be lost.
        if behind() && !conv.has_room(session_id) {
            return Ok(());
        }
        let more = tail_one(store, conv, session_id, path).await?;
        if !more || std::time::Instant::now() >= deadline {
            return Ok(());
        }
        // Let the other sessions' passes and the runtime's other work in.
        tokio::task::yield_now().await;
    }
}

/// Where the tailer is in a session's transcript. That is read from its first
/// line, whatever the chat holds of it: tasks, plan and background shells are
/// built from every row.
pub(super) struct Tail {
    path: PathBuf,
    /// The session's other transcripts that it is past, and how long each was
    /// then.
    past: Vec<(PathBuf, u64)>,
    /// Another session's transcript, whose words went from the chat.
    left: Option<PathBuf>,
    /// Everything before this byte was read, up to the end of a line.
    pub(super) offset: u64,
    /// How long the file was then.
    seen: u64,
    /// There is more to read.
    pub(super) behind: bool,
    /// The chat began with this transcript.
    fresh: bool,
    marking: ApiErrorMarking,
    joining: Joining,
    reading: ReadsAlong,
    /// Read anew once it was up to its end.
    there: StillThere,
    /// Folded TaskCreate/TaskUpdate state — the task-tool counterpart of the
    /// TodoWrite plan, carried across batches because task edits are
    /// incremental (unlike TodoWrite's full rewrites).
    tasks: TaskFold,
}

/// A background shell's events, as [`background_tasks`] takes them.
type TaskRow = (i64, String, Vec<background_tasks::TaskEvent>);

/// What one read of a transcript brought.
#[derive(Default)]
struct Batch {
    gains: Vec<Gain>,
    /// The latest plan in it (last-write-wins across the batch), and whether
    /// the chat has it already.
    plan: Option<(Plan, bool)>,
    /// PTY sessions have no `task_*` frames: their background shells come
    /// from the transcript's launch results and task notifications.
    task_rows: Vec<TaskRow>,
}

impl Tail {
    /// Read on for at most [`MAX_TAIL_READ_BYTES`] and the line there.
    fn read(&mut self) -> std::io::Result<Batch> {
        let len = std::fs::metadata(&self.path)?.len();
        let until = self.offset + MAX_TAIL_READ_BYTES;
        let mut batch = Batch::default();
        let (joining, tasks) = (&mut self.joining, &mut self.tasks);
        self.offset = for_each_line(&self.path, self.offset, len, |line, end| {
            let held = joining.held_line(end);
            let gain = joining.read(line, end);
            if !gain.is_nothing() {
                batch.gains.push(gain);
            }
            batch.fold(line, tasks, held);
            end < until
        })?;
        self.seen = len;
        self.behind = self.offset < len && self.offset >= until;
        Ok(batch)
    }
}

impl Batch {
    fn fold(&mut self, line: &[u8], tasks: &mut TaskFold, held: bool) {
        // Most rows are none of these, and can be megabytes.
        let line = std::str::from_utf8(line).unwrap_or_default();
        if !["ask", "TodoWrite", "ackground"]
            .iter()
            .any(|word| line.contains(word))
        {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let events = background_tasks::parse_transcript_row(&value);
        if !events.is_empty() {
            let at = background_tasks::row_time_ms(&value).unwrap_or_else(background_tasks::now_ms);
            let session = value.get("sessionId").and_then(Value::as_str);
            self.task_rows
                .push((at, session.unwrap_or("").to_string(), events));
        }
        // Task tools and TodoWrite feed the same last-write-wins plan, in row
        // order — whichever the agent used most recently wins.
        if tasks.fold_row(&value) {
            let ts = value.get("timestamp").and_then(Value::as_str);
            self.plan = Some((tasks.to_plan(ts.map(str::to_owned)), held));
        }
        if let Some(plan) = plan_from_row(&value) {
            self.plan = Some((plan, held));
        }
    }
}

/// Read new bytes for one session, add what the chat lacks to it, and
/// broadcast that. The first look at a transcript also opens the session's
/// saved chat.
///
/// Only the tailer calls this, one call at a time for each session. `true`:
/// there may be more to read.
pub(super) async fn tail_one(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: &str,
) -> std::io::Result<bool> {
    // `transcript_path` is whatever the unauthenticated hook ingress last said
    // it was, and this loop re-reads it every tick and broadcasts the parsed
    // lines to `/conversation` — a continuous read of a caller-named file, so a
    // wider primitive than the one-shot `/transcript` endpoint, not a narrower
    // one. Same predicate bounds both. The error is what surfaces the refusal in
    // the caller's log; returning Ok would hide it.
    let file = Path::new(path);
    if !path_is_allowed(file) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    let state = store.get(session_id);
    let anothers = state.as_ref().filter(|state| !state.may_be_anothers);
    let anothers = anothers.and_then(|state| state.anothers_transcript.clone());
    let anothers = anothers.map(PathBuf::from);
    // Claude writes it with the first thing that is said there.
    let len = tokio::fs::metadata(path).await.map(|file| file.len());
    // Those it is past: read to their end, or not to be read.
    let mut past = Vec::new();
    let mut at_end = None;
    let before = conv.tails.remove(session_id);
    let has_left = |tail: &Tail| {
        let another = |path: &PathBuf| tail.path != *path && tail.left.as_ref() == Some(path);
        anothers.as_ref().is_none_or(another)
    };
    if let Some((_, mut tail)) = before.filter(|(_, tail)| has_left(tail)) {
        if !tail.reading.is_of(file) {
            tail.reading = conv.reads_along(session_id, file);
        }
        let at = match tail.path == file {
            true => len.as_ref().ok().copied(),
            false => tokio::fs::metadata(&tail.path).await.ok().map(|f| f.len()),
        };
        let goes_on = at.is_some_and(|len| tail.offset <= len);
        if goes_on && (tail.behind || at != Some(tail.seen)) {
            return read_on(store, conv, session_id, tail, file).await;
        }
        past = std::mem::take(&mut tail.past);
        if goes_on && (tail.path == file || len.is_err()) {
            at_end = Some(tail);
        } else {
            past.push((tail.path, tail.seen));
            past.retain(|(path, _)| path != file);
        }
    }

    // A new session, one that claude gave another transcript (`/clear`, a
    // resume), or a transcript written anew. What the chat lacks of the others
    // comes first. Any of them may grow after it was left, and a first one that
    // nothing was said in was never written.
    let mut others = Vec::new();
    let now = at_end.as_ref().map_or(file, |tail| &tail.path).to_owned();
    for other in store.earlier_transcripts(session_id) {
        let other = PathBuf::from(other);
        if other == file || other == now || !path_is_allowed(&other) {
            continue;
        }
        if let Ok(meta) = tokio::fs::metadata(&other).await {
            let other = (other, meta.len());
            if !past.contains(&other) {
                past.retain(|(path, _)| *path != other.0);
                others.push(other);
            }
        }
    }
    if others.is_empty() {
        if let Some(mut tail) = at_end {
            tail.past = past;
            conv.tails.insert(session_id.to_owned(), tail);
            return Ok(false);
        }
    }
    // Who owns the agent-error marker for this session (see [`ApiErrorMarking`]).
    // A session the store has never heard of defaults to marking: the row's own
    // `isApiErrorMessage` says the turn genuinely failed, so a marker we did not
    // strictly need is far cheaper than a failure nobody reports.
    let marking = match &state {
        Some(state) if state.transport == Transport::Stream => ApiErrorMarking::Driver,
        _ => ApiErrorMarking::Tailer,
    };
    let its = state.iter().flat_map(|state| state.transcripts());
    let its: Vec<_> = its.map(PathBuf::from).collect();
    let opened = state.map(|state| (state.provider.as_str().to_owned(), state.cwd));
    let (owner, id, file) = (conv.clone(), session_id.to_owned(), file.to_owned());
    let current = file.clone();
    let reading = conv.reads_along(session_id, &file);
    let tail = tokio::task::spawn_blocking(move || {
        if let Some((provider, cwd)) = opened.filter(|_| !owner.is_driven(&id)) {
            let chat = owner.load_chat(&id);
            owner.open_chat(&id, &provider, cwd.as_deref(), chat);
        }
        if let Some(path) = &anothers {
            if let Err(err) = owner.leave(&id, path, &its) {
                tracing::warn!(session = %id, ?err, "a chat keeps what it has of another session");
            }
        }
        let begin = |path: &Path| {
            let place = owner.saved_place(&id).unwrap_or_default();
            let reader = Box::new(ClaudeFile::new(false, marking));
            Joining::begin(path, reader, &place, owner.held(&id))
        };
        let mut first = None;
        for (path, len) in others {
            if owner.is_up_to(&id, &path).is_ok_and(|all| !all) {
                if let Ok(joining) = begin(&path) {
                    first = Some((path, joining));
                    break;
                }
            }
            past.push((path, len));
        }
        let (path, joining) = match (first, at_end) {
            (Some(first), _) => first,
            (None, Some(tail)) => return Ok(Tail { past, ..tail }),
            (None, None) => {
                // While it is not there, the last of the others will do.
                let written = |file: &(PathBuf, u64)| file.0.exists();
                let path = match (len, past.iter().rposition(written)) {
                    (Err(_), Some(last)) => past.remove(last).0,
                    (len, _) => len.map(|_| file)?,
                };
                let joining = begin(&path)?;
                (path, joining)
            }
        };
        std::io::Result::Ok(Tail {
            path,
            past,
            left: anothers,
            offset: 0,
            seen: 0,
            behind: true,
            fresh: owner.seq(&id) == 0,
            marking,
            joining,
            reading,
            there: StillThere::default(),
            tasks: TaskFold::default(),
        })
    });
    read_on(
        store,
        conv,
        session_id,
        tail.await.map_err(std::io::Error::other)??,
        &current,
    )
    .await
}

impl ConversationStore {
    /// The last message of the transcript at `path` that is in the chat, if the
    /// chat ends in that file (blocking).
    pub(crate) fn last_message_in(&self, session_id: &str, path: &Path) -> Option<String> {
        let tip = self.saved_place(session_id)?.tip?;
        let (mut message, mut reached) = (None, false);
        let len = std::fs::metadata(path).ok()?.len();
        let read = for_each_line(path, 0, len, |line, _| {
            let row: Value = serde_json::from_slice(line).unwrap_or_default();
            let Some(uuid) = row["uuid"].as_str() else {
                return true;
            };
            let says = row["type"] == "user" || row["type"] == "assistant";
            if says && row["isMeta"] != true && row["isSidechain"] != true {
                message = Some(uuid.to_owned());
            }
            reached = record_id(uuid) == tip;
            !reached
        });
        message.filter(|_| read.is_ok() && reached)
    }
}

async fn read_on(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    mut tail: Tail,
    current: &Path,
) -> std::io::Result<bool> {
    let first = tail.offset == 0;
    let was_behind = tail.behind;
    let (mut tail, batch) = tokio::task::spawn_blocking(move || {
        let batch = tail.read();
        (tail, batch)
    })
    .await
    .map_err(std::io::Error::other)?;
    let batch = batch?;

    let state = store.get(session_id);
    let files = state.iter().flat_map(|state| state.transcripts());
    let files: Vec<_> = files.map(PathBuf::from).collect();
    if !was_behind || !tail.there.is_of(&files) {
        tail.there = StillThere::of(files);
    }
    // Resumed without its terminal meanwhile: the driver read the transcript.
    if tail.marking == ApiErrorMarking::Tailer
        && (state.as_ref()).is_some_and(|state| state.transport == Transport::Stream)
    {
        return Ok(false);
    }
    if tail.marking == ApiErrorMarking::Tailer
        && state.as_ref().is_some_and(|s| s.provider.is_claude())
        && (first || !batch.task_rows.is_empty())
    {
        let stopped = state.is_some_and(|s| s.mode == SessionMode::Stopped);
        store.update_background_task_list(session_id, |tasks| {
            background_tasks::apply_transcript(tasks, batch.task_rows, stopped)
        });
    }

    let history = History {
        preambles: conv.launch_preambles(session_id).unwrap_or_default(),
        decisions: conv.known_decisions(session_id),
        there: tail.there.clone(),
        ..History::default()
    };
    let seen = if tail.behind { 0 } else { tail.seen };
    let place = tail.joining.place(&tail.path, seen)?;
    // Not one from before the one that is waited for.
    let all = !tail.behind && tail.reading.is_of(&tail.path);
    let place = Some((place, all));
    conv.take_in(session_id, batch.gains, place, &history, tail.fresh);
    if all {
        tail.joining.all_found(conv.seq(session_id));
        tail.reading.has_read(&tail.path, tail.seen);
    }
    let more = tail.behind || tail.path != current;
    conv.tails.insert(session_id.to_owned(), tail);
    // Surface the plan after the batch's items so it lands just past the
    // TodoWrite tool_use that carried it. `set_plan` both records it on the
    // session state and pushes a `plan` conversation item (its own delta).
    if let Some((plan, held)) = batch.plan {
        if held {
            store.set_plan(&conv.silent(session_id), session_id, plan);
        } else {
            store.set_plan(conv, session_id, plan);
        }
    }
    Ok(more)
}

#[cfg(test)]
mod terminal_tests;
#[cfg(test)]
mod walk_tests;
