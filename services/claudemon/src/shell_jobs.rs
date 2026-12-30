//! What is running in the terminals this process owns, so an app that ends
//! them when it closes can ask first.
//!
//! An interactive shell gives each foreground job a process group of its own
//! and makes it the terminal's; at its prompt the terminal's group is the
//! shell's. Known on Linux and macOS; elsewhere nothing is reported.
use crate::wrapper::pty::PtyHandle;
use std::sync::{Arc, Mutex, Weak};

/// Each shell under the id of its session.
static SHELLS: Mutex<Vec<(String, Weak<PtyHandle>)>> = Mutex::new(Vec::new());

/// Follow a plain terminal's shell for as long as the engine holds it.
pub(crate) fn watch(session: &str, shell: &Arc<PtyHandle>) {
    let mut shells = SHELLS.lock().unwrap_or_else(|e| e.into_inner());
    shells.retain(|(_, shell)| shell.strong_count() > 0);
    shells.push((session.to_owned(), Arc::downgrade(shell)));
}

/// The process id of a terminal's shell while it runs.
pub fn shell_pid(session: &str) -> Option<u32> {
    let shells = SHELLS.lock().unwrap_or_else(|e| e.into_inner());
    let (_, shell) = shells.iter().rfind(|(id, _)| id == session)?;
    shell.upgrade()?.child_pid()
}

/// Whether the terminal of this shell is at its prompt; `None` where that
/// cannot be told (Windows), or the shell is gone.
pub fn at_prompt(shell: u32) -> Option<bool> {
    foreground_group(shell).map(|group| group == i64::from(shell))
}

/// The name of the program in the foreground of every terminal that is not
/// at its shell's prompt.
pub fn running() -> Vec<String> {
    let shells: Vec<_> = SHELLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|(_, shell)| shell.upgrade())
        .collect();
    shells
        .iter()
        .filter_map(|shell| foreground(shell.child_pid()?))
        .collect()
}

/// What is in the foreground of this shell's terminal, unless the shell is.
fn foreground(shell: u32) -> Option<String> {
    let group = foreground_group(shell).filter(|group| *group != i64::from(shell))?;
    Some(named(&group_name(group)))
}

/// The process group in the foreground of this shell's terminal.
#[cfg(target_os = "linux")]
fn foreground_group(shell: u32) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{shell}/stat")).ok()?;
    // "pid (comm) state ppid pgrp session tty_nr tpgid …"; comm may hold
    // anything, so read from the last parenthesis.
    let fields = stat.rsplit_once(')')?.1;
    let group = fields.split_whitespace().nth(5)?.parse().ok()?;
    (group > 0).then_some(group)
}

/// The group's leader can have ended before the rest of a pipeline.
#[cfg(target_os = "linux")]
fn group_name(group: i64) -> String {
    std::fs::read_to_string(format!("/proc/{group}/comm")).unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn ps(field: &str, pid: i64) -> Option<String> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", field, "-p", &pid.to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn foreground_group(shell: u32) -> Option<i64> {
    let group = ps("tpgid=", i64::from(shell))?.parse().ok()?;
    (group > 0).then_some(group)
}

#[cfg(target_os = "macos")]
fn group_name(group: i64) -> String {
    let path = ps("comm=", group).unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default().to_owned()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn foreground_group(_: u32) -> Option<i64> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn group_name(_: i64) -> String {
    String::new()
}

fn named(name: &str) -> String {
    match name.trim() {
        "" => "a command".into(),
        name => name.into(),
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn a_shell_at_its_prompt_runs_nothing_and_a_command_is_named() {
        let shell = Arc::new(
            crate::wrapper::pty::spawn(
                &["/bin/sh".into(), "-i".into()],
                std::env::temp_dir().to_str().unwrap(),
                portable_pty::PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                },
                &Default::default(),
            )
            .unwrap(),
        );
        // Its output must be read, or a chatty shell would block on it.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        crate::wrapper::pty::start_reader(&shell, tx).unwrap();
        let job = || foreground(shell.child_pid()?);
        let until = |want: Option<&'static str>| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while job().as_deref() != want {
                assert!(Instant::now() < deadline, "{:?}, not {want:?}", job());
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until(None);
        crate::wrapper::pty::write_bytes(&shell, b"sleep 60\n")
            .await
            .unwrap();
        until(Some("sleep"));
        crate::wrapper::pty::write_bytes(&shell, b"\x03")
            .await
            .unwrap();
        until(None);
        let pid = shell.child_pid().unwrap();
        assert_eq!(at_prompt(pid), Some(true));
        watch("shell-jobs-test", &shell);
        assert_eq!(shell_pid("shell-jobs-test"), Some(pid));
        shell.reap_blocking();
        assert_eq!(shell.child_pid(), None);
        assert_eq!(shell_pid("shell-jobs-test"), None);
    }
}
