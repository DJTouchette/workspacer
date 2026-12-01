//! Additive brief maintenance: append, archive and the live-session check.
pub mod document;
pub mod report;
use crate::services::{platform::paths, shell::config::atomic_bytes};
use crate::{Handle, Options};
use anyhow::{Result, anyhow, bail};
use document::{stats, trim};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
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
impl Lock {
    fn take(path: &Path) -> Result<Self> {
        use std::io::Write;
        let path = path.with_file_name("brief.md.lock");
        let owner = format!(
            "{} {} {}\n",
            std::process::id(),
            chrono::Utc::now().to_rfc3339(),
            uuid::Uuid::new_v4()
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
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
                                || e.raw_os_error() == Some(32))) =>
                {
                    ()
                }
                Err(e) => return Err(e.into()),
            }
            if std::fs::symlink_metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(15))
            {
                if std::fs::remove_file(&path).is_ok() {
                    continue;
                }
            }
            if std::time::Instant::now() >= deadline {
                bail!("brief.md is locked by another writer (waited 3000ms)");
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
    fn drop(&mut self) {
        if self.assert_owned().is_ok() {
            let _ = std::fs::remove_file(&self.path);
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
    pub fn call(&self, method: &str, params: Value, rows: &[Value]) -> Result<Value> {
        self.call_observed(method, params, rows, |_| {})
    }
    fn call_observed(
        &self,
        method: &str,
        params: Value,
        rows: &[Value],
        mut before_commit: impl FnMut(&Path),
    ) -> Result<Value> {
        let project = PathBuf::from(text(&params, "project"));
        let path = confined(&project, "brief.md")?;
        if method == "brief.check" {
            return Ok(report::check(
                &read(&path)?.unwrap_or_default(),
                rows,
                &path.to_string_lossy(),
            ));
        }
        let section = ["Now", "Direction", "Recently", "User"]
            .into_iter()
            .find(|s| s.eq_ignore_ascii_case(trim(text(&params, "section"))))
            .ok_or_else(|| {
                anyhow!("brief.append: unknown section {:?} — expected one of Now, Direction, Recently, User", text(&params, "section"))
            })?
            .to_owned();
        let date = today();
        let line = if method == "brief.append" {
            let raw = params["line"]
                .as_str()
                .ok_or_else(|| anyhow!("brief.append requires line text"))?;
            let candidate = if params.get("sessionId").is_some_and(|v| !v.is_null())
                || params.get("result").is_some_and(|v| !v.is_null())
            {
                report::compose(raw, &params, &date)?
            } else {
                raw.into()
            };
            Some(document::normalized(&candidate)?)
        } else {
            None
        };
        let bounds = if method == "brief.archive" {
            let bound = |key: &str| -> Result<Option<usize>> {
                params
                    .get(key)
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        v.as_f64()
                            .filter(|n| {
                                n.is_finite()
                                    && *n >= 0.0
                                    && n.fract() == 0.0
                                    && *n < isize::MAX as f64
                            })
                            .map(|n| n as usize)
                            .ok_or_else(|| anyhow!("{key} must be a whole number, zero or more"))
                    })
                    .transpose()
            };
            let bounds = (bound("count")?, bound("keep")?);
            if bounds.0.is_some() == bounds.1.is_some() {
                bail!(
                    "brief.archive: give either count (archive this many of the oldest) or keep (leave this many of the newest), and not both"
                );
            }
            bounds
        } else {
            (None, None)
        };
        let archive_path = confined(&project, "brief.archive.md")?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let _lock = Lock::take(&path)?;
        // Repeat containment after lock acquisition, before any filesystem mutation.
        if confined(&project, "brief.md")? != path
            || confined(&project, "brief.archive.md")? != archive_path
        {
            bail!("brief path changed while waiting for lock");
        }
        for _ in 0..5 {
            let before = read(&path)?;
            let content = before.as_deref().unwrap_or("");
            let mut archive_write = None;
            let mut archived = 0;
            let next = match method {
                "brief.append" => document::append(content, &section, line.as_ref().unwrap())?,
                "brief.archive" => {
                    if before.is_none() {
                        bail!("brief board: no brief at {}", path.display());
                    }
                    let old = read(&archive_path)?;
                    let (next, archive, n) = document::archive(
                        content,
                        old.as_deref().unwrap_or(""),
                        &section,
                        bounds.0,
                        bounds.1,
                        &date,
                    )?;
                    archived = n;
                    if n > 0 {
                        archive_write = Some((old, archive));
                    }
                    next
                }
                _ => bail!("unknown brief method"),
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
            if method == "brief.append" {
                result["line"] = json!(line);
                result["created"] = json!(before.is_none());
            } else {
                result["archivePath"] = json!(archive_path);
                result["archived"] = json!(archived);
                result["date"] = json!(date);
            }
            return Ok(result);
        }
        bail!("brief changed during five write attempts; no brief update committed")
    }
}
pub(crate) fn install(mut options: Options, hub: Handle) -> Options {
    let service = Arc::new(Briefs::new());
    // Public snapshots hide unknown/spawning rows for display; a brief's live
    // dispatch check must retain those known rows, as the original store did.
    let owned_sessions = options.engine.clone().map(|engine| {
        (
            engine,
            options.session_snapshots.clone(),
            options.remote_proxy_snapshots.clone(),
        )
    });
    for method in ["brief.append", "brief.archive", "brief.check"] {
        let service = service.clone();
        let hub = hub.clone();
        let owned_sessions = owned_sessions.clone();
        options = options.handler(method, move |_, params| {
            let service = service.clone();
            let hub = hub.clone();
            let owned_sessions = owned_sessions.clone();
            async move {
                let (rows, liveness_available) =
                    if method == "brief.check" && owned_sessions.is_some() {
                        let (engine, local, remote) = owned_sessions.unwrap();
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
                        (rows, available)
                    } else if method == "brief.check" {
                        let client = crate::client::Client::connect_service(&hub).await?;
                        let result = client
                            .call_with_timeout(
                                "sessions.snapshots",
                                json!({}),
                                std::time::Duration::from_secs(3),
                            )
                            .await;
                        client.close();
                        match result {
                            Ok(Value::Array(rows)) => (rows, true),
                            Ok(_) | Err(_) => (Vec::new(), false),
                        }
                    } else {
                        (Vec::new(), false)
                    };
                tokio::task::spawn_blocking(move || {
                    let result = service.call(method, params, &rows)?;
                    Ok(if method == "brief.check" && !liveness_available {
                        report::without_liveness(
                            result,
                            "the hub could not read a valid live session source",
                        )
                    } else {
                        result
                    })
                })
                .await?
            }
        });
    }
    options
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
            .call_observed(
                "brief.archive",
                json!({"project":root.path(),"section":"Now","count":1}),
                &[],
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
            .call("brief.check", json!({"project":root.path()}))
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
