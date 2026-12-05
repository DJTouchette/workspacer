//! Replacing an install in place, and putting the previous one back.
//!
//! Every swap is an exchange of two paths: the install (`target`) and its
//! hidden sibling (`.<name>.staged` for an update, `.<name>.previous` for a
//! rollback). Linux uses `renameat2(RENAME_EXCHANGE)` and macOS
//! `renamex_np(RENAME_SWAP)`, which swap both in one step. Where the file
//! system cannot (it reports the call unsupported), a folder is swapped with
//! three renames through `.<name>.exchanging`, and a file (an AppImage) is
//! first hard-linked aside, so its path is never missing. A permission error
//! is a failure, never a reason to fall back.
//!
//! Before any step a journal (`update-swap.json`) records both sides by inode
//! and build-stamp version. `resolve` reads the paths as they are and
//! finishes or undoes an interrupted swap from any point in between.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const JOURNAL_FILE: &str = "update-swap.json";

/// `<parent>/.<name>.<suffix>` beside `target`.
pub fn sibling(target: &Path, suffix: &str) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    target
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!(".{name}.{suffix}"))
}

pub fn staged_path(target: &Path) -> PathBuf {
    sibling(target, "staged")
}

pub fn previous_path(target: &Path) -> PathBuf {
    sibling(target, "previous")
}

pub fn exchanging_path(target: &Path) -> PathBuf {
    sibling(target, "exchanging")
}

/// One side of a swap: the inode the path pointed at and, where it has one,
/// the version in its build stamp. The device number is left out on
/// purpose: btrfs and NFS report a different one after a reboot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub ino: u64,
    pub version: Option<String>,
}

#[cfg(unix)]
pub fn identity(path: &Path) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(Identity {
        ino: meta.ino(),
        version: meta
            .is_dir()
            .then(|| super::kind::stamped_version(path))
            .flatten(),
    })
}

fn is(path: &Path, id: &Identity) -> bool {
    identity(path)
        .is_some_and(|now| now.ino == id.ino && (id.version.is_none() || now.version == id.version))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Update,
    Rollback,
}

/// What a swap is about to do, written before its first step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Journal {
    pub op: Op,
    /// The install's path.
    pub target: PathBuf,
    /// What goes in: the staged update, or the kept previous version.
    pub other: PathBuf,
    /// Where the install's current content ends up (`.previous`).
    pub park: PathBuf,
    /// An AppImage (one file) rather than a folder.
    pub file: bool,
    pub target_before: Identity,
    pub other_before: Identity,
    /// The version leaving `target`, and the one taking its place.
    pub from: String,
    pub to: String,
    pub time: String,
    /// What the op records once the swap is done (the update's trial).
    #[serde(default)]
    pub record: Option<serde_json::Value>,
}

impl Journal {
    pub fn new(op: Op, target: &Path, other: &Path, park: &Path, file: bool) -> Result<Self> {
        let target_before =
            identity(target).with_context(|| format!("{} is missing", target.display()))?;
        let other_before =
            identity(other).with_context(|| format!("{} is missing", other.display()))?;
        ensure!(
            target_before.ino != other_before.ino,
            "{} and {} are the same file",
            target.display(),
            other.display()
        );
        Ok(Self {
            op,
            target: target.into(),
            other: other.into(),
            park: park.into(),
            file,
            from: target_before.version.clone().unwrap_or_default(),
            to: other_before.version.clone().unwrap_or_default(),
            target_before,
            other_before,
            time: chrono::Utc::now().to_rfc3339(),
            record: None,
        })
    }
}

pub fn journal_path(dir: &Path) -> PathBuf {
    dir.join(JOURNAL_FILE)
}

pub fn read_journal(dir: &Path) -> Result<Option<Journal>> {
    match std::fs::read(journal_path(dir)) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("The update journal is unreadable")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Could not read the update journal"),
    }
}

/// What to do by hand about a journal `resolve` could not settle. The app
/// never deletes it itself: it is the only record of which copy is which.
pub fn stuck_help(dir: &Path, journal: &Journal) -> String {
    let target = journal.target.display();
    format!(
        "Updates stay paused until this is fixed by hand: quit Workspacer, make sure {target} \
         holds a working copy (if it is missing, rename {} back to it), then delete {}.",
        exchanging_path(&journal.target).display(),
        journal_path(dir).display()
    )
}

/// Refuse to start anything while a swap journal exists: the next launch
/// settles it, or, when it cannot, the user does (`stuck_help`).
pub fn ensure_no_journal(dir: &Path) -> Result<()> {
    match read_journal(dir) {
        Ok(None) => Ok(()),
        Ok(Some(journal)) => bail!(
            "An earlier update or rollback was interrupted and is not settled yet; restart \
             Workspacer first. If it still says this after a restart: {}",
            stuck_help(dir, &journal)
        ),
        Err(error) => bail!(
            "{error:#}. Updates stay paused until it is removed: quit Workspacer, check that the \
             install holds a working copy, then delete {}.",
            journal_path(dir).display()
        ),
    }
}

/// Write `bytes` to `path` so a crash leaves either the old file or the new
/// one, both durable: a temporary sibling, fsynced, renamed, folder fsynced.
pub fn write_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    sync_dir(parent)
}

pub fn write_journal(dir: &Path, journal: &Journal) -> Result<()> {
    write_durable(&journal_path(dir), &serde_json::to_vec_pretty(journal)?)
        .context("Could not write the update journal")
}

pub fn remove_journal(dir: &Path) -> Result<()> {
    match std::fs::remove_file(journal_path(dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("Could not remove the update journal"),
    }
    sync_dir(dir).context("Could not record the journal's removal")
}

pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

/// Exchange two existing paths in one step. `Ok(false)` when this system or
/// file system cannot (the caller falls back); any other error, permission
/// errors included, is returned.
#[cfg(target_os = "linux")]
pub fn exchange_atomic(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let (a, b) = (
        std::ffi::CString::new(a.as_os_str().as_bytes())?,
        std::ffi::CString::new(b.as_os_str().as_bytes())?,
    );
    // SAFETY: two valid NUL-terminated paths relative to the working
    // directory; renameat2 only reads them. Called through syscall so musl
    // builds, whose libc may lack the wrapper, work too.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => Ok(false),
        _ => Err(error),
    }
}

#[cfg(target_os = "macos")]
pub fn exchange_atomic(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let (a, b) = (
        std::ffi::CString::new(a.as_os_str().as_bytes())?,
        std::ffi::CString::new(b.as_os_str().as_bytes())?,
    );
    // SAFETY: two valid NUL-terminated paths; renamex_np only reads them.
    let result = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EINVAL | libc::ENOTSUP) => Ok(false),
        _ => Err(error),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn exchange_atomic(_: &Path, _: &Path) -> std::io::Result<bool> {
    Ok(false)
}

/// How a swap's steps run. Tests force the fallback and stop after a step
/// to stand for a crash there.
#[derive(Clone, Copy, Debug, Default)]
pub struct Steps {
    pub no_atomic: bool,
    pub stop_after: Option<usize>,
}

/// A step stopped on purpose (a simulated crash).
#[derive(Debug)]
pub struct Stopped;
impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped for a test")
    }
}
impl std::error::Error for Stopped {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Exchange,
    Renames,
    Link,
}

/// Counts steps, flushes the install folder after each, and stops where a
/// test asks.
struct Runner<'a> {
    target: &'a Path,
    done: usize,
    stop_after: Option<usize>,
}

impl Runner<'_> {
    fn counted(&mut self) -> Result<()> {
        sync_parent(self.target).context("Could not flush the install folder")?;
        self.done += 1;
        if self.stop_after == Some(self.done) {
            return Err(Stopped.into());
        }
        Ok(())
    }

    fn step(&mut self, label: &str, what: impl FnOnce() -> std::io::Result<()>) -> Result<()> {
        what().with_context(|| format!("Update step failed: {label}"))?;
        self.counted()
    }
}

/// Run a journaled swap's steps: `other` goes to `target`, and `target`'s
/// content ends at `park`. The journal must already be written.
fn run_steps(journal: &Journal, steps: Steps) -> Result<Method> {
    let (target, other, park) = (&journal.target, &journal.other, &journal.park);
    let exchanging = exchanging_path(target);
    let mut runner = Runner {
        target,
        done: 0,
        stop_after: steps.stop_after,
    };
    ensure!(
        std::fs::symlink_metadata(&exchanging).is_err(),
        "{} is left from an earlier update; move it back to {} or remove it",
        exchanging.display(),
        target.display()
    );
    if !steps.no_atomic
        && exchange_atomic(target, other).context("Could not exchange the install")?
    {
        runner.counted()?;
        if other != park {
            runner.step("keep the previous version", || std::fs::rename(other, park))?;
        }
        return Ok(Method::Exchange);
    }
    let method = if journal.file {
        // The old file stays reachable at its own path throughout.
        runner.step("set the current version aside", || {
            std::fs::hard_link(target, &exchanging)
        })?;
        Method::Link
    } else {
        // `target` is missing until the next rename; `resolve` (or by hand:
        // mv .<name>.exchanging <name>) puts it back.
        runner.step("move the current version aside", || {
            std::fs::rename(target, &exchanging)
        })?;
        Method::Renames
    };
    runner.step("put the new version in place", || {
        std::fs::rename(other, target)
    })?;
    runner.step("keep the previous version", || {
        std::fs::rename(&exchanging, park)
    })?;
    Ok(method)
}

/// How `resolve` left an interrupted swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The new side is in place and the old one at `park`.
    Finished,
    /// Both sides are back where they were.
    Undone,
}

/// Bring the paths of an interrupted swap to a consistent end, from
/// whatever point it stopped at: finish it when the new side already sits at
/// `target`, undo it otherwise.
pub fn resolve(journal: &Journal) -> Result<Resolved> {
    let (a, b) = (&journal.target_before, &journal.other_before);
    let (target, other, park) = (&journal.target, &journal.other, &journal.park);
    let exchanging = exchanging_path(target);
    let rename = |from: &Path, to: &Path| -> Result<()> {
        std::fs::rename(from, to)
            .with_context(|| format!("Could not move {} to {}", from.display(), to.display()))?;
        sync_parent(to).context("Could not flush the install folder")
    };
    if is(target, b) {
        if is(park, a) {
            // A hard link left beside the finished file.
            if exchanging.exists() && is(&exchanging, a) && park != &exchanging {
                let _ = std::fs::remove_file(&exchanging);
            }
            return Ok(Resolved::Finished);
        }
        if is(&exchanging, a) {
            rename(&exchanging, park)?;
            return Ok(Resolved::Finished);
        }
        if is(other, a) && other != park {
            rename(other, park)?;
            return Ok(Resolved::Finished);
        }
        bail!(
            "The new version is in place at {}, but the previous one was not found",
            target.display()
        );
    }
    if is(target, a) {
        // A hard link made before anything moved.
        if exchanging.exists() && is(&exchanging, a) {
            std::fs::remove_file(&exchanging)
                .with_context(|| format!("Could not remove {}", exchanging.display()))?;
            sync_parent(target)?;
        }
        ensure!(
            is(other, b),
            "{} is back in place, but {} is not where it was",
            target.display(),
            other.display()
        );
        return Ok(Resolved::Undone);
    }
    if std::fs::symlink_metadata(target).is_err() && is(&exchanging, a) {
        rename(&exchanging, target)?;
        ensure!(
            is(other, b),
            "{} is back in place, but {} is not where it was",
            target.display(),
            other.display()
        );
        return Ok(Resolved::Undone);
    }
    bail!(
        "{} holds neither version this update recorded; restore it by hand (see the packaging README)",
        target.display()
    )
}

/// Journal, then swap. When a step fails, `resolve` brings the paths back
/// to a consistent end and the journal goes; when that fails too, the
/// journal stays for the next launch's `recover`.
pub fn perform(dir: &Path, journal: &Journal, steps: Steps) -> Result<Method> {
    write_journal(dir, journal)?;
    match run_steps(journal, steps) {
        Ok(method) => Ok(method),
        Err(error) if error.is::<Stopped>() => Err(error),
        Err(error) => match resolve(journal) {
            Ok(Resolved::Finished) => Ok(Method::Renames),
            Ok(Resolved::Undone) => {
                remove_journal(dir)?;
                Err(error)
            }
            Err(undo) => Err(error.context(format!(
                "and it could not be undone ({undo:#}); the journal at {} is kept for the next launch",
                journal_path(dir).display()
            ))),
        },
    }
}

/// Make room for a new `.previous`: delete the old one, or when that fails
/// (a file this user cannot delete), rename what is left of it to the first
/// free `.<name>.stale-<n>` for housekeeping to retry.
pub fn clear_previous(target: &Path) -> Result<()> {
    clear(&previous_path(target), target)
}

/// Remove a sibling, setting it aside as stale when it cannot be deleted.
pub fn clear(path: &Path, target: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    let removed = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if removed.is_ok() {
        return Ok(());
    }
    for n in 1..1000 {
        let stale = sibling(target, &format!("stale-{n}"));
        if std::fs::symlink_metadata(&stale).is_ok() {
            continue;
        }
        std::fs::rename(path, &stale)
            .with_context(|| format!("Could not remove or set aside {}", path.display()))?;
        let _ = sync_parent(target);
        return Ok(());
    }
    bail!("Too many stale copies beside {}", target.display())
}

/// Retry deleting every `.<name>.stale-<n>` beside `target`.
pub fn remove_stale(target: &Path) {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return;
    };
    let prefix = format!(".{}.stale-", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let path = entry.path();
            let _ = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-swap-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn folder(path: &Path, version: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("wks-native"), format!("bin {version}")).unwrap();
        std::fs::write(
            path.join("build-stamp.json"),
            format!(r#"{{"version":"{version}"}}"#),
        )
        .unwrap();
    }

    fn version_at(path: &Path) -> Option<String> {
        if path.is_dir() {
            super::super::kind::stamped_version(path)
        } else {
            std::fs::read_to_string(path).ok()
        }
    }

    struct Case {
        root: PathBuf,
        state: PathBuf,
        target: PathBuf,
        file: bool,
    }

    impl Case {
        fn new(name: &str, file: bool) -> Self {
            let root = scratch(name);
            let state = root.join("state");
            std::fs::create_dir_all(&state).unwrap();
            let target = if file {
                root.join("Workspacer.AppImage")
            } else {
                root.join("workspacer-native")
            };
            let case = Self {
                root,
                state,
                target,
                file,
            };
            case.put(&case.target, "1.0.0");
            case.put(&staged_path(&case.target), "2.0.0");
            case
        }
        fn put(&self, path: &Path, version: &str) {
            if self.file {
                std::fs::write(path, version).unwrap();
            } else {
                folder(path, version);
            }
        }
        fn journal(&self) -> Journal {
            let target = &self.target;
            Journal::new(
                Op::Update,
                target,
                &staged_path(target),
                &previous_path(target),
                self.file,
            )
            .unwrap()
        }
        fn finished(&self) {
            assert_eq!(version_at(&self.target).as_deref(), Some("2.0.0"));
            assert_eq!(
                version_at(&previous_path(&self.target)).as_deref(),
                Some("1.0.0")
            );
            assert!(!staged_path(&self.target).exists());
            assert!(!exchanging_path(&self.target).exists());
        }
        fn undone(&self) {
            assert_eq!(version_at(&self.target).as_deref(), Some("1.0.0"));
            assert_eq!(
                version_at(&staged_path(&self.target)).as_deref(),
                Some("2.0.0")
            );
            assert!(!previous_path(&self.target).exists());
            assert!(!exchanging_path(&self.target).exists());
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn an_update_swap_parks_the_old_version_whichever_method_runs() {
        for (file, no_atomic) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = Case::new("whole", file);
            let journal = case.journal();
            assert_eq!(journal.from, if file { "" } else { "1.0.0" });
            let method = perform(
                &case.state,
                &journal,
                Steps {
                    no_atomic,
                    stop_after: None,
                },
            )
            .unwrap();
            if no_atomic {
                assert_eq!(method, if file { Method::Link } else { Method::Renames });
            }
            case.finished();
            // The caller removes the journal once its records are written.
            assert!(read_journal(&case.state).unwrap().is_some());
        }
    }

    /// Stop after every step of every method, then resolve as the next
    /// launch would: each ends finished or undone, never half-way.
    #[test]
    fn every_crash_point_finishes_or_undoes() {
        for (file, no_atomic, steps) in [
            (false, false, 2),
            (false, true, 3),
            (true, false, 2),
            (true, true, 3),
        ] {
            for stop in 1..=steps {
                let case = Case::new("crash", file);
                let journal = case.journal();
                let error = perform(
                    &case.state,
                    &journal,
                    Steps {
                        no_atomic,
                        stop_after: Some(stop),
                    },
                )
                .unwrap_err();
                assert!(error.is::<Stopped>());
                let read = read_journal(&case.state).unwrap().unwrap();
                assert_eq!(read, journal, "the journal is durable before any step");
                // With three renames the install is missing after step one.
                if !file && no_atomic && stop == 1 {
                    assert!(!case.target.exists());
                    assert!(exchanging_path(&case.target).exists());
                }
                // A file is never missing.
                if file {
                    assert!(case.target.exists(), "file {no_atomic} {stop}");
                }
                let resolved = resolve(&read).unwrap();
                match resolved {
                    Resolved::Finished => case.finished(),
                    Resolved::Undone => case.undone(),
                }
                let expected = if no_atomic && stop == 1 {
                    Resolved::Undone
                } else {
                    Resolved::Finished
                };
                assert_eq!(
                    resolved, expected,
                    "file {file} fallback {no_atomic} stop {stop}"
                );
                // Resolving again changes nothing.
                assert_eq!(resolve(&read).unwrap(), resolved);
            }
        }
    }

    #[test]
    fn a_rollback_exchanges_with_the_kept_version_and_deletes_nothing() {
        for (file, no_atomic) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = Case::new("rollback", file);
            perform(&case.state, &case.journal(), Steps::default()).unwrap();
            remove_journal(&case.state).unwrap();
            let previous = previous_path(&case.target);
            let back =
                Journal::new(Op::Rollback, &case.target, &previous, &previous, file).unwrap();
            perform(
                &case.state,
                &back,
                Steps {
                    no_atomic,
                    stop_after: None,
                },
            )
            .unwrap();
            assert_eq!(version_at(&case.target).as_deref(), Some("1.0.0"));
            assert_eq!(version_at(&previous).as_deref(), Some("2.0.0"));
            assert!(!exchanging_path(&case.target).exists());
            for stop in 1..=3 {
                // And interrupted at each step, then resolved.
                let case = Case::new("rollback-crash", file);
                perform(&case.state, &case.journal(), Steps::default()).unwrap();
                let back = Journal::new(
                    Op::Rollback,
                    &case.target,
                    &previous_path(&case.target),
                    &previous_path(&case.target),
                    file,
                )
                .unwrap();
                let _ = perform(
                    &case.state,
                    &back,
                    Steps {
                        no_atomic,
                        stop_after: Some(stop),
                    },
                );
                let resolved = resolve(&back).unwrap();
                let (at_target, at_previous) = match resolved {
                    Resolved::Finished => ("1.0.0", "2.0.0"),
                    Resolved::Undone => ("2.0.0", "1.0.0"),
                };
                assert_eq!(version_at(&case.target).as_deref(), Some(at_target));
                assert_eq!(
                    version_at(&previous_path(&case.target)).as_deref(),
                    Some(at_previous)
                );
                assert!(!exchanging_path(&case.target).exists());
            }
        }
    }

    #[test]
    fn a_failed_step_is_undone_and_its_journal_removed() {
        let case = Case::new("fail", false);
        let journal = case.journal();
        // A leftover `.exchanging` stops the swap before anything moves.
        std::fs::create_dir(exchanging_path(&case.target)).unwrap();
        let error = perform(
            &case.state,
            &journal,
            Steps {
                no_atomic: true,
                stop_after: None,
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("left from an earlier update"));
        std::fs::remove_dir(exchanging_path(&case.target)).unwrap();
        case.undone();
        assert!(read_journal(&case.state).unwrap().is_none());
    }

    #[test]
    fn a_failed_step_whose_undo_fails_keeps_the_journal() {
        let case = Case::new("stuck", false);
        let journal = case.journal();
        // The staged copy vanished after the journal was made: the swap
        // cannot run and the undo cannot find it either.
        std::fs::remove_dir_all(staged_path(&case.target)).unwrap();
        let error = perform(
            &case.state,
            &journal,
            Steps {
                no_atomic: true,
                stop_after: None,
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("journal"), "{error:#}");
        assert!(read_journal(&case.state).unwrap().is_some());
        // The three-rename fallback had moved the install aside; resolve
        // puts it back.
        assert!(!case.target.exists() || version_at(&case.target).as_deref() == Some("1.0.0"));
    }

    #[test]
    fn identity_ignores_the_device_and_checks_the_stamp() {
        let case = Case::new("identity", false);
        let id = identity(&case.target).unwrap();
        assert_eq!(id.version.as_deref(), Some("1.0.0"));
        assert!(is(&case.target, &id));
        // Same inode, different stamp: not the same version.
        std::fs::write(
            case.target.join("build-stamp.json"),
            r#"{"version":"9.9.9"}"#,
        )
        .unwrap();
        assert!(!is(&case.target, &id));
        let json = serde_json::to_value(&id).unwrap();
        assert!(json.get("dev").is_none());
    }

    #[test]
    fn an_undeletable_previous_is_set_aside_as_stale() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root can delete anything");
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("stale");
        let target = root.join("workspacer-native");
        folder(&target, "2.0.0");
        let previous = previous_path(&target);
        folder(&previous, "1.0.0");
        let locked = previous.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("file"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        clear_previous(&target).unwrap();
        assert!(!previous.exists());
        let stale = sibling(&target, "stale-1");
        assert!(stale.join("locked/file").exists());
        // A second one takes the next number.
        folder(&previous, "1.5.0");
        let locked2 = previous.join("locked");
        std::fs::create_dir(&locked2).unwrap();
        std::fs::write(locked2.join("file"), "x").unwrap();
        std::fs::set_permissions(&locked2, std::fs::Permissions::from_mode(0o555)).unwrap();
        clear_previous(&target).unwrap();
        assert!(sibling(&target, "stale-2").exists());
        // Housekeeping retries once it can.
        for n in [1, 2] {
            std::fs::set_permissions(
                sibling(&target, &format!("stale-{n}")).join("locked"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        remove_stale(&target);
        assert!(!sibling(&target, "stale-1").exists());
        assert!(!sibling(&target, "stale-2").exists());
        assert!(target.exists(), "the install is untouched");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
