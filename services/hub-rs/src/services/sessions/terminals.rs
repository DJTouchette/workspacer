//! Leased terminal byte forwarding over the bus. The embedded daemon owns every
//! shell/process; this service owns only subscriptions and visible-pane requests.
use crate::runtime::params::{lenient, parse};
use crate::{Caller, Handle, protocol::Event};
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, broadcast, watch};
use workspacer_kernel::{SessionId, methods};
mod runs;
pub use runs::RunCommand;
/// How long a viewer holds a terminal without renewing it.
pub(crate) const LEASE: Duration = Duration::from_secs(20);
/// How long a sign-in terminal may go without a viewer before the hub ends
/// it. A sign-in is for a person at a window: a client that crashed, lost the
/// hub or quit before its kill arrived must not leave the CLI running.
const SIGN_IN_GRACE: Duration = Duration::from_secs(45);
const FRAME: Duration = Duration::from_millis(16);
const FLUSH: usize = 64 * 1024;
struct Forwarder {
    leases: BTreeMap<u64, Instant>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}
/// `terminals.open { cwd?, command?, label?, parentSessionId? }`: optional
/// text fields (absent or `null` is empty; another type is refused).
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenTerminal {
    pub cwd: Value,
    pub command: Value,
    pub label: Value,
    pub parent_session_id: Value,
}
/// `terminals.create { shell?, cwd?, cols?, rows?, profileId? }`. With
/// `profileId` the terminal runs that profile's provider CLI to sign in
/// (`claude`, or `codex login`) under the profile's config root instead of
/// a login shell; `shell` must then be empty. With `setup` and `provider` it
/// runs that provider's official install command (`setup: "install"`) or the
/// default login's sign-in (`setup: "sign-in"`), both chosen here.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct CreateTerminal {
    pub shell: Value,
    pub cwd: Value,
    pub cols: Value,
    pub rows: Value,
    pub profile_id: Value,
    pub setup: Value,
    pub provider: Value,
}
/// What a profile sign-in terminal needs: the profile store and the config
/// that names the provider binaries. Absent on a hub without a config dir.
struct SignIn {
    profiles: crate::services::accounts::profiles::Profiles,
    config: Arc<crate::services::shell::config::Config>,
}
/// `{ sessionId }` for attach, keepalive and detach.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct TerminalTarget {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
}
/// `sessions.terminalInput { sessionId, bytesB64?, data? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct TerminalInput {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    pub bytes_b64: Value,
    pub data: Value,
}
/// `sessions.terminalResize { sessionId, cols, rows }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct TerminalResize {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    pub cols: Value,
    pub rows: Value,
}
pub struct Terminals {
    engine: EmbeddedClient,
    hub: Handle,
    home: PathBuf,
    forwarders: Mutex<BTreeMap<String, Forwarder>>,
    closing: AtomicBool,
    shells: std::sync::Mutex<BTreeSet<String>>,
    uncertain_shells: std::sync::Mutex<BTreeSet<String>>,
    sweep_stop: watch::Sender<bool>,
    sweeper: Mutex<Option<tokio::task::JoinHandle<()>>>,
    sign_in: std::sync::OnceLock<SignIn>,
    /// Sign-in terminals still running, and when each last had a viewer.
    sign_ins: std::sync::Mutex<BTreeMap<String, Instant>>,
    runs: runs::Runs,
}
/// The sign-in terminals to end: those no viewer has held for `grace`.
/// Watched ones are marked seen `now`.
fn unwatched_sign_ins(
    sign_ins: &mut BTreeMap<String, Instant>,
    watched: &BTreeSet<String>,
    now: Instant,
    grace: Duration,
) -> Vec<String> {
    let mut stale = Vec::new();
    sign_ins.retain(|id, seen| {
        if watched.contains(id) {
            *seen = now;
            true
        } else if now.saturating_duration_since(*seen) >= grace {
            stale.push(id.clone());
            false
        } else {
            true
        }
    });
    stale
}
fn id(session: &Option<SessionId>) -> Result<&str> {
    terminal_id(session.as_ref().map_or("", SessionId::as_str))
}
/// `id`, when it can name one terminal (and never a pattern of several).
pub(crate) fn terminal_id(id: &str) -> Result<&str> {
    if id.is_empty()
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        bail!("a valid sessionId is required");
    }
    Ok(id)
}
/// An optional text field: absent or `null` is `""`, any other type an error.
fn typed<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    match value {
        Value::Null => Ok(""),
        v => v.as_str().ok_or_else(|| anyhow!("{key} must be a string")),
    }
}
pub fn normalize_cwd(raw: &str, home: &std::path::Path) -> String {
    let mut raw = raw.trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    while raw.len() > 1 && (raw.ends_with('/') || raw.ends_with('\\')) {
        raw = &raw[..raw.len() - 1];
    }
    if raw.is_empty() {
        home.to_string_lossy().into_owned()
    } else {
        raw.into()
    }
}
fn dimension(value: &Value, key: &str, default: Option<u16>) -> Result<u16> {
    match value {
        Value::Null => default.ok_or_else(|| anyhow!("{key} is required")),
        v => {
            let n = v
                .as_u64()
                .ok_or_else(|| anyhow!("{key} must be a positive integer"))?;
            if n == 0
                && let Some(default) = default
            {
                return Ok(default);
            }
            if !(1..=65535).contains(&n) {
                bail!("{key} must be between 1 and 65535");
            }
            Ok(n as u16)
        }
    }
}
/// Which shell policy applies. A value rather than `cfg!` so the Windows rules
/// are exercised by the tests on every host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostOs {
    Windows,
    Unix,
}
impl HostOs {
    fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
    /// Always-allowed shells; the first is the default when `$SHELL` is unset.
    /// Windows entries are bare names found on PATH; Git Bash, which is not on
    /// PATH, is admitted only at its install locations (`git_bash_paths`).
    fn platform_shells(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &["powershell.exe", "pwsh.exe", "cmd.exe", "wsl.exe"],
            Self::Unix => &[
                "/bin/sh",
                "/bin/bash",
                "/bin/zsh",
                "/usr/bin/bash",
                "/usr/bin/zsh",
                "/bin/fish",
                "/usr/bin/fish",
            ],
        }
    }
}
/// Git for Windows' `bin\bash.exe` at the machine-wide and per-user install
/// locations: exact paths, so allowing them never admits another `bash.exe`.
fn git_bash_paths(env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut paths = vec![r"C:\Program Files\Git\bin\bash.exe".to_owned()];
    for (var, suffix) in [
        ("ProgramW6432", r"Git\bin\bash.exe"),
        ("ProgramFiles", r"Git\bin\bash.exe"),
        ("ProgramFiles(x86)", r"Git\bin\bash.exe"),
        ("LOCALAPPDATA", r"Programs\Git\bin\bash.exe"),
    ] {
        if let Some(root) = env(var).filter(|r| !r.trim().is_empty()) {
            let path = format!(r"{}\{suffix}", root.trim().trim_end_matches(['\\', '/']));
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}
/// What a host trusts as a login shell: platform defaults, `$SHELL`,
/// `/etc/shells` and (Windows) Git Bash's install paths.
struct HostShells<'a> {
    os: HostOs,
    host_shell: Option<&'a str>,
    listed: &'a str,
    git_bash: Vec<String>,
}
impl<'a> HostShells<'a> {
    fn new(os: HostOs, host_shell: Option<&'a str>, listed: &'a str) -> Self {
        let git_bash = if os == HostOs::Windows {
            git_bash_paths(|k| std::env::var(k).ok())
        } else {
            Vec::new()
        };
        Self {
            os,
            host_shell,
            listed,
            git_bash,
        }
    }
    fn default(&self) -> &'a str {
        self.host_shell
            .filter(|s| !s.is_empty())
            .unwrap_or(self.os.platform_shells()[0])
    }
    /// Every allowlist entry, in preference order, trimmed with comments and
    /// blanks dropped. Caller-supplied argv is never normalized.
    fn allowed(&self) -> Vec<&str> {
        let mut allowed: Vec<&str> = Vec::new();
        for entry in self
            .os
            .platform_shells()
            .iter()
            .copied()
            .chain(self.git_bash.iter().map(String::as_str))
            .chain(self.host_shell)
            .chain(self.listed.split('\n'))
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            if !allowed.contains(&entry) {
                allowed.push(entry);
            }
        }
        allowed
    }
    fn permits(&self, requested: &str) -> bool {
        let allowed = self.allowed();
        if allowed.contains(&requested) {
            return true;
        }
        if self.os != HostOs::Windows {
            return false;
        }
        // Windows paths are case-insensitive and take either separator. A bare
        // entry (`pwsh.exe`) is a PATH lookup, so any spelling of that program
        // matches it; a full entry (Git Bash) matches only that file.
        let fold = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
        let requested = fold(requested);
        let base = requested.rsplit('\\').next().unwrap_or_default();
        allowed.iter().map(|s| fold(s)).any(|entry| {
            entry == requested || (!entry.contains('\\') && !base.is_empty() && entry == base)
        })
    }
    fn resolve(&self, requested: &str) -> Result<String> {
        if requested.trim().is_empty() {
            return Ok(self.default().into());
        }
        if self.permits(requested) {
            return Ok(requested.into());
        }
        bail!("terminals.create: requested executable is not one of this host's login shells")
    }
    /// The shells a picker can offer: each catalog shell found on this host,
    /// at an allowlisted path, after a "Default" row (`path: ""`).
    fn catalog(&self, found: impl Fn(&str) -> bool) -> Value {
        let mut shells = vec![json!({
            "name": "default",
            "path": "",
            "label": if self.os == HostOs::Windows { "System default" } else { "Default ($SHELL)" },
        })];
        let allowed = self.allowed();
        let mut offer = |name: &str, label: &str, path: Option<&str>| {
            if let Some(path) = path {
                shells.push(json!({"name": name, "path": path, "label": label}));
            }
        };
        match self.os {
            HostOs::Windows => {
                for (name, exe, label) in [
                    ("powershell", "powershell.exe", "PowerShell"),
                    ("pwsh", "pwsh.exe", "PowerShell 7"),
                    ("cmd", "cmd.exe", "Command Prompt"),
                    ("wsl", "wsl.exe", "WSL"),
                ] {
                    offer(name, label, Some(exe).filter(|e| found(e)));
                }
                let git = self.git_bash.iter().map(String::as_str).find(|p| found(p));
                offer("gitbash", "Git Bash", git);
            }
            HostOs::Unix => {
                // Desktop's built-in paths first, so both apps save the same
                // string; then wherever /etc/shells or $SHELL put it.
                for (name, label, usual) in [
                    ("bash", "Bash", ["/bin/bash", "/usr/bin/bash"]),
                    ("zsh", "Zsh", ["/bin/zsh", "/usr/bin/zsh"]),
                    ("fish", "Fish", ["/usr/bin/fish", "/bin/fish"]),
                ] {
                    let path = usual
                        .into_iter()
                        .chain(allowed.iter().copied().filter(|entry| {
                            entry.starts_with('/') && entry.rsplit('/').next() == Some(name)
                        }))
                        .find(|entry| allowed.contains(entry) && found(entry));
                    offer(name, label, path);
                }
            }
        }
        json!({
            "platform": if self.os == HostOs::Windows { "windows" } else { "unix" },
            "default": self.default(),
            "shells": shells,
        })
    }
}
fn host_shells<'a>(shell: Option<&'a str>, listed: &'a str) -> HostShells<'a> {
    HostShells::new(HostOs::current(), shell, listed)
}
pub fn resolve_shell(requested: &str) -> Result<String> {
    let shell = std::env::var("SHELL").ok();
    let listed = if requested.trim().is_empty() {
        String::new()
    } else {
        std::fs::read_to_string("/etc/shells").unwrap_or_default()
    };
    resolve_shell_from(requested, shell.as_deref(), &listed)
}
fn resolve_shell_from(requested: &str, host_shell: Option<&str>, listed: &str) -> Result<String> {
    host_shells(host_shell, listed).resolve(requested)
}
/// `terminals.shells`: the login shells this host can start, for a default
/// shell picker. Every `path` is one `terminals.create` accepts here.
pub fn available_shells() -> Value {
    let shell = std::env::var("SHELL").ok();
    let listed = std::fs::read_to_string("/etc/shells").unwrap_or_default();
    host_shells(shell.as_deref(), &listed).catalog(executable_exists)
}
/// A full path names a file; a bare name is looked up on PATH like a spawn.
fn executable_exists(candidate: &str) -> bool {
    let path = std::path::Path::new(candidate);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .map(|dirs| std::env::split_paths(&dirs).any(|dir| dir.join(candidate).is_file()))
        .unwrap_or(false)
}
/// The argv of a provider setup terminal: what the user would type to install
/// the CLI on this machine, or to sign in to it. `config` names the provider
/// binaries; only the provider and which of the two come from the request.
fn setup_command(setup: &str, provider: &str, config: &Value) -> Result<Vec<String>> {
    use crate::services::launch::models::{install_command, resolve_spawn_binary};
    let (program, args): (String, &[&str]) = match setup {
        "install" => {
            let install = install_command(provider, cfg!(windows))
                .ok_or_else(|| anyhow!("no install command is known for {provider:?}"))?;
            return Ok(if cfg!(windows) {
                vec!["powershell.exe", "-ExecutionPolicy", "ByPass", "-Command"]
            } else {
                vec!["/bin/sh", "-c"]
            }
            .into_iter()
            .chain([install.command])
            .map(str::to_owned)
            .collect());
        }
        "sign-in" => match provider {
            "claude" | "antigravity" => (resolve_spawn_binary(provider, config), &[]),
            "codex" => (resolve_spawn_binary(provider, config), &["login"]),
            other => bail!("sign in to {other:?} with that CLI's own login"),
        },
        other => bail!("unknown setup {other:?}; use \"install\" or \"sign-in\""),
    };
    Ok([program]
        .into_iter()
        .chain(args.iter().map(|arg| (*arg).to_owned()))
        .collect())
}
impl Terminals {
    pub fn new(engine: EmbeddedClient, hub: Handle, home: PathBuf) -> Arc<Self> {
        let (stop, mut stopping) = watch::channel(false);
        let service = Arc::new(Self {
            engine,
            hub,
            home,
            forwarders: Mutex::new(BTreeMap::new()),
            closing: AtomicBool::new(false),
            shells: std::sync::Mutex::new(BTreeSet::new()),
            uncertain_shells: std::sync::Mutex::new(BTreeSet::new()),
            sweep_stop: stop,
            sweeper: Mutex::new(None),
            sign_in: std::sync::OnceLock::new(),
            sign_ins: std::sync::Mutex::new(BTreeMap::new()),
            runs: Default::default(),
        });
        let weak = Arc::downgrade(&service);
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {biased;_=stopping.changed()=>break,_=tick.tick()=>{let Some(service)=weak.upgrade()else{break};service.expire(Instant::now()).await;}}
            }
        });
        *service.sweeper.try_lock().unwrap() = Some(task);
        service
    }
    async fn stop_forwarder(mut entry: Forwarder) {
        entry.stop.send_replace(true);
        if tokio::time::timeout(Duration::from_secs(2), &mut entry.task)
            .await
            .is_err()
        {
            entry.task.abort();
            let _ = entry.task.await;
        }
    }
    async fn expire(&self, now: Instant) {
        let watched: BTreeSet<String> = {
            let mut forwarders = self.forwarders.lock().await;
            Self::expire_entries(&mut forwarders, now).await;
            forwarders.keys().cloned().collect()
        };
        let stale = unwatched_sign_ins(
            &mut self.sign_ins.lock().unwrap(),
            &watched,
            now,
            SIGN_IN_GRACE,
        );
        for id in stale {
            // An already-ended CLI answers an error; there is nothing left to do.
            let _ = self
                .engine
                .request(Command::Request {
                    method: "POST".into(),
                    path: format!("/sessions/{id}/signal"),
                    payload: Some(json!({"signal":"SIGKILL"})),
                })
                .await;
        }
    }
    async fn expire_entries(forwarders: &mut BTreeMap<String, Forwarder>, now: Instant) {
        let ids: Vec<_> = forwarders
            .iter_mut()
            .filter_map(|(id, row)| {
                row.leases.retain(|_, deadline| *deadline >= now);
                (row.leases.is_empty() || row.task.is_finished()).then(|| id.clone())
            })
            .collect();
        for id in ids {
            if let Some(row) = forwarders.remove(&id) {
                Self::stop_forwarder(row).await;
            }
        }
    }
    /// Let `terminals.create { profileId }` open sign-in terminals, reading
    /// profiles from `directory` (the hub's config dir).
    pub fn enable_sign_in(
        &self,
        directory: PathBuf,
        config: Arc<crate::services::shell::config::Config>,
    ) {
        let profiles =
            crate::services::accounts::profiles::Profiles::with_home(directory, self.home.clone());
        let _ = self.sign_in.set(SignIn { profiles, config });
    }
    /// The argv and environment of a sign-in terminal for `profile_id`.
    fn sign_in_command(&self, profile_id: &str) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        let sign_in = self.sign_in.get().ok_or_else(|| {
            anyhow!("this hub cannot open sign-in terminals (no config directory)")
        })?;
        let profile = sign_in
            .profiles
            .get(profile_id)
            .ok_or_else(|| anyhow!("profile {profile_id:?} not found"))?;
        let config = sign_in.config.get();
        let argv = match profile.provider.as_str() {
            "" => vec![crate::services::launch::models::resolve_spawn_binary(
                "claude", &config,
            )],
            "codex" => vec![
                crate::services::launch::models::resolve_spawn_binary("codex", &config),
                "login".into(),
            ],
            other => bail!("sign in to {other} profiles with that CLI's own login"),
        };
        // The config root must exist before the CLI writes its login there.
        // A relative one would be made from the hub's folder but read from
        // the terminal's, so it is refused rather than guessed.
        if let Some(root) = crate::services::accounts::profiles::config_root(&profile, &self.home) {
            if !root.is_absolute() {
                bail!("this profile's configDir must be absolute or start with ~ to sign in");
            }
            std::fs::create_dir_all(&root)?;
        }
        let env = crate::services::accounts::profiles::environment(&profile, &self.home);
        Ok((argv, env))
    }
    /// Host launch attribution only; intersect with authoritative engine liveness.
    pub fn owned_shell_ids(&self) -> BTreeSet<String> {
        self.shells.lock().unwrap().clone()
    }
    pub fn uncertain_shell_ids(&self) -> BTreeSet<String> {
        self.uncertain_shells.lock().unwrap().clone()
    }
    /// Only authoritative local engine observations settle unknown admissions.
    pub fn confirm_shell_observation(&self, id: &str) {
        self.uncertain_shells.lock().unwrap().remove(id);
    }
    pub async fn close(&self) {
        self.closing.store(true, Ordering::Release);
        self.sweep_stop.send_replace(true);
        if let Some(task) = self.sweeper.lock().await.take() {
            let _ = task.await;
        }
        let mut forwarders = self.forwarders.lock().await;
        let old = std::mem::take(&mut *forwarders);
        for (_, row) in old {
            Self::stop_forwarder(row).await;
        }
    }
    async fn attach(&self, session: &str, connection: u64) -> Result<()> {
        if self.closing.load(Ordering::Acquire) {
            bail!("terminal forwarding is closing");
        }
        let mut forwarders = self.forwarders.lock().await;
        if self.closing.load(Ordering::Acquire) {
            bail!("terminal forwarding is closing");
        }
        let (mut replay, rx) = self.engine.subscribe_terminal(session).await?;
        let mut leases = BTreeMap::new();
        if let Some(old) = forwarders.remove(session) {
            leases = old.leases.clone();
            Self::stop_forwarder(old).await;
            let mut reset = b"\x1bc".to_vec();
            reset.append(&mut replay);
            replay = reset;
        }
        leases.insert(connection, Instant::now() + LEASE);
        let (stop, stopping) = watch::channel(false);
        let engine = self.engine.clone();
        let hub = self.hub.clone();
        let session = session.to_owned();
        let task = tokio::spawn(forward(engine, hub, session.clone(), replay, rx, stopping));
        forwarders.insert(session, Forwarder { leases, stop, task });
        Ok(())
    }
    /// In-process dispatch by bus method name (tests and tools). The bus
    /// registers each typed handler directly (see [`install`]).
    pub async fn call(&self, caller: Caller, method: &str, params: Value) -> Result<Value> {
        self.admit(&params)?;
        match method {
            methods::TERMINALS_OPEN => self.open(parse(params)?).await,
            methods::TERMINALS_SHELLS => Ok(available_shells()),
            methods::TERMINALS_CREATE => self.create(parse(params)?).await,
            methods::TERMINALS_RUN => self.run(parse(params)?).await,
            methods::SESSIONS_ATTACH_TERMINAL => self.attach_viewer(caller, parse(params)?).await,
            methods::SESSIONS_TERMINAL_KEEPALIVE => self.keepalive(caller, parse(params)?).await,
            methods::SESSIONS_DETACH_TERMINAL => self.detach(caller, parse(params)?).await,
            methods::SESSIONS_TERMINAL_INPUT => self.input(parse(params)?).await,
            methods::SESSIONS_TERMINAL_RESIZE => self.resize(parse(params)?).await,
            _ => bail!("unknown terminal method"),
        }
    }
    /// Checks every terminal method runs before reading its parameters.
    fn admit(&self, params: &Value) -> Result<()> {
        if self.closing.load(Ordering::Acquire) {
            bail!("terminal service is closing");
        }
        if !params.is_object() && !params.is_null() {
            bail!("terminal parameters must be an object or null");
        }
        Ok(())
    }
    /// `terminals.open`: ask the visible client to open a terminal pane.
    pub async fn open(&self, params: OpenTerminal) -> Result<Value> {
        let cwd = normalize_cwd(typed(&params.cwd, "cwd")?, &self.home);
        let payload = json!({"cwd":cwd,"command":typed(&params.command,"command")?,"label":typed(&params.label,"label")?,"parentSessionId":typed(&params.parent_session_id,"parentSessionId")?});
        self.hub
            .publish_wait(Event::new("facade.openTerminal", "brain", payload))
            .await?;
        Ok(json!({"ok":true}))
    }
    /// `terminals.create`: spawn a plain shell session in the engine.
    pub async fn create(&self, params: CreateTerminal) -> Result<Value> {
        let profile_id = typed(&params.profile_id, "profileId")?.trim();
        let setup = typed(&params.setup, "setup")?.trim();
        let provider = typed(&params.provider, "provider")?.trim();
        let sign_in = !profile_id.is_empty() || !setup.is_empty();
        let (argv, env) = if !setup.is_empty() {
            if !profile_id.is_empty() || !typed(&params.shell, "shell")?.trim().is_empty() {
                bail!("terminals.create takes a shell, a profileId or a setup, not several")
            }
            let config = self.sign_in.get().map(|sign_in| sign_in.config.get());
            let argv = setup_command(setup, provider, &config.unwrap_or_default())?;
            (argv, BTreeMap::new())
        } else if !sign_in {
            (
                vec![resolve_shell(typed(&params.shell, "shell")?)?],
                BTreeMap::new(),
            )
        } else if !typed(&params.shell, "shell")?.trim().is_empty() {
            bail!("terminals.create takes a shell or a profileId, not both")
        } else {
            self.sign_in_command(profile_id)?
        };
        let cwd = normalize_cwd(typed(&params.cwd, "cwd")?, &self.home);
        let cols = dimension(&params.cols, "cols", Some(120))?;
        let rows = dimension(&params.rows, "rows", Some(32))?;
        let session = self.spawn(argv, env, &cwd, (cols, rows), sign_in).await?;
        if sign_in {
            self.sign_ins
                .lock()
                .unwrap()
                .insert(session.clone(), Instant::now());
            // Echoed so a client can tell this hub ran the sign-in rather than
            // an older one that ignored profileId and opened a shell.
            return Ok(if setup.is_empty() {
                json!({"sessionId":session,"profileId":profile_id})
            } else {
                json!({"sessionId":session,"setup":setup,"provider":provider})
            });
        }
        Ok(json!({"sessionId":session}))
    }
    /// Start `argv` in a terminal of the engine; its session id. `plain` for
    /// one command rather than a person's shell.
    async fn spawn(
        &self,
        argv: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: &str,
        (cols, rows): (u16, u16),
        plain: bool,
    ) -> Result<String> {
        let session = uuid::Uuid::new_v4().to_string();
        // Attribute before engine admission: losing an acknowledgement
        // cannot make a running shell invisible to quiescence checks.
        self.shells.lock().unwrap().insert(session.clone());
        self.uncertain_shells
            .lock()
            .unwrap()
            .insert(session.clone());
        let result = self
            .engine
            .request(Command::Request {
                method: "POST".into(),
                path: "/sessions/spawn".into(),
                payload: Some(
                    json!({"session_id":session,"argv":argv,"cwd":cwd,"cols":cols,"rows":rows,"env":env,"plain":plain}),
                ),
            })
            .await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if error
                    .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
                    .is_some()
                {
                    self.shells.lock().unwrap().remove(&session);
                    self.uncertain_shells.lock().unwrap().remove(&session);
                }
                return Err(error);
            }
        };
        if result["session_id"] != session {
            bail!(
                "terminal spawn acknowledgement differs from pinned identity; outcome unknown, do not retry automatically"
            );
        }
        self.uncertain_shells.lock().unwrap().remove(&session);
        Ok(session)
    }
    /// `sessions.attachTerminal`: lease the session's output to this caller.
    pub async fn attach_viewer(&self, caller: Caller, params: TerminalTarget) -> Result<Value> {
        self.attach(id(&params.session_id)?, caller.connection_id)
            .await?;
        Ok(json!({"ok":true}))
    }
    /// `sessions.terminalKeepalive`: renew this caller's lease.
    pub async fn keepalive(&self, caller: Caller, params: TerminalTarget) -> Result<Value> {
        let mut map = self.forwarders.lock().await;
        let ok = map.get_mut(id(&params.session_id)?).is_some_and(|row| {
            if row.task.is_finished() {
                return false;
            }
            if let Some(deadline) = row.leases.get_mut(&caller.connection_id) {
                *deadline = Instant::now() + LEASE;
                true
            } else {
                false
            }
        });
        Ok(json!({"ok":ok}))
    }
    /// `sessions.detachTerminal`: drop this caller's lease.
    pub async fn detach(&self, caller: Caller, params: TerminalTarget) -> Result<Value> {
        let id = id(&params.session_id)?;
        let mut map = self.forwarders.lock().await;
        if let Some(row) = map.get_mut(id) {
            row.leases.remove(&caller.connection_id);
            if row.leases.is_empty() {
                let row = map.remove(id).unwrap();
                Self::stop_forwarder(row).await;
            }
        }
        Ok(json!({"ok":true}))
    }
    /// `sessions.terminalInput { sessionId, bytesB64? | data? }`.
    pub async fn input(&self, params: TerminalInput) -> Result<Value> {
        let id = id(&params.session_id)?;
        let bytes = typed(&params.bytes_b64, "bytesB64")?;
        let data = typed(&params.data, "data")?;
        let payload = if !bytes.is_empty() {
            base64::engine::general_purpose::STANDARD.decode(bytes)?;
            json!({"bytes_b64":bytes,"newline":false})
        } else {
            json!({"text":data,"newline":false})
        };
        self.engine
            .request(Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{id}/input"),
                payload: Some(payload),
            })
            .await?;
        Ok(json!({"ok":true}))
    }
    /// `sessions.terminalResize { sessionId, cols, rows }`.
    pub async fn resize(&self, params: TerminalResize) -> Result<Value> {
        let id = id(&params.session_id)?;
        let cols = dimension(&params.cols, "cols", None)?;
        let rows = dimension(&params.rows, "rows", None)?;
        self.engine
            .request(Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{id}/resize"),
                payload: Some(json!({"cols":cols,"rows":rows})),
            })
            .await?;
        Ok(json!({"ok":true}))
    }
}
async fn publish(
    hub: &Handle,
    session: &str,
    bytes: &[u8],
    stop: &mut watch::Receiver<bool>,
) -> Result<()> {
    for chunk in bytes.chunks(FLUSH) {
        if *stop.borrow() {
            bail!("terminal forwarding stopped");
        }
        let event = Event::new(
            format!("pty.bytes.{session}"),
            "brain",
            json!(base64::engine::general_purpose::STANDARD.encode(chunk)),
        );
        tokio::select! {biased;_=stop.changed()=>bail!("terminal forwarding stopped"),result=tokio::time::timeout(Duration::from_secs(2),hub.publish_wait(event))=>{result.map_err(|_|anyhow!("terminal event delivery timed out"))??;}}
    }
    Ok(())
}
async fn publish_exit_if_ended(
    engine: &EmbeddedClient,
    hub: &Handle,
    session: &str,
    stop: &mut watch::Receiver<bool>,
) -> Result<()> {
    let result = tokio::select! {biased;_=stop.changed()=>return Ok(()),result=engine.request(Command::Request{method:"GET".into(),path:format!("/sessions/{session}"),payload:None})=>result};
    let ended = match result {
        Ok(row) => row["mode"] == "stopped",
        Err(error) => error
            .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
            .is_some_and(|e| e.status == 404),
    };
    if ended {
        tokio::select! {biased;_=stop.changed()=>return Ok(()),result=hub.publish_wait(Event::new("pty.exit","brain",json!({"sessionId":session})))=>{result?;}}
    }
    Ok(())
}
async fn forward(
    engine: EmbeddedClient,
    hub: Handle,
    session: String,
    replay: Vec<u8>,
    mut rx: broadcast::Receiver<Vec<u8>>,
    mut stop: watch::Receiver<bool>,
) {
    let result: Result<()> = async {
        publish(&hub, &session, &replay, &mut stop).await?;
        let mut pending = Vec::new();
        let mut tick = tokio::time::interval(FRAME);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => return Ok(()),
                chunk = rx.recv() => match chunk {
                    Ok(chunk) => {
                        pending.extend_from_slice(&chunk);
                        if pending.len() >= FLUSH {
                            publish(&hub, &session, &pending, &mut stop).await?;
                            pending.clear();
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        pending.clear();
                        let (snapshot, fresh) = engine.subscribe_terminal(&session).await?;
                        rx = fresh;
                        pending.extend_from_slice(b"\x1bc");
                        pending.extend(snapshot);
                        publish(&hub, &session, &pending, &mut stop).await?;
                        pending.clear();
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        publish(&hub, &session, &pending, &mut stop).await?;
                        publish_exit_if_ended(&engine, &hub, &session, &mut stop).await?;
                        return Ok(());
                    }
                },
                _ = tick.tick(), if !pending.is_empty() => {
                    publish(&hub, &session, &pending, &mut stop).await?;
                    pending.clear();
                }
            }
        }
    }
    .await;
    if let Err(error) = result
        && !*stop.borrow()
    {
        eprintln!("terminal stream {session} stopped; reattach required: {error}");
        let _ = hub.publish(Event::new(
            "pty.desync",
            "brain",
            json!({"sessionId":session}),
        ));
    }
}
/// Where a terminal opens by default: the hub's home, else the user's.
pub(crate) fn home(host: &crate::Options) -> PathBuf {
    host.home_dir
        .clone()
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

/// Register one terminal method: the service-wide checks, then the typed
/// parameters.
#[track_caller]
fn route<P, F, Fut>(
    registrar: &mut crate::Registrar,
    method: &'static str,
    service: &Arc<Terminals>,
    handler: F,
) where
    P: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(Arc<Terminals>, Caller, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.handler(method, move |caller, params: Value| {
        let call = service
            .admit(&params)
            .and_then(|()| parse::<P>(params))
            .map(|params| handler(service.clone(), caller, params));
        async move { call?.await }
    });
}
pub(crate) fn install(registrar: &mut crate::Registrar, service: Arc<Terminals>) {
    route(
        registrar,
        methods::TERMINALS_OPEN,
        &service,
        |s, _, p| async move { s.open(p).await },
    );
    route(
        registrar,
        methods::TERMINALS_CREATE,
        &service,
        |s, _, p| async move { s.create(p).await },
    );
    route(
        registrar,
        methods::TERMINALS_RUN,
        &service,
        |s, _, p| async move { s.run(p).await },
    );
    route(
        registrar,
        methods::TERMINALS_SHELLS,
        &service,
        |_, _, _: IgnoredAny| async { Ok(available_shells()) },
    );
    route(
        registrar,
        methods::SESSIONS_ATTACH_TERMINAL,
        &service,
        |s, c, p| async move { s.attach_viewer(c, p).await },
    );
    route(
        registrar,
        methods::SESSIONS_DETACH_TERMINAL,
        &service,
        |s, c, p| async move { s.detach(c, p).await },
    );
    route(
        registrar,
        methods::SESSIONS_TERMINAL_KEEPALIVE,
        &service,
        |s, c, p| async move { s.keepalive(c, p).await },
    );
    route(
        registrar,
        methods::SESSIONS_TERMINAL_INPUT,
        &service,
        |s, _, p| async move { s.input(p).await },
    );
    route(
        registrar,
        methods::SESSIONS_TERMINAL_RESIZE,
        &service,
        |s, _, p| async move { s.resize(p).await },
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn viewer_lease_expiry_keeps_live_viewers_and_joins_last_forwarder() {
        let now = Instant::now();
        let (stop, mut stopping) = watch::channel(false);
        let stopped = Arc::new(AtomicBool::new(false));
        let ended = stopped.clone();
        let task = tokio::spawn(async move {
            stopping.changed().await.unwrap();
            assert!(*stopping.borrow());
            ended.store(true, Ordering::Release);
        });
        let mut rows = BTreeMap::from([(
            "session".into(),
            Forwarder {
                leases: BTreeMap::from([
                    (1, now + LEASE),
                    (2, now + LEASE + Duration::from_secs(1)),
                ]),
                stop,
                task,
            },
        )]);
        Terminals::expire_entries(&mut rows, now + LEASE).await;
        assert_eq!(
            rows["session"].leases.len(),
            2,
            "exact deadline still owns its lease"
        );
        Terminals::expire_entries(&mut rows, now + LEASE + Duration::from_millis(1)).await;
        assert_eq!(
            rows["session"].leases.keys().copied().collect::<Vec<_>>(),
            vec![2]
        );
        assert!(!stopped.load(Ordering::Acquire));
        // Renewal replaces a viewer deadline rather than leaking a reference.
        rows.get_mut("session")
            .unwrap()
            .leases
            .insert(2, now + LEASE + Duration::from_secs(5));
        Terminals::expire_entries(&mut rows, now + LEASE + Duration::from_secs(2)).await;
        assert_eq!(rows.len(), 1);
        Terminals::expire_entries(&mut rows, now + LEASE + Duration::from_secs(6)).await;
        assert!(rows.is_empty());
        assert!(
            stopped.load(Ordering::Acquire),
            "last expired viewer must join the owned stream"
        );
    }
    #[test]
    fn shell_entries_are_normalized_but_default_and_requested_argv_are_preserved() {
        let listed = "# comment\n /host/custom-login \n\n";
        for shell in ["/host/env-login", "/host/custom-login"] {
            assert_eq!(
                resolve_shell_from(shell, Some(" /host/env-login "), listed).unwrap(),
                shell
            );
        }
        assert_eq!(
            resolve_shell_from("", Some(" /host/env-login "), listed).unwrap(),
            " /host/env-login "
        );
        assert_eq!(
            resolve_shell_from(" \t", Some("/host/env-login"), listed).unwrap(),
            "/host/env-login"
        );
        for requested in [
            " /host/env-login ",
            "# comment",
            "/host/unknown-program",
            "/bin/sh -c id",
            "../../bin/sh",
            "sh",
        ] {
            let error = resolve_shell_from(requested, Some("# comment"), listed).unwrap_err();
            assert!(
                error.to_string().contains("login shells"),
                "{requested}: {error}"
            );
        }
        #[cfg(not(windows))]
        for absent in [None, Some("")] {
            assert_eq!(resolve_shell_from("", absent, "").unwrap(), "/bin/sh");
            assert_eq!(
                resolve_shell_from("/bin/sh", absent, "").unwrap(),
                "/bin/sh"
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(resolve_shell_from("", None, "").unwrap(), "powershell.exe");
            assert_eq!(
                resolve_shell_from(r"C:\Host\PWSH.EXE", None, "").unwrap(),
                r"C:\Host\PWSH.EXE"
            );
        }
    }
    fn windows(host_shell: Option<&'static str>) -> HostShells<'static> {
        HostShells {
            os: HostOs::Windows,
            host_shell,
            listed: "",
            git_bash: git_bash_paths(|var| {
                Some(match var {
                    "LOCALAPPDATA" => r"C:\Users\me\AppData\Local\".into(),
                    "ProgramFiles" => r"C:\Program Files".into(),
                    _ => return None,
                })
            }),
        }
    }
    #[test]
    fn windows_allows_wsl_and_git_bash_but_still_refuses_other_executables() {
        let host = windows(None);
        assert_eq!(host.resolve("").unwrap(), "powershell.exe");
        for shell in [
            "wsl.exe",
            r"C:\Windows\System32\wsl.exe",
            "WSL.EXE",
            r"C:\Program Files\Git\bin\bash.exe",
            r"c:/program files/git/bin/BASH.EXE",
            r"C:\Users\me\AppData\Local\Programs\Git\bin\bash.exe",
            "powershell.exe",
            r"C:\Host\PWSH.EXE",
            "cmd.exe",
        ] {
            assert_eq!(host.resolve(shell).unwrap(), shell, "{shell}");
        }
        for refused in [
            "bash.exe",
            r"C:\Windows\System32\bash.exe",
            r"C:\Users\me\Downloads\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe -c calc",
            "wsl.exe -e calc",
            r"C:\tools\evil.exe",
            "notepad.exe",
            "wsl",
        ] {
            let error = host.resolve(refused).unwrap_err();
            assert!(error.to_string().contains("login shells"), "{refused}");
        }
        // A full $SHELL admits that file, not every program sharing its name.
        let host = windows(Some(r"D:\msys64\usr\bin\zsh.exe"));
        assert_eq!(host.resolve("").unwrap(), r"D:\msys64\usr\bin\zsh.exe");
        assert!(host.resolve(r"d:\MSYS64\usr\bin\zsh.exe").is_ok());
        assert!(host.resolve(r"C:\elsewhere\zsh.exe").is_err());
    }
    #[test]
    fn shell_catalog_offers_only_installed_allowlisted_shells() {
        let host = windows(None);
        let installed = ["powershell.exe", "cmd.exe", "wsl.exe"];
        let git = r"C:\Users\me\AppData\Local\Programs\Git\bin\bash.exe";
        let catalog = host.catalog(|p| installed.contains(&p) || p == git);
        assert_eq!(catalog["platform"], "windows");
        assert_eq!(catalog["default"], "powershell.exe");
        let rows: Vec<(&str, &str, &str)> = catalog["shells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap(),
                    r["path"].as_str().unwrap(),
                    r["label"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("default", "", "System default"),
                ("powershell", "powershell.exe", "PowerShell"),
                ("cmd", "cmd.exe", "Command Prompt"),
                ("wsl", "wsl.exe", "WSL"),
                ("gitbash", git, "Git Bash"),
            ]
        );
        let unix = HostShells {
            os: HostOs::Unix,
            host_shell: Some("/usr/local/bin/zsh"),
            listed: "# /etc/shells\n/bin/sh\n/usr/bin/bash\n/opt/homebrew/bin/fish\n",
            git_bash: Vec::new(),
        };
        let present = [
            "/usr/bin/bash",
            "/usr/local/bin/zsh",
            "/opt/homebrew/bin/fish",
        ];
        let catalog = unix.catalog(|p| present.contains(&p));
        assert_eq!(catalog["default"], "/usr/local/bin/zsh");
        let paths: Vec<_> = catalog["shells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["name"].as_str().unwrap(), r["path"].as_str().unwrap()))
            .collect();
        assert_eq!(
            paths,
            [
                ("default", ""),
                ("bash", "/usr/bin/bash"),
                ("zsh", "/usr/local/bin/zsh"),
                ("fish", "/opt/homebrew/bin/fish"),
            ]
        );
        // Every offered path is one terminals.create accepts on that host.
        for (_, path) in paths {
            assert!(unix.resolve(path).is_ok(), "{path}");
        }
        let without_fish = unix.catalog(|p| p != "/opt/homebrew/bin/fish" && present.contains(&p));
        assert!(
            !without_fish["shells"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["name"] == "fish")
        );
        // The real host's own list resolves too.
        let live = available_shells();
        for row in live["shells"].as_array().unwrap() {
            let path = row["path"].as_str().unwrap();
            assert!(resolve_shell(path).is_ok(), "{path}");
        }
    }
    #[test]
    fn shell_allowlist_and_cwd_are_host_policy() {
        assert_eq!(
            normalize_cwd(" \t/tmp/project///\r", std::path::Path::new("/home/test")),
            "/tmp/project"
        );
        assert_eq!(
            normalize_cwd("", std::path::Path::new("/home/test")),
            "/home/test"
        );
        assert_eq!(
            normalize_cwd("~/literal", std::path::Path::new("/home/test")),
            "~/literal"
        );
        assert!(resolve_shell("/tmp/caller-created-executable").is_err());
        #[cfg(unix)]
        assert_eq!(resolve_shell("/bin/sh").unwrap(), "/bin/sh");
        assert!(dimension(&json!(-1), "cols", None).is_err());
        assert_eq!(dimension(&Value::Null, "cols", Some(120)).unwrap(), 120);
    }

    /// A setup terminal runs what this hub knows for the provider, never text
    /// from the request.
    #[test]
    fn a_setup_terminal_runs_only_the_known_commands() {
        let config = json!({"agents":{"binaries":{"codex":"/opt/codex","claude":"/opt/claude"}}});
        let argv = |setup: &str, provider: &str| setup_command(setup, provider, &config);
        let install = argv("install", "codex").unwrap();
        let known = crate::services::launch::models::install_command("codex", cfg!(windows));
        assert_eq!(install.last().unwrap(), known.unwrap().command);
        assert_eq!(argv("sign-in", "codex").unwrap(), ["/opt/codex", "login"]);
        assert_eq!(argv("sign-in", "claude").unwrap(), ["/opt/claude"]);
        for (setup, provider) in [("install", "pi"), ("sign-in", "copilot"), ("run", "claude")] {
            assert!(argv(setup, provider).is_err(), "{setup} {provider}");
        }
    }
    #[test]
    fn a_sign_in_terminal_without_a_viewer_is_ended_after_the_grace() {
        let start = Instant::now();
        let grace = Duration::from_secs(45);
        let mut sign_ins: BTreeMap<String, Instant> =
            [("watched".into(), start), ("left".into(), start)].into();
        let watched: BTreeSet<String> = ["watched".into()].into();
        // Inside the grace nothing ends; a viewer keeps refreshing its own.
        assert!(unwatched_sign_ins(&mut sign_ins, &watched, start + grace / 2, grace).is_empty());
        assert_eq!(
            unwatched_sign_ins(&mut sign_ins, &watched, start + grace, grace),
            ["left"]
        );
        assert_eq!(sign_ins.len(), 1);
        // The watched one is ended a grace after its viewer goes.
        let gone = BTreeSet::new();
        let later = start + grace + grace / 2;
        assert!(unwatched_sign_ins(&mut sign_ins, &gone, later, grace).is_empty());
        assert_eq!(
            unwatched_sign_ins(&mut sign_ins, &gone, start + grace / 2 + grace * 2, grace),
            ["watched"]
        );
        assert!(sign_ins.is_empty());
    }
}
