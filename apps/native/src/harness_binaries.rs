//! Where each harness CLI lives, which version it is, and how to update it.
//!
//! The location override is the hub's shared `agents.binaries.<provider>`
//! (the same key `config.yaml` and the desktop app's Settings write). The hub
//! reads it for every spawn, keep-warm launch and one-shot completion, and
//! hands it to the engine for its own probes (the model picker's
//! `providers.listModels`, account usage), all by one rule
//! (`services/claudemon/src/harness_bin.rs`, which a test here cross-checks
//! against this module's detection), so this module
//! never decides what the hub runs: it validates a path before it is saved,
//! explains what auto-detection would find, and probes and updates the binary
//! when the hub runs on this machine.
//!
//! An update only ever runs the harness's own mechanism for the way it was
//! installed (detected from the resolved file's real location): `claude
//! update`, `npm install -g <package>@latest` with the npm that owns that
//! global prefix, or `brew upgrade`. Anything else is shown as text to copy,
//! never guessed. Nothing here elevates privileges.
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// The harnesses Settings has a tab for.
pub const HARNESSES: [&str; 3] = ["claude", "codex", "antigravity"];

/// How long `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an update may take before it is abandoned.
pub const UPDATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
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

/// [`find_on_path`] against this process's `PATH`.
pub fn auto_detect(provider: &str) -> Option<PathBuf> {
    find_on_path(
        provider,
        &std::env::var_os("PATH").unwrap_or_default(),
        cfg!(windows),
    )
}

/// The user's home folder, for `~/` in a typed path.
pub fn home_dir() -> Option<PathBuf> {
    directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

/// A typed path as the hub should store it: trimmed, with a leading `~`
/// expanded (the hub does not expand it).
pub fn normalize(raw: &str, home: Option<&Path>) -> PathBuf {
    let raw = raw.trim();
    match (raw.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_path_buf(),
        (Some(rest), Some(home)) if rest.starts_with(['/', '\\']) => {
            home.join(rest.trim_start_matches(['/', '\\']))
        }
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

/// Where a harness's binary came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `agents.binaries.<provider>` names it.
    Override,
    /// Found on `PATH`.
    Detected,
    /// No override and nothing on `PATH`.
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// What runs: the override when it is valid, else what `PATH` gives.
    pub path: Option<PathBuf>,
    pub source: Source,
    /// Why the saved override can't run, when it can't.
    pub error: Option<String>,
}

/// The binary a harness resolves to: a saved override beats auto-detection,
/// an empty one means auto-detect. An override that no longer validates is
/// reported (the hub would try it as written and fail), never silently
/// replaced by what `PATH` has.
pub fn resolve(saved: &str, detected: Option<PathBuf>, home: Option<&Path>) -> Resolution {
    if !saved.trim().is_empty() {
        return match validate(saved, home) {
            Ok(path) => Resolution {
                path: Some(path),
                source: Source::Override,
                error: None,
            },
            Err(error) => Resolution {
                path: None,
                source: Source::Override,
                error: Some(error),
            },
        };
    }
    Resolution {
        source: if detected.is_some() {
            Source::Detected
        } else {
            Source::Missing
        },
        path: detected,
        error: None,
    }
}

/// The version in a CLI's `--version` output: the first dotted number, with
/// any pre-release or build suffix (`2.1.3 (Claude Code)`, `codex-cli
/// 0.46.0`, `v1.4.0-beta.2`).
pub fn parse_version(text: &str) -> Option<String> {
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '"')) {
        let word = word.trim_start_matches(|c: char| !c.is_ascii_digit());
        let core_len = word
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(word.len());
        let core = word[..core_len].trim_end_matches('.');
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
            continue;
        }
        let rest = &word[core.len()..];
        let suffix = match rest.chars().next() {
            Some('-' | '+') => rest
                .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.')))
                .next()
                .unwrap_or("")
                .trim_end_matches('.'),
            _ => "",
        };
        return Some(format!("{core}{suffix}"));
    }
    None
}

/// How a harness binary was installed, from where its file really lives.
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

/// The install method for a binary found at `resolved` whose real file (all
/// links followed) is `canonical`.
pub fn detect_install(resolved: &Path, canonical: &Path) -> InstallMethod {
    let parts = names(canonical);
    let at = |name: &str| parts.iter().position(|p| p == name);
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
    let package_at = |parts: &[String], ix: usize| -> Option<String> {
        let first = parts.get(ix + 1)?;
        if first.starts_with('@') {
            Some(format!("{first}/{}", parts.get(ix + 2)?))
        } else {
            Some(first.clone())
        }
    };
    if let Some(ix) = at("node_modules")
        && let Some(package) = package_at(&parts, ix)
    {
        return InstallMethod::Npm { package };
    }
    // A Windows npm shim (`codex.cmd`) is a script, not a link: its package
    // sits in `node_modules` beside it.
    let shim = resolved
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1"));
    if shim && let Some(dir) = resolved.parent() {
        let stem = resolved
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        for package in npm_packages(stem) {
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

/// What Update does for one harness.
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
    fn copy(display: impl Into<String>, method: &'static str) -> Self {
        Self {
            argv: None,
            display: display.into(),
            command: true,
            method,
        }
    }
}

fn manual(provider: &str) -> UpdatePlan {
    match provider {
        "claude" => UpdatePlan::copy("claude update", "an unrecognised method"),
        "codex" => UpdatePlan::copy(
            "npm install -g @openai/codex@latest",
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
                None => UpdatePlan::copy(format!("npm install -g {command}"), "npm global"),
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
        UpdatePlan::copy(shell_words::join(&argv), method)
    }
}

/// The plan for a binary on this machine: its real file decides the method.
pub fn plan_for(provider: &str, resolved: &Path) -> UpdatePlan {
    let canonical = std::fs::canonicalize(resolved).unwrap_or_else(|_| resolved.to_path_buf());
    let method = detect_install(resolved, &canonical);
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

fn command(program: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(std::env::temp_dir())
        .env("NO_COLOR", "1");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// `<path> --version`, parsed.
pub async fn probe_version(path: &Path) -> Result<String, String> {
    let mut probe = command(&path.to_string_lossy());
    probe.arg("--version").kill_on_drop(true);
    let output = tokio::time::timeout(VERSION_TIMEOUT, probe.output())
        .await
        .map_err(|_| "`--version` did not answer in time".to_owned())?
        .map_err(|e| format!("Couldn't run it: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail = tail(if stderr.trim().is_empty() {
            &stdout
        } else {
            &stderr
        });
        return Err(format!("`--version` failed ({}): {detail}", output.status));
    }
    parse_version(&stdout)
        .or_else(|| parse_version(&stderr))
        .ok_or_else(|| "`--version` printed no version".to_owned())
}

/// Whether this process runs with root's identity (Unix), when an update
/// would run elevated too. A file this process creates is owned by its
/// effective user.
fn elevated() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let probe = std::env::temp_dir().join(format!(".wks-uid-{}", std::process::id()));
        let owner = std::fs::write(&probe, b"")
            .and_then(|_| std::fs::metadata(&probe))
            .map(|m| m.uid());
        let _ = std::fs::remove_file(&probe);
        owner.is_ok_and(|uid| uid == 0)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Runs an update plan's argv to completion. `Ok` carries the output's tail;
/// `Err` the reason, ending with the tail of stderr. Never elevates: it
/// refuses `sudo`-like programs and a process already running as root, and
/// gives the command no terminal to prompt on.
pub async fn run_update(argv: &[String]) -> Result<String, String> {
    run_update_as(argv, elevated()).await
}

async fn run_update_as(argv: &[String], elevated: bool) -> Result<String, String> {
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
        return Err(
            "Workspacer is running as root, so it won't run updates. Run the command yourself."
                .into(),
        );
    }
    let mut child = command(program);
    // A window closing mid-update must not kill npm half way through.
    child.args(args).kill_on_drop(false);
    let output = tokio::time::timeout(UPDATE_TIMEOUT, child.output())
        .await
        .map_err(|_| "The update was still running after 15 minutes.".to_owned())?
        .map_err(|e| format!("Couldn't start `{program}`: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(tail(if stdout.trim().is_empty() {
            &stderr
        } else {
            &stdout
        }))
    } else {
        let detail = tail(if stderr.trim().is_empty() {
            &stdout
        } else {
            &stderr
        });
        Err(format!("The update failed ({}).\n{detail}", output.status))
    }
}

/// The override the hub holds for `provider`, from `providers.checkAll`.
fn saved_override<'a>(checks: &'a serde_json::Value, provider: &str) -> &'a str {
    checks
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["provider"] == provider))
        .and_then(|row| row["customBin"].as_str())
        .map(str::trim)
        .unwrap_or("")
}

/// One Settings row per harness. `checks` is the hub's `providers.checkAll`
/// (its host's view); `local` says that host is this machine, so the binary
/// is validated, versioned and given an update plan here.
pub async fn report(checks: &serde_json::Value, local: bool) -> serde_json::Value {
    use serde_json::json;
    let home = home_dir();
    let rows = HARNESSES.iter().map(|provider| {
        let home = home.clone();
        async move {
            let saved = saved_override(checks, provider);
            let hub = checks
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["provider"] == *provider));
            if !local {
                let found = hub.is_some_and(|row| row["found"] == true);
                let path = hub.and_then(|row| row["resolvedPath"].as_str());
                return json!({
                    "provider": provider,
                    "customBin": saved,
                    "local": false,
                    "autoPath": if saved.is_empty() { path } else { None },
                    "resolvedPath": path,
                    "source": match (saved.is_empty(), found) {
                        (false, _) => "override",
                        (true, true) => "detected",
                        (true, false) => "missing",
                    },
                    "error": (!saved.is_empty() && !found)
                        .then_some("The hub's machine has no file at that path."),
                    "update": manual_json(provider),
                });
            }
            let detected = auto_detect(provider);
            let resolution = resolve(saved, detected.clone(), home.as_deref());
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
                "autoPath": detected,
                "resolvedPath": resolution.path,
                "source": match resolution.source {
                    Source::Override => "override",
                    Source::Detected => "detected",
                    Source::Missing => "missing",
                },
                "error": resolution.error,
                "version": version,
                "versionError": version_error,
                "update": update,
            })
        }
    });
    serde_json::Value::Array(futures_util::future::join_all(rows).await)
}

fn plan_json(plan: &UpdatePlan) -> serde_json::Value {
    serde_json::json!({
        "runnable": plan.argv.is_some(),
        "display": plan.display,
        "command": plan.command,
        "method": plan.method,
    })
}

fn manual_json(provider: &str) -> serde_json::Value {
    plan_json(&manual(provider))
}

/// Settings' Update for `provider`, on this machine: resolves the binary the
/// hub would run (from `checks`, its `providers.checkAll`), runs its own
/// update and reads the version again. `Err` is the sentence to show.
pub async fn update(
    provider: &str,
    checks: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !HARNESSES.contains(&provider) {
        return Err("Unknown harness.".into());
    }
    let saved = saved_override(checks, provider);
    let resolution = resolve(saved, auto_detect(provider), home_dir().as_deref());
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder removed on drop.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "wks-harness-bin-{}-{}",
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

    #[test]
    fn an_override_beats_auto_detection_and_clearing_returns_to_auto() {
        let dir = Scratch::new();
        let custom = script(
            dir.path(),
            if cfg!(windows) {
                "claude.cmd"
            } else {
                "claude"
            },
            "",
        );
        let detected = Some(PathBuf::from("/usr/bin/claude"));
        let chosen = resolve(&custom.to_string_lossy(), detected.clone(), None);
        assert_eq!(chosen.source, Source::Override);
        assert_eq!(chosen.path.as_deref(), Some(custom.as_path()));
        assert_eq!(chosen.error, None);
        for cleared in ["", "   "] {
            let auto = resolve(cleared, detected.clone(), None);
            assert_eq!(
                (auto.source, auto.path),
                (Source::Detected, detected.clone())
            );
        }
        assert_eq!(resolve("", None, None).source, Source::Missing);
    }

    #[test]
    fn an_invalid_override_is_rejected_not_replaced_by_path() {
        let dir = Scratch::new();
        let detected = Some(PathBuf::from("/usr/bin/codex"));
        let missing = dir.path().join("nope");
        let rejected = resolve(&missing.to_string_lossy(), detected, None);
        assert_eq!((rejected.source, rejected.path), (Source::Override, None));
        assert_eq!(
            rejected.error.as_deref(),
            Some("Nothing exists at that path.")
        );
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
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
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

    /// Settings explains what the hub and engine will run, so its detection
    /// and override precedence must agree with the one launch rule they share
    /// (`claudemon::harness_bin`), on the same inputs, for every harness tab.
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
        let override_path = script(second.path(), "custom-cli", "");
        for provider in HARNESSES {
            assert_eq!(binary_name(provider), harness_bin::binary_name(provider));
            for windows in [false, true] {
                let detected = find_on_path(provider, &search, windows);
                assert_eq!(
                    detected,
                    harness_bin::find_on_path(provider, &search, windows),
                    "{provider} windows={windows}"
                );
                // No override: what Settings shows is what a launch runs.
                let shown = resolve("", detected.clone(), None).path;
                let runs = harness_bin::resolve_in(provider, None, None, &search, windows);
                assert_eq!(
                    shown.map(|p| p.to_string_lossy().into_owned()),
                    detected.is_some().then(|| runs.clone()),
                    "{provider} windows={windows}"
                );
                // An override beats detection on both sides.
                let saved = override_path.to_string_lossy();
                assert_eq!(
                    resolve(&saved, detected, None).path,
                    Some(override_path.clone())
                );
                assert_eq!(
                    harness_bin::resolve_in(provider, Some(&saved), None, &search, windows),
                    saved
                );
            }
        }
    }

    #[test]
    fn versions_parse_from_each_harness_banner() {
        for (text, version) in [
            ("2.1.3 (Claude Code)\n", "2.1.3"),
            ("codex-cli 0.46.0", "0.46.0"),
            ("agy version v1.4.0-beta.2, build abc", "1.4.0-beta.2"),
            ("Antigravity 1.11", "1.11"),
            ("version 0.153.4+local.", "0.153.4+local"),
        ] {
            assert_eq!(parse_version(text).as_deref(), Some(version), "{text:?}");
        }
        for text in ["", "codex", "v1", "build 7."] {
            assert_eq!(parse_version(text), None, "{text:?}");
        }
    }

    #[test]
    fn install_methods_map_to_their_own_update_command() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;
        let plan =
            |provider: &str, resolved: &str, canonical: &str, exists: &dyn Fn(&Path) -> bool| {
                let method = detect_install(Path::new(resolved), Path::new(canonical));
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
                format!("{nvm}/{}", if cfg!(windows) { "npm.cmd" } else { "npm" }),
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
                "/opt/homebrew/bin/brew".into(),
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

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_and_update_run_the_resolved_binary_without_a_terminal() {
        let dir = Scratch::new();
        let cli = script(
            dir.path(),
            "codex",
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'codex-cli 0.46.0'; exit 0; }\nread -r line && exit 3\necho step one >&2\necho 'EACCES: permission denied' >&2\nexit 1\n",
        );
        assert_eq!(probe_version(&cli).await.as_deref(), Ok("0.46.0"));
        let failed = run_update_as(
            &[cli.to_string_lossy().into_owned(), "update".into()],
            false,
        )
        .await
        .unwrap_err();
        assert!(
            failed.ends_with("step one\nEACCES: permission denied"),
            "{failed}"
        );
        let ok = [
            script(dir.path(), "ok", "#!/bin/sh\necho updated to 0.47.0\n")
                .to_string_lossy()
                .into_owned(),
        ];
        assert_eq!(
            run_update_as(&ok, false).await.as_deref(),
            Ok("updated to 0.47.0")
        );
        assert!(
            run_update_as(&ok, true)
                .await
                .unwrap_err()
                .contains("running as root"),
            "an elevated app never runs an update"
        );
        assert!(
            run_update_as(&["/usr/bin/sudo".into(), "npm".into()], false)
                .await
                .is_err()
        );
        assert!(run_update_as(&[], false).await.is_err());
    }

    #[test]
    fn tails_are_bounded() {
        let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let kept = tail(&long);
        assert!(kept.starts_with("line 28") && kept.ends_with("line 39"));
        assert!(tail(&"x".repeat(5_000)).chars().count() <= TAIL_CHARS + 2);
    }
}
