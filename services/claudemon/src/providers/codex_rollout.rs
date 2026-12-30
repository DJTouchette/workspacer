//! Codex "hybrid" GUI half — tail a Codex TUI session's rollout JSONL and fold
//! it into the shared session model, so a PTY-backed Codex session lights up the
//! GUI conversation view exactly like a Claude session does from its transcript.
//!
//! A hybrid Codex agent is spawned as a normal PTY (`codex` TUI — the Term view,
//! via `/sessions/spawn`). Codex persists that session incrementally to
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl`. We discover that
//! file (newest rollout whose `session_meta.cwd` matches, created right after the
//! spawn), then tail it, translating each line into the same [`AgentUpdate`]s the
//! app-server adapter emits — so conversation / mode / usage all flow through the
//! unchanged `apply_updates` path under our canonical id.
//!
//! We parse the `response_item` records (assistant/user messages, `function_call`
//! and `function_call_output`) for a rich GUI — the same structured items the
//! app-server RPC would stream, including tool cards and their results — plus the
//! `event_msg` `task_started`/`task_complete` (busy/idle) and `token_count`
//! (usage). This is the Windows path: the Codex app-server *daemon* that would let
//! a TUI and an RPC client share one live thread is Unix-only, so on Windows the
//! rollout file is the only live structured channel out of the TUI session.

use std::path::{Path, PathBuf};
use std::time::Duration;

use directories::BaseDirs;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use workspacer_kernel::CodexAccess;

use super::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::ConversationItem;
use crate::session::state::{PendingOwner, PendingWrite, SessionMode};
use crate::session::{ConversationStore, SessionStore};

/// Translate one rollout JSONL line into typed updates. Pure and total.
///
/// Two record families matter:
///   - `response_item` — the structured turn stream (the same items the
///     app-server RPC emits): assistant/user `message`s, `function_call`s and
///     their `function_call_output`s. This is what makes the GUI rich (tool
///     cards + results), matching what the RPC path would show.
///   - `event_msg` — high-level session events; we take only `task_started` /
///     `task_complete` (busy/idle) and `token_count` (usage). Its
///     `user_message` / `agent_message` are intentionally ignored — the same
///     text already arrives as `response_item` messages, so honoring both would
///     duplicate every turn.
///
/// `turn_context` yields only the model name; `session_meta` and reasoning
/// items yield nothing.
pub fn translate(value: &Value) -> Vec<AgentUpdate> {
    match value.get("type").and_then(Value::as_str) {
        Some("response_item") => translate_response_item(value.get("payload").unwrap_or(value)),
        Some("event_msg") => {
            let mut out = translate_event_msg(value.get("payload").unwrap_or(value));
            // A rollout row records when it happened; a request replayed from
            // it ran then, not when the tailer read it.
            let at = crate::session::prompt_cache::row_timestamp_ms(value);
            for update in &mut out {
                if let AgentUpdate::ApiRequest { at_ms, .. } = update {
                    *at_ms = at;
                }
            }
            out
        }
        // `turn_context` is otherwise ignored, but it's the only rollout record
        // naming the model — harvest it so the status line isn't blank.
        Some("turn_context") => {
            let model = value
                .get("payload")
                .unwrap_or(value)
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match model {
                Some(m) => vec![AgentUpdate::Usage {
                    model: Some(m),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    context_tokens: None,
                    context_window: None,
                }],
                None => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// Collect the text from a Codex message item's `content` array (elements like
/// `{ "type": "input_text" | "output_text" | "text", "text": "…" }`).
fn message_text(payload: &Value) -> String {
    match payload.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// A user-role item Codex wrote itself (the folder, the date, AGENTS.md): sent
/// to the model with the prompt, never typed by anyone.
pub fn injected_context(text: &str) -> bool {
    [
        "<environment_context",
        "<user_instructions",
        "# AGENTS.md instructions for",
    ]
    .iter()
    .any(|start| text.trim_start().starts_with(start))
}

fn translate_response_item(payload: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    match payload.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" => {
            let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
            let text = message_text(payload);
            if text.trim().is_empty() {
                return out;
            }
            match role {
                "user" if injected_context(&text) => {}
                "user" => out.push(AgentUpdate::UserText(text)),
                "assistant" => out.push(AgentUpdate::AssistantText(text)),
                _ => {} // system / developer instructions — not conversation
            }
        }
        "function_call" => {
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            // `arguments` is a JSON string; parse it so the GUI can render fields
            // (command, path, …). Fall back to the raw string if it isn't JSON.
            let mut input = payload
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .or_else(|| payload.get("arguments").cloned())
                .unwrap_or(Value::Null);
            // Codex's plan tool is a function call named `update_plan` whose
            // arguments carry `{ plan: [{ step, status }] }`. Surface it as a
            // first-class plan in addition to the tool card, mirroring how the
            // Claude path treats `TodoWrite`.
            if name == "update_plan" {
                if let Some(plan) = super::plan_from_value(&input) {
                    out.push(AgentUpdate::Plan(plan));
                }
            }
            // An apply_patch function call carries the raw patch text (as the
            // whole arguments string, or under `input`/`patch`) — normalize to
            // `{ path, diff }` so the GUI can name the file and show the diff.
            if name == "apply_patch" {
                if let Some(patch) = patch_text_of(&input) {
                    input = apply_patch_input(&patch);
                }
            }
            out.push(AgentUpdate::ToolUse { id, name, input });
        }
        // Codex ≥0.14x emits apply_patch as a *custom* tool call: `input` is the
        // raw "*** Begin Patch …" text (not JSON). Without this arm the rollout
        // path drops every file edit on the floor.
        "custom_tool_call" => {
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let raw = payload.get("input").and_then(Value::as_str).unwrap_or("");
            let input = if name == "apply_patch" {
                apply_patch_input(raw)
            } else {
                serde_json::json!({ "input": raw })
            };
            out.push(AgentUpdate::ToolUse { id, name, input });
        }
        "function_call_output" | "custom_tool_call_output" => {
            let tool_use_id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let (content, is_error) = function_output_text(payload.get("output"));
            out.push(AgentUpdate::ToolResult {
                tool_use_id,
                content,
                is_error,
            });
        }
        _ => {} // reasoning, etc. — skipped
    }
    out
}

/// Pull the raw patch text out of an apply_patch call's parsed arguments: the
/// whole value when it's a string, else an `input` / `patch` string field.
fn patch_text_of(input: &Value) -> Option<String> {
    match input {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => map
            .get("input")
            .or_else(|| map.get("patch"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

/// Build the ToolUse input for an apply_patch call from its raw patch text
/// (`*** Begin Patch\n*** Update File: path\n…`): the touched paths give the
/// GUI a `path` headline, and the whole patch rides as `diff` (rendered as the
/// inline diff, same key the app-server path uses).
fn apply_patch_input(patch: &str) -> Value {
    let mut paths: Vec<String> = Vec::new();
    for line in patch.lines() {
        for prefix in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
            if let Some(rest) = line.strip_prefix(prefix) {
                paths.push(rest.trim().to_string());
            }
        }
    }
    let mut input = serde_json::json!({ "diff": patch });
    if let Some(first) = paths.first() {
        input["path"] = serde_json::json!(first);
    }
    if paths.len() > 1 {
        input["paths"] = serde_json::json!(paths);
    }
    input
}

/// Flatten a `function_call_output.output` / `custom_tool_call_output.output`
/// (a string, an object that may carry `content`/`text`/`output` and a success
/// flag, or — custom tool calls — a string that itself encodes such an object,
/// e.g. `"{\"output\":\"…\",\"metadata\":{\"exit_code\":0}}"`) into display
/// text + an error flag.
fn function_output_text(output: Option<&Value>) -> (String, bool) {
    fn object_text(map: &serde_json::Map<String, Value>) -> (String, bool) {
        let is_error = map
            .get("success")
            .and_then(Value::as_bool)
            .map(|ok| !ok)
            .or_else(|| {
                map.get("metadata")
                    .and_then(|m| m.get("exit_code"))
                    .and_then(Value::as_i64)
                    .map(|code| code != 0)
            })
            .unwrap_or(false);
        let text = ["content", "output", "text"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| Value::Object(map.clone()).to_string());
        (text, is_error)
    }
    match output {
        Some(Value::String(s)) => {
            // custom_tool_call_output (and Codex's shell exec) wrap their
            // envelope in the string: `{"output":"…","metadata":{"exit_code":…}}`.
            // Only that exact shape is unwrapped — any other JSON-object string
            // is a legitimate tool result (e.g. an MCP tool that answers with a
            // JSON payload) and must be shown verbatim: flattening it would drop
            // fields, and reading a `success: false` field in it as a failure
            // would invent errors the tool never reported.
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(s) {
                let looks_like_envelope = map.get("output").is_some_and(Value::is_string)
                    && map.get("metadata").is_some_and(Value::is_object);
                if looks_like_envelope {
                    return object_text(&map);
                }
            }
            (s.clone(), false)
        }
        Some(Value::Object(map)) => object_text(map),
        Some(other) => (other.to_string(), false),
        None => (String::new(), false),
    }
}

fn translate_event_msg(payload: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    match payload.get("type").and_then(Value::as_str).unwrap_or("") {
        "task_started" => out.push(AgentUpdate::Busy),
        "task_complete" => out.push(AgentUpdate::Idle),
        "token_count" => {
            let info = payload.get("info");
            let usage = info.and_then(|i| i.get("total_token_usage"));
            let input = usage
                .and_then(|u| u.get("input_tokens"))
                .and_then(Value::as_u64);
            let output = usage
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64);
            // Cache-read subset of the cumulative input. The cost estimate bills
            // it at the (10x-cheaper) cached rate; dropping it over-bills the
            // whole cumulative input at the full input rate. Same field the live
            // app-server path (codex.rs) forwards.
            let cached_input = usage
                .and_then(|u| u.get("cached_input_tokens"))
                .and_then(Value::as_u64);
            if input.is_some() || output.is_some() {
                // Context occupancy comes from `last_token_usage` — the most
                // recent request, i.e. what's actually in the window.
                // `total_token_usage` is CUMULATIVE across the session and
                // pins the context meter at 100% within a few turns. Within
                // the last request, prefer the INPUT side: `total_tokens`
                // also counts output + reasoning, which don't carry forward
                // into the window (same convention as codex.rs / Claude).
                let context_tokens = info.and_then(|i| i.get("last_token_usage")).and_then(|l| {
                    l.get("input_tokens")
                        .or_else(|| l.get("total_tokens"))
                        .and_then(Value::as_u64)
                });
                let context_window = info
                    .and_then(|i| i.get("model_context_window"))
                    .and_then(Value::as_u64);
                out.push(AgentUpdate::Usage {
                    model: None,
                    input_tokens: input,
                    output_tokens: output,
                    cached_input_tokens: cached_input,
                    cost_usd: None,
                    context_tokens,
                    context_window,
                });
                // The request it reports kept the prompt cache alive.
                if let Some(context_tokens) = context_tokens.filter(|t| *t > 0) {
                    out.push(AgentUpdate::ApiRequest {
                        at_ms: None,
                        message_id: None,
                        ttl_seconds: None,
                        context_tokens,
                        model: None,
                    });
                }
            }
            // The same event carries the account's rate-limit windows.
            if let Some(u) = payload.get("rate_limits").and_then(super::rate_limits_from) {
                out.push(u);
            }
        }
        _ => {} // user_message / agent_message ignored (see response_item messages)
    }
    out
}

/// `$CODEX_HOME` (if set) else `<home>/.codex`. The home dir comes from
/// `directories::BaseDirs` — the same resolver the rest of claudemon uses — so
/// this works on Windows (USERPROFILE/known folders), where `$HOME` is normally
/// unset. Reading `$HOME` directly here meant Codex's GUI transcript never
/// populated on Windows (the rollout was never discovered).
pub(crate) fn codex_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("CODEX_HOME") {
        return Some(PathBuf::from(h));
    }
    BaseDirs::new().map(|b| b.home_dir().join(".codex"))
}

/// Compare two filesystem paths for equality, tolerant of the differences that
/// crop up between the cwd we spawn Codex with and the one it records in
/// `session_meta`: separator style (`\` vs `/`), a trailing separator, and — on
/// Windows — case. Without this the exact-string match in `discover_rollout`
/// can miss the right rollout and leave the GUI view empty.
fn paths_eq(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let t = s.replace('\\', "/");
        let t = t.trim_end_matches('/');
        if cfg!(windows) {
            t.to_lowercase()
        } else {
            t.to_string()
        }
    }
    norm(a) == norm(b)
}

/// Upper bound on the first line [`rollout_cwd`] will read. `session_meta`
/// carries the base instructions, so it is tens of KB, not bytes — but the rest
/// of the file is the whole conversation and can run to megabytes.
const MAX_META_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// Read the `session_meta.cwd` from the first JSON line of a rollout file —
/// that line only, through a bounded reader, never the whole (growing) file.
/// The flag says whether the answer is final: the line was complete, so a
/// later read of the same file cannot change it.
fn rollout_cwd(path: &Path) -> (Option<String>, bool) {
    use std::io::{BufRead, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return (None, false);
    };
    let mut reader = std::io::BufReader::new(file.take(MAX_META_LINE_BYTES));
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return (None, false),
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(_) => break,
        }
    }
    let complete = line.last() == Some(&b'\n');
    let Ok(v) = serde_json::from_slice::<Value>(&line) else {
        return (None, complete);
    };
    if v.get("type").and_then(Value::as_str) != Some("session_meta") {
        return (None, complete);
    }
    let cwd = v
        .get("payload")
        .and_then(|p| p.get("cwd"))
        .and_then(Value::as_str)
        .map(str::to_string);
    (cwd, complete)
}

// ── Session ↔ thread persistence (restart durability + resume) ──────────────
//
// The ws adapter's conversation lives in daemon memory, but Codex itself
// writes a durable rollout (`<codex home>/sessions/**/rollout-*-<thread>.jsonl`).
// Persisting the session→thread mapping in a tiny sidecar lets a restarted
// daemon find that rollout again — to replay the conversation of a Stopped row,
// and to `thread/resume` the same thread on a respawn. A sidecar (not the
// SQLite sessions table) because the schema is columnar with no migration
// machinery, and this is one provider-scoped string.

/// `~/.workspacer/codex-threads`, not touched on disk.
fn threads_dir_path() -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .home_dir()
            .join(".workspacer")
            .join("codex-threads"),
    )
}

/// `~/.workspacer/codex-threads`, created on demand — for writers only; a read
/// of a missing dir simply finds no sidecar.
fn threads_dir() -> Option<PathBuf> {
    let dir = threads_dir_path()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// What this session's sidecar says; empty when there is none.
fn read_sidecar(session_id: &str) -> serde_json::Map<String, Value> {
    threads_dir_path()
        .and_then(|dir| std::fs::read_to_string(dir.join(format!("{session_id}.json"))).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Set (or with `None` drop) one field of a session's sidecar. The driver
/// records the thread while an HTTP request records an access switch, so the
/// read and the write are one step.
fn write_sidecar(session_id: &str, key: &str, value: Option<&str>) {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    let mut sidecar = read_sidecar(session_id);
    if sidecar.get(key).and_then(Value::as_str) == value {
        return;
    }
    match value {
        Some(value) => sidecar.insert(key.into(), value.into()),
        None => sidecar.remove(key),
    };
    let Some(dir) = threads_dir() else { return };
    let written = std::fs::write(
        dir.join(format!("{session_id}.json")),
        Value::Object(sidecar).to_string(),
    );
    if let Err(error) = written {
        tracing::warn!(session = %session_id, key, %error, "codex sidecar not written");
    }
}

/// Persist which app-server thread backs this session (idempotent).
pub fn record_thread(session_id: &str, thread_id: &str) {
    write_sidecar(session_id, "thread_id", Some(thread_id));
}

/// Persist the access level this session is at, or forget it (`None`) for one
/// that is at whatever its launch says.
pub fn record_access(session_id: &str, access: Option<CodexAccess>) {
    write_sidecar(session_id, "access", access.map(CodexAccess::as_str));
}

/// The access level recorded for a (possibly prior-life) session id. `None`
/// for one that was at `ask` all along.
pub fn access_for(session_id: &str) -> Option<CodexAccess> {
    let recorded = read_sidecar(session_id);
    Some(CodexAccess::read(recorded.get("access")?.as_str()?))
}

/// The access a thread's last turn ran at, by its rollout's `turn_context`.
/// Codex gives a thread it resumes or forks that sandbox again.
pub fn last_turn_access(thread: &str) -> Option<CodexAccess> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 8 * 1024 * 1024;
    let mut file = std::fs::File::open(rollout_for_thread(thread)?).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut text = Vec::new();
    file.read_to_end(&mut text).ok()?;
    text.split(|byte| *byte == b'\n').rev().find_map(|line| {
        let row: Value = serde_json::from_slice(line).ok()?;
        if row.get("type")?.as_str()? != "turn_context" {
            return None;
        }
        let sandbox = row.pointer("/payload/sandbox_policy/type")?.as_str()?;
        let asks = row.pointer("/payload/approval_policy")?.as_str()? != "never";
        Some(match (sandbox, asks) {
            ("read-only", _) => CodexAccess::ReadOnly,
            ("workspace-write", false) => CodexAccess::Workspace,
            ("workspace-write", true) => CodexAccess::Ask,
            _ => CodexAccess::Full,
        })
    })
}

/// The thread recorded for a (possibly prior-life) session id.
pub fn thread_for(session_id: &str) -> Option<String> {
    read_sidecar(session_id)
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Every thread a session here is recorded on.
pub(crate) fn recorded_threads() -> Vec<String> {
    let Some(files) = threads_dir_path().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            thread_for(name.to_str()?.strip_suffix(".json")?)
        })
        .collect()
}

/// Thread → rollout paths already located, keyed by sessions root too so a
/// changed `CODEX_HOME` cannot serve another home's file. A rollout never moves
/// once written; an entry whose file has gone is dropped and looked up again.
type ThreadRollouts = std::collections::HashMap<(PathBuf, String), PathBuf>;
static THREAD_ROLLOUTS: std::sync::LazyLock<std::sync::Mutex<ThreadRollouts>> =
    std::sync::LazyLock::new(Default::default);
const MAX_THREAD_ROLLOUTS: usize = 1024;

/// Locate a thread's rollout on disk: the filename ends `-<thread_id>.jsonl`.
/// Remembered once found, and otherwise walked newest day first, stopping at
/// the first match — the thread asked about is almost always a recent one.
pub fn rollout_for_thread(thread_id: &str) -> Option<PathBuf> {
    let root = codex_home()?.join("sessions");
    let key = (root.clone(), thread_id.to_owned());
    let cached = THREAD_ROLLOUTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)
        .cloned();
    if let Some(path) = cached.filter(|p| p.is_file()) {
        return Some(path);
    }
    let suffix = format!("-{thread_id}.jsonl");
    let found = find_newest_first(&root, &|name| {
        name.starts_with("rollout-") && name.ends_with(&suffix)
    })?;
    let mut cache = THREAD_ROLLOUTS.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= MAX_THREAD_ROLLOUTS {
        cache.clear();
    }
    cache.insert(key, found.clone());
    Some(found)
}

/// The models `thread_id` has run on, from its rollout. Empty without one.
pub(super) fn models_of_thread(thread_id: &str) -> std::collections::BTreeSet<String> {
    rollout_for_thread(thread_id)
        .and_then(|path| models_in(&path).ok())
        .unwrap_or_default()
}

fn models_in(path: &Path) -> std::io::Result<std::collections::BTreeSet<String>> {
    use std::io::BufRead;
    let mut models = std::collections::BTreeSet::new();
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        // Most of a rollout is not this record: don't parse what cannot be.
        let named = memchr::memmem::find(&line, b"\"turn_context\"").is_some();
        if let Some(row) = named
            .then(|| serde_json::from_slice::<Value>(&line).ok())
            .flatten()
            .filter(|row| row["type"] == "turn_context")
        {
            let model = row["payload"]["model"].as_str().filter(|m| !m.is_empty());
            models.extend(model.map(str::to_owned));
        }
        line.clear();
    }
    Ok(models)
}

/// Depth-first walk of `dir` in descending name order (newest first under the
/// YYYY/MM/DD layout), returning the first file whose name satisfies `matches`.
fn find_newest_first(dir: &Path, matches: &dyn Fn(&str) -> bool) -> Option<PathBuf> {
    let mut entries: Vec<(PathBuf, bool)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| Some((e.path(), e.file_type().ok()?.is_dir())))
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some((path, _)) = entries
        .iter()
        .find(|(p, is_dir)| !is_dir && p.file_name().and_then(|n| n.to_str()).is_some_and(matches))
    {
        return Some(path.clone());
    }
    entries
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .find_map(|(path, _)| find_newest_first(path, matches))
}

/// Replay a whole rollout file into conversation items — the offline half of
/// the tailer, for restoring a Stopped codex session's conversation after a
/// daemon restart and pre-seeding a resume.
///
/// The file is read a row at a time, so a long rollout's text is never held
/// whole beside the items built from it (a handoff of a stopped session reads
/// the whole rollout, uncached). The items themselves are all returned: the
/// handoff brief walks them backwards for its tail and across all of them for
/// its spine and file lists, and a resume seeds every one.
///
/// As a whole-file read did, a file that cannot be read to its end, or that
/// is not UTF-8, replays as nothing rather than as a part.
pub fn replay_conversation(path: &Path) -> Vec<ConversationItem> {
    use std::io::BufRead;
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut reader = std::io::BufReader::new(file);
    let mut items = Vec::new();
    let mut row = Vec::new();
    loop {
        row.clear();
        match reader.read_until(b'\n', &mut row) {
            Ok(0) => return items,
            Ok(_) => {}
            Err(_) => return Vec::new(),
        }
        let Ok(text) = std::str::from_utf8(&row) else {
            return Vec::new();
        };
        // `str::lines` semantics: the newline and a carriage return before it
        // are not part of the row.
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        items.extend(replay_rows(std::iter::once(text)));
    }
}

pub(crate) fn replay_rows<'a>(rows: impl Iterator<Item = &'a str>) -> Vec<ConversationItem> {
    rows.filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .flat_map(|v| {
            // The row says when it happened; reading it again is not that.
            let at = v.get("timestamp").and_then(Value::as_str);
            let item = |u: &_| super::updates::conversation_item_at(u, at.map(str::to_owned));
            translate(&v).iter().filter_map(item).collect::<Vec<_>>()
        })
        .collect()
}

/// How much of a rollout [`replay_recent`] reads: as much as a stopped Claude
/// session's view does of its transcript.
const RECENT_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// What [`replay_recent`] read of a rollout.
pub struct Recent {
    pub items: Vec<ConversationItem>,
    /// The whole file was read: `items` is what [`replay_conversation`]
    /// gives. False: only the tail, which is a VIEW and never a session's
    /// log (a resume or a fork seeded from it would lose the older history).
    pub whole: bool,
    /// Bytes read, for the replay cache's budget.
    pub bytes: u64,
}

/// The recent end of a rollout, for VIEWING a stopped session: its last
/// [`RECENT_TAIL_BYTES`], so opening a long thread does not read and parse
/// hundreds of megabytes. Every row translates on its own, so starting
/// mid-file only costs the row the cut lands in. A resume, a fork, a search
/// and a reattach take the whole rollout ([`replay_conversation`]); a caller
/// here must not store a tail as the session's log (see [`Recent::whole`]).
pub fn replay_recent(path: &Path) -> Recent {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> std::io::Result<(Vec<u8>, bool)> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let start = len.saturating_sub(RECENT_TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        file.take(len - start).read_to_end(&mut buf)?;
        Ok((buf, start > 0))
    };
    let Ok((buf, partial)) = read() else {
        return Recent {
            items: Vec::new(),
            whole: true,
            bytes: 0,
        };
    };
    let text = String::from_utf8_lossy(&buf);
    let mut rows = text.lines();
    if partial {
        // Starting mid-file lands inside a row; drop that fragment.
        rows.next();
    }
    Recent {
        items: replay_rows(rows),
        whole: !partial,
        bytes: buf.len() as u64,
    }
}

/// Collect every `rollout-*.jsonl` under `sessions_root` (recurses the
/// YYYY/MM/DD layout), with its modified time. Bounded, best-effort.
pub(crate) fn collect_rollouts(sessions_root: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![sessions_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
                .unwrap_or(false)
            {
                if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                    out.push((path, modified));
                }
            }
        }
    }
    out
}

/// The `rollout-*.jsonl` files directly in `dir` (no recursion), with mtimes.
fn rollouts_in(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
        })
        .filter_map(|e| Some((e.path(), e.metadata().and_then(|m| m.modified()).ok()?)))
        .collect()
}

/// The `YYYY/MM/DD` directories a rollout created between `since` and `now`
/// can be in. Codex names the directory from its LOCAL clock; this build has
/// no local-offset source, but a local date is always within a day of the UTC
/// one, so every UTC date from the day before `since` to the day after `now`
/// covers both readings at any offset (and a midnight crossed mid-poll).
fn day_dirs(
    sessions_root: &Path,
    since: std::time::SystemTime,
    now: std::time::SystemTime,
) -> Vec<PathBuf> {
    let day = time::Duration::days(1);
    let first = (time::OffsetDateTime::from(since) - day).date();
    let last = (time::OffsetDateTime::from(now.max(since)) + day).date();
    let mut dirs = Vec::new();
    let mut date = first;
    // Bounded: discovery spans minutes, so this is 3-4 days; a wild clock jump
    // must not turn it into a walk of years.
    while date <= last && dirs.len() < 8 {
        dirs.push(
            sessions_root
                .join(date.year().to_string())
                .join(format!("{:02}", u8::from(date.month())))
                .join(format!("{:02}", date.day())),
        );
        let Some(next) = date.next_day() else { break };
        date = next;
    }
    dirs
}

/// One discovery pass, blocking: list the candidate rollouts modified at/after
/// `cutoff` — in the day directories `since` can have written to, or the whole
/// tree when `full` — and return the newest whose `session_meta.cwd` matches.
/// Files whose complete first line named another cwd go into `rejected` and are
/// not opened again on later passes.
fn scan_for_rollout(
    sessions_root: &Path,
    cwd: &str,
    since: std::time::SystemTime,
    cutoff: std::time::SystemTime,
    full: bool,
    rejected: &mut std::collections::HashSet<PathBuf>,
) -> Option<PathBuf> {
    let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = if full {
        collect_rollouts(sessions_root)
    } else {
        // The root itself too: a flat layout costs one listing to honour.
        std::iter::once(sessions_root.to_path_buf())
            .chain(day_dirs(sessions_root, since, std::time::SystemTime::now()))
            .flat_map(|dir| rollouts_in(&dir))
            .collect()
    };
    candidates.retain(|(p, m)| *m >= cutoff && !rejected.contains(p));
    // Newest first, so the first cwd match is the most recent session.
    candidates.sort_by_key(|c| std::cmp::Reverse(c.1));
    for (path, _) in candidates {
        match rollout_cwd(&path) {
            (Some(c), _) if paths_eq(&c, cwd) => return Some(path),
            (_, true) => {
                rejected.insert(path);
            }
            (_, false) => {}
        }
    }
    None
}

/// Overall discovery budget, and the backoff between passes.
const DISCOVERY_BUDGET: Duration = Duration::from_secs(180);
const DISCOVERY_FIRST_DELAY: Duration = Duration::from_millis(250);
const DISCOVERY_MAX_DELAY: Duration = Duration::from_secs(2);
/// How often a pass walks the whole sessions tree instead of the day dirs — a
/// backstop should Codex ever lay rollouts out somewhere [`day_dirs`] misses.
const DISCOVERY_FULL_WALK_EVERY: Duration = Duration::from_secs(30);

/// Find the rollout file for a session we just spawned in `cwd`: the newest
/// rollout, modified at/after `since`, whose `session_meta.cwd` matches.
///
/// Polls until the rollout appears or the session ends. Codex can take well over
/// the old 20s budget to write its first `session_meta` — a cold start pays for
/// model + MCP startup and a large base-instruction flush — and if we gave up
/// first, the rollout showed up orphaned and the GUI view stayed empty forever
/// (the Term/PTY still worked). Waiting is cheap: a pass lists only the day
/// directories the rollout can be in and reads one line per new candidate, off
/// the async workers, and the polls back off from 250ms to 2s. We bail the
/// instant the session is deregistered so a dead or never-recording session
/// can't poll forever. The ceiling is a backstop, not the expected path.
async fn discover_rollout(
    store: &SessionStore,
    session_id: &str,
    cwd: &str,
    since: std::time::SystemTime,
) -> Option<PathBuf> {
    let sessions_root = codex_home()?.join("sessions");
    // A small grace window before `since` guards against coarse mtime / clock skew.
    let cutoff = since.checked_sub(Duration::from_secs(5)).unwrap_or(since);
    // ~3 min backstop — long enough for any realistic cold start, bounded so a
    // session that never records eventually stops scanning.
    let deadline = tokio::time::Instant::now() + DISCOVERY_BUDGET;
    let mut last_full = tokio::time::Instant::now();
    let mut delay = DISCOVERY_FIRST_DELAY;
    let mut rejected = std::collections::HashSet::new();
    loop {
        store.get(session_id)?;
        let full = last_full.elapsed() >= DISCOVERY_FULL_WALK_EVERY;
        if full {
            last_full = tokio::time::Instant::now();
        }
        let (root, want) = (sessions_root.clone(), cwd.to_owned());
        let (found, back) = tokio::task::spawn_blocking(move || {
            let found = scan_for_rollout(&root, &want, since, cutoff, full, &mut rejected);
            (found, rejected)
        })
        .await
        .ok()?;
        if found.is_some() {
            return found;
        }
        rejected = back;
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 3 / 2).min(DISCOVERY_MAX_DELAY);
    }
}

/// Spawn the rollout tailer for a hybrid Codex session. Returns immediately; the
/// session id is already registered (as a PTY) by the caller. Ends when the
/// session is deregistered or the daemon shuts down.
pub fn spawn_tailer(store: SessionStore, conv: ConversationStore, session_id: String, cwd: String) {
    spawn_tailer_owned(store, conv, session_id, cwd, None);
}

pub(crate) fn spawn_tailer_owned(
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    cwd: String,
    generation: Option<u64>,
) {
    tokio::spawn(async move {
        let since = std::time::SystemTime::now();
        let Some(path) = discover_rollout(&store, &session_id, &cwd, since).await else {
            tracing::warn!(session = %session_id, %cwd, "codex rollout not found; GUI view will stay empty");
            return;
        };
        tracing::info!(session = %session_id, path = %path.display(), "tailing codex rollout");
        if let Err(err) = tail(&store, &conv, &session_id, &path, generation).await {
            tracing::warn!(?err, session = %session_id, "codex rollout tail ended with error");
        }
    });
}

/// Fold a freshly-read chunk into the carried partial-line bytes, returning
/// every now-complete line. The carry is the ONE mechanism for lines caught
/// mid-write (the read offset always advances past every byte read) — carrying
/// the partial AND rewinding the offset would replay those bytes twice and
/// corrupt the record. It is raw *bytes*, not a `String`, because a poll can
/// also land mid-UTF-8-character: decoding happens only on complete lines, and
/// lossily, so one bad byte degrades a single line instead of killing the
/// tailer. Same pattern as the transcript tailer in `session::conversation`.
fn drain_complete_lines(carry: &mut Vec<u8>, chunk: &[u8]) -> Vec<String> {
    carry.extend_from_slice(chunk);
    let Some(idx) = carry.iter().rposition(|&b| b == b'\n') else {
        return Vec::new(); // still no complete line — keep carrying
    };
    let rest = carry.split_off(idx + 1);
    let complete = std::mem::replace(carry, rest);
    String::from_utf8_lossy(&complete)
        .lines()
        .map(str::to_owned)
        .collect()
}

fn apply_for_generation(
    store: &SessionStore,
    session_id: &str,
    generation: Option<u64>,
    apply: impl FnOnce(),
) -> bool {
    match generation {
        Some(generation) => store
            .with_generation(session_id, generation, || {
                if store
                    .get(session_id)
                    .is_none_or(|s| s.mode == SessionMode::Stopped)
                {
                    return false;
                }
                apply();
                true
            })
            .unwrap_or(false),
        None => {
            apply();
            true
        }
    }
}

/// Tail a rollout file from the beginning, folding each new line into the stores
/// until the session is gone. Reads any already-written lines first (so a
/// resumed session replays its history into the GUI), then polls for appends by
/// tracking the byte offset.
async fn tail(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: &Path,
    generation: Option<u64>,
) -> anyhow::Result<()> {
    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    // OpenAI's wire never carries dollars; the token totals are cumulative,
    // so the status line prices them via the pricing table.
    acc.estimate_costs();
    // The session is ready for input until a turn starts (the TUI is idle on
    // launch); reflect that so the GUI composer's /message isn't mode-gated away.
    if !apply_for_generation(store, session_id, generation, || {
        store.set_managed_mode(
            session_id,
            SessionMode::Input,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
    }) {
        return Ok(());
    }

    // What the rollout already holds is the past.
    let mut history = Some(store.reading_back(session_id));
    let mut offset: u64 = 0;
    // Bytes of a trailing record caught mid-write (see `drain_complete_lines`).
    let mut carry: Vec<u8> = Vec::new();
    loop {
        // The session vanished (deregistered / exited) — stop tailing.
        if store.get(session_id).is_none()
            || !apply_for_generation(store, session_id, generation, || {})
        {
            break;
        }
        let mut file = match tokio::fs::File::open(path).await {
            Ok(f) => f,
            Err(_) => break, // rollout removed
        };
        let len = file.metadata().await.map(|m| m.len()).unwrap_or(offset);
        if len > offset {
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            // Bound the read to the length we statted so `offset` stays
            // consistent even if the file grows while we read.
            let mut chunk = Vec::with_capacity((len - offset) as usize);
            (&mut file)
                .take(len - offset)
                .read_to_end(&mut chunk)
                .await?;
            offset += chunk.len() as u64;
            for line in drain_complete_lines(&mut carry, &chunk) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(past) = &history {
                        past.entry(&value);
                    }
                    let updates = translate(&value);
                    if !updates.is_empty()
                        && !apply_for_generation(store, session_id, generation, || {
                            apply_updates(
                                store,
                                conv,
                                session_id,
                                updates,
                                &mut cur_mode,
                                &mut acc,
                            );
                        })
                    {
                        return Ok(());
                    }
                }
            }
        }
        history.take();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Ok(())
}

// ── Test support ─────────────────────────────────────────────────────────────

/// Serializes tests that override `CODEX_HOME` — env vars are process-global,
/// so two tests pointing it at their own temp dirs in parallel would see each
/// other's homes mid-test.
#[cfg(test)]
pub(crate) fn codex_home_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// The real `~/.workspacer/codex-threads` dir, exposed for the spawn-route
/// traversal test so it can locate the escape target a `..` id would clobber.
#[cfg(test)]
pub(crate) fn threads_dir_for_test() -> Option<PathBuf> {
    threads_dir()
}

/// Remove a test-recorded session→thread sidecar. `record_thread` has no path
/// seam (it always writes the real `~/.workspacer/codex-threads`), so tests
/// use throwaway uuid session ids and clean up after themselves.
#[cfg(test)]
pub(crate) fn forget_thread(session_id: &str) {
    if let Some(dir) = threads_dir() {
        let _ = std::fs::remove_file(dir.join(format!("{session_id}.json")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(payload: Value) -> Value {
        json!({ "type": "event_msg", "payload": payload })
    }
    fn item(payload: Value) -> Value {
        json!({ "type": "response_item", "payload": payload })
    }

    #[test]
    fn generation_rollout_updates_stop_at_supersession_and_end() {
        let store = SessionStore::new();
        store.register_managed("tail-race", "/", "codex");
        let first = store.claim_generation("tail-race");
        assert!(apply_for_generation(
            &store,
            "tail-race",
            Some(first),
            || {}
        ));
        let second = store.claim_generation("tail-race");
        assert!(!apply_for_generation(
            &store,
            "tail-race",
            Some(first),
            || panic!("stale rollout applied")
        ));
        assert!(apply_for_generation(
            &store,
            "tail-race",
            Some(second),
            || {}
        ));
        assert!(store.deregister_managed("tail-race", second));
        assert!(!apply_for_generation(
            &store,
            "tail-race",
            Some(second),
            || panic!("ended rollout applied")
        ));
        // Ordinary PTY caller preserves its existing behavior.
        assert!(apply_for_generation(&store, "tail-race", None, || {}));
    }

    #[test]
    fn replay_conversation_folds_a_whole_rollout_into_items() {
        use crate::session::conversation::ConversationItem;
        let dir = std::env::temp_dir().join(format!("wks-replay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-07-10-th1.jsonl");
        let lines = [
            item(json!({ "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "hi" }] }))
            .to_string(),
            // What Codex tells the model about its surroundings is not a
            // message anyone wrote.
            item(json!({ "type": "message", "role": "user",
                "content": [{ "type": "input_text",
                    "text": "<environment_context>\n  <cwd>/p</cwd>\n</environment_context>" }] }))
            .to_string(),
            item(json!({ "type": "message", "role": "user",
                "content": [{ "type": "input_text",
                    "text": "# AGENTS.md instructions for /p\n\nBe brief." }] }))
            .to_string(),
            // Non-conversational noise must be skipped, not break the replay.
            json!({ "type": "turn_context", "payload": { "model": "gpt-5-codex" } }).to_string(),
            item(json!({ "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": "OK" }] }))
            .to_string(),
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let items = replay_conversation(&path);
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], ConversationItem::UserMessage { text, .. } if text == "hi"));
        assert!(matches!(&items[1], ConversationItem::AssistantText { text, .. } if text == "OK"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replayed_item_keeps_the_time_its_row_was_written() {
        let mut row = item(json!({ "type": "message", "role": "assistant",
            "content": [{ "type": "output_text", "text": "OK" }] }));
        let time = |row: &Value| {
            serde_json::to_value(&replay_rows(std::iter::once(row.to_string().as_str()))[0])
                .unwrap()["timestamp"]
                .clone()
        };
        row.as_object_mut().unwrap().remove("timestamp");
        assert_eq!(time(&row), Value::Null, "unknown, not now");
        row["timestamp"] = json!("2026-12-24T22:30:33.042Z");
        assert_eq!(time(&row), "2026-12-24T22:30:33.042Z");
    }

    /// Read a row at a time, a rollout replays exactly as its whole text
    /// split into lines did: CRLF rows, blank rows, a bad row, no final
    /// newline; and a file that is not UTF-8 still replays as nothing.
    #[test]
    fn replay_conversation_reads_rows_as_the_whole_text_did() {
        use crate::session::conversation::ConversationItem;
        let dir = std::env::temp_dir().join(format!(
            "wks-replay-rows-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-07-10-rows.jsonl");
        let said = |role: &str, kind: &str, text: &str| {
            item(json!({ "type": "message", "role": role,
                "content": [{ "type": kind, "text": text }] }))
            .to_string()
        };
        let body = format!(
            "{}\r\n\r\n{{not json\n{}\n\n{}",
            said("user", "input_text", "one"),
            said("assistant", "output_text", "two"),
            said("user", "input_text", "three"),
        );
        std::fs::write(&path, &body).unwrap();
        let texts = |items: &[ConversationItem]| -> Vec<String> {
            items
                .iter()
                .map(|item| match item {
                    ConversationItem::UserMessage { text, .. }
                    | ConversationItem::AssistantText { text, .. } => text.clone(),
                    _ => "other".into(),
                })
                .collect()
        };
        let streamed = replay_conversation(&path);
        assert_eq!(texts(&streamed), ["one", "two", "three"]);
        assert_eq!(texts(&streamed), texts(&replay_rows(body.lines())));

        let mut bytes = body.into_bytes();
        bytes.extend_from_slice(b"\n\xff\xfe\n");
        std::fs::write(&path, &bytes).unwrap();
        assert!(replay_conversation(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stopped session's view reads the recent end of a long rollout; a
    /// short one is read whole, exactly as the full replay reads it.
    #[test]
    fn replay_recent_reads_only_the_end_of_a_long_rollout() {
        use crate::session::conversation::ConversationItem;
        let dir = std::env::temp_dir().join(format!(
            "wks-replay-recent-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-07-10-th2.jsonl");
        let said = |role: &str, kind: &str, text: &str| {
            item(json!({ "type": "message", "role": role,
                "content": [{ "type": kind, "text": text }] }))
            .to_string()
        };
        let short = [
            said("user", "input_text", "first"),
            said("assistant", "output_text", "OK"),
        ];
        std::fs::write(&path, short.join("\n")).unwrap();
        // Without the replay's own timestamps (these rows carry none).
        let said_in = |items: &[ConversationItem]| -> Vec<String> {
            items
                .iter()
                .map(|item| match item {
                    ConversationItem::UserMessage { text, .. } => format!("user: {text}"),
                    ConversationItem::AssistantText { text, .. } => format!("assistant: {text}"),
                    _ => "other".into(),
                })
                .collect()
        };
        assert_eq!(
            said_in(&replay_recent(&path).items),
            ["user: first", "assistant: OK"]
        );
        assert_eq!(
            said_in(&replay_recent(&path).items),
            said_in(&replay_conversation(&path))
        );

        // Past the tail: the oldest rows are left unread, the newest kept.
        let filler = "x".repeat(1024 * 1024);
        let mut long = vec![said("user", "input_text", "first")];
        long.extend((0..10).map(|_| said("assistant", "output_text", &filler)));
        long.push(said("user", "input_text", "last"));
        std::fs::write(&path, long.join("\n")).unwrap();
        let whole = replay_conversation(&path);
        let recent = replay_recent(&path);
        assert!(!recent.whole, "a tail is marked as one");
        let recent = recent.items;
        assert!(matches!(&whole[0], ConversationItem::UserMessage { text, .. } if text == "first"));
        assert!(recent.len() < whole.len() && recent.len() >= 7);
        assert!(!matches!(&recent[0], ConversationItem::UserMessage { .. }));
        assert!(
            matches!(recent.last(), Some(ConversationItem::UserMessage { text, .. }) if text == "last")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where the tail starts is a byte count, not a row or a character. A
    /// cut inside a multi-byte character costs only the row it lands in, and
    /// a tool output whose call lies before the cut is still shown (each row
    /// translates on its own), with every later row whole.
    #[test]
    fn replay_recent_survives_a_cut_inside_a_character_and_before_a_tool_output() {
        use crate::session::conversation::ConversationItem;
        let dir = std::env::temp_dir().join(format!(
            "wks-replay-cut-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-07-12-th3.jsonl");
        let said = |role: &str, kind: &str, text: &str| {
            item(json!({ "type": "message", "role": role,
                "content": [{ "type": kind, "text": text }] }))
            .to_string()
        };
        let call = item(
            json!({ "type": "function_call", "name": "shell", "call_id": "c1",
            "arguments": "{\"command\":[\"ls\"]}" }),
        )
        .to_string();
        let output =
            item(json!({ "type": "function_call_output", "call_id": "c1", "output": "listed" }))
                .to_string();
        let after = [
            output,
            said("assistant", "output_text", "résumé: 日本語 ✓"),
            said("user", "input_text", "dernière — ça va ?"),
        ]
        .join("\n");
        // A row of three-byte characters, long enough that the tail's first
        // byte falls inside it whatever the exact lengths around it. Try
        // each alignment: one of any three consecutive offsets splits one.
        for pad in 0..3 {
            let wide = "語".repeat((RECENT_TAIL_BYTES as usize) / 3);
            let lines = [
                said("user", "input_text", "first"),
                call.clone(),
                said(
                    "assistant",
                    "output_text",
                    &format!("{}{wide}", "x".repeat(pad)),
                ),
                after.clone(),
            ];
            std::fs::write(&path, lines.join("\n")).unwrap();
            let len = std::fs::metadata(&path).unwrap().len();
            assert!(
                len > RECENT_TAIL_BYTES,
                "the rollout is longer than the tail"
            );
            let cut = (len - RECENT_TAIL_BYTES) as usize;
            let recent = replay_recent(&path);
            assert!(!recent.whole);
            if pad == 0 {
                // The fixture does what it says: the cut is inside the wide
                // row, after the call it orphans.
                let wide_row_starts = lines[0].len() + 1 + lines[1].len() + 1;
                assert!(cut > wide_row_starts && cut < len as usize - after.len());
            }
            // The row the cut landed in is gone; everything after it is whole.
            let items = recent.items;
            assert_eq!(items.len(), 3, "pad {pad}: {items:?}");
            assert!(
                matches!(&items[0], ConversationItem::ToolResult { content, .. } if content == "listed"),
                "pad {pad}: the output outlives its call: {:?}",
                items[0]
            );
            assert!(
                matches!(&items[1], ConversationItem::AssistantText { text, .. } if text == "résumé: 日本語 ✓")
            );
            assert!(
                matches!(&items[2], ConversationItem::UserMessage { text, .. } if text == "dernière — ça va ?")
            );
        }
        // And some alignment did split a character (else this proves less).
        let split = (0..3).any(|pad| {
            let wide = "語".repeat((RECENT_TAIL_BYTES as usize) / 3);
            let lines = [
                said("user", "input_text", "first"),
                call.clone(),
                said(
                    "assistant",
                    "output_text",
                    &format!("{}{wide}", "x".repeat(pad)),
                ),
                after.clone(),
            ];
            let bytes = lines.join("\n").into_bytes();
            let cut = bytes.len() - RECENT_TAIL_BYTES as usize;
            std::str::from_utf8(&bytes[cut..]).is_err()
        });
        assert!(split, "one of three alignments cuts inside a character");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_thread_sidecar_roundtrip_and_rollout_lookup() {
        // The whole restart-durability/resume contract hangs on two wire
        // conventions: the `{"thread_id": …}` sidecar shape and the
        // `-<thread>.jsonl` rollout filename suffix. Drift on either side is
        // silent (spawn.rs only warns), so pin both here.
        let _env = codex_home_test_lock();

        // record_thread → thread_for roundtrip (real ~/.workspacer sidecar dir,
        // throwaway uuid ids — see `forget_thread`).
        let sid = format!("wks-rollout-test-{}", uuid::Uuid::new_v4());
        record_thread(&sid, "th-1");
        assert_eq!(thread_for(&sid).as_deref(), Some("th-1"));
        let unknown = format!("wks-rollout-test-{}", uuid::Uuid::new_v4());
        assert!(
            thread_for(&unknown).is_none(),
            "unknown session has no thread"
        );

        // A malformed sidecar must read as "no thread", not panic.
        let sid_bad = format!("wks-rollout-test-{}", uuid::Uuid::new_v4());
        let dir = threads_dir().expect("threads dir");
        std::fs::write(dir.join(format!("{sid_bad}.json")), "not json {").unwrap();
        assert!(thread_for(&sid_bad).is_none(), "malformed sidecar is None");

        // The access level shares the file: neither write drops the other.
        assert_eq!(access_for(&sid), None);
        record_access(&sid, Some(CodexAccess::Workspace));
        assert_eq!(access_for(&sid), Some(CodexAccess::Workspace));
        record_thread(&sid, "th-1b");
        assert_eq!(access_for(&sid), Some(CodexAccess::Workspace));
        assert_eq!(thread_for(&sid).as_deref(), Some("th-1b"));
        record_access(&sid, None);
        assert_eq!(access_for(&sid), None);
        assert_eq!(thread_for(&sid).as_deref(), Some("th-1b"));

        // rollout_for_thread under a temp CODEX_HOME (the env seam at
        // `codex_home`): the filename suffix `-<thread>.jsonl` is the lookup key.
        let home =
            std::env::temp_dir().join(format!("wks-codex-home-test-{}", uuid::Uuid::new_v4()));
        let day = home.join("sessions").join("2026").join("07").join("10");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-2026-07-10-th-1.jsonl");
        std::fs::write(&rollout, "").unwrap();
        let prev = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", &home);

        assert_eq!(
            rollout_for_thread("th-1").as_deref(),
            Some(rollout.as_path())
        );
        assert!(rollout_for_thread("th-2").is_none(), "no rollout for th-2");
        // A remembered path is checked before it is served: once the file is
        // gone the lookup walks again and finds a newer day's copy.
        let newer = home.join("sessions").join("2026").join("07").join("11");
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::remove_file(&rollout).unwrap();
        let moved = newer.join("rollout-2026-07-11-th-1.jsonl");
        std::fs::write(&moved, "").unwrap();
        assert_eq!(rollout_for_thread("th-1").as_deref(), Some(moved.as_path()));

        // What the thread's last turn ran at.
        assert_eq!(last_turn_access("th-1"), None);
        let turn = |sandbox: &str, approval: &str| {
            json!({"type":"turn_context","payload":{"approval_policy":approval,
                "sandbox_policy":{"type":sandbox}}})
            .to_string()
        };
        let mut rows = String::new();
        for (sandbox, approval, level) in [
            ("read-only", "on-request", CodexAccess::ReadOnly),
            ("workspace-write", "on-request", CodexAccess::Ask),
            ("workspace-write", "never", CodexAccess::Workspace),
            ("danger-full-access", "never", CodexAccess::Full),
        ] {
            rows += &format!("{}\n{{\"type\":\"event_msg\"}}\n", turn(sandbox, approval));
            std::fs::write(&moved, &rows).unwrap();
            assert_eq!(last_turn_access("th-1"), Some(level));
        }

        match prev {
            Some(v) => std::env::set_var("CODEX_HOME", v),
            None => std::env::remove_var("CODEX_HOME"),
        }
        forget_thread(&sid);
        forget_thread(&sid_bad);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn non_conversational_lines_are_ignored() {
        assert!(
            translate(&json!({ "type": "session_meta", "payload": { "cwd": "/x" } })).is_empty()
        );
        assert!(translate(&json!({ "type": "turn_context", "payload": {} })).is_empty());
        // reasoning items are not surfaced
        assert!(translate(&item(json!({ "type": "reasoning", "summary": [] }))).is_empty());
        // event_msg messages are dropped (the same text comes via response_item)
        assert!(translate(&ev(json!({ "type": "agent_message", "message": "dup" }))).is_empty());
        assert!(translate(&ev(json!({ "type": "user_message", "message": "dup" }))).is_empty());
    }

    #[test]
    fn task_started_completed_map_to_busy_idle() {
        assert_eq!(
            translate(&ev(json!({ "type": "task_started" }))),
            vec![AgentUpdate::Busy]
        );
        assert_eq!(
            translate(&ev(json!({ "type": "task_complete" }))),
            vec![AgentUpdate::Idle]
        );
    }

    #[test]
    fn response_item_messages_map_to_text() {
        assert_eq!(
            translate(&item(json!({ "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "hi" }] }))),
            vec![AgentUpdate::UserText("hi".into())]
        );
        assert_eq!(
            translate(&item(json!({ "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": "OK" }] }))),
            vec![AgentUpdate::AssistantText("OK".into())]
        );
        // system/developer messages and empty content are not conversation
        assert!(translate(&item(json!({ "type": "message", "role": "system",
            "content": [{ "type": "text", "text": "rules" }] })))
        .is_empty());
        assert!(translate(&item(
            json!({ "type": "message", "role": "assistant", "content": [] })
        ))
        .is_empty());
    }

    #[test]
    fn function_call_maps_to_tool_use_with_parsed_args() {
        assert_eq!(
            translate(&item(json!({ "type": "function_call", "name": "shell",
                "call_id": "c1", "arguments": "{\"command\":\"ls\"}" }))),
            vec![AgentUpdate::ToolUse {
                id: "c1".into(),
                name: "shell".into(),
                input: json!({ "command": "ls" }),
            }]
        );
    }

    #[test]
    fn update_plan_function_call_yields_plan_and_tool_use() {
        use crate::session::state::PlanStatus;
        let v = item(
            json!({ "type": "function_call", "name": "update_plan", "call_id": "c1",
            "arguments": "{\"explanation\":\"go\",\"plan\":[{\"step\":\"a\",\"status\":\"completed\"},{\"step\":\"b\",\"status\":\"in_progress\"}]}" }),
        );
        let updates = translate(&v);
        // A plan update PLUS the tool card (parallel to Claude's TodoWrite).
        assert_eq!(updates.len(), 2);
        match &updates[0] {
            AgentUpdate::Plan(plan) => {
                assert_eq!(plan.steps.len(), 2);
                assert_eq!(plan.steps[0].status, PlanStatus::Completed);
                assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
            }
            other => panic!("expected Plan first, got {other:?}"),
        }
        assert!(matches!(&updates[1], AgentUpdate::ToolUse { name, .. } if name == "update_plan"));
    }

    #[test]
    fn function_call_output_maps_to_tool_result() {
        assert_eq!(
            translate(&item(
                json!({ "type": "function_call_output", "call_id": "c1", "output": "done" })
            )),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c1".into(),
                content: "done".into(),
                is_error: false
            }]
        );
        // object output with a success=false flag is an error
        assert_eq!(
            translate(&item(
                json!({ "type": "function_call_output", "call_id": "c2",
                "output": { "content": "boom", "success": false } })
            )),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c2".into(),
                content: "boom".into(),
                is_error: true
            }]
        );
    }

    #[test]
    fn custom_apply_patch_call_yields_path_and_diff() {
        // The shape Codex ≥0.14x actually writes: a custom_tool_call whose
        // `input` is the raw patch text.
        let patch =
            "*** Begin Patch\n*** Update File: app/models/user.rb\n@@\n-old\n+new\n*** End Patch";
        let v = item(json!({ "type": "custom_tool_call", "name": "apply_patch",
            "call_id": "c9", "input": patch, "status": "completed" }));
        assert_eq!(
            translate(&v),
            vec![AgentUpdate::ToolUse {
                id: "c9".into(),
                name: "apply_patch".into(),
                input: json!({ "diff": patch, "path": "app/models/user.rb" }),
            }]
        );
    }

    #[test]
    fn custom_apply_patch_multi_file_lists_all_paths() {
        let patch = "*** Begin Patch\n*** Add File: a.rs\n+x\n*** Delete File: b.rs\n*** End Patch";
        let v = item(json!({ "type": "custom_tool_call", "name": "apply_patch",
            "call_id": "c10", "input": patch }));
        match &translate(&v)[0] {
            AgentUpdate::ToolUse { input, .. } => {
                assert_eq!(input["path"], "a.rs");
                assert_eq!(input["paths"], json!(["a.rs", "b.rs"]));
                assert_eq!(input["diff"], patch);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn function_call_apply_patch_normalizes_wrapped_patch_text() {
        // Some builds route apply_patch through a function_call whose JSON
        // arguments wrap the patch under `input`.
        let v = item(
            json!({ "type": "function_call", "name": "apply_patch", "call_id": "c11",
            "arguments": "{\"input\":\"*** Begin Patch\\n*** Update File: src/x.ts\\n@@\\n+hi\\n*** End Patch\"}" }),
        );
        match &translate(&v)[0] {
            AgentUpdate::ToolUse { name, input, .. } => {
                assert_eq!(name, "apply_patch");
                assert_eq!(input["path"], "src/x.ts");
                assert!(input["diff"].as_str().unwrap().contains("+hi"));
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn custom_tool_call_output_unwraps_json_envelope() {
        // The output string itself encodes {"output": …, "metadata": {exit_code}}.
        let v = item(json!({ "type": "custom_tool_call_output", "call_id": "c9",
            "output": "{\"output\":\"Success. Updated the following files:\\nM app/models/user.rb\\n\",\"metadata\":{\"exit_code\":0,\"duration_seconds\":0.0}}" }));
        assert_eq!(
            translate(&v),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c9".into(),
                content: "Success. Updated the following files:\nM app/models/user.rb\n".into(),
                is_error: false,
            }]
        );
        // Non-zero exit_code in the envelope flags the error.
        let err = item(json!({ "type": "custom_tool_call_output", "call_id": "c12",
            "output": "{\"output\":\"boom\",\"metadata\":{\"exit_code\":1}}" }));
        assert_eq!(
            translate(&err),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c12".into(),
                content: "boom".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn function_call_output_plain_json_string_passes_through_verbatim() {
        // An MCP / generic function tool may legitimately answer with a JSON
        // object *string*. It is NOT the codex exec envelope (no `output` +
        // `metadata`), so it must be shown verbatim — not flattened to one
        // field, and a `success: false` field inside it must not be read as a
        // tool failure.
        let payload = "{\"success\":false,\"reason\":\"no deploy yet\"}";
        let v = item(json!({ "type": "function_call_output", "call_id": "c20",
            "output": payload }));
        assert_eq!(
            translate(&v),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c20".into(),
                content: payload.into(),
                is_error: false,
            }]
        );
        // A JSON string with a `text` field is still not the envelope: keep the
        // full payload, don't collapse it to the `text` field.
        let rich = "{\"text\":\"3 issues\",\"issues\":[1,2,3]}";
        let v = item(json!({ "type": "function_call_output", "call_id": "c21",
            "output": rich }));
        assert_eq!(
            translate(&v),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c21".into(),
                content: rich.into(),
                is_error: false,
            }]
        );
    }

    #[test]
    fn drain_complete_lines_reassembles_record_split_across_reads() {
        // Simulates the tailer's poll catching a JSONL record mid-write: the
        // first read ends inside the record, the second delivers the rest. The
        // record must come out whole, exactly once.
        let record = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"OK"}]}}"#;
        let full = format!("{record}\n");
        let (a, b) = full.as_bytes().split_at(30);

        let mut carry = Vec::new();
        assert!(
            drain_complete_lines(&mut carry, a).is_empty(),
            "no complete line yet"
        );
        let lines = drain_complete_lines(&mut carry, b);
        assert_eq!(lines, vec![record.to_string()]);
        assert!(carry.is_empty(), "nothing left carried");

        // And the reassembled line parses + translates like any other.
        let value: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(
            translate(&value),
            vec![AgentUpdate::AssistantText("OK".into())]
        );
    }

    #[test]
    fn drain_complete_lines_survives_read_boundary_inside_utf8_char() {
        // The read boundary lands inside a multi-byte character ("é" = 2 bytes).
        // The old read_line-based tailer returned InvalidData here and died for
        // the rest of the session; the byte carry must reassemble it losslessly.
        let full = "{\"k\":\"café\"}\n".as_bytes().to_vec();
        let split = full.iter().position(|&b| b == 0xC3).unwrap() + 1; // mid-'é'
        let (a, b) = full.split_at(split);

        let mut carry = Vec::new();
        assert!(drain_complete_lines(&mut carry, a).is_empty());
        assert_eq!(
            drain_complete_lines(&mut carry, b),
            vec!["{\"k\":\"café\"}".to_string()]
        );
    }

    #[test]
    fn drain_complete_lines_handles_multiple_lines_and_trailing_partial() {
        let mut carry = Vec::new();
        let lines = drain_complete_lines(&mut carry, b"{\"a\":1}\n{\"b\":2}\n{\"c\"");
        assert_eq!(
            lines,
            vec!["{\"a\":1}".to_string(), "{\"b\":2}".to_string()]
        );
        assert_eq!(carry, b"{\"c\"");
        assert_eq!(
            drain_complete_lines(&mut carry, b":3}\n"),
            vec!["{\"c\":3}".to_string()]
        );
    }

    #[test]
    fn paths_eq_tolerates_separators_and_trailing_slash() {
        assert!(paths_eq("/work/repo", "/work/repo/"));
        assert!(paths_eq("C:\\work\\repo", "C:/work/repo"));
        assert!(!paths_eq("/work/repo", "/work/other"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_eq_is_case_insensitive_on_windows() {
        assert!(paths_eq("C:\\Work\\Repo", "c:/work/repo"));
    }

    #[test]
    fn token_count_context_comes_from_last_not_cumulative() {
        // `total_token_usage` is cumulative across the session; the context
        // meter must read `last_token_usage` (what the latest request actually
        // held) or it pins at 100% within a few turns.
        let e = ev(json!({
            "type": "token_count",
            "info": { "total_token_usage": { "input_tokens": 4402946, "output_tokens": 40196, "total_tokens": 4443142 },
                      "last_token_usage": { "input_tokens": 132153, "output_tokens": 399, "total_tokens": 132552 },
                      "model_context_window": 258400 },
            "rate_limits": {
                "primary": { "used_percent": 19.0, "window_minutes": 300, "resets_at": 1783121345 },
                "secondary": { "used_percent": 3.0, "window_minutes": 10080, "resets_at": 1783708145 } }
        }));
        assert_eq!(
            translate(&e),
            vec![
                AgentUpdate::Usage {
                    model: None,
                    input_tokens: Some(4402946),
                    output_tokens: Some(40196),
                    cached_input_tokens: None,
                    cost_usd: None,
                    // last's input side — output/reasoning don't carry forward.
                    context_tokens: Some(132153),
                    context_window: Some(258400),
                },
                AgentUpdate::ApiRequest {
                    at_ms: None,
                    message_id: None,
                    ttl_seconds: None,
                    context_tokens: 132153,
                    model: None,
                },
                AgentUpdate::RateLimits {
                    five_hour_pct: Some(19.0),
                    five_hour_resets_at: Some(1783121345),
                    // Codex reports each window's own length; it rides through so a
                    // client can say "5 hours" instead of assuming the slot's name.
                    five_hour_window_minutes: Some(300),
                    seven_day_pct: Some(3.0),
                    seven_day_resets_at: Some(1783708145),
                    seven_day_window_minutes: Some(10_080),
                    monthly_pct: None,
                    monthly_resets_at: None,
                    monthly_window_minutes: None,
                },
            ]
        );
    }

    #[test]
    fn token_count_without_last_never_uses_cumulative_totals_as_context() {
        let e = ev(json!({
            "type": "token_count",
            "info": { "total_token_usage": { "input_tokens": 1000, "output_tokens": 200, "total_tokens": 1200 },
                      "model_context_window": 272000 }
        }));
        assert_eq!(
            translate(&e),
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(1000),
                output_tokens: Some(200),
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: None,
                context_window: Some(272000),
            }]
        );
    }

    #[test]
    fn token_count_carries_cached_input_subset() {
        // The rollout's `total_token_usage` reports a cached-read subset of the
        // cumulative input (snake_case `cached_input_tokens`). The cost estimate
        // bills that subset at the ~10x-cheaper cached rate, so the tailer MUST
        // surface it — dropping it (cached_input_tokens: None) over-bills the
        // whole cumulative input at the full rate. This is the same field the
        // live app-server path (codex.rs) already forwards.
        let e = ev(json!({
            "type": "token_count",
            "info": { "total_token_usage": {
                          "input_tokens": 1_000_000,
                          "cached_input_tokens": 900_000,
                          "output_tokens": 0,
                          "total_tokens": 1_000_000 },
                      "last_token_usage": { "input_tokens": 132153, "output_tokens": 399, "total_tokens": 132552 },
                      "model_context_window": 258400 }
        }));
        assert_eq!(
            translate(&e),
            vec![
                AgentUpdate::Usage {
                    model: None,
                    input_tokens: Some(1_000_000),
                    output_tokens: Some(0),
                    cached_input_tokens: Some(900_000),
                    cost_usd: None,
                    context_tokens: Some(132153),
                    context_window: Some(258400),
                },
                AgentUpdate::ApiRequest {
                    at_ms: None,
                    message_id: None,
                    ttl_seconds: None,
                    context_tokens: 132153,
                    model: None,
                }
            ]
        );
    }

    #[test]
    fn a_token_count_request_ran_when_its_row_says() {
        let mut e = ev(json!({
            "type": "token_count",
            "info": { "total_token_usage": { "input_tokens": 10, "output_tokens": 1 },
                      "last_token_usage": { "input_tokens": 9_000 } }
        }));
        e["timestamp"] = json!("2026-10-07T10:00:00.000Z");
        let at = translate(&e).into_iter().find_map(|u| match u {
            AgentUpdate::ApiRequest { at_ms, .. } => at_ms,
            _ => None,
        });
        assert_eq!(at, Some(1_791_367_200_000));
    }

    #[test]
    fn a_rollout_names_every_model_its_thread_ran_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let ran = |model: &str| json!({ "type": "turn_context", "payload": { "model": model } });
        let said = json!({ "type": "response_item", "payload": { "text": "turn_context", "model": "no" } });
        std::fs::write(
            &path,
            format!(
                "{}\n{said}\nnot json\n{}\n",
                ran("gpt-5.6"),
                ran("gpt-5-codex")
            ),
        )
        .unwrap();
        let models: Vec<_> = models_in(&path).unwrap().into_iter().collect();
        assert_eq!(models, ["gpt-5-codex", "gpt-5.6"]);
    }

    #[test]
    fn turn_context_yields_model() {
        let v = json!({ "type": "turn_context", "payload": { "model": "gpt-5.5", "cwd": "/w" } });
        assert_eq!(
            translate(&v),
            vec![AgentUpdate::Usage {
                model: Some("gpt-5.5".into()),
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: None,
                context_window: None,
            }]
        );
    }

    fn meta_line(cwd: &str) -> String {
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"cwd":cwd,"instructions":"x".repeat(64)}})
        )
    }

    #[test]
    fn rollout_cwd_reads_only_the_first_line() {
        let dir = std::env::temp_dir().join(format!("wks-rollout-cwd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-a.jsonl");
        // Everything after the first line is irrelevant — here not even UTF-8,
        // which a whole-file read_to_string would have choked on.
        let mut bytes = format!("\n{}", meta_line("/w/a")).into_bytes();
        bytes.extend(std::iter::repeat_n(0xff, 1 << 20));
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(rollout_cwd(&path), (Some("/w/a".into()), true));
        // A first line still being written is not final.
        std::fs::write(&path, r#"{"type":"session_meta","payload":{"cwd":"/w"#).unwrap();
        assert_eq!(rollout_cwd(&path), (None, false));
        // A complete line that is not session_meta is final.
        std::fs::write(&path, "{\"type\":\"event_msg\"}\n").unwrap();
        assert_eq!(rollout_cwd(&path), (None, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn day_dirs_span_the_utc_day_either_side() {
        let root = Path::new("/s");
        // 2026-10-23T00:30Z: local time anywhere is the 22nd, 23rd or 24th.
        let since = std::time::UNIX_EPOCH + Duration::from_secs(1_792_715_400);
        let dirs = day_dirs(root, since, since + Duration::from_secs(60));
        assert_eq!(
            dirs,
            ["22", "23", "24"]
                .iter()
                .map(|d| root.join("2026").join("10").join(d))
                .collect::<Vec<_>>()
        );
        // Polling across midnight adds the new day's neighbour.
        let dirs = day_dirs(root, since, since + Duration::from_secs(86_400));
        assert_eq!(
            dirs.last().unwrap(),
            &root.join("2026").join("10").join("25")
        );
    }

    #[test]
    fn discovery_finds_a_rollout_in_todays_dir_and_skips_old_days() {
        let root = std::env::temp_dir().join(format!("wks-rollout-scan-{}", uuid::Uuid::new_v4()));
        let since = std::time::SystemTime::now();
        let cutoff = since - Duration::from_secs(5);
        let today = day_dirs(&root, since, since)[1].clone();
        std::fs::create_dir_all(&today).unwrap();
        let other = today.join("rollout-1-other.jsonl");
        std::fs::write(&other, meta_line("/w/other")).unwrap();
        let mine = today.join("rollout-2-mine.jsonl");
        std::fs::write(&mine, meta_line("/w/mine/")).unwrap();
        let mut rejected = std::collections::HashSet::new();
        assert_eq!(
            scan_for_rollout(&root, "/w/mine", since, cutoff, false, &mut rejected).as_deref(),
            Some(mine.as_path())
        );
        // Another session's rollout is read once, then never opened again.
        std::fs::remove_file(&mine).unwrap();
        assert!(scan_for_rollout(&root, "/w/mine", since, cutoff, false, &mut rejected).is_none());
        assert!(rejected.contains(&other));

        // A fresh file in a long-past day dir is outside the day scan; only the
        // periodic full walk sees it.
        let old = root.join("2020").join("01").join("01");
        std::fs::create_dir_all(&old).unwrap();
        let stray = old.join("rollout-3-mine.jsonl");
        std::fs::write(&stray, meta_line("/w/mine")).unwrap();
        assert!(scan_for_rollout(&root, "/w/mine", since, cutoff, false, &mut rejected).is_none());
        assert_eq!(
            scan_for_rollout(&root, "/w/mine", since, cutoff, true, &mut rejected).as_deref(),
            Some(stray.as_path())
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
