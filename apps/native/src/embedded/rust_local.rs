use super::*;
use crate::shell::data_dir::{PREVIEW_DATA_FOLDER, adopt_preview_directory};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use workspacer_hub::desktop::{Desktop, Prepared};

/// Backend stores are isolated from an existing Go stack. Provider accounts
/// and the cleanup of old Claude hooks still use their chosen home.
#[derive(Clone, Debug)]
pub struct RustOptions {
    /// Its stores and ports, which `workspacer service` uses too.
    pub desktop: Desktop,
    /// The store directory itself, where an Electron import lands.
    pub directory: PathBuf,
    pub electron_import: super::electron_import::ElectronImport,
}

impl std::ops::Deref for RustOptions {
    type Target = Desktop;
    fn deref(&self) -> &Desktop {
        &self.desktop
    }
}
impl std::ops::DerefMut for RustOptions {
    fn deref_mut(&mut self) -> &mut Desktop {
        &mut self.desktop
    }
}

impl RustOptions {
    /// The app's own data folder. A folder left by a preview build (named
    /// [`PREVIEW_DATA_FOLDER`]) is renamed to it the first time this runs.
    pub fn default_directory() -> Result<PathBuf> {
        let base = directories::BaseDirs::new().context("Cannot locate native data directory")?;
        Ok(adopt_preview_directory(base.data_local_dir()))
    }
    /// Whether `workspacer service` runs this install's hub.
    pub fn has_service(&self) -> bool {
        workspacer_hub::cli::service::installed(&self.directory)
    }
    /// The identity device-local settings are filed under for the default
    /// install. It predates the data folder's rename and keeps the preview
    /// path, so names, archives and bookmarks saved by a preview build still
    /// belong to the same install.
    pub fn settings_scope(&self, default_install: bool) -> String {
        let config = match self.directory.parent() {
            Some(parent) if default_install => parent.join(PREVIEW_DATA_FOLDER).join("config"),
            _ => self.desktop.config_dir.clone(),
        };
        format!("rust-local:{}", config.display())
    }
    pub fn isolated(directory: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&directory)?;
        let directory = std::fs::canonicalize(directory)?;
        Ok(Self {
            desktop: Desktop::in_folder(&directory)?,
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

/// Where the service's hub is, once it runs.
pub(super) async fn service(
    options: RustOptions,
    views: &watch::Sender<Arc<View>>,
) -> Result<Config> {
    views.send_replace(Arc::new(placeholder(views, STARTING.into())));
    use workspacer_hub::cli::service;
    let hub = service::connect(&options.directory).await?;
    let mut config = Config::new(hub.bus_url, Some(hub.token))?;
    // Started again, it may have had to take another port.
    config.locate = Some((service::address, options.directory));
    Ok(config)
}

/// What the view says until the backend is there; the UI knows it by this.
const STARTING: &str = "Starting Rust backend…";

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
    views.send_replace(Arc::new(placeholder(&views, STARTING.into())));
    // The /app web client this once pointed at is gone; say so once.
    if let Some(notice) =
        workspacer_hub::cli::webapp_dir_notice(None, std::env::var_os("WORKSPACER_WEBAPP_DIR"))
    {
        tracing::warn!("{notice}");
    }
    let Prepared {
        engine,
        engine_options,
        hub: hub_options,
        ports,
    } = options.desktop.prepare()?;
    let mut owner = workspacer_hub::backend::Backend::prepare(engine, engine_options)?;
    let result=async {
        tokio::select! {
            _=&mut stopping=>return Ok(()),
            ready=tokio::time::timeout(std::time::Duration::from_secs(90),owner.initialize(hub_options))=>ready.context("Rust backend startup timed out")??,
        }
        let handle = owner.handle();
        let (backend,events)=Backend::in_process(&handle).await?;
        let engine=owner.engine_endpoints().context("Owned engine stopped before native readiness")?;
        let workspacer_hub::Status::Ready{address,mcp_address,..}=handle.status().borrow().clone()
        else{anyhow::bail!("Owned hub stopped before native readiness");};
        let owned_listeners=ports.save(address,mcp_address,&engine);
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
}
