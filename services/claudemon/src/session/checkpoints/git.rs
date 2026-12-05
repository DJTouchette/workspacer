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

use std::path::{Path, PathBuf};
use std::process::Stdio;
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

/// Configuration every checkpoint command runs with: nothing that executes a
/// configured program, no auto-maintenance, no reflogs for our refs, no
/// signing, and no refusal over line-ending conversions.
const CONFIG: &[&str] = &[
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
    "diff.external=",
];

/// The author and committer every checkpoint commit names.
const IDENTITY: (&str, &str) = ("Workspacer", "checkpoints@workspacer.invalid");

/// A `git` command for `cwd` with the inherited git environment removed.
/// `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_*` and friends
/// from the host would otherwise point every command somewhere else.
pub(crate) fn command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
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
        stdout,
        truncated,
        stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
    })
}

pub(crate) struct Output {
    pub ok: bool,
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

/// Small outputs: hashes, ref lists, file lists.
const SMALL: usize = 8 * 1024 * 1024;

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
        Ok(Self {
            top: PathBuf::from(top),
            git_dir: PathBuf::from(git_dir),
        })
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
        match std::fs::read(self.git_dir.join("index")) {
            Ok(bytes) => std::fs::write(&temp.path, bytes)
                .map_err(|e| Skip::new(format!("could not copy the index: {e}")))?,
            // No index yet (a fresh repository): an empty one.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Skip::new(format!("could not read the index: {e}"))),
        }
        Ok(temp)
    }

    /// Count what `add -A` would hash, stopping as soon as the budget is
    /// exceeded. Streams `status --porcelain=v2 -z`, so neither the file
    /// list nor a huge untracked build folder is ever held in memory.
    pub(crate) async fn precheck(&self, index: &TempIndex, budget: &Budget) -> Result<(), Skip> {
        let mut cmd = self.git();
        cmd.env("GIT_INDEX_FILE", &index.path).args([
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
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
                while let Some(end) = pending.iter().position(|b| *b == 0) {
                    let record: Vec<u8> = pending.drain(..=end).collect();
                    let record = &record[..record.len() - 1];
                    if std::mem::take(&mut skip_next) {
                        continue;
                    }
                    let Some(path) = changed_path(record, &mut skip_next) else {
                        continue;
                    };
                    files += 1;
                    if let Some(rel) = rel_path(path) {
                        if let Ok(meta) = std::fs::symlink_metadata(top.join(rel)) {
                            if meta.is_file() {
                                bytes = bytes.saturating_add(meta.len());
                            }
                        }
                    }
                    if files > max_files {
                        return Err(Skip::new(format!(
                            "more than {max_files} changed or untracked files (the checkpoint file budget)"
                        )));
                    }
                    if bytes > max_bytes {
                        return Err(Skip::new(format!(
                            "changed and untracked files exceed {} MB (the checkpoint size budget)",
                            max_bytes / (1024 * 1024)
                        )));
                    }
                }
            }
            Ok(())
        };
        let verdict = tokio::time::timeout_at(budget.deadline, count)
            .await
            .unwrap_or_else(|_| {
                Err(Skip::new(
                    "counting changed files took longer than the checkpoint time budget",
                ))
            });
        if verdict.is_err() {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return verdict;
        }
        let status = tokio::time::timeout_at(budget.deadline, child.wait())
            .await
            .map_err(|_| Skip::new("git status took longer than the checkpoint time budget"))?
            .map_err(|e| Skip::new(format!("git status failed: {e}")))?;
        if !status.success() {
            let err = errors.await.unwrap_or_default();
            let err: String = String::from_utf8_lossy(&err).chars().take(300).collect();
            return Err(Skip::new(format!("git status failed: {}", err.trim())));
        }
        Ok(())
    }

    /// The work tree as a tree object: everything tracked plus every
    /// untracked, unignored file. Ignored files are never included.
    pub(crate) async fn snapshot_tree(
        &self,
        budget: &Budget,
        lock_tries: u32,
        every: Duration,
    ) -> Result<String, Skip> {
        if let Some(reason) = self.in_progress() {
            return Err(Skip::new(reason));
        }
        let index = self.index_copy(lock_tries, every).await?;
        self.precheck(&index, budget).await?;
        let mut add = self.git();
        add.env("GIT_INDEX_FILE", &index.path)
            .args(["add", "-A", "--", "."]);
        run(add, None, budget.deadline, SMALL)
            .await?
            .checked("add")?;
        let mut write = self.git();
        write.env("GIT_INDEX_FILE", &index.path).arg("write-tree");
        let tree = run(write, None, budget.deadline, SMALL)
            .await?
            .checked("write-tree")?
            .text();
        if !is_hash(&tree) {
            return Err(Skip::new("git write-tree gave no tree"));
        }
        Ok(tree)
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
        deadline: Instant,
    ) -> Result<String, Skip> {
        let mut cmd = self.git();
        cmd.args(["commit-tree", "--no-gpg-sign", tree]);
        if let Some(parent) = parent {
            cmd.args(["-p", parent]);
        }
        cmd.args(["-F", "-"]);
        let message = format!(
            "Workspacer turn checkpoint ({} {} {})\n\n{}\n",
            meta.session,
            meta.turn,
            meta.phase,
            serde_json::to_string(meta).expect("meta serializes")
        );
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

    /// Every ref under `prefix` (a session's), with its parsed metadata.
    pub(crate) async fn refs(
        &self,
        prefix: &str,
        deadline: Instant,
    ) -> Result<Vec<RefRecord>, Skip> {
        let mut cmd = self.git();
        cmd.args([
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(tree)%00%(contents:body)%00",
            prefix,
        ]);
        let out = run(cmd, None, deadline, SMALL)
            .await?
            .checked("for-each-ref")?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut records = Vec::new();
        let mut fields = text.split('\0');
        loop {
            let Some(name) = fields.next() else { break };
            let name = name.trim_start_matches('\n');
            if name.is_empty() {
                break;
            }
            let (Some(commit), Some(tree), Some(body)) =
                (fields.next(), fields.next(), fields.next())
            else {
                break;
            };
            let meta = body
                .lines()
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
        let mut status = self.git();
        status.args(["diff-tree", "-r", "-z", "--name-status", rename, from, to]);
        let status = run(status, None, deadline, SMALL)
            .await?
            .checked("diff-tree")?;
        let mut numstat = self.git();
        numstat.args(["diff-tree", "-r", "-z", "--numstat", rename, from, to]);
        let numstat = run(numstat, None, deadline, SMALL)
            .await?
            .checked("diff-tree")?;
        let mut changes = parse_name_status(&status.stdout);
        let counts = parse_numstat(&numstat.stdout);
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
        let out = run(cmd, None, deadline, SMALL)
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

/// `diff-tree --name-status -z`: `X\0path\0` or `Rnn\0old\0new\0`.
fn parse_name_status(bytes: &[u8]) -> Vec<FileChange> {
    let mut fields = bytes.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut changes = Vec::new();
    while let Some(code) = fields.next() {
        let status = code[0];
        let (old_path, path) = if matches!(status, b'R' | b'C') {
            let old = fields.next();
            let new = fields.next();
            match (old, new) {
                (Some(old), Some(new)) => (Some(lossy(old)), lossy(new)),
                _ => break,
            }
        } else {
            match fields.next() {
                Some(path) => (None, lossy(path)),
                None => break,
            }
        };
        changes.push(FileChange {
            path,
            old_path,
            status: status_name(status),
            insertions: 0,
            deletions: 0,
            binary: false,
        });
    }
    changes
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
