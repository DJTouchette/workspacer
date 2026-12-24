//! Read-only replays of a finished transcript: recent items, task/plan state,
//! and fork points.

use std::io::SeekFrom;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::session::state::Plan;
use crate::session::transcript::path_is_allowed;

use crate::session::launch_preamble::Preambles;

use super::rows::{items_from_row, plan_from_row, ApiErrorMarking};
use super::tasks::TaskFold;
use super::ConversationItem;

/// How much of a finished transcript [`replay_transcript`] reads: the tail end,
/// enough for a long session's recent history without loading a whole
/// multi-hundred-megabyte log for one view.
pub(crate) const REPLAY_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const REPLAY_MAX_ITEMS: usize = 2000;

/// A Claude session's recent timeline, parsed from its own transcript — for a
/// stopped session whose in-memory log the tailer released (or a daemon
/// restart never had), and to seed a resumed stream session, whose driver
/// only narrates new turns. Read-only: nothing is stored or broadcast here.
pub async fn replay_transcript(path: &str) -> std::io::Result<Vec<ConversationItem>> {
    replay_transcript_shared(path)
        .await
        .map(Arc::unwrap_or_clone)
}

/// [`replay_transcript`] without the copy: the items as the replay cache
/// holds them, for a reader that only projects a window out of them (see
/// [`ReplayedLog`]).
pub async fn replay_transcript_shared(path: &str) -> std::io::Result<Arc<Vec<ConversationItem>>> {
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
    let bytes = buf.len() as u64;
    // Megabytes of JSON: parsed off the async workers, which are few and
    // shared with every other request.
    let items = tokio::task::spawn_blocking(move || parse_tail(&buf, start > 0))
        .await
        .map_err(std::io::Error::other)?;
    // A miss re-reads and re-parses the tail: the cost worth seeing.
    tracing::info!(
        cache = "miss",
        bytes,
        items = items.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "transcript replay"
    );
    if bytes >= crate::memory::LARGE_READ {
        crate::memory::release_soon();
    }
    let items = Arc::new(items);
    if let Some(key) = key {
        remember_replay(key, bytes, items.clone());
    }
    Ok(items)
}

/// The newest [`REPLAY_MAX_ITEMS`] items of a transcript tail. `partial`:
/// the tail starts mid-file, so its first line is a fragment of a row.
fn parse_tail(buf: &[u8], partial: bool) -> Vec<ConversationItem> {
    let text = String::from_utf8_lossy(buf);
    let mut lines = text.lines();
    if partial {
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
    items
}

/// Recent [`replay_transcript`] results, keyed by (path, len, mtime). A
/// stopped session's `/conversation` is asked for on every view, and its
/// transcript has stopped changing: re-reading and re-parsing up to
/// [`REPLAY_TAIL_BYTES`] per request was the whole cost. Any growth misses
/// the key.
///
/// Sized for moving between a working set of stopped sessions, not one: the
/// least recently read entry goes first, past [`MAX_CACHED_REPLAYS`] entries
/// or [`MAX_CACHED_REPLAY_BYTES`] of transcript read (an entry's items are
/// about the size of the tail they were parsed from).
pub(crate) type ReplayKey = (String, u64, std::time::SystemTime);
pub(super) struct CachedReplay {
    pub(super) key: ReplayKey,
    pub(super) bytes: u64,
    pub(super) items: Arc<Vec<ConversationItem>>,
}
static REPLAYS: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<CachedReplay>>> =
    std::sync::LazyLock::new(Default::default);
pub(super) const MAX_CACHED_REPLAYS: usize = 16;
pub(super) const MAX_CACHED_REPLAY_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn cached_replay(key: &ReplayKey) -> Option<Arc<Vec<ConversationItem>>> {
    let mut cache = REPLAYS.lock().unwrap_or_else(|p| p.into_inner());
    let at = cache.iter().position(|cached| cached.key == *key)?;
    // Most recently read last.
    let hit = cache.remove(at)?;
    let items = hit.items.clone();
    cache.push_back(hit);
    Some(items)
}

pub(crate) fn remember_replay(key: ReplayKey, bytes: u64, items: Arc<Vec<ConversationItem>>) {
    let mut cache = REPLAYS.lock().unwrap_or_else(|p| p.into_inner());
    cache.retain(|cached| cached.key.0 != key.0);
    cache.push_back(CachedReplay { key, bytes, items });
    trim_replays(&mut cache);
}

/// Drop the least recently read entries past either bound, never the newest.
pub(super) fn trim_replays(cache: &mut std::collections::VecDeque<CachedReplay>) {
    while cache.len() > 1
        && (cache.len() > MAX_CACHED_REPLAYS
            || cache.iter().map(|cached| cached.bytes).sum::<u64>() > MAX_CACHED_REPLAY_BYTES)
    {
        cache.pop_front();
    }
}

/// A finished transcript served straight from its replay: what a throwaway
/// [`super::ConversationStore`] holding these items would answer, without
/// copying them all into one per request. Sequences run from 1, one per
/// item, exactly as a single push numbers them.
pub struct ReplayedLog {
    items: Arc<Vec<ConversationItem>>,
    preambles: Preambles,
    /// These items are only the end of a longer transcript.
    tail: bool,
    /// The file they were replayed from, as it was just before the read
    /// (see [`super::replay_stamp`]).
    source: Option<ReplayKey>,
}

impl ReplayedLog {
    pub fn new(items: Arc<Vec<ConversationItem>>, preambles: Preambles) -> Self {
        Self {
            items,
            preambles,
            tail: false,
            source: None,
        }
    }

    /// The same log with what was decided in it put back. The shared items
    /// are copied only when there is something to add.
    pub fn with_decisions(mut self, known: &[super::Decision]) -> Self {
        if !known.is_empty() {
            super::decisions::place(Arc::make_mut(&mut self.items), known);
        }
        self
    }

    /// The same log, replayed from the file `source` names.
    pub fn from_source(mut self, source: Option<ReplayKey>) -> Self {
        self.source = source;
        self
    }

    /// The file these items were replayed from, when known.
    pub fn source(&self) -> Option<&ReplayKey> {
        self.source.as_ref()
    }

    /// The same log, marked as the end of a transcript whose earlier part
    /// was not read (see [`Self::omits_older`]).
    pub fn tail_of_longer(mut self) -> Self {
        self.tail = true;
        self
    }

    /// Whether history older than the first item exists and is not here. The
    /// log's sequences still run from 1, so nothing in a window says so, and
    /// no `before` cursor reaches it: a reader is told outright.
    pub fn omits_older(&self) -> bool {
        self.tail
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The items as a log would hold them: launch preambles taken back off.
    fn stripped(
        &self,
        session_id: &str,
        mut items: Vec<ConversationItem>,
    ) -> Vec<ConversationItem> {
        self.preambles.strip_items(session_id, &mut items);
        items
    }

    /// Every item, copied (a handoff brief reads the whole conversation).
    pub fn snapshot(&self, session_id: &str) -> (u64, Vec<ConversationItem>) {
        (
            self.items.len() as u64,
            self.stripped(session_id, self.items.as_ref().clone()),
        )
    }

    /// As [`super::ConversationStore::snapshot_window`]; only the window is
    /// copied.
    pub fn snapshot_window(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> super::ConversationWindow {
        let len = self.items.len();
        // Item `i` carries sequence `i + 1`.
        let index = |seq: u64| usize::try_from(seq).unwrap_or(usize::MAX).min(len);
        let end = before.map_or(len, |before| index(before.saturating_sub(1)));
        let start = since.map_or(0, index);
        let start = match limit {
            Some(limit) => start.max(end.saturating_sub(limit)),
            None => start,
        }
        .min(end);
        super::ConversationWindow {
            seq: len as u64,
            epoch: None,
            first_seq: if len == 0 { 0 } else { 1 },
            window_first_seq: (start < end).then_some(start as u64 + 1),
            items: self.stripped(session_id, self.items[start..end].to_vec()),
            // A replay folds nothing: each item is its own sequence.
            item_ids: (start as u64 + 1..=end as u64).collect(),
        }
    }

    pub fn summary_source(
        &self,
        session_id: &str,
    ) -> crate::session::summary_source::SummarySource {
        let (seq, items) = self.snapshot(session_id);
        crate::session::summary_source::project(
            session_id,
            seq,
            if items.is_empty() { 0 } else { 1 },
            false,
            items.iter().zip(1..),
        )
    }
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
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    // On one blocking thread, in large reads: a resume waits for this, and a
    // long session's transcript is hundreds of megabytes.
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || transcript_plan(&path))
        .await
        .map_err(std::io::Error::other)?
}

fn transcript_plan(path: &str) -> std::io::Result<(TaskFold, Option<Plan>)> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut fold = TaskFold::default();
    let mut plan = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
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
