//! Codex's rollouts: where they are, which one is a session's, and following
//! that of a Codex terminal.
//!
//! A Codex TUI in a plain PTY has no other structured channel: it writes its
//! session to `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<thread>.jsonl`
//! as it goes. We find that file (the newest whose `session_meta.cwd` matches,
//! written right after the spawn) and follow it: what was said goes into the
//! chat ([`CodexFile`]), and mode, usage and plan through the [`AgentUpdate`]s
//! the app-server driver emits too.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use directories::BaseDirs;
use serde_json::Value;
use tokio::sync::oneshot;
use workspacer_kernel::CodexAccess;

use super::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::{CodexFile, Following, ReadsAlong};
use crate::session::state::{PendingOwner, PendingWrite, SessionMode};
use crate::session::{ConversationStore, SessionStore};

/// What one rollout line says of the session's state. Its chat is read by
/// [`CodexFile`].
///
/// `event_msg` has busy, idle and usage, `turn_context` the model, and Codex's
/// plan tool is a function call named `update_plan`.
pub fn translate(value: &Value) -> Vec<AgentUpdate> {
    match value.get("type").and_then(Value::as_str) {
        Some("response_item") => plan_of(&value["payload"]).into_iter().collect(),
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

fn plan_of(call: &Value) -> Option<AgentUpdate> {
    if call["type"] != "function_call" || call["name"] != "update_plan" {
        return None;
    }
    let plan: Value = serde_json::from_str(call["arguments"].as_str()?).ok()?;
    super::plan_from_value(&plan).map(AgentUpdate::Plan)
}

fn translate_event_msg(payload: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    match payload.get("type").and_then(Value::as_str).unwrap_or("") {
        "task_started" => out.push(AgentUpdate::Busy),
        "task_complete" | "turn_aborted" => out.push(AgentUpdate::Idle),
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
        _ => {}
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

/// Where Codex keeps rollouts in its home, and those of archived threads.
const ROLLOUT_DIRS: [&str; 2] = ["sessions", "archived_sessions"];

/// The homes that sessions were given by their profile.
static OTHER_HOMES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn note_home(home: &str) {
    let mut homes = OTHER_HOMES.lock().unwrap_or_else(|p| p.into_inner());
    let home = PathBuf::from(home);
    if home.is_absolute() && !homes.contains(&home) {
        homes.push(home);
    }
}

fn codex_homes() -> Vec<PathBuf> {
    let others = OTHER_HOMES.lock().unwrap_or_else(|p| p.into_inner());
    let mut homes = others.clone();
    homes.retain(|home| Some(home) != codex_home().as_ref());
    homes.splice(0..0, codex_home());
    homes
}

/// Persist the home this session's profile gave it, if it is not Codex's own.
pub fn record_home(session_id: &str, home: Option<&str>) {
    if let Some(home) = home {
        note_home(home);
    }
    write_sidecar(session_id, "home", home);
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

/// Read the `session_meta` of a rollout file, its first JSON line: that line
/// only, through a bounded reader, never the whole (growing) file. The flag
/// says whether the answer is final: the line was complete, so a later read of
/// the same file cannot change it.
fn rollout_meta(path: &Path) -> (Option<Value>, bool) {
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
    let Ok(mut row) = serde_json::from_slice::<Value>(&line) else {
        return (None, complete);
    };
    let meta = (row["type"] == "session_meta").then(|| row["payload"].take());
    (meta, complete)
}

/// The folder a rollout's session ran in; and as with [`rollout_meta`].
fn rollout_cwd(path: &Path) -> (Option<String>, bool) {
    let (meta, complete) = rollout_meta(path);
    let cwd = meta.and_then(|meta| Some(meta["cwd"].as_str()?.to_owned()));
    (cwd, complete)
}

/// The rollouts of the subagents in the one at `main`, and of theirs, by their
/// threads (blocking). A call that starts an agent answers with its thread, and
/// the agent's own rollout says whose child it is.
pub(crate) fn child_rollouts(main: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut next = thread_in(main).map(|thread| (thread, main.to_owned()));
    let mut at = 0;
    while let Some((parent, path)) = next.take() {
        for (thread, path) in agents_named_in(&path) {
            if thread == parent || found.iter().any(|(known, _)| *known == thread) {
                continue;
            }
            let (meta, _) = rollout_meta(&path);
            let spawned = meta.unwrap_or_default();
            let of = &spawned["source"]["subagent"]["thread_spawn"]["parent_thread_id"];
            if *of == parent {
                found.push((thread, path));
            }
        }
        next = found.get(at).cloned();
        at += 1;
    }
    found
}

/// The threads other than its own that the rollout at `path` names as agents,
/// with their rollouts.
fn agents_named_in(path: &Path) -> Vec<(String, PathBuf)> {
    let rollout = |thread: String| rollout_for_thread(&thread).map(|path| (thread, path));
    let threads = threads_named_in(path).into_iter();
    threads.filter_map(rollout).collect()
}

/// Those threads. What was read of a file is kept: it only grows.
fn threads_named_in(path: &Path) -> Vec<String> {
    use std::io::{BufRead, Seek, SeekFrom};
    /// A rollout, how much of it was read, and the agents there.
    type Read = (PathBuf, u64, Vec<String>);
    static READ: Mutex<Vec<Read>> = Mutex::new(Vec::new());
    const KEPT: usize = 64;

    let known = |read: &Read| read.0 == path;
    let mut kept = READ.lock().unwrap_or_else(|p| p.into_inner());
    let before = kept.iter().position(known).map(|at| kept.remove(at));
    drop(kept);
    let len = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let (_, mut end, mut threads) = before
        .filter(|(_, end, _)| *end <= len)
        .unwrap_or_else(|| (path.to_owned(), 0, Vec::new()));
    if end < len {
        let read = std::fs::File::open(path).and_then(|mut file| {
            file.seek(SeekFrom::Start(end))?;
            let mut reader = std::io::BufReader::new(file);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
                end += line.len() as u64;
                for thread in agents_named(&line) {
                    if !threads.contains(&thread) {
                        threads.push(thread);
                    }
                }
                line.clear();
            }
            Ok(())
        });
        if let Err(err) = read {
            tracing::warn!(?err, path = %path.display(), "a rollout could not be searched for subagents");
        }
    }
    let mut kept = READ.lock().unwrap_or_else(|p| p.into_inner());
    kept.retain(|read| !known(read));
    if kept.len() == KEPT {
        kept.remove(0);
    }
    kept.push((path.to_owned(), end, threads.clone()));
    drop(kept);
    threads
}

/// The agents a line's call started: `{"agent_id": …}` is its output, and
/// newer versions also list them (`receiver_thread_ids`).
fn agents_named(line: &[u8]) -> Vec<String> {
    let says = |word: &str| memchr::memmem::find(line, word.as_bytes()).is_some();
    if !says("agent_id") && !says("receiver_thread_ids") {
        return Vec::new();
    }
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let payload = &row["payload"];
    let output = payload["output"].as_str();
    let output: Value = output
        .and_then(|output| serde_json::from_str(output).ok())
        .unwrap_or_default();
    let listed = payload["item"]["receiver_thread_ids"].as_array();
    let listed = listed.into_iter().flatten();
    std::iter::once(&output["agent_id"])
        .chain(listed)
        .filter_map(|id| Some(id.as_str()?.to_owned()))
        .collect()
}

// ── Session ↔ thread persistence (restart durability + resume) ──────────────
//
// Which thread a session is on, in a tiny sidecar, so that a later engine finds
// its rollout and resumes the same thread. (Not in the SQLite sessions table:
// this is one provider's own.)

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
    static WRITING: Mutex<()> = Mutex::new(());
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

/// A terminal starts that is not on the session's thread: it begins one of its
/// own with its first message. Until then a resume goes on with this one.
fn leave_thread(session_id: &str) {
    write_sidecar(session_id, "left", thread_for(session_id).as_deref());
}

/// The rollout a session's running terminal is on, if it is known.
fn rollout_of_terminal(session_id: &str) -> Option<PathBuf> {
    rollout_for_session(session_id).filter(|_| thread_for(session_id) != left_thread(session_id))
}

fn left_thread(session_id: &str) -> Option<String> {
    let left = read_sidecar(session_id).remove("left")?;
    Some(left.as_str()?.to_owned())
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
    let recorded = read_sidecar(session_id);
    let text = |key: &str| recorded.get(key).and_then(Value::as_str);
    if let Some(home) = text("home") {
        note_home(home);
    }
    text("thread_id").map(str::to_owned)
}

/// The rollout of a session's thread.
pub fn rollout_for_session(session_id: &str) -> Option<PathBuf> {
    rollout_for_thread(&thread_for(session_id)?)
}

/// The rollout of a session: of the thread it is on, or if none is known, of
/// the one whose rollout was `recorded` for it.
pub fn rollout_of(session_id: &str, recorded: Option<&Path>) -> Option<PathBuf> {
    rollout_for_session(session_id).or_else(|| rollout_for_thread(&thread_in(recorded?)?))
}

/// The thread of a session, whose rollout was last known to be `recorded`.
pub(crate) fn thread_of(session_id: &str, recorded: Option<&Path>) -> Option<String> {
    thread_for(session_id).or_else(|| thread_in(recorded?))
}

/// Whether a folder of rollouts cannot be read now, or a rollout that has one
/// of `threads` in its name, or of an agent that they or `mains` started
/// (blocking).
/// All who look for a rollout leave those out.
pub(crate) fn is_shut(mains: &[PathBuf], mut threads: Vec<String>) -> bool {
    threads.retain(|thread| !thread.is_empty());
    // Agents start agents, too.
    let mut next = mains.to_vec();
    let found = threads
        .iter()
        .filter_map(|thread| rollout_for_thread(thread));
    next.extend(found.collect::<Vec<_>>());
    while let Some(path) = next.pop() {
        for thread in threads_named_in(&path) {
            if !thread.is_empty() && !threads.contains(&thread) {
                next.extend(rollout_for_thread(&thread));
                threads.push(thread);
            }
        }
    }
    if threads.iter().any(|thread| not_unpacked(thread).is_some()) {
        return true;
    }
    let is_gone = |err: &std::io::Error| err.kind() == std::io::ErrorKind::NotFound;
    let homes = codex_homes().into_iter();
    let mut folders: Vec<PathBuf> = homes
        .flat_map(|home| ROLLOUT_DIRS.map(|dir| home.join(dir)))
        .collect();
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(err) if is_gone(&err) => continue,
            Err(_) => return true,
        };
        for entry in entries {
            let Ok(entry) = entry else { return true };
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if threads.iter().any(|thread| name.contains(thread.as_str()))
                && crate::session::transcript::cannot_be_read(&entry.path())
            {
                return true;
            }
        }
    }
    false
}

/// Every session here that is recorded on a thread, with that.
pub(crate) fn recorded_threads() -> Vec<(String, String)> {
    let Some(files) = threads_dir_path().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            let session = name.to_str()?.strip_suffix(".json")?;
            Some((session.to_owned(), thread_for(session)?))
        })
        .collect()
}

tokio::task_local! {
    static LOOK: Instant;
}

/// `looks` for the rollouts of many: whether a folder has new ones is checked
/// once. There is one for each day, and every rollout could be in any.
pub(crate) async fn in_one_look<T>(looks: impl std::future::Future<Output = T>) -> T {
    LOOK.scope(Instant::now(), looks).await
}

/// `find` on a thread that may wait for the disk, as part of the look its
/// caller is in. `None`: it panicked.
pub(crate) async fn blocking<T: Send + 'static>(
    find: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let found = match LOOK.try_with(|began| *began) {
        Ok(began) => tokio::task::spawn_blocking(move || LOOK.sync_scope(began, find)),
        Err(_) => tokio::task::spawn_blocking(find),
    };
    found.await.ok()
}

/// What a folder of rollouts has, as it was when it last changed.
struct Folder {
    changed: std::time::SystemTime,
    checked: Instant,
    /// It may have changed again within the same tick of its clock.
    unsettled: bool,
    folders: Vec<PathBuf>,
    /// Rollouts, by their names.
    files: Vec<(String, PathBuf)>,
    /// Those that Codex compressed.
    packed: Vec<(String, PathBuf)>,
}

impl Folder {
    fn read(dir: &Path, changed: std::time::SystemTime) -> Self {
        let age = changed.elapsed().unwrap_or_default();
        let mut folder = Self {
            changed,
            checked: Instant::now(),
            unsettled: age < Duration::from_secs(2),
            folders: Vec::new(),
            files: Vec::new(),
            packed: Vec::new(),
        };
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folder.folders.push(path);
            } else if is_rollout(&path) {
                let name = path.file_stem().and_then(|name| name.to_str());
                folder
                    .files
                    .extend(name.map(|name| (name.to_owned(), path.clone())));
            } else if path.extension().is_some_and(|ext| ext == "zst") {
                let plain = path.with_extension("");
                let name = plain.file_stem().and_then(|name| name.to_str());
                let name = name.filter(|_| is_rollout(&plain));
                folder
                    .packed
                    .extend(name.map(|name| (name.to_owned(), path.clone())));
            }
        }
        folder
    }

    /// The rollouts in `dir`, and in what is in it, with such a name.
    fn with_name(
        known: &mut HashMap<PathBuf, Self>,
        dir: PathBuf,
        is_it: &impl Fn(&str) -> bool,
        packed: bool,
        found: &mut Vec<(String, PathBuf)>,
    ) {
        let before = known.remove(&dir);
        let is_checked = |folder: &Self| LOOK.try_with(|began| folder.checked >= *began);
        let folder = match before {
            Some(folder) if is_checked(&folder).unwrap_or(false) => folder,
            before => {
                let checked = Instant::now();
                let changed = std::fs::metadata(&dir).and_then(|meta| meta.modified());
                let Ok(changed) = changed else { return };
                let folder = before
                    .filter(|folder| folder.changed == changed && !folder.unsettled)
                    .unwrap_or_else(|| Self::read(&dir, changed));
                Self { checked, ..folder }
            }
        };
        let files = if packed {
            &folder.packed
        } else {
            &folder.files
        };
        found.extend(files.iter().filter(|(name, _)| is_it(name)).cloned());
        for inner in &folder.folders {
            Self::with_name(known, inner.clone(), is_it, packed, found);
        }
        known.insert(dir, folder);
    }
}

/// The newest rollout with such a name, in the first known home that has one.
/// One that Codex compressed is found only while there is an [`Unpacking`].
fn newest_rollout(is_it: impl Fn(&str) -> bool) -> Option<PathBuf> {
    newest_file(&is_it, false).or_else(|| Unpacking::unpacked(&is_it))
}

fn newest_file(is_it: &impl Fn(&str) -> bool, packed: bool) -> Option<PathBuf> {
    let newest = files_with_name(is_it, packed).into_iter().max();
    newest.map(|(_, path)| path)
}

/// The rollouts with such a name, in the first known home that has one.
fn files_with_name(is_it: &impl Fn(&str) -> bool, packed: bool) -> Vec<(String, PathBuf)> {
    static FOLDERS: LazyLock<Mutex<HashMap<PathBuf, Folder>>> = LazyLock::new(Mutex::default);
    let mut known = FOLDERS.lock().unwrap_or_else(|p| p.into_inner());
    let mut found = Vec::new();
    for home in codex_homes() {
        for dir in ROLLOUT_DIRS.iter().map(|dir| home.join(dir)) {
            Folder::with_name(&mut known, dir, is_it, packed, &mut found);
        }
        if !found.is_empty() {
            break;
        }
    }
    found
}

/// Codex has an option to compress rollouts that were not used for some time,
/// and unpacks one as it resumes its thread. For as long as one of these is
/// there, such rollouts are found too, unpacked into a folder of ours.
pub struct Unpacking(());

/// What could not be unpacked, with why.
type NotUnpacked = Vec<(String, String)>;

/// How many there are, the folder, and what could not be unpacked.
static UNPACKING: Mutex<(usize, PathBuf, NotUnpacked)> =
    Mutex::new((0, PathBuf::new(), Vec::new()));

/// More than this is no conversation, and would fill the disk.
const MAX_UNPACKED_BYTES: u64 = 2 << 30;

impl Unpacking {
    pub(crate) fn into(dir: &Path) -> Self {
        let mut all = UNPACKING.lock().unwrap_or_else(|p| p.into_inner());
        if all.0 == 0 {
            all.1 = dir.to_owned();
            all.2.clear();
        }
        all.0 += 1;
        Self(())
    }

    /// Why the rollout of `session_id`, last known to be `recorded`, could not
    /// be unpacked.
    pub(crate) fn problem(&self, session_id: &str, recorded: Option<&Path>) -> Option<String> {
        not_unpacked(&thread_of(session_id, recorded)?)
    }

    fn unpacked(is_it: &impl Fn(&str) -> bool) -> Option<PathBuf> {
        let mut all = UNPACKING.lock().unwrap_or_else(|p| p.into_inner());
        if all.0 == 0 {
            return None;
        }
        let packed = newest_file(is_it, true)?;
        let name = packed.with_extension("").file_name()?.to_owned();
        let path = all.1.join(&name);
        let name = name.to_string_lossy().into_owned();
        if all.2.iter().any(|(failed, _)| *failed == name) {
            return None;
        }
        if path.is_file() {
            return Some(path);
        }
        match unpack(&packed, &path, MAX_UNPACKED_BYTES) {
            Ok(()) => Some(path),
            Err(err) => {
                tracing::warn!(?err, path = %packed.display(), "a compressed rollout could not be read");
                let _ = std::fs::remove_file(&path);
                all.2.push((name, format!("its compressed file: {err:#}")));
                None
            }
        }
    }
}

impl Drop for Unpacking {
    fn drop(&mut self) {
        let mut all = UNPACKING.lock().unwrap_or_else(|p| p.into_inner());
        all.0 -= 1;
        if all.0 == 0 {
            let _ = std::fs::remove_dir_all(&all.1);
        }
    }
}

/// Why the rollout with `id` in its name could not be unpacked, if that was
/// tried while there is an [`Unpacking`].
pub(crate) fn not_unpacked(id: &str) -> Option<String> {
    let all = UNPACKING.lock().unwrap_or_else(|p| p.into_inner());
    let found = all.2.iter().find(|(name, _)| name.contains(id));
    found.map(|(_, why)| why.clone())
}

fn unpack(packed: &Path, into: &Path, limit: u64) -> anyhow::Result<()> {
    std::fs::create_dir_all(into.parent().context("a folder")?)?;
    let packed = std::io::BufReader::new(std::fs::File::open(packed)?);
    let mut packed = ruzstd::decoding::StreamingDecoder::new(packed)?;
    let mut packed = std::io::Read::take(&mut packed, limit + 1);
    let bytes = std::io::copy(&mut packed, &mut std::fs::File::create(into)?)?;
    anyhow::ensure!(
        bytes <= limit,
        "unpacked, it is larger than {} MB",
        limit >> 20
    );
    Ok(())
}

/// The rollout a thread goes on in: `rollout-<time>-<thread>`, or once it went
/// back to an earlier turn, `rollout-<time>-<thread>_<id>`.
pub fn rollout_for_thread(thread_id: &str) -> Option<PathBuf> {
    newest_rollout(of_thread(thread_id))
}

/// Every rollout of the thread, the oldest first, but for compressed ones. Of
/// one that is there twice it is the one that [`rollout_for_thread`] takes.
pub fn rollouts_of_thread(thread_id: &str) -> Vec<PathBuf> {
    let mut all = files_with_name(&of_thread(thread_id), false);
    all.sort();
    let all: BTreeMap<_, _> = all.into_iter().collect();
    all.into_values().collect()
}

fn of_thread(thread_id: &str) -> impl Fn(&str) -> bool {
    let (first, later) = (format!("-{thread_id}"), format!("-{thread_id}_"));
    move |name| name.ends_with(&first) || name.contains(&later)
}

/// The rollout that another one names as what it builds on: by its own id, or
/// by its thread's for the first one of a thread.
pub fn rollout_by_id(id: &str) -> Option<PathBuf> {
    newest_rollout(|name| {
        let before = name.strip_suffix(id);
        before.is_some_and(|before| before.ends_with(['-', '_']))
    })
}

/// Every rollout that is named by one of `ids`, compressed ones too.
pub(crate) fn rollouts_named(ids: &[String]) -> Vec<PathBuf> {
    let named = |id: &String| {
        let (of_thread, last) = (of_thread(id), format!("_{id}"));
        let is_it = move |name: &str| of_thread(name) || name.ends_with(&last);
        [false, true].map(|packed| files_with_name(&is_it, packed))
    };
    let all = ids.iter().flat_map(named).flatten();
    all.map(|(_, path)| path).collect()
}

/// Whether `path` is in a folder Codex keeps rollouts in.
pub(crate) fn is_rollout_path(path: &Path) -> bool {
    codex_homes().iter().any(|home| {
        ROLLOUT_DIRS
            .iter()
            .any(|dir| path.starts_with(home.join(dir)))
    })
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

/// Collect every `rollout-*.jsonl` under `sessions_root` (recurses the
/// YYYY/MM/DD layout), with its modified time. Bounded, best-effort.
pub(crate) fn collect_rollouts(sessions_root: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let files = rollout_files(sessions_root).into_iter();
    files
        .filter_map(|path| {
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
            Some((path, modified))
        })
        .collect()
}

fn is_rollout(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
}

fn rollout_files(sessions_root: &Path) -> Vec<PathBuf> {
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
            } else if is_rollout(&path) {
                out.push(path);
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
        .filter(|e| is_rollout(&e.path()))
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
        if !runs(store, session_id) {
            return None;
        }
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
        rejected = back;
        if let Some(path) = found {
            if !of_another(store, session_id, &path) {
                return Some(path);
            }
            // The next one in this folder may be ours.
            rejected.insert(path);
            continue;
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 3 / 2).min(DISCOVERY_MAX_DELAY);
    }
}

/// Whether another session that runs has the thread whose rollout is at `path`,
/// or this one left it.
fn of_another(store: &SessionStore, session_id: &str, path: &Path) -> bool {
    let thread = thread_in(path);
    if thread.is_some() && thread == left_thread(session_id) {
        return true;
    }
    recorded_threads()
        .into_iter()
        .any(|(session, of)| session != session_id && Some(of) == thread && runs(store, &session))
}

/// Follow the rollout of a Codex TUI in a plain PTY, which just started or was
/// left running by an earlier engine, for as long as the session has this
/// `generation`. Returns immediately; the session id is already registered by
/// the caller.
pub(crate) fn spawn_tailer(
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    cwd: String,
    generation: u64,
    is_new: bool,
    // Dropped once the state and the chat are as the rollout has them.
    replayed: Option<oneshot::Sender<()>>,
) {
    tokio::spawn(async move {
        let whose = (session_id.as_str(), cwd.as_str());
        let _reading = follow_terminal(&store, &conv, whose, generation, is_new, replayed).await;
        // Nobody adds to the chat any more; what the rollout still gains is
        // added when it is read next.
        store.with_generation(&session_id, generation, || {
            if !runs(&store, &session_id) {
                conv.forget(&session_id);
            }
        });
        if store.owns_generation(&session_id, generation) {
            store.said_last_words(&session_id);
        }
    });
}

/// What it returns is to be kept until the chat is let go of.
async fn follow_terminal(
    store: &SessionStore,
    conv: &ConversationStore,
    (session_id, cwd): (&str, &str),
    generation: u64,
    is_new: bool,
    mut replayed: Option<oneshot::Sender<()>>,
) -> Option<ReadsAlong> {
    let since = std::time::SystemTime::now();
    let (id, owner, dir) = (session_id.to_owned(), conv.clone(), cwd.to_owned());
    let known = tokio::task::spawn_blocking(move || {
        let path = if is_new {
            leave_thread(&id);
            None
        } else {
            rollout_of_terminal(&id)
        };
        let known = path.map(|path| (owner.reads_along(&id, &path), path));
        if !owner.is_driven(&id) {
            let chat = owner.load_chat(&id);
            owner.open_chat(&id, "codex", Some(&dir), chat);
        }
        known
    });
    let known = match known.await.ok().flatten() {
        Some(known) => Some(known),
        None => {
            // Nothing was said yet.
            if let Some(replayed) = replayed.take() {
                let _ = replayed.send(());
            }
            discover_rollout(store, session_id, cwd, since)
                .await
                .map(|path| (conv.reads_along(session_id, &path), path))
        }
    };
    let Some((reading, path)) = known else {
        tracing::warn!(session = %session_id, %cwd, "codex rollout not found; GUI view will stay empty");
        return None;
    };
    tracing::info!(session = %session_id, path = %path.display(), "following codex rollout");
    let along = (&reading, replayed);
    if let Err(err) = tail(store, conv, session_id, path, generation, along).await {
        tracing::warn!(?err, session = %session_id, "following the codex rollout ended with error");
        return None;
    }
    Some(reading)
}

fn runs(store: &SessionStore, session_id: &str) -> bool {
    store
        .get(session_id)
        .is_some_and(|state| state.mode != SessionMode::Stopped)
}

fn apply_for_generation(
    store: &SessionStore,
    session_id: &str,
    generation: u64,
    apply: impl FnOnce(),
) -> bool {
    store
        .with_generation(session_id, generation, || {
            let runs = runs(store, session_id);
            if runs {
                apply();
            }
            runs
        })
        .unwrap_or(false)
}

/// Read the rollout at `path`, and the ones its thread goes on in, into the
/// session's state and chat until the session is gone.
async fn tail(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: PathBuf,
    generation: u64,
    (reading, mut replayed): (&ReadsAlong, Option<oneshot::Sender<()>>),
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

    let thread = thread_in(&path);
    if let Some(thread) = &thread {
        record_thread(session_id, thread);
    }
    let silent = conv.silent(session_id);
    // What the rollout already holds is the past.
    let mut history = Some(store.reading_back(session_id));
    let mut following: Option<Following> = None;
    loop {
        // The session is over, or another life of it began.
        if !apply_for_generation(store, session_id, generation, || {}) {
            return Ok(());
        }
        // The disk does not keep up: the rollout waits, its rows would be lost.
        if following.as_ref().is_some_and(|now| now.behind) && !conv.has_room(session_id) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        let (owner, id) = (conv.clone(), session_id.to_owned());
        let (thread, path) = (thread.clone(), path.clone());
        let read = tokio::task::spawn_blocking(move || {
            let path = thread
                .and_then(|thread| rollout_for_thread(&thread))
                .unwrap_or(path);
            let mut following = match following.filter(|following| following.path() == path) {
                Some(following) => following,
                None => owner.follow(&id, &path, || Box::new(CodexFile::new(false)))?,
            };
            let mut rows = Vec::new();
            let news = following.read(|line, held| {
                if says_state(line) {
                    let row = serde_json::from_slice::<Value>(line);
                    rows.extend(row.ok().map(|row| (row, held)));
                }
            })?;
            std::io::Result::Ok((following, news, rows))
        });
        let (now, news, rows) = read.await??;
        let applied = apply_for_generation(store, session_id, generation, || {
            conv.take_news(session_id, &now, news);
            for (row, held) in rows {
                if let Some(past) = &history {
                    past.entry(&row);
                }
                let conv = if held { &silent } else { conv };
                let updates = translate(&row);
                apply_updates(store, conv, session_id, updates, &mut cur_mode, &mut acc);
            }
        });
        if !applied {
            return Ok(());
        }
        let behind = now.behind;
        if !behind {
            reading.has_read(now.path(), now.seen);
        }
        following = Some(now);
        if !behind {
            history.take();
            if let Some(replayed) = replayed.take() {
                let _ = replayed.send(());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

/// Whether [`translate`] can say anything of `line`: the others are most of a
/// rollout, and can be megabytes.
fn says_state(line: &[u8]) -> bool {
    ["\"event_msg\"", "\"turn_context\"", "\"update_plan\""]
        .iter()
        .any(|word| memchr::memmem::find(line, word.as_bytes()).is_some())
}

/// The thread whose rollout is at `path`, by its name.
pub(crate) fn thread_in(path: &Path) -> Option<String> {
    let name = path.file_stem()?.to_str()?.strip_prefix("rollout-")?;
    let name = name.split_once('_').map_or(name, |(first, _)| first);
    let thread = name.get(name.len().checked_sub(36)?..)?;
    uuid::Uuid::parse_str(thread).ok()?;
    Some(thread.to_owned())
}

// ── Test support ─────────────────────────────────────────────────────────────

/// Serializes tests that override `CODEX_HOME` — env vars are process-global,
/// so two tests pointing it at their own temp dirs in parallel would see each
/// other's homes mid-test.
#[cfg(test)]
pub(crate) fn codex_home_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// `CODEX_HOME` as it is for one test.
#[cfg(test)]
pub(crate) struct HomeInUse {
    before: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl HomeInUse {
    pub(crate) fn new(home: &Path) -> Self {
        let _lock = codex_home_test_lock();
        let before = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", home);
        Self { before, _lock }
    }
}

#[cfg(test)]
impl Drop for HomeInUse {
    fn drop(&mut self) {
        match self.before.take() {
            Some(before) => std::env::set_var("CODEX_HOME", before),
            None => std::env::remove_var("CODEX_HOME"),
        }
    }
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

    /// Somebody put a backup back, say. Read twice, the chat would lose what
    /// only it has.
    #[test]
    fn a_rollout_that_is_there_twice_counts_once() {
        const THREAD: &str = "01a2cc97-58bf-7bd1-854f-653d2e1a9207";
        let dir = crate::session::conversation::tests::Scratch::new();
        let _home = HomeInUse::new(&dir.0);
        let names = [
            format!("rollout-2026-12-31T10-00-01-{THREAD}.jsonl"),
            format!("rollout-2026-12-31T10-00-02-{THREAD}_01a2.jsonl"),
        ];
        let paths = ["archived_sessions", "sessions"].map(|folder| {
            let folder = dir.0.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            names.each_ref().map(|name| {
                std::fs::write(folder.join(name), "{}\n").unwrap();
                folder.join(name)
            })
        });
        assert_eq!(rollouts_of_thread(THREAD), paths[1]);
        assert_eq!(rollout_for_thread(THREAD).as_ref(), paths[1].last());
    }

    /// A few kilobytes can unpack to more than the disk has.
    #[test]
    fn a_rollout_that_unpacks_to_too_much_is_not_unpacked() {
        use ruzstd::encoding::{compress_to_vec, CompressionLevel};
        let dir = crate::session::conversation::tests::Scratch::new();
        let (packed, into) = (dir.0.join("a.zst"), dir.0.join("unpacked/a"));
        let text = vec![b'x'; 3 << 20];
        let small = compress_to_vec(&text[..], CompressionLevel::Fastest);
        std::fs::write(&packed, small).unwrap();
        unpack(&packed, &into, 3 << 20).unwrap();
        assert_eq!(std::fs::read(&into).unwrap(), text);
        let why = unpack(&packed, &into, 1 << 20).unwrap_err().to_string();
        assert_eq!(why, "unpacked, it is larger than 1 MB");
        assert!(std::fs::metadata(&into).unwrap().len() <= (1 << 20) + 1);
    }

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
        assert!(apply_for_generation(&store, "tail-race", first, || {}));
        let second = store.claim_generation("tail-race");
        assert!(!apply_for_generation(
            &store,
            "tail-race",
            first,
            || panic!("stale rollout applied")
        ));
        assert!(apply_for_generation(&store, "tail-race", second, || {}));
        assert!(store.deregister_managed("tail-race", second));
        assert!(!apply_for_generation(
            &store,
            "tail-race",
            second,
            || panic!("ended rollout applied")
        ));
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
        // For a search many are looked for at once: what comes meanwhile is
        // for the next one.
        let another = day.join("rollout-2026-07-10-th-9.jsonl");
        let looks = in_one_look(async {
            let th_1 = blocking(|| rollout_for_thread("th-1")).await;
            assert_eq!(th_1.flatten().as_deref(), Some(rollout.as_path()));
            std::fs::write(&another, "").unwrap();
            assert_eq!(blocking(|| rollout_for_thread("th-9")).await, Some(None));
        });
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.unwrap().block_on(looks);
        assert_eq!(rollout_for_thread("th-9"), Some(another));
        // A remembered path is checked before it is served: once the file is
        // gone the lookup walks again and finds a newer day's copy.
        let newer = home.join("sessions").join("2026").join("07").join("11");
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::remove_file(&rollout).unwrap();
        let moved = newer.join("rollout-2026-07-11-th-1.jsonl");
        std::fs::write(&moved, "").unwrap();
        assert_eq!(rollout_for_thread("th-1").as_deref(), Some(moved.as_path()));

        // Codex compressed the only one.
        let rollout = newer.join("rollout-2026-07-11-th-3.jsonl.zst");
        let packed = ruzstd::encoding::compress_to_vec(
            &b"a line\n"[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        std::fs::write(&rollout, packed).unwrap();
        assert_eq!(rollout_for_thread("th-3"), None);
        let ours = home.join("unpacked");
        let unpacking = [Unpacking::into(&ours), Unpacking::into(&ours)];
        let found = rollout_for_thread("th-3").unwrap();
        assert_eq!(std::fs::read(&found).unwrap(), b"a line\n");
        assert_eq!(rollout_for_thread("th-1").as_deref(), Some(moved.as_path()));
        let [first, last] = unpacking;
        drop(first);
        assert!(found.exists());
        drop(last);
        assert!(!ours.exists() && rollout.exists());
        assert_eq!(rollout_for_thread("th-3"), None);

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
    fn lines_that_say_nothing_of_the_state_are_ignored() {
        assert!(
            translate(&json!({ "type": "session_meta", "payload": { "cwd": "/x" } })).is_empty()
        );
        assert!(translate(&json!({ "type": "turn_context", "payload": {} })).is_empty());
        // What was said is read by `CodexFile`.
        assert!(translate(&item(json!({ "type": "reasoning", "summary": [] }))).is_empty());
        assert!(translate(&ev(json!({ "type": "agent_message", "message": "a" }))).is_empty());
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
    fn an_update_plan_call_yields_the_plan() {
        use crate::session::state::PlanStatus;
        let v = item(
            json!({ "type": "function_call", "name": "update_plan", "call_id": "c1",
            "arguments": "{\"explanation\":\"go\",\"plan\":[{\"step\":\"a\",\"status\":\"completed\"},{\"step\":\"b\",\"status\":\"in_progress\"}]}" }),
        );
        let updates = translate(&v);
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            AgentUpdate::Plan(plan) => {
                assert_eq!(plan.steps.len(), 2);
                assert_eq!(plan.steps[0].status, PlanStatus::Completed);
                assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
            }
            other => panic!("expected Plan first, got {other:?}"),
        }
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
