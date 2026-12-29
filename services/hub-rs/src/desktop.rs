//! The desktop app's own hub: which stores and ports it uses. The app runs it
//! in process, or `workspacer service` runs it in a process of its own, and
//! either must find what the other left: the same sessions, settings, paired
//! devices and addresses.
use crate::Options;
use anyhow::{Context as _, Result};
use claudemon::daemon::{ServeConfig, embedded};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

pub const DEFAULT_HUB_PORT: u16 = 7895;
/// The MCP facade's port in the desktop app and `workspacer serve`.
pub const DEFAULT_MCP_PORT: u16 = 7897;
/// Where this run listens, for other clients on this machine: the native app
/// (`apps/native/src/shell/instance.rs`) and the TUI
/// (`apps/tui/src/running_app.rs`). Written at every start: the saved
/// `hub-port` is only the port this install would like.
const RUNNING_PORTS_FILE: &str = "running-ports.json";

#[derive(Clone, Debug)]
pub struct Desktop {
    pub database: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub home_dir: PathBuf,
    /// An explicit host override; None follows the shared config/environment.
    pub usage_poll_on_boot: Option<bool>,
    /// Remove the hooks earlier versions left in the home's Claude settings
    /// files at startup. Nothing is ever added to them, so a second instance
    /// beside a live one takes nothing from it either way.
    pub claude_hooks: bool,
    /// The MCP port a first launch tries before any free one; later launches
    /// reuse whichever it got. Only the default install asks for the
    /// desktop's 7897, so test and side-by-side instances never race for it.
    pub preferred_mcp_port: Option<u16>,
    /// The bus port a first launch tries before any free one. The default
    /// install asks for the desktop's 7895, which Tailscale sharing and
    /// paired devices set up under the Electron app already point at.
    pub preferred_hub_port: Option<u16>,
}

/// What [`crate::backend::Backend`] is started with, and the ports to save
/// once it runs.
pub struct Prepared {
    pub engine: ServeConfig,
    pub engine_options: embedded::Options,
    pub hub: Options,
    pub ports: Ports,
}

impl Desktop {
    /// The stores in `directory`, the app's data folder, asking for no ports
    /// in particular.
    pub fn in_folder(directory: &Path) -> Result<Self> {
        Ok(Self {
            database: directory.join("state.db"),
            config_dir: directory.join("config"),
            data_dir: directory.join("hub"),
            home_dir: directories::BaseDirs::new()
                .context("Cannot locate home directory")?
                .home_dir()
                .into(),
            usage_poll_on_boot: None,
            claude_hooks: true,
            preferred_mcp_port: None,
            preferred_hub_port: None,
        })
    }

    pub fn prepare(self) -> Result<Prepared> {
        let port = |name: &str| {
            let file = self.config_dir.join(name);
            (read_port(&file), file)
        };
        // Tailscale Serve forwards to a fixed loopback port and keeps doing so
        // across restarts, so the bus listener reuses the port it first got.
        let hub = port("hub-port");
        // Agents keep the MCP URL they were launched with, and some outlive the
        // app (an update, a restart). A stable port keeps their workspacer tools
        // working.
        let mcp = port("mcp-port");
        // The engine's own callbacks (PTY Claude hooks, the statusline, the
        // per-session ask endpoint) are baked into each agent at launch too, and
        // agents under a shim survive the engine, so these ports stay put as well.
        let (api, hook) = (port("engine-api-port"), port("engine-hook-port"));
        let engine = ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: listen_address(hook.0, "engine hook").port(),
            api_port: listen_address(api.0, "engine API").port(),
            db_path: self.database,
        };
        let mut options = Options::default();
        options.listen = Some(listen_address(hub.0.or(self.preferred_hub_port), "hub"));
        options.mcp_listen = Some(listen_address(mcp.0.or(self.preferred_mcp_port), "MCP"));
        options.trusted_hosts_file = Some(self.config_dir.join("hub-trusted-hosts"));
        options.peers_file = Some(self.config_dir.join("peers.json"));
        options.jobs_file = Some(self.data_dir.join("jobs.json"));
        options.data_dir = Some(self.data_dir);
        options.config_dir = Some(self.config_dir.clone());
        // The desktop owner strips the claudemon hooks earlier versions merged
        // into the user's Claude settings files, each profile's included. Normal
        // sessions use no hooks; terminal ones carry their own per launch.
        options.claude_hook_settings = self
            .claude_hooks
            .then(|| self.home_dir.join(".claude/settings.json"));
        options.home_dir = Some(self.home_dir);
        crate::backend::configure_local_integrations(&mut options)?;
        let usage_poll_on_boot = self
            .usage_poll_on_boot
            .or_else(|| crate::backend::configured_usage_polling(options.config_dir.as_deref()));
        Ok(Prepared {
            engine,
            engine_options: embedded::Options { usage_poll_on_boot },
            hub: options,
            ports: Ports {
                hub,
                mcp,
                api,
                hook,
                preferred_hub: self.preferred_hub_port,
                preferred_mcp: self.preferred_mcp_port,
                config_dir: self.config_dir,
            },
        })
    }
}

/// Each saved port with its file, as they were before this start.
pub struct Ports {
    hub: (Option<u16>, PathBuf),
    mcp: (Option<u16>, PathBuf),
    api: (Option<u16>, PathBuf),
    hook: (Option<u16>, PathBuf),
    preferred_hub: Option<u16>,
    preferred_mcp: Option<u16>,
    config_dir: PathBuf,
}
impl Ports {
    /// Write down where the backend listens, for the next start and for other
    /// clients. Returns every address it holds. Failing to write is said, and
    /// not fatal.
    pub fn save(
        &self,
        hub: Option<SocketAddr>,
        mcp: Option<SocketAddr>,
        engine: &embedded::ReadyInfo,
    ) -> Vec<SocketAddr> {
        let (api, hook) = (engine.api_addr, engine.hook_addr);
        for ((saved, file), address) in [(&self.api, api), (&self.hook, hook)] {
            if *saved != Some(address.port())
                && let Err(error) = write_port(file, address.port())
            {
                eprintln!("could not save an engine port: {error:#}");
            }
        }
        for ((saved, file), preferred, address, name) in [
            (&self.hub, self.preferred_hub, hub, "hub"),
            (&self.mcp, self.preferred_mcp, mcp, "MCP"),
        ] {
            if let Some(address) = address
                && keeps_port(*saved, preferred, address.port())
                && let Err(error) = write_port(file, address.port())
            {
                eprintln!("could not save the {name} port: {error:#}");
            }
        }
        if let Some(hub) = hub
            && let Err(error) = record_running(&self.config_dir, hub.port(), api.port())
        {
            eprintln!("could not record the ports for other clients: {error:#}");
        }
        [api, hook].into_iter().chain(hub).chain(mcp).collect()
    }
}

/// Record where this run listens (`RUNNING_PORTS_FILE`).
fn record_running(config: &Path, hub: u16, engine_api: u16) -> std::io::Result<()> {
    let record = serde_json::json!({"hub": hub, "engineApi": engine_api});
    let staged = config.join(format!("{RUNNING_PORTS_FILE}.{}", std::process::id()));
    std::fs::write(&staged, record.to_string())?;
    std::fs::rename(&staged, config.join(RUNNING_PORTS_FILE))
}

/// Whether the port a first launch got becomes this install's port. A port
/// taken only because the preferred one was busy (the Electron app is still
/// running) is not saved: the next launch tries the preferred port again
/// instead of being pinned to a stand-in for good.
fn keeps_port(saved: Option<u16>, preferred: Option<u16>, got: u16) -> bool {
    saved.is_none() && preferred.is_none_or(|preferred| preferred == got)
}

fn write_port(path: &Path, port: u16) -> std::io::Result<()> {
    std::fs::write(path, format!("{port}\n"))
}
fn read_port(path: &Path) -> Option<u16> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|port| *port != 0)
}

/// The saved port when it is free, otherwise any port. A busy saved port is
/// kept on disk so the next launch tries it again.
fn listen_address(saved: Option<u16>, name: &str) -> SocketAddr {
    let loopback = std::net::Ipv4Addr::LOCALHOST;
    let port = saved
        .filter(|port| std::net::TcpListener::bind((loopback, *port)).is_ok())
        .unwrap_or(0);
    if let Some(saved) = saved.filter(|saved| *saved != port) {
        eprintln!(
            "{name} port {saved} is busy; clients that expect it (Tailscale sharing, running sessions) will not reach this session"
        );
    }
    (loopback, port).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_for_a_busy_preferred_port_is_not_saved() {
        assert!(keeps_port(None, None, 40123));
        assert!(keeps_port(None, Some(7897), 7897));
        assert!(!keeps_port(None, Some(7897), 40123));
        assert!(!keeps_port(Some(7897), Some(7897), 7897));
    }
    #[test]
    fn saved_port_is_reused_when_free_and_skipped_when_busy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hub-port");
        assert_eq!(read_port(&file), None);
        std::fs::write(&file, "0\n").unwrap();
        assert_eq!(read_port(&file), None);
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        write_port(&file, port).unwrap();
        assert_eq!(read_port(&file), Some(port));
        assert_eq!(listen_address(Some(port), "hub").port(), 0);
        drop(busy);
        assert_eq!(listen_address(Some(port), "hub").port(), port);
        assert_eq!(listen_address(None, "hub").port(), 0);
    }
}
