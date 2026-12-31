//! PTY plumbing for the wrapper.
//!
//! `tools/windows-contract-check` compiles this file on its own, without the
//! rest of the engine; its build script sets `pty_standalone`, which leaves
//! out the agent-shim backend.
//!
//! `portable-pty` exposes blocking `Read`/`Write` handles for the master
//! side. We bridge them to tokio with `spawn_blocking` for reads and a
//! plain `Mutex<Box<dyn Write>>` behind tokio tasks for writes.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use tokio::sync::mpsc;
#[path = "pty_owned.rs"]
mod owned;

/// A terminal agent: on a PTY this engine owns, or on one an agent shim owns
/// (see [`crate::agent_shim`]), in which case the agent can outlive the
/// engine. The free functions below work on either.
pub struct PtyHandle {
    backend: Backend,
}

enum Backend {
    Local(LocalPty),
    #[cfg(not(pty_standalone))]
    Shim(ShimPty),
}

/// A PTY pair owned by this engine.
pub struct LocalPty {
    pub master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    pub writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    scope: Arc<owned::Scope>,
}

/// A terminal an agent shim owns; input, resizes and signals go to the shim.
#[cfg(not(pty_standalone))]
pub struct ShimPty {
    process: Mutex<crate::agent_shim::shim::ShimProcess>,
    /// Held, never written: dropping it would close the agent's input.
    _stdin: Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>,
    stdout: Mutex<Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>>,
}

impl PtyHandle {
    /// The engine-owned PTY, when this is one.
    pub fn local(&self) -> Option<&LocalPty> {
        match &self.backend {
            Backend::Local(local) => Some(local),
            #[cfg(not(pty_standalone))]
            Backend::Shim(_) => None,
        }
    }

    /// Whether an agent shim owns this terminal (so the agent may be left
    /// running when the engine detaches).
    pub fn is_shim(&self) -> bool {
        !matches!(self.backend, Backend::Local(_))
    }

    /// The child's own process id, wherever it runs; `None` once it is gone.
    pub fn child_pid(&self) -> Option<u32> {
        match &self.backend {
            Backend::Local(local) => {
                let mut child = local.child.lock().expect("PTY child mutex poisoned");
                match child.try_wait() {
                    Ok(None) => child.process_id(),
                    _ => None,
                }
            }
            #[cfg(not(pty_standalone))]
            Backend::Shim(shim) => {
                let shim = shim.lock();
                shim.exit_status().is_none().then(|| shim.id())
            }
        }
    }

    /// A reattached shim's terminal.
    #[cfg(not(pty_standalone))]
    pub fn from_shim(mut process: crate::agent_shim::shim::ShimProcess) -> Result<Self> {
        let io = process
            .take_io()
            .context("the shim connection has no streams")?;
        Ok(Self {
            backend: Backend::Shim(ShimPty {
                process: Mutex::new(process),
                _stdin: Mutex::new(io.stdin),
                stdout: Mutex::new(Some(io.stdout)),
            }),
        })
    }

    /// See [`crate::agent_shim::AgentProcess::stint`]. Empty for a terminal
    /// this engine owns.
    #[cfg(not(pty_standalone))]
    pub fn stint(&self) -> String {
        match &self.backend {
            Backend::Local(_) => String::new(),
            Backend::Shim(shim) => shim.lock().stint(),
        }
    }

    /// See [`crate::agent_shim::AgentProcess::stint_before`].
    #[cfg(not(pty_standalone))]
    pub fn stint_before(&self) -> Option<String> {
        match &self.backend {
            Backend::Local(_) => None,
            Backend::Shim(shim) => shim.lock().stint_before(),
        }
    }

    /// Replace what a later engine reads to drive this agent.
    #[cfg(not(pty_standalone))]
    pub fn update_record(&self, record: &crate::agent_shim::EngineRecord) {
        if let Backend::Shim(shim) = &self.backend {
            shim.lock().update_record(record);
        }
    }

    /// The window size a shim reported when connected.
    pub fn shim_size(&self) -> Option<(u16, u16)> {
        match &self.backend {
            Backend::Local(_) => None,
            #[cfg(not(pty_standalone))]
            Backend::Shim(shim) => shim.lock().size(),
        }
    }

    /// Stop the agent if it still runs, and collect it. Blocks: call on a
    /// blocking thread.
    pub fn reap_blocking(&self) {
        match &self.backend {
            Backend::Local(local) => {
                let mut child = local.child.lock().expect("PTY child mutex poisoned");
                // Already exited (the common EOF path) → try_wait reaps it.
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            #[cfg(not(pty_standalone))]
            Backend::Shim(shim) => {
                shim.lock().release();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while shim.lock().exit_status().is_none() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }
}

#[cfg(not(pty_standalone))]
impl ShimPty {
    fn lock(&self) -> std::sync::MutexGuard<'_, crate::agent_shim::shim::ShimProcess> {
        self.process.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        let sent = self.lock().send(workspacer_shim::ToShim::In {
            d: workspacer_shim::encode_bytes(bytes),
        });
        anyhow::ensure!(sent, "the agent shim connection is gone");
        Ok(())
    }

    fn exit_status(&self) -> Option<portable_pty::ExitStatus> {
        self.lock()
            .exit_status()
            .map(|exit| match (exit.code, exit.signal) {
                (Some(code), _) => portable_pty::ExitStatus::with_exit_code(code as u32),
                (None, Some(signal)) => {
                    portable_pty::ExitStatus::with_signal(&format!("signal {signal}"))
                }
                (None, None) => portable_pty::ExitStatus::with_exit_code(1),
            })
    }
}

/// Spawn a terminal agent: under an agent shim when shims are on and
/// `record` says how a later engine would drive it again, else (or when the
/// shim cannot start) on a PTY this engine owns, like [`spawn`]. Must run
/// inside a tokio runtime.
#[cfg(not(pty_standalone))]
pub fn spawn_agent(
    argv: &[String],
    cwd: &str,
    size: PtySize,
    extra_env: &std::collections::HashMap<String, String>,
    record: Option<&crate::agent_shim::EngineRecord>,
) -> Result<PtyHandle> {
    if let (Some(settings), Some(record)) = (crate::agent_shim::settings(), record) {
        match spawn_shim(&settings, argv, cwd, size, extra_env, record) {
            Ok(handle) => return Ok(handle),
            Err(error) => tracing::warn!(
                session = %record.session_id,
                %error,
                "agent shim failed to start; spawning the terminal agent directly"
            ),
        }
    }
    let handle = spawn(argv, cwd, size, extra_env)?;
    if let (Some(record), Some(pid)) = (record, handle.child_pid()) {
        crate::session_load::note_agent(&record.session_id, pid);
    }
    Ok(handle)
}

#[cfg(not(pty_standalone))]
fn spawn_shim(
    settings: &crate::agent_shim::Settings,
    argv: &[String],
    cwd: &str,
    size: PtySize,
    extra_env: &std::collections::HashMap<String, String>,
    record: &crate::agent_shim::EngineRecord,
) -> Result<PtyHandle> {
    let program = argv.first().context("empty command")?;
    let mut command = std::process::Command::new(program);
    command.args(&argv[1..]).current_dir(cwd);
    // The same environment `spawn` builds: the daemon's own, what terminal
    // this is, the caller's overrides on top, never a host authority key.
    command.envs(terminal_env(extra_env));
    if let Some(path) = crate::child_env::grown_path() {
        command.env("PATH", path);
    }
    for (key, value) in extra_env {
        if crate::child_env::is_host_authority(std::ffi::OsStr::new(key)) {
            command.env_remove(key);
        } else {
            command.env(key, value);
        }
    }
    for (key, _) in std::env::vars_os() {
        if crate::child_env::is_host_authority(&key) {
            command.env_remove(key);
        }
    }
    for key in crate::child_env::HOST_AUTHORITY_KEYS {
        command.env_remove(key);
    }
    let process = crate::agent_shim::shim::spawn_now(
        settings,
        &command,
        record,
        Some((size.cols, size.rows)),
    )?;
    PtyHandle::from_shim(process)
}

/// What a program in the PTY is told about its terminal: the clients' screens
/// read xterm sequences in 24-bit colour. The daemon's own `TERM` never says:
/// started from a desktop launcher it has none (no colour, `clear` and `less`
/// complain), and from a terminal it names that one.
const TERMINAL_ENV: [(&str, &str); 2] = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];

/// [`TERMINAL_ENV`] and [`missing_locale`], for either way of spawning.
fn terminal_env(
    extra_env: &std::collections::HashMap<String, String>,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    TERMINAL_ENV.into_iter().chain(missing_locale(extra_env))
}

/// A UTF-8 character set for a program that would start without any: a
/// desktop launcher or a container often sets no locale, and programs then
/// print `?` for what the clients' screens, which read UTF-8, could show.
/// Whatever is set, by the daemon's environment or `extra_env`, is the
/// user's own and stays, UTF-8 or not. Only `LC_CTYPE`: a shell's profile
/// that reads the user's `LANG` when there is none still does, and nothing
/// here picks a language.
#[cfg(unix)]
fn missing_locale(
    extra_env: &std::collections::HashMap<String, String>,
) -> Option<(&'static str, &'static str)> {
    // An empty one counts as unset (POSIX).
    let set = |key: &str| match extra_env.get(key) {
        Some(value) => !value.is_empty(),
        None => std::env::var_os(key).is_some_and(|value| !value.is_empty()),
    };
    // macOS had no C.UTF-8 for a long time, and always had this one.
    let utf8 = if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    };
    (!["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(set)).then_some(("LC_CTYPE", utf8))
}

/// Windows consoles have a code page, not a locale variable.
#[cfg(not(unix))]
fn missing_locale(
    _: &std::collections::HashMap<String, String>,
) -> Option<(&'static str, &'static str)> {
    None
}

/// Spawn a command in a new PTY.
///
/// `extra_env` is merged on top of the daemon's current environment.  The
/// overrides are passed directly into the `CommandBuilder` rather than being
/// applied to the process-global environment, which eliminates the data race
/// that existed when two concurrent spawns with overlapping keys both called
/// `std::env::set_var`.
pub fn spawn(
    argv: &[String],
    cwd: &str,
    size: PtySize,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<PtyHandle> {
    let pty_system = native_pty_system();
    let pair = pty_system.openpty(size).context("openpty failed")?;

    let mut cmd = CommandBuilder::new(&argv[0]);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    cmd.cwd(cwd);
    // Pass through current env so the child sees the same shell/tool config,
    // then layer the caller-supplied overrides on top.  Both steps are local
    // to this CommandBuilder — no process-global mutation occurs.
    for (k, v) in std::env::vars_os() {
        if crate::child_env::is_host_authority(&k) {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    for (k, v) in terminal_env(extra_env) {
        cmd.env(k, v);
    }
    if let Some(path) = crate::child_env::grown_path() {
        cmd.env("PATH", path);
    }
    for (k, v) in extra_env {
        if crate::child_env::is_host_authority(std::ffi::OsStr::new(k)) {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    // Preserve portable-pty's shell/Windows registry defaults while excluding
    // authority keys that may have entered through that base environment.
    for key in crate::child_env::HOST_AUTHORITY_KEYS {
        cmd.env_remove(key);
    }

    #[cfg(windows)]
    cmd.set_windows_creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);

    let child = pair
        .slave
        .spawn_command(cmd)
        .context("spawning child in PTY")?;
    // Once the child has the slave, we don't need it.
    drop(pair.slave);

    let master = Arc::new(Mutex::new(pair.master));
    let (child, scope) = owned::wrap(child, master.clone())?;
    let writer = {
        let master = master.lock().expect("PTY master mutex poisoned");
        master.take_writer()
    }
    .context("taking PTY writer")?;
    Ok(PtyHandle {
        backend: Backend::Local(LocalPty {
            master,
            writer: Arc::new(Mutex::new(writer)),
            child: Arc::new(Mutex::new(child)),
            scope,
        }),
    })
}

/// Spawn a blocking reader that pumps PTY output to an mpsc channel.
/// `tx` carries owned `Vec<u8>` chunks (each up to 8 KiB). Channel close
/// signals EOF / child exit.
pub fn start_reader(handle: &PtyHandle, tx: mpsc::UnboundedSender<Vec<u8>>) -> Result<()> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => {
            let stdout = shim
                .stdout
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
                .context("the shim terminal's reader is already started")?;
            let runtime = tokio::runtime::Handle::try_current()
                .context("a shim terminal's reader needs a tokio runtime")?;
            runtime.spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut stdout = stdout;
                let mut buf = vec![0u8; 8192];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            return Ok(());
        }
    };
    let master = local.master.clone();
    let mut reader = {
        let m = master.lock().expect("PTY master mutex poisoned");
        m.try_clone_reader().context("clone PTY reader")?
    };
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    tracing::debug!(?err, "PTY reader ended");
                    break;
                }
            }
        }
    });
    Ok(())
}

pub async fn write_bytes(handle: &PtyHandle, bytes: &[u8]) -> Result<()> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => return shim.write(bytes),
    };
    let writer = local.writer.clone();
    let chunk = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut w = writer.lock().expect("PTY writer mutex poisoned");
        w.write_all(&chunk)?;
        w.flush()?;
        Ok(())
    })
    .await
    .context("join write task")??;
    Ok(())
}

/// Synchronous PTY write for callers already running on a blocking thread.
///
/// The async `write_bytes` dispatches a `spawn_blocking`; calling it via
/// `Handle::block_on` from inside another blocking thread re-enters the runtime
/// (deadlocks on a current-thread runtime, exhausts the blocking pool on a
/// multi-thread one). The stdin pump is already on its own `spawn_blocking`
/// thread, so it writes directly to the PTY writer here instead.
pub fn write_bytes_blocking(handle: &PtyHandle, bytes: &[u8]) -> Result<()> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => return shim.write(bytes),
    };
    let mut w = local.writer.lock().expect("PTY writer mutex poisoned");
    w.write_all(bytes)?;
    w.flush()?;
    Ok(())
}

/// Signal only the verified owned PTY session/group (or per-child Windows job).
/// The direct-child mutex excludes concurrent reap before numeric Unix signals.
pub fn signal_child(handle: &PtyHandle, sig: crate::protocol::Signal) -> Result<()> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => {
            let signal = match sig {
                // The shim protocol speaks POSIX numbers on every platform.
                crate::protocol::Signal::Sigint => 2,
                crate::protocol::Signal::Sigterm => 15,
                crate::protocol::Signal::Sigkill => 9,
            };
            let sent = shim.lock().send(workspacer_shim::ToShim::Signal { signal });
            anyhow::ensure!(sent, "the agent shim connection is gone");
            return Ok(());
        }
    };
    let _child = local.child.lock().expect("PTY child mutex poisoned");
    local.scope.signal(sig).context("signal owned PTY")
}

/// A blocking waiter that releases the child mutex between polls, so an external
/// wrapper's lifetime wait does not prevent another thread from terminating it.
/// It runs for a terminal's whole life, so it polls at a pace a person cannot
/// tell from instant rather than 50 wakeups a second; a blocking wait would
/// have to hold the mutex that `signal_child` needs.
pub fn wait_child(handle: &PtyHandle) -> Result<portable_pty::ExitStatus> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => loop {
            if let Some(status) = shim.exit_status() {
                return Ok(status);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        },
    };
    loop {
        if let Some(status) = local
            .child
            .lock()
            .expect("PTY child mutex poisoned")
            .try_wait()?
        {
            return Ok(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Non-blocking check whether the PTY child has already exited. Used by hybrid
/// managed adapters to notice their TUI dying so the whole session tears down
/// (rather than leaving the driver + provider server running against a dead
/// thread). Reaps the child if it has exited, so it doesn't linger as a zombie.
pub fn has_exited(handle: &PtyHandle) -> bool {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => return shim.exit_status().is_some(),
    };
    let mut child = local.child.lock().expect("PTY child mutex poisoned");
    matches!(child.try_wait(), Ok(Some(_)))
}

pub async fn resize(handle: &PtyHandle, cols: u16, rows: u16) -> Result<()> {
    let local = match &handle.backend {
        Backend::Local(local) => local,
        #[cfg(not(pty_standalone))]
        Backend::Shim(shim) => {
            let sent = shim
                .lock()
                .send(workspacer_shim::ToShim::Resize { cols, rows });
            anyhow::ensure!(sent, "the agent shim connection is gone");
            return Ok(());
        }
    };
    let master = local.master.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let m = master.lock().expect("PTY master mutex poisoned");
        m.resize(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    })
    .await
    .context("join resize task")??;
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_job_tests {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };

    #[test]
    fn conpty_job_confines_a_child_that_forks_immediately_without_input() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant.pid");
        let mut argv = vec![std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()];
        argv.extend(crate::child_job::tests::immediate_arguments());
        let environment = std::collections::HashMap::from([
            (
                "WORKSPACER_JOB_TEST_MARKER".into(),
                marker.to_string_lossy().into_owned(),
            ),
            ("WORKSPACER_JOB_TEST_WAIT_FOR_STDIN".into(), "0".into()),
        ]);
        let handle = spawn(
            &argv,
            directory.path().to_str().unwrap(),
            PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
            &environment,
        )
        .unwrap();
        // Drain ConPTY output concurrently so closing its console cannot wait
        // for an unread screen buffer. The child itself has no stdin gate.
        let (tx, _rx) = mpsc::unbounded_channel();
        start_reader(&handle, tx).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let descendant = loop {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                    assert!(!raw.is_null());
                    break unsafe { OwnedHandle::from_raw_handle(raw) };
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "ConPTY immediate-fork fixture did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        signal_child(&handle, crate::protocol::Signal::Sigkill).unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5000) },
            WAIT_OBJECT_0,
            "ConPTY descendant escaped its creation-time job ownership"
        );
        wait_child(&handle).unwrap();
    }
}

/// How much of a reattached terminal agent's earlier output is replayed: the
/// screen buffer keeps less than this, and the agent redraws anyway.
const REPLAY_TAIL: usize = 512 * 1024;

/// The end of a terminal's output, prefixed with the bracketed-paste switch
/// it last set (that state gates message delivery and is set once, early).
pub fn replay_tail(output: &[u8]) -> Vec<u8> {
    const ON: &[u8] = b"\x1b[?2004h";
    const OFF: &[u8] = b"\x1b[?2004l";
    let last = |needle: &[u8]| output.windows(needle.len()).rposition(|w| w == needle);
    let paste = match (last(ON), last(OFF)) {
        (Some(on), Some(off)) if on > off => Some(ON),
        (Some(_), None) => Some(ON),
        _ => None,
    };
    let start = output.len().saturating_sub(REPLAY_TAIL);
    let mut replay = paste.map(<[u8]>::to_vec).unwrap_or_default();
    replay.extend_from_slice(&output[start..]);
    replay
}
