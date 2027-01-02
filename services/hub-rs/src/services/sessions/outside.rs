//! Outside conversations: the ones a person started with plain `claude` or
//! `codex`, not through Workspacer. `sessions.outside` lists them and
//! `launch.continueOutside` continues one in a copy (`launch::continue_outside`).
//!
//! The CLIs' own transcripts are the only record of them. They are opened
//! for reading, a bounded piece from the start of each, and never written.
//!
//! Left out: everything that is a session here already (asked of the
//! engine's history, and of the launch records, which outlive it), subagents'
//! transcripts, headless runs (`claude -p`, an SDK, `codex exec`) and
//! conversations in which nobody said anything. One continued here is left
//! out too, until its terminal goes on with it.
use crate::services::{
    accounts::profiles::{Profile, Profiles, ambient_root, config_root},
    launch::agent_lifecycle::Lifecycle,
};
use anyhow::{Result, anyhow, bail, ensure};
use claudemon::{
    daemon::embedded::{Command, EmbeddedClient},
    session::conversation::injected_context,
    session::transcript::{claude_project_dir_name, project_dir_name},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};
use workspacer_kernel::methods;

/// Only the most recent files are looked at, however many a machine has.
const MAX_FILES: usize = 5_000;
/// How much of a transcript is read for its folder and first words, past
/// Codex's first line, which alone can be large.
const HEAD_BYTES: u64 = 256 * 1024;
const MAX_META_BYTES: u64 = 4 * 1024 * 1024;
const TITLE_CHARS: usize = 100;
const DEFAULT_LIMIT: u64 = 50;
const MAX_LIMIT: u64 = 100;

/// What the start of a transcript says.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Head {
    cwd: String,
    /// What the person said first; empty when it lies past [`HEAD_BYTES`].
    title: String,
}

/// One conversation, and what continuing it needs.
#[derive(Clone, Debug)]
pub(crate) struct Conversation {
    pub provider: &'static str,
    /// Claude's session id, or Codex's thread id.
    pub id: String,
    pub path: PathBuf,
    pub cwd: String,
    pub title: String,
    /// The launch profile whose account holds it; none for the CLI's own login.
    pub profile: Option<String>,
    updated_at: i64,
}

/// A transcript, before it is read.
#[derive(Clone, Debug)]
struct File {
    provider: &'static str,
    id: String,
    path: PathBuf,
    /// Where its beginning is.
    first: PathBuf,
    modified: SystemTime,
    len: u64,
    root: usize,
}
impl File {
    fn at(&self) -> i64 {
        chrono::DateTime::<chrono::Utc>::from(self.modified).timestamp_millis()
    }
}

/// One account's transcripts.
#[derive(Clone, Debug)]
struct Root {
    provider: &'static str,
    directory: PathBuf,
    profile: Option<Profile>,
    /// A new session would run on another account.
    other_account: bool,
}

type Heads = HashMap<PathBuf, (SystemTime, u64, Option<Head>)>;

pub(crate) struct Outside {
    profiles: Profiles,
    home: PathBuf,
    engine: Option<EmbeddedClient>,
    lifecycle: Option<Arc<Lifecycle>>,
    /// A head is read once for each state of its file.
    heads: Mutex<Heads>,
}

/// `sessions.outside {query?, cursor?, limit?}`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Params {
    query: Value,
    cursor: Value,
    limit: Value,
}

/// Where a page starts: strictly after this conversation, newest first.
type Position = (i64, String, String);

struct Ask {
    words: Vec<String>,
    after: Option<Position>,
    limit: usize,
}

impl Params {
    fn check(&self) -> Result<Ask> {
        let text = |value: &Value, key: &str| -> Result<String> {
            match value {
                Value::Null => Ok(String::new()),
                Value::String(text) if text.len() <= 200 && !text.chars().any(char::is_control) => {
                    Ok(text.trim().to_owned())
                }
                _ => bail!("sessions.outside: invalid {key}"),
            }
        };
        let cursor = text(&self.cursor, "cursor")?;
        let after = (!cursor.is_empty())
            .then(|| -> Option<Position> {
                let mut parts = cursor.splitn(3, ':');
                Some((
                    parts.next()?.parse().ok()?,
                    parts.next()?.to_owned(),
                    parts.next()?.to_owned(),
                ))
            })
            .map(|at| at.ok_or_else(|| anyhow!("sessions.outside: invalid cursor")))
            .transpose()?;
        let limit = match &self.limit {
            Value::Null => DEFAULT_LIMIT,
            value => value
                .as_u64()
                .filter(|n| (1..=MAX_LIMIT).contains(n))
                .ok_or_else(|| anyhow!("sessions.outside: limit must be 1-{MAX_LIMIT}"))?,
        } as usize;
        Ok(Ask {
            words: text(&self.query, "query")?
                .to_lowercase()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            after,
            limit,
        })
    }
}

impl Outside {
    pub(crate) fn new(
        directory: PathBuf,
        home: PathBuf,
        engine: Option<EmbeddedClient>,
        lifecycle: Option<Arc<Lifecycle>>,
    ) -> Self {
        Self {
            profiles: Profiles::with_home(directory, home.clone()),
            home,
            engine,
            lifecycle,
            heads: Mutex::default(),
        }
    }

    /// `{conversations: [{provider, id, cwd, title, updatedAt, folderExists,
    /// account?}], next?, truncated}`, newest first. `account` names the
    /// launch profile when it is not the one a new session would run on.
    async fn list(self: &Arc<Self>, params: Params) -> Result<Value> {
        let ask = params.check()?;
        let service = self.clone();
        let (roots, files, truncated) =
            tokio::task::spawn_blocking(move || service.files()).await?;
        let taken = self.taken(&files).await?;
        let service = self.clone();
        tokio::task::spawn_blocking(move || service.page(&ask, &roots, &files, &taken, truncated))
            .await
            .map_err(Into::into)
    }

    /// Find `id` again for a launch. The caller names no file: only what
    /// this hub itself finds among the CLIs' transcripts is ever continued.
    pub(crate) async fn find(self: &Arc<Self>, provider: &str, id: &str) -> Result<Conversation> {
        let service = self.clone();
        let (provider, id) = (provider.to_owned(), id.to_owned());
        let (roots, file) = tokio::task::spawn_blocking(move || {
            let (roots, files, _) = service.files();
            let file = files
                .into_iter()
                .find(|file| file.provider == provider && file.id == id);
            (roots, file)
        })
        .await?;
        let file = file.ok_or_else(|| {
            anyhow!("that conversation was not found on this machine; it may have been deleted")
        })?;
        // Not the "continued already" case: that is the person's to repeat.
        if self.launched().contains(&file.id)
            || self.known(vec![file.id.clone()]).await?.contains(&file.id)
        {
            bail!("that conversation is already a session here; open it from History");
        }
        let service = self.clone();
        tokio::task::spawn_blocking(move || service.read(&roots, &file))
            .await?
            .ok_or_else(|| anyhow!("that is not a conversation that can be continued"))
    }

    /// The accounts whose transcripts to look through, the one a new session
    /// would run on first. Several often link one folder (`shareAssets`):
    /// the first keeps it.
    fn roots(&self) -> Vec<Root> {
        let mut roots: Vec<Root> = Vec::new();
        for (provider, folder, transcripts, variable) in [
            ("claude", ".claude", "projects", "CLAUDE_CONFIG_DIR"),
            ("codex", ".codex", "sessions", "CODEX_HOME"),
        ] {
            let chosen = self.profiles.default_for(provider);
            let default = chosen.as_ref().map(|p| p.id.clone());
            let mut accounts = vec![chosen.clone()];
            accounts.extend(chosen.is_some().then_some(None));
            accounts.extend(
                self.profiles
                    .list()
                    .into_iter()
                    .filter(|p| p.serves(provider) && Some(&p.id) != default.as_ref())
                    .map(Some),
            );
            for profile in accounts {
                let base = profile
                    .as_ref()
                    .and_then(|p| config_root(p, &self.home))
                    .or_else(|| ambient_root(variable, &self.home))
                    .unwrap_or_else(|| self.home.join(folder));
                let Ok(directory) = std::fs::canonicalize(base.join(transcripts)) else {
                    continue;
                };
                if roots
                    .iter()
                    .any(|root| root.provider == provider && root.directory == directory)
                {
                    continue;
                }
                roots.push(Root {
                    provider,
                    directory,
                    other_account: profile.as_ref().map(|p| &p.id) != default.as_ref(),
                    profile,
                });
            }
        }
        roots
    }

    /// Every transcript of every account by file name and date alone,
    /// newest first, and whether the oldest were left out.
    fn files(&self) -> (Vec<Root>, Vec<File>, bool) {
        let roots = self.roots();
        let mut files = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            // Claude: <folder>/<id>.jsonl. Codex: YYYY/MM/DD/rollout-….jsonl.
            let depth = if root.provider == "claude" { 1 } else { 3 };
            collect(&root.directory, depth, &mut |entry| {
                let name = entry.file_name();
                let id = match root.provider {
                    "claude" => claude_id(name.to_str()?),
                    _ => codex_id(name.to_str()?),
                }?;
                // Never follows a link: `is_file` is false for one.
                let metadata = entry.metadata().ok().filter(|m| m.is_file())?;
                files.push(File {
                    provider: root.provider,
                    id: id.to_owned(),
                    path: entry.path(),
                    first: entry.path(),
                    modified: metadata.modified().ok()?,
                    len: metadata.len(),
                    root: index,
                });
                Some(())
            });
        }
        files.sort_by(|a, b| {
            b.at()
                .cmp(&a.at())
                .then_with(|| (a.provider, &a.id).cmp(&(b.provider, &b.id)))
        });
        // A Codex conversation that went back to an earlier message goes on in
        // another file, `…-<id>_<another id>.jsonl`.
        let begins = |file: &File| {
            !file
                .path
                .to_string_lossy()
                .contains(&format!("{}_", file.id))
        };
        let first: HashMap<String, PathBuf> = files
            .iter()
            .filter(|file| file.provider == "codex" && begins(file))
            .map(|file| (file.id.clone(), file.path.clone()))
            .collect();
        for file in &mut files {
            if let Some(first) = first.get(&file.id).filter(|_| file.provider == "codex") {
                file.first.clone_from(first);
            }
        }
        // The same conversation in two accounts' folders is one row.
        let mut seen = HashSet::new();
        files.retain(|file| seen.insert((file.provider, file.id.clone())));
        let truncated = files.len() > MAX_FILES;
        files.truncate(MAX_FILES);
        (roots, files, truncated)
    }

    /// Which of `ids` the engine has as sessions, or knows a session by.
    async fn known(&self, ids: Vec<String>) -> Result<HashSet<String>> {
        let Some(engine) = &self.engine else {
            return Ok(HashSet::new());
        };
        let answer = engine
            .request(Command::Request {
                method: "POST".into(),
                path: "/history/known".into(),
                payload: Some(json!({"ids": ids})),
            })
            .await?;
        Ok(answer["known"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect())
    }

    /// The ids of every session this hub ever launched, forgotten since or
    /// not.
    fn launched(&self) -> HashSet<String> {
        let lifecycle = self.lifecycle.as_ref();
        lifecycle.map_or_else(HashSet::new, |l| l.conversations())
    }

    /// Which of `ids` were sessions of this hub and were deleted from History:
    /// that leaves the CLIs' own files.
    pub(crate) async fn deleted(&self, ids: Vec<String>) -> Result<HashSet<String>> {
        let launched = self.launched();
        let mut gone: HashSet<_> = { ids.into_iter() }
            .filter(|id| launched.contains(id))
            .collect();
        if !gone.is_empty() {
            let known = self.known(gone.iter().cloned().collect()).await?;
            gone.retain(|id| !known.contains(id));
        }
        Ok(gone)
    }

    /// The conversations not to list: sessions here, and those a session
    /// here continues that did not go on after it.
    async fn taken(&self, files: &[File]) -> Result<HashSet<String>> {
        // The original, its copy, and when it was copied.
        let mut copies: Vec<(String, String, i64)> = Vec::new();
        if let Some(lifecycle) = &self.lifecycle {
            for (id, record) in lifecycle.records() {
                let from = &record.metadata["forkedFrom"];
                if let (Some(original), Some(at)) =
                    (from["sessionId"].as_str(), from["outside"]["at"].as_i64())
                {
                    copies.push((original.to_owned(), id, at));
                }
            }
        }
        let mut ids: Vec<String> = files.iter().map(|file| file.id.clone()).collect();
        ids.extend(copies.iter().map(|(_, copy, _)| copy.clone()));
        let known = self.known(ids).await?;
        let launched = self.launched();
        // The latest copy still here (a deleted one gives its original back).
        let mut copied: HashMap<String, i64> = HashMap::new();
        for (original, copy, at) in copies {
            if known.contains(&copy) {
                let last = copied.entry(original).or_insert(at);
                *last = at.max(*last);
            }
        }
        Ok(files
            .iter()
            .filter(|file| {
                known.contains(&file.id)
                    || launched.contains(&file.id)
                    || copied.get(&file.id).is_some_and(|at| file.at() <= *at)
            })
            .map(|file| file.id.clone())
            .collect())
    }

    fn page(
        &self,
        ask: &Ask,
        roots: &[Root],
        files: &[File],
        taken: &HashSet<String>,
        truncated: bool,
    ) -> Value {
        let mut rows: Vec<Value> = Vec::new();
        let mut last = String::new();
        let mut more = false;
        for file in files {
            if taken.contains(&file.id)
                || ask.after.as_ref().is_some_and(|(at, provider, id)| {
                    // Newest first, then by provider and id.
                    (-file.at(), file.provider, file.id.as_str())
                        <= (-*at, provider.as_str(), id.as_str())
                })
            {
                continue;
            }
            let Some(found) = self.read(roots, file) else {
                continue;
            };
            let text = format!("{} {} {}", found.title, found.cwd, found.provider).to_lowercase();
            if !ask.words.iter().all(|word| text.contains(word)) {
                continue;
            }
            if rows.len() == ask.limit {
                more = true;
                break;
            }
            last = format!("{}:{}:{}", found.updated_at, found.provider, found.id);
            let root = &roots[file.root];
            let mut row = json!({
                "provider": found.provider,
                "id": found.id,
                "cwd": found.cwd,
                "title": found.title,
                "updatedAt": found.updated_at,
                "folderExists": Path::new(&found.cwd).is_dir(),
            });
            if root.other_account {
                row["account"] = json!(
                    root.profile
                        .as_ref()
                        .map_or("the CLI's own login", |p| p.name.as_str())
                );
            }
            rows.push(row);
        }
        let mut reply = json!({"conversations": rows, "truncated": truncated});
        if more {
            reply["next"] = json!(last);
        }
        // Files that have gone, or fell off the end.
        let present: HashSet<&PathBuf> = files.iter().map(|file| &file.path).collect();
        self.heads
            .lock()
            .unwrap()
            .retain(|path, _| present.contains(path));
        reply
    }

    /// What `file` holds; `None` when it is no conversation a person had.
    fn read(&self, roots: &[Root], file: &File) -> Option<Conversation> {
        let cached = self
            .heads
            .lock()
            .unwrap()
            .get(&file.path)
            .filter(|(modified, len, _)| *modified == file.modified && *len == file.len)
            .map(|(_, _, head)| head.clone());
        let head = match cached {
            Some(head) => head,
            None => {
                // One that cannot be opened now is asked again next time.
                let reader = open(&file.first).ok()?;
                let head = match file.provider {
                    "claude" => {
                        let folder = file.path.parent()?.file_name()?.to_str()?;
                        claude_head(reader, folder, &file.id)
                    }
                    _ => codex_head(reader, &file.id),
                };
                self.heads
                    .lock()
                    .unwrap()
                    .insert(file.path.clone(), (file.modified, file.len, head.clone()));
                head
            }
        }?;
        Some(Conversation {
            provider: file.provider,
            id: file.id.clone(),
            path: file.path.clone(),
            cwd: head.cwd,
            title: head.title,
            profile: roots[file.root].profile.as_ref().map(|p| p.id.clone()),
            updated_at: file.at(),
        })
    }
}

/// Hand every entry `depth` folders below `directory` to `visit`.
fn collect(
    directory: &Path,
    depth: usize,
    visit: &mut impl FnMut(&std::fs::DirEntry) -> Option<()>,
) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        if depth == 0 {
            visit(&entry);
        } else if entry.path().is_dir() {
            collect(&entry.path(), depth - 1, visit);
        }
    }
}

fn claude_id(name: &str) -> Option<&str> {
    let id = name.strip_suffix(".jsonl")?;
    // `agent-<id>.jsonl` is a subagent's.
    uuid::Uuid::parse_str(id).is_ok().then_some(id)
}

/// `rollout-<date>-<thread id>.jsonl`, or `…-<thread id>_<another id>.jsonl`.
fn codex_id(name: &str) -> Option<&str> {
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let stem = stem.split_once('_').map_or(stem, |(first, _)| first);
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    uuid::Uuid::parse_str(id).is_ok().then_some(id)
}

fn open(path: &Path) -> std::io::Result<std::io::BufReader<std::fs::File>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    Ok(std::io::BufReader::new(options.open(path)?))
}

/// One line as JSON within `limit` bytes. `None` at the end or the limit;
/// a line that is no JSON is `Null`.
fn row(reader: &mut impl BufRead, left: &mut u64) -> Option<Value> {
    let mut line = Vec::new();
    let read = reader.take(*left).read_until(b'\n', &mut line).ok()? as u64;
    *left -= read;
    (read > 0).then(|| serde_json::from_slice(&line).unwrap_or(Value::Null))
}

/// The text blocks of a message's `content`.
fn said(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        _ => content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn title(text: &str) -> String {
    // Pasted text can hold what a one-line title must not: terminal codes,
    // and marks that turn the text around it.
    let hidden = |c: &char| {
        c.is_control()
            || matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let words = text
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !hidden(c)).collect());
    let words: Vec<String> = words.filter(|word: &String| !word.is_empty()).collect();
    words.join(" ").chars().take(TITLE_CHARS).collect()
}

/// What `<tag>…</tag>` holds in `text`.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{tag}>"))?;
    Some(rest.split_once(&format!("</{tag}>"))?.0.trim())
}

/// Text Claude Code itself writes in the user's name.
fn claude_wrote(text: &str) -> bool {
    [
        "<command-",
        "<local-command-",
        "<bash-",
        "<system-reminder>",
        "<ide_",
        "<task-notification>",
        "Caveat: The messages below",
        "[Request interrupted",
    ]
    .iter()
    .any(|start| text.trim_start().starts_with(start))
}

fn claude_head(mut reader: impl BufRead, folder: &str, id: &str) -> Option<Head> {
    let mut left = HEAD_BYTES;
    let (mut cwd, mut first_cwd) = (None, None);
    let (mut words, mut command, mut name) = (None, None, None);
    let mut answered = false;
    while let Some(row) = row(&mut reader, &mut left) {
        // A subagent's transcript, or a run no person sat at.
        if row["isSidechain"] == true
            || row["entrypoint"]
                .as_str()
                .is_some_and(|entry| entry.starts_with("sdk"))
        {
            return None;
        }
        if let Some(here) = row["cwd"].as_str().filter(|cwd| !cwd.is_empty()) {
            // The folder `claude --resume` looks in is the one it was started
            // in; a `cd` changes later rows.
            let started = [claude_project_dir_name(here), project_dir_name(here)];
            if cwd.is_none() && started.iter().flatten().any(|name| name == folder) {
                cwd = Some(here.to_owned());
            }
            first_cwd.get_or_insert_with(|| here.to_owned());
        }
        match row["type"].as_str() {
            Some("assistant") => answered = true,
            Some("custom-title") => {
                name = row["customTitle"].as_str().map(str::to_owned).or(name);
            }
            Some("user") if row["isMeta"] != true && row["isCompactSummary"] != true => {
                let text = said(&row["message"]["content"]);
                let text =
                    claudemon::session::launch_preamble::strip_guarded(id, &text).unwrap_or(&text);
                let text = &*claudemon::session::pasted::without_marks(text);
                if text.trim().is_empty() {
                } else if !claude_wrote(text) {
                    words.get_or_insert_with(|| title(text));
                } else if let Some(run) = tagged(text, "command-name") {
                    let with = tagged(text, "command-args").unwrap_or_default();
                    command = Some(title(&format!("{run} {with}")));
                }
            }
            _ => {}
        }
        if words.is_some() && cwd.is_some() {
            break;
        }
    }
    let words = words
        // `/init` starts a conversation too, once it is answered.
        .or(command.filter(|_| answered))
        // Read to the end, and nobody said anything.
        .or((left == 0).then(String::new))?;
    Some(Head {
        cwd: cwd.or(first_cwd)?,
        title: name.map(|name| title(&name)).unwrap_or(words),
    })
}

fn codex_head(mut reader: impl BufRead, id: &str) -> Option<Head> {
    let mut left = MAX_META_BYTES;
    let meta = row(&mut reader, &mut left)?;
    let payload = &meta["payload"];
    let person = match &payload["source"] {
        Value::Null => true,
        Value::String(source) => !matches!(source.as_str(), "exec" | "mcp"),
        // `{"subagent": …}`.
        _ => false,
    };
    let originator = payload["originator"].as_str().unwrap_or("");
    if meta["type"] != "session_meta"
        || payload["id"] != id
        || !person
        || payload["thread_source"] == "subagent"
        || originator == "workspacer"
        || originator.starts_with("codex_exec")
        || originator.starts_with("codex_sdk")
    {
        return None;
    }
    let cwd = payload["cwd"].as_str().filter(|cwd| !cwd.is_empty())?;
    let mut left = HEAD_BYTES;
    let mut words = None;
    while let Some(row) = row(&mut reader, &mut left) {
        let payload = &row["payload"];
        match (row["type"].as_str(), payload["type"].as_str()) {
            // What the person typed, and only that.
            (Some("event_msg"), Some("user_message")) => {
                if let Some(text) = payload["message"].as_str().filter(|t| !t.trim().is_empty()) {
                    words = Some(text.to_owned());
                    break;
                }
            }
            (Some("response_item"), Some("message")) if payload["role"] == "user" => {
                let text = said(&payload["content"]);
                if words.is_none() && !text.trim().is_empty() && !injected_context(&text) {
                    words = Some(text);
                }
            }
            (Some("response_item"), Some("message")) if payload["role"] == "assistant" => break,
            _ => {}
        }
    }
    let words = words.or((left == 0).then(String::new))?;
    // An editor puts what is open in front of the request.
    let words = words
        .split_once("## My request for Codex:")
        .map_or(words.as_str(), |(_, request)| request);
    Some(Head {
        cwd: cwd.to_owned(),
        title: title(words),
    })
}

pub(crate) fn install(registrar: &mut crate::Registrar, outside: Arc<Outside>) {
    registrar.typed(methods::SESSIONS_OUTSIDE, move |caller, params: Params| {
        let outside = outside.clone();
        async move {
            // Its own hub lists and continues a linked machine's.
            ensure!(
                !caller.federated,
                "conversations from outside Workspacer are listed on their own machine only"
            );
            outside.list(params).await
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0197a1b2-0000-7000-8000-000000000001";

    fn lines(rows: &[Value]) -> std::io::Cursor<Vec<u8>> {
        std::io::Cursor::new(
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>()
                .into_bytes(),
        )
    }
    fn claude(rows: &[Value]) -> Option<Head> {
        claude_head(lines(rows), "-work-my-app", ID)
    }
    fn user(text: &str) -> Value {
        json!({"type":"user","cwd":"/work/my.app","entrypoint":"cli","message":{"content":text}})
    }

    #[test]
    fn a_claude_conversation_is_named_by_what_the_person_said() {
        let head = claude(&[
            json!({"type":"summary","summary":"Someone else's title"}),
            json!({"type":"user","isMeta":true,"cwd":"/work/my.app","message":{"content":"Caveat: injected"}}),
            user("<command-name>/clear</command-name>"),
            user("<local-command-stdout></local-command-stdout>"),
            json!({"type":"user","cwd":"/work/my.app/src","message":{"content":[{"type":"text","text":"Größe  der\nTabelle"}]}}),
        ])
        .unwrap();
        assert_eq!(head.title, "Größe der Tabelle");
        assert_eq!(head.cwd, "/work/my.app", "where it was started");
        // A command that was answered is a conversation too.
        let init = user(
            "<command-message>init</command-message><command-name>/init</command-name><command-args>fast</command-args>",
        );
        assert_eq!(claude(std::slice::from_ref(&init)), None);
        assert_eq!(
            claude(&[init, json!({"type":"assistant"})]).unwrap().title,
            "/init fast"
        );
        // So Claude's terminal marks a long message.
        let paste = user(
            "\n\n<pasted_content id=\"da83\">\nFix this:\nit fails\n</pasted_content id=\"da83\">\n",
        );
        assert_eq!(claude(&[paste]).unwrap().title, "Fix this: it fails");
    }

    #[test]
    fn a_title_holds_nothing_that_changes_the_text_around_it() {
        assert_eq!(
            title("fix\u{202e} the \u{1b}[31mparser\u{7}\u{2066}\n\u{200f} Größe\u{feff}"),
            "fix the [31mparser Größe"
        );
    }

    #[test]
    fn what_no_person_said_is_no_conversation() {
        let mut print = user("hi");
        print["entrypoint"] = json!("sdk-cli");
        let mut agent = user("hi");
        agent["isSidechain"] = json!(true);
        for rows in [vec![print], vec![agent], vec![], vec![user(" ")]] {
            assert_eq!(claude(&rows), None, "{rows:?}");
        }
        // Without a folder there is nowhere to continue it.
        assert_eq!(
            claude(&[json!({"type":"user","message":{"content":"hi"}})]),
            None
        );
    }

    #[test]
    fn a_windows_folder_is_read_from_the_transcript() {
        let row = json!({"type":"user","cwd":"C:\\Users\\a.b\\app","message":{"content":"hi"}});
        let head = claude_head(lines(&[row]), "C--Users-a-b-app", ID).unwrap();
        assert_eq!(head.cwd, "C:\\Users\\a.b\\app");
    }

    fn codex(meta: Value, rows: &[Value]) -> Option<Head> {
        let mut payload =
            json!({"id":ID,"cwd":"C:\\src\\app","originator":"codex_cli_rs","source":"cli"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(meta.as_object().unwrap().clone());
        let mut all = vec![json!({"type":"session_meta","payload":payload})];
        all.extend_from_slice(rows);
        codex_head(lines(&all), ID)
    }

    #[test]
    fn a_codex_conversation_leaves_out_what_codex_injected() {
        let message = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        let rows = [
            message("# AGENTS.md instructions for /src\nBe brief"),
            message("<environment_context>x</environment_context>"),
            message("Fix the build"),
        ];
        let head = codex(json!({}), &rows).unwrap();
        assert_eq!(head.title, "Fix the build");
        assert_eq!(head.cwd, "C:\\src\\app");
        // What was typed, as Codex records it, wins over any wrapped form.
        let mut typed = rows.to_vec();
        typed[2] = message("<new_wrapper>…</new_wrapper>");
        typed.push(json!({"type":"event_msg","payload":{"type":"user_message","message":"# Context from my IDE setup:\n…\n## My request for Codex:\nFix it"}}));
        assert_eq!(codex(json!({}), &typed).unwrap().title, "Fix it");
        for not_a_persons in [
            json!({"source":"exec"}),
            json!({"originator":"codex_exec"}),
            json!({"originator":"workspacer","source":"vscode"}),
            json!({"source":{"subagent":{"thread_spawn":{}}}}),
            json!({"id":"another"}),
        ] {
            assert_eq!(codex(not_a_persons.clone(), &rows), None, "{not_a_persons}");
        }
        assert_eq!(codex(json!({}), &rows[..2]), None, "nobody said anything");
    }

    fn transcript(directory: &Path, name: &str, body: &str, at: u64) -> PathBuf {
        std::fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at))
            .unwrap();
        path
    }
    fn id(n: u32) -> String {
        format!("0197a1b2-0000-7000-8000-{n:012}")
    }

    #[tokio::test]
    async fn every_account_is_listed_newest_first_in_pages_and_searched() {
        let root = tempfile::tempdir().unwrap();
        let (home, config) = (root.path().join("home"), root.path().join("config"));
        let work = root.path().join("work");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            config.join("claude-profiles.json"),
            json!({"profiles":[{"id":"default","name":"Default","isDefault":true},
                   {"id":"b","name":"Second","configDir":"~/second"}]})
            .to_string(),
        )
        .unwrap();
        let cwd = work.to_string_lossy().into_owned();
        let folder = claude_project_dir_name(&cwd).unwrap();
        let claude = |text: &str, cwd: &str| {
            json!({"type":"user","cwd":cwd,"message":{"content":text}}).to_string() + "\n"
        };
        let first = home.join(".claude/projects").join(&folder);
        let second = home.join("second/projects").join(&folder);
        let day = home.join(".codex/sessions/2026/01/02");
        transcript(
            &first,
            &format!("{}.jsonl", id(1)),
            &claude("webhook retry", &cwd),
            100,
        );
        transcript(&first, "agent-x.jsonl", &claude("sub", &cwd), 900);
        transcript(
            &second,
            &format!("{}.jsonl", id(2)),
            &claude("other account", "/gone"),
            300,
        );
        let rollout = json!({"type":"session_meta","payload":{"id":id(3),"cwd":cwd,"source":"cli"}})
            .to_string()
            + "\n"
            + &json!({"type":"event_msg","payload":{"type":"user_message","message":"codex one"}})
                .to_string();
        transcript(
            &day,
            &format!("rollout-2026-01-02T03-04-05-{}.jsonl", id(3)),
            &rollout,
            200,
        );
        let outside = Arc::new(Outside::new(config, home, None, None));
        let ask = |params: Value| {
            let outside = outside.clone();
            async move {
                outside
                    .list(serde_json::from_value(params).unwrap())
                    .await
                    .unwrap()
            }
        };
        let ids = |reply: &Value| -> Vec<String> {
            reply["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let all = ask(json!({})).await;
        assert_eq!(ids(&all), [id(2), id(3), id(1)]);
        assert_eq!(all["conversations"][0]["account"], "Second");
        assert_eq!(all["conversations"][0]["folderExists"], false);
        assert_eq!(all["conversations"][1]["provider"], "codex");
        assert_eq!(all["conversations"][1]["updatedAt"], 200_000);
        assert!(all["conversations"][2].get("account").is_none());
        assert!(all.get("next").is_none());
        let page = ask(json!({"limit": 2})).await;
        assert_eq!(ids(&page), [id(2), id(3)]);
        let rest = ask(json!({"limit": 2, "cursor": page["next"]})).await;
        assert_eq!(ids(&rest), [id(1)]);
        // Words in any order.
        assert_eq!(ids(&ask(json!({"query": "RETRY webhook"})).await), [id(1)]);
        assert!(ids(&ask(json!({"query": "retry codex"})).await).is_empty());
        // Changed since it was read: read again.
        transcript(
            &first,
            &format!("{}.jsonl", id(1)),
            &claude("renamed", &cwd),
            400,
        );
        assert_eq!(ask(json!({})).await["conversations"][0]["title"], "renamed");
        // It went back to an earlier message: the same one, in a newer file.
        let newer = format!("rollout-2026-01-02T03-04-05-{}_{}.jsonl", id(3), id(4));
        let meta = rollout.lines().next().unwrap();
        transcript(&day, &newer, &format!("{meta}\n"), 500);
        let all = ask(json!({})).await;
        assert_eq!(ids(&all), [id(3), id(1), id(2)]);
        assert_eq!(all["conversations"][0]["title"], "codex one");
        let found = outside.find("codex", &id(3)).await.unwrap();
        assert!(found.path.ends_with(&newer));
        // The profile a launch needs is the account the file is in.
        assert_eq!(
            outside
                .find("claude", &id(2))
                .await
                .unwrap()
                .profile
                .as_deref(),
            Some("b")
        );
        assert!(outside.find("codex", &id(2)).await.is_err());
        for bad in [
            json!({"limit": 0}),
            json!({"cursor": "x"}),
            json!({"query": 5}),
            json!({"query": "a\nb"}),
        ] {
            assert!(
                outside
                    .list(serde_json::from_value(bad.clone()).unwrap())
                    .await
                    .is_err(),
                "{bad}"
            );
        }
    }
}
