use super::*;
use crate::shell::data_dir::{PREVIEW_DATA_FOLDER, adopt_preview_directory};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Backend stores are isolated from an existing Go stack. Provider accounts
/// and the cleanup of old Claude hooks still use their chosen home.
#[derive(Clone, Debug)]
pub struct RustOptions {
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
    /// The store directory itself, where an Electron import lands.
    pub directory: PathBuf,
    pub electron_import: super::electron_import::ElectronImport,
}

impl RustOptions {
    /// The app's own data folder. A folder left by a preview build (named
    /// [`PREVIEW_DATA_FOLDER`]) is renamed to it the first time this runs.
    pub fn default_directory() -> Result<PathBuf> {
        let base = directories::BaseDirs::new().context("Cannot locate native data directory")?;
        Ok(adopt_preview_directory(base.data_local_dir()))
    }
    /// The identity device-local settings are filed under for the default
    /// install. It predates the data folder's rename and keeps the preview
    /// path, so names, archives and bookmarks saved by a preview build still
    /// belong to the same install.
    pub fn settings_scope(&self, default_install: bool) -> String {
        let config = match self.directory.parent() {
            Some(parent) if default_install => parent.join(PREVIEW_DATA_FOLDER).join("config"),
            _ => self.config_dir.clone(),
        };
        format!("rust-local:{}", config.display())
    }
    pub fn isolated(directory: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&directory)?;
        let directory = std::fs::canonicalize(directory)?;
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
            directory,
            electron_import: Default::default(),
        })
    }
}

/// A notice-only view while the backend starts. It keeps the channel's
/// terminal feed: the window waits on that feed and the controller loop adopts it.
fn placeholder(views: &watch::Sender<Arc<View>>, notice: String) -> View {
    let mut view = View::default();
    view.shell.notice = notice;
    view.sessions.terminal_feed = views.borrow().sessions.terminal_feed.clone();
    view
}

pub(super) async fn run(
    options: RustOptions,
    commands: mpsc::Receiver<Command>,
    views: watch::Sender<Arc<View>>,
    status: watch::Sender<Status>,
    mut stopping: oneshot::Receiver<()>,
) -> Result<()> {
    let started = std::time::Instant::now();
    if options.electron_import != super::electron_import::ElectronImport::Off
        && let Some(sources) = super::electron_import::Sources::detect()
    {
        views.send_replace(Arc::new(placeholder(
            &views,
            "Importing settings and sessions from the Electron app…".into(),
        )));
        let (mode, target) = (options.electron_import, options.directory.clone());
        let imported = tokio::task::spawn_blocking(move || {
            super::electron_import::run(mode, &sources, &target)
        })
        .await
        .context("Electron import stopped")?;
        match imported {
            Ok(Some(report)) => tracing::info!(
                files = report.files,
                database = report.database,
                backup = ?report.backup,
                "imported Electron app data"
            ),
            Ok(None) => {}
            // Forced imports were asked for by name: fail loudly. A first-run
            // import that fails leaves a fresh store and retries next launch.
            Err(error) if mode == super::electron_import::ElectronImport::Force => {
                return Err(error.context("Import from the Electron app failed"));
            }
            Err(error) => tracing::warn!("Electron import failed; starting fresh: {error:#}"),
        }
    }
    views.send_replace(Arc::new(placeholder(
        &views,
        "Starting Rust backend…".into(),
    )));
    let (preferred_hub_port, preferred_mcp_port) =
        (options.preferred_hub_port, options.preferred_mcp_port);
    let mut hub_options = workspacer_hub::Options::default();
    // The /app web client this once pointed at is gone; say so once.
    if let Some(notice) =
        workspacer_hub::cli::webapp_dir_notice(None, std::env::var_os("WORKSPACER_WEBAPP_DIR"))
    {
        tracing::warn!("{notice}");
    }
    // Tailscale Serve forwards to a fixed loopback port and keeps doing so
    // across restarts, so the bus listener reuses the port it first got.
    let port_file = options.config_dir.join("hub-port");
    let saved_port = read_port(&port_file);
    hub_options.listen = Some(listen_address(
        saved_port.or(options.preferred_hub_port),
        "hub",
    ));
    // Agents keep the MCP URL they were launched with, and some outlive the
    // app (an update, a restart). A stable port keeps their workspacer tools
    // working.
    let mcp_port_file = options.config_dir.join("mcp-port");
    let saved_mcp_port = read_port(&mcp_port_file);
    hub_options.mcp_listen = Some(listen_address(
        saved_mcp_port.or(options.preferred_mcp_port),
        "MCP",
    ));
    // The engine's own callbacks (PTY Claude hooks, the statusline, the
    // per-session ask endpoint) are baked into each agent at launch too, and
    // agents under a shim survive the engine, so these ports stay put as well.
    let engine_api_file = options.config_dir.join("engine-api-port");
    let engine_hook_file = options.config_dir.join("engine-hook-port");
    let (saved_api, saved_hook) = (read_port(&engine_api_file), read_port(&engine_hook_file));
    let engine_api_port = listen_address(saved_api, "engine API").port();
    let engine_hook_port = listen_address(saved_hook, "engine hook").port();
    hub_options.trusted_hosts_file = Some(options.config_dir.join("hub-trusted-hosts"));
    hub_options.config_dir = Some(options.config_dir);
    hub_options.peers_file = hub_options
        .config_dir
        .as_ref()
        .map(|dir| dir.join("peers.json"));
    hub_options.data_dir = Some(options.data_dir);
    hub_options.jobs_file = hub_options
        .data_dir
        .as_ref()
        .map(|directory| directory.join("jobs.json"));
    // The desktop owner strips the claudemon hooks earlier versions merged
    // into the user's Claude settings files, each profile's included. Normal
    // sessions use no hooks; terminal ones carry their own per launch.
    hub_options.claude_hook_settings = options
        .claude_hooks
        .then(|| options.home_dir.join(".claude/settings.json"));
    hub_options.home_dir = Some(options.home_dir);
    workspacer_hub::backend::configure_local_integrations(&mut hub_options)?;
    let usage_poll_on_boot = options.usage_poll_on_boot.or_else(|| {
        workspacer_hub::backend::configured_usage_polling(hub_options.config_dir.as_deref())
    });
    let mut owner = workspacer_hub::backend::Backend::prepare(
        claudemon::daemon::ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: engine_hook_port,
            api_port: engine_api_port,
            db_path: options.database,
        },
        claudemon::daemon::embedded::Options { usage_poll_on_boot },
    )?;
    let result=async {
        tokio::select! {
            _=&mut stopping=>return Ok(()),
            ready=tokio::time::timeout(std::time::Duration::from_secs(90),owner.initialize(hub_options))=>ready.context("Rust backend startup timed out")??,
        }
        let handle = owner.handle();
        let (backend,events)=Backend::in_process(&handle).await?;
        let engine=owner.engine_endpoints().context("Owned engine stopped before native readiness")?;
        for (saved,file,addr) in [(saved_api,&engine_api_file,engine.api_addr),(saved_hook,&engine_hook_file,engine.hook_addr)]{
            if saved!=Some(addr.port()) && let Err(error)=std::fs::write(file,format!("{}\n",addr.port())){
                eprintln!("could not save an engine port: {error:#}");
            }
        }
        let mut owned_listeners=vec![engine.api_addr,engine.hook_addr];
        if let workspacer_hub::Status::Ready{address,mcp_address,..}=handle.status().borrow().clone(){
            if let Some(address)=address && keeps_port(saved_port,preferred_hub_port,address.port()) && let Err(error)=std::fs::write(&port_file,format!("{}\n",address.port())){
                eprintln!("could not save the hub port: {error:#}");
            }
            if let Some(address)=mcp_address && keeps_port(saved_mcp_port,preferred_mcp_port,address.port()) && let Err(error)=std::fs::write(&mcp_port_file,format!("{}\n",address.port())){
                eprintln!("could not save the MCP port: {error:#}");
            }
            if let Some(address)=address && let Some(config)=port_file.parent() && let Err(error)=crate::shell::instance::record_ports(config,address.port(),engine.api_addr.port()){
                eprintln!("could not record the ports for other clients: {error:#}");
            }
            owned_listeners.extend(address);owned_listeners.extend(mcp_address);
        }
        else{anyhow::bail!("Owned hub stopped before native readiness");}
        tracing::info!(stage="native",elapsed_ms=started.elapsed().as_millis() as u64,"backend startup");
        RUNNING.store(true,Ordering::Release);
        status.send_replace(Status::Ready(Ready {bus_url:"in-process".into(),engine_api:Some(format!("http://{}",engine.api_addr)),engine_hook:Some(format!("http://{}",engine.hook_addr)),owned_listeners}));
        let mut hub_status=handle.status();
        tokio::select! {
            _=&mut stopping=>Ok(()),
            _=Controller::run(backend,events,commands,views.clone())=>Ok(()),
            result=async {loop{
                match hub_status.borrow_and_update().clone(){
                    workspacer_hub::Status::Failed(error)=>return Err(anyhow!("Rust hub failed: {error}")),
                    workspacer_hub::Status::Stopped=>return Err(anyhow!("Rust hub stopped unexpectedly")),_=>(),
                }
                hub_status.changed().await.context("Rust hub status closed")?;
            }}=>result,
        }
    }.await;
    let cleanup = owner.shutdown().await;
    RUNNING.store(false, Ordering::Release);
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("Rust backend cleanup also failed: {cleanup:#}")))
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// This process runs an engine, whose agents end with it.
static RUNNING: AtomicBool = AtomicBool::new(false);

pub(super) fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

/// The MCP facade's port in the desktop app and `workspacer serve`.
pub const DEFAULT_MCP_PORT: u16 = 7897;
pub const DEFAULT_HUB_PORT: u16 = 7895;

/// Whether the port a first launch got becomes this install's port. A port
/// taken only because the preferred one was busy (the Electron app is still
/// running) is not saved: the next launch tries the preferred port again
/// instead of being pinned to a stand-in for good.
fn keeps_port(saved: Option<u16>, preferred: Option<u16>, got: u16) -> bool {
    saved.is_none() && preferred.is_none_or(|preferred| preferred == got)
}

fn read_port(path: &std::path::Path) -> Option<u16> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|port| *port != 0)
}

/// The saved port when it is free, otherwise any port. A busy saved port is
/// kept on disk so the next launch tries it again.
fn listen_address(saved: Option<u16>, name: &str) -> std::net::SocketAddr {
    let loopback = std::net::Ipv4Addr::LOCALHOST;
    let port = saved
        .filter(|port| std::net::TcpListener::bind((loopback, *port)).is_ok())
        .unwrap_or(0);
    if saved.is_some_and(|saved| saved != port) {
        eprintln!(
            "{name} port {} is busy; clients that expect it (Tailscale sharing, running sessions) will not reach this session",
            saved.unwrap()
        );
    }
    (loopback, port).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window waits on the feed it saw when it opened; the startup
    /// notices published before the controller loop must not swap in another.
    #[test]
    fn startup_notices_keep_the_terminal_feed() {
        let (controller, _commands, views) = crate::controller::Controller::channels();
        let waited_on = controller.views.borrow().sessions.terminal_feed.clone();
        views.send_replace(Arc::new(placeholder(&views, "Importing…".into())));
        views.send_replace(Arc::new(placeholder(&views, "Starting…".into())));
        let view = controller.views.borrow();
        assert_eq!(view.shell.notice, "Starting…");
        assert!(Arc::ptr_eq(&view.sessions.terminal_feed, &waited_on));
    }

    #[test]
    fn a_stand_in_for_a_busy_preferred_port_is_not_saved() {
        assert!(keeps_port(None, None, 40123));
        assert!(keeps_port(None, Some(7897), 7897));
        assert!(!keeps_port(None, Some(7897), 40123));
        assert!(!keeps_port(Some(7897), Some(7897), 7897));
    }
    #[test]
    fn saved_port_is_reused_when_free_and_skipped_when_busy() {
        let dir = std::env::temp_dir().join(format!("wks-native-port-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hub-port");
        assert_eq!(read_port(&file), None);
        std::fs::write(&file, "0\n").unwrap();
        assert_eq!(read_port(&file), None);
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        std::fs::write(&file, format!("{port}\n")).unwrap();
        assert_eq!(read_port(&file), Some(port));
        assert_eq!(listen_address(Some(port), "hub").port(), 0);
        drop(busy);
        assert_eq!(listen_address(Some(port), "hub").port(), port);
        assert_eq!(listen_address(None, "hub").port(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
