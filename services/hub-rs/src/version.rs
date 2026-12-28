//! The release this program is, for people to compare two machines by. What
//! two hubs must agree on is `protocol::HUB_PROTOCOL`, not this.
use std::{path::Path, sync::OnceLock};

/// The repository's `VERSION`, which every release is cut from.
const SOURCE: &str = include_str!("../../../VERSION").trim_ascii();

/// The longest version another hub may show here.
const MAX_LEN: usize = 64;

/// The version this build says it is: its installer's stamp (which names a
/// nightly apart from the release it precedes), else the source it was built
/// from.
pub fn current() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        std::env::current_exe()
            // The stamp is beside the program, not beside a link to it.
            .map(|exe| exe.canonicalize().unwrap_or(exe))
            .ok()
            .and_then(|exe| stamped(exe.parent()?))
            .unwrap_or_else(|| format!("{SOURCE} (development build)"))
    })
}

/// The version in the build stamp installed with the program in `directory`:
/// the desktop app's `build-stamp.json` (in Resources in a macOS bundle), or
/// the server's `build-stamp`, a `key=value` per line.
fn stamped(directory: &Path) -> Option<String> {
    let json = |path: &str| {
        let bytes = std::fs::read(directory.join(path)).ok()?;
        let stamp: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        shown(stamp["version"].as_str()?)
    };
    let lines = |path: &str| {
        let text = std::fs::read_to_string(directory.join(path)).ok()?;
        shown(
            text.lines()
                .find_map(|line| line.strip_prefix("version="))?,
        )
    };
    json("build-stamp.json")
        .or_else(|| json("../Resources/build-stamp.json"))
        .or_else(|| lines("build-stamp"))
        .or_else(|| lines("../share/workspacer/build-stamp"))
}

/// `version` as another program said it, if it can be shown: one short line.
pub(crate) fn shown(version: &str) -> Option<String> {
    let version = version.trim();
    (!version.is_empty()
        && version.len() <= MAX_LEN
        && version.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    .then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_names_the_build_and_the_source_names_the_rest() {
        assert!(SOURCE.split('.').count() >= 3 && !SOURCE.contains(char::is_whitespace));
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(stamped(&bin), None);
        let share = root.path().join("share/workspacer");
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(share.join("build-stamp"), "component=x\nversion=1.2.3\n").unwrap();
        assert_eq!(stamped(&bin).as_deref(), Some("1.2.3"));
        std::fs::write(bin.join("build-stamp"), "version=1.2.4-nightly.5\n").unwrap();
        assert_eq!(stamped(&bin).as_deref(), Some("1.2.4-nightly.5"));
        std::fs::write(bin.join("build-stamp.json"), r#"{"version":"1.2.5"}"#).unwrap();
        assert_eq!(stamped(&bin).as_deref(), Some("1.2.5"));
        // A stamp that says nothing usable is passed over.
        std::fs::write(bin.join("build-stamp.json"), r#"{"version":7}"#).unwrap();
        assert_eq!(stamped(&bin).as_deref(), Some("1.2.4-nightly.5"));
    }

    #[test]
    fn another_hubs_version_is_shown_only_as_one_short_line() {
        assert_eq!(shown(" 1.2.3 ").as_deref(), Some("1.2.3"));
        for odd in ["", "1\n2", "\u{202e}1.2", &"9".repeat(65)] {
            assert_eq!(shown(odd), None, "{odd:?}");
        }
    }
}
