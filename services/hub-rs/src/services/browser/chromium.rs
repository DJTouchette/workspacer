//! Finding Chromium and running it: no window, a throwaway profile, and its
//! DevTools protocol on a pipe only this process holds.
//!
//! Chromium cannot outlive the hub. It exits by itself when the pipe closes,
//! which the system does however the hub ends; a clean end also kills its
//! process group (a kill-on-close job on Windows) and removes the profile.
//! A profile left by a hub that was killed is removed by the next start: its
//! lock file is free.
use anyhow::{Context, Result, bail};
use claudemon::child_env::SanitizeChildEnvironment;
use fs2::FileExt;
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const PROFILE: &str = "workspacer-browser-";
const LOCK: &str = "workspacer.lock";
/// Lines of Chromium's stderr kept to say why it stopped.
const KEPT_LINES: usize = 40;
const TOLD_LINES: usize = 5;

/// What to install, for a machine with no Chromium.
const NONE_FOUND: &str = "No Chromium-based browser was found on the machine that runs Workspacer. Install Chromium, Google Chrome, Brave or Microsoft Edge there, or set `browser.path` in config.yaml to its program.";

/// Ubuntu lets only the browsers it knows make the namespaces a sandbox needs.
const NO_SANDBOX: &str = "This system does not let it run its sandbox. Install Google Chrome from its own package, which Ubuntu allows, or name another browser in `browser.path` in config.yaml.";

/// The screens Chromium is told it has, one for each sharpness. A screencast
/// frame has the pixels of the screen its window is on, whatever device scale
/// a page is told, so a page watched on a HiDPI display is put on one of the
/// denser screens.
pub(super) const SCREENS: [(f64, u32); 4] = [(1.0, 0), (1.5, 20_000), (2.0, 40_000), (3.0, 60_000)];
const SCREEN: (u32, u32) = (16_000, 16_000);

/// The program to run: `configured` (`browser.path`), else the first of the
/// usual names on PATH and the usual install locations.
pub(super) fn find(configured: &str) -> Result<PathBuf> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Ok(path);
        }
        bail!(
            "`browser.path` in config.yaml is {configured}, and there is no such program. Correct it, or clear it to use an installed browser."
        );
    }
    let on_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&on_path)
        .flat_map(|dir| names().iter().map(move |name| (*name, dir.join(name))))
        .filter(|(_, path)| path.is_file())
        // The name decides before the folder: PATH may offer several.
        .min_by_key(|(name, _)| names().iter().position(|n| n == name))
        .map(|(_, path)| path)
        .or_else(|| installed().into_iter().find(|path| path.is_file()))
        .context(NONE_FOUND)
}

#[cfg(windows)]
fn names() -> &'static [&'static str] {
    &["chromium.exe", "chrome.exe", "brave.exe", "msedge.exe"]
}
#[cfg(not(windows))]
fn names() -> &'static [&'static str] {
    &[
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
        "google-chrome-beta",
        "chrome",
        "brave-browser",
        "brave",
        "microsoft-edge-stable",
        "microsoft-edge",
    ]
}

#[cfg(windows)]
fn installed() -> Vec<PathBuf> {
    let programs = [
        r"Chromium\Application\chrome.exe",
        r"Google\Chrome\Application\chrome.exe",
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
        r"Microsoft\Edge\Application\msedge.exe",
    ];
    let roots: Vec<PathBuf> = [
        "LOCALAPPDATA",
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .collect();
    programs
        .iter()
        .flat_map(|program| roots.iter().map(move |root| root.join(program)))
        .collect()
}
#[cfg(target_os = "macos")]
fn installed() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications"));
    [
        "Chromium",
        "Google Chrome",
        "Brave Browser",
        "Microsoft Edge",
    ]
    .iter()
    .flat_map(|name| {
        let program = format!("{name}.app/Contents/MacOS/{name}");
        [Some(PathBuf::from("/Applications")), home.clone()]
            .into_iter()
            .flatten()
            .map(move |root| root.join(&program))
    })
    .collect()
}
#[cfg(not(any(windows, target_os = "macos")))]
fn installed() -> Vec<PathBuf> {
    [
        "/opt/google/chrome/chrome",
        "/opt/brave.com/brave/brave",
        "/opt/microsoft/msedge/msedge",
        "/usr/lib/chromium/chromium",
        "/snap/bin/chromium",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Without these, typing in a field makes Chromium fetch a spelling dictionary
/// from Google. No switch stops that, and without the empty `dictionary` it
/// fills the list with one for its own language.
const PREFERENCES: &str = r#"{"browser":{"enable_spellchecking":false},"spellcheck":{"dictionaries":[],"dictionary":""}}"#;

/// The switches every start uses. `extra` come last, where Chromium lets them
/// win.
fn switches(profile: &Path, extra: &[String]) -> Vec<String> {
    let screens: String = SCREENS
        .iter()
        .map(|(density, left)| {
            format!(
                "{{{left},0 {}x{} devicePixelRatio={density}}}",
                SCREEN.0, SCREEN.1
            )
        })
        .collect();
    let mut switches: Vec<String> = [
        "--headless=new",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-startup-window",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-domain-reliability",
        "--disable-extensions",
        "--disable-sync",
        "--disable-breakpad",
        "--metrics-recording-only",
        "--password-store=basic",
        "--use-mock-keychain",
        "--mute-audio",
        // A page kept whole in the back/forward cache comes back without a
        // request, so past the question whether its Site may load.
        "--disable-back-forward-cache",
        "--disable-features=Prerender2,MediaRouter,OptimizationHints,Translate,DialMediaRouteProvider",
        // Tabs behind the active one go on running, as an agent expects.
        "--disable-backgrounding-occluded-windows",
        "--disable-renderer-backgrounding",
        "--disable-background-timer-throttling",
        "--disable-smooth-scrolling",
    ]
    .map(str::to_owned)
    .into();
    switches.push(format!("--screen-info={screens}"));
    switches.push(format!("--user-data-dir={}", profile.display()));
    // Chromium's sandbox needs a user other than root; everyone else keeps it.
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        switches.push("--no-sandbox".into());
    }
    switches.extend_from_slice(extra);
    switches
}

/// A running Chromium. Dropping it kills it and removes its profile; that
/// blocks for a moment, so async code drops it on a blocking thread.
pub(super) struct Process {
    child: Child,
    errors: Arc<Mutex<VecDeque<String>>>,
    #[cfg(windows)]
    job: claudemon::child_job::Job,
    profile: Option<tempfile::TempDir>,
    lock: Option<File>,
}

pub(super) struct Pipes {
    pub reader: os_pipe::PipeReader,
    pub writer: os_pipe::PipeWriter,
}

impl Process {
    pub(super) fn launch(program: &Path, extra: &[String]) -> Result<(Self, Pipes)> {
        remove_left_over(&std::env::temp_dir());
        let profile = tempfile::Builder::new()
            .prefix(PROFILE)
            .tempdir()
            .context("could not make a folder for the browser's profile")?;
        // Locked before it has its name, so another hub tidying up never
        // finds it free.
        let making = profile.path().join("making");
        let lock = File::create(&making)?;
        lock.lock_exclusive()?;
        std::fs::rename(&making, profile.path().join(LOCK))?;
        let settings = profile.path().join("Default");
        std::fs::create_dir(&settings)?;
        std::fs::write(settings.join("Preferences"), PREFERENCES)?;

        let (their_reader, writer) = os_pipe::pipe()?;
        let (reader, their_writer) = os_pipe::pipe()?;
        let mut command = Command::new(program);
        command
            .args(switches(profile.path(), extra))
            .arg("--remote-debugging-pipe")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        give_pipes(&mut command, &their_reader, &their_writer)?;
        // The hub's own credentials are not the browser's.
        command.scrub_host_authority();
        #[cfg(windows)]
        let spawned = claudemon::child_job::Job::spawn(
            &mut command,
            claudemon::background_process::CREATION_FLAGS,
        );
        #[cfg(not(windows))]
        let spawned = command.spawn();
        // Chromium must hold the only copy of its ends: the pipe closing is
        // how each side learns that the other has gone.
        drop((command, their_reader, their_writer));
        let started = spawned.with_context(|| format!("could not start {}", program.display()))?;
        #[cfg(windows)]
        let (mut child, job) = started;
        #[cfg(not(windows))]
        let mut child = started;

        let errors = Arc::new(Mutex::new(VecDeque::<String>::new()));
        if let Some(stderr) = child.stderr.take() {
            let kept = errors.clone();
            let _ = std::thread::Builder::new()
                .name("browser-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                        let line = String::from_utf8_lossy(&line).trim().to_owned();
                        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                        if kept.len() == KEPT_LINES {
                            // The reason for a crash comes before its trace.
                            let keep = kept.iter().position(|l| l.contains(":FATAL:"));
                            kept.remove(usize::from(keep == Some(0)));
                        }
                        kept.push_back(line);
                    }
                });
        }
        Ok((
            Self {
                child,
                errors,
                #[cfg(windows)]
                job,
                profile: Some(profile),
                lock: Some(lock),
            },
            Pipes { reader, writer },
        ))
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Why Chromium said it stopped, for the error that it did not start.
    pub(super) fn last_words(&self) -> String {
        let errors = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
        why(&errors)
    }
}

/// What it died of, else the last things it said. A crash prints the reason
/// first and then its stack and registers, which tell a user nothing.
fn why(said: &VecDeque<String>) -> String {
    if let Some((_, fatal)) = said.iter().find_map(|line| line.split_once(":FATAL:")) {
        if fatal.contains("No usable sandbox") {
            return NO_SANDBOX.into();
        }
        return fatal
            .split_once("] ")
            .map_or(fatal, |(_, reason)| reason)
            .to_owned();
    }
    let told: Vec<&str> = said
        .iter()
        // It complains about a missing D-Bus on every headless machine.
        .filter(|line| !line.is_empty() && !line.contains("dbus/"))
        .map(String::as_str)
        .collect();
    told[told.len().saturating_sub(TOLD_LINES)..].join("\n")
}

impl Drop for Process {
    fn drop(&mut self) {
        // Nothing in a throwaway profile is worth a slower, cooperative exit.
        // Its helpers go too, also when it crashed: they live on for a moment
        // and would write its profile again. Nothing has waited for the child
        // yet, so its group is still its own, even if it is dead.
        #[cfg(unix)]
        kill_group(self.child.id() as i32);
        #[cfg(windows)]
        let _ = self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.lock.take();
        let Some(profile) = self.profile.take() else {
            return;
        };
        // A helper process on its way out may still be writing there.
        let path = profile.keep();
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::fs::remove_dir_all(&path).is_err() && path.exists() {
            if Instant::now() >= deadline {
                eprintln!("the browser's profile {} was not removed", path.display());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Kill everything in the group of a child nobody has waited for yet.
#[cfg(unix)]
fn kill_group(group: i32) {
    let _ = claudemon::child_group::signal(group, libc::SIGKILL);
    // XNU can finish a fork that was under way when its parent was killed, and
    // that child missed the signal. The group is only gone once a signal finds
    // nobody in it: XNU does not count zombies. Linux restarts such a fork, and
    // does count them, so there once is enough and all there is to do.
    #[cfg(target_os = "macos")]
    {
        let deadline = Instant::now() + Duration::from_secs(1);
        // SAFETY: plain signal; the unreaped child keeps the group its own.
        while unsafe { libc::kill(-group, libc::SIGKILL) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Remove the profiles of hubs that ended without doing it: nobody holds
/// their lock.
fn remove_left_over(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(PROFILE)
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let path = entry.path();
        // No lock file: another hub is making this folder right now.
        if File::open(path.join(LOCK)).is_ok_and(|lock| lock.try_lock_exclusive().is_ok()) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Chromium reads its commands from file 3 and answers on file 4.
#[cfg(unix)]
fn give_pipes(
    command: &mut Command,
    reader: &os_pipe::PipeReader,
    writer: &os_pipe::PipeWriter,
) -> Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let (reader, writer) = (reader.as_raw_fd(), writer.as_raw_fd());
    command.process_group(0);
    // SAFETY: only async-signal-safe calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            // Either end may itself be 3 or 4, so move both out of the way
            // first. dup2 leaves its copy open across the exec.
            let from = libc::fcntl(reader, libc::F_DUPFD_CLOEXEC, 10);
            let to = libc::fcntl(writer, libc::F_DUPFD_CLOEXEC, 10);
            if from < 0 || to < 0 || libc::dup2(from, 3) < 0 || libc::dup2(to, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}
/// Windows has no numbered files: the handles are inherited and named.
#[cfg(windows)]
fn give_pipes(
    command: &mut Command,
    reader: &os_pipe::PipeReader,
    writer: &os_pipe::PipeWriter,
) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [reader.as_raw_handle(), writer.as_raw_handle()];
    for handle in handles {
        // SAFETY: both handles are open for the whole call.
        if unsafe { SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
            == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    command.arg(format!(
        "--remote-debugging-io-pipes={},{}",
        handles[0] as usize, handles[1] as usize
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_path_is_used_or_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("my-chrome");
        std::fs::write(&program, "").unwrap();
        assert_eq!(find(program.to_str().unwrap()).unwrap(), program);
        let error = find("/no/such/chrome").unwrap_err().to_string();
        assert!(
            error.contains("browser.path") && error.contains("/no/such/chrome"),
            "{error}"
        );
    }

    #[test]
    fn only_profiles_nobody_holds_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            path
        };
        let left = make("workspacer-browser-left");
        File::create(left.join(LOCK)).unwrap();
        let held = make("workspacer-browser-held");
        let lock = File::create(held.join(LOCK)).unwrap();
        lock.lock_exclusive().unwrap();
        let unlocked_yet = make("workspacer-browser-new");
        let other = make("someone-else");
        File::create(other.join(LOCK)).unwrap();
        remove_left_over(dir.path());
        assert!(!left.exists());
        assert!(held.exists() && unlocked_yet.exists() && other.exists());
    }

    /// Chromium's helpers can outlive its main process, and go on writing.
    #[cfg(unix)]
    #[test]
    fn helpers_of_a_crashed_chromium_do_not_bring_its_profile_back() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("chromium");
        // Written by another process: one of ours that still had it open for
        // writing could not start it.
        let script = r#"#!/bin/sh
for given; do case $given in --user-data-dir=*) profile=${given#*=};; esac; done
(for _ in $(seq 100); do mkdir -p "$profile/Default/Cache"; sleep 0.02; done) &
wait
"#;
        let written = Command::new("sh")
            .args(["-c", r#"printf %s "$1" > "$2" && chmod +x "$2""#, "sh"])
            .arg(script)
            .arg(&program)
            .status()
            .unwrap();
        assert!(written.success());
        let (process, _pipes) = Process::launch(&program, &[]).unwrap();
        let profile = process.profile.as_ref().unwrap().path().to_owned();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !profile.join("Default/Cache").exists() {
            assert!(Instant::now() < deadline, "the helper never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: the child is ours and not yet waited for.
        unsafe { libc::kill(process.pid() as i32, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(100));
        drop(process);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!profile.exists());
    }

    #[test]
    fn the_sandbox_goes_off_only_for_root_and_no_port_opens() {
        let given = switches(Path::new("/tmp/profile"), &["--extra".into()]);
        assert_eq!(given.last().unwrap(), "--extra");
        assert!(given.contains(&"--headless=new".to_owned()));
        assert!(given.contains(&"--user-data-dir=/tmp/profile".to_owned()));
        assert!(!given.iter().any(|s| s.contains("remote-debugging-port")));
        assert!(!given.iter().any(|s| s.contains("hide-scrollbars")));
        #[cfg(unix)]
        assert_eq!(
            given.contains(&"--no-sandbox".to_owned()),
            unsafe { libc::geteuid() } == 0
        );
    }

    #[test]
    fn a_crash_is_told_by_its_reason() {
        let said =
            |lines: &[&str]| why(&lines.iter().map(|&l| l.to_owned()).collect::<VecDeque<_>>());
        let trace = "#0 0x55a324eae1a3 (/usr/lib/chromium/chromium+0x76591a2)";
        assert_eq!(
            said(&[
                "[1:1:1225/08:FATAL:content/x.cc:9] Out of [shared] memory",
                trace
            ]),
            "Out of [shared] memory"
        );
        let sandbox = said(&[
            "[1:1:1225/08:FATAL:zygote.cc:145] No usable sandbox! If you want to live dangerously, --no-sandbox",
            trace,
        ]);
        assert!(sandbox.contains("browser.path") && !sandbox.contains("--no-sandbox"));
        assert_eq!(
            said(&["one", "", "[1:ERROR:dbus/bus.cc:1] no", "two"]),
            "one\ntwo"
        );
    }
}
