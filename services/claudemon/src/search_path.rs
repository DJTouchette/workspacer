//! The `PATH` provider CLIs are found on, which can grow while this process
//! runs.
//!
//! A process keeps the `PATH` it started with, so a CLI installed later (its
//! installer adds a folder to the shell profile, or uses `~/.local/bin`, which
//! a desktop session's `PATH` lacks) stayed "not found" until a restart.
//! [`refresh`] asks the login shell (on Windows, the saved user and machine
//! environment) again and keeps what is new. Entries are only ever added,
//! after the ones already there, so nothing that resolved before resolves to
//! something else.
//!
//! The process environment itself is never changed: other threads read it.
//! [`current`] is what a lookup searches, and
//! [`crate::child_env::SanitizeChildEnvironment`] hands it to the children, so
//! a CLI found this way also finds its own interpreter (`node`).
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// Set to keep the inherited `PATH` as it is (tests, packaged launchers that
/// chose one).
pub const KEEP_ENV: &str = "WKS_NATIVE_KEEP_PATH";
/// A broken shell profile must not hang whoever asked.
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);
const MARK: &str = "__WKS_PATH__";

/// One refresh at a time: they each start a shell.
static REFRESHING: Mutex<()> = Mutex::new(());

/// The `PATH` to search and to give a child.
pub fn current() -> OsString {
    crate::child_env::grown_path().unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default())
}

/// Read the login shell's `PATH` again and add what is new, `~/.local/bin`
/// included. True when that added anything. Blocks for as long as the shell
/// takes to start (at most [`SHELL_TIMEOUT`]).
pub fn refresh() -> bool {
    if std::env::var_os(KEEP_ENV).is_some() {
        return false;
    }
    let _one = REFRESHING.lock().unwrap_or_else(|p| p.into_inner());
    add(login_shell().as_deref())
}

/// Add only `~/.local/bin`, where most installers put a CLI. Starts no shell,
/// so any read of what is installed can afford it.
pub fn add_local_bin() -> bool {
    if std::env::var_os(KEEP_ENV).is_some() {
        return false;
    }
    let _one = REFRESHING.lock().unwrap_or_else(|p| p.into_inner());
    add(None)
}

fn add(found: Option<&OsStr>) -> bool {
    let before = current();
    let after = grow(&before, found, crate::harness_bin::home_dir().as_deref());
    if after == before {
        return false;
    }
    crate::child_env::set_grown_path(after);
    true
}

/// `before` with the folders only `found` has, then `~/.local/bin` when it
/// exists, after it.
fn grow(before: &OsStr, found: Option<&OsStr>, home: Option<&Path>) -> OsString {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(before).collect();
    let known = dirs.len();
    let local = home
        .map(|home| home.join(".local").join("bin"))
        .filter(|dir| dir.is_dir());
    for dir in found
        .into_iter()
        .flat_map(std::env::split_paths)
        // A relative entry means another folder in every process.
        .filter(|dir| dir.is_absolute())
        .chain(local)
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if dirs.len() == known {
        return before.to_owned();
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| before.to_owned())
}

/// The user's login-shell `PATH`: what `claude`, `codex`, `node` and `git`
/// resolve against in a terminal.
#[cfg(unix)]
pub fn login_shell() -> Option<OsString> {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "/bin/zsh".into()
            } else {
                "/bin/sh".into()
            }
        });
    login_shell_of(&shell, SHELL_TIMEOUT)
}

#[cfg(unix)]
fn login_shell_of(shell: &OsStr, timeout: Duration) -> Option<OsString> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(shell);
    command.args(["-ilc", &format!("printf '\\n{MARK}%s\\n' \"$PATH\"")]);
    // An interactive shell takes over the terminal it finds, which is this
    // process's when it was started from one: give it a session of its own.
    // SAFETY: setsid is async-signal-safe and touches only the new child.
    unsafe {
        command.pre_exec(|| {
            let _ = nix::unistd::setsid();
            Ok(())
        });
    }
    let group = |id: u32| {
        // The shell leads its group; whatever its profile left running in it
        // goes too.
        if let Ok(id) = i32::try_from(id) {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(id),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    };
    marked(command, timeout, group)
}

/// The saved environment a new terminal would get: an installer writes there,
/// and nothing tells running programs.
#[cfg(windows)]
pub fn login_shell() -> Option<OsString> {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!(
            "$m=[Environment]::GetEnvironmentVariable('Path','Machine');$u=[Environment]::GetEnvironmentVariable('Path','User');Write-Output \"`n{MARK}$m;$u\""
        ),
    ]);
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
    marked(command, SHELL_TIMEOUT, |_| {})
}

/// What `command` printed after [`MARK`], or `None` when it printed none in
/// time. Read on a thread: a profile may leave something running that holds
/// the output open.
fn marked(mut command: Command, timeout: Duration, stop: impl Fn(u32)) -> Option<OsString> {
    use std::io::{BufRead, BufReader};
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let output = child.stdout.take()?;
    let (found, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            if let Some(path) = line.strip_prefix(MARK) {
                let _ = found.send(path.trim().to_owned());
                return;
            }
        }
    });
    let path = wait.recv_timeout(timeout).ok();
    // It has said what was asked, or it hangs: either way it is done.
    stop(child.id());
    let _ = child.kill();
    let _ = child.wait();
    path.filter(|path| !path.is_empty()).map(OsString::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(dirs: &[&Path]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    /// New folders go after the old ones, once each, so a CLI that already
    /// resolved keeps resolving to the same file.
    #[test]
    fn a_refresh_only_adds_after_what_was_there() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let (a, b, new) = (root.join("a"), root.join("b"), root.join("new"));
        let before = join(&[&a, &b]);
        let shell = join(&[&new, &b, &a, Path::new("relative")]);
        assert_eq!(grow(&before, Some(&shell), None), join(&[&a, &b, &new]));
        // Nothing new, or no answer: exactly as it was.
        assert_eq!(grow(&before, Some(&before), Some(root)), before);
        assert_eq!(grow(&before, None, Some(root)), before);
        // ~/.local/bin, where the CLIs' own installers put them, counts even
        // when no profile names it.
        let local = root.join(".local/bin");
        std::fs::create_dir_all(&local).unwrap();
        assert_eq!(grow(&before, None, Some(root)), join(&[&a, &b, &local]));
        assert_eq!(
            grow(&before, Some(&local.clone().into_os_string()), Some(root)),
            join(&[&a, &b, &local])
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_login_shell_is_asked_and_never_waited_on_for_long() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.into_os_string()
        };
        // A profile that prints a banner and leaves a program holding the
        // output open; the last argument is the command to run.
        let chatty = script(
            "chatty",
            "echo hello\nsleep 60 &\nPATH=/from/profile:$PATH\neval \"$2\"",
        );
        let started = std::time::Instant::now();
        let path = login_shell_of(&chatty, Duration::from_secs(20)).unwrap();
        assert!(path.to_string_lossy().starts_with("/from/profile:"));
        assert!(started.elapsed() < Duration::from_secs(15));
        let stuck = script("stuck", "sleep 60");
        assert_eq!(login_shell_of(&stuck, Duration::from_millis(300)), None);
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
