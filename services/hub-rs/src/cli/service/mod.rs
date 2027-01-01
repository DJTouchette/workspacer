//! `workspacer service`: the desktop app's own hub as a service of the user's,
//! so it is there with no app open. Design: docs/hub-service.md.
//!
//! The service runs on the app's data folder, so it has the app's sessions,
//! settings and paired devices; only one of the two can hold that folder at a
//! time. The app asks [`installed`] when it starts, and with the service there
//! it uses [`connect`] instead of starting a hub in its own process.
mod manager;

use super::{
    CommandLine,
    background::{self, Presence, Recorded},
    target::{self, Answer, exit, stop},
};
use crate::{
    Status,
    desktop::{DEFAULT_HUB_PORT, DEFAULT_MCP_PORT, Desktop, Prepared},
};
use anyhow::{Context as _, Result, bail};
use manager::{Definition, Manager, State};
use serde_json::json;
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The app gives its own hub as long.
const START_BUDGET: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(300);
/// Times to start it before giving up, a second or more apart.
const STARTS: usize = 5;
/// How the service ends when it was asked to restart: as a
/// failure, so that the service manager starts it again whatever becomes of
/// whoever asked.
pub(super) const AGAIN: i32 = 75;

#[derive(clap::Subcommand, Debug)]
pub enum ServiceCommand {
    /// Set the service up and start it: at every login, and again after a crash
    Install,
    /// Start it
    Start,
    /// Stop it, and its agents, until the next login or the app is opened
    Stop {
        /// Even while agents are working
        #[arg(long)]
        force: bool,
    },
    /// Start it again. Agents keep running
    Restart,
    /// Say whether it is set up and running
    Status,
    /// Stop it and take it away: the app runs its own hub again
    Remove {
        /// Even while agents are working
        #[arg(long)]
        force: bool,
    },
    /// What the service runs.
    #[command(hide = true)]
    Run {
        /// The desktop app's data folder.
        #[arg(long)]
        data: PathBuf,
    },
}

/// Whether the hub of the app whose data is in `data` is the service's to run.
pub fn installed(data: &Path) -> bool {
    Manager::current().is_some_and(|manager| manager.installed(data))
}
/// Where the service's hub is, and the credential of its owner.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub bus_url: String,
    pub token: String,
}
/// Where the running service of the app whose data is in `data` listens now.
pub fn address(data: &Path) -> Option<String> {
    Recorded::read(&data.join("config")).map(|hub| hub.bus_url)
}
/// The running service of the app whose data is in `data`. One that is not
/// running is started, and one whose program was updated since it started is
/// started again, with its agents left running.
pub async fn connect(data: &Path) -> Result<Endpoint> {
    let manager = manager()?;
    let config = data.join("config");
    if let Some(hub) = Recorded::read(&config)
        && outdated(&hub).await
    {
        background::restart(&config, &hub).await?;
    }
    let hub = ready(&manager, data).await?;
    Ok(Endpoint {
        bus_url: hub.bus_url,
        token: token(&config)?,
    })
}

fn manager() -> Result<Manager> {
    Manager::current().ok_or_else(|| {
        stop(
            exit::FAILED,
            "services are not supported on this system; use `workspacer serve --detach`",
        )
    })
}
fn token(config: &Path) -> Result<String> {
    let path = config.join("remote-token");
    let token = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(token.trim().to_owned())
}
/// The service's data folder, once it is set up.
fn data(manager: &Manager) -> Result<PathBuf> {
    target::desktop_folder()
        .filter(|data| manager.installed(data))
        .ok_or_else(|| {
            stop(
                exit::FAILED,
                "the service is not set up; `workspacer service install` does that",
            )
        })
}

/// Whether what is installed is another release than the running `hub`.
async fn outdated(hub: &Recorded) -> bool {
    let Some((program, before)) = hub.program.split_first() else {
        return false;
    };
    let mut ask = tokio::process::Command::new(program);
    ask.args(before)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), ask.output()).await {
        Ok(Ok(said)) if said.status.success() => String::from_utf8_lossy(&said.stdout)
            .trim()
            .strip_prefix("workspacer ")
            .is_some_and(|version| version != hub.version),
        // Uninstalled, or being replaced: nothing better to start.
        _ => false,
    }
}

/// Wait for the service to answer, starting it if it is not on its way up.
async fn ready(manager: &Manager, data: &Path) -> Result<Recorded> {
    let config = data.join("config");
    let deadline = Instant::now() + START_BUDGET;
    let mut started: Option<Instant> = None;
    let mut starts = 0;
    let mut refused: Option<String> = None;
    let failed = |why: &str, refused: Option<&String>| {
        let said = match refused {
            Some(refused) => Some(refused.clone()),
            None => manager.last_error(data),
        };
        stop(
            exit::NO_HUB,
            format!(
                "the Workspacer service {why}{}\nIts log: {}\nTo have the app run its own hub again: workspacer service remove",
                said.map(|said| format!(": {said}")).unwrap_or_default(),
                manager.log_hint(data)
            ),
        )
    };
    loop {
        if let Some(hub) = Recorded::read(&config) {
            let token = token(&config)?;
            match target::probe(&hub.bus_url, &token).await {
                Answer::Ready => return Ok(hub),
                Answer::Refused => return Err(failed("refused the app's credential", None)),
                Answer::Down(_) => {}
            }
        } else if started.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            let state = match manager.state() {
                Ok(state) => state,
                Err(error) => return Err(failed("cannot be asked", Some(&format!("{error:#}")))),
            };
            match state {
                State::Active => {}
                // The service manager tried a few times itself.
                State::Failed if starts > 0 => {
                    return Err(failed("did not start", refused.as_ref()));
                }
                State::Stopped if starts >= STARTS => {
                    return Err(failed("does not stay up", refused.as_ref()));
                }
                State::Stopped | State::Failed => {
                    // launchd may still be putting the last one away.
                    refused = manager.start().err().map(|error| {
                        format!("{error:#}\nIf Workspacer was moved or renamed, run `workspacer service install` from where it is now")
                    });
                    starts += 1;
                    started = Some(Instant::now());
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(failed("was not ready in time", refused.as_ref()));
        }
        tokio::time::sleep(POLL).await;
    }
}

pub(super) async fn command(
    args: &CommandLine,
    command: &ServiceCommand,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    if let ServiceCommand::Run { data } = command {
        return run(data).await;
    }
    let manager = manager()?;
    match command {
        ServiceCommand::Run { .. } => unreachable!("handled above"),
        ServiceCommand::Install => install(args, &manager, out, err).await,
        ServiceCommand::Start => {
            let data = data(&manager)?;
            refuse_beside_app(&data).await?;
            let hub = ready(&manager, &data).await?;
            say_running(args, &hub, out)
        }
        ServiceCommand::Restart => {
            let data = data(&manager)?;
            refuse_beside_app(&data).await?;
            if let Some(hub) = Recorded::read(&data.join("config")) {
                background::restart(&data.join("config"), &hub).await?;
            }
            let hub = ready(&manager, &data).await?;
            say_running(args, &hub, out)
        }
        ServiceCommand::Stop { force } => {
            let data = data(&manager)?;
            end(&manager, &data, *force).await?;
            say(args, "Service stopped", out)
        }
        ServiceCommand::Remove { force } => {
            let data = data(&manager)?;
            if let Err(error) = end(&manager, &data, *force).await {
                // With no hub left there is nothing to keep it for, whatever
                // the service manager says.
                if Recorded::read(&data.join("config")).is_some() {
                    return Err(error);
                }
            }
            manager.remove()?;
            say(
                args,
                "Service removed. The app runs its own hub the next time it is opened",
                out,
            )
        }
        ServiceCommand::Status => status(args, &manager, out).await,
    }
}

fn say(args: &CommandLine, message: &str, out: &mut dyn Write) -> Result<i32> {
    if args.json {
        super::print_json(out, &json!({"ok":true}))?;
    } else {
        writeln!(out, "{message}")?;
    }
    Ok(0)
}
fn say_running(args: &CommandLine, hub: &Recorded, out: &mut dyn Write) -> Result<i32> {
    if args.json {
        super::print_json(out, &json!({"ok":true,"busUrl":hub.bus_url,"pid":hub.pid}))?;
    } else {
        writeln!(out, "Service running at {} (pid {})", hub.bus_url, hub.pid)?;
    }
    Ok(0)
}

/// Whether the app is open with a hub of its own, which holds the folder.
async fn app_has_the_hub() -> bool {
    target::desktop()
        .await
        .is_some_and(|hub| hub.kind == target::Kind::Desktop)
}
async fn refuse_beside_app(data: &Path) -> Result<()> {
    if Recorded::read(&data.join("config")).is_none() && app_has_the_hub().await {
        return Err(stop(
            exit::FAILED,
            "the app is open with a hub of its own. Quit it and open it again: it then uses the service",
        ));
    }
    Ok(())
}

async fn end(manager: &Manager, data: &Path, force: bool) -> Result<()> {
    let config = data.join("config");
    if let Some(hub) = Recorded::read(&config) {
        let asked = background::ask_to_stop(&config, &hub, token(&config)?, force).await;
        // One that hangs is the service manager's to end.
        if !force {
            asked?;
        }
    }
    manager.stop()
}

async fn install(
    args: &CommandLine,
    manager: &Manager,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let data = target::desktop_folder()
        .filter(|data| data.join("config/remote-token").is_file())
        .ok_or_else(|| {
            stop(
                exit::FAILED,
                "the desktop app has not been used on this machine yet; open it once first. For a machine without it, see docs/background-agents-cli.md",
            )
        })?;
    let config = data.join("config");
    let program = super::install::program()?;
    let running = Recorded::read(&config);
    // launchd takes a changed definition only with the job stopped, and the
    // old program must not come back before that.
    if let Some(hub) = &running {
        background::stop_keeping_agents(&config, hub).await?;
    }
    let installed = manager.install(&Definition {
        program: &program,
        data: &data,
    });
    if installed.is_err() && running.is_some() {
        let _ = manager.start();
    }
    installed?;
    if running.is_none() && app_has_the_hub().await {
        if args.json {
            super::print_json(out, &json!({"ok":true,"reopenApp":true}))?;
        } else {
            writeln!(
                out,
                "Service set up. The app is open with a hub of its own: quit it and open it again to use the service"
            )?;
        }
        return Ok(0);
    }
    let hub = ready(manager, &data).await?;
    say_running(args, &hub, out)?;
    writeln!(
        err,
        "It starts when you log in. The app uses it from its next start, and quitting the app leaves it running"
    )?;
    if let Some(linger) = manager.linger_hint() {
        writeln!(
            err,
            "It stops when you log out. To keep it running then too: {linger}"
        )?;
    }
    Ok(0)
}

async fn status(args: &CommandLine, manager: &Manager, out: &mut dyn Write) -> Result<i32> {
    let data = target::desktop_folder().filter(|data| manager.installed(data));
    let hub = match &data {
        Some(data) => Recorded::read(&data.join("config")),
        None => None,
    };
    if args.json {
        super::print_json(
            out,
            &json!({
                "installed": data.is_some(),
                "running": hub.is_some(),
                "busUrl": hub.as_ref().map(|hub| &hub.bus_url),
                "pid": hub.as_ref().map(|hub| hub.pid),
                "version": hub.as_ref().map(|hub| &hub.version),
                "definition": data.is_some().then_some(&manager.file),
            }),
        )?;
        return Ok(if hub.is_some() { 0 } else { exit::FAILED });
    }
    let Some(data) = data else {
        writeln!(
            out,
            "Not set up. The app runs its own hub, and quitting the app stops it"
        )?;
        return Ok(exit::FAILED);
    };
    writeln!(
        out,
        "Set up in {} ({})",
        manager.name(),
        manager.file.display()
    )?;
    match &hub {
        Some(hub) => writeln!(
            out,
            "Running at {} (pid {}, version {})",
            hub.bus_url, hub.pid, hub.version
        )?,
        None => {
            let why = match manager.state()? {
                State::Active => "Starting".to_owned(),
                State::Stopped => "Not running".to_owned(),
                State::Failed => match manager.last_error(&data) {
                    Some(said) => format!("Failed: {said}"),
                    None => "Failed".to_owned(),
                },
            };
            writeln!(out, "{why}")?;
        }
    }
    writeln!(out, "Log: {}", manager.log_hint(&data))?;
    Ok(if hub.is_some() { 0 } else { exit::FAILED })
}

/// What the app would log of its hub, on stderr: the journal, or the file the
/// launch agent names, which nothing else keeps short.
fn log(data: &Path) {
    let file = data.join("logs/service.log");
    if std::fs::metadata(&file).is_ok_and(|file| file.len() > 8 << 20)
        && let Ok(file) = std::fs::File::options().write(true).open(&file)
    {
        let _ = file.set_len(0);
    }
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,claudemon=info,workspacer_hub=info".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

/// The service itself: the hub the app would run in its own process.
async fn run(data: &Path) -> Result<i32> {
    log(data);
    let mut signal = Box::pin(super::serve::signal());
    let mut desktop = Desktop::in_folder(data)?;
    desktop.preferred_hub_port = Some(DEFAULT_HUB_PORT);
    desktop.preferred_mcp_port = Some(DEFAULT_MCP_PORT);
    let config = desktop.config_dir.clone();
    let Prepared {
        engine,
        engine_options,
        hub,
        ports,
    } = desktop.prepare()?;
    let mut owner = crate::backend::Backend::prepare(engine, engine_options)?;
    let mut presence = None;
    let result = async {
        tokio::select! {
            result = &mut signal => return result.map(|()| 0),
            ready = tokio::time::timeout(START_BUDGET, owner.initialize(hub)) =>
                ready.context("the hub was not ready in time")??,
        }
        let mut status = owner.handle().status();
        let Status::Ready {
            address: Some(address),
            mcp_address,
        } = status.borrow().clone()
        else {
            bail!("the hub has no listener");
        };
        let engine = owner
            .engine_endpoints()
            .context("the session engine stopped")?;
        ports.save(Some(address), mcp_address, &engine);
        let announced = Presence::announce(&config, format!("ws://{address}/bus"))?;
        let announced = presence.insert(announced);
        let ended = async {
            loop {
                match status.borrow_and_update().clone() {
                    Status::Failed(error) => bail!("the hub failed: {error}"),
                    Status::Stopped => bail!("the hub stopped unexpectedly"),
                    _ => {}
                }
                status.changed().await?;
            }
        };
        tokio::select! {
            result = &mut signal => result.map(|()| 0),
            result = ended => result,
            again = announced.asked_to_stop() => Ok(if again { AGAIN } else { 0 }),
        }
    }
    .await;
    let cleanup = async {
        match result {
            Ok(code) => owner.shutdown().await.map(|()| code),
            Err(error) => Err(crate::backend::failed(error, owner.shutdown()).await),
        }
    };
    let result = tokio::select! {
        result = cleanup => result,
        _ = super::serve::signal() => std::process::exit(130),
    };
    // Only now is the hub gone: whoever asked it to stop waits for this.
    drop(presence);
    result
}
