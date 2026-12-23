//! Signal a group while its owner still holds the unreaped direct-child anchor.
//! Callers must establish the group/session relationship before using this API.
use nix::libc;
use std::io;

pub fn signal(group: i32, signal: i32) -> io::Result<()> {
    if group <= 1 || group == unsafe { libc::getpgrp() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing unowned process group",
        ));
    }
    if unsafe { libc::kill(-group, signal) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    // XNU killpg1 excludes SZOMB entries, then returns EPERM if no eligible
    // member remains. An unreaped anchor is intentionally such a zombie.
    // EPERM can ALSO mean a live process denied the signal: never ignore it
    // without a complete process-group snapshot proving every member exited.
    // https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sig.c
    #[cfg(target_os = "macos")]
    if error.raw_os_error() == Some(libc::EPERM) && only_zombies(group) {
        return Ok(());
    }
    Err(error)
}

/// Verify the original, still-unreaped child owns a distinct group. The result
/// reports whether it has already exited; it does not assert a historical SID.
#[cfg(target_os = "macos")]
pub fn verify_anchor(pid: u32) -> io::Result<bool> {
    if pid <= 1 || pid > i32::MAX as u32 || pid as i32 == unsafe { libc::getpgrp() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid child group anchor",
        ));
    }
    settle(
        || anchor_state(pid),
        100,
        || std::thread::sleep(std::time::Duration::from_millis(1)),
    )
}

#[cfg(any(target_os = "macos", test))]
fn unowned() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "child does not own a verified separate process group",
    )
}

/// Observe until the child is known to be live or exited. `None` is a child
/// passing through exit; one that stays there is refused, as is any error.
#[cfg(any(target_os = "macos", test))]
fn settle(
    mut observe: impl FnMut() -> io::Result<Option<bool>>,
    retries: usize,
    mut pause: impl FnMut(),
) -> io::Result<bool> {
    for attempt in 0..=retries {
        if let Some(exited) = observe()? {
            return Ok(exited);
        }
        if attempt < retries {
            pause();
        }
    }
    Err(unowned())
}

/// Whether the child has exited, once its group is proven to be its own; an
/// error when the group is another one. `None` while XNU says neither: a fast
/// command (a short `git`) leaves the process lookup when it starts to exit,
/// before `waitid` reports it and its record becomes a zombie.
#[cfg(target_os = "macos")]
fn anchor_state(pid: u32) -> io::Result<Option<bool>> {
    let exited = observe_exit(pid)?;
    let group = unsafe { libc::getpgid(pid as i32) };
    if group == pid as i32 {
        return Ok(Some(exited));
    }
    if group >= 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
        return Err(unowned());
    }
    // XNU getpgid/getsid omit zombies, so ask for the record itself. The child
    // can also have exited between the two observations.
    if !exited && !observe_exit(pid)? {
        return Ok(None);
    }
    let Some(info) = process_info(pid as i32) else {
        return Ok(None);
    };
    if info.pbi_pid != pid
        || info.pbi_ppid != unsafe { libc::getpid() } as u32
        || info.pbi_pgid != pid
    {
        return Err(unowned());
    }
    Ok((info.pbi_status == libc::SZOMB).then_some(true))
}
#[cfg(target_os = "macos")]
fn observe_exit(pid: u32) -> io::Result<bool> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    if unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.assume_init().si_pid() } != 0)
}
#[cfg(target_os = "macos")]
fn process_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    // Full BSD info is available in claudemon's independently locked libc
    // 0.2.186 as well as the hub/native lock. The short-info Rust bindings were
    // only added later; do not accidentally require a different crate graph.
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // arg=1 explicitly includes zombie records, unlike the default lookup.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (got == size).then(|| unsafe { info.assume_init() })
}

#[cfg(target_os = "macos")]
fn only_zombies(group: i32) -> bool {
    // proc_listpids includes both allproc and zombproc. A full buffer is an
    // incomplete observation, never evidence that the remainder has exited.
    const PROC_PGRP_ONLY: u32 = 2; // <sys/proc_info.h>
    let mut pids = vec![0i32; 4096];
    let capacity = std::mem::size_of_val(pids.as_slice());
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            group as u32,
            pids.as_mut_ptr().cast(),
            capacity as i32,
        )
    };
    if bytes <= 0
        || bytes as usize >= capacity
        || !(bytes as usize).is_multiple_of(std::mem::size_of::<i32>())
    {
        return false;
    }
    pids.truncate(bytes as usize / std::mem::size_of::<i32>());
    pids.into_iter().all(|pid| {
        if pid <= 0 {
            return false;
        }
        let Some(info) = process_info(pid) else {
            return false;
        };
        info.pbi_pid == pid as u32
            && info.pbi_pgid == group as u32
            && info.pbi_status == libc::SZOMB
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn own_application_group_is_never_a_cleanup_target() {
        for group in [-1, 0, 1, unsafe { libc::getpgrp() }] {
            assert_eq!(
                signal(group, 0).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }
    #[test]
    fn a_child_passing_through_exit_is_observed_again_but_never_assumed() {
        // Neither running nor finished at first, then a zombie.
        let mut states = [None, None, Some(true)].into_iter();
        let mut pauses = 0;
        let exited = settle(|| Ok(states.next().unwrap()), 5, || pauses += 1);
        assert!(exited.unwrap());
        assert_eq!(pauses, 2);

        // A known answer, live included, needs no wait.
        assert!(!settle(|| Ok(Some(false)), 5, || panic!("no pause")).unwrap());

        // One that never settles is refused, after a bounded wait.
        let mut looks = 0;
        let stuck = settle(
            || {
                looks += 1;
                Ok(None)
            },
            5,
            || {},
        );
        assert_eq!(stuck.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(looks, 6);

        // Another group, or a reaped child, is refused at once.
        assert!(settle(|| Err(unowned()), 5, || panic!("no pause")).is_err());
    }
    /// Verified right after spawn, as the hub does, so some are caught exiting.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_command_that_ends_at_once_is_verified_whenever_it_is_looked_at() {
        use std::{os::unix::process::CommandExt, process::Command, time::Duration};
        for round in 0..400u64 {
            let mut child = Command::new("/usr/bin/true")
                .process_group(0)
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_micros(round % 40 * 100));
            let verified = verify_anchor(child.id());
            assert!(child.wait().unwrap().success());
            verified.unwrap_or_else(|error| panic!("round {round}: {error}"));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn zombie_anchor_is_successful_cleanup_but_live_group_is_not_empty() {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read line; exit 0"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        assert!(!only_zombies(pid));
        drop(child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            assert_eq!(
                unsafe {
                    libc::waitid(
                        libc::P_PID,
                        pid as libc::id_t,
                        info.as_mut_ptr(),
                        libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                    )
                },
                0
            );
            if unsafe { info.assume_init().si_pid() } != 0 {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child did not exit");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(only_zombies(pid));
        signal(pid, libc::SIGKILL).unwrap();
        assert!(child.wait().unwrap().success());
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn already_exited_anchor_is_verified_but_reaped_and_inherited_groups_are_refused() {
        use std::{
            os::unix::process::CommandExt,
            process::Command,
            time::{Duration, Instant},
        };
        for separate in [true, false] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "exit 0"]);
            if separate {
                command.process_group(0);
            }
            let mut child = command.spawn().unwrap();
            let pid = child.id();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !observe_exit(pid).unwrap() {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("child did not exit");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if separate {
                assert!(verify_anchor(pid).unwrap());
                signal(pid as i32, libc::SIGKILL).unwrap();
            } else {
                assert!(verify_anchor(pid).is_err());
            }
            assert!(child.wait().unwrap().success());
            assert!(
                verify_anchor(pid).is_err(),
                "reaped PID cannot regain authority"
            );
        }
    }
}
