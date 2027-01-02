//! The files that the processes in a terminal write to.

use super::table;
use std::path::PathBuf;

/// The files that are open to be written in the terminal whose first process is
/// `leader`, by it or by what runs in the same terminal (blocking).
pub(crate) fn written_in_terminal(leader: u32) -> Vec<PathBuf> {
    let in_it = |pid: u32| {
        // SAFETY: no pointers.
        let session = unsafe { nix::libc::getsid(pid as i32) };
        session == leader as i32
    };
    let pids = table::read().into_iter().map(|process| process.pid);
    written_by(&pids.filter(|pid| in_it(*pid)).collect::<Vec<_>>())
}

#[cfg(target_os = "linux")]
fn written_by(pids: &[u32]) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let folders = pids.iter().map(|pid| format!("/proc/{pid}/fd"));
    let open = folders.filter_map(|folder| std::fs::read_dir(folder).ok());
    open.flat_map(|files| files.flatten())
        // The link's own mode says what the file was opened for.
        .filter(|link| {
            link.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o200 != 0)
        })
        .filter_map(|link| std::fs::read_link(link.path()).ok())
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn written_by(pids: &[u32]) -> Vec<PathBuf> {
    if pids.is_empty() {
        return Vec::new();
    }
    let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
    let printed = std::process::Command::new("/usr/sbin/lsof")
        .args(["-w", "-n", "-P", "-F", "an", "-p", &pids.join(",")])
        // Else it prints the bytes of a name that is not ASCII as `\\x…`.
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(std::process::Stdio::null())
        .output();
    // It answers 1 when one of the processes is gone by now.
    printed.map_or_else(
        |_| Vec::new(),
        |printed| from_lsof(&String::from_utf8_lossy(&printed.stdout)),
    )
}

/// `lsof -F an`: for each open file a line `f…`, one `a` and how it is open
/// (`r`, `w`, or `u` for both), and one `n` and its name.
#[cfg(any(test, not(target_os = "linux")))]
fn from_lsof(text: &str) -> Vec<PathBuf> {
    let mut is_written = false;
    let mut found = Vec::new();
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("f", _)) => is_written = false,
            Some(("a", how)) => is_written = matches!(how, "w" | "u"),
            Some(("n", name)) if is_written => found.push(name.into()),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_what_lsof_lists_only_the_files_open_to_write_count() {
        let printed = "p41\nfcwd\na \nn/w\nftxt\na \nn/bin/codex\nf3\nar\nn/w/read\n\
                       f4\naw\nn/w/written\nf5\nau\nn/w/both\np42\nf6\nn/w/unknown\n";
        let written: [PathBuf; 2] = ["/w/written".into(), "/w/both".into()];
        assert_eq!(from_lsof(printed), written);
    }
}
