//! Claude children are provider artifacts, never independently adopted sessions.
use super::{
    claude_workflows::{is_run, Run, Said},
    state::{HookEvent, SessionState, SubagentInfo, SubagentStatus},
    transcript,
};
use anyhow::{bail, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// A child transcript larger than this is refused: a guard against a runaway
/// file, not a budget for a normal one. Claude Code writes its context
/// attachments into every child transcript (one `prompt_snapshot` row runs to
/// ~250 KB), so a working subagent passes a few MB within a few dozen tool
/// calls. Reads stream line by line and skip attachment rows unparsed, so
/// memory follows the conversation, not the file.
pub const MAX_CHILD_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_CHILDREN: usize = 128;
/// Whether `state` lists as many as it may, its workflow runs' agents aside:
/// those have as much room of their own.
pub(super) fn is_full(state: &SessionState) -> bool {
    let own = state.subagents.iter().filter(|s| s.workflow_run.is_none());
    own.count() >= MAX_CHILDREN
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
fn now() -> i64 {
    milliseconds(time::OffsetDateTime::now_utc())
}
fn milliseconds(stamp: time::OffsetDateTime) -> i64 {
    (stamp.unix_timestamp_nanos() / 1_000_000) as i64
}
fn text(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}
/// The transcript roots, canonicalized — once per scan, not once per check.
fn trusted_roots() -> Vec<PathBuf> {
    transcript::allowed_roots()
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect()
}
fn trusted(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root)) || transcript::path_is_allowed(path)
}

/// Enrichment only: never mutate mode, pending ownership or background counts.
pub fn hook(state: &mut SessionState, event: &HookEvent) -> bool {
    if !state.provider.is_claude() {
        return false;
    }
    let Some(id) = event
        .payload
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|id| valid_id(id))
    else {
        return false;
    };
    let payload = Value::Object(event.payload.clone());
    let position = state.subagents.iter().position(|s| s.id == id);
    if position.is_none() && event.event != "SubagentStart" {
        return false;
    }
    if position.is_none() {
        if is_full(state) {
            return false;
        }
        state.subagents.push(SubagentInfo::new(
            id,
            &text(payload["agent_type"].as_str().unwrap_or("Agent"), 256),
            now(),
        ));
    }
    let child = state.subagents.iter_mut().find(|s| s.id == id).unwrap();
    let previous = child.clone();
    if event.event == "SubagentStart" && child.status == SubagentStatus::Complete {
        child.status = SubagentStatus::Running;
        child.started_at = now();
        child.completed_at = None;
    }
    if event.event == "SubagentStop" {
        child.status = SubagentStatus::Complete;
        child.completed_at.get_or_insert(now());
    }
    if let Some(tool) = payload["tool_use_id"].as_str().filter(|s| {
        event.event == "SubagentStart"
            && s.len() <= 512
            && !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_graphic())
    }) {
        child.tool_use_id = Some(tool.into());
    }
    if let Some(model) = payload["model"].as_str() {
        child.model = Some(text(model, 256));
    }
    if event.event == "PreToolUse" {
        if let Some(tool) = payload["tool_name"].as_str() {
            child.last_tool_name = Some(text(tool, 256));
            child.last_tool_summary = Some(text(
                &transcript::summarize_tool_input(tool, &payload["tool_input"]),
                512,
            ));
        }
    }
    position.is_none() || *child != previous
}

/// The stream transport's own subagent lifecycle: Claude Code emits
/// `task_started` / `task_progress` / `task_updated` / `task_notification`
/// frames for every Agent/Task subagent, foreground or background, and the
/// task id IS the agent id hooks and `subagents/agent-<id>.jsonl` use. Unlike
/// hooks these need no shell or settings file, so a stream session's children
/// appear even where hook delivery fails (Windows without Git Bash runs the
/// curl hook under PowerShell; a profile's config dir carries no hooks).
/// Enrichment only, like [`hook`]: never mode, pending or background counts.
pub fn stream_frame(state: &mut SessionState, frame: &Value) -> bool {
    if !state.provider.is_claude() || frame["type"] != "system" {
        return false;
    }
    let subtype = frame["subtype"].as_str().unwrap_or("");
    if !matches!(
        subtype,
        "task_started" | "task_progress" | "task_updated" | "task_notification"
    ) {
        return false;
    }
    let Some(id) = frame["task_id"].as_str().filter(|id| valid_id(id)) else {
        return false;
    };
    // Read back after a restart, a start was not now: its transcript says when.
    let started_at = if state.replaying { 0 } else { now() };
    let position = state.subagents.iter().position(|s| s.id == id);
    if position.is_none() {
        // Only an agent's start opens a row: shells and workflows are tasks,
        // not children, and a late frame for an unknown id carries no type.
        if subtype != "task_started" || frame["task_type"] != "local_agent" || is_full(state) {
            return false;
        }
        state
            .subagents
            .push(SubagentInfo::new(id, "Agent", started_at));
    }
    let child = state.subagents.iter_mut().find(|s| s.id == id).unwrap();
    let previous = child.clone();
    if let Some(kind) = frame["subagent_type"].as_str().filter(|s| !s.is_empty()) {
        child.agent_type = text(kind, 256);
    }
    if let Some(tool) = frame["tool_use_id"]
        .as_str()
        .filter(|s| s.len() <= 512 && !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
    {
        child.tool_use_id.get_or_insert_with(|| tool.into());
    }
    let usage = &frame["usage"];
    if let Some(calls) = usage["tool_uses"].as_u64() {
        child.tool_calls = Some(calls);
    }
    // The transcript artifact scan sums exact per-message usage; the frame's
    // running total only stands in until that scan has reported.
    if let Some(tokens) = usage["total_tokens"].as_u64() {
        child.tokens.get_or_insert(tokens);
    }
    match subtype {
        "task_started" => {
            if let Some(description) = frame["description"].as_str() {
                child.description = Some(text(description, 180));
            }
            if child.status == SubagentStatus::Complete {
                child.status = SubagentStatus::Running;
                child.started_at = started_at;
                child.completed_at = None;
            }
        }
        // A progress frame's description is the agent's latest activity
        // ("Reading README.md"), not its name.
        "task_progress" => {
            if let Some(tool) = frame["last_tool_name"].as_str() {
                child.last_tool_name = Some(text(tool, 256));
            }
            if let Some(activity) = frame["description"].as_str() {
                child.last_tool_summary = Some(text(activity, 512));
            }
        }
        _ => {
            let status = frame["patch"]["status"]
                .as_str()
                .or_else(|| frame["status"].as_str())
                .unwrap_or("");
            if matches!(
                status,
                "completed" | "failed" | "killed" | "stopped" | "error" | "cancelled"
            ) {
                child.status = SubagentStatus::Complete;
                let ended = frame["patch"]["end_time"].as_i64().filter(|t| *t > 0);
                child.completed_at.get_or_insert(ended.unwrap_or_else(now));
            }
        }
    }
    position.is_none() || *child != previous
}

/// Exact-session lookup only. Never fall back to a nearby/latest transcript.
pub async fn discover_parent(state: &SessionState) -> Option<String> {
    discover_parent_within(state, true).await
}

/// [`discover_parent`]; without `everywhere`, only in the folders the cwd
/// predicts (a few stats), not through every project folder of every root.
pub async fn discover_parent_within(state: &SessionState, everywhere: bool) -> Option<String> {
    if !state.provider.is_claude() || !valid_id(&state.session_id) {
        return None;
    }
    let file = format!("{}.jsonl", state.session_id);
    // The config root the daemon spawned this session with is a transcript
    // root (as its spawn registered it); registrations die with the process,
    // so after a restart only the row remembers it.
    if let Some(root) = state
        .config_root
        .as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
    {
        transcript::allow_root(PathBuf::from(root).join("projects"));
    }
    let mut roots = transcript::allowed_roots();
    // Its own account's first: one that changed account left a copy behind,
    // which ends where it left.
    if let Some(root) = &state.config_root {
        let own = super::account_usage::root_projects_dir(root.trim());
        roots.sort_by_key(|root| *root != own);
    }
    // The folder Claude names for the cwd. Claude Code replaces every
    // character but ASCII letters and digits; older layouts (and the other
    // encoder here) replace only separators and `:`, so try both.
    let mut names = Vec::new();
    if let Some(cwd) = state.cwd.as_deref() {
        names.extend(transcript::project_dir_name(cwd));
        if let Some(name) = transcript::claude_project_dir_name(cwd) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    for root in &roots {
        for name in &names {
            if let Some(path) = confined_transcript(root, name, &file).await {
                return Some(path);
            }
        }
    }
    if !everywhere {
        return None;
    }
    // Last resort: the folder name could not be predicted (a long cwd Claude
    // shortened with a hash, a cwd recorded differently). The id is unique, so
    // any project folder of a root holding exactly this file is its own.
    for root in &roots {
        let Ok(mut entries) = tokio::fs::read_dir(root).await else {
            continue;
        };
        let mut seen = 0;
        while let Ok(Some(entry)) = entries.next_entry().await {
            seen += 1;
            if seen > MAX_DISCOVERY_FOLDERS {
                break;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if names.contains(&name) {
                continue;
            }
            if let Some(path) = confined_transcript(root, &name, &file).await {
                return Some(path);
            }
        }
    }
    None
}

/// Project folders one root is scanned through when the cwd's folder name
/// finds nothing.
const MAX_DISCOVERY_FOLDERS: usize = 5_000;

/// `root/project/file` when it is a real file exactly there: no component
/// may redirect it elsewhere, and `project` must be one plain folder name.
async fn confined_transcript(root: &Path, project: &str, file: &str) -> Option<String> {
    if project.is_empty() || project == "." || project == ".." || project.contains(['/', '\\']) {
        return None;
    }
    let path = tokio::fs::canonicalize(root.join(project).join(file))
        .await
        .ok()?;
    let root = tokio::fs::canonicalize(root).await.ok()?;
    let expected = root.join(project).join(file);
    (path == expected && path.is_file()).then(|| path.to_string_lossy().into_owned())
}

/// A trusted parent transcript's `subagents` directory, confined: resolved
/// once per scan, then every child in it is checked against it.
struct ChildDir {
    directory: PathBuf,
    roots: Vec<PathBuf>,
}

impl ChildDir {
    async fn open(main: &str) -> Result<Self> {
        let main = tokio::fs::canonicalize(main).await?;
        Self::confine(main, trusted_roots()).await
    }

    /// [`Self::open`] for a parent path that is already canonical.
    async fn confine(main: PathBuf, roots: Vec<PathBuf>) -> Result<Self> {
        if !trusted(&main, &roots) || main.extension().is_none_or(|e| e != "jsonl") {
            bail!("untrusted parent transcript");
        }
        let base = main.with_extension("");
        let directory = tokio::fs::canonicalize(base.join("subagents")).await?;
        // A symlinked child directory must not redirect to another parent or root.
        if directory != base.join("subagents") {
            bail!("redirected child directory");
        }
        Ok(Self { directory, roots })
    }

    /// The folders of the session's workflow runs, whose agents are children as
    /// well, by the runs' ids.
    async fn runs(&self) -> Vec<(String, Self)> {
        let all = self.directory.join("workflows");
        let is_itself = tokio::fs::canonicalize(&all).await;
        let Ok(mut entries) = tokio::fs::read_dir(&all).await else {
            return Vec::new();
        };
        if is_itself.ok().as_ref() != Some(&all) {
            return Vec::new();
        }
        let mut runs = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            // Of a link this is no folder.
            let is_folder = entry.file_type().await.is_ok_and(|kind| kind.is_dir());
            let Some(run) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if is_folder && is_run(&run) {
                let (directory, roots) = (all.join(&run), self.roots.clone());
                runs.push((run, Self { directory, roots }));
            }
        }
        runs
    }

    /// The ids of the transcripts in it.
    async fn ids(&self) -> Vec<String> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.directory).await else {
            return Vec::new();
        };
        let mut ids = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            ids.extend(entry.file_name().to_str().and_then(child_id));
        }
        ids
    }

    async fn child(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            bail!("invalid child id");
        }
        let expected = self.directory.join(format!("agent-{id}.jsonl"));
        let path = tokio::fs::canonicalize(&expected).await?;
        if path != expected || !trusted(&path, &self.roots) {
            bail!("redirected child transcript");
        }
        Ok(path)
    }
}

/// Whose transcript a file named `name` is.
fn child_id(name: &str) -> Option<String> {
    let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
    Some(id.to_owned())
}

/// Whether one of `mains` has subagents whose transcripts cannot be read now,
/// which [`child_files`] leaves out (blocking).
pub(crate) fn is_a_child_shut(mains: &[PathBuf]) -> bool {
    /// `deeper`: how many folders down a run's agents are.
    fn is_shut(folder: &Path, deeper: usize) -> bool {
        if transcript::cannot_be_read(folder) {
            return true;
        }
        let Ok(mut all) = std::fs::read_dir(folder) else {
            return false;
        };
        all.any(|one| {
            let Ok(one) = one else { return true };
            let (path, name) = (one.path(), one.file_name());
            let holds_runs = match deeper {
                2 => name == "workflows",
                1 => name.to_str().is_some_and(is_run),
                _ => false,
            };
            match holds_runs && one.file_type().is_ok_and(|kind| kind.is_dir()) {
                true => is_shut(&path, deeper - 1),
                false => transcript::cannot_be_read(&path),
            }
        })
    }
    let folder = |main: &PathBuf| main.with_extension("").join("subagents");
    mains.iter().any(|main| is_shut(&folder(main), 2))
}

/// The transcripts of the children of the session whose own is `main`, by their
/// ids, with those of the agents of its workflow runs.
pub async fn child_files(main: &Path) -> Vec<(String, PathBuf)> {
    let Ok(confined) = ChildDir::open(&main.to_string_lossy()).await else {
        return Vec::new();
    };
    let mut folders = confined.runs().await;
    folders.insert(0, (String::new(), confined));
    let mut found = Vec::new();
    for (_, folder) in folders {
        for id in folder.ids().await {
            if let Ok(path) = folder.child(&id).await {
                found.push((id, path));
            }
        }
    }
    found
}

/// One transcript line as a row, or `None` for a blank, malformed or
/// non-object line, or an `attachment` row. Attachments (prompt snapshots,
/// skill and tool listings, reminders) carry no `message`, so neither the
/// conversation nor the summary reads them, and they are most of a child
/// transcript's bytes: their type is checked without building the row.
fn row_from_line(line: &[u8]) -> Option<Value> {
    #[derive(serde::Deserialize)]
    struct Kind<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    let line = String::from_utf8_lossy(line);
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if serde_json::from_str::<Kind>(line).is_ok_and(|row| row.kind.as_deref() == Some("attachment"))
    {
        return None;
    }
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(Value::is_object)
}

#[cfg(test)]
fn parse_rows(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split(|&b| b == b'\n')
        .filter_map(row_from_line)
        .collect()
}

/// Where a [`scan_rows`] pass stopped.
struct Scanned {
    /// Just past the last newline-terminated line.
    end: u64,
    /// Up to [`SUMMARY_TAIL_BYTES`] bytes just before `end`.
    tail: Vec<u8>,
}

/// Stream a child transcript's rows from byte `from` to its end, one line at a
/// time, refusing a file past [`MAX_CHILD_BYTES`]. `row` sees every row and
/// whether its line was newline-terminated (a final line without one may
/// still be mid-write). `tail` is the bytes just before `from`.
async fn scan_rows(
    path: &Path,
    from: u64,
    mut tail: Vec<u8>,
    mut row: impl FnMut(Value, bool),
) -> Result<Scanned> {
    use tokio::io::AsyncBufReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.len() > MAX_CHILD_BYTES || from > metadata.len() {
        bail!("child transcript too large");
    }
    file.seek(std::io::SeekFrom::Start(from)).await?;
    let mut reader =
        tokio::io::BufReader::with_capacity(64 * 1024, file.take(MAX_CHILD_BYTES + 1 - from));
    let mut end = from;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).await?;
        if read == 0 {
            break;
        }
        if end + read as u64 > MAX_CHILD_BYTES {
            bail!("child transcript too large");
        }
        let complete = line.last() == Some(&b'\n');
        if let Some(value) = row_from_line(&line) {
            row(value, complete);
        }
        if !complete {
            break;
        }
        end += read as u64;
        tail.extend_from_slice(&line[line.len().saturating_sub(SUMMARY_TAIL_BYTES)..]);
        if tail.len() > SUMMARY_TAIL_BYTES {
            tail.drain(..tail.len() - SUMMARY_TAIL_BYTES);
        }
    }
    Ok(Scanned { end, tail })
}

/// Whether the file still holds `expected` at `at`: a fold resumed there
/// continues the same file, not one rewritten in place.
async fn continues(path: &Path, at: u64, expected: &[u8]) -> Result<bool> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(at)).await?;
    let mut bytes = Vec::with_capacity(expected.len());
    file.take(expected.len() as u64)
        .read_to_end(&mut bytes)
        .await?;
    Ok(bytes == expected)
}

/// Everything `artifacts` derives from a child transcript's rows, independent
/// of the parent's current view of that child.
#[derive(Debug, Default, Clone, PartialEq)]
struct RowSummary {
    started_at: Option<i64>,
    model: Option<String>,
    description: Option<String>,
    last_tool: Option<(String, String)>,
    tokens: Option<u64>,
    cost_usd: Option<f64>,
    tool_calls: u64,
    last_at: Option<i64>,
    /// Present when the final row is an explicit end_turn, with its stamp.
    completed: Option<Option<i64>>,
}

/// [`RowSummary`] folded row by row, so a growing child transcript parses only
/// what it appended. [`RowSummary::from_rows`] is this over every row at once,
/// so an incremental summary equals a whole-file one by construction.
#[derive(Debug, Clone, Default)]
struct RowFold {
    /// Fields kept current row by row; the counted ones are filled in by
    /// [`RowFold::summary`].
    summary: RowSummary,
    tokens: u64,
    tools: std::collections::BTreeSet<String>,
    usage_seen: std::collections::BTreeSet<String>,
    usage_reported: bool,
    cost: super::usage::TranscriptFold,
}

impl RowFold {
    fn push(&mut self, rows: &[Value]) {
        let summary = &mut self.summary;
        for row in rows {
            if let Some(stamp) = row["timestamp"].as_str().and_then(|s| {
                time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
            }) {
                let stamp = milliseconds(stamp);
                summary.started_at = Some(summary.started_at.map_or(stamp, |s| s.min(stamp)));
                summary.last_at = summary.last_at.max(Some(stamp));
            }
            if let Some(model) = row.pointer("/message/model").and_then(Value::as_str) {
                summary.model = Some(text(model, 256));
            }
            if summary.description.is_none() && row["type"] == "user" {
                summary.description = transcript::blocks(&row["message"]["content"])
                    .iter()
                    .find_map(|block| {
                        if let transcript::Block::Text { text } = block {
                            Some(text.chars().take(180).collect())
                        } else {
                            None
                        }
                    });
            }
            if let Some(usage) = row.pointer("/message/usage") {
                self.usage_reported |= usage.is_object();
                let key = row
                    .pointer("/message/id")
                    .or_else(|| row.get("uuid"))
                    .and_then(Value::as_str);
                if usage.is_object() && key.is_none_or(|k| self.usage_seen.insert(k.to_owned())) {
                    for name in [
                        "input_tokens",
                        "output_tokens",
                        "cache_read_input_tokens",
                        "cache_creation_input_tokens",
                    ] {
                        self.tokens = self
                            .tokens
                            .saturating_add(usage[name].as_u64().unwrap_or_default());
                    }
                }
            }
            for block in transcript::blocks(&row["message"]["content"]) {
                if let transcript::Block::ToolUse { id, name, input } = block {
                    if let Some(id) = id.filter(|s| s.len() <= 512) {
                        self.tools.insert(id.to_owned());
                    }
                    summary.last_tool = Some((
                        text(name, 256),
                        text(&transcript::summarize_tool_input(name, input), 512),
                    ));
                }
            }
            // Parent Input is not a child completion signal: detached workers
            // can outlive that turn. Only an explicit final child stop is
            // authoritative, so each row overwrites the last one's verdict.
            summary.completed = (row["type"] == "assistant"
                && row["message"]["stop_reason"] == "end_turn")
                .then(|| {
                    row["timestamp"]
                        .as_str()
                        .and_then(|s| {
                            time::OffsetDateTime::parse(
                                s,
                                &time::format_description::well_known::Rfc3339,
                            )
                            .ok()
                        })
                        .map(milliseconds)
                });
        }
        // Cost only reads each row's role and raw form (not `content`).
        let transcript = transcript::Transcript {
            messages: rows
                .iter()
                .filter_map(|row| {
                    let role = row["type"].as_str()?;
                    let mut raw = row.clone();
                    raw["isSidechain"] = Value::Bool(false);
                    Some(transcript::TranscriptMessage {
                        role: role.into(),
                        content: Value::Null,
                        raw,
                    })
                })
                .collect(),
            ..Default::default()
        };
        self.cost.push(&transcript);
    }

    fn summary(&self) -> RowSummary {
        RowSummary {
            tokens: self.usage_reported.then_some(self.tokens),
            cost_usd: self.cost.cost_usd(),
            tool_calls: self.tools.len() as u64,
            ..self.summary.clone()
        }
    }
}

impl RowSummary {
    #[cfg(test)]
    fn from_rows(rows: &[Value]) -> Self {
        let mut fold = RowFold::default();
        fold.push(rows);
        fold.summary()
    }

    fn apply(&self, child: &mut SubagentInfo) {
        // A start already told stays: the transcript's own stamp is a little
        // earlier, or the first run's, and clients take an earlier start for
        // an older run.
        if let Some(stamp) = self.started_at.filter(|_| child.started_at == 0) {
            child.started_at = stamp;
        }
        if let Some(model) = &self.model {
            child.model = Some(model.clone());
        }
        if child.description.is_none() {
            child.description = self.description.clone();
        }
        if let Some((name, summary)) = &self.last_tool {
            child.last_tool_name = Some(name.clone());
            child.last_tool_summary = Some(summary.clone());
        }
        child.tokens = self.tokens;
        child.cost_usd = self.cost_usd;
        child.tool_calls = Some(self.tool_calls);
        // An end before the start is that of the run before.
        let completed = self
            .completed
            .filter(|at| at.is_none_or(|at| at >= child.started_at));
        if let Some(completed_at) = completed {
            child.status = SubagentStatus::Complete;
            child.completed_at = completed_at.or(child.completed_at);
        }
    }
}

type SummaryKey = (u64, Option<std::time::SystemTime>);
/// One child transcript's summary and how far it has been folded. `offset` is
/// the end of the last complete line folded; `tail` is the bytes just before
/// it, so a file rewritten in place (rather than appended to) is noticed and
/// folded again from the top.
#[derive(Default)]
struct ChildSummary {
    key: SummaryKey,
    offset: u64,
    tail: Vec<u8>,
    pricing: u64,
    fold: RowFold,
    summary: std::sync::Arc<RowSummary>,
}
const SUMMARY_TAIL_BYTES: usize = 64;
type SummaryCache = std::collections::HashMap<PathBuf, ChildSummary>;
/// Live parents rescan every child every few seconds; finished children never
/// change, so unchanged files reuse their last parse, and a growing one parses
/// only the lines it appended.
static SUMMARIES: std::sync::LazyLock<std::sync::Mutex<SummaryCache>> =
    std::sync::LazyLock::new(Default::default);
/// Each entry carries its fold's dedup sets, so this is lower than a cache of
/// bare summaries would need; a parent has at most [`MAX_CHILDREN`], and as
/// many of its workflow runs.
const MAX_CACHED_SUMMARIES: usize = 2048;

async fn read_summary(path: &Path) -> Result<std::sync::Arc<RowSummary>> {
    let metadata = tokio::fs::metadata(path).await?;
    let key = (metadata.len(), metadata.modified().ok());
    if key.1.is_some() {
        if let Some(cached) = SUMMARIES
            .lock()
            .unwrap()
            .get(path)
            .filter(|cached| cached.key == key)
        {
            return Ok(cached.summary.clone());
        }
    }
    let pricing = super::pricing::fingerprint();
    // Taken out while folding; a concurrent reader of the same child just
    // folds from the top.
    let fresh = || ChildSummary {
        pricing,
        ..Default::default()
    };
    let mut entry = SUMMARIES
        .lock()
        .unwrap()
        .remove(path)
        .filter(|c| c.pricing == pricing && c.offset <= key.0)
        .unwrap_or_else(fresh);
    let resume_at = entry.offset - entry.tail.len() as u64;
    if !continues(path, resume_at, &entry.tail).await? {
        entry = fresh();
    }
    // A final line with no newline yet counts as a whole-file read would count
    // it, without being committed: it may still be mid-write.
    let (mut appended, mut partial) = (Vec::new(), Vec::new());
    let tail = std::mem::take(&mut entry.tail);
    let scanned = scan_rows(path, entry.offset, tail, |row, complete| {
        if complete {
            appended.push(row);
        } else {
            partial.push(row);
        }
    })
    .await?;
    entry.fold.push(&appended);
    entry.offset = scanned.end;
    entry.tail = scanned.tail;
    let summary = if partial.is_empty() {
        entry.fold.summary()
    } else {
        let mut fold = entry.fold.clone();
        fold.push(&partial);
        fold.summary()
    };
    entry.key = key;
    entry.summary = std::sync::Arc::new(summary);
    let summary = entry.summary.clone();
    let mut cache = SUMMARIES.lock().unwrap();
    if cache.len() >= MAX_CACHED_SUMMARIES {
        // Any one of them: with all gone, the next look would read all again.
        let one = cache.keys().next().cloned();
        one.and_then(|one| cache.remove(&one));
    }
    cache.insert(path.to_owned(), entry);
    Ok(summary)
}

/// Claude's sidecar names the parent Agent tool that actually spawned this
/// child. It is optional; a missing or refused file leaves transcript fallback.
async fn read_metadata(transcript_path: &Path, roots: &[PathBuf]) -> Result<Value> {
    const MAX_METADATA_BYTES: u64 = 64 * 1024;
    let expected = transcript_path.with_extension("meta.json");
    let path = tokio::fs::canonicalize(&expected).await?;
    if path != expected || !trusted(&path, roots) {
        bail!("redirected child metadata");
    }
    let file = tokio::fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.len() > MAX_METADATA_BYTES {
        bail!("child metadata too large");
    }
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        bail!("child metadata too large");
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    if !value.is_object() {
        bail!("invalid child metadata");
    }
    Ok(value)
}

/// The agents of the workflow runs of `state` alone.
pub async fn run_artifacts(state: &SessionState) -> Vec<SubagentInfo> {
    let mut of_runs = Vec::new();
    for main in state.transcripts().rev() {
        if let Ok(confined) = ChildDir::open(main).await {
            of_runs.extend(children_of_runs(&confined, state).await);
        }
    }
    of_runs.truncate(MAX_CHILDREN);
    of_runs
}

/// The children of `state` that have a transcript beside one of its own, and
/// the agents of its workflow runs, each up to [`MAX_CHILDREN`].
pub async fn artifacts(state: &SessionState) -> Vec<SubagentInfo> {
    let (mut children, mut of_runs) = (Vec::new(), Vec::new());
    for main in state.transcripts().rev() {
        let Ok(confined) = ChildDir::open(main).await else {
            continue;
        };
        children.extend(children_in(&confined, state).await);
        of_runs.extend(children_of_runs(&confined, state).await);
    }
    children.truncate(MAX_CHILDREN);
    of_runs.truncate(MAX_CHILDREN);
    children.extend(of_runs);
    children
}

async fn children_in(folder: &ChildDir, state: &SessionState) -> Vec<SubagentInfo> {
    let mut children = Vec::new();
    for id in folder.ids().await.iter().take(MAX_CHILDREN * 2) {
        if children.len() == MAX_CHILDREN {
            break;
        }
        children.extend(child_in(folder, id, state).await.map(|(child, _)| child));
    }
    children
}

/// The agents of the workflow runs: those at work, and then those that wrote
/// last.
async fn children_of_runs(folder: &ChildDir, state: &SessionState) -> Vec<SubagentInfo> {
    let Some(base) = folder.directory.parent() else {
        return Vec::new();
    };
    let (mut runs, mut all) = (Vec::new(), Vec::new());
    for (run, folder) in folder.runs().await {
        for id in folder.ids().await {
            let path = folder.directory.join(format!("agent-{id}.jsonl"));
            let meta = tokio::fs::metadata(path).await;
            if let Ok(said) = meta.and_then(|meta| meta.modified()) {
                all.push((said, runs.len(), id));
            }
        }
        runs.push((run, folder));
    }
    let at_work: std::collections::HashSet<_> = (state.subagents.iter())
        .filter(|sub| sub.status == SubagentStatus::Running)
        .map(|sub| sub.id.as_str())
        .collect();
    all.sort_by_cached_key(|(said, run, id)| {
        std::cmp::Reverse((at_work.contains(id.as_str()), *said, *run, id.clone()))
    });
    all.truncate(MAX_CHILDREN);
    let used: std::collections::BTreeSet<_> = all.iter().map(|(_, run, _)| *run).collect();
    let mut read = std::collections::HashMap::new();
    for ix in used {
        let (id, folder) = (runs[ix].0.clone(), runs[ix].1.directory.clone());
        let base = base.to_owned();
        let run = tokio::task::spawn_blocking(move || Run::read(&id, &folder, &base));
        if let Ok(run) = run.await {
            read.insert(ix, run);
        }
    }
    let mut children = Vec::new();
    for (said, ix, id) in all {
        let Some(run) = read.get(&ix) else { continue };
        let Some((mut child, summary)) = child_in(&runs[ix].1, &id, state).await else {
            continue;
        };
        // What was known: whether it ended since is the run's to say.
        let known = state.subagents.iter().find(|s| s.id == id);
        (child.status, child.completed_at) = known
            .map_or((SubagentStatus::Running, None), |known| {
                (known.status, known.completed_at)
            });
        let said = Said {
            at: said,
            last: summary.last_at,
            is_done: summary.completed.is_some(),
        };
        run.settle(&mut child, state, &said);
        children.push(child);
    }
    children
}

/// The child `id` as its files and `state` have it, and its transcript in short.
async fn child_in(
    folder: &ChildDir,
    id: &str,
    state: &SessionState,
) -> Option<(SubagentInfo, std::sync::Arc<RowSummary>)> {
    let path = folder.child(id).await.ok()?;
    let summary = read_summary(&path).await.ok()?;
    let known = state.subagents.iter().find(|s| s.id == id).cloned();
    let mut child = known.unwrap_or_else(|| SubagentInfo::new(id, "Agent", 0));
    if let Ok(metadata) = read_metadata(&path, &folder.roots).await {
        if let Some(kind) = metadata["agentType"].as_str() {
            child.agent_type = text(kind, 256);
        }
        if let Some(description) = metadata["description"].as_str() {
            child.description = Some(text(description, 180));
        }
        if let Some(phase) = metadata["workflowPhase"].as_str() {
            child.workflow_phase = Some(text(phase, 180));
        }
        if let Some(anchor) = metadata["toolUseId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512 && s.bytes().all(|b| b.is_ascii_graphic()))
        {
            child.tool_use_id = Some(anchor.into());
        }
        // A requested model in metadata is not runtime model evidence.
    }
    summary.apply(&mut child);
    Some((child, summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hook_event(name: &str, payload: Value) -> HookEvent {
        HookEvent {
            event: name.into(),
            session_id: "parent".into(),
            cwd: Some("/project".into()),
            timestamp: None,
            payload: payload.as_object().unwrap().clone(),
        }
    }

    /// Frames captured from Claude Code 2.1.286 (`claude -p --output-format
    /// stream-json`) for one foreground Agent call. No hooks were involved.
    fn foreground_agent_frames() -> Vec<Value> {
        vec![
            json!({"type":"system","subtype":"task_started","task_id":"a3b3fa98f26be5951","tool_use_id":"toolu_0189BCcra1oujC1cG3tBgLCw","description":"read readme","subagent_type":"general-purpose","is_backgrounded":false,"spawn_depth":1,"task_type":"local_agent","prompt":"Read README.md and reply with its first line only."}),
            json!({"type":"system","subtype":"task_progress","task_id":"a3b3fa98f26be5951","tool_use_id":"toolu_0189BCcra1oujC1cG3tBgLCw","description":"Reading README.md","subagent_type":"general-purpose","usage":{"total_tokens":15618,"tool_uses":1,"duration_ms":1657},"last_tool_name":"Read"}),
            json!({"type":"system","subtype":"task_updated","task_id":"a3b3fa98f26be5951","patch":{"status":"completed","end_time":1_791_408_091_015_i64}}),
            json!({"type":"system","subtype":"task_notification","task_id":"a3b3fa98f26be5951","tool_use_id":"toolu_0189BCcra1oujC1cG3tBgLCw","status":"completed","summary":"hello world","usage":{"total_tokens":17130,"tool_uses":1,"duration_ms":2975}}),
        ]
    }

    #[test]
    fn stream_frames_open_run_and_close_a_foreground_child_without_hooks() {
        let mut state = SessionState::new("parent".into(), Some("/project".into()));
        state.provider = "claude".into();
        let mode = state.mode;
        let frames = foreground_agent_frames();
        assert!(stream_frame(&mut state, &frames[0]));
        let child = &state.subagents[0];
        assert_eq!(child.id, "a3b3fa98f26be5951");
        assert_eq!(child.agent_type, "general-purpose");
        assert_eq!(child.status, SubagentStatus::Running);
        assert_eq!(child.description.as_deref(), Some("read readme"));
        assert_eq!(
            child.tool_use_id.as_deref(),
            Some("toolu_0189BCcra1oujC1cG3tBgLCw")
        );
        assert!(stream_frame(&mut state, &frames[1]));
        let child = &state.subagents[0];
        assert_eq!(child.description.as_deref(), Some("read readme"));
        assert_eq!(child.last_tool_name.as_deref(), Some("Read"));
        assert_eq!(
            child.last_tool_summary.as_deref(),
            Some("Reading README.md")
        );
        assert_eq!(child.tool_calls, Some(1));
        assert_eq!(child.tokens, Some(15618));
        assert!(stream_frame(&mut state, &frames[2]));
        assert_eq!(state.subagents[0].status, SubagentStatus::Complete);
        assert_eq!(state.subagents[0].completed_at, Some(1791408091015));
        // The notification repeats the end; nothing a client sees changes.
        assert!(!stream_frame(&mut state, &frames[3]));
        assert_eq!(state.subagents.len(), 1);
        assert_eq!(state.mode, mode);
        assert_eq!(state.background_tasks, 0);
    }

    #[test]
    fn stream_frames_ignore_shells_unknown_ids_and_other_providers() {
        let mut state = SessionState::new("parent".into(), None);
        state.provider = "claude".into();
        let shell = json!({"type":"system","subtype":"task_started","task_id":"b1","task_type":"local_bash","description":"npm test","is_backgrounded":true});
        assert!(!stream_frame(&mut state, &shell));
        let orphan = json!({"type":"system","subtype":"task_progress","task_id":"never-started","description":"x"});
        assert!(!stream_frame(&mut state, &orphan));
        let hostile = json!({"type":"system","subtype":"task_started","task_id":"../escape","task_type":"local_agent"});
        assert!(!stream_frame(&mut state, &hostile));
        assert!(state.subagents.is_empty());
        let mut codex = SessionState::new("c".into(), None);
        codex.provider = "codex".into();
        assert!(!stream_frame(&mut codex, &foreground_agent_frames()[0]));
    }

    #[test]
    fn stream_frames_and_hooks_converge_on_one_row() {
        let store = super::super::SessionStore::new();
        store.register_managed("parent", "/project", "claude");
        store.set_transport("parent", super::super::state::Transport::Stream);
        store.set_background_tasks("parent", 3);
        let mut updates = store.subscribe();
        let frames = foreground_agent_frames();
        assert!(store.observe_claude_stream_subagents("parent", &frames[0]));
        assert!(updates.try_recv().is_ok(), "a new child is broadcast");
        // The hook for the same agent enriches the stream's row.
        store.ingest(hook_event(
            "SubagentStart",
            json!({"agent_id":"a3b3fa98f26be5951","agent_type":"general-purpose","model":"claude-haiku-4-5"}),
        ));
        assert!(store.observe_claude_stream_subagents("parent", &frames[2]));
        store.ingest(hook_event(
            "SubagentStop",
            json!({"agent_id":"a3b3fa98f26be5951"}),
        ));
        let state = store.get("parent").unwrap();
        assert_eq!(state.subagents.len(), 1);
        assert_eq!(
            state.subagents[0].model.as_deref(),
            Some("claude-haiku-4-5")
        );
        assert_eq!(state.subagents[0].status, SubagentStatus::Complete);
        assert_eq!(state.subagents[0].completed_at, Some(1791408091015));
        assert_eq!(state.background_tasks, 3, "counts are not ours to touch");
        assert!(!store.observe_claude_stream_subagents("parent", &json!({"type":"assistant"})));
    }

    #[tokio::test]
    async fn metadata_anchors_actual_child_and_preserves_subsecond_timestamps() {
        let root = std::env::temp_dir().join(format!("claude-meta-{}", uuid::Uuid::new_v4()));
        let project = root.join("projects/-project");
        let directory = project.join("parent/subagents");
        std::fs::create_dir_all(&directory).unwrap();
        transcript::allow_root(root.join("projects"));
        let main = project.join("parent.jsonl");
        std::fs::write(&main, "").unwrap();
        let child_path = directory.join("agent-child.jsonl");
        let rows = [
            json!({"type":"user","timestamp":"2026-10-01T10:00:00.125Z","message":{"content":"Inspect actual parser"}}),
            json!({"type":"assistant","timestamp":"2026-10-01T10:00:00.875Z","message":{"model":"claude-sonnet-4-6","stop_reason":"end_turn","content":[{"type":"text","text":"Done"}]}}),
        ];
        std::fs::write(
            &child_path,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let mut state = SessionState::new("parent".into(), Some("/project".into()));
        state.transcript_path = Some(main.canonicalize().unwrap().to_string_lossy().into_owned());
        let fallback = artifacts(&state).await;
        assert_eq!(
            fallback[0].tool_use_id, None,
            "missing metadata must retain usable child fallback"
        );
        assert_eq!(
            fallback[0].description.as_deref(),
            Some("Inspect actual parser")
        );
        assert_eq!(
            fallback[0].completed_at.unwrap() - fallback[0].started_at,
            750
        );
        let metadata_path = directory.join("agent-child.meta.json");
        std::fs::write(&metadata_path,json!({"agentType":"Explore","description":"Bounded parser audit","toolUseId":"toolu-parent-agent","model":"requested-wrong-model"}).to_string()).unwrap();
        let child = artifacts(&state).await;
        assert_eq!(child[0].agent_type, "Explore");
        assert_eq!(
            child[0].description.as_deref(),
            Some("Bounded parser audit")
        );
        assert_eq!(child[0].tool_use_id.as_deref(), Some("toolu-parent-agent"));
        assert_eq!(child[0].model.as_deref(), Some("claude-sonnet-4-6"));
        std::fs::write(&metadata_path,json!({"agentType":"a".repeat(1000),"description":"d".repeat(1000),"toolUseId":"x".repeat(513)}).to_string()).unwrap();
        let bounded = artifacts(&state).await;
        assert_eq!(bounded[0].agent_type.len(), 256);
        assert_eq!(bounded[0].description.as_ref().unwrap().len(), 180);
        assert_eq!(
            bounded[0].tool_use_id, None,
            "oversized identity cannot be clipped into another anchor"
        );
        std::fs::OpenOptions::new()
            .write(true)
            .open(&metadata_path)
            .unwrap()
            .set_len(64 * 1024 + 1)
            .unwrap();
        assert_eq!(artifacts(&state).await[0].tool_use_id, None);
        #[cfg(unix)]
        {
            std::fs::remove_file(&metadata_path).unwrap();
            let other = directory.join("agent-other.meta.json");
            std::fs::write(&other, json!({"toolUseId":"wrong-parent-call"}).to_string()).unwrap();
            std::os::unix::fs::symlink(&other, &metadata_path).unwrap();
            assert_eq!(
                artifacts(&state).await[0].tool_use_id,
                None,
                "same-directory redirect must not attach another child's metadata"
            );
            std::fs::remove_file(&child_path).unwrap();
            let other_transcript = directory.join("other.jsonl");
            std::fs::write(&other_transcript, rows[1].to_string()).unwrap();
            std::os::unix::fs::symlink(&other_transcript, &child_path).unwrap();
            assert!(
                artifacts(&state).await.is_empty(),
                "a redirected JSONL must not substitute another child's sidecar identity"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn unchanged_child_transcripts_reuse_their_parse_until_they_change() {
        let root = std::env::temp_dir().join(format!("claude-cache-{}", uuid::Uuid::new_v4()));
        let project = root.join("projects/-project");
        let directory = project.join("parent/subagents");
        std::fs::create_dir_all(&directory).unwrap();
        transcript::allow_root(root.join("projects"));
        let main = project.join("parent.jsonl");
        std::fs::write(&main, "").unwrap();
        let child_path = directory.join("agent-child.jsonl");
        let first =
            json!({"type":"user","timestamp":"2026-10-01T10:00:00Z","message":{"content":"first"}})
                .to_string();
        std::fs::write(&child_path, &first).unwrap();
        let mut state = SessionState::new("parent".into(), Some("/project".into()));
        state.transcript_path = Some(main.canonicalize().unwrap().to_string_lossy().into_owned());
        assert_eq!(
            artifacts(&state).await[0].description.as_deref(),
            Some("first")
        );
        // Same length and mtime: the cached parse stands in for a re-read.
        let stamp = std::fs::metadata(&child_path).unwrap().modified().unwrap();
        std::fs::write(&child_path, first.replace("first", "other")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&child_path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        assert_eq!(
            artifacts(&state).await[0].description.as_deref(),
            Some("first")
        );
        let done = json!({"type":"assistant","timestamp":"2026-10-01T10:00:02Z","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}});
        std::fs::write(&child_path, format!("{first}\n{done}")).unwrap();
        let child = &artifacts(&state).await[0];
        assert_eq!(child.status, SubagentStatus::Complete);
        assert_eq!(child.completed_at.unwrap() - child.started_at, 2000);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn incremental_child_summary_equals_a_whole_file_read() {
        let root = std::env::temp_dir().join(format!("claude-incr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("agent-child.jsonl");
        let rows = [
            json!({"type":"user","timestamp":"2026-10-01T10:00:01Z","message":{"content":"Audit the parser"}}),
            json!({"type":"assistant","timestamp":"2026-10-01T10:00:02Z","message":{"id":"m1","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":3,"cache_read_input_tokens":100},"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/a.rs"}}]}}),
            json!({"type":"user","timestamp":"2026-10-01T10:00:03Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            // A streamed row repeating m1's usage must count once across reads.
            json!({"type":"assistant","timestamp":"2026-10-01T10:00:04Z","message":{"id":"m1","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":3,"cache_read_input_tokens":100},"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"cargo test"}}]}}),
            json!({"type":"assistant","timestamp":"2026-10-01T10:00:00Z","message":{"id":"m2","model":"claude-haiku-4-5","usage":{"input_tokens":5,"output_tokens":7},"content":[{"type":"text","text":"x"}]}}),
            json!({"type":"assistant","timestamp":"2026-10-01T10:00:09Z","message":{"id":"m3","stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1},"content":[{"type":"text","text":"Done"}]}}),
        ]
        .map(|row| row.to_string());
        let full = |path: &Path| {
            let rows = parse_rows(&std::fs::read(path).unwrap());
            RowSummary::from_rows(&rows)
        };
        let mut written = String::new();
        for (i, row) in rows.iter().enumerate() {
            // Each row lands in two writes, so some reads see a torn last line
            // and others a complete final row with no newline yet.
            let (head, rest) = row.split_at(row.len() / 2);
            for piece in [head, rest, "\n"] {
                written.push_str(piece);
                std::fs::write(&path, &written).unwrap();
                let incremental = read_summary(&path).await.unwrap();
                assert_eq!(*incremental, full(&path), "row {i}, after {piece:?}");
            }
        }
        let summary = read_summary(&path).await.unwrap();
        assert_eq!(summary.tokens, Some(10 + 3 + 100 + 5 + 7 + 1 + 1));
        assert_eq!(summary.tool_calls, 2);
        assert!(summary.completed.is_some());
        // Rewritten shorter, then rewritten in place at the same length (its
        // last row, which the kept tail covers — the same append-only check
        // as the usage fold): both fold from the top rather than resuming past
        // bytes that changed.
        let shorter = format!("{}\n{}\n", rows[0], rows[1]);
        std::fs::write(&path, &shorter).unwrap();
        assert_eq!(*read_summary(&path).await.unwrap(), full(&path));
        let mut longer = shorter.clone();
        longer.push_str(&rows[4]);
        longer.push('\n');
        std::fs::write(&path, &longer).unwrap();
        assert_eq!(*read_summary(&path).await.unwrap(), full(&path));
        let before = read_summary(&path).await.unwrap();
        let replaced = longer.replace("10:00:00Z", "09:00:00Z");
        assert_eq!(replaced.len(), longer.len());
        std::fs::write(&path, format!("{replaced}{}\n", rows[5])).unwrap();
        let after = read_summary(&path).await.unwrap();
        assert_eq!(*after, full(&path));
        assert_ne!(after.started_at, before.started_at);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_hooks_enrich_children_without_claiming_pending_or_counts() {
        let store = super::super::SessionStore::new();
        store.register_managed("parent", "/project", "claude");
        store.set_transport("parent", super::super::state::Transport::Stream);
        store.set_managed_mode(
            "parent",
            super::super::SessionMode::Approval,
            super::super::state::PendingWrite::Park(
                super::super::state::PendingOwner::Primary,
                super::super::state::Pending::Approval {
                    tool: Some("Read".into()),
                    summary: None,
                    raw: Value::Null,
                },
            ),
        );
        store.set_background_tasks("parent", 7);
        store.ingest(hook_event(
            "SessionStart",
            json!({"transcript_path":"/parent.jsonl"}),
        ));
        for name in [
            "SubagentStart",
            "SubagentStart",
            "PreToolUse",
            "SubagentStop",
        ] {
            store.ingest(hook_event(name, json!({"agent_id":"child","agent_type":"Explore","tool_name":"Read","tool_input":{"file_path":"src/lib.rs"}})));
        }
        store.ingest(hook_event(
            "PreToolUse",
            json!({"agent_id":"child","tool_name":"Read","transcript_path":"/child.jsonl"}),
        ));
        let state = store.get("parent").unwrap();
        assert_eq!(state.mode, super::super::SessionMode::Approval);
        assert!(state.pending().is_some());
        assert_eq!(state.background_tasks, 7);
        assert_eq!(state.transcript_path.as_deref(), Some("/parent.jsonl"));
        assert_eq!(state.subagents.len(), 1);
        assert_eq!(state.subagents[0].status, SubagentStatus::Complete);
        assert_eq!(state.subagents[0].last_tool_name.as_deref(), Some("Read"));
        store.ingest(hook_event(
            "SubagentStart",
            json!({"agent_id":"detached","agent_type":"Explore"}),
        ));
        store.set_managed_mode(
            "parent",
            super::super::SessionMode::Input,
            super::super::state::PendingWrite::Resolve(super::super::state::PendingOwner::Primary),
        );
        let idle = store.get("parent").unwrap();
        assert_eq!(
            idle.subagents
                .iter()
                .find(|s| s.id == "detached")
                .unwrap()
                .status,
            SubagentStatus::Running
        );
        assert_eq!(idle.background_tasks, 7);
        let observed = idle.clone();
        store.ingest(hook_event("SubagentStop", json!({"agent_id":"detached"})));
        store.ingest(hook_event("PreToolUse",json!({"agent_id":"child","tool_name":"Bash","tool_input":{"command":"newer activity"}})));
        store.enrich_claude_artifacts(&observed, "/parent.jsonl", observed.subagents.clone());
        let merged = store.get("parent").unwrap();
        assert_eq!(
            merged
                .subagents
                .iter()
                .find(|s| s.id == "detached")
                .unwrap()
                .status,
            SubagentStatus::Complete
        );
        assert_eq!(
            merged
                .subagents
                .iter()
                .find(|s| s.id == "child")
                .unwrap()
                .last_tool_name
                .as_deref(),
            Some("Bash")
        );
    }

    #[test]
    fn a_childs_start_stays_as_it_was_told_when_its_transcript_says_another() {
        let mut state = SessionState::new("parent".into(), None);
        let start = json!({"type":"system","subtype":"task_started","task_type":"local_agent","task_id":"child"});
        let finish = json!({"type":"system","subtype":"task_updated","task_id":"child","patch":{"status":"completed"}});
        let written = |before: i64| RowSummary {
            started_at: Some(now() - before),
            completed: Some(Some(now() - before + 1)),
            ..Default::default()
        };
        assert!(stream_frame(&mut state, &start));
        let told = state.subagents[0].started_at;
        written(3).apply(&mut state.subagents[0]);
        assert_eq!(state.subagents[0].started_at, told);

        // Its second run is not over because the first one was.
        stream_frame(&mut state, &finish);
        stream_frame(&mut state, &start);
        let again = state.subagents[0].started_at;
        assert!(again >= told);
        written(5_000).apply(&mut state.subagents[0]);
        assert_eq!(state.subagents[0].started_at, again);
        assert_eq!(state.subagents[0].status, SubagentStatus::Running);

        // Read back after a restart: when it began is in its transcript only.
        state.subagents.clear();
        state.replaying = true;
        stream_frame(&mut state, &start);
        let summary = written(5_000);
        summary.apply(&mut state.subagents[0]);
        assert_eq!(Some(state.subagents[0].started_at), summary.started_at);
        assert_eq!(state.subagents[0].status, SubagentStatus::Complete);
    }

    /// Claude Code writes its context attachments into child transcripts; a
    /// `prompt_snapshot` row alone runs to ~250 KB, so a working subagent
    /// passes 4 MB within a few dozen tool calls. Such a child still replays
    /// and summarizes, and its attachments never reach either.
    #[tokio::test]
    async fn attachment_heavy_child_transcripts_replay_and_summarize() {
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let parent = format!("parent{unique}");
        let cwd = format!("/project{unique}");
        let root = std::env::temp_dir().join(format!("claude-heavy-{unique}"));
        let projects = root.join("projects");
        let project = projects.join(transcript::project_dir_name(&cwd).unwrap());
        let child_dir = project.join(&parent).join("subagents");
        std::fs::create_dir_all(&child_dir).unwrap();
        transcript::allow_root(projects);
        std::fs::write(project.join(format!("{parent}.jsonl")), "").unwrap();
        let snapshot =
            json!({"type":"attachment","isSidechain":true,"timestamp":"2026-10-01T09:00:00Z",
            "attachment":{"type":"prompt_snapshot","text":"x".repeat(250 * 1024)}})
            .to_string();
        let mut lines = vec![
            json!({"type":"user","isSidechain":true,"timestamp":"2026-10-01T10:00:00Z",
            "message":{"content":"Audit the parser"}})
            .to_string(),
        ];
        for i in 0..24 {
            lines.push(snapshot.clone());
            lines.push(json!({"type":"assistant","isSidechain":true,"timestamp":"2026-10-01T10:00:01Z",
                "message":{"id":format!("m{i}"),"model":"claude-sonnet-4-6","usage":{"input_tokens":1,"output_tokens":1},
                "content":[{"type":"tool_use","id":format!("t{i}"),"name":"Read","input":{"file_path":"a.rs"}}]}})
            .to_string());
            lines.push(json!({"type":"user","isSidechain":true,"message":{"content":[{"type":"tool_result","tool_use_id":format!("t{i}"),"content":"ok"}]}}).to_string());
        }
        let path = child_dir.join("agent-child.jsonl");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 4 * 1024 * 1024);
        let mut state = SessionState::new(parent.clone(), Some(cwd.clone()));
        state.transcript_path = discover_parent(&state).await;
        state.subagents = artifacts(&state).await;
        let child = &state.subagents[0];
        assert_eq!(child.tool_calls, Some(24));
        assert_eq!(child.tokens, Some(48));
        // An attachment's timestamp is not the child's start.
        assert_eq!(
            child.started_at,
            milliseconds(
                time::OffsetDateTime::parse(
                    "2026-10-01T10:00:00Z",
                    &time::format_description::well_known::Rfc3339
                )
                .unwrap()
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn exact_parent_discovery_and_confined_child_replay_keep_raw_blocks() {
        // Transcript roots are process-global, and discovery searches every
        // registered root: a session id and project shared with another test
        // let this test find that test's transcript. Both are unique here.
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let parent = format!("parent{unique}");
        let cwd = format!("/project{unique}");
        let root = std::env::temp_dir().join(format!("claude-child-{unique}"));
        let projects = root.join("projects");
        let project = projects.join(transcript::project_dir_name(&cwd).unwrap());
        let child_dir = project.join(&parent).join("subagents");
        std::fs::create_dir_all(&child_dir).unwrap();
        transcript::allow_root(projects);
        let main = project.join(format!("{parent}.jsonl"));
        std::fs::write(&main, "").unwrap();
        let rows = [
            json!({"type":"user","isSidechain":true,"message":{"content":[{"type":"text","text":"Inspect parser"}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"id":"msg-1","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":3},"content":[{"type":"tool_use","id":"read","name":"Read","input":{"file_path":"src/lib.rs"}}]}}),
            json!({"type":"user","isSidechain":true,"message":{"content":[{"type":"tool_result","tool_use_id":"read","content":"source"}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"Checked"}]}}),
        ];
        std::fs::write(
            child_dir.join("agent-child.jsonl"),
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let mut state = SessionState::new(parent.clone(), Some(cwd.clone()));
        state.mode = super::super::SessionMode::Input;
        state.transcript_path = discover_parent(&state).await;
        assert_eq!(
            Path::new(state.transcript_path.as_deref().unwrap()),
            main.canonicalize().unwrap()
        );
        state.subagents = artifacts(&state).await;
        assert_eq!(state.subagents.len(), 1);
        assert_eq!(state.subagents[0].tokens, Some(13));
        assert_eq!(
            state.subagents[0].model.as_deref(),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(state.subagents[0].tool_calls, Some(1));
        assert_eq!(
            state.subagents[0].status,
            SubagentStatus::Running,
            "an idle parent is not evidence that its child stopped"
        );
        assert_eq!(state.subagents[0].completed_at, None);
        let files = child_files(&main).await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "child");
        assert!(files[0].1.ends_with("subagents/agent-child.jsonl"));
        let zero = json!({"type":"assistant","message":{"id":"zero","model":"claude-sonnet-4-6","usage":{"input_tokens":0,"output_tokens":0},"content":[]}});
        std::fs::write(child_dir.join("agent-child.jsonl"), zero.to_string()).unwrap();
        let zero = artifacts(&state).await;
        assert_eq!(zero[0].tokens, Some(0));
        assert_eq!(zero[0].cost_usd, Some(0.0));
        let rows = (0..2005).map(|i| json!({"type":"assistant","message":{"content":[{"type":"text","text":format!("Row {i}")}]}}).to_string()).collect::<Vec<_>>();
        std::fs::write(
            child_dir.join("agent-child.jsonl"),
            format!("null\n[]\n{}", rows.join("\n")),
        )
        .unwrap();
        let absent = artifacts(&state).await;
        assert_eq!(absent[0].tokens, None);
        assert_eq!(absent[0].cost_usd, None);
        assert_eq!(absent[0].started_at, 0);
        #[cfg(unix)]
        {
            std::fs::remove_file(child_dir.join("agent-child.jsonl")).unwrap();
            std::os::unix::fs::symlink(&main, child_dir.join("agent-child.jsonl")).unwrap();
            assert!(child_files(&main).await.is_empty(), "a link is not a child");
            let other = project.join("other.jsonl");
            std::fs::write(&other, "{}").unwrap();
            std::fs::remove_file(&main).unwrap();
            std::os::unix::fs::symlink(&other, &main).unwrap();
            assert!(
                discover_parent(&state).await.is_none(),
                "an exact filename symlink must not adopt another session"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A paused session read back after a restart has no recorded path: its
    /// transcript is found under the folder Claude Code really names (every
    /// non-alphanumeric is `-`), under its own profile's root, or by its id.
    #[tokio::test]
    async fn discovery_finds_transcripts_claude_named_its_own_way() {
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let base = std::env::temp_dir().join(format!("claude-discover-{unique}"));
        let state = |id: &str, cwd: &str, config_root: Option<&Path>| {
            let mut state = SessionState::new(id.to_owned(), Some(cwd.to_owned()));
            state.provider = crate::session::Provider::Claude;
            state.config_root = config_root.map(|root| root.to_string_lossy().into_owned());
            state
        };
        let write = |projects: &Path, folder: &str, id: &str| {
            let dir = projects.join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{id}.jsonl"));
            std::fs::write(&file, "{}").unwrap();
            std::fs::canonicalize(file)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };

        // A dot and an underscore in the cwd: Claude's folder, not ours.
        let registered = base.join("registered").join("projects");
        transcript::allow_root(registered.clone());
        let cwd = format!("/home/dj.t/{unique}/my_app");
        let named = transcript::claude_project_dir_name(&cwd).unwrap();
        assert_ne!(Some(&named), transcript::project_dir_name(&cwd).as_ref());
        let dotted = format!("dotted{unique}");
        let expected = write(&registered, &named, &dotted);
        assert_eq!(
            discover_parent(&state(&dotted, &cwd, None)).await,
            Some(expected)
        );

        // A profile root no spawn registered in this process.
        let profile = base.join("profile");
        let profiled = format!("profiled{unique}");
        let cwd = format!("/work{unique}");
        let expected = write(
            &profile.join("projects"),
            &transcript::project_dir_name(&cwd).unwrap(),
            &profiled,
        );
        assert_eq!(discover_parent(&state(&profiled, &cwd, None)).await, None);
        assert_eq!(
            discover_parent(&state(&profiled, &cwd, Some(&profile))).await,
            Some(expected)
        );

        // A folder name nothing predicts: found by the id alone.
        let hashed = format!("hashed{unique}");
        let expected = write(&registered, &format!("-very-long-{unique}-abc123"), &hashed);
        assert_eq!(
            discover_parent(&state(&hashed, &format!("/elsewhere{unique}"), None)).await,
            Some(expected)
        );
        assert_eq!(
            discover_parent(&state(&format!("missing{unique}"), "/x", None)).await,
            None
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn claudes_folder_names_replace_every_non_alphanumeric() {
        assert_eq!(
            transcript::claude_project_dir_name("/home/u/my.app_v2/").as_deref(),
            Some("-home-u-my-app-v2")
        );
        assert_eq!(
            transcript::claude_project_dir_name(r"C:\Users\dj.touchette\BI-GIT").as_deref(),
            Some("C--Users-dj-touchette-BI-GIT")
        );
        assert_eq!(transcript::claude_project_dir_name(""), None);
    }
}
