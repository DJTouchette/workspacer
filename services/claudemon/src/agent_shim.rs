//! Agent shims, engine side: run an agent under `wks-shim` so it survives the
//! engine restarting (an update, a crash) and can be picked up again.
//!
//! The shim binary and its protocol live in `crates/workspacer-shim`; read
//! that crate's docs first. This module:
//!
//! - decides whether shims are used ([`configure`], from
//!   `WORKSPACER_AGENT_SHIM`) and where their state, sockets and binary live;
//! - starts an agent under a shim ([`AgentProcess::spawn`]), falling back to a
//!   direct [`ProviderGroup`] when shims are off or the shim cannot start;
//! - presents either kind through one interface ([`AgentProcess`]), so a
//!   driver reads stdout, writes stdin, waits for exit and tears down the
//!   same way for both;
//! - finds shims a previous engine left running ([`discover`]) and reconnects
//!   to them ([`attach`]), returning their journal for the driver to replay.
//!
//! Shims are on by default wherever the `wks-shim` binary sits beside the
//! running executable (`WORKSPACER_AGENT_SHIM=0` turns them off). What a
//! shimmed agent does when its engine stops depends on [`detaching`]: an
//! orderly shutdown (the user quits) still stops its agents, as it always
//! has; a crash leaves them running. An update restart sets detach first
//! ([`set_detach_on_shutdown`], from the app's updater), so its orderly
//! shutdown leaves them running too; `WORKSPACER_AGENT_SHIM=detach` makes
//! every shutdown do that.
//!
//! Unix shims listen on a socket only the user can open; Windows shims on
//! loopback TCP, and a client must present the token from the shim's
//! user-private info file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::provider_group::{ProviderGroup, Teardown};

pub use workspacer_shim::Stream;

/// Unset or `1`/`on`: agents run under shims (when the binary is there) and
/// an orderly shutdown still stops them; an update restart detaches first.
/// `detach`: every orderly shutdown leaves them running. `0`/`off`: no shims.
pub const MODE_ENV: &str = "WORKSPACER_AGENT_SHIM";
/// The `wks-shim` binary to use. Default: next to the running executable.
pub const BIN_ENV: &str = "WORKSPACER_SHIM_BIN";
/// How long a shim waits for an engine before stopping its agent.
pub const ORPHAN_ENV: &str = "WORKSPACER_SHIM_ORPHAN_SECS";
const DEFAULT_ORPHAN: Duration = Duration::from_secs(30 * 60);
const BIN_NAME: &str = if cfg!(windows) {
    "wks-shim.exe"
} else {
    "wks-shim"
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    On,
    Detach,
}

impl Mode {
    pub fn parse(value: Option<&str>) -> Mode {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("0" | "off" | "false" | "no") => Mode::Off,
            Some("detach") => Mode::Detach,
            _ => Mode::On,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// The installed copy of the shim binary (see [`install_binary`]).
    pub bin: PathBuf,
    /// One directory per shim: journal, shim and engine records.
    pub state_root: PathBuf,
    /// Sockets, kept short for the platform's socket path limit.
    pub socket_root: PathBuf,
    pub orphan: Duration,
}

static SETTINGS: RwLock<Option<Arc<Settings>>> = RwLock::new(None);
static DETACH: AtomicBool = AtomicBool::new(false);
/// Sessions currently driven through a shim in this engine, or [`Dormant`].
static LIVE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The active settings, or `None` when shims are off.
pub fn settings() -> Option<Arc<Settings>> {
    SETTINGS.read().unwrap().clone()
}

/// Whether an orderly engine shutdown should leave shimmed agents running.
pub fn detaching() -> bool {
    DETACH.load(Ordering::Acquire)
}

/// Leave shimmed agents running on the next orderly shutdown (an update
/// restart), or stop them as usual.
pub fn set_detach_on_shutdown(detach: bool) {
    DETACH.store(detach, Ordering::Release);
}

/// How long a shim waits for an engine before it stops its agent and goes.
pub(crate) fn orphan_limit() -> Duration {
    settings().map_or(DEFAULT_ORPHAN, |settings| settings.orphan)
}

/// Whether an orderly shutdown that detaches leaves this session to the next
/// engine: its agent runs under a shim, or it is a [`Dormant`] one.
pub fn is_shimmed(session_id: &str) -> bool {
    LIVE.lock().unwrap().iter().any(|id| id == session_id)
}

fn note_live(session_id: &str, live: bool) {
    let mut ids = LIVE.lock().unwrap();
    if live {
        ids.push(session_id.to_string());
    } else if let Some(index) = ids.iter().position(|id| id == session_id) {
        ids.swap_remove(index);
    }
}

/// Agents a previous engine was stopping when it exited, by session, until
/// each is gone (its channel then closes or reads true).
static LEAVING: Mutex<Vec<(String, tokio::sync::watch::Receiver<bool>)>> = Mutex::new(Vec::new());

/// Forget the settings when the daemon that configured them stops.
pub fn reset() {
    LEAVING.lock().unwrap().clear();
    *SETTINGS.write().unwrap() = None;
    DETACH.store(false, Ordering::Release);
}

/// Use these settings directly instead of the environment (a host that
/// manages its own shim binary, or a test).
pub fn install(settings: Settings, detach: bool) -> Arc<Settings> {
    let settings = Arc::new(settings);
    DETACH.store(detach, Ordering::Release);
    *SETTINGS.write().unwrap() = Some(settings.clone());
    settings
}

/// Read `WORKSPACER_AGENT_SHIM` and set up shims for a daemon whose database
/// is `db_path`. Returns `None` (and logs why) when they are off or unusable.
pub fn configure(db_path: &Path) -> Option<Arc<Settings>> {
    let mode = Mode::parse(std::env::var(MODE_ENV).ok().as_deref());
    if mode == Mode::Off {
        return None;
    }
    let settings = match build_settings(db_path) {
        Ok(settings) => Arc::new(settings),
        Err(error) => {
            tracing::warn!(%error, "agent shims requested but unavailable; spawning agents directly");
            return None;
        }
    };
    tracing::info!(
        bin = %settings.bin.display(),
        state = %settings.state_root.display(),
        detach = mode == Mode::Detach,
        "agent shims on"
    );
    // A host that gave up on this start may have asked for it already.
    DETACH.fetch_or(mode == Mode::Detach, Ordering::AcqRel);
    *SETTINGS.write().unwrap() = Some(settings.clone());
    Some(settings)
}

fn build_settings(db_path: &Path) -> anyhow::Result<Settings> {
    let state_root = db_path
        .parent()
        .map(|dir| dir.join("agent-shims"))
        .ok_or_else(|| anyhow::anyhow!("database path has no parent directory"))?;
    private_dir(&state_root)?;
    let source = match std::env::var_os(BIN_ENV) {
        Some(path) => PathBuf::from(path),
        // macOS names the link a command was started through; the shim is
        // beside the program itself.
        None => std::env::current_exe()
            .map(|exe| exe.canonicalize().unwrap_or(exe))?
            .parent()
            .map(|dir| dir.join(BIN_NAME))
            .ok_or_else(|| anyhow::anyhow!("executable has no directory"))?,
    };
    anyhow::ensure!(source.is_file(), "no shim binary at {}", source.display());
    let bin = install_binary(&source, &state_root.join("bin"))?;
    let orphan = std::env::var(ORPHAN_ENV)
        .ok()
        .and_then(|secs| secs.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_ORPHAN);
    Ok(Settings {
        bin,
        socket_root: socket_root(&state_root),
        state_root,
        orphan,
    })
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// FNV-1a: a stable name for a binary's content, not a security check.
fn content_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Copy the shim binary to `<bin_root>/<content hash>/wks-shim` and run it
/// from there. Running shims then never pin a file in the install folder,
/// so an update can replace the install while agents keep running (Windows
/// refuses to overwrite a running executable; macOS replaces the whole app
/// bundle), and shims of different versions can run side by side.
pub fn install_binary(source: &Path, bin_root: &Path) -> anyhow::Result<PathBuf> {
    let bytes = std::fs::read(source)?;
    let dir = bin_root.join(format!("{:016x}", content_hash(&bytes)));
    let target = dir.join(BIN_NAME);
    if target.is_file() {
        return Ok(target);
    }
    private_dir(&dir)?;
    let tmp = dir.join(format!("{BIN_NAME}.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::rename(&tmp, &target)?;
    Ok(target)
}

/// A short socket directory, unique per state root. Unix socket paths are
/// limited to ~104 bytes, which app data paths can exceed on their own.
fn socket_root(state_root: &Path) -> PathBuf {
    let tag = format!(
        "{:08x}",
        content_hash(state_root.as_os_str().as_encoded_bytes()) as u32
    );
    #[cfg(unix)]
    let uid = nix::unistd::getuid().as_raw();
    #[cfg(not(unix))]
    let uid = 0;
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("wks-shims"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("wks-shims-{uid}")));
    let root = base.join(&tag);
    // `<root>/<32 hex>.sock` must fit. (Windows shims listen on loopback
    // TCP, so the path there is only a name.)
    if cfg!(windows) || root.as_os_str().len() + 38 < 100 {
        root
    } else {
        PathBuf::from(format!("/tmp/wks-shims-{uid}")).join(tag)
    }
}

/// What the engine records about an agent before starting its shim:
/// everything a later engine needs to drive it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineRecord {
    pub session_id: String,
    /// e.g. `claude`.
    pub provider: String,
    /// e.g. `stream`.
    pub transport: String,
    /// The provider driver's own launch configuration.
    pub config: serde_json::Value,
}

/// Appended to a record's `transport` while its agent is a pre-warm no
/// engine has adopted (`stream` becomes `stream+prewarm`). A later engine
/// kills such an agent instead of reattaching it, and an engine that does
/// not know the suffix has no driver for the transport and leaves it to the
/// shim, which kills it itself (see [`workspacer_shim::PREWARM_FILE`]).
pub const PREWARM_SUFFIX: &str = "+prewarm";

impl EngineRecord {
    /// Whether this is an unadopted pre-warm's record.
    pub fn is_prewarm(&self) -> bool {
        self.transport.ends_with(PREWARM_SUFFIX)
    }
}

/// One record of a reconnected shim's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub stream: Stream,
    pub data: Vec<u8>,
}

/// How a shimmed agent ended, as far as the engine knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShimExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// The connection to the shim was lost without an exit report.
    pub lost: bool,
}

/// The agent's pipes, whichever kind of process owns them.
pub struct AgentIo {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
}

/// An agent process: owned directly by this engine, or by a shim.
pub enum AgentProcess {
    Group(ProviderGroup),
    Shim(shim::ShimProcess),
    /// One that died with its shim. Only its journal is left, for its driver
    /// to replay; it says no more, and what is written to it goes nowhere.
    Gone {
        dir: PathBuf,
    },
}

impl AgentProcess {
    /// Spawn `command` under a shim when shims are on and `record` is given,
    /// else (or if the shim cannot start) directly as a [`ProviderGroup`].
    /// The command's pipes must be configured as piped.
    pub async fn spawn(
        command: &mut tokio::process::Command,
        record: Option<&EngineRecord>,
    ) -> std::io::Result<Self> {
        if let (Some(settings), Some(record)) = (settings(), record) {
            match shim::spawn(&settings, command, record, None).await {
                Ok(shim) => return Ok(AgentProcess::Shim(shim)),
                Err(error) => tracing::warn!(
                    session = %record.session_id,
                    %error,
                    "agent shim failed to start; spawning the agent directly"
                ),
            }
        }
        let group = ProviderGroup::spawn(command)?;
        if let Some(record) = record {
            crate::session_load::note_agent(&record.session_id, group.id());
        }
        Ok(AgentProcess::Group(group))
    }

    /// The agent's own pid (not the shim's).
    pub fn id(&self) -> u32 {
        match self {
            AgentProcess::Group(group) => group.id(),
            AgentProcess::Shim(shim) => shim.id(),
            AgentProcess::Gone { .. } => 0,
        }
    }

    pub fn is_shim(&self) -> bool {
        !matches!(self, AgentProcess::Group(_))
    }

    /// Whether only its journal is left ([`Self::Gone`]).
    pub fn is_gone(&self) -> bool {
        matches!(self, AgentProcess::Gone { .. })
    }

    /// A name for this process that no other has, the same for every engine
    /// that connects to it: what a driver counts its records under
    /// (`session::conversation::source`). Take it once, as an agent that only
    /// this engine can know gets a new one each time.
    pub fn life(&self) -> String {
        match self {
            AgentProcess::Group(_) => uuid::Uuid::new_v4().to_string(),
            AgentProcess::Shim(shim) => shim.life(),
            AgentProcess::Gone { dir } => shim::life_of(dir),
        }
    }

    /// This engine's time with the agent, by name: what it leaves for the next
    /// engine carries it.
    pub fn stint(&self) -> String {
        match self {
            AgentProcess::Shim(shim) => shim.stint(),
            _ => self.life(),
        }
    }

    /// The [`Self::stint`] just before this one. Something left in any other
    /// is out of date: another engine drove the agent since (an older version,
    /// which does not know of it). `None` when that cannot be told.
    pub fn stint_before(&self) -> Option<String> {
        match self {
            AgentProcess::Shim(shim) => shim.stint_before(),
            _ => None,
        }
    }

    /// Whether the shim this agent was reattached through reported a write
    /// to the agent's stdin that its journal does not hold. Then a journal
    /// with no stdin records does not prove nothing was sent: a driver must
    /// not take it as an agent that was never initialized. False for an
    /// agent not under a shim, and from a shim that predates the report.
    pub fn stdin_unjournaled(&self) -> bool {
        match self {
            AgentProcess::Shim(shim) => shim.stdin_unjournaled(),
            _ => false,
        }
    }

    /// Whether the replay this agent was reattached with may be missing
    /// something the agent wrote to stdout: the shim reported a stdout
    /// append it could not journal, or the replay ended inside a line (that
    /// line is handed on as live output, so the replay's records do not
    /// hold it). Then no answer in the replay does not prove the agent never
    /// answered. False for an agent not under a shim.
    pub fn stdout_incomplete(&self) -> bool {
        match self {
            AgentProcess::Shim(shim) => shim.stdout_incomplete(),
            _ => false,
        }
    }

    /// Whether the shim reported a stdout append it could not journal: an
    /// answer the agent gave may be gone for good, not merely still on its
    /// way (unlike a line cut by the replay's end, whose rest arrives live).
    /// False for an agent not under a shim.
    pub fn stdout_unjournaled(&self) -> bool {
        match self {
            AgentProcess::Shim(shim) => shim.stdout_unjournaled(),
            _ => false,
        }
    }

    /// Kill the agent outright, with no chance to wind down (SIGKILL to its
    /// group, or terminating its job): for a pre-warm that took no turn,
    /// whose CLI would otherwise write to its session as it exits. Works
    /// without a runtime.
    pub fn kill(self) {
        match self {
            // Dropping the group SIGKILLs it before its pipes close.
            AgentProcess::Group(group) => drop(group),
            AgentProcess::Shim(mut shim) => shim.kill_now(),
            AgentProcess::Gone { .. } => {}
        }
    }

    /// A pre-warm started under a shim is adopted: a later engine now
    /// reattaches it as `record`'s session, and losing its engine no longer
    /// kills it. Nothing to do for an agent not under a shim. An error means
    /// the adoption may not hold (a later engine or the shim could still
    /// kill the agent as a pre-warm): the caller must not drive it.
    pub fn adopt_prewarm(&self, record: &EngineRecord) -> std::io::Result<()> {
        match self {
            AgentProcess::Shim(shim) => shim.adopt_prewarm(record),
            _ => Ok(()),
        }
    }

    /// Whether this agent's shim kills it as an unadopted pre-warm when its
    /// engine goes ([`workspacer_shim::ShimInfo::prewarm`]). False for an
    /// agent not under a shim.
    pub fn shim_kills_prewarm(&self) -> bool {
        match self {
            AgentProcess::Shim(shim) => shim.kills_prewarm(),
            _ => false,
        }
    }

    /// The shim connection, when this agent runs under one.
    pub fn into_shim(self) -> Option<shim::ShimProcess> {
        match self {
            AgentProcess::Shim(shim) => Some(shim),
            _ => None,
        }
    }

    /// Take the pipes. Call once.
    pub fn take_io(&mut self) -> std::io::Result<AgentIo> {
        let missing = |what| std::io::Error::other(format!("agent has no {what}"));
        match self {
            AgentProcess::Group(group) => {
                let child = group.child_mut();
                Ok(AgentIo {
                    // A command without piped stdin writes nowhere.
                    stdin: match child.stdin.take() {
                        Some(stdin) => Box::new(stdin),
                        None => Box::new(tokio::io::sink()),
                    },
                    stdout: Box::new(child.stdout.take().ok_or_else(|| missing("stdout"))?),
                    stderr: child
                        .stderr
                        .take()
                        .map(|e| Box::new(e) as Box<dyn AsyncRead + Send + Unpin>),
                })
            }
            AgentProcess::Shim(shim) => shim.take_io().ok_or_else(|| missing("pipes")),
            AgentProcess::Gone { .. } => Ok(AgentIo {
                stdin: Box::new(tokio::io::sink()),
                stdout: Box::new(tokio::io::empty()),
                stderr: None,
            }),
        }
    }

    /// Resolves once the agent has exited.
    pub async fn exited(&mut self) {
        match self {
            AgentProcess::Group(group) => group.exited().await,
            AgentProcess::Shim(shim) => shim.exited().await,
            AgentProcess::Gone { .. } => {}
        }
    }

    /// The agent's exit code, once known: after [`Self::shutdown`] for a
    /// direct group, as soon as the shim reports the exit for a shim.
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            AgentProcess::Group(group) => group.exit_code(),
            AgentProcess::Shim(shim) => shim.exit_status().and_then(|exit| exit.code),
            AgentProcess::Gone { .. } => None,
        }
    }

    /// How the agent exited, in words that follow its name, known when
    /// [`Self::exit_code`] is. `None` when only the shim was lost: the agent
    /// was not seen to exit.
    pub fn exit_words(&self) -> Option<String> {
        let (code, signal) = match self {
            AgentProcess::Group(group) => (group.exit_code(), group.exit_signal()),
            AgentProcess::Shim(shim) => match shim.exit_status() {
                Some(exit) if exit.lost => return None,
                exit => (exit.and_then(|e| e.code), exit.and_then(|e| e.signal)),
            },
            AgentProcess::Gone { .. } => return None,
        };
        Some(match (code, signal) {
            (_, Some(signal)) => format!("it was stopped by signal {signal}"),
            (Some(code), None) => format!("it exited with code {code}"),
            (None, None) => "it exited".into(),
        })
    }

    /// Stop the agent and everything it started; see
    /// [`ProviderGroup::shutdown`]. A shim does the same steps itself. The
    /// journal goes with it, so what the chat takes from it must be saved.
    pub async fn shutdown(&mut self, grace: Duration) -> Teardown {
        match self {
            AgentProcess::Group(group) => group.shutdown(grace).await,
            AgentProcess::Shim(shim) => shim.shutdown(grace).await,
            AgentProcess::Gone { dir } => {
                let _ = std::fs::remove_dir_all(dir);
                Teardown::Graceful
            }
        }
    }
}

/// Start `command` under a shim, when shims are on. `None` when they are
/// off or the shim could not start: the caller starts the agent its own way.
pub async fn spawn_shimmed(
    command: &tokio::process::Command,
    record: &EngineRecord,
) -> Option<shim::ShimProcess> {
    let settings = settings()?;
    match shim::spawn(&settings, command, record, None).await {
        Ok(shim) => Some(shim),
        Err(error) => {
            tracing::warn!(
                session = %record.session_id,
                %error,
                "agent shim failed to start; spawning the agent directly"
            );
            None
        }
    }
}

/// A journal cut into whole lines, in the order the shim saw them. Each
/// stream is reassembled on its own (a line can span records); a stream's
/// unterminated tail is dropped. Stderr is left out.
pub fn journal_lines(records: Vec<Record>) -> Vec<(Stream, Vec<u8>)> {
    let (mut stdout, mut stdin) = (Vec::new(), Vec::new());
    let mut lines = Vec::new();
    for record in records {
        let buffer = match record.stream {
            Stream::Stdout => &mut stdout,
            Stream::Stdin => &mut stdin,
            Stream::Stderr => continue,
        };
        buffer.extend_from_slice(&record.data);
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            lines.push((record.stream, line));
        }
    }
    lines
}

/// A writer that keeps what it is given: stands in for an agent's stdin
/// while a driver replays a journal, so the replay's writes can be compared
/// with what the previous engine actually sent.
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    /// Everything written so far, as whole lines.
    pub fn lines(&self) -> Vec<Vec<u8>> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        bytes
            .split_inclusive(|b| *b == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    }
}

impl AsyncWrite for Capture {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Prefix of a [`Dormant`] session's state directory.
const DORMANT_PREFIX: &str = "dormant.";

/// A session that has no agent process between turns (Copilot runs one per
/// turn), recorded so a later engine can revive it like a shimmed one: its
/// engine record, plus whatever files the driver keeps beside it (a history
/// of the session's turns, say). Lives in the shim state root; follows the
/// same rule as a shim's agent: an orderly shutdown removes it unless the
/// engine is detaching, a crash leaves it for the next engine.
pub struct Dormant {
    session_id: String,
    dir: PathBuf,
    released: bool,
}

/// A [`Dormant`] session a previous engine left behind.
#[derive(Debug, Clone)]
pub struct FoundDormant {
    pub dir: PathBuf,
    pub record: EngineRecord,
}

impl Dormant {
    /// Record `record`'s session, when shims are on.
    pub fn create(record: &EngineRecord) -> Option<Dormant> {
        let settings = settings()?;
        let dir = settings.state_root.join(format!(
            "{DORMANT_PREFIX}{}.{}",
            sanitize(&record.session_id),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let created = private_dir(&dir).and_then(|()| {
            write_private(
                &dir.join(workspacer_shim::ENGINE_FILE),
                &serde_json::to_vec_pretty(record).unwrap_or_default(),
            )
        });
        match created {
            Ok(()) => Some(Dormant::at(dir, record)),
            Err(error) => {
                tracing::warn!(session = %record.session_id, %error, "could not record a dormant session");
                let _ = std::fs::remove_dir_all(&dir);
                None
            }
        }
    }

    /// Take over a dormant session a previous engine left.
    pub fn adopt(found: &FoundDormant) -> Dormant {
        Dormant::at(found.dir.clone(), &found.record)
    }

    /// Its session goes on in the next engine as one with a shim does.
    fn at(dir: PathBuf, record: &EngineRecord) -> Dormant {
        note_live(&record.session_id, true);
        Dormant {
            session_id: record.session_id.clone(),
            dir,
            released: false,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Replace the engine record (the session's settings changed).
    pub fn update(&self, record: &EngineRecord) {
        if let Err(error) = rewrite_record(&self.dir, record) {
            tracing::warn!(dir = %self.dir.display(), %error, "could not update an agent's engine record");
        }
    }

    /// The session ended: its record goes.
    pub fn release(mut self) {
        self.released = true;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for Dormant {
    fn drop(&mut self) {
        note_live(&self.session_id, false);
        if !self.released && !detaching() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Dormant sessions a previous engine left, oldest first.
pub fn discover_dormant(settings: &Settings) -> Vec<FoundDormant> {
    let Ok(entries) = std::fs::read_dir(&settings.state_root) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, FoundDormant)> = Vec::new();
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(DORMANT_PREFIX)
        {
            continue;
        }
        let dir = entry.path();
        let record = std::fs::read(dir.join(workspacer_shim::ENGINE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<EngineRecord>(&bytes).ok());
        match record {
            Some(record) => {
                let made = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                found.push((made, FoundDormant { dir, record }));
            }
            None => {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
    found.sort_by_key(|(made, _)| *made);
    found.into_iter().map(|(_, found)| found).collect()
}

/// The sessions with a record under `state_root`, of a shim or dormant: each
/// may have an agent still running, whether or not this engine reattached it
/// (or uses shims at all). An error when a record cannot be read, so a caller
/// about to delete something does not take silence for "none".
pub fn recorded_sessions(state_root: &Path) -> std::io::Result<std::collections::HashSet<String>> {
    let entries = match std::fs::read_dir(state_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(err) => return Err(err),
    };
    let mut sessions = std::collections::HashSet::new();
    for entry in entries {
        match std::fs::read(entry?.path().join(workspacer_shim::ENGINE_FILE)) {
            Ok(bytes) => {
                sessions.insert(serde_json::from_slice::<EngineRecord>(&bytes)?.session_id);
            }
            // Not a shim's folder, or one that went away meanwhile.
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(sessions)
}

/// The agents that run on with no engine beside the database `db_path`: the
/// session and process id of each. It leaves all as it is, so a command can
/// ask while an engine may be there.
pub fn left_running(db_path: &Path) -> Vec<(String, u32)> {
    let entries = db_path
        .parent()
        .map(|dir| dir.join("agent-shims").read_dir());
    let found = entries.into_iter().flatten().flatten().flatten();
    found
        .filter_map(|entry| shim::running(&entry.path()))
        .collect()
}

fn sanitize(id: &str) -> String {
    let clean: String = id
        .chars()
        .take(80)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "agent".into()
    } else {
        clean
    }
}

/// Replace the engine record in a state directory, atomically.
fn rewrite_record(dir: &Path, record: &EngineRecord) -> std::io::Result<()> {
    let tmp = dir.join(format!("{}.tmp", workspacer_shim::ENGINE_FILE));
    serde_json::to_vec_pretty(record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| write_private(&tmp, &bytes))
        .and_then(|()| std::fs::rename(&tmp, dir.join(workspacer_shim::ENGINE_FILE)))
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// A shim a previous engine left behind.
#[derive(Debug, Clone)]
pub struct Found {
    pub dir: PathBuf,
    pub info: workspacer_shim::ShimInfo,
    pub record: EngineRecord,
    /// The engine that ran it had told it to stop
    /// ([`workspacer_shim::STOPPING_FILE`]): on its way out, not left running.
    pub stopping: bool,
    /// The shim is gone and its agent with it; the journal is still there.
    pub dead: bool,
}

impl Found {
    /// See [`AgentProcess::life`].
    pub fn life(&self) -> String {
        shim::life_of(&self.dir)
    }

    /// Remove the state of a dead shim.
    pub fn discard(&self) {
        tracing::info!(dir = %self.dir.display(), "removing a dead agent shim's state");
        let _ = std::fs::remove_file(&self.info.socket);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Shims a previous engine left running under `settings.state_root`. State
/// whose shim is gone is removed on the way.
pub fn discover(settings: &Settings) -> Vec<Found> {
    let (dead, found): (Vec<_>, Vec<_>) = shim::discover(settings, false)
        .into_iter()
        .partition(|s| s.dead);
    dead.iter().for_each(Found::discard);
    found
}

/// [`discover`], killing the unadopted pre-warms among the shims found
/// instead of returning them: each is reconnected and killed outright in a
/// task of its own (it took no turn, and nothing would ever drive it). The
/// shim kills such an agent itself once its engine goes; this covers a shim
/// that missed that (one that predates the mark, or a mark it could not
/// see). Must run inside a runtime. Returns the other shims, and of the dead
/// ones those whose journal may hold words of the agent that nobody read.
pub fn discover_killing_prewarms(settings: &Settings) -> Vec<Found> {
    let (over, found): (Vec<_>, Vec<_>) = shim::discover(settings, true)
        .into_iter()
        .partition(|shim| shim.dead && (shim.stopping || shim.record.is_prewarm()));
    over.iter().for_each(Found::discard);
    let (prewarms, found): (Vec<_>, Vec<_>) =
        found.into_iter().partition(|shim| shim.record.is_prewarm());
    for prewarm in prewarms {
        tracing::info!(session = %prewarm.record.session_id, "killing a pre-warm a previous engine left");
        tokio::spawn(async move {
            if let Ok((agent, _)) = attach(&prewarm).await {
                agent.kill();
            }
        });
    }
    found
}

/// The agents a previous engine was stopping when it exited, taken out of
/// `found`: they are leaving, so nothing drives them again. Each is told to
/// stop once more (the engine may have died between the mark and its stop)
/// in a task of its own, and [`last_agent_gone`] waits for it. Must run
/// inside a runtime. Returns the other shims.
pub fn see_off_stopping(found: Vec<Found>) -> Vec<Found> {
    let (stopping, found): (Vec<_>, Vec<_>) = found.into_iter().partition(|shim| shim.stopping);
    for shim in stopping {
        let session = shim.record.session_id.clone();
        tracing::info!(%session, "an agent of the previous engine is still stopping");
        let (gone, watch) = tokio::sync::watch::channel(false);
        LEAVING.lock().unwrap().push((session, watch));
        tokio::spawn(async move {
            shim::see_off(&shim).await;
            // Nobody waiting is as good.
            let _ = gone.send(true);
        });
    }
    found
}

/// Tests only: `session` has such an agent until the sender says it is gone.
#[cfg(test)]
pub(crate) fn leaving_for_test(session: &str) -> tokio::sync::watch::Sender<bool> {
    let (gone, watch) = tokio::sync::watch::channel(false);
    LEAVING.lock().unwrap().push((session.to_owned(), watch));
    gone
}

/// Wait for the last agent of `session_id` that a previous engine was
/// stopping: a launch that continues its conversation reads what that agent
/// writes until it exits. Returns at once for any other session.
pub async fn last_agent_gone(session_id: &str) {
    let waits: Vec<_> = {
        let mut leaving = LEAVING.lock().unwrap();
        leaving.retain(|(_, gone)| !*gone.borrow() && gone.has_changed().is_ok());
        let of = leaving.iter().filter(|(session, _)| session == session_id);
        of.map(|(_, gone)| gone.clone()).collect()
    };
    for mut gone in waits {
        let _ = gone.wait_for(|gone| *gone).await;
    }
}

/// Reconnect to `found` and read its whole journal. Returns the agent and the
/// replay (stdout trimmed to whole lines: a partial last line is delivered
/// through the agent's stdout instead, ahead of live output).
/// Of a dead one this is what its journal holds.
pub async fn attach(found: &Found) -> anyhow::Result<(AgentProcess, Vec<Record>)> {
    if found.dead {
        let journal = found.dir.join(workspacer_shim::JOURNAL_FILE);
        let mut records = Vec::new();
        shim::read_journal(&journal, &mut records)?;
        let dir = found.dir.clone();
        return Ok((AgentProcess::Gone { dir }, records));
    }
    let (shim, replay) = shim::attach(found).await?;
    Ok((AgentProcess::Shim(shim), replay))
}

/// Takes a journal's records in order and keeps what its driver's replay
/// needs of them (see [`attach_condensed`]). Must leave the replay's outcome
/// as it was, and must not lose the bytes after stdout's last newline: the
/// rest of that line arrives as live output.
pub trait Condense: Default + Send + 'static {
    fn push(&mut self, record: Record);
    fn finish(self) -> Vec<Record>;
}

/// All of it.
impl Condense for Vec<Record> {
    fn push(&mut self, record: Record) {
        Vec::push(self, record);
    }

    fn finish(self) -> Vec<Record> {
        self
    }
}

/// [`attach`], reading the journal straight from its file and through `C`.
/// The shim sends a journal as base64 inside JSON, one record at a time; the
/// file holds the same records as they are, so only what was appended after
/// this read comes through the shim. Whenever the two do not line up exactly
/// (or the file cannot be read), this is [`attach`].
pub async fn attach_condensed<C: Condense>(
    found: &Found,
) -> anyhow::Result<(AgentProcess, Vec<Record>)> {
    let (shim, replay) = shim::attach_condensed::<C>(found).await?;
    Ok((AgentProcess::Shim(shim), replay))
}

pub mod shim {
    use super::*;
    use anyhow::{bail, Context};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
    #[cfg(windows)]
    use tokio::net::tcp::OwnedWriteHalf;
    #[cfg(unix)]
    use tokio::net::unix::OwnedWriteHalf;
    /// A blocking connection to a shim: a Unix socket, or loopback TCP.
    #[cfg(unix)]
    type SyncStream = std::os::unix::net::UnixStream;
    #[cfg(windows)]
    type SyncStream = std::net::TcpStream;
    #[cfg(unix)]
    type AsyncStream = tokio::net::UnixStream;
    #[cfg(windows)]
    type AsyncStream = tokio::net::TcpStream;
    use tokio::sync::{mpsc, watch};
    use workspacer_shim::{
        decode_bytes, encode_bytes, journal, to_line, FromShim, ShimInfo, ToShim, ENGINE_FILE,
        JOURNAL_FILE, PROTOCOL, SHIM_FILE,
    };

    const PIPE_BUFFER: usize = 1 << 20;
    const CONNECT_LIMIT: Duration = Duration::from_secs(5);
    /// How long a shim may take to start its agent and report ready.
    const LAUNCH_LIMIT: Duration = Duration::from_secs(20);

    /// Run a blocking read on its own thread; its result arrives on the
    /// channel (or never, if the read never ends: the thread then ends with
    /// the pipe).
    fn read_off_thread(
        read: impl FnOnce() -> String + Send + 'static,
    ) -> std::sync::mpsc::Receiver<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read());
        });
        rx
    }
    /// Shim-side teardown after the grace: SIGTERM wait plus output drain.
    const TEARDOWN_SLACK: Duration = Duration::from_secs(7);
    /// The grace a dropped (never shut down) agent gets: the same three
    /// seconds the stream driver gives a CLI to flush its transcript.
    const DROP_GRACE: Duration = Duration::from_secs(3);

    pub(super) fn life_of(dir: &Path) -> String {
        let name = dir.file_name().unwrap_or(dir.as_os_str());
        name.to_string_lossy().into_owned()
    }

    pub struct ShimProcess {
        session_id: String,
        /// The shim's state directory (its engine record lives there).
        dir: PathBuf,
        child_pid: u32,
        /// A terminal agent's window size when connected.
        size: Option<(u16, u16)>,
        /// The shim said a write to the agent's stdin is missing from its
        /// journal, so the replay's stdin records are not all it was sent.
        stdin_unjournaled: bool,
        /// See [`super::AgentProcess::stdout_incomplete`].
        stdout_incomplete: bool,
        /// See [`super::AgentProcess::stdout_unjournaled`].
        stdout_unjournaled: bool,
        /// How many engines have connected to the shim, this one included;
        /// 0 from a shim that does not say.
        engines: u64,
        commands: mpsc::UnboundedSender<ToShim>,
        exit: watch::Receiver<Option<ShimExit>>,
        io: Option<AgentIo>,
        /// A blocking handle on the same connection, for [`Drop`].
        sync: Option<SyncStream>,
        finished: bool,
        /// The shim honours the pre-warm mark ([`ShimInfo::prewarm`]).
        kills_prewarm: bool,
    }

    impl ShimProcess {
        pub fn id(&self) -> u32 {
            self.child_pid
        }

        pub fn take_io(&mut self) -> Option<AgentIo> {
            self.io.take()
        }

        /// The name of the shim's directory: a new one for every launch.
        pub fn life(&self) -> String {
            life_of(&self.dir)
        }

        /// See [`super::AgentProcess::stint`].
        pub fn stint(&self) -> String {
            format!("{}#{}", self.life(), self.engines)
        }

        /// See [`super::AgentProcess::stint_before`].
        pub fn stint_before(&self) -> Option<String> {
            let before = self.engines.checked_sub(1).filter(|nth| *nth > 0)?;
            Some(format!("{}#{before}", self.life()))
        }

        /// A terminal agent's window size as of connecting.
        pub fn size(&self) -> Option<(u16, u16)> {
            self.size
        }

        /// See [`super::AgentProcess::stdin_unjournaled`].
        pub fn stdin_unjournaled(&self) -> bool {
            self.stdin_unjournaled
        }

        /// See [`super::AgentProcess::stdout_incomplete`].
        pub fn stdout_incomplete(&self) -> bool {
            self.stdout_incomplete
        }

        /// See [`super::AgentProcess::stdout_unjournaled`].
        pub fn stdout_unjournaled(&self) -> bool {
            self.stdout_unjournaled
        }

        /// Replace what a later engine reads to drive this agent (something
        /// it needs was learned after the start).
        pub fn update_record(&self, record: &EngineRecord) {
            if let Err(error) = super::rewrite_record(&self.dir, record) {
                tracing::warn!(dir = %self.dir.display(), %error, "could not update an agent's engine record");
            }
        }

        /// See [`super::AgentProcess::adopt_prewarm`]. The record first: a
        /// crash between the two leaves a session record whose agent is
        /// still killed if its engine goes, never a pre-warm record a later
        /// engine would kill though a launch was driving it. Either step
        /// failing is an error: the caller kills the agent rather than
        /// drive one that a later engine, or its shim, would kill.
        pub fn adopt_prewarm(&self, record: &EngineRecord) -> std::io::Result<()> {
            super::rewrite_record(&self.dir, record)?;
            match std::fs::remove_file(self.dir.join(workspacer_shim::PREWARM_FILE)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        }

        /// See [`super::AgentProcess::shim_kills_prewarm`].
        pub fn kills_prewarm(&self) -> bool {
            self.kills_prewarm
        }

        /// Kill the agent outright and release the shim, without the
        /// runtime: written straight onto the connection, ahead of anything
        /// still queued. See [`super::AgentProcess::kill`].
        pub fn kill_now(&mut self) {
            if self.finished {
                return;
            }
            self.finished = true;
            self.mark_stopping();
            // SIGKILL; a Windows shim terminates the agent's job for it.
            let messages = [ToShim::Signal { signal: 9 }, ToShim::Stop { grace_ms: 0 }];
            let mut line = b"\n".to_vec();
            for message in &messages {
                line.extend(to_line(message));
            }
            let written = self.sync.as_mut().is_some_and(|sync| {
                use std::io::Write;
                sync.write_all(&line).is_ok()
            });
            if !written {
                for message in messages {
                    let _ = self.commands.send(message);
                }
            }
        }

        /// Send a message to the shim. False once the connection is gone.
        pub fn send(&self, message: ToShim) -> bool {
            self.commands.send(message).is_ok()
        }

        /// Tell a later engine that this agent is on its way out. Before the
        /// stop itself, and written at once: this engine may be gone before
        /// the agent is.
        fn mark_stopping(&self) {
            match std::fs::write(self.dir.join(workspacer_shim::STOPPING_FILE), b"") {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!(dir = %self.dir.display(), %error, "could not mark an agent as stopping");
                }
                _ => {}
            }
        }

        /// Release the shim without waiting: stop the agent at once if it is
        /// still running; the shim then cleans up and exits.
        pub fn release(&mut self) {
            if !self.finished {
                self.mark_stopping();
                let _ = self.commands.send(ToShim::Stop { grace_ms: 0 });
                self.finished = true;
            }
        }

        pub fn exit_status(&self) -> Option<ShimExit> {
            *self.exit.borrow()
        }

        pub async fn exited(&mut self) {
            if self.exit.wait_for(Option::is_some).await.is_err() {
                // The runtime goes away; the agent may not.
                std::future::pending::<()>().await;
            }
        }

        pub async fn shutdown(&mut self, grace: Duration) -> Teardown {
            let began = tokio::time::Instant::now();
            let already = self.exit.borrow().is_some();
            self.mark_stopping();
            let _ = self.commands.send(ToShim::Stop {
                grace_ms: grace.as_millis() as u64,
            });
            self.finished = true;
            if already {
                return Teardown::Graceful;
            }
            let waited =
                tokio::time::timeout(grace + TEARDOWN_SLACK, self.exit.wait_for(Option::is_some))
                    .await;
            match waited {
                Ok(Ok(exit)) if exit.is_some_and(|e| e.lost) => Teardown::Failed,
                Ok(Ok(_)) if began.elapsed() <= grace => Teardown::Graceful,
                Ok(Ok(_)) => Teardown::Terminated,
                _ => Teardown::Failed,
            }
        }
    }

    impl Drop for ShimProcess {
        /// A driver dropped without [`Self::shutdown`]: the runtime is going
        /// away. Detaching leaves the agent to the shim (a later engine
        /// reattaches); otherwise the shim is told to stop it, as a direct
        /// provider group would be killed.
        fn drop(&mut self) {
            if !self.finished && !detaching() {
                self.mark_stopping();
                if let Some(sync) = self.sync.as_mut() {
                    use std::io::Write;
                    let mut line = b"\n".to_vec();
                    line.extend(to_line(&ToShim::Stop {
                        grace_ms: DROP_GRACE.as_millis() as u64,
                    }));
                    let _ = sync.write_all(&line);
                }
            }
            note_live(&self.session_id, false);
        }
    }

    /// What the shim needs to start the agent: the command's program,
    /// arguments, environment changes and directory.
    struct AgentSpec {
        program: std::ffi::OsString,
        args: Vec<std::ffi::OsString>,
        envs: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>,
        cwd: Option<PathBuf>,
    }

    impl AgentSpec {
        fn of(command: &std::process::Command) -> Self {
            Self {
                program: command.get_program().to_owned(),
                args: command.get_args().map(ToOwned::to_owned).collect(),
                envs: command
                    .get_envs()
                    .map(|(k, v)| (k.to_owned(), v.map(ToOwned::to_owned)))
                    .collect(),
                cwd: command.get_current_dir().map(Path::to_path_buf),
            }
        }
    }

    /// Start `command` under a new shim and connect to it. `pty`: run it on
    /// a terminal of that size (`cols`, `rows`) instead of pipes.
    pub(super) async fn spawn(
        settings: &Settings,
        command: &tokio::process::Command,
        record: &EngineRecord,
        pty: Option<(u16, u16)>,
    ) -> anyhow::Result<ShimProcess> {
        let spec = AgentSpec::of(command.as_std());
        let (settings, record) = (settings.clone(), record.clone());
        let found =
            tokio::task::spawn_blocking(move || launch(&settings, spec, &record, pty)).await??;
        // A fresh agent may already have written something; it is ordinary
        // output, not history.
        let (shim, _) = connect(&found, true).await?;
        Ok(shim)
    }

    /// [`spawn`] for callers that cannot await (they must still be inside a
    /// tokio runtime): blocks until the shim is ready and connected.
    pub fn spawn_now(
        settings: &Settings,
        command: &std::process::Command,
        record: &EngineRecord,
        pty: Option<(u16, u16)>,
    ) -> anyhow::Result<ShimProcess> {
        let found = launch(settings, AgentSpec::of(command), record, pty)?;
        let handshake = handshake(&found.info)?;
        let (shim, _) = wire(&found, handshake, true)?;
        Ok(shim)
    }

    /// How long to wait before looking again for the launcher's exit.
    const LAUNCHER_FIRST_PAUSE: Duration = Duration::from_micros(200);
    const LAUNCHER_MAX_PAUSE: Duration = Duration::from_millis(10);

    fn next_launcher_pause(pause: Duration) -> Duration {
        (pause * 2).min(LAUNCHER_MAX_PAUSE)
    }

    fn launch(
        settings: &Settings,
        spec: AgentSpec,
        record: &EngineRecord,
        pty: Option<(u16, u16)>,
    ) -> anyhow::Result<Found> {
        let entry = format!(
            "{}.{}",
            sanitize(&record.session_id),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let dir = settings.state_root.join(entry);
        private_dir(&dir)?;
        let result = launch_in(settings, spec, record, pty, &dir);
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        result
    }

    fn launch_in(
        settings: &Settings,
        spec: AgentSpec,
        record: &EngineRecord,
        pty: Option<(u16, u16)>,
        dir: &Path,
    ) -> anyhow::Result<Found> {
        write_private(&dir.join(ENGINE_FILE), &serde_json::to_vec_pretty(record)?)?;
        if record.is_prewarm() {
            // Before the shim starts: it must never run unmarked.
            write_private(&dir.join(workspacer_shim::PREWARM_FILE), b"")?;
        }
        private_dir(&settings.socket_root)?;
        let socket = settings
            .socket_root
            .join(format!("{}.sock", uuid::Uuid::new_v4().simple()));

        let mut shim = std::process::Command::new(&settings.bin);
        shim.arg("run")
            .arg("--dir")
            .arg(dir)
            .arg("--socket")
            .arg(&socket)
            .arg("--orphan-secs")
            .arg(settings.orphan.as_secs().to_string());
        if let Some((cols, rows)) = pty {
            shim.arg("--pty").arg(format!("{cols}x{rows}"));
        }
        shim.arg("--").arg(&spec.program).args(&spec.args);
        for (key, value) in spec.envs {
            match value {
                Some(value) => shim.env(key, value),
                None => shim.env_remove(key),
            };
        }
        if let Some(cwd) = spec.cwd {
            shim.current_dir(cwd);
        }
        shim.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: the launcher is a console program.
            shim.creation_flags(0x0800_0000);
        }
        // The launcher exits as soon as the daemonized shim reports ready.
        // Read that one line rather than waiting for EOF: should any copy of
        // these pipes leak into the daemon or the agent, EOF would only come
        // when they exit.
        let mut launcher = shim.spawn().context("starting the agent shim")?;
        let stdout = launcher.stdout.take().expect("piped stdout");
        let stderr = launcher.stderr.take().expect("piped stderr");
        let ready = read_off_thread(move || {
            let mut line = String::new();
            let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line);
            line
        });
        let errors = read_off_thread(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(
                &mut std::io::Read::take(stderr, 16 * 1024),
                &mut text,
            );
            text
        });
        let ready = ready.recv_timeout(LAUNCH_LIMIT).unwrap_or_default();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        // The launcher exits right after its ready line, usually within a
        // fraction of a millisecond: look again soon, then back off. A fixed
        // 10 ms step cost every agent start most of that step. (The child is
        // polled, not waited on, so it can still be killed at the deadline.)
        let mut pause = LAUNCHER_FIRST_PAUSE;
        let status = loop {
            match launcher.try_wait()? {
                Some(status) => break Some(status),
                None if std::time::Instant::now() >= deadline => {
                    let _ = launcher.kill();
                    let _ = launcher.wait();
                    break None;
                }
                None => {
                    std::thread::sleep(pause);
                    pause = next_launcher_pause(pause);
                }
            }
        };
        if !status.is_some_and(|s| s.success()) || !ready.starts_with("ready ") {
            let errors = errors
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default();
            bail!("the shim failed to start: {}", errors.trim());
        }
        let info: ShimInfo = serde_json::from_slice(&std::fs::read(dir.join(SHIM_FILE))?)?;
        Ok(Found {
            dir: dir.to_path_buf(),
            info,
            record: record.clone(),
            stopping: false,
            dead: false,
        })
    }

    /// Every shim there is state of, dead ones first. `settle`: also decide
    /// what became of those that never said they were ready.
    pub(super) fn discover(settings: &Settings, settle: bool) -> Vec<Found> {
        let Ok(entries) = std::fs::read_dir(&settings.state_root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            let name = entry.file_name();
            if !dir.is_dir() || name == "bin" || name.to_string_lossy().starts_with(DORMANT_PREFIX)
            {
                continue;
            }
            let record = std::fs::read(dir.join(ENGINE_FILE))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<EngineRecord>(&bytes).ok());
            let unready = settle && record.is_some();
            let info = read_info(&dir).or_else(|| unready.then(|| settle_start(&dir)).flatten());
            match (info, record) {
                (Some(info), Some(record)) => {
                    let stopping = dir.join(workspacer_shim::STOPPING_FILE).exists();
                    found.push(Found {
                        dead: !(process_alive(info.shim_pid) && listens(&info)),
                        dir,
                        info,
                        record,
                        stopping,
                    })
                }
                // Its records are unreadable and it cannot be driven.
                (Some(info), None) => {
                    if !process_alive(info.shim_pid) {
                        let _ = std::fs::remove_file(&info.socket);
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                }
                (None, _) => {
                    // Never became ready. At boot nothing of ours is starting,
                    // so it is debris once it is not brand new.
                    let stale = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(60));
                    if stale {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                }
            }
        }
        found.sort_by_key(|f| (!f.dead, f.info.started_at_ms));
        found
    }

    /// The session and process id of the agent that runs under the shim of
    /// `dir`.
    pub(super) fn running(dir: &Path) -> Option<(String, u32)> {
        let info = read_info(dir).filter(|info| process_alive(info.shim_pid) && listens(info))?;
        let record = std::fs::read(dir.join(ENGINE_FILE)).ok()?;
        let record = serde_json::from_slice::<EngineRecord>(&record).ok()?;
        (!record.is_prewarm()).then_some((record.session_id, info.child_pid))
    }

    fn read_info(dir: &Path) -> Option<ShimInfo> {
        let bytes = std::fs::read(dir.join(SHIM_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// How long a shim may take from its journal to being ready.
    const START_LIMIT: Duration = Duration::from_secs(3);

    /// The engine died while it was starting the shim of `dir`. A shim makes
    /// its journal before it starts the agent, and never without: where there
    /// is none yet, one put there keeps the agent from starting behind this
    /// engine's back, and there is nothing to find. Where there is one the
    /// agent may run: this waits until the shim says so, and takes one that
    /// does not for dead.
    fn settle_start(dir: &Path) -> Option<ShimInfo> {
        let journal = dir.join(JOURNAL_FILE);
        let mut options = std::fs::OpenOptions::new();
        match options.create_new(true).write(true).open(&journal) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            _ => return None,
        }
        let made = std::fs::metadata(&journal).and_then(|m| m.modified());
        while made
            .as_ref()
            .is_ok_and(|made| made.elapsed().is_ok_and(|age| age < START_LIMIT))
        {
            if let Some(info) = read_info(dir) {
                return Some(info);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        read_info(dir).or(Some(ShimInfo {
            proto: PROTOCOL,
            shim_pid: 0,
            child_pid: 0,
            socket: dir.join("none"),
            started_at_ms: 0,
            token: None,
            prewarm: false,
        }))
    }

    /// Whether anything listens where the shim did: its pid may be another
    /// process by now.
    fn listens(info: &ShimInfo) -> bool {
        use std::io::ErrorKind::{ConnectionRefused, NotFound};
        !open(info).is_err_and(|err| matches!(err.kind(), ConnectionRefused | NotFound))
    }

    #[cfg(windows)]
    pub(crate) fn process_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a handle opened here and closed before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                // Access denied still means something is there.
                return std::io::Error::last_os_error().raw_os_error() == Some(5);
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE as u32
        }
    }

    #[cfg(unix)]
    pub(crate) fn process_alive(pid: u32) -> bool {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        matches!(
            kill(Pid::from_raw(pid as i32), None),
            Ok(()) | Err(Errno::EPERM)
        )
    }

    /// Stop `found` (again, usually) and wait until its agent is gone.
    pub(super) async fn see_off(found: &Found) {
        match attach(found).await {
            Ok((mut agent, _)) => {
                let _ = agent.shutdown(DROP_GRACE).await;
            }
            // A shim that no longer answers has nothing left but to exit.
            Err(_) => {
                let limit = tokio::time::Instant::now() + DROP_GRACE + TEARDOWN_SLACK;
                while process_alive(found.info.shim_pid) && tokio::time::Instant::now() < limit {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    }

    pub(super) async fn attach(found: &Found) -> anyhow::Result<(ShimProcess, Vec<Record>)> {
        connect(found, false).await
    }

    pub(super) async fn attach_condensed<C: Condense>(
        found: &Found,
    ) -> anyhow::Result<(ShimProcess, Vec<Record>)> {
        let (info, journal) = (found.info.clone(), found.dir.join(JOURNAL_FILE));
        connect_by(found, false, move || {
            match handshake_past_file::<C>(&info, &journal) {
                Ok(handshake) => Ok(handshake),
                Err(error) => {
                    tracing::info!(journal = %journal.display(), %error, "replaying an agent's journal through its shim");
                    handshake(&info)
                }
            }
        })
        .await
    }

    /// Feed the whole records in the journal at `path` to `sink`, up to where
    /// the file ends now, and return the offset after the last of them.
    ///
    /// Stops early at a record it cannot read: one still being written, or
    /// the torn end a failed write left. The shim knows which it is, and
    /// sends what follows from that offset, or refuses.
    pub(crate) fn read_journal(path: &Path, sink: &mut impl Condense) -> std::io::Result<u64> {
        let file = std::fs::File::open(path)?;
        let end = file.metadata()?.len();
        let file = std::io::BufReader::with_capacity(1 << 18, file);
        let mut reader = journal::Reader::new(file, 0, end);
        while let Ok(Some(record)) = reader.next_record() {
            sink.push(Record {
                stream: record.stream,
                data: record.data,
            });
        }
        Ok(reader.offset())
    }

    /// The handshake with the journal read from its file, and only the rest
    /// of it asked of the shim. An error means nothing about the agent: the
    /// caller falls back to [`handshake`].
    fn handshake_past_file<C: Condense>(
        info: &ShimInfo,
        journal: &Path,
    ) -> anyhow::Result<Handshake> {
        let mut kept = C::default();
        let from = read_journal(journal, &mut kept)?;
        let mut handshake = handshake_from(info, from, |record| kept.push(record))?;
        // The shim could not write everything down. A record that failed
        // half written is taken back, and this may have read it before that.
        if handshake.stdin_unjournaled || handshake.stdout_unjournaled {
            bail!("the journal is incomplete");
        }
        handshake.replay = kept.finish();
        Ok(handshake)
    }

    /// The handshake's outcome: the shim's answer and its journal, read
    /// synchronously, and the connection to go on with.
    struct Handshake {
        child_pid: u32,
        size: Option<(u16, u16)>,
        stdin_unjournaled: bool,
        stdout_unjournaled: bool,
        engines: u64,
        replay: Vec<Record>,
        stream: SyncStream,
        /// Bytes read past the end of the replay: the first live frames.
        leftover: Vec<u8>,
    }

    /// How long one read of the handshake may take: generous, as a long
    /// journal is replayed through it.
    const HANDSHAKE_READ_LIMIT: Duration = Duration::from_secs(30);

    #[cfg(unix)]
    fn open(info: &ShimInfo) -> std::io::Result<SyncStream> {
        SyncStream::connect(&info.socket)
    }

    /// On Windows `socket` is the shim's loopback `host:port`.
    #[cfg(windows)]
    fn open(info: &ShimInfo) -> std::io::Result<SyncStream> {
        let address: std::net::SocketAddr = info
            .socket
            .to_string_lossy()
            .parse()
            .map_err(std::io::Error::other)?;
        if !address.ip().is_loopback() {
            return Err(std::io::Error::other(
                "an agent shim must listen on loopback",
            ));
        }
        let stream = SyncStream::connect_timeout(&address, CONNECT_LIMIT)?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    /// The handshake, with the whole journal replayed by the shim.
    fn handshake(info: &ShimInfo) -> anyhow::Result<Handshake> {
        let mut replay = Vec::new();
        let mut handshake = handshake_from(info, 0, |record| replay.push(record))?;
        handshake.replay = replay;
        Ok(handshake)
    }

    /// Connect and have the journal replayed into `sink` from offset `from`:
    /// 0, or where a read of the file ended. The latter must continue in the
    /// shim's journal without a gap or an overlap (it would not if the file
    /// had been trimmed), so every record's offset is checked against it.
    fn handshake_from(
        info: &ShimInfo,
        from: u64,
        mut sink: impl FnMut(Record),
    ) -> anyhow::Result<Handshake> {
        use std::io::{BufRead, Write};
        let mut stream =
            open(info).with_context(|| format!("connecting to {}", info.socket.display()))?;
        stream.set_read_timeout(Some(HANDSHAKE_READ_LIMIT))?;
        stream.write_all(&to_line(&ToShim::Hello {
            proto: PROTOCOL,
            from,
            token: info.token.clone(),
        }))?;
        let mut reader = std::io::BufReader::new(stream.try_clone()?);
        let mut next = || -> anyhow::Result<Option<FromShim>> {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Ok(None);
            }
            Ok(Some(serde_json::from_str(line.trim())?))
        };
        let (child_pid, size, mut stdin_unjournaled, mut stdout_unjournaled, engines) =
            match next()? {
                Some(FromShim::Welcome {
                    proto,
                    child_pid,
                    size,
                    stdin_unjournaled,
                    stdout_unjournaled,
                    engines,
                    ..
                }) if proto == PROTOCOL => (
                    child_pid,
                    size.map(|[cols, rows]| (cols, rows)),
                    stdin_unjournaled,
                    stdout_unjournaled,
                    engines,
                ),
                Some(FromShim::Error { message }) => bail!("the agent shim refused: {message}"),
                other => bail!("unexpected first message from the agent shim: {other:?}"),
            };
        let mut expected = from;
        let in_step = |at: u64, expected: u64| {
            anyhow::ensure!(
                from == 0 || at == expected,
                "the shim continued its journal at {at}, not {expected}"
            );
            Ok(())
        };
        loop {
            match next()? {
                Some(FromShim::Out { s, at, d }) => {
                    in_step(at, expected)?;
                    let data = decode_bytes(&d).map_err(anyhow::Error::msg)?;
                    expected = at + (journal::HEADER + data.len()) as u64;
                    sink(Record { stream: s, data });
                }
                // A write may have failed while the replay was being sent:
                // the end of the replay says so as well as the welcome.
                Some(FromShim::Live {
                    at,
                    stdin_unjournaled: stdin_lost,
                    stdout_unjournaled: stdout_lost,
                }) => {
                    in_step(at, expected)?;
                    stdin_unjournaled |= stdin_lost;
                    stdout_unjournaled |= stdout_lost;
                    break;
                }
                Some(FromShim::Error { message }) => bail!("the agent shim failed: {message}"),
                other => bail!("unexpected message during replay: {other:?}"),
            }
        }
        let leftover = reader.buffer().to_vec();
        stream.set_read_timeout(None)?;
        Ok(Handshake {
            child_pid,
            size,
            stdin_unjournaled,
            stdout_unjournaled,
            engines,
            replay: Vec::new(),
            stream,
            leftover,
        })
    }

    /// `fresh`: the agent was just started, so whatever its journal already
    /// holds is live output rather than history to replay.
    async fn connect(found: &Found, fresh: bool) -> anyhow::Result<(ShimProcess, Vec<Record>)> {
        let info = found.info.clone();
        connect_by(found, fresh, move || handshake(&info)).await
    }

    async fn connect_by(
        found: &Found,
        fresh: bool,
        handshake: impl FnOnce() -> anyhow::Result<Handshake> + Send + 'static,
    ) -> anyhow::Result<(ShimProcess, Vec<Record>)> {
        let handshake = tokio::time::timeout(
            CONNECT_LIMIT + HANDSHAKE_READ_LIMIT,
            tokio::task::spawn_blocking(handshake),
        )
        .await
        .context("connecting to the agent shim timed out")???;
        wire(found, handshake, fresh)
    }

    /// Hand a connected shim to tokio tasks. Must run inside a runtime.
    fn wire(
        found: &Found,
        handshake: Handshake,
        fresh: bool,
    ) -> anyhow::Result<(ShimProcess, Vec<Record>)> {
        let Handshake {
            child_pid,
            size,
            stdin_unjournaled,
            stdout_unjournaled,
            engines,
            mut replay,
            stream,
            leftover,
        } = handshake;
        let sync = stream.try_clone()?;
        stream.set_nonblocking(true)?;
        let stream = AsyncStream::from_std(stream)?;
        let (read, write) = stream.into_split();
        let lines: Lines = BufReader::new(Box::new(std::io::Cursor::new(leftover).chain(read)));
        let carry = if fresh {
            replay
                .drain(..)
                .filter(|r| r.stream == Stream::Stdout)
                .flat_map(|r| r.data)
                .collect()
        } else {
            split_partial_stdout(&mut replay)
        };
        // A line cut by the replay's end goes on as live output: the
        // replay's own records do not hold it.
        let stdout_incomplete = stdout_unjournaled || (!fresh && !carry.is_empty());

        let (stdin_engine, stdin_pump) = tokio::io::duplex(PIPE_BUFFER);
        let (stdout_pump, stdout_engine) = tokio::io::duplex(PIPE_BUFFER);
        let (stderr_pump, stderr_engine) = tokio::io::duplex(PIPE_BUFFER);
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (exit_tx, exit) = watch::channel(None);
        tokio::spawn(write_loop(write, command_rx, stdin_pump));
        tokio::spawn(read_loop(lines, carry, stdout_pump, stderr_pump, exit_tx));
        note_live(&found.record.session_id, true);
        crate::session_load::note_shims_agent(
            &found.record.session_id,
            child_pid,
            found.info.shim_pid,
        );
        Ok((
            ShimProcess {
                session_id: found.record.session_id.clone(),
                dir: found.dir.clone(),
                child_pid,
                size,
                stdin_unjournaled,
                stdout_incomplete,
                stdout_unjournaled,
                engines,
                commands,
                exit,
                io: Some(AgentIo {
                    stdin: Box::new(stdin_engine),
                    stdout: Box::new(stdout_engine),
                    stderr: Some(Box::new(stderr_engine)),
                }),
                sync: Some(sync),
                finished: false,
                kills_prewarm: found.info.prewarm,
            },
            replay,
        ))
    }

    /// The shim's frames: the handshake's leftover bytes, then the socket.
    type Lines = BufReader<Box<dyn AsyncRead + Send + Unpin>>;

    /// Cut the stdout bytes after the replay's last newline out of `replay`:
    /// that partial line continues in live output.
    pub(crate) fn split_partial_stdout(replay: &mut Vec<Record>) -> Vec<u8> {
        let Some(last) = replay.iter().rposition(|r| r.stream == Stream::Stdout) else {
            return Vec::new();
        };
        let mut tail: Vec<Vec<u8>> = Vec::new();
        let mut index = last + 1;
        while index > 0 {
            index -= 1;
            if replay[index].stream != Stream::Stdout {
                continue;
            }
            match replay[index].data.iter().rposition(|b| *b == b'\n') {
                Some(newline) => {
                    tail.push(replay[index].data.split_off(newline + 1));
                    break;
                }
                None => tail.push(std::mem::take(&mut replay[index].data)),
            }
        }
        replay.retain(|r| r.stream != Stream::Stdout || !r.data.is_empty());
        tail.into_iter().rev().flatten().collect()
    }

    async fn next(lines: &mut Lines) -> anyhow::Result<Option<FromShim>> {
        let mut line = String::new();
        if lines.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(line.trim())?))
    }

    /// A write half that never shuts the connection down when dropped.
    /// Tokio's does, which would reach the shim as this engine leaving before
    /// [`ShimProcess`]'s drop could send its stop on the same connection; the
    /// connection now closes only once every handle on it is gone.
    struct Writer(Option<OwnedWriteHalf>);

    impl Drop for Writer {
        fn drop(&mut self) {
            if let Some(half) = self.0.take() {
                half.forget();
            }
        }
    }

    /// The engine's end of the agent's output. A runtime that goes away drops
    /// its tasks in any order: were this one's end the end of the output, a
    /// driver that is still there would take the agent for gone, and stop it.
    /// So the output ends only by [`Self::end`].
    struct Output(Option<DuplexStream>);

    impl Output {
        /// A driver that stopped reading has dropped its end.
        async fn write(&mut self, data: &[u8]) {
            if let Some(stream) = self.0.as_mut() {
                let _ = stream.write_all(data).await;
            }
        }

        fn end(mut self) {
            self.0 = None;
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            std::mem::forget(self.0.take());
        }
    }

    async fn write_loop(
        socket: OwnedWriteHalf,
        mut commands: mpsc::UnboundedReceiver<ToShim>,
        stdin: DuplexStream,
    ) {
        let mut writer = Writer(Some(socket));
        let socket = writer.0.as_mut().expect("writer present");
        let mut stdin = BufReader::new(stdin);
        let mut stdin_open = true;
        let mut line = Vec::new();
        loop {
            let message = tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
                read = stdin.read_until(b'\n', &mut line), if stdin_open => match read {
                    Ok(0) | Err(_) => {
                        stdin_open = false;
                        if !line.is_empty() {
                            let _ = socket.write_all(&to_line(&ToShim::In { d: encode_bytes(&line) })).await;
                            line.clear();
                        }
                        // An engine detaching for an update drops its end of
                        // the agent's stdin on the way out; the agent must
                        // not read that as its end of input.
                        if super::detaching() {
                            continue;
                        }
                        ToShim::CloseStdin
                    }
                    Ok(_) => {
                        let message = ToShim::In { d: encode_bytes(&line) };
                        line.clear();
                        message
                    }
                },
            };
            if socket.write_all(&to_line(&message)).await.is_err() {
                break;
            }
        }
    }

    async fn read_loop(
        mut lines: Lines,
        carry: Vec<u8>,
        stdout: DuplexStream,
        stderr: DuplexStream,
        exit: watch::Sender<Option<ShimExit>>,
    ) {
        let (mut stdout, mut stderr) = (Output(Some(stdout)), Output(Some(stderr)));
        if !carry.is_empty() {
            stdout.write(&carry).await;
        }
        let outcome = loop {
            match next(&mut lines).await {
                Ok(Some(FromShim::Out { s, d, .. })) => {
                    let Ok(data) = decode_bytes(&d) else { continue };
                    let target = match s {
                        Stream::Stdout => &mut stdout,
                        Stream::Stderr => &mut stderr,
                        Stream::Stdin => continue,
                    };
                    target.write(&data).await;
                }
                Ok(Some(FromShim::Exited { code, signal })) => {
                    break ShimExit {
                        code,
                        signal,
                        lost: false,
                    }
                }
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => {
                    break ShimExit {
                        code: None,
                        signal: None,
                        lost: true,
                    }
                }
            }
        };
        // EOF on the agent's output before the exit is visible, like a pipe.
        stdout.end();
        stderr.end();
        let _ = exit.send(Some(outcome));
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The launcher is looked for again within a fraction of a
        /// millisecond, and never less often than every 10 ms.
        #[test]
        fn the_launcher_exit_poll_starts_short_and_backs_off_to_its_cap() {
            let mut pause = LAUNCHER_FIRST_PAUSE;
            let mut waited = Duration::ZERO;
            let mut steps = 0;
            while pause < LAUNCHER_MAX_PAUSE {
                waited += pause;
                let next = next_launcher_pause(pause);
                assert!(next > pause);
                pause = next;
                steps += 1;
            }
            assert!(LAUNCHER_FIRST_PAUSE < Duration::from_millis(1));
            assert!(steps <= 8 && waited < Duration::from_millis(20));
            assert_eq!(next_launcher_pause(pause), LAUNCHER_MAX_PAUSE);
        }

        #[test]
        fn shims_are_on_unless_turned_off() {
            assert_eq!(Mode::parse(None), Mode::On);
            assert_eq!(Mode::parse(Some("")), Mode::On);
            assert_eq!(Mode::parse(Some("1")), Mode::On);
            assert_eq!(Mode::parse(Some(" Detach ")), Mode::Detach);
            for off in ["0", "off", "FALSE", "no"] {
                assert_eq!(Mode::parse(Some(off)), Mode::Off, "{off}");
            }
        }

        fn rec(stream: Stream, data: &str) -> Record {
            Record {
                stream,
                data: data.as_bytes().to_vec(),
            }
        }

        #[test]
        fn a_partial_last_stdout_line_is_carried_to_live_output() {
            let mut replay = vec![
                rec(Stream::Stdout, "{\"a\":1}\n{\"b\""),
                rec(Stream::Stdin, "{\"c\":3}\n"),
                rec(Stream::Stdout, ":2"),
            ];
            let carry = split_partial_stdout(&mut replay);
            assert_eq!(carry, b"{\"b\":2");
            assert_eq!(
                replay,
                vec![
                    rec(Stream::Stdout, "{\"a\":1}\n"),
                    rec(Stream::Stdin, "{\"c\":3}\n")
                ]
            );
        }

        /// A stand-in shim on a Unix socket: answers a hello with `frames`,
        /// then holds the connection open.
        #[cfg(unix)]
        fn fake_shim(frames: Vec<FromShim>) -> (Found, std::thread::JoinHandle<()>) {
            use std::io::{BufRead, Write};
            let dir = crate::testtmp::dir().join(format!("fake-shim-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let socket = dir.join("s.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut hello = String::new();
                std::io::BufReader::new(conn.try_clone().unwrap())
                    .read_line(&mut hello)
                    .unwrap();
                for frame in &frames {
                    conn.write_all(&to_line(frame)).unwrap();
                }
                // Until the engine hangs up.
                let mut rest = String::new();
                let _ = std::io::BufReader::new(conn).read_line(&mut rest);
            });
            let found = Found {
                dir,
                info: ShimInfo {
                    proto: PROTOCOL,
                    shim_pid: std::process::id(),
                    child_pid: std::process::id(),
                    socket,
                    started_at_ms: 0,
                    token: None,
                    prewarm: true,
                },
                stopping: false,
                dead: false,
                record: EngineRecord {
                    session_id: format!("fake-{}", uuid::Uuid::new_v4()),
                    provider: "acp".into(),
                    transport: "stream".into(),
                    config: serde_json::Value::Null,
                },
            };
            (found, server)
        }

        fn welcome(stdout_unjournaled: bool) -> FromShim {
            FromShim::Welcome {
                proto: PROTOCOL,
                shim_pid: 1,
                child_pid: 2,
                end: 0,
                size: None,
                stdin_unjournaled: false,
                stdout_unjournaled,
                engines: 2,
            }
        }

        fn out(data: &str) -> FromShim {
            FromShim::Out {
                s: Stream::Stdout,
                at: 0,
                d: encode_bytes(data.as_bytes()),
            }
        }

        fn live(stdout_unjournaled: bool) -> FromShim {
            FromShim::Live {
                at: 0,
                stdin_unjournaled: false,
                stdout_unjournaled,
            }
        }

        /// A reattached agent's stdout is reported incomplete when the shim
        /// says a stdout write was lost, in its welcome or at the end of the
        /// replay, and when the replay ends inside a line (that line goes on
        /// as live output, not in the replay). Complete otherwise. Only a
        /// lost write is unjournaled: a cut line's rest still arrives.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_reattached_agents_stdout_is_incomplete_exactly_when_it_may_be() {
            let cases = [
                (
                    "complete",
                    vec![welcome(false), out("{\"id\":1}\n"), live(false)],
                    false,
                    false,
                ),
                (
                    "lost, said in the welcome",
                    vec![welcome(true), out("a\n"), live(false)],
                    true,
                    true,
                ),
                (
                    "lost during the replay",
                    vec![welcome(false), out("a\n"), live(true)],
                    true,
                    true,
                ),
                (
                    "cut short",
                    vec![welcome(false), out("a\n{\"id\":1,"), live(false)],
                    true,
                    false,
                ),
            ];
            for (name, frames, incomplete, unjournaled) in cases {
                let (found, server) = fake_shim(frames);
                let (agent, records) = super::super::attach(&found).await.unwrap();
                assert_eq!(agent.stdout_incomplete(), incomplete, "{name}");
                assert_eq!(agent.stdout_unjournaled(), unjournaled, "{name}");
                assert!(
                    records.iter().all(|r| r.data.ends_with(b"\n")),
                    "{name}: the replay holds whole lines"
                );
                drop(agent);
                server.join().unwrap();
                let _ = std::fs::remove_dir_all(&found.dir);
            }
        }

        /// Keeps every record.
        #[derive(Default)]
        struct Everything(Vec<Record>);
        impl Condense for Everything {
            fn push(&mut self, record: Record) {
                self.0.push(record);
            }
            fn finish(self) -> Vec<Record> {
                self.0
            }
        }

        fn journal_of(records: &[Record]) -> Vec<u8> {
            let mut bytes = Vec::new();
            for record in records {
                bytes.extend(journal::header(record.stream, record.data.len()));
                bytes.extend(&record.data);
            }
            bytes
        }

        fn sample() -> Vec<Record> {
            vec![
                rec(Stream::Stdin, "hello\n"),
                rec(Stream::Stdout, "one\ntw"),
                rec(Stream::Stderr, "note"),
                rec(Stream::Stdout, "o\n"),
            ]
        }

        /// A file is read to its last whole record: one half written, or not
        /// a record at all, is left to the shim.
        #[test]
        fn a_journal_file_is_read_up_to_its_last_whole_record() {
            let path = crate::testtmp::dir().join(format!("journal-{}", uuid::Uuid::new_v4()));
            let whole = journal_of(&sample());
            let next = journal_of(&[rec(Stream::Stdout, "three\n")]);
            let mut ends: Vec<Vec<u8>> = (0..next.len()).map(|n| next[..n].to_vec()).collect();
            ends.push(b"garbage that is no record".to_vec());
            for end in ends {
                std::fs::write(&path, [whole.clone(), end.clone()].concat()).unwrap();
                let mut kept = Everything::default();
                let at = read_journal(&path, &mut kept).unwrap();
                assert_eq!(at, whole.len() as u64, "{end:?}");
                assert_eq!(kept.0, sample());
            }
            std::fs::remove_file(&path).unwrap();
            assert!(read_journal(&path, &mut Everything::default()).is_err());
        }

        /// What two launches left that no shim says anything of: one whose
        /// shim never made its journal, and one whose did and then died.
        #[tokio::test]
        async fn a_shim_that_died_young_is_found_dead_or_cannot_start_any_more() {
            let root = tempfile::tempdir().unwrap();
            let settings = Settings {
                bin: "no-shim".into(),
                state_root: root.path().join("state"),
                socket_root: root.path().join("sockets"),
                orphan: Duration::from_secs(60),
            };
            let dir = |session: &str| {
                let dir = settings.state_root.join(format!("{session}.0"));
                std::fs::create_dir_all(&dir).unwrap();
                let record = EngineRecord {
                    session_id: session.into(),
                    provider: "copilot".into(),
                    transport: "turn".into(),
                    config: serde_json::Value::Null,
                };
                let record = serde_json::to_vec(&record).unwrap();
                std::fs::write(dir.join(ENGINE_FILE), record).unwrap();
                dir
            };
            let (never, died) = (dir("never"), dir("died"));
            std::fs::write(died.join(JOURNAL_FILE), journal_of(&sample())).unwrap();

            let found = discover_killing_prewarms(&settings);
            let sessions: Vec<&str> = found
                .iter()
                .map(|shim| shim.record.session_id.as_str())
                .collect();
            assert_eq!(sessions, ["died"]);
            // A shim makes its journal itself, before it starts the agent.
            assert!(never.join(JOURNAL_FILE).exists());

            let (mut agent, records) = crate::agent_shim::attach(&found[0]).await.unwrap();
            assert_eq!(records, sample());
            assert!(agent.is_gone());
            agent.exited().await;
            assert!(died.exists(), "until it is taken in");
            let _ = agent.shutdown(Duration::ZERO).await;
            assert!(!died.exists());
        }

        /// A [`fake_shim`] that has `file` as its journal file, answers its
        /// clients one after another by where they ask from, and reports the
        /// offsets they asked for.
        #[cfg(unix)]
        fn fake_shim_with_journal(
            file: Option<Vec<u8>>,
            clients: usize,
            answer: impl Fn(u64) -> Vec<FromShim> + Send + 'static,
        ) -> (Found, std::thread::JoinHandle<Vec<u64>>) {
            use std::io::{BufRead, Write};
            let (mut found, unused) = fake_shim(vec![]);
            // That one's listener is not wanted: let it finish.
            drop(std::os::unix::net::UnixStream::connect(&found.info.socket));
            unused.join().unwrap();
            found.info.socket = found.dir.join("t.sock");
            if let Some(file) = file {
                std::fs::write(found.dir.join(JOURNAL_FILE), file).unwrap();
            }
            let listener = std::os::unix::net::UnixListener::bind(&found.info.socket).unwrap();
            // A client that never comes is a failed assertion, not a hang.
            listener.set_nonblocking(true).unwrap();
            let server = std::thread::spawn(move || {
                let mut asked = Vec::new();
                let limit = std::time::Instant::now() + Duration::from_secs(20);
                while asked.len() < clients {
                    let mut conn = match listener.accept() {
                        Ok((conn, _)) => conn,
                        Err(_) if std::time::Instant::now() < limit => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    conn.set_nonblocking(false).unwrap();
                    let mut reader = std::io::BufReader::new(conn.try_clone().unwrap());
                    let mut hello = String::new();
                    reader.read_line(&mut hello).unwrap();
                    let Ok(ToShim::Hello { from, .. }) = serde_json::from_str(&hello) else {
                        panic!("not a hello: {hello}");
                    };
                    asked.push(from);
                    for frame in answer(from) {
                        // An engine that has seen enough hangs up.
                        let _ = conn.write_all(&to_line(&frame));
                    }
                    let _ = reader.read_line(&mut hello);
                }
                asked
            });
            (found, server)
        }

        /// A shim's frames for `records`, the first at `at`, and then live.
        fn replayed(records: &[Record], mut at: u64) -> Vec<FromShim> {
            let mut frames = vec![welcome(false)];
            for record in records {
                frames.push(FromShim::Out {
                    s: record.stream,
                    at,
                    d: encode_bytes(&record.data),
                });
                at += (journal::HEADER + record.data.len()) as u64;
            }
            frames.push(FromShim::Live {
                at,
                stdin_unjournaled: false,
                stdout_unjournaled: false,
            });
            frames
        }

        /// The journal comes from the file, and the shim is asked only for
        /// what the file did not hold yet.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_condensed_reattach_asks_the_shim_only_for_the_rest() {
            let held = journal_of(&sample());
            let end = held.len() as u64;
            let later = [rec(Stream::Stdin, "more\n"), rec(Stream::Stdout, "three\n")];
            let tail = later.clone();
            let (found, server) =
                fake_shim_with_journal(Some(held), 1, move |from| replayed(&tail, from));
            let (agent, records) = super::super::attach_condensed::<Everything>(&found)
                .await
                .unwrap();
            drop(agent);
            assert_eq!(server.join().unwrap(), [end]);
            assert_eq!(records, [sample(), later.to_vec()].concat());
            let _ = std::fs::remove_dir_all(&found.dir);
        }

        /// Whatever keeps the file and the shim from lining up, the whole
        /// journal is replayed by the shim instead, once.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_condensed_reattach_falls_back_to_the_whole_replay() {
            type Answer = fn(u64) -> Vec<FromShim>;
            type Case = (&'static str, Option<Vec<u8>>, Vec<u64>, Answer);
            let held = || Some(journal_of(&sample()));
            let end = held().unwrap().len() as u64;
            let cases: [Case; 5] = [
                ("no file", None, vec![0], |_| vec![]),
                ("the offset is refused", held(), vec![end, 0], |_| {
                    let message = "offset is past the journal end".into();
                    vec![welcome(false), FromShim::Error { message }]
                }),
                // The shim starts over from the oldest record it has.
                ("a trimmed journal", held(), vec![end, 0], |from| {
                    replayed(&sample(), from + 4096)
                }),
                ("trimmed, nothing after", held(), vec![end, 0], |from| {
                    replayed(&[], from + 4096)
                }),
                ("writes were lost", held(), vec![end, 0], |from| {
                    let mut frames = replayed(&[], from);
                    frames[0] = welcome(true);
                    frames
                }),
            ];
            for (name, file, asks, answer) in cases {
                let (found, server) = fake_shim_with_journal(file, asks.len(), move |from| {
                    if from == 0 {
                        replayed(&sample(), 0)
                    } else {
                        answer(from)
                    }
                });
                let (agent, records) = super::super::attach_condensed::<Everything>(&found)
                    .await
                    .unwrap();
                drop(agent);
                assert_eq!(server.join().unwrap(), asks, "{name}");
                assert_eq!(records, sample(), "{name}");
                let _ = std::fs::remove_dir_all(&found.dir);
            }
        }

        #[test]
        fn whole_lines_carry_nothing() {
            let mut replay = vec![rec(Stream::Stdout, "x\n"), rec(Stream::Stderr, "oops")];
            assert!(split_partial_stdout(&mut replay).is_empty());
            assert_eq!(replay.len(), 2);
        }
    }
}
