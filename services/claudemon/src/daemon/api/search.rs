//! `GET /search`: find text in what was said across sessions — every live
//! session's log and the transcripts of stopped and history sessions.
//!
//! A stopped session's transcript is parsed once and its searchable text
//! kept, keyed by the file's length and mtime, so each keystroke of a search
//! scans text in memory instead of re-reading every file. One whose text is
//! not held is parsed only when its raw bytes could match (see
//! [`prefilter`]): a rare word would otherwise parse, and flush from the
//! cache, every transcript there is. Live logs are searched where they are.

mod prefilter;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use axum::{extract::Query, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use self::prefilter::{Prefilter, Rows};
use super::*;
use crate::providers::adapter::{adapter_for, session_adapter};
use crate::session::conversation::ConversationItem;
use crate::session::{Provider, SessionMode, SessionState, Transport};

/// Sessions searched per request, newest first: every live one plus history
/// up to this many in all.
const MAX_SESSIONS: usize = 300;
const DEFAULT_RESULTS: usize = 30;
const MAX_RESULTS: usize = 100;
/// Matches kept per session, so one long session cannot fill the list.
const PER_SESSION: usize = 3;
/// Longest text kept from one tool input, result or command output.
const MAX_ENTRY_CHARS: usize = 4_000;
/// Searchable text held across all cached transcripts.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const MIN_QUERY_CHARS: usize = 2;
const SNIPPET_BEFORE: usize = 48;
const SNIPPET_AFTER: usize = 120;

#[derive(Debug, Deserialize)]
pub(super) struct SearchParams {
    pub(super) q: Option<String>,
    pub(super) limit: Option<usize>,
}

/// One searchable piece of a conversation.
#[derive(Debug, Clone)]
struct Entry {
    kind: &'static str,
    text: String,
    lower: String,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(super) struct Hit {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `user`, `assistant`, `tool`, `result` or `command`.
    pub kind: &'static str,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// A session to search, newest first.
struct Candidate {
    id: String,
    cwd: Option<String>,
    title: Option<String>,
    state: Option<SessionState>,
    history: Option<crate::store::history::HistoryRow>,
}

pub(super) async fn get_search(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Query(p): Query<SearchParams>,
) -> impl IntoResponse {
    let query = p.q.as_deref().map(str::trim).unwrap_or_default().to_owned();
    if query.chars().count() < MIN_QUERY_CHARS {
        return Json(json!({ "query": query, "results": [], "scanned": 0 })).into_response();
    }
    let limit = p.limit.unwrap_or(DEFAULT_RESULTS).clamp(1, MAX_RESULTS);
    let needle = needle_of(&query);
    let prefilter = Prefilter::new(&needle).map(Arc::new);
    let (results, scanned) = find(&store, &conv, &db, &needle, limit, prefilter).await;
    Json(json!({
        "query": query,
        "results": results,
        "scanned": scanned,
        "truncated": results.len() >= limit,
    }))
    .into_response()
}

/// Up to `limit` matches for `needle`, and how many sessions were looked at.
/// The matches are the same with and without a `prefilter`.
async fn find(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    needle: &str,
    limit: usize,
    prefilter: Option<Arc<Prefilter>>,
) -> (Vec<Hit>, usize) {
    let candidates = candidates(store, db).await;
    let mut results = Vec::new();
    let mut scanned = 0;
    for candidate in &candidates {
        if results.len() >= limit {
            break;
        }
        scanned += 1;
        let Some(entries) = entries_for(conv, db, candidate, prefilter.as_ref()).await else {
            continue;
        };
        let room = PER_SESSION.min(limit - results.len());
        results.extend(
            matches(&entries, needle, room)
                .into_iter()
                .map(|entry| Hit {
                    session_id: candidate.id.clone(),
                    cwd: candidate.cwd.clone(),
                    title: candidate.title.clone(),
                    kind: entry.kind,
                    snippet: snippet(entry, needle),
                    timestamp: entry.timestamp.clone(),
                }),
        );
    }
    (results, scanned)
}

/// Live sessions (newest activity first), then history rows the store does
/// not hold, up to [`MAX_SESSIONS`].
async fn candidates(store: &SessionStore, db: &Db) -> Vec<Candidate> {
    let mut live = store.list();
    live.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    let db = db.clone();
    let history = tokio::task::spawn_blocking(move || {
        let mut rows = Vec::new();
        let mut before = None;
        while rows.len() < MAX_SESSIONS {
            let page = db.history_rows(before.as_deref(), crate::store::history::MAX_LIMIT);
            let Ok((page, next)) = page else { break };
            rows.extend(page);
            match next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        rows
    })
    .await
    .unwrap_or_default();
    let by_id: HashMap<_, _> = history
        .iter()
        .map(|row| (row.id.clone(), row.clone()))
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for state in live {
        if !seen.insert(state.session_id.clone()) {
            continue;
        }
        let row = by_id.get(&state.session_id).cloned();
        out.push(Candidate {
            id: state.session_id.clone(),
            cwd: state.cwd.clone(),
            title: row.as_ref().and_then(row_title),
            state: Some(state),
            history: row,
        });
    }
    for row in history {
        if out.len() >= MAX_SESSIONS {
            break;
        }
        if !seen.insert(row.id.clone()) {
            continue;
        }
        out.push(Candidate {
            id: row.id.clone(),
            cwd: (!row.cwd.is_empty()).then(|| row.cwd.clone()),
            title: row_title(&row),
            state: None,
            history: Some(row),
        });
    }
    out
}

fn row_title(row: &crate::store::history::HistoryRow) -> Option<String> {
    [&row.title, &Some(row.name.clone())]
        .into_iter()
        .flatten()
        .map(|t| t.trim().to_owned())
        .find(|t| !t.is_empty())
}

/// What a session said: its live log, else its transcript (cached). `None`
/// when that is nothing, or nothing `prefilter`'s query matches.
async fn entries_for(
    conv: &ConversationStore,
    db: &Db,
    c: &Candidate,
    prefilter: Option<&Arc<Prefilter>>,
) -> Option<Arc<Vec<Entry>>> {
    if let Some((_, items)) = conv.snapshot(&c.id).filter(|(_, items)| !items.is_empty()) {
        return Some(Arc::new(extract(&items)));
    }
    if !valid_session_id(&c.id) {
        return None;
    }
    let source = locate(c).await?;
    let meta = tokio::fs::metadata(&source.path).await.ok()?;
    let key = (source.path.clone(), meta.len(), meta.modified().ok()?);
    if let Some(hit) = cached(&c.id, &key) {
        return Some(hit);
    }
    if let Some((prefilter, rows)) = prefilter.zip(source.rows()) {
        let (prefilter, path) = (prefilter.clone(), source.path.clone());
        let may_match = tokio::task::spawn_blocking(move || prefilter.may_match(&path, rows))
            .await
            .unwrap_or(true);
        if !may_match {
            return None;
        }
    }
    let items = match source.kind {
        SourceKind::CodexRollout => {
            let path = source.path.clone();
            tokio::task::spawn_blocking(move || {
                crate::providers::codex_rollout::replay_conversation(&path)
            })
            .await
            .ok()?
        }
        SourceKind::Adapter(adapter) => adapter.replay_transcript(&source.path).await,
    };
    // Through a scratch log, as `/conversation` serves it: a provider
    // transcript's user messages lose the launch preamble a driver
    // prepended, so a search never matches that boilerplate.
    let scratch = ConversationStore::new();
    scratch.set_launch_preambles(&c.id, launch_preambles(conv, db, &c.id).await);
    scratch.push(&c.id, items);
    let items = scratch
        .snapshot(&c.id)
        .map(|(_, items)| items)
        .unwrap_or_default();
    let entries = Arc::new(extract(&items));
    if key.1 >= crate::memory::LARGE_READ {
        crate::memory::release_soon();
    }
    remember(&c.id, key, entries.clone());
    Some(entries)
}

enum SourceKind {
    CodexRollout,
    Adapter(&'static dyn crate::providers::adapter::ProviderAdapter),
}

struct Source {
    path: PathBuf,
    kind: SourceKind,
}

impl Source {
    /// How its rows read, for a format the prefilter knows.
    fn rows(&self) -> Option<Rows> {
        match self.kind {
            SourceKind::CodexRollout => Some(Rows::CodexRollout),
            SourceKind::Adapter(adapter) => {
                adapter.writes_claude_transcript().then_some(Rows::Claude)
            }
        }
    }
}

/// The transcript a stopped session's conversation is replayed from, found
/// the way `/conversation` finds it: a Codex rollout, the provider's file
/// (recorded or discovered) or the history copy.
async fn locate(c: &Candidate) -> Option<Source> {
    if c.state
        .as_ref()
        .is_some_and(|s| s.mode != SessionMode::Stopped)
    {
        // Live but with no log yet: nothing said to search.
        return None;
    }
    let id = c.id.clone();
    if let Some(path) = tokio::task::spawn_blocking(move || {
        crate::providers::codex_rollout::thread_for(&id)
            .and_then(|tid| crate::providers::codex_rollout::rollout_for_thread(&tid))
    })
    .await
    .ok()
    .flatten()
    {
        return Some(Source {
            path,
            kind: SourceKind::CodexRollout,
        });
    }
    let probe = match (&c.state, &c.history) {
        (Some(state), _) => state.clone(),
        (None, Some(row)) => {
            let mut probe = SessionState::new(row.id.clone(), c.cwd.clone());
            probe.provider = Provider::from(row.provider());
            probe.transport = Transport::from(row.transport());
            probe.mode = SessionMode::Stopped;
            probe.transcript_path = row.transcript_path.clone();
            probe
        }
        (None, None) => return None,
    };
    let adapter = session_adapter(&probe);
    if let Some(path) = adapter.source_transcript(&probe).await {
        return Some(Source {
            path,
            kind: SourceKind::Adapter(adapter),
        });
    }
    // The provider's file is gone: the history copy, when one was made.
    let row = c.history.as_ref()?;
    let copy = row.copy.as_ref()?;
    let path = PathBuf::from(&copy.copy);
    path.is_file().then(|| Source {
        path,
        kind: SourceKind::Adapter(adapter_for(
            &Provider::from(row.provider()),
            &Transport::from(row.transport()),
        )),
    })
}

/// The searchable text of a conversation, oldest first.
fn extract(items: &[ConversationItem]) -> Vec<Entry> {
    items
        .iter()
        .filter_map(searchable)
        .filter_map(|(kind, text, timestamp)| {
            let text: String = text.chars().take(MAX_ENTRY_CHARS).collect();
            (!text.trim().is_empty()).then(|| Entry {
                kind,
                lower: text.to_lowercase(),
                text,
                timestamp: timestamp.clone(),
            })
        })
        .collect()
}

/// An item's kind, whole text and time, when it is one a search looks in.
///
/// [`prefilter`] relies on a run of ASCII letters and digits in this text
/// being one in the transcript row it came from: join parts with something
/// else, and add what a new source does differently to `Prefilter::doubtful`.
fn searchable(item: &ConversationItem) -> Option<(&'static str, Cow<'_, str>, &Option<String>)> {
    Some(match item {
        ConversationItem::UserMessage {
            text, timestamp, ..
        } => ("user", text.into(), timestamp),
        ConversationItem::AssistantText {
            text, timestamp, ..
        }
        | ConversationItem::AssistantQuestions {
            text, timestamp, ..
        }
        | ConversationItem::AssistantNotice {
            text, timestamp, ..
        } => ("assistant", text.into(), timestamp),
        ConversationItem::ToolUse {
            name,
            input,
            timestamp,
            ..
        } => (
            "tool",
            format!("{name} {}", tool_text(input)).into(),
            timestamp,
        ),
        ConversationItem::ToolResult {
            content, timestamp, ..
        } => ("result", content.into(), timestamp),
        ConversationItem::CommandOutput {
            output, timestamp, ..
        } => ("command", output.into(), timestamp),
        ConversationItem::SlashCommand {
            name,
            args,
            timestamp,
        } => (
            "user",
            format!("/{name} {}", args.as_deref().unwrap_or_default()).into(),
            timestamp,
        ),
        _ => return None,
    })
}

/// A tool input as words: its string values, not its JSON punctuation.
fn tool_text(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::Object(map) => map
            .values()
            .filter_map(|v| match v {
                serde_json::Value::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The newest `room` entries holding `needle`; what people said ranks above
/// tool traffic.
fn matches<'a>(entries: &'a [Entry], needle: &str, room: usize) -> Vec<&'a Entry> {
    let mut hits: Vec<&Entry> = entries
        .iter()
        .rev()
        .filter(|e| find_match(&e.lower, needle).is_some())
        .collect();
    hits.sort_by_key(|e| match e.kind {
        "user" | "assistant" => 0,
        "tool" => 1,
        _ => 2,
    });
    hits.truncate(room);
    hits
}

/// What is looked for: the query lowercased, without the `#` in front of a
/// number (`#12` is how a pull request or issue is written, and the same
/// number is also said as "PR 12" or `pull/12`).
pub fn needle_of(query: &str) -> String {
    let lower = query.trim().to_lowercase();
    match lower.strip_prefix('#') {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest.to_owned(),
        _ => lower,
    }
}

/// Where `needle` first occurs in `hay` (both lowercase). A needle that
/// starts or ends with a digit matches whole numbers only on that side, so
/// `proj-7` never finds `proj-71` and `42` never finds `1423`; letters on
/// either side still match, so typing part of a word finds the word.
pub fn find_match(hay: &str, needle: &str) -> Option<usize> {
    let digit_start = needle.starts_with(|c: char| c.is_ascii_digit());
    let digit_end = needle.ends_with(|c: char| c.is_ascii_digit());
    if !digit_start && !digit_end {
        return hay.find(needle);
    }
    hay.match_indices(needle).map(|(at, _)| at).find(|&at| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + needle.len()..].chars().next();
        !(digit_start && before.is_some_and(|c| c.is_ascii_digit()))
            && !(digit_end && after.is_some_and(|c| c.is_ascii_digit()))
    })
}

/// The match with some text either side, on one line.
fn snippet(entry: &Entry, needle: &str) -> String {
    // Lowercasing can change a string's length; only then is the snippet
    // taken from the lowercase copy.
    let source = if entry.lower.len() == entry.text.len() {
        &entry.text
    } else {
        &entry.lower
    };
    let Some(at) = find_match(&entry.lower, needle) else {
        return collapse(
            source
                .chars()
                .take(SNIPPET_AFTER)
                .collect::<String>()
                .as_str(),
        );
    };
    let start = floor_char(source, at.saturating_sub(SNIPPET_BEFORE));
    let end = floor_char(
        source,
        (at + needle.len() + SNIPPET_AFTER).min(source.len()),
    );
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&collapse(&source[start..end]));
    if end < source.len() {
        out.push('…');
    }
    out
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

type CacheKey = (PathBuf, u64, std::time::SystemTime);

#[derive(Default)]
struct TextCache {
    entries: HashMap<String, (CacheKey, Arc<Vec<Entry>>, usize)>,
    order: VecDeque<String>,
    bytes: usize,
}

impl TextCache {
    fn forget(&mut self, id: &str) {
        if let Some((.., size)) = self.entries.remove(id) {
            self.bytes -= size;
            self.order.retain(|held| held != id);
        }
    }
}

static CACHE: LazyLock<Mutex<TextCache>> = LazyLock::new(Default::default);

fn cached(id: &str, key: &CacheKey) -> Option<Arc<Vec<Entry>>> {
    let cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    cache
        .entries
        .get(id)
        .filter(|(held, ..)| held == key)
        .map(|(_, entries, _)| entries.clone())
}

fn remember(id: &str, key: CacheKey, entries: Arc<Vec<Entry>>) {
    let size: usize = entries.iter().map(|e| e.text.len() + e.lower.len()).sum();
    if size > CACHE_BYTES {
        return;
    }
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    cache.forget(id);
    while cache.bytes + size > CACHE_BYTES {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        if let Some((.., old)) = cache.entries.remove(&oldest) {
            cache.bytes -= old;
        }
    }
    cache.bytes += size;
    cache.order.push_back(id.to_owned());
    cache.entries.insert(id.to_owned(), (key, entries, size));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::{get, request, test_state};
    use serde_json::Value;

    fn texts(v: &Value) -> Vec<(String, String)> {
        v["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["session_id"].as_str().unwrap().to_owned(),
                    r["snippet"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn finds_words_in_live_logs_and_stopped_transcripts() {
        let state = test_state();
        state.conv.push(
            "live-1",
            vec![
                ConversationItem::UserMessage {
                    text: "Please fix the Flaky Parser test".into(),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::AssistantText {
                    text: "Done — nothing about that here.".into(),
                    message_id: None,
                    timestamp: None,
                },
            ],
        );
        state.store.register_managed("live-1", "/repo", "claude");
        let (scratch, _) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        crate::session::transcript::allow_root(scratch.0.join(".claude/projects"));
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: "resumable".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            config_root: None,
            provider: Some("claude".into()),
            transport: Some("stream".into()),
            conversation_on_record: false,
            last_turn: None,
        }]);

        let (status, body) = request(state.clone(), get("/search?q=flaky%20parser")).await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            texts(&v),
            [("live-1".into(), "Please fix the Flaky Parser test".into())]
        );
        assert_eq!(v["results"][0]["kind"], "user");

        let (_, body) = request(state.clone(), get("/search?q=left%20off")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            texts(&v),
            [("resumable".into(), "Noted where we left off.".into())]
        );
        assert_eq!(v["results"][0]["kind"], "assistant");
        // The second search is served from the cached text.
        assert!(cached("resumable", &{
            let path = scratch.0.join(".claude/projects/-work/resumable.jsonl");
            let meta = std::fs::metadata(&path).unwrap();
            (
                std::fs::canonicalize(&path).unwrap(),
                meta.len(),
                meta.modified().unwrap(),
            )
        })
        .is_some());
    }

    #[tokio::test]
    async fn short_queries_search_nothing() {
        let (_, body) = request(test_state(), get("/search?q=a")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["results"], json!([]));
        assert_eq!(v["scanned"], 0);
    }

    #[test]
    fn snippets_center_the_match_and_keep_char_boundaries() {
        let long = format!("{}needle — é{}", "word ".repeat(40), " tail".repeat(60));
        let e = Entry {
            kind: "assistant",
            lower: long.to_lowercase(),
            text: long,
            timestamp: None,
        };
        let s = snippet(&e, "needle");
        assert!(s.starts_with('…') && s.ends_with('…'), "{s}");
        assert!(s.contains("needle — é"), "{s}");
        assert!(s.chars().count() < 200, "{s}");
    }

    #[test]
    fn numbers_and_ticket_keys_match_whole_numbers_only() {
        let n = needle_of;
        assert_eq!(find_match("work on proj-71: x", &n("PROJ-7")), None);
        assert_eq!(find_match("work on proj-7: x", &n("PROJ-7")), Some(8));
        assert_eq!(
            find_match("see proj-71 and proj-7.", &n("proj-7")),
            Some(16)
        );
        assert_eq!(find_match("1423 files", &n("42")), None);
        assert_eq!(find_match("v42 ready", &n("42")), Some(1));
        // `#12` also finds the number written other ways, and only it.
        for said in ["fixes #12", "pr 12 merged", "gh pr view 12", "/pull/12"] {
            assert!(find_match(said, &n("#12")).is_some(), "{said}");
        }
        assert_eq!(find_match("#123", &n("#12")), None);
        // Words still match as prefixes while typing.
        assert_eq!(find_match("the flaky parser", &n("flak")), Some(4));
        assert_eq!(n("#tag"), "#tag");
    }

    #[test]
    fn people_rank_above_tool_traffic_and_newest_first() {
        let e = |kind, text: &str| Entry {
            kind,
            text: text.into(),
            lower: text.to_lowercase(),
            timestamp: None,
        };
        let entries = vec![
            e("user", "old mention of cargo"),
            e("result", "cargo output"),
            e("tool", "Bash cargo test"),
            e("assistant", "new mention of cargo"),
        ];
        let kinds: Vec<_> = matches(&entries, "cargo", 3)
            .into_iter()
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "new mention of cargo",
                "old mention of cargo",
                "Bash cargo test"
            ]
        );
    }

    /// Every match and its order, with the prefilter and without it.
    async fn both_ways(state: &ApiState, query: &str) -> (Vec<Hit>, Vec<Hit>) {
        let needle = needle_of(query);
        let mut found = Vec::new();
        for prefilter in [Prefilter::new(&needle).map(Arc::new), None] {
            // A cached text is searched without asking the prefilter.
            for row in state.db.history_rows(None, 100).unwrap().0 {
                CACHE.lock().unwrap().forget(&row.id);
            }
            let (hits, _) = find(
                &state.store,
                &state.conv,
                &state.db,
                &needle,
                100,
                prefilter,
            )
            .await;
            found.push(hits);
        }
        let whole = found.pop().unwrap();
        (found.pop().unwrap(), whole)
    }

    /// Stopped sessions whose words are escaped, joined, folded, cut and
    /// clipped in every way a transcript may hold them are found (and quoted)
    /// exactly as when each file is parsed.
    #[tokio::test]
    async fn the_prefilter_changes_no_result() {
        let state = test_state();
        let text = |text: &str| json!({"type":"text","text":text});
        let said = |role: &str, content: Value| {
            json!({"type":role,"timestamp":"2026-10-07T10:00:00Z",
                "message":{"id":"m","role":role,"content":content}})
            .to_string()
        };
        let long = format!("{}1234 tail", "x".repeat(MAX_ENTRY_CHARS - 2));
        let transcripts: Vec<Vec<String>> = vec![
            vec![said("user", json!("Fix the FLAKY   parser\nand C:\\temp\\new \"quoted\" a/b"))],
            // Letters, a slash and spaces written as escapes.
            vec![said("assistant", json!([text("PLACE")]))
                .replace("PLACE", r"\u0066laky\u0020pars\u0065r a\/b caf\u00C9 na\u00efve \u212A8s")],
            // Kelvin sign, dotted I, sharp s, final sigma, accents, Chinese.
            vec![said("assistant", json!([text("\u{212a}elvin \u{130}stanbul STRASSE stra\u{df}e \u{391}\u{3a3} CAF\u{c9} \u{65e5}\u{672c}\u{8a9e} \u{1f600}")]))],
            // Two blocks of one message, and a match only across them.
            vec![said("user", json!([text("ends flaky"), text("parser starts")]))],
            // A tool's name meets its input; inputs that are no object.
            vec![
                said("assistant", json!([{"type":"tool_use","id":"1","name":"Bash","input":{"command":"cargo test","cwd":"/repo"}}])),
                said("assistant", json!([{"type":"tool_use","id":"2","name":"Odd","input":["a\tb"]}]))
                    .replace(r"a\tb", r"a\u0009bell"),
                said("assistant", json!([{"type":"tool_use","id":"3","name":"Num","input":0}]))
                    .replace("\"input\":0", "\"input\":1e3"),
                said("assistant", json!([{"type":"tool_use","id":"4","name":"None"}])),
            ],
            // Colour codes inside a word of a slash command's output.
            vec![
                said("user", json!("<command-name>/my srv:do-it (MCP)</command-name><command-args>PROJ-7 now</command-args>")),
                said("user", json!("<local-command-stdout>Set fla\u{1b}[1mky\u{1b}[22m Opus</local-command-stdout>")),
            ],
            // Whole numbers, and a text clipped inside one.
            vec![said("user", json!("see #42, PROJ-71 and 1423")), said("assistant", json!([text(&long)]))],
            // An API failure's marker is added, not written.
            vec![json!({"type":"assistant","isApiErrorMessage":true,
                "message":{"role":"assistant","content":[text("credit too low")]}}).to_string()],
            // Rows that are no conversation, a broken one, and bad UTF-8.
            vec![
                json!({"type":"user","isMeta":true,"message":{"content":"hidden zebra"}}).to_string(),
                json!({"type":"assistant","isSidechain":true,"message":{"content":[text("child zebra")]}}).to_string(),
                "{\"type\":\"user\", zebra".into(),
                said("user", json!("half INVALID row")),
            ],
        ];
        let mut dirs = Vec::new();
        for (n, rows) in transcripts.iter().enumerate() {
            let (dir, path) = crate::session::conversation::tests::transcript_fixture(&[]);
            crate::session::transcript::allow_root(dir.0.join(".claude/projects"));
            let mut body = rows.join("\n").into_bytes();
            if let Some(at) = body.windows(7).position(|w| w == b"INVALID") {
                body[at] = 0xff;
            }
            std::fs::write(&path, body).unwrap();
            let mut session = SessionState::new(format!("prefilter-{n}"), Some("/work".into()));
            session.provider = Provider::from("claude");
            session.transport = Transport::Stream;
            session.transcript_path = Some(path);
            let facts = crate::store::history::HistoryFacts {
                title: Some(format!("Zebra title {n}")),
                updated_at: 1000 + n as i64,
                ..crate::store::history::HistoryFacts::from_state(&session)
            };
            state.db.record_history(&[(facts, true)]).unwrap();
            dirs.push(dir);
        }

        let mut empty = Vec::new();
        for query in [
            "flaky parser",
            "FLAKY",
            "flaky   parser",
            "ends flaky",
            "parser starts",
            "flaky\nparser",
            "a/b",
            "temp\\new",
            "\"quoted\"",
            "\\n",
            "k8s",
            "kelvin",
            "istanbul",
            "i\u{307}stanbul",
            "strasse",
            "stra\u{df}e",
            "\u{3b1}\u{3c2}",
            "\u{3b1}\u{3c3}",
            "caf\u{e9}",
            "CAF\u{c9}",
            "na\u{ef}ve",
            "\u{65e5}\u{672c}",
            "\u{1f600}",
            "bash cargo",
            "cargo test /repo",
            "tbell",
            "1000",
            "1e3",
            "num 1000.0",
            "none null",
            "null",
            "mcp__my_srv__do-it",
            "proj-7",
            "proj-7 now",
            "#42",
            "42",
            "1423",
            "12",
            "1234",
            "set flaky opus",
            "error",
            "error: credit",
            "\u{26a0}\u{fe0f} error",
            "zebra",
            "hidden",
            "nvalid row",
            "usage",
            "message",
            "tool_use",
            "toolu",
            "no such words",
            "--",
        ] {
            let (filtered, whole) = both_ways(&state, query).await;
            assert_eq!(filtered, whole, "{query:?}");
            if whole.is_empty() {
                empty.push(query);
            }
        }
        // Most of these queries are there to be found; the rest to be not.
        assert_eq!(
            empty,
            [
                "istanbul",
                "\u{3b1}\u{3c3}",
                "1e3",
                "1234",
                "zebra",
                "hidden",
                "usage",
                "message",
                "tool_use",
                "toolu",
                "no such words",
                "--"
            ]
        );
    }
}
