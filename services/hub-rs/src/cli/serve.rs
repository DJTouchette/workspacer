use super::{CommandLine, ServeArgs, print_json};
use crate::backend::failed;
use anyhow::{Result, bail};
use serde_json::json;
use std::{
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
#[derive(Debug)]
pub struct ServePlan {
    pub hub_only: bool,
    pub config: PathBuf,
    pub home: PathBuf,
    pub database: PathBuf,
    pub usage_poll_on_boot: Option<bool>,
    pub listen: SocketAddr,
    pub api_port: u16,
    pub hook_port: u16,
    pub mcp: Option<SocketAddr>,
    /// Certificate and key files when the hub serves HTTPS/WSS.
    pub tls: Option<(PathBuf, PathBuf)>,
}
/// Where a hub may listen without TLS: this machine only, or a tailnet
/// address (WireGuard already encrypts tailnet traffic end to end).
pub fn plain_listen_allowed(host: IpAddr) -> bool {
    if host.is_loopback() {
        return true;
    }
    match host {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // Shared address space (CGNAT, RFC 6598), 100.64.0.0/10, which
            // includes every Tailscale address. Not only Tailscale uses it.
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => plain_listen_allowed(IpAddr::V4(v4)),
            // Tailscale's ULA prefix, fd7a:115c:a1e0::/48.
            None => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        },
    }
}
/// The TLS files: both flags, else both `remote.tlsCert`/`remote.tlsKey`
/// config keys, else none. One without the other is a mistake, not plain HTTP.
fn tls_files(serve: &ServeArgs, config: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    if let (Some(cert), Some(key)) = (&serve.tls_cert, &serve.tls_key) {
        return Ok(Some((cert.clone(), key.clone())));
    }
    let raw = std::fs::read_to_string(config.join("config.yaml")).unwrap_or_default();
    let value: serde_yaml::Value = serde_yaml::from_str(&raw).unwrap_or_default();
    let key = |name: &str| {
        value
            .get("remote")
            .and_then(|remote| remote.get(name))
            .and_then(serde_yaml::Value::as_str)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    match (key("tlsCert"), key("tlsKey")) {
        (Some(cert), Some(key)) => Ok(Some((cert, key))),
        (None, None) => Ok(None),
        _ => bail!("config remote.tlsCert and remote.tlsKey must be set together"),
    }
}
pub fn plan_serve(args: &CommandLine, serve: &ServeArgs) -> Result<ServePlan> {
    if !serve.hub_only
        && (serve.claudemon_api_port != 7891 || serve.claudemon_hook_port != 7890)
        && serve
            .claudemon_db_path
            .as_ref()
            .is_none_or(|path| path.as_os_str().is_empty())
    {
        bail!(
            "alternate claudemon ports require explicit --claudemon-db-path; refusing accidental shared database"
        )
    }
    if !serve.hub_only && (serve.claudemon_api_port == 0 || serve.claudemon_hook_port == 0) {
        bail!(
            "launcher claudemon ports must be nonzero so hook configuration names a stable endpoint"
        )
    }
    let host: IpAddr = if args.host.is_empty() {
        "0.0.0.0".parse()?
    } else if args.host == "localhost" {
        "127.0.0.1".parse()?
    } else {
        args.host.trim_matches(['[', ']']).parse()?
    };
    anyhow::ensure!(
        !serve.hub_only || serve.upstream.is_none(),
        "hub-only and upstream worker modes are separate roles"
    );
    anyhow::ensure!(
        serve.upstream.is_none()
            || serve.provider_scope != crate::provider_relay::Scope::Full
            || !serve.no_mcp,
        "full upstream workers require the local MCP facade"
    );
    anyhow::ensure!(
        serve.upstream.is_none()
            || (serve.jobs_file.is_none()
                && serve.peers_file.is_none()
                && serve.plugins_dir.is_none()
                && serve.examples_dir.is_none()
                && serve.nodes_file.is_none()
                && serve.push_dir.is_none()),
        "upstream worker mode uses central jobs, peers, plugins, nodes and push; configure those on the hub"
    );
    let config = args.directory()?;
    let tls = tls_files(serve, &config)?;
    if tls.is_none() && !serve.allow_insecure_remote && !plain_listen_allowed(host) {
        bail!(
            "refusing to serve plain HTTP on {host}: pairing credentials and session cookies would cross the network unencrypted. \
             Bind 127.0.0.1 and front it with `tailscale serve` (HTTPS), pass --tls-cert and --tls-key, \
             or pass --allow-insecure-remote if a TLS-terminating proxy sits in front of this port"
        )
    }
    let home = match &serve.home_dir {
        Some(home) => home.clone(),
        None if serve.hub_only => super::identity::home_directory().unwrap_or_default(),
        None => super::identity::home_directory()?,
    };
    let usage_poll_on_boot = super::usage::configured(&config);
    Ok(ServePlan {
        usage_poll_on_boot,
        hub_only: serve.hub_only,
        config,
        database: if serve.hub_only {
            serve.claudemon_db_path.clone().unwrap_or_default()
        } else {
            database(serve.claudemon_db_path.as_deref(), &home)?
        },
        home,
        listen: SocketAddr::new(host, args.hub_port),
        api_port: serve.claudemon_api_port,
        hook_port: serve.claudemon_hook_port,
        mcp: (!serve.no_mcp).then(|| SocketAddr::from(([127, 0, 0, 1], serve.mcp_port))),
        tls,
    })
}
/// The engine's database, where `serve` was given none in `explicit`.
pub(super) fn database(explicit: Option<&Path>, home: &Path) -> Result<PathBuf> {
    let xdg = std::env::var_os("XDG_DATA_HOME");
    super::launcher_paths::database(explicit, xdg.as_deref(), || {
        home.join(".claudemon/state.db")
    })
}
fn push_directory(selected: &Path, explicit: Option<&Path>) -> PathBuf {
    if let Some(explicit) = explicit {
        return explicit.to_path_buf();
    }
    if let Ok(standard) = super::identity::config_directory()
        && let Some(historical) =
            crate::services::platform::state_paths::historical_directory(selected, &standard)
    {
        return historical;
    }
    selected.to_path_buf()
}
fn discover_examples() -> Option<PathBuf> {
    if let Ok(executable) = std::env::current_exe().and_then(|path| path.canonicalize())
        && let Some(parent) = executable.parent()
    {
        let path = parent.join("examples");
        if path.is_dir() {
            return Some(path);
        }
    }
    let path = PathBuf::from("/usr/local/share/workspacer/examples");
    path.is_dir().then_some(path)
}
fn preflight(plan: &ServePlan) -> Result<()> {
    let mut addresses = vec![plan.listen];
    if !plan.hub_only {
        addresses.extend([
            SocketAddr::from(([127, 0, 0, 1], plan.api_port)),
            SocketAddr::from(([127, 0, 0, 1], plan.hook_port)),
        ]);
    }
    addresses.extend(plan.mcp);
    let mut listeners = vec![];
    for address in addresses {
        listeners.push(std::net::TcpListener::bind(address).map_err(|error| {
            anyhow::anyhow!("cannot bind {address}: {error}; refusing to kill an existing service")
        })?);
    }
    Ok(())
}
enum Owner {
    Hub(Option<crate::Hub>),
    Backend(crate::backend::Backend),
}
impl Owner {
    async fn initialize(&mut self, options: crate::Options) -> Result<()> {
        match self {
            Self::Hub(hub) => {
                *hub = Some(crate::Hub::start(options)?);
                hub.as_ref().unwrap().ready().await?;
                Ok(())
            }
            Self::Backend(backend) => backend.initialize(options).await,
        }
    }
    fn handle(&self) -> crate::Handle {
        match self {
            Self::Hub(hub) => hub.as_ref().unwrap().handle(),
            Self::Backend(backend) => backend.handle(),
        }
    }
    async fn shutdown(self) -> Result<()> {
        match self {
            Self::Hub(Some(hub)) => tokio::task::spawn_blocking(move || hub.shutdown()).await?,
            Self::Hub(None) => Ok(()),
            Self::Backend(backend) => backend.shutdown().await,
        }
    }
}
/// Longer than the engine waits for the agents it finds running, shorter than
/// `background` waits for this.
const START_LIMIT: Duration = Duration::from_secs(45);
/// Why the backend was not ready in time: with a relay, what it is missing.
fn not_ready(relay: Option<&crate::provider_relay::Problem>) -> anyhow::Error {
    match relay.and_then(crate::provider_relay::Problem::get) {
        Some(problem) => anyhow::anyhow!("the relay could not start: {problem}"),
        None => anyhow::anyhow!("backend readiness timed out"),
    }
}
fn secret_file(path: &Path) -> Result<String> {
    let metadata = std::fs::metadata(path)
        .map_err(|_| anyhow::anyhow!("upstream credential file is unreadable"))?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 64 * 1024,
        "upstream credential file is invalid"
    );
    let token = std::fs::read_to_string(path)
        .map_err(|_| anyhow::anyhow!("upstream credential file is unreadable"))?
        .trim()
        .into();
    Ok(token)
}
fn relay_config(serve: &ServeArgs) -> Result<Option<crate::provider_relay::Config>> {
    let Some(url) = &serve.upstream else {
        return Ok(None);
    };
    let token = match &serve.upstream_token_file {
        Some(path) => secret_file(path)?,
        None => std::env::var("HUB_TOKEN").unwrap_or_default(),
    };
    let caller_token = match &serve.upstream_caller_token_file {
        Some(path) => Some(secret_file(path)?),
        None => std::env::var("WKS_MCP_HUB_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
    };
    let config = crate::provider_relay::Config {
        url: url.clone(),
        token,
        scope: serve.provider_scope,
        node_id: if serve.node_id.is_empty() {
            std::env::var("WKS_NODE_ID")
                .unwrap_or_default()
                .trim()
                .into()
        } else {
            serve.node_id.clone()
        },
        caller_token,
        problem: Default::default(),
        last_exit_file: crate::provider_relay::last_exit_path(
            std::env::var_os("WKS_LAST_EXIT_FILE"),
            std::env::var_os("WKS_DATA"),
        ),
    };
    config.validate()?;
    Ok(Some(config))
}
pub(super) async fn run(
    args: &CommandLine,
    serve: &ServeArgs,
    dev: Option<(PathBuf, bool, Duration)>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    // Validate development inputs before minting identity, registering hooks or
    // starting the backend; an invalid source tree must have no such side effects.
    let dev = dev
        .map(|(source, build, poll)| -> Result<_> {
            let source = source.canonicalize()?;
            crate::plugins::manifest::Manifest::load(&source.join("plugin.json"))?;
            Ok((source, build, poll))
        })
        .transpose()?;
    let plan = plan_serve(args, serve)?;
    // A bad certificate or key fails here, before any side effect.
    let tls = plan
        .tls
        .as_ref()
        .map(|(cert, key)| crate::server::tls::load(cert, key))
        .transpose()?;
    // Before this start writes its identity, locks or stores into it.
    let config_before = if serve.new_install {
        crate::state_loss::Snapshot::empty(&plan.config)
    } else {
        crate::state_loss::Snapshot::take(&plan.config)
    };
    preflight(&plan)?;
    if let Some(notice) = super::webapp_dir_notice(
        serve.webapp_dir.as_deref(),
        std::env::var_os("WORKSPACER_WEBAPP_DIR"),
    ) {
        writeln!(err, "{notice}")?;
    }
    let mut shutdown_signal = Box::pin(signal());
    let mut parent_signal = Box::pin(super::parent::gone());
    let relay = relay_config(serve)?;
    let relay_problem = relay.as_ref().map(|relay| relay.problem.clone());
    let supplied = if relay.is_some() {
        args.token.clone().unwrap_or_default()
    } else {
        args.credential()?
    };
    let token = if supplied.is_empty() {
        super::load_or_create_host_token_after(
            &plan.config,
            super::identity::allow_new_token(serve.allow_new_token),
            &config_before,
        )?
    } else {
        supplied
    };
    let temporary = if dev.is_some() {
        Some(
            tempfile::Builder::new()
                .prefix("wks-plugin-dev-")
                .tempdir()?,
        )
    } else {
        None
    };
    let mut options = crate::Options::default();
    options.mcp_static_token = match &serve.mcp_token {
        Some(token) => Some(token.clone()),
        None => std::env::var_os("WKS_MCP_TOKEN")
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("WKS_MCP_TOKEN must contain valid text"))
            })
            .transpose()?,
    };
    options.mcp_untokened =
        untokened_override(serve.untokened, std::env::var_os("WKS_MCP_UNTOKENED"))?;
    options.network_admin_socket = std::env::var_os("WKS_NETWORK_ADMIN_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    options.network_admin_token_file = std::env::var_os("WKS_NETWORK_ADMIN_TOKEN_FILE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    options.uploads_to_worker = serve.uploads_to_worker
        || std::env::var("WKS_UPLOAD_PROVIDER").is_ok_and(|value| value == "worker");
    options.machine_power_provider = None;
    // Sleep-on-idle needs an engine to pause; a relay worker or a bare
    // control plane has none of its own.
    options.server_mode = if relay.is_some() || serve.hub_only {
        None
    } else {
        crate::services::topology::idle_host::Config::server_mode(serve.server_mode)?
    };
    options.control_plane_only = serve.hub_only;
    options.provider_relay = relay;
    options.nodes_file = serve.nodes_file.clone();
    options.nodes_keep_failed_wakes_running = serve.nodes_keep_failed_wakes_running;
    options.listen = Some(plan.listen);
    options.tls = tls.clone();
    // The operator said a TLS proxy fronts this plain-HTTP port: count
    // pairing attempts by the client address that proxy forwards.
    options.behind_proxy = tls.is_none() && serve.allow_insecure_remote;
    options.mcp_listen = plan.mcp;
    options.token = token.clone();
    options.config_dir = Some(plan.config.clone());
    options.config_dir_before_start = Some(config_before);
    options.scoped_tokens = Some(args.tokens_path()?);
    let hub_state = serve.data_dir.clone().unwrap_or_else(|| {
        super::config_directory()
            .ok()
            .and_then(|standard| {
                crate::services::platform::state_paths::historical_directory(
                    &plan.config,
                    &standard,
                )
            })
            .unwrap_or_else(|| plan.config.clone())
    });
    options.data_dir = Some(hub_state.clone());
    options.home_dir = (!plan.home.as_os_str().is_empty()).then(|| plan.home.clone());
    options.jobs_file = Some(
        serve
            .jobs_file
            .clone()
            .unwrap_or(hub_state.join("jobs.json")),
    )
    .filter(|path| !path.as_os_str().is_empty());
    if serve.no_jobs {
        options.jobs_file = None;
    }
    options.peers_file = Some(
        serve
            .peers_file
            .clone()
            .unwrap_or(plan.config.join("peers.json")),
    )
    .filter(|path| !path.as_os_str().is_empty());
    options.plugin_origin = match &serve.plugin_origin {
        Some(origin) => origin.clone(),
        None => std::env::var_os("WORKSPACER_PLUGIN_ORIGIN")
            .map(|value| {
                value.into_string().map_err(|_| {
                    anyhow::anyhow!("WORKSPACER_PLUGIN_ORIGIN must contain valid text")
                })
            })
            .transpose()?
            .unwrap_or_default(),
    };
    options.trusted_hosts = if serve.trusted_host.is_empty() {
        std::env::var("HUB_TRUSTED_HOSTS")
            .ok()
            .into_iter()
            .flat_map(|hosts| hosts.split(',').map(str::to_string).collect::<Vec<_>>())
            .collect()
    } else {
        serve.trusted_host.clone()
    };
    options.push_dir = Some(push_directory(&plan.config, serve.push_dir.as_deref()));
    options.plugin_examples_dir = match &serve.examples_dir {
        Some(path) => (!path.as_os_str().is_empty()).then(|| path.clone()),
        None => discover_examples(),
    };
    options.plugins_stream_logs = dev.is_some();
    options.sidecar_node = serve
        .sidecar_node
        .clone()
        .or_else(|| std::env::var("WORKSPACER_SIDECAR_NODE").ok())
        .filter(|s| !s.is_empty());
    options.plugins_dir = temporary
        .as_ref()
        .map(|dir| dir.path().to_path_buf())
        .or_else(|| {
            Some(
                serve
                    .plugins_dir
                    .clone()
                    .unwrap_or(plan.config.join("plugins")),
            )
        })
        .filter(|p| !p.as_os_str().is_empty());
    if serve.upstream.is_some() {
        options.jobs_file = None;
        options.plugins_dir = None;
        options.plugin_examples_dir = None;
        options.push_dir = Some(PathBuf::new());
        options.nodes_file = Some(PathBuf::new());
        options.peers_file = None;
    }
    if let Some(directory) = &options.plugins_dir
        && let Err(error) = std::fs::create_dir_all(directory)
    {
        writeln!(
            err,
            "cannot create plugins directory {}: {error}; continuing without plugins",
            directory.display()
        )?;
        options.plugins_dir = None;
    }
    if dev.is_some() {
        options.plugin_examples_dir = None;
    }
    // The backend cleans this file and every configured Claude profile's.
    if !serve.hub_only && !serve.no_claudemon_init {
        options.claude_hook_settings = Some(plan.home.join(".claude/settings.json"));
    }
    let engine_options = claudemon::daemon::embedded::Options {
        usage_poll_on_boot: plan.usage_poll_on_boot,
    };
    let mut backend = if serve.hub_only {
        if let Some(store) = &serve.claudemon_db_path {
            claudemon::session::images::keep_uploads_beside(store);
        }
        Owner::Hub(None)
    } else {
        Owner::Backend(crate::backend::Backend::prepare(
            claudemon::daemon::ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: plan.hook_port,
                api_port: plan.api_port,
                db_path: plan.database.clone(),
            },
            engine_options,
        )?)
    };
    let initialized = tokio::select! {
        result=tokio::time::timeout(START_LIMIT,backend.initialize(options))=>result.map_err(|_|not_ready(relay_problem.as_ref())).and_then(|result|result),
        result=&mut shutdown_signal=>{let cleanup=backend.shutdown().await;return result.and(cleanup).map(|_|0)},
        result=&mut parent_signal=>{let cleanup=backend.shutdown().await;return result.and(cleanup).map(|_|0)},
    };
    if let Err(error) = initialized {
        return Err(failed(error, backend.shutdown()).await);
    }
    let handle = backend.handle();
    let snapshot = handle.status().borrow().clone();
    let (address, mcp) = match snapshot {
        crate::Status::Ready {
            address: Some(address),
            mcp_address,
        } => (address, mcp_address),
        _ => {
            let error = anyhow::anyhow!("backend has no ready listener");
            return Err(failed(error, backend.shutdown()).await);
        }
    };
    let local_address = crate::net_address::dial_addr(address);
    let interfaces = crate::net_address::local_ipv4s();
    let advertised = crate::net_address::advertise_addr(address, &interfaces);
    let advertised_mcp =
        mcp.map(|address| crate::net_address::advertise_addr(address, &interfaces));
    let expected_mcp_hub = serve
        .upstream
        .as_ref()
        .filter(|_| serve.provider_scope == crate::provider_relay::Scope::Full)
        .cloned()
        .unwrap_or_else(|| format!("ws://{local_address}/bus"));
    let mut presence = None;
    let result:Result<()>=async {
    if let Some(mcp)=mcp {tokio::select!{result=wait_mcp(mcp,&expected_mcp_hub)=>result?,result=&mut shutdown_signal=>return result,result=&mut parent_signal=>return result}}
    if serve.background_child {
        presence = Some(super::background::Presence::announce(&plan.config, format!("ws://{local_address}/bus"))?);
    }
    if let Some((source,_,_))=&dev {reload(&format!("http://{local_address}"),&token,source).await?;}
    // Operator pairing codes for the printed links: the host token itself
    // never goes in a URL. Not minted when nothing is printed.
    let pairing = if serve.quiet || token.is_empty() {
        None
    } else {
        let mint = || -> Result<super::presentation::BannerPairing> {
            let tokens = args.tokens_path()?;
            let (mobile, expires) = crate::pairing::mint(&tokens, crate::auth::Scope::Operator)?;
            let (remote, _) = crate::pairing::mint(&tokens, crate::auth::Scope::Operator)?;
            Ok(super::presentation::BannerPairing { mobile, remote, expires })
        };
        match mint() {
            Ok(pairing) => Some(pairing),
            Err(error) => {
                writeln!(err, "workspacer: could not create pairing links: {error:#}")?;
                None
            }
        }
    };
    let banner = super::presentation::banner(&plan,advertised,advertised_mcp,&token,serve.upstream.is_some(),tls.as_ref().map(|identity|identity.fingerprint.as_str()),pairing.as_ref());
    if !serve.quiet {
        if args.json { print_json(out,&banner)?; }
        else { super::presentation::print_banner(&banner,out)?; }
    }
    let mut status = handle.status();
    let ended = async {
        loop {
            match status.borrow_and_update().clone() {
                crate::Status::Failed(error) => bail!("backend failed: {error}"),
                crate::Status::Stopped => bail!("backend stopped unexpectedly"),
                _ => {}
            }
            status.changed().await?;
        }
    };
    let watch = async {
        if let Some((source, build, poll)) = dev {
            watch_plugin(
                &source,
                build,
                poll,
                &format!("http://{local_address}"),
                &token,
                err,
                serve.sidecar_node.clone().or_else(|| std::env::var("WORKSPACER_SIDECAR_NODE").ok()),
            )
            .await
        } else {
            std::future::pending::<Result<()>>().await
        }
    };
    let asked = async {
        match &presence {
            Some(presence) => presence.asked_to_stop().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {result=&mut shutdown_signal=>result,result=&mut parent_signal=>result,result=ended=>result,result=watch=>result,_=asked=>Ok(())}
    }.await;
    let cleanup = async {
        match result {
            Ok(()) => backend.shutdown().await,
            Err(error) => Err(failed(error, backend.shutdown()).await),
        }
    };
    let result = tokio::select! {result=cleanup=>result,_=signal()=>std::process::exit(130)};
    // Only now is the hub gone: `shutdown` waits for this.
    drop(presence);
    drop(temporary);
    result?;
    Ok(0)
}
pub(super) async fn signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {result=tokio::signal::ctrl_c()=>result?,_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}
async fn build_dev(source: &Path, runtime: Option<String>) -> Result<()> {
    let source = source.to_path_buf();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _guard = CancelBuild(cancel.clone());
    tokio::task::spawn_blocking(move || {
        crate::plugins::install::build_in_place_with_runtime(&source, &cancel, runtime.as_deref())
    })
    .await?
}
struct CancelBuild(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for CancelBuild {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}
async fn reload(base: &str, token: &str, source: &Path) -> Result<()> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?
        .post(format!("{base}/plugins/reload"))
        .bearer_auth(token)
        .json(&json!({"dir":source.canonicalize()?}))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}
async fn wait_mcp(address: SocketAddr, expected_hub: &str) -> Result<()> {
    let listen = address;
    let address = crate::net_address::dial_addr(address);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(response) = client.get(format!("http://{address}/health")).send().await
                && response.status() == reqwest::StatusCode::OK
                && let Ok(value) = response.json::<serde_json::Value>().await
                && super::presentation::mcp_ready(&value, listen, expected_hub)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("MCP initial plugin catalog readiness timed out"))?;
    Ok(())
}
async fn watch_plugin(
    source: &Path,
    build: bool,
    poll: Duration,
    base: &str,
    token: &str,
    err: &mut dyn Write,
    runtime: Option<String>,
) -> Result<()> {
    struct BusOwner(Option<crate::client::Client>);
    impl Drop for BusOwner {
        fn drop(&mut self) {
            if let Some(bus) = &self.0 {
                bus.close()
            }
        }
    }
    let bus = crate::client::Client::connect_remote(
        &format!("{}/bus", base.replacen("http", "ws", 1)),
        token,
    )
    .await;
    let mut problem = None;
    let mut bus = BusOwner(match bus {
        Ok(client) => Some(client),
        Err(error) => {
            problem = Some(format!("{error:#}"));
            None
        }
    });
    if let Some(client) = &bus.0
        && let Err(error) = client
            .topics(
                ["plugin.*".to_owned(), "sidecar.*".to_owned()]
                    .into_iter()
                    .collect(),
            )
            .await
    {
        problem = Some(format!("{error:#}"));
        client.close();
        bus.0 = None;
    }
    if let Some(problem) = problem {
        super::dev_watch::stream_unavailable(err, &problem)?;
    }
    let mut events = bus.0.as_ref().map(|client| client.events());
    let mut changes = super::dev_watch::Debounce::new(super::dev_watch::stamp(source)?);
    writeln!(err, "[plugin-dev] watching {}", source.display())?;
    let mut interval = tokio::time::interval(if poll.is_zero() {
        Duration::from_millis(400)
    } else {
        poll
    });
    loop {
        tokio::select! {
            event=async {match &mut events {Some(events)=>events.recv().await,None=>std::future::pending().await}}=>match event {
                Ok(event)=>{
                    let data=event.data.unwrap_or_default();
                    if event.topic=="plugin.log" {
                        writeln!(err,"[{}{}] {}",data["name"].as_str().unwrap_or("plugin"),if data["stream"]=="stderr"{" err"}else{""},data["line"].as_str().unwrap_or(""))?;
                    }else{writeln!(err,"[plugin-dev] bus {} (from {}): {}",event.topic,event.source,data)?;}
                },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{},
                Err(_)=>{events=None;if let Some(client)=bus.0.take(){client.close();}writeln!(err,"plugin lifecycle stream closed; continuing file watch")?;},
            },
            _=interval.tick()=>{
                if !changes.observe(super::dev_watch::stamp(source)?){continue}
                if build&& let Err(error)=build_dev(source,runtime.clone()).await{writeln!(err,"plugin build failed; keeping current sidecar: {error:#}")?;continue}
                let reloaded=reload(base,token,source).await;
                // Before the report: an edit made after it is a new change.
                changes.reset(super::dev_watch::stamp(source)?);
                if let Err(error)=reloaded{writeln!(err,"plugin reload failed: {error:#}")?;}else{writeln!(err,"reloaded {}",source.display())?;}
            }
        }
    }
}

fn untokened_override(
    flag: Option<crate::mcp::UntokenedAccess>,
    environment: Option<std::ffi::OsString>,
) -> Result<Option<crate::mcp::UntokenedAccess>> {
    if flag.is_some() {
        return Ok(flag);
    }
    let Some(value) = environment.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| anyhow::anyhow!("WKS_MCP_UNTOKENED must be deny, view, or operator"))?;
    Ok(Some(value.parse()?))
}
#[cfg(test)]
mod access_tests {
    #[test]
    fn untokened_override_is_explicit_and_invalid_environment_refuses() {
        use crate::mcp::UntokenedAccess::{Deny, View};
        assert_eq!(super::untokened_override(None, None).unwrap(), None);
        assert_eq!(
            super::untokened_override(None, Some("".into())).unwrap(),
            None
        );
        assert_eq!(
            super::untokened_override(None, Some("view".into())).unwrap(),
            Some(View)
        );
        assert_eq!(
            super::untokened_override(Some(Deny), Some("operator".into())).unwrap(),
            Some(Deny)
        );
        assert!(super::untokened_override(None, Some("yes".into())).is_err());
    }
}
