//! Where each provider CLI lives, which version it is, and how to update it.
//!
//! The location override is the hub's shared `agents.binaries.<provider>`
//! (the same key `config.yaml` and the desktop app's Settings write). The hub
//! reads it for every spawn, keep-warm launch and one-shot completion, and
//! hands it to the engine for its own probes (the model picker's
//! `launch.models`, account usage), all by one rule
//! (`services/claudemon/src/harness_bin.rs`). `launch.providers` reports
//! what that rule resolves to, and this module shows, probes and updates
//! exactly that path (validated here first), never one it resolved itself.
//! It also validates a path before it is saved, using the shared rule's `~/`
//! expansion, which a test cross-checks.
//!
//! An update only ever runs the provider CLI's own mechanism for the way it was
//! installed (detected from the resolved file's real location): `claude
//! update`, `npm install -g <package>@latest` with the npm that owns that
//! global prefix, or `brew upgrade`. Anything else is shown as text to copy,
//! never guessed. Nothing here elevates privileges, and one update runs at a
//! time, across every provider CLI, until its process tree is gone.
//!
//! Whether an update exists ([`releases`]) comes from the npm registry's
//! dist-tags for the CLI's package, on the channel the CLI itself updates on
//! (Claude Code's `autoUpdatesChannel`; Codex has only `latest`). The app
//! asks shortly after launch, every few hours and after each Update, only
//! when the hub is on this machine; a newer release is a sidebar pill and a
//! line on that provider's Settings tab, and updating stays a click.
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The providers whose CLI Settings has a tab for.
pub const PROVIDERS: [&str; 3] = ["claude", "codex", "antigravity"];

/// How long `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an update may take before it is stopped.
pub const UPDATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long children a finished command left behind may hold its output
/// open before they are stopped too.
const DRAIN_GRACE: Duration = Duration::from_secs(5);
/// What is kept of an update's output for the failure notice.
const TAIL_LINES: usize = 12;
const TAIL_CHARS: usize = 1_200;
/// Programs an update must never start: they would ask for, or use, elevated
/// privileges.
const ELEVATORS: [&str; 6] = ["sudo", "doas", "pkexec", "su", "runas", "gsudo"];

/// The executable name a provider installs (the hub's `binary_name`).
pub fn binary_name(provider: &str) -> &str {
    match provider {
        "antigravity" => "agy",
        other => other,
    }
}

/// The variable the shared rule reads after the override (`WKS_CODEX_BIN`).
pub fn env_var(provider: &str) -> String {
    format!("WKS_{}_BIN", provider.to_ascii_uppercase())
}

/// The first `PATH` entry holding the provider's executable, as the hub's
/// `find_binary_on_path` searches it (`.cmd`, `.exe`, bare on Windows).
pub fn find_on_path(provider: &str, search_path: &OsStr, windows: bool) -> Option<PathBuf> {
    let binary = binary_name(provider);
    let names: Vec<String> = if windows {
        vec![
            format!("{binary}.cmd"),
            format!("{binary}.exe"),
            binary.into(),
        ]
    } else {
        vec![binary.into()]
    };
    std::env::split_paths(search_path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

/// The `PATH` provider CLIs are found on: this process's, plus what an
/// embedded engine found since (a Recheck reads the login shell's again).
fn search_path() -> std::ffi::OsString {
    #[cfg(feature = "rust-hub")]
    return claudemon::search_path::current();
    #[cfg(not(feature = "rust-hub"))]
    std::env::var_os("PATH").unwrap_or_default()
}

/// [`find_on_path`] against [`search_path`].
pub fn auto_detect(provider: &str) -> Option<PathBuf> {
    find_on_path(provider, &search_path(), cfg!(windows))
}

/// The user's home folder, for `~/` in a typed path: the same rule as
/// `harness_bin::home_dir` (`HOME`, or `USERPROFILE` on Windows, else the OS
/// account's profile), so Settings checks the file a launch runs.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
}

/// A typed path as the hub resolves it: trimmed, with a leading `~/` (`~\`
/// on Windows) expanded to `home`, exactly as `harness_bin::expand_home`
/// does. Every other spelling is kept as typed.
pub fn normalize(raw: &str, home: Option<&Path>) -> PathBuf {
    normalize_for(raw, home, cfg!(windows))
}

fn normalize_for(raw: &str, home: Option<&Path>, windows: bool) -> PathBuf {
    let raw = raw.trim();
    let rest = raw
        .strip_prefix("~/")
        .or_else(|| windows.then(|| raw.strip_prefix("~\\")).flatten());
    match (rest, home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(raw),
    }
}

/// Whether `path` is a file this user may run.
fn executable(path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
            ["exe", "cmd", "bat", "com"]
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext))
        })
    }
}

/// A binary override checked before it is saved: it must be a full path to
/// an existing executable file. The error is the sentence Settings shows.
pub fn validate(raw: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("Enter a path, or use Auto-detect.".into());
    }
    let path = normalize(raw, home);
    if !path.is_absolute() {
        return Err("Use a full path, such as /usr/local/bin/claude.".into());
    }
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("Nothing exists at that path.".into());
        }
        Err(error) => return Err(format!("Can't read that path: {error}.")),
    };
    if !metadata.is_file() {
        return Err("That path is a folder, not a program.".into());
    }
    if !executable(&path, &metadata) {
        return Err(if cfg!(unix) {
            "That file isn't executable (chmod +x it first).".into()
        } else {
            "That file isn't a program (.exe, .cmd or .bat).".into()
        });
    }
    Ok(path)
}

/// Where a provider CLI's binary came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `agents.binaries.<provider>` names it.
    Override,
    /// The hub's `WKS_<PROVIDER>_BIN` names it.
    Environment,
    /// Found on the hub's `PATH`.
    Detected,
    /// No override and nothing on `PATH`.
    Missing,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Environment => "environment",
            Self::Detected => "detected",
            Self::Missing => "missing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// What runs: the path the hub reported, once it validates here.
    pub path: Option<PathBuf>,
    pub source: Source,
    /// Why the binary the hub would run can't run, when it can't.
    pub error: Option<String>,
}

/// The `launch.providers` row for `provider`.
fn hub_row<'a>(checks: &'a Value, provider: &str) -> Option<&'a Value> {
    checks
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["provider"] == provider))
}

/// The override the hub holds, from its `launch.providers` row.
fn saved_override(row: Option<&Value>) -> &str {
    row.and_then(|row| row["customBin"].as_str())
        .map(str::trim)
        .unwrap_or("")
}

/// The tier the hub says chose its launcher. A hub that predates `source`
/// is read from the override and `found`, as it then reported them.
fn hub_source(row: Option<&Value>) -> Source {
    match row.and_then(|row| row["source"].as_str()) {
        Some("override") => Source::Override,
        Some("environment") => Source::Environment,
        Some("path") => Source::Detected,
        Some("missing") => Source::Missing,
        _ if !saved_override(row).is_empty() => Source::Override,
        _ if row.is_some_and(|row| row["found"] == true) => Source::Detected,
        _ => Source::Missing,
    }
}

/// The path the hub reports it runs, when it found one.
fn hub_path(row: Option<&Value>) -> Option<&str> {
    row.filter(|row| row["found"] == true)
        .and_then(|row| row["resolvedPath"].as_str())
        .filter(|path| !path.trim().is_empty())
}

/// The binary a provider CLI runs, from the hub's own resolution (`row`, its
/// `launch.providers` entry): the same rule its spawns follow, including
/// `WKS_<PROVIDER>_BIN`. The reported path is validated here before anything
/// shows its version or updates it; nothing is re-resolved against this
/// process's `PATH`. A saved override that can't run is reported with the
/// reason, never silently replaced.
pub fn resolve(provider: &str, row: Option<&Value>, home: Option<&Path>) -> Resolution {
    let source = hub_source(row);
    let failed = |error: String| Resolution {
        path: None,
        source,
        error: Some(error),
    };
    if source == Source::Override
        && let Err(error) = validate(saved_override(row), home)
    {
        return failed(error);
    }
    match (hub_path(row), source) {
        (Some(path), _) => match validate(path, None) {
            Ok(path) => Resolution {
                path: Some(path),
                source,
                error: None,
            },
            Err(error) => failed(error),
        },
        (None, Source::Missing) => Resolution {
            path: None,
            source,
            error: None,
        },
        (None, Source::Environment) => failed(format!(
            "{} names nothing the hub can find.",
            env_var(provider)
        )),
        (None, _) => failed("The hub finds no file at that path.".into()),
    }
}

/// The version in a CLI's `--version` output: the first dotted number, with
/// any pre-release or build suffix (`2.1.3 (Claude Code)`, `codex-cli
/// 0.46.0`, `v1.4.0-beta.2`); failing that, a lone number (`agy 7`).
pub fn parse_version(text: &str) -> Option<String> {
    let words = || text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '"'));
    words().find_map(dotted).or_else(|| words().find_map(lone))
}

/// A `-beta.2` / `+local` suffix at the start of `rest`, without trailing
/// separators; empty when there is none (or nothing follows the sign).
fn version_suffix(rest: &str) -> &str {
    match rest.chars().next() {
        Some('-' | '+') => {
            let suffix = rest
                .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.')))
                .next()
                .unwrap_or("")
                .trim_end_matches(['.', '-', '+']);
            if suffix.len() > 1 { suffix } else { "" }
        }
        _ => "",
    }
}

fn dotted(word: &str) -> Option<String> {
    let word = word.trim_start_matches(|c: char| !c.is_ascii_digit());
    let core_len = word
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(word.len());
    let core = word[..core_len].trim_end_matches('.');
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(format!("{core}{}", version_suffix(&word[core.len()..])))
}

/// A word that is only a number, optionally `v`-prefixed (`7`, `v12`,
/// `7-beta`); never digits inside another word (`abc123`).
fn lone(word: &str) -> Option<String> {
    let word = word.trim_end_matches('.');
    let word = word.strip_prefix(['v', 'V']).unwrap_or(word);
    let digits = word
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(word.len());
    if digits == 0 {
        return None;
    }
    let (core, rest) = word.split_at(digits);
    let suffix = version_suffix(rest);
    (rest.trim_end_matches(['.', '-', '+']) == suffix).then(|| format!("{core}{suffix}"))
}

/// How a provider CLI binary was installed, from where its file really lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallMethod {
    /// A global npm package (`<prefix>/lib/node_modules/<package>/…`, or
    /// `node_modules\<package>` beside a Windows shim).
    Npm {
        package: String,
    },
    /// A Homebrew formula: `<prefix>/Cellar/<name>/…`.
    BrewFormula {
        prefix: PathBuf,
        name: String,
    },
    /// A Homebrew cask: `<prefix>/Caskroom/<token>/…`.
    BrewCask {
        prefix: PathBuf,
        token: String,
    },
    /// Claude Code's native installer (`~/.local/share/claude/versions/…`)
    /// or its older local install (`~/.claude/local/…`).
    ClaudeNative,
    Unknown,
}

fn names(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// The install method for `provider`'s binary found at `resolved` whose real
/// file (all links followed) is `canonical`.
pub fn detect_install(provider: &str, resolved: &Path, canonical: &Path) -> InstallMethod {
    let parts = names(canonical);
    let window = |seq: &[&str]| parts.windows(seq.len()).any(|w| w == seq);
    if window(&[".local", "share", "claude", "versions"]) || window(&[".claude", "local"]) {
        return InstallMethod::ClaudeNative;
    }
    // Homebrew keeps every keg under its prefix, whatever links point at it.
    let components: Vec<Component> = canonical.components().collect();
    for (keg, cask) in [("Cellar", false), ("Caskroom", true)] {
        if let Some(ix) = components.iter().position(|c| c.as_os_str() == keg)
            && let Some(Component::Normal(name)) = components.get(ix + 1)
        {
            let prefix: PathBuf = components[..ix].iter().collect();
            let name = name.to_string_lossy().into_owned();
            return if cask {
                InstallMethod::BrewCask {
                    prefix,
                    token: name,
                }
            } else {
                InstallMethod::BrewFormula { prefix, name }
            };
        }
    }
    let known = npm_packages(binary_name(provider));
    let package_at = |ix: usize| -> Option<String> {
        let first = parts.get(ix + 1)?;
        if first.starts_with('@') {
            Some(format!("{first}/{}", parts.get(ix + 2)?))
        } else {
            Some(first.clone())
        }
    };
    let modules: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, part)| *part == "node_modules")
        .map(|(ix, _)| ix)
        .collect();
    if let Some(&last) = modules.last() {
        // A global install is `<prefix>/…/node_modules/<package>`. A package
        // nested inside another (`…/node_modules/wrapper/node_modules/…`) is
        // that package's dependency: `npm install -g` would install a second
        // copy, not update this one. Only a known package for this provider,
        // installed at the top level, is updated by npm.
        return match package_at(last) {
            Some(package) if modules.len() == 1 && known.contains(&package.as_str()) => {
                InstallMethod::Npm { package }
            }
            _ => InstallMethod::Unknown,
        };
    }
    // A Windows npm shim (`codex.cmd`) is a script, not a link: its package
    // sits in `node_modules` beside it.
    let shim = resolved
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1"));
    if shim && let Some(dir) = resolved.parent() {
        for package in known {
            if dir.join("node_modules").join(package).is_dir() {
                return InstallMethod::Npm {
                    package: (*package).into(),
                };
            }
        }
    }
    InstallMethod::Unknown
}

/// The npm packages known to install a binary of this name.
fn npm_packages(binary: &str) -> &'static [&'static str] {
    match binary {
        "claude" => &["@anthropic-ai/claude-code"],
        "codex" => &["@openai/codex"],
        _ => &[],
    }
}

/// What Update does for one provider CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePlan {
    /// The argv to run, when it is known to be this install's own updater.
    pub argv: Option<Vec<String>>,
    /// The command as text (to copy when it is not run), or what to do.
    pub display: String,
    /// Whether `display` is a command, rather than an instruction.
    pub command: bool,
    /// The install method in words, for the hint.
    pub method: &'static str,
}

impl UpdatePlan {
    fn run(argv: Vec<String>, method: &'static str) -> Self {
        Self {
            display: shell_words::join(&argv),
            argv: Some(argv),
            command: true,
            method,
        }
    }
    /// A command to show, never run, shell-quoted from its words.
    fn copy(words: &[&str], method: &'static str) -> Self {
        Self {
            argv: None,
            display: shell_words::join(words),
            command: true,
            method,
        }
    }
}

fn manual(provider: &str) -> UpdatePlan {
    match provider {
        "claude" => UpdatePlan::copy(&["claude", "update"], "an unrecognised method"),
        "codex" => UpdatePlan::copy(
            &["npm", "install", "-g", "@openai/codex@latest"],
            "an unrecognised method",
        ),
        _ => UpdatePlan {
            argv: None,
            display: "Install the latest Antigravity CLI from https://antigravity.google".into(),
            command: false,
            method: "an unrecognised method",
        },
    }
}

/// The update for `provider`'s binary at `resolved`, installed by `method`.
/// `exists` says whether a file exists (the tests pass their own).
pub fn update_plan(
    provider: &str,
    resolved: &Path,
    method: &InstallMethod,
    exists: impl Fn(&Path) -> bool,
) -> UpdatePlan {
    let path = resolved.to_string_lossy().into_owned();
    match method {
        InstallMethod::ClaudeNative if provider == "claude" => {
            UpdatePlan::run(vec![path, "update".into()], "native installer")
        }
        // `claude update` updates an npm install itself, with the npm that
        // installed it.
        InstallMethod::Npm { package }
            if provider == "claude" && package == "@anthropic-ai/claude-code" =>
        {
            UpdatePlan::run(vec![path, "update".into()], "npm global")
        }
        InstallMethod::Npm { package } => {
            // Only the npm beside the binary is known to own its global
            // prefix (nvm, Homebrew node, the official installer). Any other
            // npm could install into a different prefix, so show the command.
            let command = format!("{package}@latest");
            let npm = resolved.parent().and_then(|dir| {
                [if cfg!(windows) { "npm.cmd" } else { "npm" }]
                    .into_iter()
                    .map(|name| dir.join(name))
                    .find(|npm| exists(npm))
            });
            match npm {
                Some(npm) => UpdatePlan::run(
                    vec![
                        npm.to_string_lossy().into_owned(),
                        "install".into(),
                        "-g".into(),
                        command,
                    ],
                    "npm global",
                ),
                None => UpdatePlan::copy(&["npm", "install", "-g", &command], "npm global"),
            }
        }
        InstallMethod::BrewFormula { prefix, name } => {
            brew(prefix, &["upgrade", name], &exists, "Homebrew")
        }
        InstallMethod::BrewCask { prefix, token } => brew(
            prefix,
            &["upgrade", "--cask", token],
            &exists,
            "Homebrew cask",
        ),
        InstallMethod::ClaudeNative | InstallMethod::Unknown => manual(provider),
    }
}

fn brew(
    prefix: &Path,
    args: &[&str],
    exists: &impl Fn(&Path) -> bool,
    method: &'static str,
) -> UpdatePlan {
    let brew = prefix.join("bin").join("brew");
    let mut argv = vec![brew.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    if exists(&brew) {
        UpdatePlan::run(argv, method)
    } else {
        argv[0] = "brew".into();
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        UpdatePlan::copy(&words, method)
    }
}

/// The plan for a binary on this machine: its real file decides the method.
pub fn plan_for(provider: &str, resolved: &Path) -> UpdatePlan {
    let canonical = std::fs::canonicalize(resolved).unwrap_or_else(|_| resolved.to_path_buf());
    let method = detect_install(provider, resolved, &canonical);
    update_plan(provider, resolved, &method, |p| p.is_file())
}

/// The last lines of a command's output, bounded.
pub fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    match kept.char_indices().rev().nth(TAIL_CHARS) {
        Some((cut, _)) => format!("…{}", &kept[cut..]),
        None => kept,
    }
}

/// A command with no terminal to prompt on, in its own process group (Unix)
/// or new process group (Windows), so a stop reaches everything it started.
fn command(program: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(std::env::temp_dir())
        // A CLI found only there may need its interpreter from there too.
        .env("PATH", search_path())
        .env("NO_COLOR", "1");
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command
}

/// Stop `pid` and everything it started: its process group on Unix (the
/// command leads its own, see [`command`]), its process tree on Windows.
async fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid.filter(|pid| *pid > 1) else {
        return;
    };
    #[cfg(unix)]
    {
        if let Ok(group) = i32::try_from(pid) {
            // SAFETY: plain syscall; the group is the one `command` created
            // for this child, whose leader the caller has not reaped yet (or,
            // after it exited, whose members still hold the group id).
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        let mut kill = tokio::process::Command::new("taskkill");
        kill.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = kill.status().await;
    }
}

async fn read_all<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> String {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut bytes).await;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A finished command.
struct Ran {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

enum RunError {
    Start(std::io::Error),
    TimedOut,
}

/// Runs `command` (built by [`command`]) for at most `limit`. On timeout its
/// whole process group or tree is stopped and the leader reaped before this
/// returns, so nothing it started keeps running. Children left behind by a
/// leader that exited are given `grace` to release its output, then stopped.
async fn run_bounded(
    mut command: tokio::process::Command,
    limit: Duration,
    grace: Duration,
) -> Result<Ran, RunError> {
    let mut child = command.spawn().map_err(RunError::Start)?;
    let pid = child.id();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let mut output = tokio::spawn(async move { tokio::join!(read_all(stdout), read_all(stderr)) });
    let failure = match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => Err(RunError::Start(error)),
        Err(_) => Err(RunError::TimedOut),
    };
    let status = match failure {
        Ok(status) => status,
        Err(failure) => {
            kill_tree(pid).await;
            let _ = child.wait().await;
            if tokio::time::timeout(grace, &mut output).await.is_err() {
                output.abort();
            }
            return Err(failure);
        }
    };
    let (stdout, stderr) = match tokio::time::timeout(grace, &mut output).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => {
            kill_tree(pid).await;
            match tokio::time::timeout(grace, &mut output).await {
                Ok(joined) => joined.unwrap_or_default(),
                Err(_) => {
                    output.abort();
                    Default::default()
                }
            }
        }
    };
    Ok(Ran {
        status,
        stdout,
        stderr,
    })
}

/// `<path> --version`, parsed. A shim's own children (a `.cmd` shim's node,
/// a wrapper script's CLI) are stopped with it on timeout.
pub async fn probe_version(path: &Path) -> Result<String, String> {
    let mut probe = command(&path.to_string_lossy());
    probe.arg("--version").kill_on_drop(true);
    let output = match run_bounded(probe, VERSION_TIMEOUT, Duration::from_secs(1)).await {
        Ok(output) => output,
        Err(RunError::TimedOut) => return Err("`--version` did not answer in time".to_owned()),
        Err(RunError::Start(e)) => return Err(format!("Couldn't run it: {e}")),
    };
    if !output.status.success() {
        let detail = tail(if output.stderr.trim().is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(format!("`--version` failed ({}): {detail}", output.status));
    }
    parse_version(&output.stdout)
        .or_else(|| parse_version(&output.stderr))
        .ok_or_else(|| "`--version` printed no version".to_owned())
}

/// Whether this process runs elevated, when an update would run elevated
/// too: root's effective uid on Unix, an elevated token on Windows. An
/// unanswerable Windows query counts as elevated.
fn elevated() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle needs no closing; `token` is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return true;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut written = 0u32;
        // SAFETY: the buffer is a TOKEN_ELEVATION of the size passed.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&raw mut elevation).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut written,
            )
        };
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        ok == 0 || elevation.TokenIsElevated != 0
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

/// Set while an update's process is running, across every provider CLI.
static UPDATING: AtomicBool = AtomicBool::new(false);

/// The one running update's claim on a slot; released when dropped.
struct Claim(&'static AtomicBool);
impl Claim {
    fn take(slot: &'static AtomicBool) -> Option<Self> {
        (!slot.swap(true, Ordering::AcqRel)).then_some(Self(slot))
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Runs an update plan's argv to completion. `Ok` carries the output's tail;
/// `Err` the reason, ending with the tail of stderr. Never elevates: it
/// refuses `sudo`-like programs and a process already running elevated, and
/// gives the command no terminal to prompt on. Only one update runs at a
/// time, and it holds that turn until its process tree is gone.
pub async fn run_update(argv: &[String]) -> Result<String, String> {
    run_update_with(argv, elevated(), &UPDATING, UPDATE_TIMEOUT).await
}

async fn run_update_with(
    argv: &[String],
    elevated: bool,
    slot: &'static AtomicBool,
    limit: Duration,
) -> Result<String, String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| "There is no update command for this install.".to_owned())?;
    let name = Path::new(program)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or(program)
        .to_ascii_lowercase();
    if ELEVATORS.contains(&name.as_str()) {
        return Err("Updates never run with elevated privileges.".into());
    }
    if elevated {
        return Err(if cfg!(windows) {
            "Workspacer is running as administrator, so it won't run updates. Run the command yourself."
        } else {
            "Workspacer is running as root, so it won't run updates. Run the command yourself."
        }
        .into());
    }
    let claim = Claim::take(slot).ok_or_else(|| {
        "Another provider CLI update is still running. Try again when it finishes.".to_owned()
    })?;
    let mut child = command(program);
    // A window closing mid-update must not kill npm half way through: the
    // run is its own task, which keeps the claim until the process is reaped.
    child.args(args).kill_on_drop(false);
    let run = tokio::spawn(async move {
        let _claim = claim;
        run_bounded(child, limit, DRAIN_GRACE).await
    });
    let output = match run.await {
        Ok(Ok(output)) => output,
        Ok(Err(RunError::TimedOut)) => {
            return Err(format!(
                "The update was still running after {}, so it was stopped.",
                minutes(limit)
            ));
        }
        Ok(Err(RunError::Start(e))) => return Err(format!("Couldn't start `{program}`: {e}")),
        Err(e) => return Err(format!("The update stopped unexpectedly: {e}")),
    };
    if output.status.success() {
        Ok(tail(if output.stdout.trim().is_empty() {
            &output.stderr
        } else {
            &output.stdout
        }))
    } else {
        let detail = tail(if output.stderr.trim().is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        Err(format!("The update failed ({}).\n{detail}", output.status))
    }
}

fn minutes(limit: Duration) -> String {
    match limit.as_secs() / 60 {
        0 => format!("{} seconds", limit.as_secs_f32()),
        1 => "1 minute".into(),
        n => format!("{n} minutes"),
    }
}

/// One Settings row per provider CLI. `checks` is the hub's `launch.providers`
/// (its host's view, by its spawn rule); `local` says that host is this
/// machine, so the binary it reports is validated, versioned and given an
/// update plan here.
pub async fn report(checks: &Value, local: bool) -> Value {
    use serde_json::json;
    let home = home_dir();
    let rows = PROVIDERS.iter().map(|provider| {
        let home = home.clone();
        async move {
            let row = hub_row(checks, provider);
            let saved = saved_override(row);
            let source = hub_source(row);
            if !local {
                let path = hub_path(row);
                return json!({
                    "provider": provider,
                    "customBin": saved,
                    "local": false,
                    "autoPath": if source == Source::Detected { path } else { None },
                    "resolvedPath": path,
                    "source": source.as_str(),
                    "envVar": env_var(provider),
                    "error": match (source, path) {
                        (Source::Override, None) => Some("The hub's machine has no file at that path."),
                        (Source::Environment, None) => Some("The hub's machine has no file there."),
                        _ => None,
                    },
                    "update": manual_json(provider),
                });
            }
            let resolution = resolve(provider, row, home.as_deref());
            let auto = match (resolution.source, &resolution.path) {
                (Source::Detected, Some(path)) => Some(path.clone()),
                _ => auto_detect(provider),
            };
            let (version, version_error, update) = match &resolution.path {
                Some(path) => {
                    let plan = plan_for(provider, path);
                    let (version, error) = match probe_version(path).await {
                        Ok(version) => (Some(version), None),
                        Err(error) => (None, Some(error)),
                    };
                    (version, error, plan_json(&plan))
                }
                None => (None, None, manual_json(provider)),
            };
            json!({
                "provider": provider,
                "customBin": saved,
                "local": true,
                "autoPath": auto,
                "resolvedPath": resolution.path,
                "source": resolution.source.as_str(),
                "envVar": env_var(provider),
                "error": resolution.error,
                "version": version,
                "versionError": version_error,
                "update": update,
            })
        }
    });
    Value::Array(futures_util::future::join_all(rows).await)
}

fn plan_json(plan: &UpdatePlan) -> Value {
    serde_json::json!({
        "runnable": plan.argv.is_some(),
        "display": plan.display,
        "command": plan.command,
        "method": plan.method,
    })
}

fn manual_json(provider: &str) -> Value {
    plan_json(&manual(provider))
}

/// Settings' Update for `provider`, on this machine: updates the binary the
/// hub reports it runs (`checks`, its `launch.providers`), once that path
/// validates here, and reads the version again. `Err` is the sentence to show.
pub async fn update(provider: &str, checks: &Value) -> Result<Value, String> {
    if !PROVIDERS.contains(&provider) {
        return Err("Unknown provider.".into());
    }
    let resolution = resolve(provider, hub_row(checks, provider), home_dir().as_deref());
    let path = match (resolution.path, resolution.error) {
        (Some(path), _) => path,
        (None, Some(error)) => return Err(format!("The binary path can't run: {error}")),
        (None, None) => return Err("It isn't installed on this machine.".into()),
    };
    let plan = plan_for(provider, &path);
    let Some(argv) = plan.argv else {
        return Err(format!(
            "Workspacer can't tell how this copy was installed, so it won't guess. {}",
            if plan.command {
                format!("Run `{}` yourself.", plan.display)
            } else {
                format!("{}.", plan.display)
            }
        ));
    };
    let before = probe_version(&path).await.ok();
    let output = run_update(&argv).await?;
    let after = probe_version(&path).await.ok();
    Ok(serde_json::json!({
        "provider": provider,
        "command": plan.display,
        "before": before,
        "after": after,
        "output": output,
    }))
}

/// The npm package whose dist-tags name `provider`'s newest release; `None`
/// for a CLI with no public release feed (Antigravity).
pub fn release_package(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("@anthropic-ai/claude-code"),
        "codex" => Some("@openai/codex"),
        _ => None,
    }
}

/// The channel Claude Code updates itself on: `autoUpdatesChannel` in its
/// `settings.json` (`stable` or `latest`, the default). Every profile that
/// shares assets reads the same file; a separate one updates the same binary,
/// so the default config root decides.
pub fn claude_channel(config_root: Option<&Path>) -> &'static str {
    let channel = config_root
        .and_then(|root| std::fs::read_to_string(root.join("settings.json")).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|settings| settings["autoUpdatesChannel"].as_str().map(str::to_owned));
    match channel.as_deref() {
        Some("stable") => "stable",
        _ => "latest",
    }
}

/// Claude Code's default config root on this machine.
fn claude_config_root(home: Option<&Path>) -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => Some(normalize(&dir.to_string_lossy(), home)),
        None => home.map(|home| home.join(".claude")),
    }
}

/// `(major, minor, patch)` and whether it is a pre-release, from a version
/// as [`parse_version`] gives it.
fn release_key(version: &str) -> Option<((u64, u64, u64), bool)> {
    let (core, pre) = match version.split_once(['-', '+']) {
        Some((core, rest)) => (core, !rest.is_empty()),
        None => (version, false),
    };
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let key = (
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    );
    Some((key, pre))
}

/// Whether `latest` is a newer release than `installed`. Anything either side
/// that isn't a version says no, so a notice never rests on a guess.
pub fn newer(installed: &str, latest: &str) -> bool {
    match (release_key(installed), release_key(latest)) {
        (Some((have, have_pre)), Some((next, next_pre))) => {
            next > have || (next == have && have_pre && !next_pre)
        }
        _ => false,
    }
}

/// How long the release feed may take.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(15);

/// `package`'s dist-tags from the npm registry.
async fn dist_tags(package: &str) -> Result<Value, String> {
    let url = format!(
        "https://registry.npmjs.org/-/package/{}/dist-tags",
        package.replace('/', "%2F")
    );
    let client = reqwest::Client::builder()
        .user_agent("Workspacer-Native")
        .timeout(RELEASE_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("the npm registry answered {}", response.status()));
    }
    response.json().await.map_err(|e| e.to_string())
}

/// One release row: what is installed against what `tags` says is newest on
/// `channel` (falling back to `latest` when the channel has no tag).
pub fn release_row(
    provider: &str,
    installed: Option<String>,
    channel: &str,
    tags: Result<Value, String>,
) -> Value {
    let (latest, error) = match tags {
        Ok(tags) => {
            let tag = tags[channel].as_str().or(tags["latest"].as_str());
            match tag {
                Some(tag) => (Some(tag.to_owned()), None),
                None => (
                    None,
                    Some("the release feed names no latest version".to_owned()),
                ),
            }
        }
        Err(error) => (None, Some(error)),
    };
    serde_json::json!({
        "provider": provider,
        "installed": installed,
        "latest": latest,
        "channel": channel,
        "error": error,
    })
}

/// The newest release of each provider CLI installed on this machine,
/// beside the installed version (read again, so a CLI that updated itself
/// in the background never shows as behind). `checks` is the hub's
/// `launch.providers`, so this compares exactly the binary Update would
/// update. Providers with no binary here, or no release feed, are left out.
pub async fn releases(checks: &Value) -> Value {
    let home = home_dir();
    let rows = PROVIDERS.iter().filter_map(|provider| {
        let package = release_package(provider)?;
        let path = resolve(provider, hub_row(checks, provider), home.as_deref()).path?;
        let channel = match *provider {
            "claude" => claude_channel(claude_config_root(home.as_deref()).as_deref()),
            _ => "latest",
        };
        Some(async move {
            let (installed, tags) =
                futures_util::future::join(probe_version(&path), dist_tags(package)).await;
            release_row(provider, installed.ok(), channel, tags)
        })
    });
    Value::Array(futures_util::future::join_all(rows).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_release_is_newer_only_when_it_is_a_later_version() {
        assert!(newer("2.1.345", "2.1.351"));
        assert!(newer("2.1.9", "2.1.10"), "numeric, not text, order");
        assert!(newer("2.1.351-beta.1", "2.1.351"));
        assert!(!newer("2.1.351", "2.1.351"));
        assert!(
            !newer("2.1.352", "2.1.351"),
            "ahead of the channel is not behind"
        );
        assert!(!newer("2.1.351", "2.1.351-beta.1"));
        assert!(!newer("unknown", "2.1.351"));
        assert!(!newer("2.1.351", "next"));
    }

    #[test]
    fn claude_follows_its_own_update_channel() {
        let dir = Scratch::new();
        assert_eq!(claude_channel(Some(dir.path())), "latest");
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"autoUpdatesChannel":"stable"}"#,
        )
        .unwrap();
        assert_eq!(claude_channel(Some(dir.path())), "stable");
        std::fs::write(dir.path().join("settings.json"), "not json").unwrap();
        assert_eq!(claude_channel(Some(dir.path())), "latest");
        assert_eq!(claude_channel(None), "latest");
        assert_eq!(release_package("claude"), Some("@anthropic-ai/claude-code"));
        assert_eq!(release_package("antigravity"), None);
    }

    #[test]
    fn a_release_row_reads_the_channel_tag_and_says_why_it_has_none() {
        let tags = json!({"stable":"2.1.345","latest":"2.1.351"});
        let row = release_row("claude", Some("2.1.340".into()), "stable", Ok(tags.clone()));
        assert_eq!(row["latest"], "2.1.345");
        assert_eq!(row["channel"], "stable");
        assert!(row["error"].is_null());
        // A channel with no tag of its own falls back to `latest`.
        let row = release_row("codex", None, "beta-less", Ok(tags));
        assert_eq!(row["latest"], "2.1.351");
        assert!(row["installed"].is_null());
        let row = release_row("codex", None, "latest", Ok(json!({})));
        assert!(row["latest"].is_null());
        assert!(row["error"].as_str().is_some());
        let row = release_row(
            "codex",
            Some("1.0.0".into()),
            "latest",
            Err("offline".into()),
        );
        assert_eq!(row["error"], "offline");
    }

    /// A fresh folder removed on drop.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            use std::sync::atomic::AtomicUsize;
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "wks-provider-cli-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn program(dir: &Path, stem: &str) -> PathBuf {
        let name = if cfg!(windows) {
            format!("{stem}.cmd")
        } else {
            stem.to_owned()
        };
        script(dir, &name, "")
    }

    /// Settings shows, probes and updates what the hub says its spawns run,
    /// never what this process's own `PATH` would give: an environment
    /// override (`WKS_CLAUDE_BIN`) included.
    #[test]
    fn the_hub_reported_binary_is_what_settings_runs() {
        let dir = Scratch::new();
        let custom = program(dir.path(), "claude");
        let from_env = program(dir.path(), "claude-env");
        let saved = custom.to_string_lossy();
        let chosen = resolve(
            "claude",
            Some(&json!({"customBin":saved,"found":true,"resolvedPath":saved,"source":"override"})),
            None,
        );
        assert_eq!(
            (chosen.source, chosen.path.as_deref(), chosen.error),
            (Source::Override, Some(custom.as_path()), None)
        );
        let env = resolve(
            "claude",
            Some(
                &json!({"customBin":"","found":true,"resolvedPath":from_env,"source":"environment"}),
            ),
            None,
        );
        assert_eq!(
            (env.source, env.path.as_deref()),
            (Source::Environment, Some(from_env.as_path()))
        );
        let unset = resolve(
            "claude",
            Some(&json!({"customBin":"","found":false,"resolvedPath":null,"source":"environment"})),
            None,
        );
        assert_eq!(unset.path, None);
        assert_eq!(
            unset.error.as_deref(),
            Some("WKS_CLAUDE_BIN names nothing the hub can find.")
        );
        // An older hub without `source`: read from the override and `found`.
        let detected = resolve(
            "claude",
            Some(&json!({"customBin":"","found":true,"resolvedPath":saved})),
            None,
        );
        assert_eq!(detected.source, Source::Detected);
        assert_eq!(detected.path.as_deref(), Some(custom.as_path()));
        let missing = resolve("claude", Some(&json!({"found":false})), None);
        assert_eq!((missing.source, missing.path), (Source::Missing, None));
        assert_eq!(resolve("claude", None, None).source, Source::Missing);
    }

    #[test]
    fn an_invalid_override_is_rejected_not_replaced_by_path() {
        let dir = Scratch::new();
        let missing = dir.path().join("nope");
        let elsewhere = program(dir.path(), "codex");
        let rejected = resolve(
            "codex",
            Some(&json!({"customBin":missing,"found":false,"source":"override"})),
            None,
        );
        assert_eq!((rejected.source, rejected.path), (Source::Override, None));
        assert_eq!(
            rejected.error.as_deref(),
            Some("Nothing exists at that path.")
        );
        // The hub reporting a file that does not validate here is refused too.
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        let unrunnable = resolve(
            "codex",
            Some(&json!({"customBin":"","found":true,"resolvedPath":plain,"source":"path"})),
            None,
        );
        assert_eq!(unrunnable.path, None);
        assert!(unrunnable.error.unwrap().contains("isn't"));
        // A valid override the hub cannot find is not swapped for another.
        let unseen = resolve(
            "codex",
            Some(&json!({"customBin":elsewhere,"found":false,"source":"override"})),
            None,
        );
        assert_eq!(unseen.path, None);
        assert!(unseen.error.is_some());
        assert_eq!(
            validate(&dir.path().to_string_lossy(), None).unwrap_err(),
            "That path is a folder, not a program."
        );
        assert!(
            validate("bin/claude", None)
                .unwrap_err()
                .starts_with("Use a full path")
        );
        assert!(validate("  ", None).is_err());
        assert!(
            validate(&plain.to_string_lossy(), None)
                .unwrap_err()
                .contains("isn't")
        );
    }

    #[test]
    fn a_home_relative_override_is_expanded() {
        let home = Scratch::new();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let name = if cfg!(windows) { "agy.exe" } else { "agy" };
        let agy = script(&bin, name, "");
        let typed = format!("~/bin/{name}");
        assert_eq!(validate(&typed, Some(home.path())), Ok(agy));
        // Only `~/` (and `~\` on Windows) is the home folder.
        for kept in ["~", "~user/bin/agy"] {
            assert_eq!(
                normalize_for(kept, Some(home.path()), false),
                Path::new(kept)
            );
        }
        assert_eq!(
            normalize_for("~\\bin\\agy", Some(home.path()), false),
            Path::new("~\\bin\\agy")
        );
        assert_eq!(
            normalize_for("~\\bin\\agy.exe", Some(home.path()), true),
            home.path().join("bin\\agy.exe")
        );
    }

    #[test]
    fn path_search_matches_the_hubs() {
        let dir = Scratch::new();
        script(dir.path(), "agy", "");
        let search = std::env::join_paths([Path::new(""), dir.path()]).unwrap();
        assert_eq!(
            find_on_path("antigravity", &search, false),
            Some(dir.path().join("agy"))
        );
        assert_eq!(find_on_path("codex", &search, false), None);
    }

    /// Settings explains what the hub and engine will run, so its detection,
    /// `~/` handling and variable names must agree with the one launch rule
    /// they share (`claudemon::harness_bin`), and what it shows for a hub row
    /// must be what that rule runs.
    #[cfg(feature = "rust-hub")]
    #[test]
    fn detection_and_precedence_agree_with_the_shared_launch_rule() {
        use claudemon::harness_bin;
        let first = Scratch::new();
        let second = Scratch::new();
        script(first.path(), "agy", "");
        script(second.path(), "codex", "");
        script(second.path(), "codex.cmd", "");
        script(second.path(), "claude.exe", "");
        let search = std::env::join_paths([Path::new(""), first.path(), second.path()]).unwrap();
        // A program on this OS: Windows only runs a saved override with a
        // program extension, and Settings refuses anything else.
        let override_path = program(second.path(), "custom-cli");
        for provider in PROVIDERS {
            assert_eq!(binary_name(provider), harness_bin::binary_name(provider));
            assert_eq!(env_var(provider), harness_bin::env_var(provider));
            for windows in [false, true] {
                assert_eq!(
                    find_on_path(provider, &search, windows),
                    harness_bin::find_on_path(provider, &search, windows),
                    "{provider} windows={windows}"
                );
            }
        }
        assert_eq!(home_dir(), harness_bin::home_dir());
        let home = Path::new("/home/u");
        for windows in [false, true] {
            for typed in ["~/bin/x", "~", "~user/x", "~\\bin\\x", "/abs/x", " ~/pad "] {
                assert_eq!(
                    normalize_for(typed, Some(home), windows),
                    PathBuf::from(harness_bin::expand_home(typed.trim(), Some(home), windows)),
                    "{typed:?} windows={windows}"
                );
            }
        }
        // What Settings shows for the hub's own row is what a spawn runs.
        let saved = override_path.to_string_lossy();
        let config = json!({"agents":{"binaries":{"codex":saved}}});
        let checks = workspacer_hub::services::models::check_all(&config);
        let shown = resolve("codex", hub_row(&checks, "codex"), None).path;
        assert_eq!(
            shown.map(|p| p.to_string_lossy().into_owned()),
            Some(workspacer_hub::services::models::resolve_spawn_binary(
                "codex", &config
            ))
        );
    }

    #[test]
    fn versions_parse_from_each_provider_cli_banner() {
        for (text, version) in [
            ("2.1.3 (Claude Code)\n", "2.1.3"),
            ("codex-cli 0.46.0", "0.46.0"),
            ("agy version v1.4.0-beta.2, build abc", "1.4.0-beta.2"),
            ("Antigravity 1.11", "1.11"),
            ("version 0.153.4+local.", "0.153.4+local"),
            // A dangling separator is not part of the version.
            ("tool 1.2.3-", "1.2.3"),
            ("tool 1.2.3-beta-", "1.2.3-beta"),
            ("tool 1.2.3+ (dev)", "1.2.3"),
            // A lone number is a version when no dotted one is printed.
            ("agy 7", "7"),
            ("agy v12\n", "12"),
            ("agy 7-rc1", "7-rc1"),
            ("build 7 of agy 1.4", "1.4"),
        ] {
            assert_eq!(parse_version(text).as_deref(), Some(version), "{text:?}");
        }
        for text in ["", "codex", "v", "abc123", "7x", "-"] {
            assert_eq!(parse_version(text), None, "{text:?}");
        }
    }

    #[test]
    fn install_methods_map_to_their_own_update_command() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;
        let plan =
            |provider: &str, resolved: &str, canonical: &str, exists: &dyn Fn(&Path) -> bool| {
                let method = detect_install(provider, Path::new(resolved), Path::new(canonical));
                update_plan(provider, Path::new(resolved), &method, exists)
            };

        // Claude's native installer and an npm Claude: Claude's own updater.
        let native = plan(
            "claude",
            "/home/u/.local/bin/claude",
            "/home/u/.local/share/claude/versions/2.1.3",
            &no,
        );
        assert_eq!(
            native.argv,
            Some(vec!["/home/u/.local/bin/claude".into(), "update".into()])
        );
        let npm_claude = plan(
            "claude",
            "/usr/local/bin/claude",
            "/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            &no,
        );
        assert_eq!(npm_claude.display, "/usr/local/bin/claude update");

        // npm Codex: the npm beside it, which owns that global prefix.
        let nvm = "/home/u/.nvm/versions/node/v22.1.0/bin";
        let codex = plan(
            "codex",
            &format!("{nvm}/codex"),
            "/home/u/.nvm/versions/node/v22.1.0/lib/node_modules/@openai/codex/bin/codex.js",
            &yes,
        );
        assert_eq!(
            codex.argv,
            Some(vec![
                // The npm beside it, joined the way this OS joins paths.
                Path::new(nvm)
                    .join(if cfg!(windows) { "npm.cmd" } else { "npm" })
                    .to_string_lossy()
                    .into_owned(),
                "install".into(),
                "-g".into(),
                "@openai/codex@latest".into()
            ])
        );
        // ...and no npm beside it: the command to copy, nothing run.
        let elsewhere = plan(
            "codex",
            "/home/u/.npm-global/bin/codex",
            "/home/u/.npm-global/lib/node_modules/@openai/codex/bin/codex.js",
            &no,
        );
        assert_eq!(elsewhere.argv, None);
        assert_eq!(elsewhere.display, "npm install -g @openai/codex@latest");

        // A copy nested inside another package is that package's dependency,
        // and an unknown package is not this provider's: never `npm -g` them.
        for canonical in [
            "/usr/lib/node_modules/wrapper/node_modules/@openai/codex/bin/codex.js",
            "/usr/lib/node_modules/.pnpm/x/node_modules/@openai/codex/bin/codex.js",
            "/usr/lib/node_modules/wrapper/bin/codex.js",
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        ] {
            assert_eq!(
                detect_install("codex", Path::new("/usr/bin/codex"), Path::new(canonical)),
                InstallMethod::Unknown,
                "{canonical}"
            );
            let unknown = plan("codex", "/usr/bin/codex", canonical, &yes);
            assert_eq!(unknown.argv, None, "{canonical}");
            assert_eq!(unknown.display, "npm install -g @openai/codex@latest");
        }
        assert_eq!(
            detect_install(
                "antigravity",
                Path::new("/usr/bin/agy"),
                Path::new("/usr/lib/node_modules/agy/bin/agy")
            ),
            InstallMethod::Unknown
        );

        // A copied command is shell-quoted from its words.
        let quoted = update_plan(
            "codex",
            Path::new("/x/codex"),
            &InstallMethod::Npm {
                package: "odd name;rm".into(),
            },
            no,
        );
        assert_eq!(quoted.display, "npm install -g 'odd name;rm@latest'");

        // Homebrew formula and cask: that prefix's brew.
        let formula = plan(
            "codex",
            "/opt/homebrew/bin/codex",
            "/opt/homebrew/Cellar/codex/0.46.0/bin/codex",
            &yes,
        );
        assert_eq!(
            formula.argv,
            Some(vec![
                // That prefix's brew. The prefix is rebuilt from the keg
                // path's components, so it is joined the way this OS joins.
                Path::new("/opt/homebrew")
                    .components()
                    .collect::<PathBuf>()
                    .join("bin")
                    .join("brew")
                    .to_string_lossy()
                    .into_owned(),
                "upgrade".into(),
                "codex".into()
            ])
        );
        let cask = plan(
            "claude",
            "/usr/local/bin/claude",
            "/usr/local/Caskroom/claude-code/2.1.3/claude",
            &no,
        );
        assert_eq!(cask.argv, None, "no brew at that prefix: copy only");
        assert_eq!(cask.display, "brew upgrade --cask claude-code");

        // Unrecognised layouts are never guessed.
        for (provider, shown, command) in [
            ("claude", "claude update", true),
            ("codex", "npm install -g @openai/codex@latest", true),
            (
                "antigravity",
                "Install the latest Antigravity CLI from https://antigravity.google",
                false,
            ),
        ] {
            let unknown = plan(provider, "/opt/x/bin/tool", "/opt/x/bin/tool", &yes);
            assert_eq!(unknown.argv, None, "{provider}");
            assert_eq!(
                (unknown.display.as_str(), unknown.command),
                (shown, command)
            );
        }
    }

    /// Root is the effective uid, not who owns a file in a shared temp
    /// folder: a file another user planted at the old probe's name changes
    /// nothing, and nothing is written there.
    #[cfg(unix)]
    #[test]
    fn elevation_is_the_effective_uid_not_a_temp_file() {
        let planted = std::env::temp_dir().join(format!(".wks-uid-{}", std::process::id()));
        std::fs::write(&planted, b"planted").unwrap();
        let expected = unsafe { libc::geteuid() } == 0;
        assert_eq!(elevated(), expected);
        assert_eq!(std::fs::read(&planted).unwrap(), b"planted");
        std::fs::remove_file(&planted).unwrap();
        assert_eq!(elevated(), expected);
        assert!(!planted.exists(), "the check creates no file");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_and_update_run_the_resolved_binary_without_a_terminal() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        let dir = Scratch::new();
        let cli = script(
            dir.path(),
            "codex",
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'codex-cli 0.46.0'; exit 0; }\nread -r line && exit 3\necho step one >&2\necho 'EACCES: permission denied' >&2\nexit 1\n",
        );
        let run = |argv: Vec<String>, elevated: bool| async move {
            run_update_with(&argv, elevated, &SLOT, UPDATE_TIMEOUT).await
        };
        assert_eq!(probe_version(&cli).await.as_deref(), Ok("0.46.0"));
        let failed = run(
            vec![cli.to_string_lossy().into_owned(), "update".into()],
            false,
        )
        .await
        .unwrap_err();
        assert!(
            failed.ends_with("step one\nEACCES: permission denied"),
            "{failed}"
        );
        let ok = vec![
            script(dir.path(), "ok", "#!/bin/sh\necho updated to 0.47.0\n")
                .to_string_lossy()
                .into_owned(),
        ];
        assert_eq!(
            run(ok.clone(), false).await.as_deref(),
            Ok("updated to 0.47.0")
        );
        assert!(
            run(ok, true).await.unwrap_err().contains("running as root"),
            "an elevated app never runs an update"
        );
        assert!(
            run(vec!["/usr/bin/sudo".into(), "npm".into()], false)
                .await
                .is_err()
        );
        assert!(run(vec![], false).await.is_err());
        assert!(!SLOT.load(Ordering::Acquire), "every run released its turn");
    }

    /// Whether `pid` is gone (or only a zombie waiting for its reaper).
    #[cfg(target_os = "linux")]
    fn gone(pid: i32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|s| s.trim_start().starts_with('Z'))
        })
    }

    #[cfg(target_os = "linux")]
    async fn wait_gone(pid: i32) -> bool {
        for _ in 0..100 {
            if gone(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// A hung update is stopped with everything it started (npm's own
    /// children, a shim's node), and only then is the next update allowed;
    /// while one runs, a second, for any provider CLI, is refused.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_hung_update_is_stopped_with_its_children_and_holds_the_only_turn() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        let dir = Scratch::new();
        let pids = dir.path().join("pids");
        let hung = script(
            dir.path(),
            "npm",
            &format!(
                "#!/bin/sh\nsleep 300 &\necho $! > '{}'\nexec sleep 300\n",
                pids.display()
            ),
        );
        let argv = vec![hung.to_string_lossy().into_owned(), "install".into()];
        let first = {
            let argv = argv.clone();
            tokio::spawn(async move {
                run_update_with(&argv, false, &SLOT, Duration::from_millis(1500)).await
            })
        };
        for _ in 0..100 {
            // The shell creates the file before it writes the line into it.
            if std::fs::read_to_string(&pids).is_ok_and(|text| text.ends_with('\n')) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let grandchild: i32 = std::fs::read_to_string(&pids)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let second = run_update_with(&argv, false, &SLOT, Duration::from_secs(1)).await;
        assert!(
            second.unwrap_err().contains("Another provider CLI update"),
            "one update at a time"
        );
        let stopped = first.await.unwrap().unwrap_err();
        assert!(stopped.contains("still running"), "{stopped}");
        assert!(
            wait_gone(grandchild).await,
            "the update's child was stopped too"
        );
        assert!(
            !SLOT.load(Ordering::Acquire),
            "the turn is released once reaped"
        );
    }

    /// `--version` through a shim that hangs: the shim's own child is
    /// stopped with it, not left running.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_hung_version_probe_stops_the_shims_child() {
        let dir = Scratch::new();
        let pids = dir.path().join("pids");
        let shim = script(
            dir.path(),
            "codex",
            &format!(
                "#!/bin/sh\nsleep 300 &\necho $! > '{}'\nwait\n",
                pids.display()
            ),
        );
        let mut probe = command(&shim.to_string_lossy());
        probe.arg("--version");
        let result = run_bounded(probe, Duration::from_millis(700), Duration::from_secs(1)).await;
        assert!(matches!(result, Err(RunError::TimedOut)));
        let grandchild: i32 = std::fs::read_to_string(&pids)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(wait_gone(grandchild).await);
    }

    /// A leader that exits while a child it left behind still holds the
    /// output open finishes after the grace period, with that child stopped.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn children_left_behind_do_not_hold_a_finished_command() {
        let dir = Scratch::new();
        let pids = dir.path().join("pids");
        let leaver = script(
            dir.path(),
            "leaver",
            &format!(
                "#!/bin/sh\nsleep 300 &\necho $! > '{}'\necho done\n",
                pids.display()
            ),
        );
        let ran = run_bounded(
            command(&leaver.to_string_lossy()),
            Duration::from_secs(20),
            Duration::from_millis(300),
        )
        .await;
        let Ok(ran) = ran else {
            panic!("the leader finished")
        };
        assert!(ran.status.success());
        let grandchild: i32 = std::fs::read_to_string(&pids)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(wait_gone(grandchild).await);
    }

    #[test]
    fn tails_are_bounded() {
        let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let kept = tail(&long);
        assert!(kept.starts_with("line 28") && kept.ends_with("line 39"));
        assert!(tail(&"x".repeat(5_000)).chars().count() <= TAIL_CHARS + 2);
    }
}
