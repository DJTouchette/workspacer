//! The git side of turn checkpoints: every command runs with argv only, a
//! scrubbed git environment and a deadline, and never touches the user's
//! index, HEAD, branch or stash.
//!
//! A snapshot is a commit object built from a COPY of the user's index
//! (`GIT_INDEX_FILE` pointing at a temporary file beside the real index, so a
//! split index still resolves): `add -A`, `write-tree`, `commit-tree`. Only
//! once the commit exists is a ref written, so a failed or skipped capture
//! leaves no partial snapshot, only unreferenced objects `gc` collects.
//!
//! Before `add -A` does any hashing, `status --porcelain=v2 -z` is streamed
//! and counted against the file and size budget, and stopped the moment the
//! budget is exceeded. Every command shares one deadline.
//!
//! An untracked nested repository with no commit yet cannot be added (git
//! refuses the whole `add`), so such folders are left out of the snapshot.
//! A snapshot a restore may go back to also records what the tree cannot
//! hold (see [`Untracked`]): the paths git ignored then, and the untracked
//! folders that were empty.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::Instant;

/// Where every checkpoint ref lives.
pub(crate) const REF_ROOT: &str = "refs/workspacer/checkpoints";

/// Why a capture, diff or restore did not happen. Shown to the user as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skip(pub String);

impl Skip {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What one capture may cost. `max_files` counts the files `add -A` would
/// have to hash (modified tracked files and untracked, unignored ones);
/// `max_bytes` is their combined size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    pub max_files: u64,
    pub max_bytes: u64,
    pub deadline: Instant,
}

/// One work tree, resolved from a session's cwd.
#[derive(Debug, Clone)]
pub(crate) struct Repo {
    /// The work tree's top level (a linked worktree's own, not the main
    /// checkout's).
    pub top: PathBuf,
    /// This work tree's git dir (`.git/worktrees/<name>` for a linked one):
    /// where its index, `index.lock` and in-progress markers live.
    pub git_dir: PathBuf,
}

/// The metadata every checkpoint commit carries, as one JSON line in its
/// message body.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Meta {
    pub session: String,
    pub turn: u64,
    /// `start`, `end` or `restore`.
    pub phase: String,
    /// When this snapshot was taken (epoch ms, engine clock).
    pub at: i64,
    /// The work tree it was taken in.
    pub worktree: String,
    /// HEAD when it was taken; `None` on an unborn branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// `end`: when the turn started and ended (epoch ms, engine clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// `end`: HEAD when the turn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_head: Option<String>,
    /// `end`: what the turn changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insertions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    /// `end`: the timestamp (provider transcript clock, epoch ms) of the
    /// turn's last conversation item, so a client can place the turn on its
    /// message without comparing two clocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_at: Option<i64>,
    /// `restore`: the tree the restore put back, so its Undo can tell what
    /// changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_tree: Option<String>,
}

/// What a snapshot's tree cannot hold but a restore to it must respect,
/// recorded when the snapshot is taken: the paths git ignored then (a wholly
/// ignored folder as `dir/`), so a file that was there, ignored, is never
/// deleted or shown as new because a later `.gitignore` change made it
/// visible; and the untracked folders that were empty, so a restore does not
/// remove them. Rides in the snapshot commit's message after [`Meta`].
///
/// The lists are never cut short. When there are more entries than the file
/// budget (an in-tree build's scattered `*.o`), the record keeps none and
/// says `overflow` instead, with the ignore rules then in force that the
/// tree cannot hold ([`Rules`]): the snapshot is still taken, a restore to
/// it asks the snapshot's tree and those rules about every file it would
/// delete ([`Repo::ignored_by`]) and keeps every folder it empties.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Untracked {
    ignored: HashSet<Vec<u8>>,
    empty: HashSet<Vec<u8>>,
    overflow: bool,
    /// With `overflow`: the rules, or `None` when they could not be kept.
    rules: Option<Rules>,
}

/// The ignore rules a snapshot's tree cannot hold, as they were when it was
/// taken: `info/exclude`, the `core.excludesFile` git read (by default
/// `~/.config/git/ignore`), and every `.gitignore` that was itself ignored
/// (so `add -A` never stored it). Kept for a record that overflowed.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Rules {
    exclude: Vec<u8>,
    excludes_file: Vec<u8>,
    /// (path, contents).
    gitignores: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Untracked {
    pub(crate) fn new(ignored: Vec<Vec<u8>>, empty: Vec<Vec<u8>>) -> Self {
        Self {
            ignored: ignored.into_iter().collect(),
            empty: empty.into_iter().collect(),
            overflow: false,
            rules: None,
        }
    }

    /// A record with too much to list: it names nothing, says so, and keeps
    /// the ignore rules then in force when they could be read.
    pub(crate) fn overflowed(rules: Option<Rules>) -> Self {
        Self {
            overflow: true,
            rules,
            ..Self::default()
        }
    }

    /// Whether the lists were too long to keep (see [`Untracked::overflowed`]).
    pub(crate) fn overflow(&self) -> bool {
        self.overflow
    }

    /// The ignore rules an overflowed record kept.
    pub(crate) fn rules(&self) -> Option<&Rules> {
        self.rules.as_ref()
    }

    /// Whether `path`, or a folder above it, was ignored.
    pub(crate) fn was_ignored(&self, path: &[u8]) -> bool {
        covered(&self.ignored, path)
    }

    /// Whether the folder `dir` was an empty untracked folder (or inside one).
    pub(crate) fn was_empty(&self, dir: &[u8]) -> bool {
        covered(&self.empty, dir)
    }

    pub(crate) fn to_line(&self) -> String {
        let names = |set: &HashSet<Vec<u8>>| -> Vec<Name> {
            let mut paths: Vec<&Vec<u8>> = set.iter().collect();
            paths.sort();
            paths.into_iter().map(|p| Name::of(p)).collect()
        };
        let record = Record {
            ignored: names(&self.ignored),
            empty: names(&self.empty),
            overflow: self.overflow,
            rules: self.rules.as_ref().map(|rules| RulesRecord {
                exclude: Name::of(&rules.exclude),
                excludes_file: Name::of(&rules.excludes_file),
                gitignores: rules
                    .gitignores
                    .iter()
                    .map(|(path, contents)| (Name::of(path), Name::of(contents)))
                    .collect(),
            }),
        };
        format!(
            "{UNTRACKED_TAG}{}",
            serde_json::to_string(&record).expect("record serializes")
        )
    }

    /// The record in a snapshot commit's message: empty when the message
    /// has none (a snapshot taken without one), an error when it has one
    /// that cannot be read in full. A restore trusts the record to keep
    /// ignored files, so an unreadable one is never taken as empty.
    pub(crate) fn from_message(message: &[u8]) -> Result<Self, String> {
        let text = String::from_utf8_lossy(message);
        let Some(json) = text
            .lines()
            .find_map(|line| line.strip_prefix(UNTRACKED_TAG))
        else {
            return Ok(Self::default());
        };
        let record = serde_json::from_str::<Record>(json)
            .map_err(|error| format!("its record of ignored files is unreadable ({error})"))?;
        let bytes = |names: Vec<Name>| -> Option<Vec<Vec<u8>>> {
            names.into_iter().map(Name::bytes).collect()
        };
        let (Some(ignored), Some(empty)) = (bytes(record.ignored), bytes(record.empty)) else {
            return Err("its record of ignored files names a path that cannot be read".into());
        };
        let rules = match record.rules {
            None => None,
            Some(rules) => {
                let gitignores: Option<Vec<(Vec<u8>, Vec<u8>)>> = rules
                    .gitignores
                    .into_iter()
                    .map(|(path, contents)| Some((path.bytes()?, contents.bytes()?)))
                    .collect();
                let (Some(exclude), Some(excludes_file), Some(gitignores)) = (
                    rules.exclude.bytes(),
                    rules.excludes_file.bytes(),
                    gitignores,
                ) else {
                    return Err("its record of ignore rules cannot be read".into());
                };
                Some(Rules {
                    exclude,
                    excludes_file,
                    gitignores,
                })
            }
        };
        Ok(Self {
            overflow: record.overflow,
            rules,
            ..Self::new(ignored, empty)
        })
    }

    /// [`Self::was_ignored`], or below a path that was an ignored file then
    /// (since replaced by a folder), as a pathspec naming that path matches.
    fn was_ignored_or_under(&self, path: &[u8]) -> bool {
        self.was_ignored(path)
            || (0..path.len())
                .filter(|i| path[*i] == b'/')
                .any(|slash| self.ignored.contains(&path[..slash]))
    }
}

/// `:(literal,top)` pathspecs, NUL-terminated, for `--pathspec-from-file`.
fn literal_specs<'a>(paths: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(b":(literal,top)");
        out.extend_from_slice(path.strip_suffix(b"/").unwrap_or(path));
        out.push(0);
    }
    out
}

/// `path` is an entry of `set`, or lies under a `dir/` entry of it.
fn covered(set: &HashSet<Vec<u8>>, path: &[u8]) -> bool {
    if set.is_empty() {
        return false;
    }
    if set.contains(path) {
        return true;
    }
    let mut dir = Vec::with_capacity(path.len() + 1);
    for (i, b) in path.iter().enumerate() {
        if *b == b'/' {
            dir.clear();
            dir.extend_from_slice(&path[..=i]);
            if set.contains(&dir) {
                return true;
            }
        }
    }
    dir.clear();
    dir.extend_from_slice(path);
    dir.push(b'/');
    set.contains(&dir)
}

const UNTRACKED_TAG: &str = "untracked ";

#[derive(Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    ignored: Vec<Name>,
    #[serde(default)]
    empty: Vec<Name>,
    #[serde(default)]
    overflow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rules: Option<RulesRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesRecord {
    exclude: Name,
    excludes_file: Name,
    #[serde(default)]
    gitignores: Vec<(Name, Name)>,
}

/// A path in the record: text, or hex for bytes that are not UTF-8.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Name {
    Text(String),
    Hex { hex: String },
}

impl Name {
    fn of(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self::Text(text.to_owned()),
            Err(_) => Self::Hex {
                hex: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            },
        }
    }
    fn bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::Text(text) => Some(text.into_bytes()),
            Self::Hex { hex } => (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
                .collect(),
        }
    }
}

/// How a snapshot is taken.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Capture<'a> {
    /// Also record what the tree cannot hold ([`Untracked`]): for snapshots
    /// a restore can go back to.
    pub record: bool,
    /// Leave out what was ignored when this earlier snapshot was taken, even
    /// where a changed `.gitignore` no longer ignores it: a turn's end
    /// against its start.
    pub forget: Option<Earlier<'a>>,
}

/// An earlier snapshot: its record and its tree.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Earlier<'a> {
    pub untracked: &'a Untracked,
    pub tree: &'a str,
}

/// A work tree snapshot.
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub tree: String,
    /// Filled when [`Capture::record`] asked for it.
    pub untracked: Untracked,
    /// HEAD's commit while it was taken; `None` on an unborn branch.
    pub head: Option<String>,
}

/// What [`Repo::precheck`] saw.
#[derive(Debug, Clone, Default)]
pub(crate) struct Prechecked {
    /// Untracked nested repositories (`dir/` entries).
    pub nested: Vec<Vec<u8>>,
    /// Whether the work tree differs from the index at all: when it does
    /// not, `add -A` has nothing to do.
    pub dirty: bool,
}

/// One ref under a session's checkpoint prefix.
#[derive(Debug, Clone)]
pub(crate) struct RefRecord {
    pub name: String,
    pub commit: String,
    pub tree: String,
    pub meta: Option<Meta>,
}

/// One file a turn changed (`diff-tree` between its start and end).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileChange {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied` or `typechange`.
    pub status: &'static str,
    pub insertions: u64,
    pub deletions: u64,
    pub binary: bool,
}

/// One entry of `diff-tree --raw` between two trees, unrenamed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawEntry {
    pub src_mode: String,
    pub dst_mode: String,
    /// `A`, `D`, `M` or `T`.
    pub status: u8,
    /// The path exactly as git wrote it.
    pub path: Vec<u8>,
}

impl RawEntry {
    pub(crate) fn is_gitlink(&self) -> bool {
        self.src_mode == "160000" || self.dst_mode == "160000"
    }
}

/// Configuration every checkpoint command runs with: no hooks at all
/// (`core.hooksPath` names nothing, so neither `reference-transaction` on
/// `update-ref` nor `post-index-change` on the temporary index runs), no
/// fsmonitor, ssh, askpass, credential helper or external diff, no
/// auto-maintenance, no reflogs for our refs, no signing, and no refusal over
/// line-ending conversions. Clean and smudge filters (Git LFS, for example)
/// still run, as they would for `git add` and `git checkout`: `add` cleans
/// what it hashes and a restore's `checkout-index` smudges what it writes.
const CONFIG: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.pager=cat",
    "core.splitIndex=false",
    "core.safecrlf=false",
    "core.logAllRefUpdates=false",
    "core.sshCommand=",
    "core.askPass=",
    "credential.helper=",
    "gc.auto=0",
    "maintenance.auto=false",
    "commit.gpgSign=false",
    "advice.addEmbeddedRepo=false",
    "advice.addIgnoredFile=false",
    "diff.external=",
];

/// The author and committer every checkpoint commit names.
const IDENTITY: (&str, &str) = ("Workspacer", "checkpoints@workspacer.invalid");

/// A `git` command for `cwd` with the inherited git environment removed.
/// `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_*` and friends
/// from the host would otherwise point every command somewhere else.
///
/// No console window on Windows: the GUI app reads a session's checkpoints
/// whenever it is selected, and a console `git` started without
/// `CREATE_NO_WINDOW` flashes a window on every switch.
pub(crate) fn command(cwd: &Path) -> Command {
    use crate::background_process::BackgroundCommand;
    let mut command = Command::new("git");
    command.no_console_window();
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", IDENTITY.0)
        .env("GIT_AUTHOR_EMAIL", IDENTITY.1)
        .env("GIT_COMMITTER_NAME", IDENTITY.0)
        .env("GIT_COMMITTER_EMAIL", IDENTITY.1)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for pair in CONFIG {
        command.args(["-c", pair]);
    }
    command
}

/// Run a prepared command to completion within `deadline`, with at most
/// `max_out` bytes of stdout kept (`truncated` says whether more came).
pub(crate) async fn run(
    mut command: Command,
    stdin: Option<Vec<u8>>,
    deadline: Instant,
    max_out: usize,
) -> Result<Output, Skip> {
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .spawn()
        .map_err(|error| Skip::new(format!("could not run git: {error}")))?;
    let input = stdin.map(|bytes| {
        let mut pipe = child.stdin.take().expect("piped stdin");
        tokio::spawn(async move {
            let _ = pipe.write_all(&bytes).await;
            let _ = pipe.shutdown().await;
        })
    });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let work = async {
        let read_out = async {
            let mut out = Vec::new();
            let mut truncated = false;
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                let room = max_out.saturating_sub(out.len());
                if n > room {
                    out.extend_from_slice(&chunk[..room]);
                    truncated = true;
                    break;
                }
                out.extend_from_slice(&chunk[..n]);
            }
            if truncated {
                // Nobody reads the rest: stop git rather than let it block.
                let _ = child.start_kill();
            }
            (out, truncated)
        };
        let ((out, truncated), err) = tokio::join!(read_out, drain(&mut stderr));
        let status = child.wait().await;
        (out, truncated, err, status)
    };
    let (stdout, truncated, stderr, status) = tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| Skip::new("git took longer than the checkpoint time budget"))?;
    if let Some(input) = input {
        let _ = input.await;
    }
    let status = status.map_err(|error| Skip::new(format!("git failed: {error}")))?;
    Ok(Output {
        ok: status.success() || truncated,
        code: status.code(),
        stdout,
        truncated,
        stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
    })
}

pub(crate) struct Output {
    pub ok: bool,
    /// The exit code, when git exited with one.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub truncated: bool,
    pub stderr: String,
}

impl Output {
    fn checked(self, what: &str) -> Result<Self, Skip> {
        if self.ok {
            Ok(self)
        } else {
            let detail: String = self.stderr.chars().take(300).collect();
            Err(Skip::new(if detail.is_empty() {
                format!("git {what} failed")
            } else {
                format!("git {what} failed: {detail}")
            }))
        }
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }
}

/// Read a stream to its end, keeping its first 16 KiB. Read alongside
/// stdout so a chatty stderr can never fill its pipe and stall git.
async fn drain(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = vec![0u8; 8 * 1024];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return kept;
        }
        let room = (16 * 1024usize).saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..n.min(room)]);
    }
}

/// Run `command` to completion within `deadline`, keeping only the
/// NUL-terminated records of its output that `keep` accepts, as they stream
/// by: a long listing costs no more memory than what is kept. More than
/// `max_kept` bytes kept, or a failed command, is an error.
async fn run_keep(
    mut command: Command,
    deadline: Instant,
    max_kept: usize,
    mut keep: impl FnMut(&[u8]) -> bool,
) -> Result<Vec<Vec<u8>>, Skip> {
    let mut child = command
        .spawn()
        .map_err(|error| Skip::new(format!("could not run git: {error}")))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let work = async {
        let read_out = async {
            let mut kept = Vec::new();
            let mut size = 0usize;
            let mut over = false;
            let mut pending: Vec<u8> = Vec::new();
            let mut chunk = vec![0u8; 64 * 1024];
            'read: loop {
                let n = stdout.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                pending.extend_from_slice(&chunk[..n]);
                let mut start = 0;
                while let Some(end) = pending[start..].iter().position(|b| *b == 0) {
                    let record = &pending[start..start + end];
                    if keep(record) {
                        size += record.len();
                        if size > max_kept {
                            over = true;
                            break 'read;
                        }
                        kept.push(record.to_vec());
                    }
                    start += end + 1;
                }
                pending.drain(..start);
                if pending.len() > max_kept {
                    over = true;
                    break;
                }
            }
            if over {
                // Nobody reads the rest: stop git rather than let it block.
                let _ = child.start_kill();
            }
            (kept, over)
        };
        let ((kept, over), err) = tokio::join!(read_out, drain(&mut stderr));
        let status = child.wait().await;
        (kept, over, err, status)
    };
    let (kept, over, stderr, status) = tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| Skip::new("git took longer than the checkpoint time budget"))?;
    if over {
        return Err(Skip::new("git listed more than can be kept"));
    }
    let status = status.map_err(|error| Skip::new(format!("git failed: {error}")))?;
    if !status.success() {
        let detail: String = String::from_utf8_lossy(&stderr).chars().take(300).collect();
        return Err(Skip::new(format!("git failed: {}", detail.trim())));
    }
    Ok(kept)
}

/// Small outputs: hashes, ref lists, file lists.
const SMALL: usize = 8 * 1024 * 1024;

/// The most of a snapshot commit read back for its [`Untracked`] record.
const RECORD_MAX: usize = 4 * SMALL;

/// The most an overflowed record keeps of the ignore rules ([`Rules`]);
/// past it, none are kept and a restore deletes nothing it would have
/// needed them for.
const RULES_MAX: usize = 1024 * 1024;

/// Whether the hub made this worktree to review somebody else's pull request
/// (`services/workspace/worktrees.rs` marks it). A snapshot's `add` runs the
/// user's clean filters, and one named by a relative path would be the pull
/// request's own program. An unreadable mark counts as one.
fn holds_a_review(git_dir: &Path) -> bool {
    match std::fs::read(git_dir.join("workspacer-allocation.json")) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_or(true, |record| record["review"] == true),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

impl Repo {
    /// The work tree `cwd` belongs to, or why it has none.
    pub(crate) async fn discover(cwd: &Path, deadline: Instant) -> Result<Self, Skip> {
        if !cwd.is_dir() {
            return Err(Skip::new("the session's folder no longer exists"));
        }
        let mut cmd = command(cwd);
        cmd.args([
            "rev-parse",
            "--path-format=absolute",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--git-dir",
        ]);
        let out = run(cmd, None, deadline, SMALL).await?;
        if !out.ok {
            return Err(Skip::new("not a git repository"));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = text.lines();
        if lines.next() != Some("true") {
            return Err(Skip::new("not inside a git work tree"));
        }
        let (Some(top), Some(git_dir)) = (lines.next(), lines.next()) else {
            return Err(Skip::new("not inside a git work tree"));
        };
        let repo = Self {
            top: PathBuf::from(top),
            git_dir: PathBuf::from(git_dir),
        };
        if holds_a_review(&repo.git_dir) {
            return Err(Skip::new(
                "this worktree holds a pull request under review; turn changes are not recorded there",
            ));
        }
        sweep_stale_indexes(&repo.git_dir);
        Ok(repo)
    }

    pub(crate) fn git(&self) -> Command {
        command(&self.top)
    }

    /// A merge, rebase, cherry-pick or revert the user is in the middle of.
    /// A snapshot then would freeze conflict markers and half-applied state,
    /// and a restore would fight the operation, so both are refused.
    pub(crate) fn in_progress(&self) -> Option<&'static str> {
        [
            ("MERGE_HEAD", "a merge is in progress"),
            ("CHERRY_PICK_HEAD", "a cherry-pick is in progress"),
            ("REVERT_HEAD", "a revert is in progress"),
            ("rebase-merge", "a rebase is in progress"),
            ("rebase-apply", "a rebase or am is in progress"),
        ]
        .into_iter()
        .find(|(marker, _)| self.git_dir.join(marker).exists())
        .map(|(_, reason)| reason)
    }

    /// Wait (briefly) for another git process to let go of the index. Its
    /// lock means an index write is in flight; reading then could race it.
    pub(crate) async fn wait_for_index(&self, tries: u32, every: Duration) -> Result<(), Skip> {
        let lock = self.git_dir.join("index.lock");
        for attempt in 0..=tries {
            if !lock.exists() {
                return Ok(());
            }
            if attempt < tries {
                tokio::time::sleep(every).await;
            }
        }
        Err(Skip::new(
            "another git process holds the index lock (index.lock)",
        ))
    }

    /// A temporary index holding a byte copy of the user's: written by
    /// rename, the user's index is either wholly old or wholly new when read.
    /// It sits beside the real one so a split index's shared part resolves.
    pub(crate) async fn index_copy(
        &self,
        lock_tries: u32,
        every: Duration,
    ) -> Result<TempIndex, Skip> {
        self.wait_for_index(lock_tries, every).await?;
        let temp = TempIndex::new(&self.git_dir);
        let (from, to) = (self.git_dir.join("index"), temp.path.clone());
        tokio::task::spawn_blocking(move || match std::fs::read(&from) {
            // The copy keeps the index's mtime: git trusts an entry's cached
            // stat only when the file is older than the index, so a fresh
            // mtime would hide a same-size edit made in the same second as
            // the user's last index write.
            Ok(bytes) => std::fs::metadata(&from)
                .and_then(|meta| meta.modified())
                .and_then(|mtime| {
                    std::fs::write(&to, bytes)?;
                    std::fs::File::options()
                        .write(true)
                        .open(&to)?
                        .set_modified(mtime)
                })
                .map_err(|e| Skip::new(format!("could not copy the index: {e}"))),
            // No index yet (a fresh repository): an empty one.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Skip::new(format!("could not read the index: {e}"))),
        })
        .await
        .map_err(|e| Skip::new(format!("could not copy the index: {e}")))??;
        Ok(temp)
    }

    /// Count what `add -A` would hash, stopping as soon as the budget is
    /// exceeded. Streams `status --porcelain=v2 -z`, so neither the file
    /// list nor a huge untracked build folder is ever held in memory.
    pub(crate) async fn precheck(
        &self,
        index: &TempIndex,
        budget: &Budget,
    ) -> Result<Prechecked, Skip> {
        let mut cmd = self.git();
        cmd.env("GIT_INDEX_FILE", &index.path).args([
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            // A submodule at another commit is listed: `add -A` records it.
            "--ignore-submodules=dirty",
        ]);
        let mut child = cmd
            .spawn()
            .map_err(|e| Skip::new(format!("could not run git: {e}")))?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let errors = tokio::spawn(async move { drain(&mut stderr).await });
        let top = self.top.clone();
        let (max_files, max_bytes) = (budget.max_files, budget.max_bytes);
        let count = async {
            let mut files = 0u64;
            let mut bytes = 0u64;
            let mut seen = Prechecked::default();
            let mut pending: Vec<u8> = Vec::new();
            // After a `2` record, the next NUL field is its original path.
            let mut skip_next = false;
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                pending.extend_from_slice(&chunk[..n]);
                let mut to_stat = Vec::new();
                let mut start = 0;
                while let Some(end) = pending[start..].iter().position(|b| *b == 0) {
                    let record = &pending[start..start + end];
                    start += end + 1;
                    if std::mem::take(&mut skip_next) {
                        continue;
                    }
                    seen.dirty |= differs_from_index(record);
                    let Some(path) = changed_path(record, &mut skip_next) else {
                        continue;
                    };
                    files += 1;
                    // With `--untracked-files=all` only a nested repository
                    // is listed as a folder.
                    if record.first() == Some(&b'?') && path.ends_with(b"/") {
                        seen.nested.push(path.to_vec());
                    } else if let Some(rel) = rel_path(path) {
                        to_stat.push(top.join(rel));
                    }
                    if files > max_files {
                        return Err(Skip::new(format!(
                            "more than {max_files} changed or untracked files (the checkpoint file budget)"
                        )));
                    }
                }
                pending.drain(..start);
                if !to_stat.is_empty() {
                    let size = tokio::task::spawn_blocking(move || {
                        to_stat
                            .iter()
                            .filter_map(|path| std::fs::symlink_metadata(path).ok())
                            .filter(|meta| meta.is_file())
                            .fold(0u64, |sum, meta| sum.saturating_add(meta.len()))
                    })
                    .await
                    .unwrap_or(0);
                    bytes = bytes.saturating_add(size);
                }
                if bytes > max_bytes {
                    return Err(Skip::new(format!(
                        "changed and untracked files exceed {} MB (the checkpoint size budget)",
                        max_bytes / (1024 * 1024)
                    )));
                }
            }
            Ok(seen)
        };
        let verdict = tokio::time::timeout_at(budget.deadline, count)
            .await
            .unwrap_or_else(|_| {
                Err(Skip::new(
                    "counting changed files took longer than the checkpoint time budget",
                ))
            });
        let seen = match verdict {
            Ok(seen) => seen,
            Err(skip) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(skip);
            }
        };
        let status = tokio::time::timeout_at(budget.deadline, child.wait())
            .await
            .map_err(|_| Skip::new("git status took longer than the checkpoint time budget"))?
            .map_err(|e| Skip::new(format!("git status failed: {e}")))?;
        if !status.success() {
            let err = errors.await.unwrap_or_default();
            let err: String = String::from_utf8_lossy(&err).chars().take(300).collect();
            return Err(Skip::new(format!("git status failed: {}", err.trim())));
        }
        Ok(seen)
    }

    /// The work tree as a tree object: everything tracked plus every
    /// untracked, unignored file. Ignored files are never included, nor is an
    /// untracked nested repository with no commit (git cannot add one).
    pub(crate) async fn snapshot_tree(
        &self,
        budget: &Budget,
        lock_tries: u32,
        every: Duration,
        capture: Capture<'_>,
    ) -> Result<Snapshot, Skip> {
        if let Some(reason) = self.in_progress() {
            return Err(Skip::new(reason));
        }
        let index = self.index_copy(lock_tries, every).await?;
        // Three reads of the same index and work tree, side by side: each
        // walks the whole tree. All are done before `add` changes the index.
        let (seen, untracked, head) = tokio::try_join!(
            self.precheck(&index, budget),
            async {
                if capture.record {
                    self.untracked_now(&index, budget).await
                } else {
                    Ok(Untracked::default())
                }
            },
            self.head(budget.deadline),
        )?;
        if seen.dirty {
            self.add_all(&index, &seen.nested, budget.deadline).await?;
        }
        let mut tree = self.write_tree(&index, budget.deadline).await?;
        if let Some(earlier) = capture.forget {
            let forget = self.forgotten(&tree, earlier, budget.deadline).await?;
            if !forget.is_empty() {
                // Paths ignored at the start stay out, even if the turn
                // changed a `.gitignore` so they are no longer ignored: the
                // turn did not create them.
                let mut rm = self.git();
                rm.env("GIT_INDEX_FILE", &index.path).args([
                    "rm",
                    "--cached",
                    "-r",
                    "-f",
                    "-q",
                    "--ignore-unmatch",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ]);
                run(rm, Some(forget), budget.deadline, SMALL)
                    .await?
                    .checked("rm --cached")?;
                tree = self.write_tree(&index, budget.deadline).await?;
            }
        }
        Ok(Snapshot {
            tree,
            untracked,
            head,
        })
    }

    async fn write_tree(&self, index: &TempIndex, deadline: Instant) -> Result<String, Skip> {
        let mut write = self.git();
        write.env("GIT_INDEX_FILE", &index.path).arg("write-tree");
        let tree = run(write, None, deadline, SMALL)
            .await?
            .checked("write-tree")?
            .text();
        if !is_hash(&tree) {
            return Err(Skip::new("git write-tree gave no tree"));
        }
        Ok(tree)
    }

    /// Pathspecs for what the tree `now` holds that was ignored when
    /// `earlier` was taken. What was ignored was untracked, so only files new
    /// since `earlier` are asked about, never the whole ignored list (which
    /// can be long, and `rm --cached` matches every index entry against every
    /// pathspec). With a full record: those its ignored list covers. With one
    /// that overflowed: those `earlier`'s own ignore rules cover; when those
    /// rules cannot be read, nothing (the turn's diff may then list such a
    /// file, and a restore still keeps it).
    async fn forgotten(
        &self,
        now: &str,
        earlier: Earlier<'_>,
        deadline: Instant,
    ) -> Result<Vec<u8>, Skip> {
        let overflow = earlier.untracked.overflow;
        if now == earlier.tree || (!overflow && earlier.untracked.ignored.is_empty()) {
            return Ok(Vec::new());
        }
        let added = self
            .raw(earlier.tree, now, deadline)
            .await?
            .into_iter()
            .filter(|entry| entry.status == b'A');
        if !overflow {
            let ignored: Vec<Vec<u8>> = added
                .map(|entry| entry.path)
                .filter(|path| earlier.untracked.was_ignored_or_under(path))
                .collect();
            return Ok(literal_specs(ignored.iter().map(Vec::as_slice)));
        }
        let added: Vec<Vec<u8>> = added
            .filter(|entry| !entry.is_gitlink())
            .map(|entry| entry.path)
            .collect();
        Ok(
            match self
                .ignored_by(earlier.tree, earlier.untracked.rules(), &added, deadline)
                .await
            {
                Ok(ignored) => literal_specs(ignored.iter().map(Vec::as_slice)),
                Err(_) => Vec::new(),
            },
        )
    }

    /// Which of `paths` were ignored when the snapshot `tree` was taken, by
    /// the rules then in force: the tree's `.gitignore` files and `rules`,
    /// what its overflowed record kept of the rest. Asked in a scratch
    /// repository holding only those rules ([`Scratch`]), so nothing in the
    /// work tree is written, and neither it nor today's `info/exclude` or
    /// `core.excludesFile` decide the answer. An error when the record kept
    /// no rules or they cannot be laid out: the caller then holds every
    /// deletion.
    pub(crate) async fn ignored_by(
        &self,
        tree: &str,
        rules: Option<&Rules>,
        paths: &[Vec<u8>],
        deadline: Instant,
    ) -> Result<HashSet<Vec<u8>>, Skip> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let rules = rules.ok_or_else(|| {
            Skip::new("the ignore rules in force when the snapshot was taken were not kept")
        })?;
        // `<mode> <type> <object>\t<path>`, keeping only `.gitignore`
        // entries as the listing streams by; a symlinked `.gitignore` is not
        // followed by git, so it is no rule.
        let mut ls = self.git();
        ls.args(["ls-tree", "-r", "-z", "--full-tree", tree]);
        let listed = run_keep(ls, deadline, SMALL, |entry| {
            entry.ends_with(b"\t.gitignore") || entry.ends_with(b"/.gitignore")
        })
        .await?;
        let found: Vec<(Vec<u8>, Vec<u8>)> = listed
            .into_iter()
            .filter_map(|entry| {
                let tab = entry.iter().position(|b| *b == b'\t')?;
                let mut head = entry[..tab].split(|b| *b == b' ');
                let (mode, kind, object) = (head.next()?, head.next()?, head.next()?);
                (kind == b"blob" && mode != b"120000")
                    .then(|| (object.to_vec(), entry[tab + 1..].to_vec()))
            })
            .collect();
        let mut contents = Vec::new();
        if !found.is_empty() {
            let mut cat = self.git();
            cat.args(["cat-file", "--batch"]);
            let mut input = Vec::new();
            for (object, _) in &found {
                input.extend_from_slice(object);
                input.push(b'\n');
            }
            let out = run(cat, Some(input), deadline, SMALL)
                .await?
                .checked("cat-file")?;
            if out.truncated {
                return Err(Skip::new(
                    "the snapshot's .gitignore files are too large to read",
                ));
            }
            contents = batch_blobs(&out.stdout, found.len())
                .ok_or_else(|| Skip::new("could not read the snapshot's .gitignore files"))?;
        }
        let mut files: Vec<(Vec<u8>, Vec<u8>)> = found
            .into_iter()
            .map(|(_, path)| path)
            .zip(contents)
            .collect();
        files.extend(rules.gitignores.iter().cloned());
        // One excludes file: git checks `info/exclude` before
        // `core.excludesFile` and, within a list, the last match wins, so
        // the second after the first decides the same.
        let mut excludes = rules.excludes_file.clone();
        excludes.push(b'\n');
        excludes.extend_from_slice(&rules.exclude);
        let names = self.name_settings(deadline).await?;
        let scratch = tokio::task::spawn_blocking(move || Scratch::with(&files, &excludes))
            .await
            .map_err(|e| Skip::new(format!("could not lay out the ignore rules: {e}")))?
            .map_err(|e| Skip::new(format!("could not lay out the ignore rules: {e}")))?;
        let mut check = command(&scratch.tree());
        for name in names {
            check.args(["-c", &name]);
        }
        let mut excludes_file = std::ffi::OsString::from("core.excludesFile=");
        excludes_file.push(scratch.excludes());
        let mut git_dir = std::ffi::OsString::from("--git-dir=");
        git_dir.push(scratch.git());
        let mut work_tree = std::ffi::OsString::from("--work-tree=");
        work_tree.push(scratch.tree());
        check
            .arg("-c")
            .arg(excludes_file)
            .arg(git_dir)
            .arg(work_tree)
            .args(["check-ignore", "-z", "--stdin", "--no-index"]);
        // check-ignore echoes each ignored name as it was given. A name that
        // starts with `:` goes as `./:…`, so it is never read as pathspec
        // magic (the command refuses literal pathspecs).
        let mut asked: HashMap<Vec<u8>, &[u8]> = HashMap::with_capacity(paths.len());
        let mut input = Vec::new();
        for path in paths {
            let mut given = Vec::with_capacity(path.len() + 2);
            if path.starts_with(b":") {
                given.extend_from_slice(b"./");
            }
            given.extend_from_slice(path);
            input.extend_from_slice(&given);
            input.push(0);
            asked.insert(given, path);
        }
        let out = run(check, Some(input), deadline, SMALL).await;
        drop(scratch);
        let out = out?;
        match out.code {
            // Some are ignored; none are.
            Some(0) if !out.truncated => {}
            Some(1) if out.stdout.is_empty() => return Ok(HashSet::new()),
            _ => {
                let detail: String = out.stderr.chars().take(300).collect();
                return Err(Skip::new(format!("git check-ignore failed: {detail}")));
            }
        }
        Ok(split_z(&out.stdout)
            .into_iter()
            .filter_map(|given| asked.get(&given).map(|path| path.to_vec()))
            .collect())
    }

    /// How this repository compares names (`core.ignoreCase`,
    /// `core.precomposeUnicode`), as `-c` settings for a scratch repository.
    async fn name_settings(&self, deadline: Instant) -> Result<Vec<String>, Skip> {
        let mut cmd = self.git();
        cmd.args([
            "config",
            "-z",
            "--get-regexp",
            r"^core\.(ignorecase|precomposeunicode)$",
        ]);
        let out = run(cmd, None, deadline, SMALL).await?;
        if !out.ok && out.code != Some(1) {
            return Err(Skip::new("git config failed"));
        }
        Ok(split_z(&out.stdout)
            .into_iter()
            .filter_map(|entry| {
                let text = String::from_utf8(entry).ok()?;
                let (key, value) = text.split_once('\n')?;
                Some(format!("{key}={value}"))
            })
            .collect())
    }

    /// The confirm token of a restore preview: a hash of the snapshot it
    /// compared and of the files it would delete, so an apply that starts
    /// from other files, or would delete anything else, is refused.
    pub(crate) async fn preview_token(
        &self,
        tree: &str,
        delete: &[Vec<u8>],
        deadline: Instant,
    ) -> Result<String, Skip> {
        let mut delete: Vec<&[u8]> = delete.iter().map(Vec::as_slice).collect();
        delete.sort();
        let mut input = format!("workspacer restore preview\ntree {tree}\n").into_bytes();
        for path in delete {
            input.extend_from_slice(b"delete ");
            input.extend_from_slice(path);
            input.push(0);
        }
        let mut cmd = self.git();
        cmd.args(["hash-object", "--stdin"]);
        let token = run(cmd, Some(input), deadline, SMALL)
            .await?
            .checked("hash-object")?
            .text();
        if !is_hash(&token) {
            return Err(Skip::new("git hash-object gave no hash"));
        }
        Ok(token)
    }

    /// `add -A` into `index`. A nested repository with no commit makes git
    /// refuse the whole add; each one it names is left out and the add run
    /// again (only folders the status listed as nested repositories).
    async fn add_all(
        &self,
        index: &TempIndex,
        nested: &[Vec<u8>],
        deadline: Instant,
    ) -> Result<(), Skip> {
        let mut excluded: Vec<&[u8]> = Vec::new();
        loop {
            let mut add = self.git();
            // English messages, so a refusal can be read.
            add.env("GIT_INDEX_FILE", &index.path)
                .env("LC_ALL", "C")
                .env("LANGUAGE", "");
            let input = if excluded.is_empty() {
                add.args(["add", "-A", "--", "."]);
                None
            } else {
                add.args(["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"]);
                let mut specs = b".\0".to_vec();
                for path in &excluded {
                    specs.extend_from_slice(b":(exclude,literal,top)");
                    specs.extend_from_slice(path.strip_suffix(b"/").unwrap_or(path));
                    specs.push(0);
                }
                Some(specs)
            };
            let out = run(add, input, deadline, SMALL).await?;
            if out.ok {
                return Ok(());
            }
            let refused: Vec<&[u8]> = no_commit_repos(&out.stderr)
                .filter_map(|named| {
                    nested
                        .iter()
                        .map(Vec::as_slice)
                        .find(|path| path.strip_suffix(b"/").unwrap_or(path) == named.as_bytes())
                })
                .filter(|path| !excluded.contains(path))
                .collect();
            if refused.is_empty() {
                return out.checked("add").map(|_| ());
            }
            excluded.extend(refused);
        }
    }

    /// An overflowed record, with the ignore rules in force now.
    async fn overflowed(&self, index: &TempIndex, deadline: Instant) -> Untracked {
        Untracked::overflowed(self.rules_now(index, deadline).await)
    }

    /// The ignore rules a tree cannot hold, as they are now ([`Rules`]);
    /// `None` when they cannot all be read or come to more than
    /// [`RULES_MAX`] bytes.
    async fn rules_now(&self, index: &TempIndex, deadline: Instant) -> Option<Rules> {
        let path_of = |out: &Output| {
            rel_path(out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout))
                .filter(|path| !path.as_os_str().is_empty())
        };
        let mut cmd = self.git();
        cmd.args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ]);
        let out = run(cmd, None, deadline, SMALL)
            .await
            .ok()?
            .checked("rev-parse")
            .ok()?;
        let exclude = path_of(&out)?;
        let mut cmd = self.git();
        cmd.args(["config", "--path", "--get", "core.excludesFile"]);
        let out = run(cmd, None, deadline, SMALL).await.ok()?;
        let excludes_file = match out.code {
            Some(0) => path_of(&out).map(|path| self.top.join(path)),
            Some(1) => default_excludes_file(),
            _ => return None,
        };
        // Ignored `.gitignore` files, not inside a wholly ignored folder
        // (git reads none there, and does not walk it here).
        let mut ls = self.git();
        ls.env("GIT_INDEX_FILE", &index.path).args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--",
            ":(glob)**/.gitignore",
        ]);
        let out = run(ls, None, deadline, RULES_MAX)
            .await
            .ok()?
            .checked("ls-files")
            .ok()?;
        if out.truncated {
            return None;
        }
        let gitignores: Vec<Vec<u8>> = split_z(&out.stdout)
            .into_iter()
            .filter(|path| path == b".gitignore" || path.ends_with(b"/.gitignore"))
            .collect();
        let top = self.top.clone();
        tokio::task::spawn_blocking(move || {
            let read = |path: &Path| match std::fs::read(path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
                Err(_) => None,
            };
            let exclude = read(&exclude)?;
            let excludes_file = match excludes_file {
                Some(path) => read(&path)?,
                None => Vec::new(),
            };
            let mut total = exclude.len() + excludes_file.len();
            let mut files = Vec::new();
            for rel in gitignores {
                let full = top.join(rel_path(&rel)?);
                // git does not follow a `.gitignore` that is a symbolic link.
                if std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                let contents = read(&full)?;
                total += rel.len() + contents.len();
                files.push((rel, contents));
            }
            (total <= RULES_MAX).then_some(Rules {
                exclude,
                excludes_file,
                gitignores: files,
            })
        })
        .await
        .ok()?
    }

    /// The paths git ignores now (wholly ignored folders as `dir/`) and the
    /// untracked folders that are empty; [`Untracked::overflowed`] when
    /// either list is longer than the file budget.
    async fn untracked_now(&self, index: &TempIndex, budget: &Budget) -> Result<Untracked, Skip> {
        let list = |ignored: bool| {
            let mut cmd = self.git();
            cmd.env("GIT_INDEX_FILE", &index.path).args([
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--directory",
            ]);
            if ignored {
                cmd.arg("--ignored");
            }
            cmd
        };
        let (ignored, others) = tokio::try_join!(
            run(list(true), None, budget.deadline, SMALL),
            run(list(false), None, budget.deadline, SMALL),
        )?;
        let ignored = ignored.checked("ls-files")?;
        if ignored.truncated {
            return Ok(self.overflowed(index, budget.deadline).await);
        }
        let ignored: Vec<Vec<u8>> = split_z(&ignored.stdout);
        if ignored.len() as u64 > budget.max_files {
            return Ok(self.overflowed(index, budget.deadline).await);
        }
        let others = others.checked("ls-files")?;
        if others.truncated {
            return Ok(self.overflowed(index, budget.deadline).await);
        }
        let folders: Vec<Vec<u8>> = split_z(&others.stdout)
            .into_iter()
            .filter(|path| path.ends_with(b"/"))
            .collect();
        if folders.len() as u64 > budget.max_files {
            return Ok(self.overflowed(index, budget.deadline).await);
        }
        let top = self.top.clone();
        let empty = tokio::task::spawn_blocking(move || {
            let mut budget = 10_000usize;
            folders
                .into_iter()
                .filter(|folder| {
                    rel_path(folder).is_some_and(|rel| holds_no_file(&top.join(rel), &mut budget))
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        Ok(Untracked::new(ignored, empty))
    }

    /// The [`Untracked`] record of a snapshot commit (empty for one taken
    /// without a record). One that is there but cannot be read in full is
    /// an error, never an empty record: a restore would delete what it
    /// names.
    pub(crate) async fn untracked(
        &self,
        commit: &str,
        deadline: Instant,
    ) -> Result<Untracked, Skip> {
        let refused = |why: &str| Skip::new(format!("cannot restore to this snapshot: {why}"));
        let mut cmd = self.git();
        cmd.args(["cat-file", "commit", commit]);
        let out = run(cmd, None, deadline, RECORD_MAX)
            .await?
            .checked("cat-file")?;
        if out.truncated {
            return Err(refused("its record of ignored files is too long to read"));
        }
        Untracked::from_message(&out.stdout).map_err(|why| refused(&why))
    }

    /// HEAD's commit, or `None` on an unborn branch.
    pub(crate) async fn head(&self, deadline: Instant) -> Result<Option<String>, Skip> {
        let mut cmd = self.git();
        cmd.args(["rev-parse", "-q", "--verify", "HEAD^{commit}"]);
        let out = run(cmd, None, deadline, SMALL).await?;
        let text = out.text();
        Ok((out.ok && is_hash(&text)).then_some(text))
    }

    /// A commit for `tree` whose parent is `parent` (HEAD at capture time)
    /// and whose message carries `meta`.
    pub(crate) async fn commit(
        &self,
        tree: &str,
        parent: Option<&str>,
        meta: &Meta,
        untracked: Option<&Untracked>,
        deadline: Instant,
    ) -> Result<String, Skip> {
        let mut cmd = self.git();
        cmd.args(["commit-tree", "--no-gpg-sign", tree]);
        if let Some(parent) = parent {
            cmd.args(["-p", parent]);
        }
        cmd.args(["-F", "-"]);
        // The metadata is the third line (all `refs` reads); the record,
        // which can be long, comes after it and is read one commit at a time.
        let mut message = format!(
            "Workspacer turn checkpoint ({} {} {})\n\n{}\n",
            meta.session,
            meta.turn,
            meta.phase,
            serde_json::to_string(meta).expect("meta serializes")
        );
        if let Some(untracked) = untracked {
            message.push_str(&untracked.to_line());
            message.push('\n');
        }
        let commit = run(cmd, Some(message.into_bytes()), deadline, SMALL)
            .await?
            .checked("commit-tree")?
            .text();
        if !is_hash(&commit) {
            return Err(Skip::new("git commit-tree gave no commit"));
        }
        Ok(commit)
    }

    /// Point `name` (always under [`REF_ROOT`]) at `commit`.
    pub(crate) async fn set_ref(
        &self,
        name: &str,
        commit: &str,
        deadline: Instant,
    ) -> Result<(), Skip> {
        debug_assert!(name.starts_with(REF_ROOT));
        let mut cmd = self.git();
        cmd.args(["update-ref", "--no-deref", name, commit]);
        run(cmd, None, deadline, SMALL)
            .await?
            .checked("update-ref")?;
        Ok(())
    }

    /// Delete refs (all under [`REF_ROOT`]) in one transaction.
    pub(crate) async fn delete_refs(
        &self,
        names: &[String],
        deadline: Instant,
    ) -> Result<(), Skip> {
        if names.is_empty() {
            return Ok(());
        }
        let mut input = Vec::new();
        for name in names {
            debug_assert!(name.starts_with(REF_ROOT));
            input.extend_from_slice(b"delete ");
            input.extend_from_slice(name.as_bytes());
            input.push(0);
            // An empty old value: delete whatever it points at.
            input.push(0);
        }
        let mut cmd = self.git();
        cmd.args(["update-ref", "--no-deref", "-z", "--stdin"]);
        run(cmd, Some(input), deadline, SMALL)
            .await?
            .checked("update-ref")?;
        Ok(())
    }

    /// The names of every ref under `prefix`. Unlike [`Self::refs`], reads
    /// no commit: a start snapshot's message can be megabytes long.
    pub(crate) async fn ref_names(
        &self,
        prefix: &str,
        deadline: Instant,
    ) -> Result<Vec<String>, Skip> {
        let mut cmd = self.git();
        cmd.args(["for-each-ref", "--format=%(refname)", prefix]);
        let out = run(cmd, None, deadline, SMALL)
            .await?
            .checked("for-each-ref")?;
        Ok(lossy(&out.stdout).lines().map(str::to_owned).collect())
    }

    /// Every ref under `prefix` (a session's, or one of its turns'), with its
    /// parsed metadata.
    pub(crate) async fn refs(
        &self,
        prefix: &str,
        deadline: Instant,
    ) -> Result<Vec<RefRecord>, Skip> {
        let mut cmd = self.git();
        cmd.args([
            "for-each-ref",
            // Subject, blank line, metadata: not the record after it.
            "--format=%(refname)%00%(objectname)%00%(tree)%00%(contents:lines=3)%00",
            prefix,
        ]);
        let out = run(cmd, None, deadline, SMALL)
            .await?
            .checked("for-each-ref")?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut records = Vec::new();
        let mut fields = text.split('\0');
        while let Some(name) = fields.next() {
            let name = name.trim_start_matches('\n');
            if name.is_empty() {
                break;
            }
            let (Some(commit), Some(tree), Some(body)) =
                (fields.next(), fields.next(), fields.next())
            else {
                break;
            };
            // `lines=N` indents every line after the first.
            let meta = body
                .lines()
                .map(str::trim_start)
                .find(|line| line.starts_with('{'))
                .and_then(|line| serde_json::from_str::<Meta>(line).ok());
            records.push(RefRecord {
                name: name.to_owned(),
                commit: commit.to_owned(),
                tree: tree.to_owned(),
                meta,
            });
        }
        Ok(records)
    }

    /// `(files, insertions, deletions)` between two trees (binary files count
    /// as a file with no lines).
    pub(crate) async fn stats(
        &self,
        from: &str,
        to: &str,
        deadline: Instant,
    ) -> Result<(u64, u64, u64), Skip> {
        let files = self.changes(from, to, false, deadline).await?;
        Ok(files.iter().fold((0, 0, 0), |(f, i, d), c| {
            (f + 1, i + c.insertions, d + c.deletions)
        }))
    }

    /// The files that differ between two trees, with line counts.
    pub(crate) async fn changes(
        &self,
        from: &str,
        to: &str,
        renames: bool,
        deadline: Instant,
    ) -> Result<Vec<FileChange>, Skip> {
        let rename = if renames { "-M" } else { "--no-renames" };
        // Both listings from one comparison: the raw records come first.
        let mut cmd = self.git();
        cmd.args([
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--numstat",
            rename,
            from,
            to,
        ]);
        let out = run(cmd, None, deadline, 4 * SMALL)
            .await?
            .checked("diff-tree")?;
        let (mut changes, numstat) = parse_raw_changes(&out.stdout);
        let counts = parse_numstat(numstat);
        for change in &mut changes {
            if let Some((ins, del, binary)) = counts.get(&change.path) {
                change.insertions = *ins;
                change.deletions = *del;
                change.binary = *binary;
            }
        }
        Ok(changes)
    }

    /// The unified diff between two trees, at most `cap` bytes.
    pub(crate) async fn patch(
        &self,
        from: &str,
        to: &str,
        cap: usize,
        deadline: Instant,
    ) -> Result<(String, bool), Skip> {
        let mut cmd = self.git();
        cmd.args([
            "diff-tree",
            "-r",
            "-p",
            "-M",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            from,
            to,
        ]);
        let out = run(cmd, None, deadline, cap).await?.checked("diff-tree")?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.truncated {
            // Cut at the last whole line.
            if let Some(end) = text.rfind('\n') {
                text.truncate(end + 1);
            }
        }
        Ok((text, out.truncated))
    }

    /// Unrenamed `diff-tree --raw` from `from` to `to`.
    pub(crate) async fn raw(
        &self,
        from: &str,
        to: &str,
        deadline: Instant,
    ) -> Result<Vec<RawEntry>, Skip> {
        let mut cmd = self.git();
        cmd.args(["diff-tree", "-r", "-z", "--raw", "--no-renames", from, to]);
        let out = run(cmd, None, deadline, 8 * SMALL)
            .await?
            .checked("diff-tree")?;
        Ok(parse_raw(&out.stdout))
    }

    /// The paths that differ between two trees (unrenamed).
    pub(crate) async fn changed_paths(
        &self,
        from: &str,
        to: &str,
        deadline: Instant,
    ) -> Result<Vec<Vec<u8>>, Skip> {
        Ok(self
            .raw(from, to, deadline)
            .await?
            .into_iter()
            .map(|entry| entry.path)
            .collect())
    }

    /// Write `paths` (repository-relative, exactly as git names them) from
    /// `tree` into the work tree, through a temporary index; the user's
    /// index is never read or written.
    pub(crate) async fn checkout(
        &self,
        tree: &str,
        paths: &[Vec<u8>],
        deadline: Instant,
    ) -> Result<(), Skip> {
        if paths.is_empty() {
            return Ok(());
        }
        let index = TempIndex::new(&self.git_dir);
        let mut read = self.git();
        read.env("GIT_INDEX_FILE", &index.path)
            .args(["read-tree", tree]);
        run(read, None, deadline, SMALL)
            .await?
            .checked("read-tree")?;
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path);
            input.push(0);
        }
        let mut checkout = self.git();
        checkout
            .env("GIT_INDEX_FILE", &index.path)
            .args(["checkout-index", "-f", "-z", "--stdin"]);
        run(checkout, Some(input), deadline, SMALL)
            .await?
            .checked("checkout-index")?;
        Ok(())
    }
}

/// Remove temporary indexes an earlier, interrupted capture left in
/// `git_dir` (older than ten minutes: no capture runs that long). Once per
/// git dir per process, in the background.
fn sweep_stale_indexes(git_dir: &Path) {
    static SWEPT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let first = SWEPT
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(git_dir.to_path_buf());
    if !first {
        return;
    }
    let git_dir = git_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let Ok(entries) = std::fs::read_dir(&git_dir) else {
            return;
        };
        let stale = std::time::SystemTime::now() - Duration::from_secs(600);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("workspacer-checkpoint-")
                && (name.ends_with(".index") || name.ends_with(".index.lock")))
            {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at < stale);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    });
}

/// A temporary index file, removed when dropped.
pub(crate) struct TempIndex {
    pub path: PathBuf,
}

impl TempIndex {
    fn new(git_dir: &Path) -> Self {
        Self {
            path: git_dir.join(format!(
                "workspacer-checkpoint-{}-{}.index",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            )),
        }
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("index.lock"));
    }
}

/// A scratch repository outside the work tree, removed when dropped: a work
/// tree holding only `.gitignore` files, one excludes file, and a stub git
/// dir with no `info/exclude`, so only the rules laid out here count.
struct Scratch(PathBuf);

impl Scratch {
    /// A new scratch repository holding `gitignores` (repository-relative
    /// path, contents) and `excludes`.
    fn with(gitignores: &[(Vec<u8>, Vec<u8>)], excludes: &[u8]) -> std::io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        let dir = std::env::temp_dir().join(format!(
            "workspacer-checkpoint-rules-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir)?;
        let scratch = Self(dir);
        let git = scratch.git();
        std::fs::create_dir_all(git.join("objects"))?;
        std::fs::create_dir_all(git.join("refs"))?;
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n")?;
        std::fs::write(scratch.excludes(), excludes)?;
        let tree = scratch.tree();
        std::fs::create_dir(&tree)?;
        for (path, contents) in gitignores {
            let rel = rel_path(path)
                .filter(|rel| {
                    rel.components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                })
                .ok_or_else(|| std::io::Error::other("a .gitignore path that is not valid here"))?;
            let full = tree.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(full, contents)?;
        }
        Ok(scratch)
    }

    fn tree(&self) -> PathBuf {
        self.0.join("tree")
    }

    fn git(&self) -> PathBuf {
        self.0.join("git")
    }

    fn excludes(&self) -> PathBuf {
        self.0.join("excludes")
    }
}

/// Where git reads `core.excludesFile` from when it is not set.
fn default_excludes_file() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    match set("XDG_CONFIG_HOME") {
        Some(config) => Some(PathBuf::from(config).join("git").join("ignore")),
        None => set("HOME").or_else(|| set("USERPROFILE")).map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("git")
                .join("ignore")
        }),
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The contents `cat-file --batch` gave for `count` objects, in order;
/// `None` when one is missing, not a blob, or the output is cut short.
fn batch_blobs(mut out: &[u8], count: usize) -> Option<Vec<Vec<u8>>> {
    let mut blobs = Vec::with_capacity(count);
    for _ in 0..count {
        let end = out.iter().position(|b| *b == b'\n')?;
        let header = std::str::from_utf8(&out[..end]).ok()?;
        let mut parts = header.split(' ');
        let (_, kind, size) = (parts.next()?, parts.next()?, parts.next()?);
        let size: usize = size.parse().ok()?;
        let body = out.get(end + 1..end + 1 + size)?;
        if kind != "blob" || out.get(end + 1 + size) != Some(&b'\n') {
            return None;
        }
        blobs.push(body.to_vec());
        out = &out[end + 2 + size..];
    }
    Some(blobs)
}

/// A folder with nothing in it but (empty) folders; `false` once `budget`
/// entries have been looked at.
fn holds_no_file(dir: &Path, budget: &mut usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        let Ok(entry) = entry else { return false };
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if !is_dir || !holds_no_file(&entry.path(), budget) {
            return false;
        }
    }
    true
}

/// The paths a `-z` listing names.
fn split_z(bytes: &[u8]) -> Vec<Vec<u8>> {
    bytes
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// The folders an `add` refused as nested repositories with no commit
/// (`error: 'dir/' does not have a commit checked out`), without the `/`.
fn no_commit_repos(stderr: &str) -> impl Iterator<Item = &str> {
    stderr.lines().filter_map(|line| {
        let rest = line.strip_prefix("error: '")?;
        let path = rest.strip_suffix("' does not have a commit checked out")?;
        Some(path.strip_suffix('/').unwrap_or(path))
    })
}

pub(crate) fn is_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The path of a `status --porcelain=v2` record that `add -A` would have to
/// hash, or `None` for headers and index-only changes.
fn changed_path<'a>(record: &'a [u8], skip_next: &mut bool) -> Option<&'a [u8]> {
    let field = |n: usize| -> Option<&'a [u8]> {
        // The path is everything after the n-th space.
        let mut seen = 0;
        for (i, b) in record.iter().enumerate() {
            if *b == b' ' {
                seen += 1;
                if seen == n {
                    return Some(&record[i + 1..]);
                }
            }
        }
        None
    };
    match record.first()? {
        b'?' => field(1),
        b'1' => {
            let worktree = *record.get(3)?;
            (worktree != b'.' && worktree != b'D')
                .then(|| field(8))
                .flatten()
        }
        b'2' => {
            *skip_next = true;
            let worktree = *record.get(3)?;
            (worktree != b'.' && worktree != b'D')
                .then(|| field(9))
                .flatten()
        }
        b'u' => field(10),
        _ => None,
    }
}

/// Whether a `status --porcelain=v2` record says the work tree differs from
/// the index (an unmerged or untracked entry always does).
fn differs_from_index(record: &[u8]) -> bool {
    match record.first() {
        Some(b'1' | b'2') => record.get(3) != Some(&b'.'),
        Some(b'?' | b'u') => true,
        _ => false,
    }
}

/// A git path as a relative filesystem path. `None` for bytes this platform
/// cannot name (non-UTF-8 off Unix).
pub(crate) fn rel_path(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

fn status_name(code: u8) -> &'static str {
    match code {
        b'A' => "added",
        b'D' => "deleted",
        b'R' => "renamed",
        b'C' => "copied",
        b'T' => "typechange",
        _ => "modified",
    }
}

/// `diff-tree --raw --numstat -z`: `:srcmode dstmode srcsha dstsha X\0path\0`
/// or `:… Rnn\0old\0new\0` for each file, then the numstat records, returned
/// unparsed.
fn parse_raw_changes(bytes: &[u8]) -> (Vec<FileChange>, &[u8]) {
    let mut rest = bytes;
    let mut changes = Vec::new();
    while rest.first() == Some(&b':') {
        let mut fields = rest.splitn(4, |b| *b == 0);
        let (Some(head), Some(first)) = (fields.next(), fields.next()) else {
            break;
        };
        let code = head
            .rsplit(|b| *b == b' ')
            .next()
            .and_then(|code| code.first())
            .copied()
            .unwrap_or(b'M');
        let mut used = head.len() + first.len() + 2;
        let (old_path, path) = if matches!(code, b'R' | b'C') {
            let Some(new) = fields.next() else { break };
            used += new.len() + 1;
            (Some(lossy(first)), lossy(new))
        } else {
            (None, lossy(first))
        };
        changes.push(FileChange {
            path,
            old_path,
            status: status_name(code),
            insertions: 0,
            deletions: 0,
            binary: false,
        });
        rest = rest.get(used..).unwrap_or_default();
    }
    (changes, rest)
}

/// `diff-tree --numstat -z`: `ins\tdel\tpath\0`, or for a rename
/// `ins\tdel\t\0old\0new\0`. Keyed by the (new) path.
fn parse_numstat(bytes: &[u8]) -> std::collections::HashMap<String, (u64, u64, bool)> {
    let mut out = std::collections::HashMap::new();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        let text = lossy(field);
        let mut parts = text.splitn(3, '\t');
        let (Some(ins), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            let _old = fields.next();
            match fields.next() {
                Some(new) => lossy(new),
                None => break,
            }
        } else {
            path.to_owned()
        };
        let binary = ins == "-" || del == "-";
        out.insert(
            path,
            (ins.parse().unwrap_or(0), del.parse().unwrap_or(0), binary),
        );
    }
    out
}

/// `diff-tree --raw -z`: `:srcmode dstmode srcsha dstsha X\0path\0`.
fn parse_raw(bytes: &[u8]) -> Vec<RawEntry> {
    let mut fields = bytes.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(head) = fields.next() {
        if head.is_empty() {
            continue;
        }
        let Some(path) = fields.next() else { break };
        let head = lossy(head);
        let parts: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
        if parts.len() < 5 {
            continue;
        }
        out.push(RawEntry {
            src_mode: parts[0].to_owned(),
            dst_mode: parts[1].to_owned(),
            status: parts[4].as_bytes().first().copied().unwrap_or(b'M'),
            path: path.to_vec(),
        });
    }
    out
}

pub(crate) fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
