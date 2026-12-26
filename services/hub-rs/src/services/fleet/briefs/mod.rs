//! Additive brief maintenance: append, archive and the live-session check.
pub mod document;
pub mod report;
use crate::Handle;
use crate::runtime::params::{lenient, parse};
use crate::services::{platform::paths, shell::config::atomic_bytes};
use anyhow::{Result, anyhow, bail};
use document::{stats, trim};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use workspacer_kernel::{ProjectPath, methods};
fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}
fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn confined(project: &Path, name: &str) -> Result<PathBuf> {
    let project = paths::canonicalize(project)?;
    if !project.is_dir() {
        bail!("brief project must be an existing directory");
    }
    let path = paths::canonicalize(&project.join(".workspacer").join(name))?;
    if !paths::contained(&path, &project) {
        bail!("brief path escapes its selected project");
    }
    Ok(path)
}
struct Lock {
    path: PathBuf,
    owner: String,
}
/// How long one writer may hold the lock before those behind it give up, and
/// how long they wait in all while it passes from writer to writer.
const HELD: std::time::Duration = std::time::Duration::from_secs(3);
const QUEUED: std::time::Duration = std::time::Duration::from_secs(15);
impl Lock {
    /// A slow disk makes a queue of writers slow, not stuck: the wait starts
    /// over whenever another writer has taken the lock.
    fn take(path: &Path) -> Result<Self> {
        use std::io::Write;
        let path = path.with_file_name("brief.md.lock");
        let owner = format!(
            "{} {} {}\n",
            std::process::id(),
            chrono::Utc::now().to_rfc3339(),
            uuid::Uuid::new_v4()
        );
        let started = std::time::Instant::now();
        let mut waiting = started;
        let mut holder = None;
        loop {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    if let Err(e) = file.write_all(owner.as_bytes()) {
                        let _ = std::fs::remove_file(&path);
                        return Err(e.into());
                    }
                    return Ok(Self { path, owner });
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows)
                            && (e.kind() == std::io::ErrorKind::PermissionDenied
                                || e.raw_os_error() == Some(32))) => {}
                Err(e) => return Err(e.into()),
            }
            let taken = std::fs::symlink_metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
            if taken.is_some() && taken != holder {
                if holder.is_some() {
                    waiting = std::time::Instant::now();
                }
                holder = taken;
            }
            if taken
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(15))
                && std::fs::remove_file(&path).is_ok()
            {
                continue;
            }
            if waiting.elapsed() >= HELD || started.elapsed() >= QUEUED {
                bail!(
                    "brief.md is locked by another writer (waited {}ms)",
                    started.elapsed().as_millis()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    fn assert_owned(&self) -> Result<()> {
        if std::fs::read_to_string(&self.path).ok().as_deref() != Some(self.owner.as_str()) {
            bail!("brief writer lost its lock lease; no further writes permitted");
        }
        Ok(())
    }
}
impl Drop for Lock {
    /// Windows can refuse to read or delete a file for a moment while another
    /// writer or a scanner has it open. A lock left behind then outlives every
    /// waiting writer's deadline, so the release is tried again for a second.
    fn drop(&mut self) {
        for _ in 0..if cfg!(windows) { 100 } else { 1 } {
            match std::fs::read_to_string(&self.path) {
                // Someone else's lock, or none: nothing of ours to release.
                Ok(owner) if owner != self.owner => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Ok(_) if std::fs::remove_file(&self.path).is_ok() => return,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }
}
/// The brief writer and checker. Stateless: every call names its project.
#[derive(Default)]
pub struct Briefs;
impl Briefs {
    pub fn new() -> Self {
        Self
    }
    /// In-process dispatch by bus method name (tests). The bus registers
    /// each typed handler directly (see [`install`]).
    pub fn call(&self, method: &str, params: Value, rows: &[Value]) -> Result<Value> {
        match method {
            methods::BRIEFS_CHECK => self.check(parse(params)?, rows),
            methods::BRIEFS_APPEND => self.append(parse(params)?),
            methods::BRIEFS_ARCHIVE => self.archive(parse(params)?),
            _ => bail!("unknown brief method"),
        }
    }
    /// `briefs.check`: the brief's entries against the live sessions `rows`.
    fn check(&self, params: Check, rows: &[Value]) -> Result<Value> {
        let path = confined(&brief_home(project(&params.project)), "brief.md")?;
        Ok(report::check(
            &read(&path)?.unwrap_or_default(),
            rows,
            &path.to_string_lossy(),
        ))
    }
    /// `briefs.append`: one dated line under a section.
    fn append(&self, params: Append) -> Result<Value> {
        let project = brief_home(project(&params.project));
        let path = confined(&project, "brief.md")?;
        let section = section(&params.section)?;
        let date = today();
        let raw = params
            .line
            .as_deref()
            .ok_or_else(|| anyhow!("briefs.append requires line text"))?;
        let candidate = if !params.session_id.is_null() || !params.result.is_null() {
            report::compose(raw, &params.session_id, &params.result, &date)?
        } else {
            raw.into()
        };
        let line = document::normalized(&candidate)?;
        self.commit(&project, path, section, date, Change::Append(line), |_| {})
    }
    /// `briefs.archive`: move a section's oldest lines to the archive.
    fn archive(&self, params: Archive) -> Result<Value> {
        self.archive_observed(params, |_| {})
    }
    fn archive_observed(&self, params: Archive, before_commit: impl FnMut(&Path)) -> Result<Value> {
        let project = brief_home(project(&params.project));
        let path = confined(&project, "brief.md")?;
        let section = section(&params.section)?;
        let date = today();
        let bound = |value: &Value, key: &str| -> Result<Option<usize>> {
            Some(value)
                .filter(|v| !v.is_null())
                .map(|v| {
                    v.as_f64()
                        .filter(|n| {
                            n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n < isize::MAX as f64
                        })
                        .map(|n| n as usize)
                        .ok_or_else(|| anyhow!("{key} must be a whole number, zero or more"))
                })
                .transpose()
        };
        let (count, keep) = (bound(&params.count, "count")?, bound(&params.keep, "keep")?);
        if count.is_some() == keep.is_some() {
            bail!(
                "briefs.archive: give either count (archive this many of the oldest) or keep (leave this many of the newest), and not both"
            );
        }
        let change = Change::Archive { count, keep };
        self.commit(&project, path, section, date, change, before_commit)
    }
    /// Apply `change` to the brief at `path` under its lock, retrying while
    /// an outside writer changes it underneath.
    fn commit(
        &self,
        project: &Path,
        path: PathBuf,
        section: String,
        date: String,
        change: Change,
        mut before_commit: impl FnMut(&Path),
    ) -> Result<Value> {
        let archive_path = confined(project, "brief.archive.md")?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let _lock = Lock::take(&path)?;
        // Repeat containment after lock acquisition, before any filesystem mutation.
        if confined(project, "brief.md")? != path
            || confined(project, "brief.archive.md")? != archive_path
        {
            bail!("brief path changed while waiting for lock");
        }
        for _ in 0..5 {
            let before = read(&path)?;
            let content = before.as_deref().unwrap_or("");
            let mut archive_write = None;
            let mut archived = 0;
            let next = match &change {
                Change::Append(line) => document::append(content, &section, line)?,
                Change::Archive { count, keep } => {
                    if before.is_none() {
                        bail!("brief board: no brief at {}", path.display());
                    }
                    let old = read(&archive_path)?;
                    let (next, archive, n) = document::archive(
                        content,
                        old.as_deref().unwrap_or(""),
                        &section,
                        *count,
                        *keep,
                        &date,
                    )?;
                    archived = n;
                    if n > 0 {
                        archive_write = Some((old, archive));
                    }
                    next
                }
            };
            before_commit(&path);
            _lock.assert_owned()?;
            if read(&path)? != before {
                continue;
            }
            if let Some((old, archive)) = &archive_write {
                if read(&archive_path)? != *old {
                    continue;
                }
                if next != content {
                    _lock.assert_owned()?;
                    atomic_bytes(&archive_path, archive.as_bytes())?;
                }
            }
            if next != content {
                _lock.assert_owned()?;
                atomic_bytes(&path, next.as_bytes())?;
            }
            let mut result = stats(&next, &section);
            result["path"] = json!(path);
            result["section"] = json!(section);
            match &change {
                Change::Append(line) => {
                    result["line"] = json!(line);
                    result["created"] = json!(before.is_none());
                }
                Change::Archive { .. } => {
                    result["archivePath"] = json!(archive_path);
                    result["archived"] = json!(archived);
                    result["date"] = json!(date);
                }
            }
            return Ok(result);
        }
        bail!("brief changed during five write attempts; no brief update committed")
    }
}
/// What one brief write does.
enum Change {
    /// Add this (normalized) line.
    Append(String),
    /// Archive the oldest `count`, or all but the newest `keep`.
    Archive {
        count: Option<usize>,
        keep: Option<usize>,
    },
}
/// The project directory a call names (`""` when absent).
fn project(project: &Option<ProjectPath>) -> PathBuf {
    project
        .as_ref()
        .map_or_else(PathBuf::new, |project| project.as_path().to_path_buf())
}
/// Where `project`'s brief is kept: a linked worktree's is its main
/// checkout's, since a copy in the worktree is seen by no other session and
/// goes when the worktree does. A brief the worktree has checked out from Git
/// stays there, where its branch carries it to the others.
fn brief_home(project: PathBuf) -> PathBuf {
    main_checkout(&project).unwrap_or(project)
}
fn main_checkout(project: &Path) -> Option<PathBuf> {
    let (worktree, git_dir) =
        crate::services::workspace::worktrees::artifact_cleanup::linked_worktree(project)
            .ok()??;
    // Git's own two links must agree, so a `.git` file cannot send a brief
    // to a repository this folder is not a worktree of. A submodule has none.
    let link = |name: &str| std::fs::read_to_string(git_dir.join(name)).ok();
    let common = std::fs::canonicalize(git_dir.join(link("commondir")?.trim())).ok()?;
    let marker = std::fs::canonicalize(git_dir.join(link("gitdir")?.trim())).ok()?;
    if marker != std::fs::canonicalize(worktree.join(".git")).ok()? || common.file_name()? != ".git"
    {
        return None;
    }
    let inside = paths::canonicalize(project).ok()?;
    let home = common.parent()?.join(
        inside
            .strip_prefix(paths::canonicalize(&worktree).ok()?)
            .ok()?,
    );
    (home.is_dir() && !tracked_brief(&inside)).then_some(home)
}
/// Whether Git tracks `project`'s brief there. When Git cannot say, it does:
/// the brief then stays where it is.
fn tracked_brief(project: &Path) -> bool {
    if !project.join(".workspacer/brief.md").is_file() {
        return false;
    }
    let mut command = std::process::Command::new("git");
    command.current_dir(project).arg("--no-replace-objects");
    for key in crate::services::workspace::files::GIT_NO_EXEC {
        command.args(["-c", key]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
        .args(["ls-files", "--error-unmatch", "--", ".workspacer/brief.md"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_or(true, |status| status.code() != Some(1))
}
/// The section a call names, in its canonical spelling.
fn section(section: &Option<String>) -> Result<String> {
    let raw = section.as_deref().unwrap_or("");
    Ok(["Now", "Direction", "Recently", "User"]
        .into_iter()
        .find(|s| s.eq_ignore_ascii_case(trim(raw)))
        .ok_or_else(|| {
            anyhow!("briefs.append: unknown section {raw:?} — expected one of Now, Direction, Recently, User")
        })?
        .to_owned())
}
/// `briefs.check { project }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Check {
    #[serde(deserialize_with = "lenient")]
    project: Option<ProjectPath>,
}
/// `briefs.append { project, section, line, sessionId?, result? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Append {
    #[serde(deserialize_with = "lenient")]
    project: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    section: Option<String>,
    #[serde(deserialize_with = "lenient")]
    line: Option<String>,
    /// Text, checked by `report::compose`.
    session_id: Value,
    /// An object, checked by `report::compose`.
    result: Value,
}
/// `briefs.archive { project, section, count | keep }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Archive {
    #[serde(deserialize_with = "lenient")]
    project: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    section: Option<String>,
    /// A whole number, checked here.
    count: Value,
    /// A whole number, checked here.
    keep: Value,
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    hub: Handle,
    engine: Option<claudemon::daemon::embedded::EmbeddedClient>,
    rows: crate::services::Rows,
    remote_rows: crate::services::Rows,
) {
    let service = Arc::new(Briefs::new());
    // Public snapshots hide unknown/spawning rows for display; a brief's live
    // dispatch check must retain those known rows, as the original store did.
    let owned_sessions = engine.map(|engine| (engine, rows, remote_rows));
    let briefs = service.clone();
    registrar.typed(methods::BRIEFS_APPEND, move |_, params: Append| {
        let briefs = briefs.clone();
        async move { tokio::task::spawn_blocking(move || briefs.append(params)).await? }
    });
    let briefs = service.clone();
    registrar.typed(methods::BRIEFS_ARCHIVE, move |_, params: Archive| {
        let briefs = briefs.clone();
        async move { tokio::task::spawn_blocking(move || briefs.archive(params)).await? }
    });
    registrar.typed(methods::BRIEFS_CHECK, move |_, params: Check| {
        let service = service.clone();
        let hub = hub.clone();
        let owned_sessions = owned_sessions.clone();
        async move {
            let (rows, liveness_available) = live_rows(&hub, owned_sessions).await?;
            tokio::task::spawn_blocking(move || {
                let result = service.check(params, &rows)?;
                Ok(if liveness_available {
                    result
                } else {
                    report::without_liveness(
                        result,
                        "the hub could not read a valid live session source",
                    )
                })
            })
            .await?
        }
    });
}
/// The live sessions a brief check reads, and whether they could be read:
/// the engine's own rows (local and remote) when this hub owns one, else
/// the bus's public snapshots.
async fn live_rows(
    hub: &Handle,
    owned_sessions: Option<(
        claudemon::daemon::embedded::EmbeddedClient,
        crate::services::Rows,
        crate::services::Rows,
    )>,
) -> Result<(Vec<Value>, bool)> {
    if let Some((engine, local, remote)) = owned_sessions {
        let available = matches!(
            *engine.status().borrow(),
            claudemon::daemon::embedded::Status::Ready(_)
        );
        let rows = if available {
            local
                .read()
                .unwrap()
                .values()
                .chain(remote.read().unwrap().values())
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        return Ok((rows, available));
    }
    let client = crate::client::Client::connect_service(hub).await?;
    let result = client
        .call_with_timeout(
            "sessions.snapshots",
            json!({}),
            std::time::Duration::from_secs(3),
        )
        .await;
    client.close();
    Ok(match result {
        Ok(Value::Array(rows)) => (rows, true),
        Ok(_) | Err(_) => (Vec::new(), false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unremovable_stale_lock_still_obeys_the_writer_deadline() {
        let root = tempfile::tempdir().unwrap();
        let lock = root.path().join("brief.md.lock");
        std::fs::create_dir(&lock).unwrap();
        std::fs::write(lock.join("child"), "preserve").unwrap();
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x0100); // FILE_WRITE_ATTRIBUTES permits setting mtime.
            options.custom_flags(0x02000000); // FILE_FLAG_BACKUP_SEMANTICS opens directories.
        }
        options
            .open(&lock)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        let started = std::time::Instant::now();
        let error = Lock::take(&root.path().join("brief.md")).err().unwrap();
        assert!(error.to_string().contains("locked by another writer"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(
            std::fs::read_to_string(lock.join("child")).unwrap(),
            "preserve"
        );
    }
    #[test]
    fn archive_retries_outside_writes_without_duplicate_side_effects() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".workspacer/brief.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "## Now\n- oldest\n- newest\n").unwrap();
        let service = Briefs::new();
        let mut attempts = 0;
        let result = service
            .archive_observed(
                parse(json!({"project":root.path(),"section":"Now","count":1})).unwrap(),
                |path| {
                    attempts += 1;
                    if attempts == 1 {
                        std::fs::write(path, "## Now\n- oldest\n- newest\n- outside writer\n")
                            .unwrap();
                    }
                },
            )
            .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(result["archived"], 1);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## Now\n- newest\n- outside writer\n"
        );
        let archive =
            std::fs::read_to_string(root.path().join(".workspacer/brief.archive.md")).unwrap();
        assert_eq!(archive.matches("- oldest").count(), 1);
        assert!(!root.path().join(".workspacer/brief.md.lock").exists());
    }
    #[test]
    fn an_expired_writer_never_unlinks_a_successors_lock() {
        let root = tempfile::tempdir().unwrap();
        let lease = Lock::take(&root.path().join("brief.md")).unwrap();
        let path = root.path().join("brief.md.lock");
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "new-owner\n").unwrap();
        assert!(lease.assert_owned().is_err());
        drop(lease);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "new-owner\n");
    }
    #[tokio::test]
    async fn owned_liveness_keeps_known_unknown_rows_that_public_snapshots_hide() {
        let _engine_guard = crate::backend::ENGINE_TEST_LOCK.lock().await;
        use crate::{Hub, Options, client::Client};
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".workspacer")).unwrap();
        std::fs::write(root.path().join(".workspacer/brief.md"),"## Now\n- Dispatched spawning (session:deadbeef)\n- Dispatched remote (session:cccccccc)\n").unwrap();
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: root.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )
        .unwrap();
        engine.ready().await.unwrap();
        let mut options = Options::default();
        options.engine = Some(engine.client());
        options.home_dir = Some(root.path().into());
        options.config_dir = Some(root.path().join("config"));
        let rows = options.session_snapshots.clone();
        let remote = options.remote_proxy_snapshots.clone();
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        rows.write().unwrap().insert(
            "deadbeef".into(),
            json!({"session_id":"deadbeef","mode":"unknown"}),
        );
        remote.write().unwrap().insert(
            "cccccccc".into(),
            json!({"sessionId":"cccccccc","hub":"peer","mode":"input"}),
        );
        let client = Client::connect(&hub.handle()).await.unwrap();
        let shown = client.call("sessions.snapshots", json!({})).await.unwrap();
        assert!(
            !shown
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["sessionId"] == "deadbeef" || r["session_id"] == "deadbeef")
        );
        let report = client
            .call("briefs.check", json!({"project":root.path()}))
            .await
            .unwrap();
        assert_eq!(report["entriesLive"], 2);
        assert_eq!(report["liveSessions"], 2);
        assert_eq!(report["findings"], json!([]));
        client.close();
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
        engine.shutdown().await.unwrap();
    }
}
