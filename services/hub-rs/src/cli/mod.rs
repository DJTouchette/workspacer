//! Standalone administration and the in-process Rust launcher.
mod admin;
mod agents;
mod background;
mod cleanup;
mod compat;
mod dev_watch;
mod had;
mod identity;
mod install;
mod launcher_paths;
mod mcp;
mod mcp_install;
mod parent;
mod presentation;
mod serve;
pub mod service;
mod target;
mod token_store;
mod transcript;
mod watch;
pub use serve::plain_listen_allowed;
mod usage;
use anyhow::Result;
use clap::builder::TypedValueParser;
use clap::{Args, Parser, Subcommand};
pub use identity::{
    config_directory, load_or_create_desktop_host_token_after, load_or_create_host_token,
    load_or_create_host_token_after,
};
pub use serve::{ServePlan, plan_serve};
use std::{io::Write, path::PathBuf};
#[derive(Parser, Debug)]
#[command(
    name = "workspacer",
    version = crate::version::current(),
    about = "Run coding agents, and the hub they live in, from the command line"
)]
pub struct CommandLine {
    /// Workspacer's config directory
    #[arg(long, global = true)]
    pub config_dir: Option<PathBuf>,
    /// The hub to use, by the address it is shared at (ws, wss, http or
    /// https)
    #[arg(long, global = true, value_name = "URL")]
    pub hub: Option<String>,
    /// The hub's host: where to listen (serve) or connect
    #[arg(long, global = true, default_value = "127.0.0.1")]
    pub host: String,
    /// The hub's port
    #[arg(long, global = true, default_value_t = 7895)]
    pub hub_port: u16,
    /// The hub's credential (default: HUB_TOKEN, else the config directory's)
    #[arg(long, global = true, allow_hyphen_values = true)]
    pub token: Option<String>,
    /// The scoped token store (default: tokens.json in the config directory)
    #[arg(long, global = true)]
    pub tokens_file: Option<PathBuf>,
    /// Print JSON
    #[arg(long,global=true,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,default_value_t=false,value_parser=compat::boolean)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Start an agent on a prompt. Prints its id and returns
    Run(Box<agents::RunArgs>),
    /// List agents
    Ps {
        /// Ended and archived ones too
        #[arg(short, long)]
        all: bool,
    },
    /// Print an agent's transcript
    Logs(agents::LogsArgs),
    /// Find what was said in any chat, earlier ones and linked machines' too
    Search(agents::SearchArgs),
    /// Send an agent a message
    Send(agents::SendArgs),
    /// Start a paused or ended agent again, with a message or none
    Resume(agents::ResumeArgs),
    /// Wait until agents finish or need you
    Wait(agents::WaitArgs),
    /// Approve what an agent is waiting to do
    Approve(agents::ApproveArgs),
    /// Deny what an agent is waiting to do
    Deny {
        /// Id, unique id prefix, or name
        agent: String,
        /// Told to the agent
        #[arg(value_name = "REASON")]
        reason: Vec<String>,
    },
    /// Answer an agent's question
    Answer {
        /// Id, unique id prefix, or name
        agent: String,
        /// One per question: an option's number, or text
        #[arg(required = true, value_name = "ANSWER")]
        answers: Vec<String>,
    },
    /// End agents
    Stop {
        /// Ids, unique id prefixes, or names
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        /// End only the current turn; the agent stays
        #[arg(long)]
        interrupt: bool,
    },
    /// Serve other agents as tools (MCP over stdio), to Claude Code or Codex
    Mcp {
        #[command(subcommand)]
        command: Option<McpCommand>,
    },
    /// Run the hub, in this terminal or with --detach in the background
    Serve(ServeArgs),
    /// Stop the background hub (serve --detach)
    Shutdown {
        /// Even while agents are working
        #[arg(long)]
        force: bool,
    },
    /// Show the background hub's agents in the desktop app
    LinkApp,
    /// Keep the desktop app's hub running when the app is closed
    Service {
        #[command(subcommand)]
        command: service::ServiceCommand,
    },
    /// Save the chats of earlier sessions from their transcripts. The hub does
    /// so by itself; this looks again now, also at what could not be read, and
    /// waits
    ImportChats {
        /// Only say how far it is
        #[arg(long)]
        status: bool,
    },
    /// Reclaim generated artifacts from stopped agent worktrees (dry run
    /// unless --apply); prints a JSON report.
    CleanupAgents(cleanup::CleanupArgs),
    /// Check whether the hub and the session engine answer
    Status {
        /// The session engine's port (default: what the hub says, else 7891)
        #[arg(long)]
        claudemon_api_port: Option<u16>,
    },
    /// Manage credentials for the hub
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Manage scheduled jobs
    Jobs {
        #[command(subcommand)]
        command: JobsCommand,
    },
    /// Ask whether every agent is at rest
    Fleet {
        #[command(subcommand)]
        command: FleetCommand,
    },
    /// Put this command on your PATH
    InstallCli {
        #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        dir: Option<PathBuf>,
    },
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Develop a plugin
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
}
#[derive(Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpCommand {
    /// Add it to your Claude Code and Codex
    Install,
    /// Take it out of them again
    Remove,
}
#[derive(Args, Debug)]
pub struct ServeArgs {
    /// Run in the background and return once ready; `shutdown` stops it
    #[arg(long)]
    pub detach: bool,
    /// Set by `--detach` on the process it starts.
    #[arg(long, hide = true)]
    pub background_child: bool,
    /// Set with it when the config directory held nothing before `--detach`
    /// wrote there.
    #[arg(long, hide = true)]
    pub new_install: bool,
    #[arg(long, conflicts_with = "upstream")]
    pub hub_only: bool,
    #[arg(long)]
    pub quiet: bool,
    #[arg(long)]
    pub upstream: Option<String>,
    #[arg(long, requires = "upstream")]
    pub upstream_token_file: Option<PathBuf>,
    #[arg(long, requires = "upstream")]
    pub upstream_caller_token_file: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "full")]
    pub provider_scope: crate::provider_relay::Scope,
    #[arg(long, default_value = "")]
    pub node_id: String,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub nodes_file: Option<PathBuf>,
    #[arg(long)]
    pub nodes_keep_failed_wakes_running: bool,
    #[arg(long, default_value_t = 7891)]
    pub claudemon_api_port: u16,
    #[arg(long, default_value_t = 7890)]
    pub claudemon_hook_port: u16,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub claudemon_db_path: Option<PathBuf>,
    #[arg(long, default_value_t = 7897)]
    pub mcp_port: u16,
    #[arg(long)]
    pub no_mcp: bool,
    #[arg(long, value_enum)]
    pub untokened: Option<crate::mcp::UntokenedAccess>,
    #[arg(long)]
    pub mcp_token: Option<String>,
    /// Leave the hooks earlier versions put in Claude's settings files (yours
    /// and each profile's) alone: they are removed neither at startup nor when
    /// an agent is launched. It turns off nothing else: normal sessions use no
    /// hooks, and a terminal-mode session gets its own for that launch only.
    #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,default_value_t=false,value_parser=compat::boolean)]
    pub no_claudemon_init: bool,
    #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,value_parser=compat::boolean)]
    pub allow_new_token: Option<bool>,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub plugins_dir: Option<PathBuf>,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub examples_dir: Option<PathBuf>,
    #[arg(long)]
    pub sidecar_node: Option<String>,
    #[arg(long)]
    pub plugin_origin: Option<String>,
    #[arg(long, value_delimiter = ',')]
    pub trusted_host: Vec<String>,
    /// Deprecated and ignored: the `/app` web client it served was removed.
    /// Accepted (empty too) so a launcher or Fly supervisor that still passes
    /// it keeps starting; see [`webapp_dir_notice`].
    #[arg(long,hide=true,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub webapp_dir: Option<PathBuf>,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub push_dir: Option<PathBuf>,
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    #[arg(long)]
    pub home_dir: Option<PathBuf>,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub jobs_file: Option<PathBuf>,
    #[arg(long)]
    pub no_jobs: bool,
    #[arg(long)]
    pub uploads_to_worker: bool,
    #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub peers_file: Option<PathBuf>,
    /// PEM certificate chain to serve the hub over HTTPS/WSS. Needs
    /// `--tls-key`; falls back to config `remote.tlsCert`.
    #[arg(long,requires="tls_key",value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub tls_cert: Option<PathBuf>,
    /// PEM private key for `--tls-cert`; falls back to config `remote.tlsKey`.
    #[arg(long,requires="tls_cert",value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    pub tls_key: Option<PathBuf>,
    /// Listen on a non-loopback, non-tailnet address without TLS. Only for a
    /// hub behind a TLS-terminating proxy; otherwise credentials cross the
    /// network in the clear.
    #[arg(long)]
    pub allow_insecure_remote: bool,
    /// Run unattended: quiesce and stop sending when idle so a sleep-on-idle
    /// platform can sleep, and pause quiet sessions aggressively. Also
    /// `WKS_SERVER_MODE=1`. Tunables: `server:` in config.yaml.
    #[arg(long)]
    pub server_mode: bool,
}
impl Default for ServeArgs {
    fn default() -> Self {
        Self {
            detach: false,
            background_child: false,
            new_install: false,
            hub_only: false,
            quiet: false,
            upstream: None,
            upstream_token_file: None,
            upstream_caller_token_file: None,
            provider_scope: crate::provider_relay::Scope::Full,
            node_id: String::new(),
            nodes_file: None,
            nodes_keep_failed_wakes_running: false,
            claudemon_api_port: 7891,
            claudemon_hook_port: 7890,
            claudemon_db_path: None,
            mcp_port: 7897,
            no_mcp: false,
            untokened: None,
            mcp_token: None,
            no_claudemon_init: false,
            allow_new_token: None,
            plugins_dir: None,
            examples_dir: None,
            sidecar_node: None,
            plugin_origin: None,
            trusted_host: Vec::new(),
            webapp_dir: None,
            push_dir: None,
            data_dir: None,
            home_dir: None,
            jobs_file: None,
            no_jobs: false,
            uploads_to_worker: false,
            peers_file: None,
            tls_cert: None,
            tls_key: None,
            allow_insecure_remote: false,
            server_mode: false,
        }
    }
}
/// The one warning for a launch that still names the removed `/app` web
/// client's directory (`--webapp-dir`, or a non-empty
/// `WORKSPACER_WEBAPP_DIR`); `None` when it names neither. The hub ignores
/// both, so an already-deployed launcher that passes them still starts.
pub fn webapp_dir_notice(
    flag: Option<&std::path::Path>,
    environment: Option<std::ffi::OsString>,
) -> Option<&'static str> {
    (flag.is_some() || environment.is_some_and(|value| !value.is_empty())).then_some(
        "warning: --webapp-dir and WORKSPACER_WEBAPP_DIR are ignored: the /app web client was removed (browsers use /remote, phones /m)",
    )
}
#[derive(Subcommand, Debug)]
pub enum TokenCommand {
    /// Initialize a local pairing identity; existing identities are preserved.
    InitHost {
        #[arg(long)]
        allow_new_token: bool,
    },
    Create {
        #[arg(long)]
        scope: String,
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long,hide=true,num_args=0..=1,default_missing_value="true",require_equals=true,value_parser=compat::boolean)]
        full_access: Option<bool>,
        /// With `--scope triage`: let it message agents that run without
        /// asking for permission, which is refused otherwise.
        #[arg(long)]
        drives_full_access: bool,
        /// With `--scope operator`: let the linked hub that holds it show and
        /// use the browsers of this machine's agents (see `token browsers`).
        #[arg(long)]
        browsers: bool,
        /// The hub this credential is for, by the name of this hub's own link
        /// to it (`peers.json`): see `token bind-peer`.
        #[arg(long)]
        peer: Option<String>,
        /// The peers file `--peer` names a link in (default: `peers.json`
        /// in the config directory).
        #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        peers_file: Option<PathBuf>,
    },
    List,
    /// Say which linked hub holds a credential this hub minted: the hub this
    /// hub reaches through the link named `peer` in `peers.json`. Messages
    /// that Peer's Lookout sends here can then be answered on that link.
    /// Without `peer`, the binding is removed.
    BindPeer {
        /// The credential: full token, token prefix, or id prefix (`token list`).
        #[arg(allow_hyphen_values = true)]
        reference: String,
        /// The name of this hub's link to the hub that holds it.
        peer: Option<String>,
        /// The peers file (default: `peers.json` in the config directory).
        #[arg(long,value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        peers_file: Option<PathBuf>,
    },
    /// Let the linked hub that holds a credential show and use the browsers of
    /// this machine's agents: watch, click, type, open pages. It sees what the
    /// pages show, but never your own browser here. Off unless given.
    Browsers {
        /// The credential: full token, token prefix, or id prefix (`token list`).
        #[arg(allow_hyphen_values = true)]
        reference: String,
        /// Take it away again.
        #[arg(long)]
        off: bool,
    },
    /// Mint a single-use pairing code (ten minutes) for a phone or browser.
    Pair {
        #[arg(long, default_value = "triage")]
        scope: String,
        /// With `--scope triage`: let the device message agents that run
        /// without asking for permission, which is refused otherwise.
        #[arg(long)]
        drives_full_access: bool,
        /// The hub's HTTPS address (for example the `tailscale serve` URL);
        /// with it, prints a ready-to-open `/m-next/#pair=` link.
        #[arg(long)]
        url: Option<String>,
    },
    /// Revoke by full token, token prefix, or id prefix (`token list`).
    Revoke {
        #[arg(allow_hyphen_values = true)]
        reference: String,
    },
    FacadeAuthority {
        #[arg(long)]
        label: String,
        #[arg(long,required=true,action=clap::ArgAction::Set,value_parser=compat::boolean)]
        enabled: bool,
    },
}
#[derive(Subcommand, Debug)]
pub enum JobsCommand {
    List,
    Add {
        #[arg(short = 'f', long)]
        file: PathBuf,
    },
    Show {
        id: String,
    },
    History {
        id: String,
    },
    Run {
        id: String,
    },
    Approve {
        id: String,
        #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,default_value_t=false,value_parser=compat::boolean)]
        disabled: bool,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    Remove {
        id: String,
    },
}
#[derive(Subcommand, Debug)]
pub enum FleetCommand {
    Quiescence {
        #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,default_value_t=false,value_parser=compat::boolean)]
        quiet: bool,
    },
    Idle {
        #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,default_value_t=false,value_parser=compat::boolean)]
        quiet: bool,
    },
}
#[derive(Subcommand, Debug)]
pub enum PluginCommand {
    Dev {
        directory: PathBuf,
        #[arg(long,default_value_t=true,action=clap::ArgAction::Set)]
        build: bool,
        #[arg(long, default_value_t = 400)]
        poll_ms: u64,
        #[arg(long, value_parser=dev_watch::duration, allow_hyphen_values=true, conflicts_with="poll_ms")]
        debounce: Option<std::time::Duration>,
        #[command(flatten)]
        serve: ServeArgs,
    },
}
impl CommandLine {
    pub fn try_parse_compatible_from<I, T>(args: I) -> std::result::Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString>,
    {
        Self::try_parse_from(compat::normalize(args)?)
    }
    pub fn parse_compatible() -> Self {
        Self::try_parse_compatible_from(std::env::args_os()).unwrap_or_else(|error| error.exit())
    }
    pub fn directory(&self) -> Result<PathBuf> {
        self.config_dir
            .clone()
            .map(Ok)
            .unwrap_or_else(config_directory)
    }
    pub fn tokens_path(&self) -> Result<PathBuf> {
        Ok(self.tokens_path_in(&self.directory()?))
    }
    fn tokens_path_in(&self, directory: &std::path::Path) -> PathBuf {
        self.tokens_file
            .clone()
            .unwrap_or_else(|| directory.join("tokens.json"))
    }
    pub fn credential(&self) -> Result<String> {
        if let Some(token) = self.token.as_ref().filter(|s| !s.is_empty()) {
            return Ok(token.clone());
        }
        if self.token.is_none()
            && let Ok(token) = std::env::var("HUB_TOKEN")
            && !token.is_empty()
        {
            return Ok(token);
        }
        match std::fs::read_to_string(self.directory()?.join("remote-token")) {
            Ok(token) => Ok(token.trim().into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn authority(&self, port: u16) -> String {
        if self.host.is_empty() {
            return format!("127.0.0.1:{port}");
        }
        if let Ok(ip) = self
            .host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
        {
            return crate::net_address::dial_addr(std::net::SocketAddr::new(ip, port)).to_string();
        }
        format!(
            "{}:{port}",
            if self.host.contains(':') && !self.host.starts_with('[') {
                format!("[{}]", self.host)
            } else {
                self.host.clone()
            }
        )
    }
}
/// What must happen before any thread runs.
pub fn before_start(args: &CommandLine) {
    #[cfg(unix)]
    if let Command::Service {
        command: service::ServiceCommand::Run { .. },
    } = &args.command
        && let Some(path) = claudemon::search_path::login_shell()
    {
        // A service manager's PATH lacks what the user's shell profile adds,
        // and with it `claude`, `codex` and `node`.
        // SAFETY: the caller has started no thread yet; the ones that read
        // the shell's answer do not touch the environment.
        unsafe { std::env::set_var("PATH", path) };
    }
    #[cfg(not(unix))]
    let _ = args;
}
pub async fn run(args: CommandLine) -> Result<i32> {
    match execute(&args, &mut std::io::stdout(), &mut std::io::stderr()).await {
        // `workspacer logs … | head`: the reader has what it wanted.
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
            }) =>
        {
            Ok(0)
        }
        result => result,
    }
}
/// An agent command's own failure: said once, with its exit code.
fn settle(result: Result<i32>, err: &mut dyn Write) -> Result<i32> {
    let error = match result {
        Ok(code) => return Ok(code),
        Err(error) => error,
    };
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
    {
        return Err(error);
    }
    writeln!(err, "workspacer: {error:#}")?;
    Ok(error
        .downcast_ref::<target::Stop>()
        .map_or(target::exit::FAILED, |stop| stop.code))
}
/// Starting, stopping and linking the machine's hub is the user's: an agent
/// told to "clean up" must not take down the hub that runs it.
fn refuse_in_session(args: &CommandLine) -> Result<()> {
    if target::current_session(args).is_some() {
        return Err(target::stop(
            target::exit::FAILED,
            "not available inside an agent's session: this hub is the user's to start and stop",
        ));
    }
    Ok(())
}
pub async fn execute(args: &CommandLine, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    match &args.command {
        Command::Run(run) => settle(agents::run(args, run, out, err).await, err),
        Command::Ps { all } => settle(agents::ps(args, *all, out).await, err),
        Command::Search(search) => settle(agents::search(args, search, out, err).await, err),
        Command::Logs(logs) => settle(agents::logs(args, logs, out, err).await, err),
        Command::Send(send) => settle(agents::send(args, send, out, err).await, err),
        Command::Wait(wait) => settle(agents::wait(args, wait, out, err).await, err),
        Command::Approve(approve) => settle(agents::approve(args, approve, out).await, err),
        Command::Deny { agent, reason } => {
            settle(agents::deny(args, agent, reason, out).await, err)
        }
        Command::Answer { agent, answers } => {
            settle(agents::answer(args, agent, answers, out).await, err)
        }
        Command::Resume(resume) => settle(agents::resume(args, resume, out, err).await, err),
        Command::Stop { agents, interrupt } => settle(
            agents::stop_all(args, agents, *interrupt, out, err).await,
            err,
        ),
        Command::Mcp { command: None } => settle(mcp::serve(args).await, err),
        Command::Mcp {
            command: Some(command),
        } => settle(mcp_install::run(args, *command, out, err).await, err),
        Command::Shutdown { force } => {
            let result = match refuse_in_session(args) {
                Ok(()) => background::shutdown(args, *force, out).await,
                Err(error) => Err(error),
            };
            settle(result, err)
        }
        Command::LinkApp => {
            let result = match refuse_in_session(args) {
                Ok(()) => background::link_app(args, out).await,
                Err(error) => Err(error),
            };
            settle(result, err)
        }
        Command::Service { command } => {
            let result = match refuse_in_session(args) {
                Ok(()) => service::command(args, command, out, err).await,
                Err(error) => Err(error),
            };
            settle(result, err)
        }
        Command::Serve(serve) if serve.detach && !serve.background_child => {
            let result = match refuse_in_session(args) {
                Ok(()) => background::run_detached(args, serve, out, err).await,
                Err(error) => Err(error),
            };
            settle(result, err)
        }
        Command::Serve(serve) => serve::run(args, serve, None, out, err).await,
        Command::Plugin {
            command:
                PluginCommand::Dev {
                    directory,
                    build,
                    poll_ms,
                    debounce,
                    serve,
                },
        } => {
            serve::run(
                args,
                serve,
                Some((
                    directory.clone(),
                    *build,
                    debounce.unwrap_or_else(|| std::time::Duration::from_millis(*poll_ms)),
                )),
                out,
                err,
            )
            .await
        }
        Command::CleanupAgents(cleanup) => match cleanup::run(
            args,
            cleanup,
            identity::home_directory().ok().as_deref(),
            out,
        )
        .await
        {
            Ok(code) => Ok(code),
            Err(error) => {
                writeln!(err, "workspacer cleanup-agents: {error:#}")?;
                Ok(error
                    .downcast_ref::<target::Stop>()
                    .map_or(target::exit::FAILED, |stop| stop.code))
            }
        },
        Command::Token { command } => {
            // The first identity is made where it is asked for.
            let directory = match command {
                TokenCommand::InitHost { .. } => args.directory()?,
                _ => token_store::locate(args, err).await?,
            };
            identity::token(args, &directory, command, out)
        }
        Command::Status { claudemon_api_port } => {
            admin::status(args, *claudemon_api_port, out).await
        }
        Command::ImportChats { status } => match admin::import_chats(args, *status, out).await {
            Err(error) if error.is::<target::Stop>() => settle(Err(error), err),
            result => result,
        },
        Command::Jobs { command } => match admin::jobs(args, command, out).await {
            Err(error) if error.is::<target::Stop>() => settle(Err(error), err),
            result => result,
        },
        Command::Fleet { command } => match admin::fleet(args, command, out).await {
            Ok(code) => Ok(code),
            Err(error) => {
                writeln!(err, "workspacer fleet: {error:#}")?;
                Ok(2)
            }
        },
        Command::InstallCli { dir } => install::run(dir.as_deref(), out),
        Command::Completions { shell } => {
            // Whole, then written: the generator panics on a closed pipe.
            let mut script = Vec::new();
            let mut command = <CommandLine as clap::CommandFactory>::command();
            clap_complete::generate(*shell, &mut command, "workspacer", &mut script);
            out.write_all(&script)?;
            Ok(0)
        }
    }
}
pub(super) fn print_json(out: &mut dyn Write, value: &serde_json::Value) -> Result<()> {
    // Written as one piece, so a closed pipe is an I/O error like any other.
    writeln!(out, "{value}")?;
    Ok(())
}
