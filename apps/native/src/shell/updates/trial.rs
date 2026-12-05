//! The trial a new version runs on, rolling back, and recovery at launch.
//!
//! An update parks the version it replaced at `.<name>.previous` and writes
//! a trial record (`update-trial.json`). The new version is healthy once its
//! window has stayed up 15 seconds, or on a normal quit after the window
//! came up. A start that never got there is unhealthy; after two, the next
//! launch exchanges the two copies back. A rollback only exchanges: the
//! version rolled back from becomes `.previous`, is never offered again
//! (`skipped-version.json`) and is deleted after 14 days. The kept version
//! is deleted 14 days after the new one became healthy, or when the next
//! update replaces it.
//!
//! A rollback cannot undo a data upgrade. The trial records the session
//! database format the kept version reads (`previous_formats`) and every
//! database the versions on trial opened; when one of them is newer than
//! that, the rollback is refused (`blocked`), About says why, and both
//! copies are kept.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::kind::{self, InstallKind};
use super::swap::{self, Journal, Op, Resolved, Steps};

pub const TRIAL_FILE: &str = "update-trial.json";
pub const SKIPPED_FILE: &str = "skipped-version.json";
const LOCK_FILE: &str = "update.lock";
/// How long the window must stay up for a start to count as healthy.
pub const HEALTHY_AFTER: std::time::Duration = super::HEALTHY_AFTER;
/// How long a kept copy outlives a settled trial.
pub const KEEP_DAYS: i64 = 14;
/// Unhealthy starts before the next launch rolls back.
pub const UNHEALTHY_LIMIT: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrialState {
    Pending,
    Healthy,
    RolledBack,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub pid: u32,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    /// `InstallKind::label` of the install.
    pub kind: String,
    pub target: PathBuf,
    pub previous: PathBuf,
    /// The kept version, and the one on trial.
    pub from: String,
    pub to: String,
    pub state: TrialState,
    #[serde(default)]
    pub unhealthy: u32,
    /// A start that has not been marked healthy yet.
    #[serde(default)]
    pub starting: Option<Start>,
    /// The newest session database format the kept version reads
    /// (claudemon's `store::schema::USER_VERSION`); `None` when it had no
    /// local engine.
    pub previous_formats: Option<i64>,
    /// Every session database the versions involved actually opened.
    #[serde(default)]
    pub databases: Vec<PathBuf>,
    pub installed_at: String,
    /// When the trial became healthy, was rolled back or was blocked.
    #[serde(default)]
    pub settled_at: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    /// The rollback or block has been reported once.
    #[serde(default)]
    pub announced: bool,
}

/// Why a rollback runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Two starts of the new version never became healthy.
    Unhealthy,
    /// The new version failed to start three times in a row (the watcher).
    Crashing,
    /// Settings → About → Roll back.
    Manual,
}

impl Why {
    fn detail(self, trial: &Trial) -> String {
        match self {
            Self::Unhealthy => format!("{} did not start properly twice", trial.to),
            Self::Crashing => format!("{} failed to start three times in a row", trial.to),
            Self::Manual => "you chose Roll back in Settings".into(),
        }
    }
}

/// A rollback refused because a database is newer than the kept version
/// reads.
#[derive(Debug)]
pub struct Blocked(pub String);
impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Blocked {}

/// What About offers: roll back to `version`, kept at `previous`, unless
/// `blocked` says why not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RollbackOffer {
    pub version: String,
    pub previous: PathBuf,
    pub blocked: Option<String>,
}

/// One holder at a time across processes (the app, a second launch, the
/// relaunch watcher). Released when dropped.
pub struct Lock(#[allow(dead_code)] std::fs::File);

pub fn lock(dir: &Path) -> Result<Lock> {
    use std::os::unix::io::AsRawFd;
    std::fs::create_dir_all(dir).context("Could not create the update state folder")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .context("Could not open the update lock")?;
    // SAFETY: a valid open descriptor; flock only locks it.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error()).context("Could not take the update lock");
    }
    Ok(Lock(file))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn older_than(time: Option<&str>, days: i64) -> bool {
    time.and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .is_some_and(|t| {
            chrono::Utc::now().signed_duration_since(t) > chrono::TimeDelta::days(days)
        })
}

pub fn load(dir: &Path) -> Option<Trial> {
    serde_json::from_slice(&std::fs::read(dir.join(TRIAL_FILE)).ok()?).ok()
}

fn save(dir: &Path, trial: &Trial) -> Result<()> {
    swap::write_durable(&dir.join(TRIAL_FILE), &serde_json::to_vec_pretty(trial)?)
        .context("Could not record the update trial")
}

/// The version a rollback left behind, which is not offered again.
pub fn skipped(dir: &Path) -> Option<String> {
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(SKIPPED_FILE)).ok()?).ok()?;
    value["version"].as_str().map(str::to_owned)
}

fn skip(dir: &Path, version: &str) -> Result<()> {
    swap::write_durable(
        &dir.join(SKIPPED_FILE),
        &serde_json::to_vec_pretty(&json!({"version": version, "time": now()}))?,
    )
    .context("Could not record the skipped version")
}

/// The last update's outcome, in the shape `take_outcome` reports.
pub fn write_outcome(dir: &Path, state: &str, expected: &str, detail: &str) {
    let record = json!({
        "nonce": "",
        "state": state,
        "detail": detail,
        "expected": expected,
        "log": dir.join(super::relaunch::LOG_FILE),
        "time": now(),
    });
    let _ = swap::write_durable(
        &dir.join(super::STATE_FILE),
        &serde_json::to_vec(&record).unwrap_or_default(),
    );
}

/// The session database format this build reads.
pub fn supported_format() -> Option<i64> {
    #[cfg(feature = "rust-hub")]
    {
        Some(claudemon::store::schema::USER_VERSION as i64)
    }
    #[cfg(not(feature = "rust-hub"))]
    None
}

/// A SQLite database's `user_version`: asked of SQLite, or when it cannot
/// be opened, read from the file header (offset 60, big-endian).
pub fn database_format(path: &Path) -> Option<i64> {
    #[cfg(feature = "rust-hub")]
    {
        use rusqlite::OpenFlags;
        if path.is_file()
            && let Ok(connection) = rusqlite::Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            && let Ok(version) =
                connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        {
            return Some(version);
        }
    }
    let mut header = [0u8; 100];
    let mut file = std::fs::File::open(path).ok()?;
    std::io::Read::read_exact(&mut file, &mut header).ok()?;
    header.starts_with(b"SQLite format 3\0").then(|| {
        i64::from(i32::from_be_bytes([
            header[60], header[61], header[62], header[63],
        ]))
    })
}

/// Why rolling back to `trial.from` would leave a database it cannot read:
/// any database a copy of `trial.to` recorded, and `current`, the one this
/// process opened (which a launch records too, but it is checked directly
/// in case the record could not be written).
pub fn schema_block(trial: &Trial, current: Option<&Path>) -> Option<String> {
    let supported = trial.previous_formats?;
    let current = current.filter(|c| !trial.databases.iter().any(|d| d == c));
    trial.databases.iter().map(PathBuf::as_path).chain(current).find_map(|database| {
        let format = database_format(database)?;
        (format > supported).then(|| {
            format!(
                "{} upgraded the session database {} to format {format}, and {} reads up to format {supported}. Rolling back would leave your sessions unreadable, so both versions are kept.",
                trial.to,
                database.display(),
                trial.from
            )
        })
    })
}

/// The database the running app opened (`--rust-local-dir` or the
/// default), set once by `main`.
static DATABASE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static WINDOW_UP: AtomicBool = AtomicBool::new(false);

pub fn set_database(path: PathBuf) {
    let _ = DATABASE.set(path);
}

pub fn database() -> Option<PathBuf> {
    DATABASE.get().cloned()
}

/// The main window has opened.
pub fn window_came_up() {
    WINDOW_UP.store(true, Ordering::SeqCst);
}

pub fn window_is_up() -> bool {
    WINDOW_UP.load(Ordering::SeqCst)
}

/// Swap the staged update in. Runs in the quit hook, after the engine has
/// stopped. `from` is the running version; `databases` what it opened.
pub fn install(
    dir: &Path,
    kind: &InstallKind,
    from: &str,
    to: &str,
    databases: Vec<PathBuf>,
    steps: Steps,
) -> Result<Trial> {
    let _lock = lock(dir)?;
    swap::ensure_no_journal(dir)?;
    let target = kind.target().context("This install cannot update itself")?;
    let staged = swap::staged_path(target);
    let previous = swap::previous_path(target);
    if !kind.is_file() {
        let stamped = kind::stamped_version(&staged);
        ensure!(
            stamped.as_deref() == Some(to),
            "The staged update is version {}, not {to}",
            stamped.as_deref().unwrap_or("unknown")
        );
    }
    // The copy kept for the last update goes now.
    swap::clear_previous(target)?;
    let trial = Trial {
        kind: kind.label().into(),
        target: target.into(),
        previous: previous.clone(),
        from: from.into(),
        to: to.into(),
        state: TrialState::Pending,
        unhealthy: 0,
        starting: None,
        previous_formats: supported_format(),
        databases,
        installed_at: now(),
        settled_at: None,
        detail: None,
        announced: false,
    };
    let mut journal = Journal::new(Op::Update, target, &staged, &previous, kind.is_file())?;
    journal.from = from.into();
    journal.to = to.into();
    journal.record = Some(serde_json::to_value(&trial)?);
    swap::perform(dir, &journal, steps)?;
    finish(dir, &journal)?;
    Ok(trial)
}

/// Record what a finished swap means, then drop its journal.
fn finish(dir: &Path, journal: &Journal) -> Result<()> {
    match journal.op {
        Op::Update => {
            let trial: Trial = serde_json::from_value(
                journal
                    .record
                    .clone()
                    .context("The update journal has no trial")?,
            )?;
            save(dir, &trial)?;
            write_outcome(dir, "succeeded", &journal.to, "");
        }
        Op::Rollback => {
            if let Some(mut trial) = load(dir) {
                trial.state = TrialState::RolledBack;
                trial.settled_at = Some(now());
                trial.starting = None;
                trial.announced = false;
                trial.detail = journal
                    .record
                    .as_ref()
                    .and_then(|r| r["reason"].as_str())
                    .map(str::to_owned);
                save(dir, &trial)?;
            }
            skip(dir, &journal.from)?;
        }
    }
    swap::remove_journal(dir)
}

/// Exchange the install with the kept version.
pub fn rollback(dir: &Path, why: Why, steps: Steps) -> Result<Trial> {
    let _lock = lock(dir)?;
    rollback_locked(dir, why, steps)
}

fn rollback_locked(dir: &Path, why: Why, steps: Steps) -> Result<Trial> {
    swap::ensure_no_journal(dir)?;
    let mut trial = load(dir).context("There is no update to roll back")?;
    ensure!(
        matches!(trial.state, TrialState::Pending | TrialState::Healthy),
        "The update to {} has already been settled",
        trial.to
    );
    ensure!(
        trial.previous == swap::previous_path(&trial.target),
        "The update record names an unexpected kept copy"
    );
    ensure!(
        std::fs::symlink_metadata(&trial.previous).is_ok(),
        "The kept version ({}) is no longer at {}",
        trial.from,
        trial.previous.display()
    );
    if let Some(reason) = schema_block(&trial, database().as_deref()) {
        trial.state = TrialState::Blocked;
        trial.detail = Some(reason.clone());
        trial.settled_at = Some(now());
        trial.starting = None;
        trial.announced = false;
        save(dir, &trial)?;
        bail!(Blocked(reason));
    }
    let previous = trial.previous.clone();
    let mut journal = Journal::new(
        Op::Rollback,
        &trial.target,
        &previous,
        &previous,
        trial.kind == "appimage",
    )?;
    journal.from = trial.to.clone();
    journal.to = trial.from.clone();
    journal.record = Some(json!({"reason": why.detail(&trial)}));
    swap::perform(dir, &journal, steps)?;
    finish(dir, &journal)?;
    load(dir).context("The update record disappeared")
}

/// At launch, before anything reads the install: finish or undo a swap a
/// crash interrupted. `Ok(Some)` is a sentence for About.
pub fn recover(dir: &Path) -> Result<Option<String>> {
    if std::fs::symlink_metadata(swap::journal_path(dir)).is_err() {
        return Ok(None);
    }
    let _lock = lock(dir)?;
    let Some(journal) = swap::read_journal(dir)? else {
        return Ok(None);
    };
    let what = match journal.op {
        Op::Update => "update",
        Op::Rollback => "rollback",
    };
    let resolved = match swap::resolve(&journal) {
        Ok(resolved) => resolved,
        Err(error) => bail!(
            "An interrupted {what} to {} could not be finished or undone ({error:#}). {}",
            journal.to,
            swap::stuck_help(dir, &journal)
        ),
    };
    match resolved {
        Resolved::Finished => {
            finish(dir, &journal)?;
            Ok(Some(format!(
                "An interrupted {what} to {} was finished.",
                journal.to
            )))
        }
        Resolved::Undone => {
            swap::remove_journal(dir)?;
            if journal.op == Op::Update {
                write_outcome(
                    dir,
                    "failed",
                    &journal.to,
                    &format!(
                        "The update was interrupted and undone; {} is still installed.",
                        journal.from
                    ),
                );
            }
            Ok(Some(format!(
                "An interrupted {what} to {} was undone.",
                journal.to
            )))
        }
    }
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// What `on_launch` decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    Continue,
    /// The new version was rolled back; start this instead.
    RolledBack {
        exe: PathBuf,
    },
}

/// Count this start of a version on trial; roll back after two unhealthy
/// ones. Runs once this process owns its data folder.
pub fn on_launch(
    dir: &Path,
    installed: &str,
    database: Option<&Path>,
    pid: u32,
    steps: Steps,
) -> Launch {
    if load(dir).is_none() {
        return Launch::Continue;
    }
    let Ok(_lock) = lock(dir) else {
        return Launch::Continue;
    };
    let Some(mut trial) = load(dir) else {
        return Launch::Continue;
    };
    // Every database a copy of the new version opens is one a rollback must
    // check, whatever state the trial is in and whichever copy is counted.
    let mut recorded = false;
    if let Some(database) = database
        && installed == trial.to
        && trial.state != TrialState::RolledBack
        && !trial.databases.iter().any(|d| d == database)
    {
        trial.databases.push(database.to_path_buf());
        recorded = true;
    }
    if trial.state != TrialState::Pending {
        if recorded {
            let _ = save(dir, &trial);
        }
        return Launch::Continue;
    }
    if installed != trial.to {
        // Replaced outside the updater: the trial no longer applies, and
        // the kept copy expires like a healthy one.
        trial.state = TrialState::Healthy;
        trial.settled_at = Some(now());
        trial.starting = None;
        trial.detail = Some(format!("{installed} was installed outside the updater"));
        let _ = save(dir, &trial);
        return Launch::Continue;
    }
    if let Some(start) = trial.starting.take() {
        if start.pid != pid && alive(start.pid) {
            // Another copy is on trial right now; it counts for itself.
            trial.starting = Some(start);
            if recorded {
                let _ = save(dir, &trial);
            }
            return Launch::Continue;
        }
        if start.pid != pid {
            trial.unhealthy += 1;
        }
    }
    if trial.unhealthy >= UNHEALTHY_LIMIT {
        if save(dir, &trial).is_err() {
            return Launch::Continue;
        }
        match rollback_locked(dir, Why::Unhealthy, steps) {
            Ok(rolled) => {
                return Launch::RolledBack {
                    exe: kind::launcher(&rolled.kind, &rolled.target),
                };
            }
            Err(error) if error.is::<Blocked>() => return Launch::Continue,
            Err(error) => {
                // Do not retry on every launch: say why and keep both.
                if let Some(mut trial) = load(dir) {
                    trial.state = TrialState::Blocked;
                    trial.detail =
                        Some(format!("Rolling back to {} failed: {error:#}", trial.from));
                    trial.settled_at = Some(now());
                    trial.announced = false;
                    let _ = save(dir, &trial);
                }
                return Launch::Continue;
            }
        }
    }
    trial.starting = Some(Start { pid, at: now() });
    let _ = save(dir, &trial);
    Launch::Continue
}

/// This start of the version on trial is healthy.
pub fn mark_healthy(dir: &Path, installed: &str, pid: u32) {
    if load(dir).is_none_or(|t| t.state != TrialState::Pending) {
        return;
    }
    let Ok(_lock) = lock(dir) else {
        return;
    };
    let Some(mut trial) = load(dir) else {
        return;
    };
    if trial.state == TrialState::Pending
        && trial.to == installed
        && trial.starting.as_ref().is_some_and(|s| s.pid == pid)
    {
        trial.state = TrialState::Healthy;
        trial.settled_at = Some(now());
        trial.starting = None;
        let _ = save(dir, &trial);
    }
}

/// What About offers for the running version.
pub fn rollback_offer(dir: &Path, installed: &str) -> Option<RollbackOffer> {
    rollback_offer_with(dir, installed, None)
}

/// `rollback_offer`, checking `current` as the database this process
/// opened (tests; the app passes `None` and `database()` is used).
pub fn rollback_offer_with(
    dir: &Path,
    installed: &str,
    current: Option<&Path>,
) -> Option<RollbackOffer> {
    let trial = load(dir)?;
    if trial.to != installed || std::fs::symlink_metadata(&trial.previous).is_err() {
        return None;
    }
    let blocked = match trial.state {
        TrialState::Pending | TrialState::Healthy => {
            schema_block(&trial, current.or(database().as_deref()))
        }
        TrialState::Blocked => Some(trial.detail.clone().unwrap_or_default()),
        TrialState::RolledBack => return None,
    };
    Some(RollbackOffer {
        version: trial.from,
        previous: trial.previous,
        blocked,
    })
}

/// A rollback or a refused one, reported once.
pub fn take_notice(dir: &Path) -> Option<String> {
    let mut trial = load(dir)?;
    if trial.announced {
        return None;
    }
    let detail = trial.detail.clone().unwrap_or_default();
    let notice = match trial.state {
        TrialState::RolledBack => format!(
            "Rolled back from {} to {} because {detail}. {} will not be offered again; a newer release will be.",
            trial.to, trial.from, trial.to
        ),
        TrialState::Blocked => format!("Could not roll back to {}: {detail}", trial.from),
        _ => return None,
    };
    let _lock = lock(dir).ok()?;
    trial.announced = true;
    let _ = save(dir, &trial);
    Some(notice)
}

/// Clear what earlier updates left: downloads (unless one is being
/// prepared), a stale staged copy, `.stale-<n>` copies, and a kept copy 14
/// days after its trial settled. Does nothing while a swap journal exists.
pub fn housekeeping(dir: &Path, kind: &InstallKind, staging_in_use: bool) {
    if std::fs::symlink_metadata(swap::journal_path(dir)).is_ok() {
        return;
    }
    let Ok(_lock) = lock(dir) else {
        return;
    };
    if swap::read_journal(dir).ok().flatten().is_some() {
        return;
    }
    let downloads = dir.join(super::DOWNLOADS);
    let preparing = staging_in_use || super::preparing_elsewhere(&downloads);
    if !preparing && let Ok(entries) = std::fs::read_dir(&downloads) {
        for entry in entries.flatten() {
            let path = entry.path();
            let _ = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
    if let Some(target) = kind.target() {
        if !preparing {
            let _ = swap::clear(&swap::staged_path(target), target);
        }
        swap::remove_stale(target);
    }
    if let Some(trial) = load(dir) {
        let settled = matches!(trial.state, TrialState::Healthy | TrialState::RolledBack);
        if settled
            && older_than(trial.settled_at.as_deref(), KEEP_DAYS)
            && trial.previous == swap::previous_path(&trial.target)
        {
            if swap::clear(&trial.previous, &trial.target).is_ok() {
                let _ = std::fs::remove_file(dir.join(TRIAL_FILE));
            }
            swap::remove_stale(&trial.target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-trial-{name}-{}-{}",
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

    /// An archive install at 1.0.0 with 2.0.0 staged beside it.
    struct Case {
        root: PathBuf,
        state: PathBuf,
        kind: InstallKind,
    }

    impl Case {
        fn new(name: &str) -> Self {
            let root = scratch(name);
            let target = root.join("prefix/lib/workspacer-native");
            folder(&target, "1.0.0");
            folder(&swap::staged_path(&target), "2.0.0");
            Self {
                state: root.join("state"),
                kind: InstallKind::Archive { target },
                root,
            }
        }
        fn target(&self) -> &Path {
            self.kind.target().unwrap()
        }
        fn installed(&self) -> String {
            kind::stamped_version(self.target()).unwrap()
        }
        fn update(&self, databases: Vec<PathBuf>) -> Trial {
            install(
                &self.state,
                &self.kind,
                "1.0.0",
                "2.0.0",
                databases,
                Steps::default(),
            )
            .unwrap()
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn two_unhealthy_starts_roll_back_at_the_next_launch_and_skip_the_version() {
        let case = Case::new("unhealthy");
        let trial = case.update(vec![]);
        assert_eq!(trial.previous_formats, supported_format());
        assert_eq!(case.installed(), "2.0.0");
        assert!(swap::read_journal(&case.state).unwrap().is_none());
        // A dead pid stands for a start that crashed before it was healthy.
        let dead = 0x7fff_fff0;
        assert_eq!(
            on_launch(&case.state, "2.0.0", None, dead, Steps::default()),
            Launch::Continue
        );
        assert_eq!(
            on_launch(&case.state, "2.0.0", None, dead - 1, Steps::default()),
            Launch::Continue
        );
        assert_eq!(load(&case.state).unwrap().unhealthy, 1);
        let launch = on_launch(
            &case.state,
            "2.0.0",
            None,
            std::process::id(),
            Steps::default(),
        );
        assert_eq!(
            launch,
            Launch::RolledBack {
                exe: case.target().join("wks-native")
            }
        );
        assert_eq!(case.installed(), "1.0.0");
        let previous = swap::previous_path(case.target());
        assert_eq!(
            kind::stamped_version(&previous).as_deref(),
            Some("2.0.0"),
            "kept, not deleted"
        );
        let trial = load(&case.state).unwrap();
        assert_eq!(trial.state, TrialState::RolledBack);
        assert_eq!(skipped(&case.state).as_deref(), Some("2.0.0"));
        let notice = take_notice(&case.state).unwrap();
        assert!(
            notice.contains("Rolled back from 2.0.0 to 1.0.0"),
            "{notice}"
        );
        assert!(take_notice(&case.state).is_none(), "reported once");
        assert!(rollback_offer(&case.state, "1.0.0").is_none());
    }

    #[test]
    fn a_healthy_start_ends_the_trial_and_a_live_copy_is_not_counted() {
        let case = Case::new("healthy");
        case.update(vec![]);
        let me = std::process::id();
        // The parent of this test process is alive: a concurrent copy.
        // SAFETY: getppid has no preconditions.
        let other = unsafe { libc::getppid() } as u32;
        on_launch(&case.state, "2.0.0", None, other, Steps::default());
        on_launch(&case.state, "2.0.0", None, me, Steps::default());
        assert_eq!(load(&case.state).unwrap().unhealthy, 0);
        mark_healthy(&case.state, "2.0.0", other);
        let trial = load(&case.state).unwrap();
        assert_eq!(trial.state, TrialState::Healthy);
        // Healthy: no more counting, and About offers the kept version.
        on_launch(&case.state, "2.0.0", None, 0x7fff_fff0, Steps::default());
        assert_eq!(load(&case.state).unwrap().unhealthy, 0);
        let offer = rollback_offer(&case.state, "2.0.0").unwrap();
        assert_eq!(offer.version, "1.0.0");
        assert_eq!(offer.blocked, None);
        // A manual rollback exchanges and keeps both.
        rollback(&case.state, Why::Manual, Steps::default()).unwrap();
        assert_eq!(case.installed(), "1.0.0");
        assert_eq!(skipped(&case.state).as_deref(), Some("2.0.0"));
    }

    #[test]
    fn the_kept_copy_is_pruned_fourteen_days_after_the_trial_settles() {
        let case = Case::new("prune");
        case.update(vec![]);
        let mut trial = load(&case.state).unwrap();
        trial.state = TrialState::Healthy;
        trial.settled_at = Some((chrono::Utc::now() - chrono::TimeDelta::days(13)).to_rfc3339());
        save(&case.state, &trial).unwrap();
        housekeeping(&case.state, &case.kind, false);
        let previous = swap::previous_path(case.target());
        assert!(previous.exists(), "13 days: still kept");
        trial.settled_at = Some((chrono::Utc::now() - chrono::TimeDelta::days(15)).to_rfc3339());
        save(&case.state, &trial).unwrap();
        // Nothing happens while a journal exists.
        std::fs::write(swap::journal_path(&case.state), "{}").unwrap();
        housekeeping(&case.state, &case.kind, false);
        assert!(previous.exists());
        std::fs::remove_file(swap::journal_path(&case.state)).unwrap();
        housekeeping(&case.state, &case.kind, false);
        assert!(!previous.exists());
        assert!(load(&case.state).is_none());
        assert!(case.target().exists());
    }

    #[test]
    fn the_next_update_replaces_the_kept_copy() {
        let case = Case::new("next");
        case.update(vec![]);
        folder(&swap::staged_path(case.target()), "3.0.0");
        install(
            &case.state,
            &case.kind,
            "2.0.0",
            "3.0.0",
            vec![],
            Steps::default(),
        )
        .unwrap();
        assert_eq!(case.installed(), "3.0.0");
        assert_eq!(
            kind::stamped_version(&swap::previous_path(case.target())).as_deref(),
            Some("2.0.0")
        );
        assert!(!swap::sibling(case.target(), "stale-1").exists());
    }

    fn database(path: &Path, version: i64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        #[cfg(feature = "rust-hub")]
        {
            let connection = rusqlite::Connection::open(path).unwrap();
            connection
                .execute_batch("CREATE TABLE IF NOT EXISTS t(x)")
                .unwrap();
            connection
                .pragma_update(None, "user_version", version)
                .unwrap();
        }
        #[cfg(not(feature = "rust-hub"))]
        {
            let mut header = vec![0u8; 4096];
            header[..16].copy_from_slice(b"SQLite format 3\0");
            header[60..64].copy_from_slice(&(version as i32).to_be_bytes());
            std::fs::write(path, header).unwrap();
        }
    }

    /// The case with 2.0.0 installed and the kept 1.0.0 reading `supported`.
    fn trial_reading(case: &Case, supported: i64) {
        case.update(vec![]);
        let mut trial = load(&case.state).unwrap();
        trial.previous_formats = Some(supported);
        save(&case.state, &trial).unwrap();
    }

    /// After the trial is healthy, 2.0.0 opens another data folder
    /// (`--rust-local-dir`) and migrates it: the rollback must see it.
    #[test]
    fn a_database_opened_after_the_trial_settled_blocks_the_rollback() {
        let case = Case::new("healthy-db");
        let supported = supported_format().unwrap_or(8);
        trial_reading(&case, supported);
        let pid = std::process::id();
        on_launch(&case.state, "2.0.0", None, pid, Steps::default());
        mark_healthy(&case.state, "2.0.0", pid);
        assert_eq!(load(&case.state).unwrap().state, TrialState::Healthy);
        let custom = case.root.join("elsewhere/state.db");
        database(&custom, supported);
        on_launch(&case.state, "2.0.0", Some(&custom), 4242, Steps::default());
        assert_eq!(load(&case.state).unwrap().databases, vec![custom.clone()]);
        database(&custom, supported + 1); // 2.0.0 migrated it
        let offer = rollback_offer(&case.state, "2.0.0").unwrap();
        assert!(offer.blocked.is_some(), "{offer:?}");
        let error = rollback(&case.state, Why::Manual, Steps::default()).unwrap_err();
        assert!(error.is::<Blocked>(), "{error:#}");
        assert_eq!(case.installed(), "2.0.0", "nothing moved");
    }

    /// Two copies on trial with different data folders: the one that is
    /// not counted still records its database.
    #[test]
    fn a_second_copy_on_trial_records_its_database() {
        let case = Case::new("concurrent-db");
        trial_reading(&case, supported_format().unwrap_or(8));
        // SAFETY: getppid has no preconditions; the test runner is alive.
        let parent = unsafe { libc::getppid() } as u32;
        on_launch(&case.state, "2.0.0", None, parent, Steps::default());
        let custom = case.root.join("elsewhere/state.db");
        on_launch(
            &case.state,
            "2.0.0",
            Some(&custom),
            std::process::id(),
            Steps::default(),
        );
        let trial = load(&case.state).unwrap();
        assert_eq!(trial.databases, vec![custom]);
        assert_eq!(
            trial.starting.map(|s| s.pid),
            Some(parent),
            "the copy that started first is still the one counted"
        );
        assert_eq!(trial.unhealthy, 0);
    }

    /// The database this process opened is checked even when no launch
    /// recorded it.
    #[test]
    fn the_running_database_is_checked_even_unrecorded() {
        let case = Case::new("current-db");
        let supported = supported_format().unwrap_or(8);
        trial_reading(&case, supported);
        let current = case.root.join("current/state.db");
        database(&current, supported + 1);
        assert!(load(&case.state).unwrap().databases.is_empty());
        assert!(
            rollback_offer(&case.state, "2.0.0")
                .unwrap()
                .blocked
                .is_none()
        );
        let offer = rollback_offer_with(&case.state, "2.0.0", Some(&current)).unwrap();
        let reason = offer.blocked.unwrap();
        assert!(reason.contains(&current.display().to_string()), "{reason}");
    }

    /// A journal nobody could settle: every refusal and the launch notice
    /// say what to check and which file to delete; nothing deletes it.
    #[test]
    fn an_unsettled_journal_says_how_to_recover_by_hand() {
        let case = Case::new("stuck");
        let staged = swap::staged_path(case.target());
        let journal = Journal::new(
            Op::Update,
            case.target(),
            &staged,
            &swap::previous_path(case.target()),
            false,
        )
        .unwrap();
        swap::write_journal(&case.state, &journal).unwrap();
        // Something else replaced the staged copy: neither side matches.
        std::fs::remove_dir_all(&staged).unwrap();
        folder(&staged, "9.9.9");
        let journal_file = swap::journal_path(&case.state).display().to_string();
        let exchanging = swap::exchanging_path(case.target()).display().to_string();
        let notice = format!("{:#}", recover(&case.state).unwrap_err());
        assert!(notice.contains(&journal_file), "{notice}");
        assert!(notice.contains(&exchanging), "{notice}");
        assert!(
            swap::journal_path(&case.state).exists(),
            "kept for the user"
        );
        let refused = format!(
            "{:#}",
            install(
                &case.state,
                &case.kind,
                "1.0.0",
                "2.0.0",
                vec![],
                Steps::default()
            )
            .unwrap_err()
        );
        assert!(refused.contains(&journal_file), "{refused}");
        assert!(swap::journal_path(&case.state).exists());
    }

    #[test]
    fn a_database_newer_than_the_kept_version_blocks_the_rollback() {
        let case = Case::new("schema");
        // A non-default data folder (--rust-local-dir), as main records it.
        let custom = case.root.join("elsewhere/state.db");
        let supported = supported_format().unwrap_or(8);
        database(&custom, supported);
        assert_eq!(database_format(&custom), Some(supported));
        case.update(vec![]);
        let mut trial = load(&case.state).unwrap();
        trial.previous_formats = Some(supported);
        save(&case.state, &trial).unwrap();
        // The new version opens it and migrates it forward.
        on_launch(
            &case.state,
            "2.0.0",
            Some(&custom),
            std::process::id(),
            Steps::default(),
        );
        assert_eq!(load(&case.state).unwrap().databases, vec![custom.clone()]);
        assert_eq!(rollback_offer(&case.state, "2.0.0").unwrap().blocked, None);
        database(&custom, supported + 1);
        let offer = rollback_offer(&case.state, "2.0.0").unwrap();
        let reason = offer.blocked.unwrap();
        assert!(reason.contains(&custom.display().to_string()), "{reason}");
        assert!(reason.contains("both versions are kept"));
        let error = rollback(&case.state, Why::Manual, Steps::default()).unwrap_err();
        assert!(error.is::<Blocked>());
        assert_eq!(case.installed(), "2.0.0", "nothing moved");
        assert!(swap::previous_path(case.target()).exists(), "both kept");
        let trial = load(&case.state).unwrap();
        assert_eq!(trial.state, TrialState::Blocked);
        assert!(skipped(&case.state).is_none());
        assert!(
            take_notice(&case.state)
                .unwrap()
                .contains("Could not roll back to 1.0.0")
        );
        // Still explained, never offered as a button.
        assert!(
            rollback_offer(&case.state, "2.0.0")
                .unwrap()
                .blocked
                .is_some()
        );
        // Blocked trials are never pruned by the 14-day clock.
        let mut trial = load(&case.state).unwrap();
        trial.settled_at = Some((chrono::Utc::now() - chrono::TimeDelta::days(30)).to_rfc3339());
        save(&case.state, &trial).unwrap();
        housekeeping(&case.state, &case.kind, false);
        assert!(swap::previous_path(case.target()).exists());
    }

    #[test]
    fn automatic_rollbacks_check_the_database_too() {
        let case = Case::new("schema-auto");
        let db = case.root.join("data/state.db");
        database(&db, 100);
        case.update(vec![db.clone()]);
        let mut trial = load(&case.state).unwrap();
        trial.previous_formats = Some(99);
        trial.unhealthy = 1;
        trial.starting = Some(Start {
            pid: 0x7fff_fff0,
            at: now(),
        });
        save(&case.state, &trial).unwrap();
        assert_eq!(
            on_launch(
                &case.state,
                "2.0.0",
                None,
                std::process::id(),
                Steps::default()
            ),
            Launch::Continue
        );
        assert_eq!(case.installed(), "2.0.0");
        assert_eq!(load(&case.state).unwrap().state, TrialState::Blocked);
    }

    #[test]
    fn the_header_is_read_when_sqlite_cannot_open_the_file() {
        let root = scratch("header");
        let path = root.join("state.db");
        let mut header = vec![0u8; 100];
        header[..16].copy_from_slice(b"SQLite format 3\0");
        header[60..64].copy_from_slice(&42i32.to_be_bytes());
        std::fs::write(&path, &header).unwrap();
        assert_eq!(database_format(&path), Some(42));
        std::fs::write(
            &path,
            b"not a database at all, not even close to one........................................",
        )
        .unwrap();
        assert_eq!(database_format(&path), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn recovery_finishes_an_update_interrupted_after_the_swap() {
        for (stop, no_atomic, expect) in [
            (1, false, "2.0.0"),
            (2, false, "2.0.0"),
            (1, true, "1.0.0"),
            (2, true, "2.0.0"),
            (3, true, "2.0.0"),
        ] {
            let case = Case::new("recover");
            let error = install(
                &case.state,
                &case.kind,
                "1.0.0",
                "2.0.0",
                vec![],
                Steps {
                    no_atomic,
                    stop_after: Some(stop),
                },
            )
            .unwrap_err();
            assert!(error.is::<swap::Stopped>());
            assert!(
                load(&case.state).is_none(),
                "no trial before the swap is recorded"
            );
            // Housekeeping keeps its hands off while the journal exists.
            housekeeping(&case.state, &case.kind, false);
            assert!(swap::read_journal(&case.state).unwrap().is_some());
            let notice = recover(&case.state).unwrap().unwrap();
            assert_eq!(case.installed(), expect, "stop {stop} fallback {no_atomic}");
            assert!(swap::read_journal(&case.state).unwrap().is_none());
            if expect == "2.0.0" {
                assert!(notice.contains("finished"), "{notice}");
                assert_eq!(load(&case.state).unwrap().state, TrialState::Pending);
                assert_eq!(
                    super::super::take_outcome(&case.state).unwrap()["state"],
                    "succeeded"
                );
            } else {
                assert!(notice.contains("undone"), "{notice}");
                assert!(load(&case.state).is_none());
                assert_eq!(
                    super::super::take_outcome(&case.state).unwrap()["state"],
                    "failed"
                );
            }
            assert_eq!(recover(&case.state).unwrap(), None);
        }
    }

    #[test]
    fn recovery_finishes_an_interrupted_rollback() {
        for stop in 1..=3 {
            let case = Case::new("recover-rollback");
            case.update(vec![]);
            let error = rollback(
                &case.state,
                Why::Manual,
                Steps {
                    no_atomic: true,
                    stop_after: Some(stop),
                },
            )
            .unwrap_err();
            assert!(error.is::<swap::Stopped>());
            recover(&case.state).unwrap().unwrap();
            let rolled_back = load(&case.state).unwrap().state == TrialState::RolledBack;
            assert_eq!(
                case.installed(),
                if rolled_back { "1.0.0" } else { "2.0.0" }
            );
            assert_eq!(rolled_back, stop > 1, "stop {stop}");
            assert_eq!(skipped(&case.state).is_some(), rolled_back);
            assert!(swap::previous_path(case.target()).exists());
        }
    }

    #[test]
    fn housekeeping_spares_a_download_being_prepared() {
        let case = Case::new("downloads");
        let downloads = case.state.join(super::super::DOWNLOADS);
        std::fs::create_dir_all(downloads.join("abc")).unwrap();
        std::fs::write(downloads.join("abc/file"), "x").unwrap();
        housekeeping(&case.state, &case.kind, true);
        assert!(downloads.join("abc/file").exists());
        assert!(
            swap::staged_path(case.target()).exists(),
            "staged copy in use"
        );
        housekeeping(&case.state, &case.kind, false);
        assert!(!downloads.join("abc").exists());
        assert!(!swap::staged_path(case.target()).exists());
    }
}
