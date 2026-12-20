//! Read-only replays of a finished transcript: recent items, task/plan state,
//! and fork points.

use std::io::SeekFrom;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::session::state::Plan;
use crate::session::transcript::path_is_allowed;

use super::rows::{items_from_row, plan_from_row, ApiErrorMarking};
use super::tasks::TaskFold;
use super::ConversationItem;

/// How much of a finished transcript [`replay_transcript`] reads: the tail end,
/// enough for a long session's recent history without loading a whole
/// multi-hundred-megabyte log for one view.
const REPLAY_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const REPLAY_MAX_ITEMS: usize = 2000;

/// A Claude session's recent timeline, parsed from its own transcript — for a
/// stopped session whose in-memory log the tailer released (or a daemon
/// restart never had), and to seed a resumed stream session, whose driver
/// only narrates new turns. Read-only: nothing is stored or broadcast here.
pub async fn replay_transcript(path: &str) -> std::io::Result<Vec<ConversationItem>> {
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    let started = std::time::Instant::now();
    let mut file = tokio::fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    let len = metadata.len();
    let key = metadata
        .modified()
        .ok()
        .map(|mtime| (path.to_owned(), len, mtime));
    if let Some(items) = key.as_ref().and_then(cached_replay) {
        tracing::debug!(
            cache = "hit",
            items = items.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "transcript replay"
        );
        return Ok(items);
    }
    let start = len.saturating_sub(REPLAY_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).await?;
    let mut buf = Vec::new();
    (&mut file).take(len - start).read_to_end(&mut buf).await?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        // Starting mid-file lands inside a row; drop that fragment.
        lines.next();
    }
    let mut items = Vec::new();
    for line in lines.filter(|line| !line.trim().is_empty()) {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            items.extend(items_from_row(&value, ApiErrorMarking::Tailer));
        }
    }
    if items.len() > REPLAY_MAX_ITEMS {
        items.drain(..items.len() - REPLAY_MAX_ITEMS);
    }
    // A miss re-reads and re-parses the tail: the cost worth seeing.
    tracing::info!(
        cache = "miss",
        bytes = len - start,
        items = items.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "transcript replay"
    );
    if let Some(key) = key {
        remember_replay(key, &items);
    }
    Ok(items)
}

/// Recent [`replay_transcript`] results, keyed by (path, len, mtime). A
/// stopped session's `/conversation` is asked for on every view, and its
/// transcript has stopped changing: re-reading and re-parsing up to
/// [`REPLAY_TAIL_BYTES`] per request was the whole cost. Kept small, since an
/// entry holds up to [`REPLAY_MAX_ITEMS`] items; any growth misses the key.
type ReplayKey = (String, u64, std::time::SystemTime);
type ReplayCache = std::collections::VecDeque<(ReplayKey, Arc<Vec<ConversationItem>>)>;
static REPLAYS: std::sync::LazyLock<std::sync::Mutex<ReplayCache>> =
    std::sync::LazyLock::new(Default::default);
const MAX_CACHED_REPLAYS: usize = 4;

fn cached_replay(key: &ReplayKey) -> Option<Vec<ConversationItem>> {
    let cache = REPLAYS.lock().unwrap_or_else(|p| p.into_inner());
    cache
        .iter()
        .find(|(cached, _)| cached == key)
        .map(|(_, items)| items.as_ref().clone())
}

fn remember_replay(key: ReplayKey, items: &[ConversationItem]) {
    let mut cache = REPLAYS.lock().unwrap_or_else(|p| p.into_inner());
    cache.retain(|(cached, _)| cached.0 != key.0);
    if cache.len() >= MAX_CACHED_REPLAYS {
        cache.pop_front();
    }
    cache.push_back((key, Arc::new(items.to_vec())));
}

/// Rebuild a transcript's task-tool state and its current plan, for a resumed
/// stream session whose live [`TaskFold`] must CONTINUE the prior life's list
/// (later `TaskUpdate`s name ids created then; a fresh fold would drop them,
/// and the first new `TaskCreate` would replace the row's plan with one task).
///
/// Unlike [`replay_transcript`] this walks the WHOLE file: a task created in
/// the first minute of a long session is still on the list. Rows are
/// streamed, and only rows that can touch a plan are parsed. The plan is
/// last-write-wins across task tools and `TodoWrite`, as the tailer does.
pub async fn replay_transcript_plan(path: &str) -> std::io::Result<(TaskFold, Option<Plan>)> {
    use tokio::io::AsyncBufReadExt;
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    let file = tokio::fs::File::open(path).await?;
    let mut lines = tokio::io::BufReader::new(file).lines();
    let mut fold = TaskFold::default();
    let mut plan = None;
    while let Some(line) = lines.next_line().await? {
        if !(line.contains("Task") || line.contains("\"task") || line.contains("TodoWrite")) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if fold.fold_row(&value) {
            let ts = value
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
            plan = Some(fold.to_plan(ts));
        }
        if let Some(todo) = plan_from_row(&value) {
            plan = Some(todo);
        }
    }
    Ok((fold, plan))
}

/// Where a fork that continues from BEFORE the transcript entry `uuid` must
/// resume (`--resume-session-at` keeps through the named entry, inclusive):
/// the nearest MESSAGE entry (`user` / `assistant`) up its parent chain.
/// `Some(Some(entry))` for that entry, `Some(None)` when nothing precedes
/// it, `None` when no entry has that uuid.
///
/// The direct parent is often not a message: a turn's `system` rows
/// (durations, hooks) chain between the reply and the next prompt, and
/// CLI 2.1.299 refused a resume at one live (`error_during_execution`, no
/// turn), so system / attachment rows are skipped.
pub async fn transcript_parent_of(
    path: &str,
    uuid: &str,
) -> std::io::Result<Option<Option<String>>> {
    use tokio::io::AsyncBufReadExt;
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    let file = tokio::fs::File::open(path).await?;
    let mut lines = tokio::io::BufReader::new(file).lines();
    // uuid -> (parentUuid, is a message entry)
    let mut chain: std::collections::HashMap<String, (Option<String>, bool)> =
        std::collections::HashMap::new();
    while let Some(line) = lines.next_line().await? {
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = row.get("uuid").and_then(Value::as_str) else {
            continue;
        };
        let parent = row
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // `attachment` rows chain between turns too (seen live beside
        // `system/stop_hook_summary`); only real messages are fork points.
        let message = matches!(
            row.get("type").and_then(Value::as_str),
            Some("user" | "assistant")
        ) && row.get("isMeta").and_then(Value::as_bool) != Some(true);
        chain.insert(id.to_owned(), (parent, message));
    }
    let Some((mut next, _)) = chain.get(uuid).cloned() else {
        return Ok(None);
    };
    // Bounded walk: a cyclic or broken chain ends the search, never loops.
    for _ in 0..chain.len() {
        let Some(id) = next else {
            return Ok(Some(None));
        };
        match chain.get(&id) {
            Some((_, true)) => return Ok(Some(Some(id))),
            Some((parent, false)) => next = parent.clone(),
            None => return Ok(Some(None)),
        }
    }
    Ok(Some(None))
}

/// The items before the user message `uuid`, or `None` when no user message
/// in `items` carries it.
pub fn items_before_user(items: &[ConversationItem], uuid: &str) -> Option<Vec<ConversationItem>> {
    let at = items.iter().position(
        |i| matches!(i, ConversationItem::UserMessage { uuid: Some(u), .. } if u == uuid),
    )?;
    Some(items[..at].to_vec())
}
