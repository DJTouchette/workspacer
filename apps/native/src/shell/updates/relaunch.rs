//! Installing on quit, and starting the new version afterwards.
//!
//! "Install and restart" arms the swap: it starts a watcher (the executable
//! being replaced, run with `WKS_UPDATE_WATCH`) and keeps the write end of
//! its stdin. The quit hook performs the swap after the engine has stopped,
//! tells the watcher how it went, and leaves the pipe open: the watcher
//! sees end-of-file only when this process has exited. It then starts the
//! new version with the same arguments and working directory, and watches
//! it for 45 seconds. A start that crashes or exits with an error (not 0,
//! not 130, not a stop signal) counts; three in a row roll back.
//!
//! The arm expires after 13 minutes, like the Windows helper's wait, and is
//! cleared when the user keeps editing instead of closing.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::kind::{self, InstallKind};
use super::swap::{self, Steps};
use super::trial::{self, Why};
use super::{InstallerHelper, MissingInstaller, ReadyHelper};

pub const WATCH_ENV: &str = "WKS_UPDATE_WATCH";
pub const LOG_FILE: &str = "relaunch.log";
/// How long an armed swap waits for the app to quit.
pub const ARM_FOR: Duration = Duration::from_secs(13 * 60);
/// A start that ends within this counts as a failed start (if abnormal).
pub const QUICK: Duration = Duration::from_secs(45);
pub const QUICK_FAILURES: u32 = 3;
/// How long arming waits for the watcher to say it is waiting.
const READY_WITHIN: Duration = Duration::from_secs(15);

/// What the watcher is told, written beside the update state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub nonce: String,
    pub state_dir: PathBuf,
    pub kind: String,
    pub target: PathBuf,
    /// What starts the app once the swap is done.
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The version going in.
    pub version: String,
    pub rollback: bool,
    /// Unix seconds after which the swap no longer runs.
    pub expires: i64,
}

struct Armed {
    plan: Plan,
    kind: InstallKind,
    plan_file: PathBuf,
    stdin: Option<std::process::ChildStdin>,
    child: std::process::Child,
    expires: Instant,
}

static ARMED: std::sync::Mutex<Option<Armed>> = std::sync::Mutex::new(None);

fn armed() -> std::sync::MutexGuard<'static, Option<Armed>> {
    ARMED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a swap is armed (so housekeeping leaves the staged copy alone).
pub fn is_armed() -> bool {
    armed().is_some()
}

/// Arm the swap for `helper` (an update, or a rollback when
/// `helper.rollback`). The returned helper reports whether the arm still
/// holds and cancels it.
pub fn arm(helper: &InstallerHelper) -> Result<ReadyHelper> {
    let kind = kind::current();
    let Some(target) = kind.target().map(Path::to_path_buf) else {
        match kind {
            InstallKind::PackageManager { hint } => bail!("{hint}"),
            InstallKind::Manual { reason } => bail!("{reason}"),
            _ => bail!("This install cannot update itself"),
        }
    };
    swap::ensure_no_journal(&helper.state_dir)?;
    if helper.rollback {
        let offer = trial::rollback_offer(&helper.state_dir, &super::installed_version())
            .context("There is no kept version to roll back to")?;
        if let Some(reason) = offer.blocked {
            bail!(trial::Blocked(reason));
        }
    } else {
        ensure!(
            helper.installer == swap::staged_path(&target),
            "The prepared update is not beside this install"
        );
        if std::fs::symlink_metadata(&helper.installer).is_err() {
            return Err(MissingInstaller.into());
        }
    }
    // The AppImage runtime unmounts the running image when the app exits,
    // so its watcher runs from the image file itself.
    let program = match &kind {
        InstallKind::AppImage { target } => target.clone(),
        _ => std::env::current_exe()?,
    };
    let mut command = std::process::Command::new(program);
    arm_with(kind, helper, &mut command)
}

/// Arm with `watcher` as the watcher command (tests pass a shell script).
pub(crate) fn arm_with(
    kind: InstallKind,
    helper: &InstallerHelper,
    watcher: &mut std::process::Command,
) -> Result<ReadyHelper> {
    use std::os::unix::process::CommandExt;
    disarm();
    let target = kind
        .target()
        .context("This install cannot update itself")?
        .to_path_buf();
    std::fs::create_dir_all(&helper.state_dir)
        .context("Could not create the update state folder")?;
    let nonce = format!("{}-{}", std::process::id(), super::random_hex(8)?);
    let plan = Plan {
        nonce: nonce.clone(),
        state_dir: helper.state_dir.clone(),
        kind: kind.label().into(),
        exe: kind.launcher(&target),
        target,
        args: helper.args.clone(),
        cwd: helper.cwd.clone(),
        version: helper.expected_version.clone(),
        rollback: helper.rollback,
        expires: chrono::Utc::now().timestamp() + ARM_FOR.as_secs() as i64,
    };
    let plan_file = helper.state_dir.join(format!("relaunch-{nonce}.json"));
    swap::write_durable(&plan_file, &serde_json::to_vec_pretty(&plan)?)
        .context("Could not write the relaunch plan")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(helper.state_dir.join(LOG_FILE))
        .context("Could not open the relaunch log")?;
    // SAFETY: setsid is async-signal-safe. It runs in the child before exec
    // so the watcher outlives a terminal or process group the app dies with.
    unsafe {
        watcher.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let spawned = watcher
        .env(WATCH_ENV, &plan_file)
        .current_dir(&helper.state_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(log)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&plan_file);
            return Err(error).context("Could not start the update watcher");
        }
    };
    let stdin = child.stdin.take();
    // The write end must not leak into anything this app starts later, or
    // the watcher would wait for that process instead.
    if let Some(stdin) = &stdin {
        use std::os::unix::io::AsRawFd;
        // SAFETY: a valid descriptor this process owns.
        unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let stdout = child.stdout.take();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if let Some(stdout) = stdout {
            let _ = std::io::BufReader::new(stdout).read_line(&mut line);
        }
        let _ = ready_tx.send(line);
    });
    let ready = ready_rx.recv_timeout(READY_WITHIN).unwrap_or_default();
    if !ready.starts_with("waiting") {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&plan_file);
        bail!("The update watcher did not start");
    }
    *armed() = Some(Armed {
        plan,
        kind,
        plan_file,
        stdin,
        child,
        expires: Instant::now() + ARM_FOR,
    });
    let probe_nonce = nonce;
    Ok(ReadyHelper::with_cancel(
        move || Ok(still_armed(&probe_nonce, Instant::now())),
        disarm,
    ))
}

/// The arm with `nonce` holds: not expired, and its watcher still runs.
fn still_armed(nonce: &str, now: Instant) -> bool {
    let mut guard = armed();
    let Some(armed) = guard.as_mut() else {
        return false;
    };
    armed.plan.nonce == nonce
        && now < armed.expires
        && armed.child.try_wait().is_ok_and(|status| status.is_none())
}

/// Cancel an armed swap: the watcher sees end-of-file without a message and
/// exits without starting anything.
pub fn disarm() {
    let Some(mut armed) = armed().take() else {
        return;
    };
    drop(armed.stdin.take());
    let _ = std::fs::remove_file(&armed.plan_file);
    std::thread::spawn(move || {
        let _ = armed.child.wait();
    });
}

/// The swap was armed but its time ran out.
#[derive(Debug)]
pub struct Expired;
impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The update waited too long for Workspacer to close and was not installed")
    }
}
impl std::error::Error for Expired {}

/// In the quit hook, after the engine stopped: run an armed swap. `None`
/// when nothing was armed.
pub fn perform_armed() -> Option<Result<()>> {
    let armed = armed().take()?;
    let (result, armed) = perform(armed, Instant::now(), |armed| {
        let dir = &armed.plan.state_dir;
        if armed.plan.rollback {
            trial::rollback(dir, Why::Manual, Steps::default()).map(|_| ())
        } else {
            let databases = trial::database().into_iter().collect();
            trial::install(
                dir,
                &armed.kind,
                &super::installed_version(),
                &armed.plan.version,
                databases,
                Steps::default(),
            )
            .map(|_| ())
        }
    });
    // Hold the pipe open until this process exits: the watcher starts the
    // next version only then, never beside this one.
    std::mem::forget(armed);
    Some(result)
}

/// Run `swap` unless the arm expired, and tell the watcher how it went.
/// The arm comes back with its pipe still open.
///
/// An arm that expired is not run: the app was closed some other way after
/// the update gave up waiting (Install and restart itself re-checks the arm
/// and withdraws it instead of quitting). The watcher hears end-of-file
/// with no message, so nothing is relaunched after a deliberate quit, and
/// an update's outcome is recorded so the next launch says why it was not
/// installed.
fn perform(
    mut armed: Armed,
    now: Instant,
    swap: impl FnOnce(&Armed) -> Result<()>,
) -> (Result<()>, Armed) {
    if now >= armed.expires {
        drop(armed.stdin.take());
        let _ = std::fs::remove_file(&armed.plan_file);
        if !armed.plan.rollback {
            trial::write_outcome(
                &armed.plan.state_dir,
                "failed",
                &armed.plan.version,
                &format!("{Expired}. Choose Install and restart again."),
            );
        }
        return (Err(Expired.into()), armed);
    }
    let result = swap(&armed);
    let message = match &result {
        Ok(()) => "go\n".to_owned(),
        Err(error) => {
            let text = format!("{error:#}").replace('\n', " ");
            if !error.is::<trial::Blocked>() && !armed.plan.rollback {
                trial::write_outcome(&armed.plan.state_dir, "failed", &armed.plan.version, &text);
            }
            format!("fail {text}\n")
        }
    };
    if let Some(stdin) = armed.stdin.as_mut() {
        let _ = stdin.write_all(message.as_bytes());
        let _ = stdin.flush();
    }
    (result, armed)
}

/// How a started app ended, for the watcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Exit 0 (an "already running" handoff included) or 130 (interrupted).
    Clean,
    /// Stopped by a signal someone sent: TERM, HUP, INT, KILL or PIPE.
    Stopped,
    /// Any other exit code, or a crash signal (SEGV, ABRT, BUS, ILL, …).
    Failed,
}

pub fn classify(status: std::process::ExitStatus) -> Ended {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(0 | 130), _) => Ended::Clean,
        (Some(_), _) => Ended::Failed,
        (
            None,
            Some(libc::SIGTERM | libc::SIGHUP | libc::SIGINT | libc::SIGKILL | libc::SIGPIPE),
        ) => Ended::Stopped,
        _ => Ended::Failed,
    }
}

/// The watcher: `wks-native` started with `WKS_UPDATE_WATCH=<plan>`.
pub fn watch_main(plan_file: &Path) -> i32 {
    let Ok(plan) = std::fs::read(plan_file)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(serde_json::from_slice::<Plan>(&bytes)?))
    else {
        eprintln!("update watcher: unreadable plan {}", plan_file.display());
        return 2;
    };
    let _ = std::fs::remove_file(plan_file);
    let log = |text: &str| {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(plan.state_dir.join(LOG_FILE))
        {
            let _ = writeln!(
                file,
                "{} watcher {}: {text}",
                chrono::Utc::now().to_rfc3339(),
                std::process::id()
            );
        }
    };
    {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "waiting {}", std::process::id());
        let _ = stdout.flush();
    }
    log(&format!(
        "waiting to {} {}",
        if plan.rollback {
            "roll back to"
        } else {
            "install"
        },
        plan.version
    ));
    let deadline =
        Duration::from_secs((plan.expires - chrono::Utc::now().timestamp()).max(0) as u64 + 120);
    let message = match wait_for_exit(std::io::stdin(), deadline) {
        Waited::Exited(message) => message,
        Waited::TimedOut => {
            log("the app did not close in time; nothing to do");
            return 0;
        }
    };
    let Some(message) = message else {
        log("cancelled, or the app closed before the swap; nothing started");
        return 0;
    };
    if let Some(reason) = message.strip_prefix("fail ") {
        log(&format!(
            "the swap failed ({reason}); starting the app as it is"
        ));
        let _ = start(&plan);
        return 0;
    }
    log("the app closed after the swap; starting the new version");
    watch(&plan, &log, &|why| {
        trial::rollback(&plan.state_dir, why, Steps::default()).map(|_| ())
    })
}

enum Waited {
    /// End-of-file: the app exited. Carries its last message, if any.
    Exited(Option<String>),
    TimedOut,
}

/// Read lines until end-of-file (the app's exit closes the pipe).
fn wait_for_exit(input: impl std::io::Read + Send + 'static, deadline: Duration) -> Waited {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(input).lines() {
            match line {
                Ok(line) => {
                    let _ = tx.send(Some(line));
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(None);
    });
    let until = Instant::now() + deadline;
    let mut last = None;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(line)) => last = Some(line.trim().to_owned()).filter(|l| !l.is_empty()),
            Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Waited::Exited(last);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Waited::TimedOut,
        }
    }
}

fn start(plan: &Plan) -> std::io::Result<std::process::Child> {
    let cwd = if plan.cwd.is_dir() {
        plan.cwd.clone()
    } else {
        directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_else(|| "/".into())
    };
    std::process::Command::new(&plan.exe)
        .args(&plan.args)
        .current_dir(cwd)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove(WATCH_ENV)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
}

/// Start the new version and watch it: three quick abnormal exits roll
/// back (once) and start the kept version.
fn watch(plan: &Plan, log: &dyn Fn(&str), roll_back: &dyn Fn(Why) -> Result<()>) -> i32 {
    watch_with(plan, log, roll_back, QUICK)
}

fn watch_with(
    plan: &Plan,
    log: &dyn Fn(&str),
    roll_back: &dyn Fn(Why) -> Result<()>,
    quick: Duration,
) -> i32 {
    let mut failures = 0;
    let mut rolled_back = plan.rollback;
    loop {
        let started = Instant::now();
        let ended = match start(plan) {
            Ok(mut child) => loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        log(&format!("{} exited: {status}", plan.exe.display()));
                        break Some(classify(status));
                    }
                    Ok(None) if started.elapsed() >= quick => break None,
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(error) => {
                        log(&format!("could not watch the app: {error}"));
                        return 1;
                    }
                }
            },
            Err(error) => {
                log(&format!("could not start {}: {error}", plan.exe.display()));
                Some(Ended::Failed)
            }
        };
        match ended {
            None => {
                log("the app is running");
                return 0;
            }
            Some(Ended::Clean | Ended::Stopped) => return 0,
            Some(Ended::Failed) => failures += 1,
        }
        if failures < QUICK_FAILURES {
            continue;
        }
        if rolled_back {
            log("the app keeps failing to start; giving up");
            return 1;
        }
        match roll_back(Why::Crashing) {
            Ok(()) => {
                log("rolled back; starting the kept version");
                rolled_back = true;
                failures = 0;
            }
            Err(error) => {
                log(&format!("could not roll back: {error:#}"));
                return 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(script: &str) -> std::process::ExitStatus {
        std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .status()
            .unwrap()
    }

    #[test]
    fn only_abnormal_exits_count_as_failed_starts() {
        assert_eq!(classify(status("exit 0")), Ended::Clean);
        assert_eq!(classify(status("exit 130")), Ended::Clean);
        assert_eq!(classify(status("exit 1")), Ended::Failed);
        assert_eq!(classify(status("exit 101")), Ended::Failed);
        assert_eq!(classify(status("exit 127")), Ended::Failed);
        for signal in ["TERM", "HUP", "INT", "KILL", "PIPE"] {
            assert_eq!(
                classify(status(&format!("kill -{signal} $$"))),
                Ended::Stopped,
                "{signal}"
            );
        }
        for signal in ["SEGV", "ABRT", "BUS", "ILL", "FPE"] {
            assert_eq!(
                classify(status(&format!("kill -{signal} $$"))),
                Ended::Failed,
                "{signal}"
            );
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-relaunch-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn plan(root: &Path, script: &str) -> Plan {
        let exe = root.join("app.sh");
        std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        Plan {
            nonce: "n".into(),
            state_dir: root.into(),
            kind: "archive".into(),
            target: root.into(),
            exe,
            args: vec!["--local".into(), "two words".into()],
            cwd: root.into(),
            version: "2.0.0".into(),
            rollback: false,
            expires: chrono::Utc::now().timestamp() + 60,
        }
    }

    #[test]
    fn three_quick_failures_roll_back_once_and_clean_exits_end_the_watch() {
        let root = scratch("watch");
        let starts = root.join("starts");
        // Relaunched with the same arguments, without the AppImage variables.
        let failing = plan(
            &root,
            &format!(
                "echo \"$1|$2|${{APPIMAGE:-none}}|${{{WATCH_ENV}:-none}}\" >> {}; exit 3",
                starts.display()
            ),
        );
        let rollbacks = std::sync::Mutex::new(Vec::new());
        let code = watch_with(
            &failing,
            &|_| {},
            &|why| {
                rollbacks.lock().unwrap().push(why);
                Ok(())
            },
            Duration::from_secs(5),
        );
        assert_eq!(code, 1, "the kept version failing too ends the watch");
        assert_eq!(*rollbacks.lock().unwrap(), vec![Why::Crashing]);
        let lines = std::fs::read_to_string(&starts).unwrap();
        assert_eq!(
            lines.lines().count(),
            6,
            "three starts, a rollback, three more"
        );
        assert!(
            lines.lines().all(|l| l == "--local|two words|none|none"),
            "{lines}"
        );

        // A clean exit (say, "already running") is not a failure.
        let clean = plan(&root, "exit 0");
        let none = |_| -> Result<()> { panic!("no rollback") };
        assert_eq!(
            watch_with(&clean, &|_| {}, &none, Duration::from_secs(5)),
            0
        );
        let stopped = plan(&root, "kill -TERM $$");
        assert_eq!(
            watch_with(&stopped, &|_| {}, &none, Duration::from_secs(5)),
            0
        );
        // Still running when the window ends: healthy enough to leave.
        let running = plan(&root, "sleep 2");
        assert_eq!(
            watch_with(&running, &|_| {}, &none, Duration::from_millis(300)),
            0
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_watcher_waits_for_end_of_file_and_keeps_the_last_message() {
        let exited = |input: &'static [u8]| match wait_for_exit(input, Duration::from_secs(5)) {
            Waited::Exited(message) => message,
            Waited::TimedOut => panic!("timed out"),
        };
        assert_eq!(exited(b"go\n"), Some("go".into()));
        assert_eq!(exited(b""), None, "cancelled: no message");
        assert_eq!(exited(b"fail disk full\n"), Some("fail disk full".into()));
        // A pipe that stays open times out.
        let (reader, _writer) = std::io::pipe().unwrap();
        assert!(matches!(
            wait_for_exit(reader, Duration::from_millis(200)),
            Waited::TimedOut
        ));
    }

    /// A shell stands in for the watcher: it says it is waiting, then
    /// copies what the app tells it into a file when the pipe closes.
    fn shell_watcher(out: &Path) -> std::process::Command {
        let mut command = std::process::Command::new("/bin/sh");
        command.args([
            "-c",
            &format!(
                "echo waiting; cat > {}; echo eof >> {}",
                out.display(),
                out.display()
            ),
        ]);
        command
    }

    fn helper(root: &Path) -> InstallerHelper {
        InstallerHelper {
            pid: std::process::id(),
            installer: root.join("staged"),
            expected_version: "2.0.0".into(),
            exe: root.join("wks-native"),
            args: vec![],
            cwd: root.into(),
            state_dir: root.join("state"),
            powershell: "/nonexistent".into(),
            timeouts: Default::default(),
            rollback: false,
        }
    }

    /// One test owns the process-wide arm at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn wait_for(path: &Path, text: &str) -> String {
        for _ in 0..100 {
            if let Ok(read) = std::fs::read_to_string(path)
                && read.contains(text)
            {
                return read;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn an_expired_or_cancelled_arm_never_swaps() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let root = scratch("arm");
        let kind = InstallKind::Archive {
            target: root.join("lib/workspacer-native"),
        };
        // Cancelled ("Keep editing"): end-of-file with no message.
        let out = root.join("cancelled");
        let mut ready = arm_with(kind.clone(), &helper(&root), &mut shell_watcher(&out)).unwrap();
        assert!(ready.is_waiting().unwrap());
        assert!(is_armed());
        ready.cancel();
        assert!(!is_armed());
        assert!(!ready.is_waiting().unwrap());
        assert_eq!(wait_for(&out, "eof"), "eof\n");
        assert!(perform_armed().is_none(), "nothing left to perform");

        // Expired: the swap does not run and the watcher hears nothing.
        let out = root.join("expired");
        let mut ready = arm_with(kind.clone(), &helper(&root), &mut shell_watcher(&out)).unwrap();
        let armed_now = armed().take().unwrap();
        let swapped = std::cell::Cell::new(false);
        let (result, _armed) = perform(
            armed_now,
            Instant::now() + ARM_FOR + Duration::from_secs(1),
            |_| {
                swapped.set(true);
                Ok(())
            },
        );
        assert!(result.unwrap_err().is::<Expired>());
        assert!(!swapped.get());
        assert_eq!(wait_for(&out, "eof"), "eof\n", "nothing is relaunched");
        let outcome: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("state").join(super::super::STATE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(outcome["state"], "failed");
        assert_eq!(outcome["expected"], "2.0.0");
        assert!(
            outcome["detail"]
                .as_str()
                .unwrap()
                .contains("waited too long"),
            "{outcome}"
        );
        assert!(!ready.is_waiting().unwrap(), "the probe no longer confirms");
        drop(ready);

        // In time: the watcher is told to go, and the plan says how.
        let out = root.join("go");
        let _ready = arm_with(kind.clone(), &helper(&root), &mut shell_watcher(&out)).unwrap();
        let plan_files: Vec<_> = std::fs::read_dir(root.join("state"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("relaunch-"))
            .collect();
        assert_eq!(plan_files.len(), 1);
        let plan: Plan =
            serde_json::from_slice(&std::fs::read(plan_files[0].path()).unwrap()).unwrap();
        assert_eq!(plan.exe, root.join("lib/workspacer-native/wks-native"));
        assert_eq!(plan.version, "2.0.0");
        assert!(plan.expires > chrono::Utc::now().timestamp() + 12 * 60);
        let armed_now = armed().take().unwrap();
        let (result, armed_after) = perform(armed_now, Instant::now(), |_| Ok(()));
        assert!(result.is_ok());
        assert!(
            !wait_for(&out, "eof").contains("eof"),
            "the watcher waits for this process to exit"
        );
        // Exiting closes the pipe.
        drop(armed_after);
        assert_eq!(wait_for(&out, "eof"), "go\neof\n");

        // A failed swap tells the watcher to start the app as it is.
        let out = root.join("fail");
        let _ready = arm_with(kind, &helper(&root), &mut shell_watcher(&out)).unwrap();
        let (result, armed_after) = perform(armed().take().unwrap(), Instant::now(), |_| {
            anyhow::bail!("disk\nfull")
        });
        assert!(result.is_err());
        drop(armed_after);
        assert_eq!(wait_for(&out, "eof"), "fail disk full\neof\n");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
