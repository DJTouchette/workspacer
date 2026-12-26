//! The one rule for which harness binary a launch or probe runs.
//!
//! Every place that starts a harness CLI resolves it here: the hub's session
//! spawns, keep-warm pings, one-shot completions and `launch.providers`
//! (`services/hub-rs/src/services/models.rs`), and the probes this daemon
//! starts on its own: the model list behind `launch.models` and the
//! Claude account-usage probe ([`crate::daemon::spawn::resolve_provider_bin`]).
//! The native Settings tab shows, probes and updates the path
//! `launch.providers` reports from here; its own detection and `~/`
//! handling are cross-checked against this module by a test.
//!
//! Precedence, first match wins:
//!
//! 1. the hub owner's `agents.binaries.<provider>` override, trimmed;
//! 2. `WKS_<PROVIDER>_BIN` in this process's environment ([`env_var`]:
//!    `WKS_CLAUDE_BIN`, `WKS_CODEX_BIN`, ...), a general override for whoever
//!    starts the process. It began as the Claude escape hatch, and it is the
//!    only override a standalone claudemon has, since nothing hosts it to
//!    supply tier 1;
//! 3. the first `PATH` entry holding the provider's executable
//!    (`.cmd`, `.exe`, then bare on Windows), on the `PATH` as last refreshed
//!    ([`crate::search_path`]);
//! 4. the bare executable name, so a just-installed CLI still works and a
//!    missing one fails honestly instead of running something else.
//!
//! A leading `~/` in tiers 1 and 2 is this process's home folder
//! ([`expand_home`]), so `~/bin/claude` runs the file Settings validated
//! instead of a literal `~` directory.
//!
//! The override is TRUSTED input: it must come from the hub owner's own config
//! file, never from a request. Nothing in this module reads a request.
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The executable a provider installs (`antigravity` ships `agy`).
pub fn binary_name(provider: &str) -> &str {
    match provider {
        "antigravity" => "agy",
        other => other,
    }
}

/// The environment variable naming a provider's launcher (`WKS_CODEX_BIN`):
/// `WKS_`, the provider id upper-cased, then `_BIN`.
pub fn env_var(provider: &str) -> String {
    format!("WKS_{}_BIN", provider.to_ascii_uppercase())
}

/// File names tried in each `PATH` directory, in order.
pub fn candidate_names(provider: &str, windows: bool) -> Vec<String> {
    let binary = binary_name(provider);
    if windows {
        vec![
            format!("{binary}.cmd"),
            format!("{binary}.exe"),
            binary.into(),
        ]
    } else {
        vec![binary.into()]
    }
}

/// The first entry of `search_path` holding the provider's executable.
pub fn find_on_path(provider: &str, search_path: &OsStr, windows: bool) -> Option<PathBuf> {
    let names = candidate_names(provider, windows);
    std::env::split_paths(search_path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

/// `agents.binaries.<provider>` from a hub config value, trimmed; `None` when
/// unset, blank or not a string.
pub fn configured(config: &Value, provider: &str) -> Option<String> {
    config["agents"]["binaries"][provider]
        .as_str()
        .map(str::trim)
        .filter(|binary| !binary.is_empty())
        .map(str::to_owned)
}

/// This process's home folder, for `~/`: the platform's home variable
/// (`HOME`, or `USERPROFILE` on Windows), else the OS account's profile. The
/// variable comes first on Windows too, as for the hub's own home
/// (`workspacer-rust` identity), so whoever starts the process can point
/// `~/` somewhere else on every platform; for a normal login it already
/// names the profile folder.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
}

/// `raw` with a leading `~/` (or `~\` on Windows) replaced by `home`. Every
/// other spelling, `~` alone and `~user/` included, is kept as written.
pub fn expand_home(raw: &str, home: Option<&Path>, windows: bool) -> String {
    let rest = raw
        .strip_prefix("~/")
        .or_else(|| windows.then(|| raw.strip_prefix("~\\")).flatten());
    match (rest, home) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => raw.to_owned(),
    }
}

/// Which tier of the precedence chose a launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// `agents.binaries.<provider>`.
    Override,
    /// `WKS_<PROVIDER>_BIN`.
    Environment,
    /// Found on `PATH`.
    Path,
    /// Nothing found: the bare executable name.
    Bare,
}

impl Tier {
    /// The tier as `launch.providers` reports it (`source`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Environment => "environment",
            Self::Path => "path",
            Self::Bare => "missing",
        }
    }
}

/// A resolved launcher and the tier that chose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub bin: String,
    pub tier: Tier,
}

/// The launcher for `provider` against this process's environment and `PATH`.
pub fn resolve(provider: &str, configured: Option<&str>) -> String {
    resolution(provider, configured).bin
}

/// [`resolve`], with the tier that chose it.
pub fn resolution(provider: &str, configured: Option<&str>) -> Resolved {
    resolution_in(
        provider,
        configured,
        std::env::var(env_var(provider)).ok().as_deref(),
        &crate::search_path::current(),
        cfg!(windows),
        home_dir().as_deref(),
    )
}

/// [`resolve`] with every input explicit, for tests and cross-checks. `env`
/// is the value of the provider's [`env_var`].
pub fn resolve_in(
    provider: &str,
    configured: Option<&str>,
    env: Option<&str>,
    search_path: &OsStr,
    windows: bool,
    home: Option<&Path>,
) -> String {
    resolution_in(provider, configured, env, search_path, windows, home).bin
}

/// [`resolution`] with every input explicit.
pub fn resolution_in(
    provider: &str,
    configured: Option<&str>,
    env: Option<&str>,
    search_path: &OsStr,
    windows: bool,
    home: Option<&Path>,
) -> Resolved {
    let chosen = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| expand_home(v, home, windows))
    };
    if let Some(bin) = chosen(configured) {
        return Resolved {
            bin,
            tier: Tier::Override,
        };
    }
    if let Some(bin) = chosen(env) {
        return Resolved {
            bin,
            tier: Tier::Environment,
        };
    }
    match find_on_path(provider, search_path, windows) {
        Some(path) => Resolved {
            bin: path.to_string_lossy().into_owned(),
            tier: Tier::Path,
        },
        None => Resolved {
            bin: binary_name(provider).to_owned(),
            tier: Tier::Bare,
        },
    }
}

/// The file a resolved launcher names, when one exists. A path is checked as
/// written; a bare command name (an environment value such as
/// `claude-wrapper`) is looked up on `search_path`, as a spawn would find it.
pub fn locate(bin: &str, search_path: &OsStr, windows: bool) -> Option<PathBuf> {
    let path = Path::new(bin);
    let bare = !path.is_absolute()
        && path.components().count() == 1
        && !bin.contains('/')
        && !(windows && bin.contains('\\'));
    if !bare {
        return path.is_file().then(|| path.to_path_buf());
    }
    let names: Vec<String> = if windows && path.extension().is_none() {
        vec![format!("{bin}.cmd"), format!("{bin}.exe"), bin.into()]
    } else {
        vec![bin.into()]
    };
    std::env::split_paths(search_path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture_path() -> (tempfile::TempDir, std::ffi::OsString) {
        let root = tempfile::tempdir().unwrap();
        let (empty, first, second) = (
            root.path().join("empty"),
            root.path().join("first"),
            root.path().join("second"),
        );
        for dir in [&empty, &first, &second] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(first.join("agy"), "").unwrap();
        std::fs::write(second.join("codex"), "").unwrap();
        std::fs::write(second.join("claude"), "").unwrap();
        std::fs::write(second.join("codex.cmd"), "").unwrap();
        let path = std::env::join_paths([empty, first, second]).unwrap();
        (root, path)
    }

    #[test]
    fn the_override_beats_the_environment_and_path() {
        let (_root, path) = fixture_path();
        for provider in ["claude", "codex", "antigravity", "pi"] {
            let chosen = resolution_in(
                provider,
                Some("  /opt/custom  "),
                Some("/env/bin"),
                &path,
                false,
                None,
            );
            assert_eq!(
                chosen,
                Resolved {
                    bin: "/opt/custom".into(),
                    tier: Tier::Override
                }
            );
        }
    }

    /// `WKS_<PROVIDER>_BIN` is a tier for every provider (the only override a
    /// standalone claudemon has), below the override and above `PATH`; blank
    /// means unset.
    #[test]
    fn the_environment_tier_sits_between_the_override_and_path() {
        let (root, path) = fixture_path();
        assert_eq!(env_var("claude"), "WKS_CLAUDE_BIN");
        assert_eq!(env_var("antigravity"), "WKS_ANTIGRAVITY_BIN");
        for provider in ["claude", "codex", "antigravity", "opencode"] {
            assert_eq!(
                resolution_in(provider, None, Some(" /env/bin "), &path, false, None),
                Resolved {
                    bin: "/env/bin".into(),
                    tier: Tier::Environment
                },
                "{provider}"
            );
        }
        assert_eq!(
            resolve_in("codex", Some(" "), Some("  "), &path, false, None),
            root.path().join("second/codex").to_string_lossy()
        );
        assert_eq!(
            resolution_in("claude", Some(""), None, &path, false, None).tier,
            Tier::Path
        );
    }

    #[test]
    fn path_search_then_the_bare_name() {
        let (root, path) = fixture_path();
        assert_eq!(
            resolve_in("antigravity", None, None, &path, false, None),
            root.path().join("first/agy").to_string_lossy()
        );
        assert_eq!(
            find_on_path("codex", &path, true),
            Some(root.path().join("second/codex.cmd"))
        );
        assert_eq!(
            resolution_in("pi", None, None, &path, false, None),
            Resolved {
                bin: "pi".into(),
                tier: Tier::Bare
            }
        );
        assert_eq!(
            resolve_in("antigravity", None, None, OsStr::new(""), false, None),
            "agy"
        );
    }

    /// A typed `~/bin/claude` runs `<home>/bin/claude`, from the override and
    /// the environment alike; nothing else that starts with `~` changes.
    #[test]
    fn a_leading_home_folder_is_expanded() {
        let (_root, path) = fixture_path();
        let home = Path::new("/home/u");
        assert_eq!(
            resolve_in(
                "claude",
                Some(" ~/bin/claude "),
                None,
                &path,
                false,
                Some(home)
            ),
            "/home/u/bin/claude"
        );
        assert_eq!(
            resolve_in(
                "codex",
                None,
                Some("~/.npm/bin/codex"),
                &path,
                false,
                Some(home)
            ),
            "/home/u/.npm/bin/codex"
        );
        for kept in ["~", "~user/bin/claude", "/opt/~/claude", "~\\bin\\claude"] {
            assert_eq!(expand_home(kept, Some(home), false), kept);
        }
        assert_eq!(
            expand_home("~/x", None, false),
            "~/x",
            "no home: as written"
        );
        assert_eq!(
            expand_home("~\\bin\\claude.exe", Some(Path::new("C:\\Users\\u")), true),
            Path::new("C:\\Users\\u")
                .join("bin\\claude.exe")
                .to_string_lossy()
        );
    }

    #[test]
    fn locate_checks_paths_and_searches_bare_names() {
        let (root, path) = fixture_path();
        let codex = root.path().join("second/codex");
        assert_eq!(
            locate(&codex.to_string_lossy(), &path, false),
            Some(codex.clone())
        );
        assert_eq!(locate("/nope/codex", &path, false), None);
        assert_eq!(locate("codex", &path, false), Some(codex));
        assert_eq!(
            locate("codex", &path, true),
            Some(root.path().join("second/codex.cmd"))
        );
        assert_eq!(locate("missing", &path, false), None);
    }

    #[test]
    fn configured_reads_only_a_non_blank_string() {
        let config =
            json!({"agents":{"binaries":{"codex":" /opt/codex ","antigravity":"  ","pi":7}}});
        assert_eq!(configured(&config, "codex").as_deref(), Some("/opt/codex"));
        assert_eq!(configured(&config, "antigravity"), None);
        assert_eq!(configured(&config, "pi"), None);
        assert_eq!(configured(&config, "claude"), None);
        assert_eq!(configured(&json!(null), "codex"), None);
    }
}
