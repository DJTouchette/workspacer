//! The background hub: `serve --detach`, the hub `run` starts when there is
//! none, and `shutdown`. It is this same executable running `serve` in a
//! session of its own, with no terminal.
//!
//! Its state lives in the config directory: `background-hub.json` says where
//! it listens, `background-hub.lock` is held for as long as it runs (so a
//! record left by a crash is never believed), `background-hub.log` has its
//! errors and `background-hub.stop` asks it to stop. A file rather than a
//! signal, because Windows has none to send.
use super::{
    CommandLine,
    target::{Kind, Target, exit, machine, stop},
};
use crate::services::{
    launch::session_facade::{ACCESS_FILE_ENV, HUB_URL_ENV, SESSION_ID_ENV},
    platform::atomic_json,
};
use anyhow::{Context as _, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Longer than `serve`'s own limits, so its error arrives rather than ours.
const START_BUDGET: Duration = Duration::from_secs(90);
/// `serve` gives its agents time to stop in order.
const STOP_BUDGET: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(250);
/// What a stop request says when the agents are to be left running.
const KEEP_AGENTS: &str = "keep-agents";
/// And when the service manager is to start the next hub.
const RESTART: &str = "restart";

/// What a Claude Code session tells the programs it starts about itself. The
/// hub outlives that session, and its agents are not part of it. Settings of
/// the user's, such as `CLAUDE_CONFIG_DIR`, are not among them.
const CALLER: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_LAUNCHED_BY_SESSION_IDS",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_PROJECT_DIR",
];

fn file(config: &Path, kind: &str) -> PathBuf {
    config.join(format!("background-hub.{kind}"))
}
fn open_lock(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))
}

/// What the running background hub says about itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Recorded {
    pub pid: u32,
    pub bus_url: String,
    /// The release it is, and the program (with what goes before the
    /// subcommand) that starts what is installed there now.
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub program: Vec<PathBuf>,
}
impl Recorded {
    /// The background hub of `config`, only while it runs.
    pub fn read(config: &Path) -> Option<Self> {
        let recorded = serde_json::from_slice(&std::fs::read(file(config, "json")).ok()?).ok()?;
        let lock = File::options()
            .read(true)
            .write(true)
            .open(file(config, "lock"))
            .ok()?;
        // Free: whoever wrote the record is gone.
        lock.try_lock_exclusive().is_err().then_some(recorded)
    }
    /// The background hub `config` last had, running or not. A hub that was
    /// shut down leaves none: this one crashed, or the machine restarted.
    pub fn last(config: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(file(config, "json")).ok()?).ok()
    }
    /// Drop the record of a hub that is gone.
    fn forget(config: &Path) {
        if let Ok(lock) = open_lock(&file(config, "lock"))
            && lock.try_lock_exclusive().is_ok()
        {
            let _ = std::fs::remove_file(file(config, "json"));
        }
    }
}

/// Held by the background hub for its lifetime.
pub(super) struct Presence {
    config: PathBuf,
    _lock: File,
}
impl Presence {
    pub fn announce(config: &Path, bus_url: String) -> Result<Self> {
        let lock = open_lock(&file(config, "lock"))?;
        // A reader asking whether anyone holds it takes it for an instant.
        let held = (0..20).all(|_| {
            let held = lock.try_lock_exclusive().is_err();
            if held {
                std::thread::sleep(Duration::from_millis(25));
            }
            held
        });
        anyhow::ensure!(
            !held,
            "another background hub is running with this config directory"
        );
        let _ = std::fs::remove_file(file(config, "stop"));
        let recorded = Recorded {
            pid: std::process::id(),
            bus_url,
            version: crate::version::current().to_owned(),
            program: super::install::program()?,
        };
        atomic_json(&file(config, "json"), &json!(recorded), true)?;
        Ok(Self {
            config: config.to_owned(),
            _lock: lock,
        })
    }
    /// Resolves when `shutdown` asks. A restart asks for the agents to be left
    /// running, for the next hub to pick up.
    /// Returns whether it is to be started again.
    pub async fn asked_to_stop(&self) -> bool {
        let request = file(&self.config, "stop");
        loop {
            tokio::time::sleep(POLL * 2).await;
            if let Ok(asked) = std::fs::read_to_string(&request) {
                let again = asked == RESTART;
                if again || asked == KEEP_AGENTS {
                    claudemon::agent_shim::set_detach_on_shutdown(true);
                }
                return again;
            }
        }
    }
}
impl Drop for Presence {
    fn drop(&mut self) {
        for kind in ["json", "stop"] {
            let _ = std::fs::remove_file(file(&self.config, kind));
        }
    }
}

/// Start a hub for `run`, which found none.
pub(super) async fn start_default(args: &CommandLine, allow_new: Option<bool>) -> Result<Target> {
    let mut serve: Vec<OsString> = Vec::new();
    for (flag, path) in [
        ("--config-dir", &args.config_dir),
        ("--tokens-file", &args.tokens_file),
    ] {
        if let Some(path) = path {
            serve.extend([flag.into(), std::path::absolute(path)?.into()]);
        }
    }
    // Through the environment, not an argument every user can list.
    let token = args.token.clone().filter(|token| !token.is_empty());
    serve.push("serve".into());
    // Its arguments are absolute, so it need not sit in (and pin) the caller's
    // directory, which may be a worktree about to be removed.
    let home = args.directory()?;
    start(args, serve, token, Some(&home), allow_new).await
}
/// Start `serve` as this command line describes it.
pub(super) async fn detach(args: &CommandLine, allow_new: Option<bool>) -> Result<Target> {
    let serve = std::env::args_os().skip(1).collect();
    start(args, serve, None, None, allow_new).await
}
async fn start(
    args: &CommandLine,
    serve: Vec<OsString>,
    token: Option<String>,
    directory: Option<&Path>,
    allow_new: Option<bool>,
) -> Result<Target> {
    let config = args.directory()?;
    // Identity first, and here: a refusal reaches the terminal, and none of
    // the files below can be mistaken for state that lost its identity.
    // Nothing yet, or only what a start that failed right here left.
    let new_install = crate::state_loss::Snapshot::take(&config).only(|name| {
        name.starts_with("background-hub.") || matches!(name, "remote-token" | ".remote-token.lock")
    });
    if args.credential()?.is_empty() {
        super::load_or_create_host_token(&config, super::identity::allow_new_token(allow_new))?;
    }
    std::fs::create_dir_all(&config)?;
    // One at a time: of two `run`s at once, the second uses the first's hub.
    let starting = open_lock(&file(&config, "starting"))?;
    let deadline = Instant::now() + START_BUDGET;
    while starting.try_lock_exclusive().is_err() {
        anyhow::ensure!(
            Instant::now() < deadline,
            "another command is still starting the background hub; try again"
        );
        tokio::time::sleep(POLL).await;
    }
    if let Ok(running) = machine(args).await? {
        return Ok(running);
    }
    let log_path = file(&config, "log");
    let mut log = File::options();
    log.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut log, 0o600);
    let log = log
        .open(&log_path)
        .with_context(|| format!("cannot open {}", log_path.display()))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(serve)
        // Last, so it belongs to `serve`.
        .arg("--background-child")
        .args(new_install.then_some("--new-install"))
        .stdin(Stdio::null())
        // The banner holds the pairing credential: it is not for a log.
        .stdout(Stdio::null())
        .stderr(log)
        // It outlives whoever starts it, and is nobody's session.
        .env_remove("WORKSPACER_PARENT_PID");
    for name in [SESSION_ID_ENV, HUB_URL_ENV, ACCESS_FILE_ENV]
        .iter()
        .chain(CALLER)
    {
        command.env_remove(name);
    }
    if let Some(token) = token {
        command.env("HUB_TOKEN", token);
    }
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        keep_own_output();
    }
    let mut child = command.spawn().context("cannot start the background hub")?;
    let deadline = Instant::now() + START_BUDGET;
    loop {
        if let Some(status) = child.try_wait()? {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(5).collect();
            let why = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
            let why = why.trim_start_matches("workspacer: ");
            return Err(stop(
                exit::NO_HUB,
                if why.is_empty() {
                    format!("the background hub did not start ({status})")
                } else {
                    format!("the background hub did not start:\n{why}")
                },
            ));
        }
        if Recorded::read(&config).is_some_and(|hub| hub.pid == child.id())
            && let Ok(target) = machine(args).await?
        {
            return Ok(target);
        }
        if Instant::now() >= deadline {
            // Ours, and not known to be of use to anyone.
            let _ = child.kill();
            let _ = child.wait();
            return Err(stop(
                exit::NO_HUB,
                format!(
                    "the background hub was not ready in time; see {}",
                    log_path.display()
                ),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Windows hands a child every inheritable handle, this command's own output
/// among them: `$(workspacer run …)` would then wait for the hub to exit.
#[cfg(windows)]
fn keep_own_output() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: a standard handle of this process; an invalid one is refused.
        unsafe { SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// `serve --detach`: start it and say where it is.
pub(super) async fn run_detached(
    args: &CommandLine,
    serve: &super::ServeArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    // What `serve` refuses outright is said here, not in a log.
    super::plan_serve(args, serve)?;
    let config = args.directory()?;
    let before = Recorded::read(&config);
    let target = detach(args, serve.allow_new_token).await?;
    let hub = Recorded::read(&config);
    let already = hub.is_none() || before.is_some();
    if args.json {
        super::print_json(
            out,
            &json!({"busUrl":target.url,"pid":hub.as_ref().map(|hub| hub.pid),"alreadyRunning":already,"log":file(&config,"log")}),
        )?;
        return Ok(0);
    }
    match hub {
        // Not ours: a `serve` in a terminal or a service.
        None => writeln!(
            out,
            "A hub is already running at {}, started by `workspacer serve`",
            target.url
        )?,
        Some(hub) => {
            writeln!(
                out,
                "Background hub {} at {} (pid {})",
                if already {
                    "already running"
                } else {
                    "started"
                },
                target.url,
                hub.pid
            )?;
            writeln!(err, "Log: {}", file(&config, "log").display())?;
            writeln!(err, "Stop it with `workspacer shutdown`")?;
            hint_link(err)?;
        }
    }
    Ok(0)
}

/// The agents of the last hub that run on without one, as the end of a
/// sentence: a hub that could not start leaves them to the next.
fn agents_left() -> String {
    let home = super::identity::home_directory();
    let database = home.and_then(|home| super::serve::database(None, &home));
    let left = database.map(|path| claudemon::agent_shim::left_running(&path));
    let left = left.unwrap_or_default();
    if left.is_empty() {
        return String::new();
    }
    let named = left
        .iter()
        .map(|(session, pid)| format!("{session} (pid {pid})"));
    format!(
        ", but these agents of the last one still run: {}. They stop by themselves when no hub comes back for them",
        named.collect::<Vec<_>>().join(", ")
    )
}

/// `shutdown [--force]`: stop the background hub, never another one.
pub(super) async fn shutdown(args: &CommandLine, force: bool, out: &mut dyn Write) -> Result<i32> {
    let config = args.directory()?;
    let Some(hub) = Recorded::read(&config) else {
        if Recorded::last(&config).is_some() {
            Recorded::forget(&config);
        }
        let other = machine(args).await?.is_ok();
        return Err(stop(
            exit::NO_HUB,
            if other {
                "the running hub was not started in the background; stop it where `workspacer serve` runs (its terminal or service)".into()
            } else {
                format!("no background hub is running{}", agents_left())
            },
        ));
    };
    ask_to_stop(&config, &hub, args.credential()?, force).await?;
    if args.json {
        super::print_json(out, &json!({"ok":true,"pid":hub.pid}))?;
    } else {
        writeln!(out, "Background hub stopped")?;
    }
    Ok(0)
}

/// Stop `hub` and its agents, unless some are working and it is not `force`d.
pub(super) async fn ask_to_stop(
    config: &Path,
    hub: &Recorded,
    token: String,
    force: bool,
) -> Result<()> {
    if !force {
        let target = Target {
            url: hub.bus_url.clone(),
            token,
            kind: Kind::Machine,
            session: None,
        };
        let client = target.connect().await?;
        let working = super::agents::working(&client).await;
        client.close();
        let working = working?;
        if !working.is_empty() {
            return Err(stop(
                exit::FAILED,
                format!(
                    "still at work: {}. Wait for them, or stop anyway with --force; they then read Paused until your next `workspacer send`",
                    working.join(", ")
                ),
            ));
        }
    }
    request_stop(config, hub, &hub.pid.to_string()).await
}
/// Stop `hub` and leave its agents running for the hub that comes next.
pub(super) async fn stop_keeping_agents(config: &Path, hub: &Recorded) -> Result<()> {
    request_stop(config, hub, KEEP_AGENTS).await
}
/// The same, and have the service manager start the next one, whatever becomes
/// of whoever asks.
pub(super) async fn restart(config: &Path, hub: &Recorded) -> Result<()> {
    request_stop(config, hub, RESTART).await
}
async fn request_stop(config: &Path, hub: &Recorded, request: &str) -> Result<()> {
    crate::services::platform::atomic_bytes(&file(config, "stop"), request.as_bytes(), true)?;
    let deadline = Instant::now() + STOP_BUDGET;
    while Recorded::read(config).is_some_and(|now| now.pid == hub.pid) {
        anyhow::ensure!(
            Instant::now() < deadline,
            "the background hub (pid {}) was asked to stop but is still running",
            hub.pid
        );
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

/// The name the desktop app lists this machine's background hub under.
const PEER: &str = "background";
const PEER_TOKEN_FILE: &str = "background-hub.token";
fn linked(config: &Path) -> bool {
    crate::federation::config::read_rows(&config.join("peers.json"))
        .unwrap_or_default()
        .iter()
        .any(|row| row["name"] == PEER)
}
/// Say how the desktop app gets to see these agents, where there is an app
/// that does not.
pub(super) fn hint_link<W: Write + ?Sized>(err: &mut W) -> Result<()> {
    if super::target::desktop_config().is_some_and(|config| !linked(&config)) {
        writeln!(
            err,
            "To see its agents in the desktop app, run `workspacer link-app` once"
        )?;
    }
    Ok(())
}
/// `link-app`: list the hub on this machine in the desktop app, as the linked
/// machine "background".
pub(super) async fn link_app(args: &CommandLine, out: &mut dyn Write) -> Result<i32> {
    let desktop = super::target::desktop_config().ok_or_else(|| {
        stop(
            exit::FAILED,
            "the desktop app has not been used on this machine yet; open it once first",
        )
    })?;
    let running = machine(args).await?.map_err(|_| {
        stop(
            exit::NO_HUB,
            "no background hub is running to link; start one with `workspacer serve --detach`",
        )
    })?;
    // A credential of its own, so it can be revoked without the owner's.
    let tokens = args.tokens_path()?;
    const LABEL: &str = "desktop-app-link";
    let record = crate::auth::update_records(&tokens, |records| {
        records.retain(|record| record.label != LABEL);
        let record = crate::auth::new_record(crate::auth::Scope::Operator, LABEL)?;
        records.push(record.clone());
        Ok(record)
    })?;
    crate::services::platform::atomic_bytes(
        &desktop.join(PEER_TOKEN_FILE),
        record.token.as_bytes(),
        true,
    )?;
    let app = super::target::desktop().await;
    if let Some(app) = &app {
        use workspacer_kernel::methods;
        let client = app.connect().await?;
        let linked = async {
            if linked(&desktop) {
                client
                    .call(methods::FEDERATION_REMOVE_PEER, json!({"name":PEER}))
                    .await?;
            }
            client
                .call(
                    methods::FEDERATION_ADD_PEER,
                    json!({"name":PEER,"url":running.url,"tokenFile":PEER_TOKEN_FILE}),
                )
                .await
        }
        .await;
        client.close();
        linked?;
    } else {
        let path = desktop.join("peers.json");
        let mut rows = crate::federation::config::read_rows(&path)?;
        rows.retain(|row| row["name"] != PEER);
        rows.push(
            json!({"name":PEER,"url":running.url,"tokenFile":PEER_TOKEN_FILE,"dispatch":false}),
        );
        crate::federation::config::write_rows(&path, &rows)?;
    }
    if args.json {
        super::print_json(
            out,
            &json!({"ok":true,"name":PEER,"url":running.url,"appRunning":app.is_some()}),
        )?;
    } else {
        writeln!(
            out,
            "Linked: the desktop app {} the background hub's agents under \"{PEER}\". Remove it in Settings → Remote → Linked machines",
            if app.is_some() {
                "now shows"
            } else {
                "will show"
            }
        )?;
    }
    Ok(0)
}
