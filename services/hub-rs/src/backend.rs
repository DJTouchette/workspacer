//! Ownership for the complete local Rust process: claudemon engine and hub.
//! Both the GUI host and standalone executable can use this owner.
mod ownership;
use crate::{Handle, Hub, Options};
use anyhow::Result;
use claudemon::daemon::{
    ServeConfig,
    embedded::{EmbeddedDaemon, Options as EngineOptions},
};

/// External plugins and provider MCP tools need listeners even when the GUI
/// itself calls the backend in memory. Identity persists across GUI restarts.
pub fn configure_local_integrations(options: &mut Options) -> Result<()> {
    use std::io::Write;
    let directory = options
        .config_dir
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("local integrations require a config directory"))?;
    // Before the first write: the identity below and the config store's first
    // load both judge "established install" by what was here before this start.
    let before = match &options.config_dir_before_start {
        Some(before) if before.directory() == directory => before.clone(),
        _ => crate::state_loss::Snapshot::take(directory),
    };
    options.config_dir_before_start = Some(before.clone());
    std::fs::create_dir_all(directory)?;
    let historical = crate::cli::config_directory().ok().and_then(|standard| {
        crate::services::platform::state_paths::historical_directory(directory, &standard)
    });
    if options.push_dir.is_none() {
        options.push_dir = historical.clone();
    }
    if options.data_dir.is_none() {
        options.data_dir = Some(historical.unwrap_or_else(|| directory.clone()));
    }
    if options.jobs_file.is_none() {
        options.jobs_file = options
            .data_dir
            .as_ref()
            .map(|directory| directory.join("jobs.json"));
    }
    if options.token.is_empty() {
        let path = directory.join("remote-token");
        match std::fs::read_to_string(&path) {
            Ok(token) => options.token = token.trim().to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Preserve credentials from the earlier experimental Rust
                // mode; the canonical pairing identity is remote-token.
                let token = match std::fs::read_to_string(directory.join("hub.token")) {
                    Ok(token) => token.trim().to_owned(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        // The same explicit escape `serve` honors: the
                        // refusal names it, and a GUI has no flag to pass.
                        crate::cli::load_or_create_desktop_host_token_after(
                            directory,
                            std::env::var("WORKSPACER_ALLOW_NEW_TOKEN").is_ok_and(|v| v == "1"),
                            &before,
                        )?
                    }
                    Err(error) => return Err(error.into()),
                };
                anyhow::ensure!(
                    !token.is_empty(),
                    "existing host credential is empty; refusing to rotate identity"
                );
                let mut file = tempfile::NamedTempFile::new_in(directory)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.as_file()
                        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                writeln!(file, "{token}")?;
                file.as_file().sync_all()?;
                match file.persist_noclobber(&path) {
                    Ok(_) => options.token = token,
                    Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        options.token = std::fs::read_to_string(&path)?.trim().to_owned();
                    }
                    Err(error) => return Err(error.error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        anyhow::ensure!(
            !options.token.is_empty(),
            "existing host credential is empty; refusing to rotate identity"
        );
    }
    options.listen.get_or_insert("127.0.0.1:0".parse()?);
    options.mcp_listen.get_or_insert("127.0.0.1:0".parse()?);
    options
        .scoped_tokens
        .get_or_insert_with(|| directory.join("tokens.json"));
    options
        .plugins_dir
        .get_or_insert_with(|| directory.join("plugins"));
    Ok(())
}

/// Match native/launcher precedence without changing process-global env.
pub fn configured_usage_polling(config_dir: Option<&std::path::Path>) -> Option<bool> {
    let explicit_environment = std::env::var_os("WORKSPACER_USAGE_POLL_ON_BOOT").is_some();
    let raw = if explicit_environment {
        String::new()
    } else {
        std::fs::read_to_string(config_dir?.join("config.yaml")).ok()?
    };
    usage_poll_setting(&raw, explicit_environment)
}
fn usage_poll_setting(raw: &str, explicit_environment: bool) -> Option<bool> {
    if explicit_environment {
        return None;
    }
    let config: serde_yaml::Value = serde_yaml::from_str(raw).ok()?;
    config.get("usage")?.get("pollOnBoot")?.as_bool()
}

/// Take the hooks earlier versions merged into Claude's settings files back
/// out: `path` (the default account's) and each configured profile's. Normal
/// Claude sessions use no hooks and terminal ones carry theirs per launch, so
/// nothing waits for this, a launch excepted, which cleans (or waits for) the
/// file its own child reads. A thread per file, and none of tokio's: one on a
/// dead network mount may never return, and must hold up neither the start,
/// the other files nor the shutdown. Being cut off by the exit is safe, a file
/// is replaced whole or not at all.
fn clean_claude_settings(
    path: std::path::PathBuf,
    config: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
) {
    fn detached(work: impl FnOnce() + Send + 'static) {
        let thread = std::thread::Builder::new().name("claude-settings".into());
        if let Err(error) = thread.spawn(work) {
            eprintln!("legacy hook cleanup did not start: {error}; continuing");
        }
    }
    fn clean(file: &std::path::Path) {
        match claudemon::daemon::init::clean_settings(file) {
            Ok(cleaned) => {
                if cleaned.changed {
                    tracing::info!(path = %file.display(), "stripped legacy claudemon hooks");
                }
                for left in cleaned.left {
                    eprintln!("legacy hook cleanup: {}: {left}", file.display());
                }
            }
            Err(error) => eprintln!("legacy hook cleanup failed: {error:#}; continuing"),
        }
    }
    detached(move || clean(&path));
    if let (Some(config), Some(home)) = (config, home) {
        detached(move || {
            for file in crate::services::accounts::profiles::claude_settings_files(&config, &home) {
                detached(move || clean(&file));
            }
        });
    }
}

pub struct Backend {
    hub: Option<Hub>,
    engine: Option<EmbeddedDaemon>,
    /// Keep-warm and worktree artifact cleanup; only an engine owner runs them.
    chores: Option<crate::services::topology::host_chores::HostChores>,
    database_lease: Option<ownership::DatabaseLease>,
}
impl Backend {
    pub async fn start(
        config: ServeConfig,
        engine_options: EngineOptions,
        options: Options,
    ) -> Result<Self> {
        let mut owner = Self::prepare(config, engine_options)?;
        if let Err(error) = owner.initialize(options).await {
            return Err(failed(error, owner.shutdown()).await);
        }
        Ok(owner)
    }
    /// Keep ownership outside a cancellable readiness future. A host that
    /// cancels initialize can still explicitly join every resource it started.
    pub fn prepare(mut config: ServeConfig, engine_options: EngineOptions) -> Result<Self> {
        let database_lease = ownership::DatabaseLease::take(&config.db_path)?;
        if let Some(lease) = &database_lease {
            config.db_path = lease.database.clone();
        }
        Ok(Self {
            hub: None,
            chores: None,
            engine: Some(EmbeddedDaemon::start_with_options(config, engine_options)?),
            database_lease,
        })
    }
    pub async fn initialize(&mut self, mut options: Options) -> Result<()> {
        anyhow::ensure!(self.hub.is_none(), "backend is already initialized");
        let started = std::time::Instant::now();
        let stage = |name: &str| {
            tracing::info!(
                stage = name,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "backend startup"
            )
        };
        let engine = self.engine.as_mut().expect("engine owner present");
        engine.ready().await?;
        stage("engine");
        // Launches clean the file their own child reads, unless told not to.
        let clean = options.claude_hook_settings.clone();
        claudemon::daemon::init::set_clean_at_launch(clean.is_some());
        if let Some(path) = clean {
            clean_claude_settings(path, options.config_dir.clone(), options.home_dir.clone());
        }
        options.engine = Some(engine.client());
        let chores_engine = engine.client();
        let (chores_config, chores_home) = (options.config_dir.clone(), options.home_dir.clone());
        let wait_for_facade = options.mcp_listen.is_some();
        self.hub = Some(Hub::start(options)?);
        let hub = self.hub.as_ref().unwrap();
        hub.ready().await?;
        stage("hub");
        if wait_for_facade {
            let handle = self.hub.as_ref().unwrap().handle();
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                loop {
                    if handle.health().await?["mcpReady"] == true {
                        return anyhow::Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("owned MCP facade catalog readiness timed out"))??;
            stage("facade");
        }
        // Readiness is the starting line: keep-warm checks now, and the first
        // artifact cleanup pass runs a minute from here.
        self.chores = Some(crate::services::topology::host_chores::HostChores::start(
            chores_engine,
            chores_config.as_deref(),
            chores_home,
        ));
        Ok(())
    }
    pub fn handle(&self) -> Handle {
        self.hub.as_ref().expect("backend is running").handle()
    }
    /// Actual bound engine endpoints after readiness; no listener is inferred
    /// from configured ports or exposed as a caller-controlled capability.
    pub fn engine_endpoints(&self) -> Option<claudemon::daemon::embedded::ReadyInfo> {
        let status = self.engine.as_ref()?.client().status().borrow().clone();
        match status {
            claudemon::daemon::embedded::Status::Ready(ready) => Some(ready),
            _ => None,
        }
    }
    #[cfg(all(test, unix))]
    pub(crate) fn engine_client(&self) -> claudemon::daemon::embedded::EmbeddedClient {
        self.engine.as_ref().expect("engine owner present").client()
    }
    #[cfg(all(test, unix))]
    pub(crate) fn chores_started(&self) -> bool {
        self.chores
            .as_ref()
            .is_some_and(crate::services::topology::host_chores::HostChores::started)
    }
    pub async fn shutdown(mut self) -> Result<()> {
        // Chores stop first: they call into the engine and hold worktree
        // maintenance leases that must be released before the process exits.
        if let Some(chores) = self.chores.take() {
            chores.shutdown().await;
        }
        let hub_result = if let Some(hub) = self.hub.take() {
            match tokio::task::spawn_blocking(move || hub.shutdown()).await {
                Ok(result) => result,
                Err(error) => Err(error.into()),
            }
        } else {
            Ok(())
        };
        let engine_result = if let Some(engine) = self.engine.take() {
            engine.shutdown().await
        } else {
            Ok(())
        };
        if hub_result.is_ok() && engine_result.is_ok() {
            drop(self.database_lease.take());
        }
        // Drop deliberately retains the OS lock on an error/cancelled join.
        hub_result?;
        engine_result
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        // Admission must close before stopping the engine. GUI quit should use
        // explicit shutdown to await the daemon's PTY reaper as well.
        drop(self.chores.take());
        drop(self.hub.take());
        if let Some(engine) = self.engine.as_mut() {
            engine.request_shutdown();
        }
        if let Some(lease) = self.database_lease.take() {
            // A requested shutdown is not evidence that late engine/host work
            // finished. The OS releases this reservation when the process exits.
            std::mem::forget(lease);
        }
    }
}

/// Clean up after `error` with `shutdown`, but leave the agents running:
/// nobody asked for them to stop, and the next start finds them again.
pub async fn failed(
    error: anyhow::Error,
    shutdown: impl Future<Output = Result<()>>,
) -> anyhow::Error {
    claudemon::agent_shim::set_detach_on_shutdown(true);
    match shutdown.await {
        Ok(()) => error,
        Err(cleanup) => error.context(format!("backend cleanup also failed: {cleanup:#}")),
    }
}

/// Claudemon deliberately permits only one embedded engine per process.
#[cfg(test)]
pub(crate) static ENGINE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod failure_tests {
    use claudemon::agent_shim;
    #[tokio::test]
    async fn a_start_that_fails_leaves_the_agents_running() {
        let _engine = super::ENGINE_TEST_LOCK.lock().await;
        assert!(!agent_shim::detaching());
        let error = super::failed(anyhow::anyhow!("not ready"), async {
            assert!(agent_shim::detaching());
            anyhow::bail!("and stuck")
        });
        let error = error.await;
        agent_shim::set_detach_on_shutdown(false);
        assert_eq!(
            format!("{error:#}"),
            "backend cleanup also failed: and stuck: not ready"
        );
    }
}
#[cfg(test)]
mod usage_tests {
    use super::usage_poll_setting;
    #[test]
    fn idle_usage_polling_honors_config_without_overriding_explicit_environment() {
        for (raw, expected) in [
            ("usage:\n  pollOnBoot: false\n", Some(false)),
            ("usage:\n  pollOnBoot: true\n", Some(true)),
            ("", None),
            ("{", None),
            ("usage: false", None),
            ("usage:\n  pollOnBoot: 'false'\n", None),
            ("usage: {}", None),
        ] {
            assert_eq!(usage_poll_setting(raw, false), expected);
            assert_eq!(usage_poll_setting(raw, true), None);
        }
    }
}
