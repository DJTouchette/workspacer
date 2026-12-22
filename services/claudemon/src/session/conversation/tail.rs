//! The background transcript tailer: incremental reads of each live session's
//! JSONL transcript (and its sub-agent transcripts) into the conversation log.

use std::io::SeekFrom;
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::session::state::{Plan, SessionState, Transport};
use crate::session::transcript::path_is_allowed;
use crate::session::{SessionMode, SessionStore};

use super::rows::{items_from_row, plan_from_row, sidechain_usage_from_row, ApiErrorMarking};
use super::tasks::TaskFold;
use super::{ConversationDelta, ConversationStore, SideCursor};

const TAIL_INTERVAL: Duration = Duration::from_millis(400);
pub(super) const MAX_TAIL_READ_BYTES: u64 = 256 * 1024;
const TAIL_CONCURRENCY: usize = 8;
/// How long a pass may spend reading on for sessions that are behind (see
/// [`tail_catching_up`]), shared by every session in the pass. Under the tick
/// interval, so a pass with any number of sessions behind still ends close to
/// when the next one is due.
const CATCH_UP_BUDGET: Duration = Duration::from_millis(250);
const SIDE_SCAN_INTERVAL: Duration = Duration::from_secs(2);
const SIDE_IDLE_INTERVAL: Duration = Duration::from_secs(5);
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
            tail_pass(
                &sessions,
                &conv,
                targets,
                started + CATCH_UP_BUDGET,
                rotation,
            )
            .await;
            rotation = rotation.wrapping_add(1);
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
    let behind = |state: &SessionState| match conv.logs.get(&state.session_id) {
        Some(log) => log.main_backlog,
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
            // Past the drain window the session is done. Drop its
            // in-memory transcript log (the biggest per-session
            // allocation) so it doesn't live for the daemon's life —
            // it's re-derivable from the on-disk JSONL, and the delta
            // stream is finished. Idempotent.
            // Bounded reads may still be draining a resumed large
            // transcript; don't discard its unread final chunks.
            let backlog = conv.logs.get(&state.session_id).is_some_and(|log| {
                log.main_backlog || log.side.values().any(|cursor| cursor.backlog)
            });
            if stopped_drain_finished(age.whole_seconds(), backlog) {
                conv.forget(&state.session_id);
                return;
            }
        }
    }
    // Stream driver owns the parent conversation. Artifact discovery
    // must not replay it over the live driver log.
    if state.transport != Transport::Stream {
        if let Err(err) = tail_catching_up(sessions, conv, &state.session_id, &path, deadline).await
        {
            tracing::debug!(?err, session = %state.session_id, "transcript tail failed");
        }
    }
    let scan_children = conv.logs.get(&state.session_id).is_none_or(|log| {
        log.side_scanned_at
            .is_none_or(|at| at.elapsed() >= SIDE_SCAN_INTERVAL)
    });
    if scan_children && state.provider.is_claude() {
        // `state` is this pass's own copy: nothing below reads its
        // transcript path, and the enrich reads only its id, epoch
        // and children — so no second clone of the whole session.
        state.transcript_path = Some(path.clone());
        let children = crate::session::claude_subagents::artifacts(&state)
            .await
            .unwrap_or_default();
        sessions.enrich_claude_artifacts(&state, &path, children);
    }
    if let Err(err) = tail_subagents(conv, &state.session_id, &path).await {
        tracing::debug!(?err, session = %state.session_id, "subagent tail failed");
    }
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
    loop {
        tail_one(store, conv, session_id, path).await?;
        let behind = conv
            .logs
            .get(session_id)
            .is_some_and(|log| log.main_backlog);
        if !behind || std::time::Instant::now() >= deadline {
            return Ok(());
        }
        // Let the other sessions' passes and the runtime's other work in.
        tokio::task::yield_now().await;
    }
}

/// Read new bytes for one session and broadcast a delta if anything parsed.
///
/// DashMap guards are never held across an await: we copy the cursor out,
/// do the file I/O, then re-acquire to commit. Only the tailer task mutates
/// logs, so the copy can't go stale.
pub(super) async fn tail_one(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: &str,
) -> std::io::Result<()> {
    // `transcript_path` is whatever the unauthenticated hook ingress last said
    // it was, and this loop re-reads it every tick and broadcasts the parsed
    // lines to `/conversation` — a continuous read of a caller-named file, so a
    // wider primitive than the one-shot `/transcript` endpoint, not a narrower
    // one. Same predicate bounds both. The error is what surfaces the refusal in
    // the caller's log; returning Ok would hide it.
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }

    // Who owns the agent-error marker for this session (see [`ApiErrorMarking`]).
    // A session the store has never heard of defaults to marking: the row's own
    // `isApiErrorMessage` says the turn genuinely failed, so a marker we did not
    // strictly need is far cheaper than a failure nobody reports.
    let marking = match store.get(session_id) {
        Some(state) if state.transport == Transport::Stream => ApiErrorMarking::Driver,
        _ => ApiErrorMarking::Tailer,
    };

    let (mut offset, mut partial, mut reset, mut task_fold) = match conv.logs.get(session_id) {
        Some(l) if l.path == path => (l.offset, l.partial.clone(), false, l.tasks.clone()),
        // New session, or claude switched transcript files (e.g. resume).
        _ => (0, Vec::new(), true, TaskFold::default()),
    };

    let len = tokio::fs::metadata(path).await?.len();
    if len < offset {
        // Truncated/replaced in place — rebuild from the top.
        offset = 0;
        partial.clear();
        reset = true;
        task_fold = TaskFold::default();
    }
    if len == offset && !reset {
        return Ok(());
    }

    let mut buf = partial;
    if len > offset {
        let mut file = tokio::fs::File::open(path).await?;
        file.seek(SeekFrom::Start(offset)).await?;
        // Bound the read to the length we statted so `offset` stays consistent
        // even if the file grows while we read.
        let read_len = (len - offset).min(MAX_TAIL_READ_BYTES);
        let mut chunk = Vec::with_capacity(read_len as usize);
        (&mut file).take(read_len).read_to_end(&mut chunk).await?;
        offset += chunk.len() as u64;
        buf.extend_from_slice(&chunk);
    }

    // Split off the trailing partial line (bytes after the last newline).
    let new_partial = match buf.iter().rposition(|&b| b == b'\n') {
        Some(idx) => buf.split_off(idx + 1),
        None => std::mem::take(&mut buf),
    };

    let complete = String::from_utf8_lossy(&buf);
    let mut items = Vec::new();
    // The latest plan seen in this batch (last-write-wins across the batch, and
    // across the whole file on a reset/rebuild — so a resync replays the current
    // plan, not every historical revision).
    let mut latest_plan: Option<Plan> = None;
    // PTY sessions have no `task_*` frames: their background shells come
    // from the transcript's launch results and task notifications.
    let mut task_rows: Vec<(
        i64,
        String,
        Vec<crate::session::background_tasks::TaskEvent>,
    )> = Vec::new();
    let ingest_tasks = marking == ApiErrorMarking::Tailer
        && store
            .get(session_id)
            .is_some_and(|s| s.provider.is_claude());
    for line in complete.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if ingest_tasks {
                let events = crate::session::background_tasks::parse_transcript_row(&value);
                if !events.is_empty() {
                    let at = crate::session::background_tasks::row_time_ms(&value)
                        .unwrap_or_else(crate::session::background_tasks::now_ms);
                    let session = value
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    task_rows.push((at, session, events));
                }
            }
            items.extend(items_from_row(&value, marking));
            // Task tools and TodoWrite feed the same last-write-wins plan, in
            // row order — whichever the agent used most recently wins.
            if task_fold.fold_row(&value) {
                let ts = value
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                latest_plan = Some(task_fold.to_plan(ts));
            }
            if let Some(plan) = plan_from_row(&value) {
                latest_plan = Some(plan);
            }
        }
    }

    if ingest_tasks && (!task_rows.is_empty() || reset) {
        let stopped = store
            .get(session_id)
            .is_some_and(|s| s.mode == SessionMode::Stopped);
        store.update_background_task_list(session_id, |tasks| {
            crate::session::background_tasks::apply_transcript(tasks, task_rows, stopped)
        });
    }

    conv.strip_launch_preambles(session_id, &mut items);
    let delta = {
        let mut entry = conv.logs.entry(session_id.to_string()).or_default();
        if reset {
            entry.reset_log();
        }
        entry.path = path.to_string();
        entry.offset = offset;
        entry.main_backlog = offset < len;
        entry.partial = new_partial;
        entry.tasks = task_fold;
        if items.is_empty() && !reset {
            // No conversation items, but a plan change must still surface
            // (e.g. a row that only confirmed a TaskCreate).
            if let Some(plan) = latest_plan {
                drop(entry);
                store.set_plan(conv, session_id, plan);
            }
            return Ok(());
        }
        let first_of = entry.seq + 1;
        entry.seq += items.len() as u64;
        entry.extend_bounded(items.iter().cloned(), first_of);
        ConversationDelta {
            session_id: session_id.to_string(),
            seq: entry.seq,
            epoch: entry.epoch.0,
            reset,
            items,
        }
    };
    let _ = conv.tx.send(delta);
    // Surface the plan after the batch's items so it lands just past the
    // TodoWrite tool_use that carried it. `set_plan` both records it on the
    // session state and pushes a `plan` conversation item (its own delta).
    if let Some(plan) = latest_plan {
        store.set_plan(conv, session_id, plan);
    }
    Ok(())
}

/// Tail the session's sub-agent transcripts. Current Claude Code writes each
/// sub-agent (Task tool / teammate) to its own JSONL under
/// `<transcript-stem>/subagents/`, so their spend never appears in the main
/// file. Only usage is extracted — tagged `sidechain: true` — and pushed into
/// the same per-session delta stream/snapshot the main tailer feeds.
pub(super) async fn tail_subagents(
    conv: &ConversationStore,
    session_id: &str,
    main_path: &str,
) -> std::io::Result<()> {
    // The sidechain dir is derived from the same untrusted path, so it inherits
    // the same bound. Quiet here — `tail_one` already reported the refusal for
    // this session on this tick.
    if !path_is_allowed(std::path::Path::new(main_path)) {
        return Ok(());
    }
    let Some(stem) = main_path.strip_suffix(".jsonl") else {
        return Ok(());
    };
    let refresh = conv.logs.get(session_id).is_none_or(|log| {
        log.side_scanned_at
            .is_none_or(|at| at.elapsed() >= SIDE_SCAN_INTERVAL)
    });
    if refresh {
        let dir = format!("{stem}/subagents");
        let mut files = Vec::new();
        match tokio::fs::read_dir(&dir).await {
            Ok(mut rd) => {
                while let Some(ent) = rd.next_entry().await? {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                        if let Some(s) = p.to_str() {
                            files.push(s.to_owned());
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        files.sort();
        let mut log = conv.logs.entry(session_id.to_string()).or_default();
        // Removed side files cannot make progress and must not keep a stopped
        // session alive through a stale backlog flag or retain dead cursors.
        log.side.retain(|file, _| files.binary_search(file).is_ok());
        log.side_files = files;
        log.side_scanned_at = Some(std::time::Instant::now());
    }
    let files = conv
        .logs
        .get(session_id)
        .map(|log| log.side_files.clone())
        .unwrap_or_default();

    let mut items = Vec::new();
    for file in files {
        // Copy the cursor out; never hold the DashMap guard across an await.
        let cursor = conv
            .logs
            .get(session_id)
            .and_then(|l| l.side.get(&file).cloned())
            .unwrap_or_default();
        if cursor
            .next_check
            .is_some_and(|at| at > std::time::Instant::now())
        {
            continue;
        }
        let (mut offset, partial) = (cursor.offset, cursor.partial);
        let Ok(meta) = tokio::fs::metadata(&file).await else {
            continue;
        };
        let len = meta.len();
        let mut buf = partial;
        if len < offset {
            // Truncated/replaced — re-read from the top. (Duplicate usage from
            // the re-read is deduped client-side by message id.)
            offset = 0;
            buf.clear();
        }
        if len == offset {
            if let Some(mut log) = conv.logs.get_mut(session_id) {
                let cursor = log.side.entry(file).or_default();
                cursor.backlog = false;
                cursor.next_check = Some(std::time::Instant::now() + SIDE_IDLE_INTERVAL);
            }
            continue;
        }
        let mut f = tokio::fs::File::open(&file).await?;
        f.seek(SeekFrom::Start(offset)).await?;
        let read_len = (len - offset).min(MAX_TAIL_READ_BYTES);
        let mut chunk = Vec::with_capacity(read_len as usize);
        (&mut f).take(read_len).read_to_end(&mut chunk).await?;
        offset += chunk.len() as u64;
        buf.extend_from_slice(&chunk);

        let new_partial = match buf.iter().rposition(|&b| b == b'\n') {
            Some(idx) => buf.split_off(idx + 1),
            None => std::mem::take(&mut buf),
        };
        for line in String::from_utf8_lossy(&buf).lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                items.extend(sidechain_usage_from_row(&value));
            }
        }
        conv.logs
            .entry(session_id.to_string())
            .or_default()
            .side
            .insert(
                file,
                SideCursor {
                    offset,
                    partial: new_partial,
                    backlog: offset < len,
                    next_check: None,
                },
            );
        // Parsing remains ordered within a file, but a backlog must not monopolize
        // the async runtime while other sessions have ready work.
        tokio::task::yield_now().await;
    }

    if items.is_empty() {
        return Ok(());
    }
    let delta = {
        let mut entry = conv.logs.entry(session_id.to_string()).or_default();
        let first_of = entry.seq + 1;
        entry.seq += items.len() as u64;
        entry.extend_bounded(items.iter().cloned(), first_of);
        ConversationDelta {
            session_id: session_id.to_string(),
            seq: entry.seq,
            epoch: entry.epoch.0,
            reset: false,
            items,
        }
    };
    let _ = conv.tx.send(delta);
    Ok(())
}
