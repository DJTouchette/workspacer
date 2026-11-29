//! The one rule for which harness binary a launch or probe runs.
//!
//! Every place that starts a harness CLI resolves it here: the hub's session
//! spawns, keep-warm pings, one-shot completions and `providers.checkAll`
//! (`services/hub-rs/src/services/models.rs`), and the probes this daemon
//! starts on its own: the model list behind `providers.listModels` and the
//! Claude account-usage probe ([`crate::daemon::spawn::resolve_provider_bin`]).
//! The native Settings tab's detection mirrors [`find_on_path`] and is
//! cross-checked against it by a test.
//!
//! Precedence, first match wins:
//!
//! 1. the hub owner's `agents.binaries.<provider>` override, trimmed;
//! 2. for Claude only, the legacy `WKS_CLAUDE_BIN` escape hatch;
//! 3. the first `PATH` entry holding the provider's executable
//!    (`.cmd`, `.exe`, then bare on Windows);
//! 4. the bare executable name, so a just-installed CLI still works and a
//!    missing one fails honestly instead of running something else.
//!
//! The override is TRUSTED input: it must come from the hub owner's own config
//! file, never from a request. Nothing in this module reads a request.
use serde_json::Value;
use std::ffi::OsStr;
use std::path::PathBuf;

/// The executable a provider installs (`antigravity` ships `agy`).
pub fn binary_name(provider: &str) -> &str {
    match provider {
        "antigravity" => "agy",
        other => other,
    }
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

/// The launcher for `provider` against this process's environment and `PATH`.
pub fn resolve(provider: &str, configured: Option<&str>) -> String {
    resolve_in(
        provider,
        configured,
        std::env::var("WKS_CLAUDE_BIN").ok().as_deref(),
        &std::env::var_os("PATH").unwrap_or_default(),
        cfg!(windows),
    )
}

/// [`resolve`] with every input explicit, for tests and cross-checks.
pub fn resolve_in(
    provider: &str,
    configured: Option<&str>,
    claude_env: Option<&str>,
    search_path: &OsStr,
    windows: bool,
) -> String {
    let non_blank = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    if let Some(custom) = non_blank(configured) {
        return custom;
    }
    if provider == "claude" {
        if let Some(custom) = non_blank(claude_env) {
            return custom;
        }
    }
    find_on_path(provider, search_path, windows)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| binary_name(provider).to_owned())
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
            assert_eq!(
                resolve_in(
                    provider,
                    Some("  /opt/custom  "),
                    Some("/env/claude"),
                    &path,
                    false
                ),
                "/opt/custom"
            );
        }
    }

    #[test]
    fn only_claude_reads_the_legacy_environment_hatch() {
        let (root, path) = fixture_path();
        assert_eq!(
            resolve_in("claude", None, Some(" /env/claude "), &path, false),
            "/env/claude"
        );
        assert_eq!(
            resolve_in("codex", Some(" "), Some("/env/claude"), &path, false),
            root.path().join("second/codex").to_string_lossy()
        );
        assert_eq!(
            resolve_in("claude", Some(""), Some("  "), &path, false),
            root.path().join("second/claude").to_string_lossy()
        );
    }

    #[test]
    fn path_search_then_the_bare_name() {
        let (root, path) = fixture_path();
        assert_eq!(
            resolve_in("antigravity", None, None, &path, false),
            root.path().join("first/agy").to_string_lossy()
        );
        assert_eq!(
            find_on_path("codex", &path, true),
            Some(root.path().join("second/codex.cmd"))
        );
        assert_eq!(resolve_in("pi", None, None, &path, false), "pi");
        assert_eq!(
            resolve_in("antigravity", None, None, OsStr::new(""), false),
            "agy"
        );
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
