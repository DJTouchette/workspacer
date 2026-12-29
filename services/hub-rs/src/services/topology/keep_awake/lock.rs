//! The operating system's own way of being asked not to sleep. Every one of
//! them ends with this process, however that ends. None keeps the screen on or
//! stops it from locking, and none holds once a laptop's lid is closed.
use anyhow::Result;

pub(super) trait Hold: Send {
    /// Fails when the lock is gone.
    fn check(&mut self) -> Result<()>;
}
/// Asks for the lock; dropping what it gives releases it.
pub(super) trait Power: Send + 'static {
    type Hold: Hold;
    fn hold(&mut self) -> Result<Self::Hold>;
}

pub(super) struct System;

const WHY: &str = "Agents are working";

#[cfg(not(windows))]
pub(super) use helper::Helper;
#[cfg(not(windows))]
impl Power for System {
    type Hold = Helper;
    fn hold(&mut self) -> Result<Helper> {
        Helper::start(helper::command())
    }
}

/// Linux and macOS: a helper program that holds the lock while it runs.
#[cfg(not(windows))]
mod helper {
    use super::*;
    use anyhow::{Context, bail};
    use claudemon::child_env::SanitizeChildEnvironment;
    use std::{
        io::Read,
        process::{Child, Command, Stdio},
    };

    /// `sleep` alone. An `idle` lock would also keep hypridle and the desktops
    /// from locking the screen. logind ignores a sleep lock when the lid is
    /// closed (`LidSwitchIgnoreInhibited`).
    ///
    /// The lock lasts as long as `cat`, and `cat` as long as our end of its
    /// input: a hub that is killed leaves no lock behind.
    #[cfg(not(target_os = "macos"))]
    pub(super) fn command() -> Command {
        let mut command = Command::new("systemd-inhibit");
        command
            .args(["--what=sleep", "--who=Workspacer", "--mode=block"])
            .arg(format!("--why={WHY}"))
            .arg("cat");
        command
    }
    /// `-i`: no idle sleep; the display still sleeps. `-w`: until this process
    /// is gone.
    #[cfg(target_os = "macos")]
    pub(super) fn command() -> Command {
        let _ = WHY;
        let mut command = Command::new("/usr/bin/caffeinate");
        command
            .arg("-i")
            .arg("-w")
            .arg(std::process::id().to_string());
        command
    }

    pub(in crate::services::topology::keep_awake) struct Helper(Child);

    impl Helper {
        pub(super) fn start(mut command: Command) -> Result<Self> {
            use std::os::unix::process::CommandExt;
            let name = command.get_program().to_string_lossy().into_owned();
            let child = command
                .scrub_host_authority()
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                // Ctrl-C in the hub's terminal is for the hub, which lets go
                // once its work is wound down.
                .process_group(0)
                .spawn()
                .with_context(|| format!("could not start {name}"))?;
            Ok(Self(child))
        }
        #[cfg(test)]
        pub(super) fn id(&self) -> u32 {
            self.0.id()
        }
    }
    impl Hold for Helper {
        fn check(&mut self) -> Result<()> {
            let Some(status) = self.0.try_wait()? else {
                return Ok(());
            };
            // Ends a `cat` that outlived its parent, which would keep the
            // output open.
            drop(self.0.stdin.take());
            let mut said = String::new();
            if let Some(output) = self.0.stderr.take() {
                let _ = output.take(2000).read_to_string(&mut said);
            }
            bail!("the sleep lock ended ({status}): {}", said.trim());
        }
    }
    impl Drop for Helper {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(windows)]
pub(super) use request::Request;
#[cfg(windows)]
impl Power for System {
    type Hold = Request;
    fn hold(&mut self) -> Result<Request> {
        Request::new()
    }
}

/// Windows: a power request, listed by `powercfg /requests`.
#[cfg(windows)]
mod request {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
            },
            SystemServices::POWER_REQUEST_CONTEXT_VERSION,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    };

    pub(in crate::services::topology::keep_awake) struct Request(OwnedHandle);

    impl Request {
        pub(super) fn new() -> Result<Self> {
            let mut why: Vec<u16> = format!("Workspacer: {WHY}\0").encode_utf16().collect();
            let context = REASON_CONTEXT {
                Version: POWER_REQUEST_CONTEXT_VERSION,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    SimpleReasonString: why.as_mut_ptr(),
                },
            };
            // SAFETY: the context and its string outlive the call, which
            // copies them; the handle it returns is ours alone.
            let handle = unsafe {
                let raw = PowerCreateRequest(&context);
                if raw == INVALID_HANDLE_VALUE || raw.is_null() {
                    return Err(std::io::Error::last_os_error().into());
                }
                OwnedHandle::from_raw_handle(raw)
            };
            // SAFETY: an open power request.
            if unsafe { PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) } == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(Self(handle))
        }
    }
    impl Hold for Request {
        fn check(&mut self) -> Result<()> {
            Ok(())
        }
    }
    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: an open power request, closed right after.
            unsafe { PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired) };
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only asks.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[test]
    fn a_helper_holds_until_dropped_and_says_why_it_ended() {
        let mut held = Helper::start(Command::new("cat")).unwrap();
        held.check().unwrap();
        let pid = held.id();
        assert!(alive(pid));
        drop(held);
        assert!(!alive(pid), "dropping it ends the lock");

        let mut refused = Command::new("sh");
        refused.args(["-c", "echo 'Access denied' >&2; exit 1"]);
        let mut refused = Helper::start(refused).unwrap();
        let ended = std::iter::repeat_with(|| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            refused.check()
        })
        .take(500)
        .find_map(Result::err)
        .expect("it ended");
        assert!(ended.to_string().contains("Access denied"), "{ended}");

        let missing = Helper::start(Command::new("no-such-program-here"));
        assert!(
            missing
                .err()
                .unwrap()
                .to_string()
                .contains("could not start")
        );
    }

    #[test]
    fn only_sleep_is_held_off_so_the_screen_still_locks() {
        let command = helper::command();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        if cfg!(target_os = "macos") {
            assert_eq!(args[..2], ["-i", "-w"]);
        } else {
            assert_eq!(args[0], "--what=sleep");
            assert_eq!(args[2], "--mode=block");
            assert_eq!(args.last().unwrap(), "cat", "ends with our pipe");
        }
    }
}
