//! Which path names may be sent, and written.
use super::{MoveError, Result};
use std::collections::HashMap;

/// Refuse a name that is not a plain path below the worktree, or that could
/// reach its Git directory on any system. `windows` adds the names that system
/// cannot hold.
pub(super) fn check(path: &str, windows: bool) -> Result<()> {
    let bad = |why: &str| {
        Err(MoveError::BadPath {
            path: path.to_owned(),
            why: why.to_owned(),
        })
    };
    if path.is_empty() || path.contains('\0') {
        return bad("it is empty or not text");
    }
    for part in path.split('/') {
        if matches!(part, "" | "." | "..") {
            return bad("it is not a plain path inside the project");
        }
        // Windows takes `\` for a separator, so what follows one counts too.
        if part.split('\\').any(is_git_directory) {
            return bad("it names a Git directory");
        }
        if windows && !windows_allows(part) {
            return bad("Windows does not allow it");
        }
    }
    Ok(())
}

/// Whether some file system takes `part` for `.git`: any case, the characters
/// HFS+ skips, and what NTFS drops from the end or knows as the short name.
fn is_git_directory(part: &str) -> bool {
    let seen: String = part
        .chars()
        .filter(|c| {
            !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .collect();
    let seen = seen.split(':').next().unwrap_or_default();
    let seen = seen.trim_end_matches([' ', '.']).to_lowercase();
    seen == ".git" || seen == "git~1"
}

pub(super) fn windows_allows(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|name| {
        stem.strip_prefix(name).is_some_and(|rest| {
            matches!(rest, "¹" | "²" | "³")
                || (rest.len() == 1 && rest.bytes().all(|b| (b'1'..=b'9').contains(&b)))
        })
    });
    !device
        && !part.ends_with([' ', '.'])
        && !part.chars().any(|c| c < ' ' || r#"<>:"|?*\"#.contains(c))
}

/// Two of `paths`, or of the folders they are in, that differ only in case.
pub(super) fn colliding<'a>(paths: impl Iterator<Item = &'a str>) -> Option<Vec<String>> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for path in paths {
        let ends = path.match_indices('/').map(|(at, _)| at);
        for end in ends.chain([path.len()]) {
            let name = &path[..end];
            let first = *seen.entry(name.to_lowercase()).or_insert(name);
            if first != name {
                return Some(vec![first.to_owned(), name.to_owned()]);
            }
        }
    }
    None
}

/// A full object id of this format, and nothing git could read as an option
/// or an expression.
pub(super) fn is_object_id(id: &str, format: &str) -> bool {
    let length = if format == "sha256" { 64 } else { 40 };
    id.len() == length && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_paths_outside_a_git_directory_pass() {
        for good in [
            "a",
            "a/b.txt",
            ".gitignore",
            ".github/x",
            "ünï cødé/ sp ace",
            "a\nb",
            "-x",
            "..a",
        ] {
            assert_eq!(check(good, false), Ok(()), "{good:?}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../up",
            "a/../../b",
            "a//b",
            "a/",
            "./a",
            ".git",
            ".GIT/hooks/x",
            "a/.Git/config",
            ".git./x",
            ".git /x",
            ".git::$INDEX_ALLOCATION/x",
            "GIT~1/config",
            ".g\u{200c}it/config",
            "a\\.git\\config",
        ] {
            assert!(check(bad, false).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn windows_refuses_its_own_names() {
        for bad in ["C:/x", "a\\b", "con", "Aux.txt", "lpt1", "a.", "b ", "a?"] {
            assert!(check(bad, true).is_err(), "{bad:?}");
        }
        for good in ["console", "com10", "a.b", "lpt"] {
            assert_eq!(check(good, true), Ok(()), "{good:?}");
        }
    }

    #[test]
    fn names_that_differ_in_case_collide_folders_included() {
        let found = |paths: &[&str]| colliding(paths.iter().copied());
        assert_eq!(found(&["a/b", "a/c", "b"]), None);
        assert_eq!(
            found(&["Read", "x", "read"]),
            Some(vec!["Read".into(), "read".into()])
        );
        assert_eq!(
            found(&["Dir/a", "dir/b"]),
            Some(vec!["Dir".into(), "dir".into()])
        );
    }
}
