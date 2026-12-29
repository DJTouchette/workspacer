//! Distinguish a missing create-once file from a genuinely empty first run.
//! Empty bootstrap directories are not evidence; zero-byte files and unknown
//! or unreadable child directories are. This is a diagnostic, not history.
//!
//! "Established" is a fact about the directory before this process touched
//! it. A start writes its own files there (the pairing identity, lock and
//! port files) before the config store first loads, so an entry point takes
//! a [`Snapshot`] before its first write and the later checks read that
//! instead of the directory as it stands by then.
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

/// What the desktop app and `wks-tui` keep for themselves in the config folder
/// they share with `workspacer serve` (`~/.config/workspacer`, on Windows
/// `%APPDATA%\\workspacer`): settings, themes, window-side histories. They are
/// there whether or not a hub ever ran from this folder, so they are evidence
/// of nothing. Never add a file a hub writes.
const CLIENT_FILES: &[&str] = &[
    // apps/native: `shell::appearance`, `shell::navigation`,
    // `launch::model_catalog`, `conversation::timing`, `sessions::terminal`,
    // `sessions::kept_drafts`, `workspace::line_comments`.
    "native-settings.json",
    "native-theme.json",
    "native-custom-themes.json",
    "native-model-versions.json",
    "native-turn-timings",
    "native-terminals",
    "native-drafts",
    "native-review-comments",
    // apps/tui.
    "tui.json",
    "tui-names.json",
    "tui-notes.json",
    "tui-pins.json",
];
/// One of [`CLIENT_FILES`], or a copy its client set aside or was writing
/// (`<name>.unreadable`, `<name>.corrupt-<time>`, `<name>.<pid>.tmp`).
fn clients_own(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        CLIENT_FILES.iter().any(|own| {
            name.strip_prefix(own)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
    })
}

/// What a state directory held at one moment: the entries that count as
/// evidence of an established install. Take it before this process writes
/// into the directory.
#[derive(Clone, Debug)]
pub struct Snapshot {
    directory: PathBuf,
    evidence: Vec<OsString>,
}

impl Snapshot {
    /// A missing or unreadable directory holds no evidence, matching the
    /// legacy Suspected contract.
    pub fn take(directory: &Path) -> Self {
        let evidence = std::fs::read_dir(directory)
            .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>())
            .map(|entries| {
                entries
                    .into_iter()
                    .filter(|entry| {
                        !(entry.file_type().is_ok_and(|kind| kind.is_dir())
                            && std::fs::read_dir(entry.path())
                                .is_ok_and(|mut children| children.next().is_none()))
                    })
                    .map(|entry| entry.file_name())
                    .filter(|name| !clients_own(name))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            directory: directory.to_path_buf(),
            evidence,
        }
    }
    /// A directory known to have held nothing: the process that started this
    /// one looked before it wrote there.
    pub fn empty(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            evidence: Vec::new(),
        }
    }
    /// Whether it held nothing but entries `ours` accepts.
    pub fn only(&self, ours: impl Fn(&str) -> bool) -> bool {
        self.evidence
            .iter()
            .all(|name| name.to_str().is_some_and(&ours))
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    fn suspected_ignoring(&self, missing: &OsStr, ignored: &[&OsStr]) -> bool {
        !self.evidence_ignoring(missing, ignored).is_empty()
    }
    fn evidence_ignoring(&self, missing: &OsStr, ignored: &[&OsStr]) -> Vec<OsString> {
        let mut names: Vec<OsString> = self
            .evidence
            .iter()
            .filter(|name| *name != missing && !ignored.contains(&name.as_os_str()))
            .cloned()
            .collect();
        names.sort();
        names
    }
}

/// Exclusions are explicit host-created bookkeeping files, never a blanket
/// dotfile/lock suffix exception that could hide real persisted state.
pub(crate) fn suspected_ignoring(directory: &Path, missing: &OsStr, ignored: &[&OsStr]) -> bool {
    Snapshot::take(directory).suspected_ignoring(missing, ignored)
}

/// Judge `directory` by what it held before this process wrote into it when
/// `before` describes it; otherwise (no snapshot, or one of another
/// directory) by what it holds now.
pub(crate) fn suspected_before(
    before: Option<&Snapshot>,
    directory: &Path,
    missing: &OsStr,
    ignored: &[&OsStr],
) -> bool {
    match before {
        Some(before) if before.directory == directory => {
            before.suspected_ignoring(missing, ignored)
        }
        _ => suspected_ignoring(directory, missing, ignored),
    }
}

/// The entries [`suspected_before`] counts as evidence, sorted, so a
/// refusal can name what it found.
pub(crate) fn evidence_before(
    before: Option<&Snapshot>,
    directory: &Path,
    missing: &OsStr,
    ignored: &[&OsStr],
) -> Vec<OsString> {
    match before {
        Some(before) if before.directory == directory => before.evidence_ignoring(missing, ignored),
        _ => Snapshot::take(directory).evidence_ignoring(missing, ignored),
    }
}

/// A short list of `names` for a message: the first few, then a count.
pub(crate) fn describe(names: &[OsString]) -> String {
    const SHOWN: usize = 4;
    let mut text = names
        .iter()
        .take(SHOWN)
        .map(|name| name.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN {
        text.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_suspected_corpus_distinguishes_empty_bootstrap_from_real_state() {
        let cases: &[(&str, Option<&[&str]>, &str, bool)] = &[
            ("directory absent", None, "remote-token", false),
            ("directory empty", Some(&[]), "remote-token", false),
            (
                "own file is not evidence",
                Some(&["remote-token"]),
                "remote-token",
                false,
            ),
            ("another file", Some(&["config.yaml"]), "remote-token", true),
            (
                "empty child directory",
                Some(&["sessions/"]),
                "config.yaml",
                false,
            ),
            (
                "bootstrap directories",
                Some(&["plugins/", "library/", "layouts/", "sessions/", "logs/"]),
                "config.yaml",
                false,
            ),
            (
                "nonempty child directory",
                Some(&["sessions/live.json"]),
                "config.yaml",
                true,
            ),
            (
                "file beside empty directories",
                Some(&["plugins/", "tokens.json"]),
                "config.yaml",
                true,
            ),
            (
                "zero byte file",
                Some(&["tokens.json:"]),
                "config.yaml",
                true,
            ),
            (
                "own file beside other state",
                Some(&["remote-token", "tokens.json"]),
                "remote-token",
                true,
            ),
        ];
        let root = std::env::temp_dir().join(format!(
            "wks-state-loss-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        for (index, (name, seed, missing, expected)) in cases.iter().enumerate() {
            let directory = root.join(index.to_string());
            if let Some(entries) = seed {
                std::fs::create_dir_all(&directory).unwrap();
                for entry in *entries {
                    let file = directory.join(entry.trim_end_matches(':'));
                    if entry.ends_with('/') {
                        std::fs::create_dir_all(file).unwrap();
                    } else {
                        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                        std::fs::write(
                            file,
                            if entry.ends_with(':') {
                                &b""[..]
                            } else {
                                &b"x"[..]
                            },
                        )
                        .unwrap();
                    }
                }
            }
            assert_eq!(
                suspected_ignoring(&directory, OsStr::new(missing), &[]),
                *expected,
                "{name}"
            );
        }
        let directory = root.join("lock-only");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(".remote-token.lock"), b"").unwrap();
        assert!(suspected_ignoring(
            &directory,
            OsStr::new("remote-token"),
            &[]
        ));
        assert!(!suspected_ignoring(
            &directory,
            OsStr::new("remote-token"),
            &[OsStr::new(".remote-token.lock")]
        ));
        std::fs::write(directory.join("some-other.lock"), b"").unwrap();
        assert!(suspected_ignoring(
            &directory,
            OsStr::new("remote-token"),
            &[OsStr::new(".remote-token.lock")]
        ));
    }

    #[test]
    fn a_clients_own_files_are_no_evidence_of_a_hub() {
        let root = tempfile::tempdir().unwrap();
        let missing = OsStr::new("remote-token");
        for name in CLIENT_FILES {
            std::fs::write(root.path().join(name), b"x").unwrap();
        }
        for copy in [
            "native-settings.json.unreadable",
            "native-model-versions.json.corrupt-1766700000",
            "native-settings.json.4242.tmp",
        ] {
            std::fs::write(root.path().join(copy), b"x").unwrap();
        }
        assert!(!suspected_ignoring(root.path(), missing, &[]));
        // The hub's own state beside them still tells, and only it is named.
        for hub in ["tokens.json", "native-settings.jsonl"] {
            std::fs::write(root.path().join(hub), b"x").unwrap();
            assert_eq!(
                evidence_before(None, root.path(), missing, &[]),
                [OsString::from(hub)]
            );
            std::fs::remove_file(root.path().join(hub)).unwrap();
        }
    }

    #[test]
    fn a_snapshot_taken_before_this_start_ignores_what_the_start_wrote() {
        let root = tempfile::tempdir().unwrap();
        let fresh = root.path().join("fresh");
        let before = Snapshot::take(&fresh);
        std::fs::create_dir_all(fresh.join("plugins")).unwrap();
        for name in [
            ".remote-token.lock",
            "remote-token",
            "tokens.json",
            "hub-port",
        ] {
            std::fs::write(fresh.join(name), b"x").unwrap();
        }
        let config = OsStr::new("config.yaml");
        assert!(suspected_ignoring(&fresh, config, &[]));
        assert!(!suspected_before(Some(&before), &fresh, config, &[]));

        let established = root.path().join("established");
        std::fs::create_dir_all(&established).unwrap();
        std::fs::write(established.join("remote-token"), b"x").unwrap();
        std::fs::write(established.join("tokens.json"), b"[]").unwrap();
        let before = Snapshot::take(&established);
        assert!(suspected_before(Some(&before), &established, config, &[]));
        // The token's own check: the token itself is never evidence.
        std::fs::remove_file(established.join("tokens.json")).unwrap();
        let before = Snapshot::take(&established);
        assert!(!suspected_before(
            Some(&before),
            &established,
            OsStr::new("remote-token"),
            &[]
        ));

        // A snapshot of some other directory says nothing about this one.
        assert!(suspected_before(Some(&before), &fresh, config, &[]));
        assert!(!suspected_before(
            None,
            &root.path().join("absent"),
            config,
            &[]
        ));
    }
}
