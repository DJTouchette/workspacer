//! Which files a query means, best first. Predictable over clever: a name
//! beats a folder, a start beats a middle, a short path beats a long one.
//! Every word must match, in any order; a word with a `/` follows the path.
use std::cmp::Reverse;

/// One listed file.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct File {
    /// From the searched folder, with `/` between the parts.
    pub path: Box<str>,
    /// `path` in lower case, when that differs.
    lower: Option<Box<str>>,
    /// Last change, in seconds since 1970 (0: unknown).
    pub modified: u32,
}

impl File {
    pub fn new(path: String, modified: u32) -> Self {
        let lower = path.to_lowercase();
        Self {
            lower: (lower != path).then(|| lower.into()),
            path: path.into(),
            modified,
        }
    }
    fn lower(&self) -> &str {
        self.lower.as_deref().unwrap_or(&self.path)
    }
}

/// How well a word matches; the lowest wins.
mod tier {
    pub const EXACT: u32 = 0;
    pub const NAME_START: u32 = 1;
    pub const NAME_WORD: u32 = 2;
    pub const NAME: u32 = 3;
    /// `fv` for `file_viewer`: pieces that each start a word of the name.
    pub const NAME_INITIALS: u32 = 4;
    pub const FOLDER: u32 = 5;
    pub const FOLDER_START: u32 = 6;
    pub const FOLDER_PART: u32 = 7;
    /// The letters in order and close together in the name: a slip or two.
    pub const SCATTERED: u32 = 8;
}

/// The indices of up to `limit` files matching `query`, best first, and
/// whether more match. `files` are sorted by path, which breaks the last tie.
/// A blank query answers with what changed last.
pub(super) fn rank(files: &[File], query: &str, limit: usize) -> (Vec<usize>, bool) {
    let query = query.to_lowercase().replace('\\', "/");
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return best(
            files.iter().enumerate().map(|(ix, file)| {
                // By the minute: a fresh checkout writes everything at once,
                // and then the files nearest the top are the better guess.
                let depth = file.path.matches('/').count();
                (Reverse(file.modified / 60), depth, file.path.len(), ix)
            }),
            limit,
            |key| key.3,
        );
    }
    best(
        files.iter().enumerate().filter_map(|(ix, file)| {
            let mut total = 0;
            for word in &words {
                total += score(file, word)?;
            }
            Some((total, file.path.len(), ix))
        }),
        limit,
        |key| key.2,
    )
}

fn best<K: Ord>(
    keys: impl Iterator<Item = K>,
    limit: usize,
    index: impl Fn(&K) -> usize,
) -> (Vec<usize>, bool) {
    let mut keys: Vec<K> = keys.collect();
    let more = keys.len() > limit;
    if more {
        keys.select_nth_unstable(limit);
        keys.truncate(limit);
    }
    keys.sort_unstable();
    (keys.iter().map(index).collect(), more)
}

fn score(file: &File, word: &str) -> Option<u32> {
    let lower = file.lower();
    if word.contains('/') {
        return path_score(lower, word);
    }
    let start = lower.rfind('/').map_or(0, |slash| slash + 1);
    let name = &lower[start..];
    // Capitals start words too, wherever lower-casing kept the length. The
    // name's own: a folder's letters can change length and shift it.
    let own = file.path.rsplit('/').next().unwrap_or_default();
    let original = if own.len() == name.len() { own } else { name };
    if let Some(at) = name.find(word) {
        return Some(if at == 0 {
            let rest = &name[word.len()..];
            // `palette` is all there is to `palette.rs`.
            if rest.is_empty() || rest.starts_with('.') {
                tier::EXACT
            } else {
                tier::NAME_START
            }
        } else if name
            .match_indices(word)
            .any(|(at, _)| starts_word(original, at))
        {
            tier::NAME_WORD
        } else {
            tier::NAME
        });
    }
    if initials(name, original, word) {
        return Some(tier::NAME_INITIALS);
    }
    let folder = lower[..start]
        .split('/')
        .filter(|part| !part.is_empty())
        .filter_map(|part| match part.find(word)? {
            0 if part.len() == word.len() => Some(tier::FOLDER),
            0 => Some(tier::FOLDER_START),
            _ => Some(tier::FOLDER_PART),
        })
        .min();
    folder.or_else(|| scattered(name, word).then_some(tier::SCATTERED))
}

/// `ui/pal`: each part inside a part of the path, in that order. As typed in
/// one piece from the start of a folder's name is best.
fn path_score(path: &str, word: &str) -> Option<u32> {
    let word = word.strip_prefix("./").unwrap_or(word);
    let whole = word.trim_start_matches('/');
    let whole_at = path
        .match_indices(whole)
        .map(|(at, _)| at)
        .filter(|at| *at == 0 || path.as_bytes()[at - 1] == b'/')
        .last();
    if let Some(at) = whole_at.filter(|_| !whole.is_empty()) {
        let rest = &path[at + whole.len()..];
        return Some(if rest.is_empty() || rest.starts_with('.') {
            tier::EXACT
        } else if !rest.contains('/') {
            tier::NAME_START
        } else {
            tier::FOLDER
        });
    }
    let mut parts = path.split('/').peekable();
    let mut wanted = word.split('/').filter(|part| !part.is_empty()).peekable();
    while let Some(part) = wanted.next() {
        if wanted.peek().is_none() && !word.ends_with('/') {
            // The last part would rather be in the file's own name.
            let rest: Vec<&str> = parts.collect();
            return match rest.last()?.contains(part) {
                true => Some(tier::NAME),
                false => rest
                    .iter()
                    .any(|folder| folder.contains(part))
                    .then_some(tier::FOLDER_PART),
            };
        }
        // `next` leaves the file's own name: only folders come before a `/`.
        loop {
            let folder = parts.next()?;
            parts.peek()?;
            if folder.contains(part) {
                break;
            }
        }
    }
    Some(tier::FOLDER_PART)
}

/// Whether a word of `name` starts at byte `at`: after punctuation, at a
/// capital after a small letter, or at the first digit of a number.
fn starts_word(name: &str, at: usize) -> bool {
    let bytes = name.as_bytes();
    let (Some(now), Some(before)) = (bytes.get(at), at.checked_sub(1).map(|b| bytes[b])) else {
        return at == 0;
    };
    before.is_ascii_punctuation()
        || before == b' '
        || (now.is_ascii_uppercase() && !before.is_ascii_uppercase())
        || (now.is_ascii_digit() && !before.is_ascii_digit())
}

/// Whether the letters of `word`, three at least, are in `name` in order
/// with no more than half as many others between them: `pltte` for
/// `palette`, not `dana` for `diagonal`.
fn scattered(name: &str, word: &str) -> bool {
    let wanted = word.chars().count();
    let room = wanted + wanted / 2;
    wanted >= 3
        && name.char_indices().any(|(at, _)| {
            let mut near = name[at..].chars().take(room);
            word.chars().all(|c| near.any(|n| n == c))
        })
}

/// Whether `word` splits into pieces that each start a word of `name`, in
/// order: `fv` or `fiview` for `file_viewer`.
fn initials(name: &str, original: &str, word: &str) -> bool {
    let (name, word) = (name.as_bytes(), word.as_bytes());
    // Bit `i`: `word` so far can end at byte `i` of the name.
    if name.len() > 128 {
        return false;
    }
    let starts = (0..name.len())
        .filter(|at| starts_word(original, *at))
        .fold(0u128, |bits, at| bits | 1 << at);
    let mut ends = 0u128;
    for (ix, byte) in word.iter().enumerate() {
        // A piece goes on at the next byte, or a new one starts later on.
        let next = if ix == 0 {
            starts
        } else {
            let after = match ends.trailing_zeros() {
                at if at >= 127 => 0,
                at => u128::MAX << (at + 1),
            };
            (ends << 1) | (starts & after)
        };
        ends = name
            .iter()
            .enumerate()
            .filter(|(_, b)| *b == byte)
            .fold(0u128, |bits, (at, _)| bits | (1 << at) & next);
        if ends == 0 {
            return false;
        }
    }
    !word.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(paths: &[&str], query: &str) -> Vec<String> {
        let mut files: Vec<File> = paths.iter().map(|p| File::new((*p).into(), 0)).collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        rank(&files, query, 50)
            .0
            .into_iter()
            .map(|ix| files[ix].path.to_string())
            .collect()
    }

    #[test]
    fn names_beat_folders_and_starts_beat_middles() {
        assert_eq!(
            found(
                &[
                    "palette/mod.rs",
                    "src/ui/shell/palette.rs",
                    "src/palettes_old.rs",
                    "src/color_palette.rs",
                    "src/mypalette.rs",
                    "src/pxalxette.rs",
                    "src/other.rs",
                ],
                "palette"
            ),
            [
                "src/ui/shell/palette.rs",
                "src/palettes_old.rs",
                "src/color_palette.rs",
                "src/mypalette.rs",
                "palette/mod.rs",
                "src/pxalxette.rs",
            ]
        );
    }

    #[test]
    fn words_match_in_any_order_and_all_must() {
        let paths = ["apps/native/main.rs", "apps/tui/main.rs", "docs/native.md"];
        assert_eq!(found(&paths, "main native"), ["apps/native/main.rs"]);
        assert_eq!(found(&paths, "native main"), ["apps/native/main.rs"]);
        assert!(found(&paths, "main nowhere").is_empty());
    }

    #[test]
    fn shorter_paths_come_first_and_case_does_not_matter() {
        assert_eq!(
            found(&["a/b/README.md", "README.md", "a/Readme.md"], "readme"),
            ["README.md", "a/Readme.md", "a/b/README.md"]
        );
        assert_eq!(found(&["src/FileViewer.tsx"], "VIEWER").len(), 1);
        assert_eq!(found(&["docs/ÉTÉ.md"], "été"), ["docs/ÉTÉ.md"]);
    }

    #[test]
    fn a_slash_follows_the_path() {
        let paths = [
            "src/ui/shell/palette.rs",
            "src/ui/palette/mod.rs",
            "src/shell/ui.rs",
            "ui/src.rs",
        ];
        assert_eq!(
            found(&paths, "ui/pal"),
            ["src/ui/shell/palette.rs", "src/ui/palette/mod.rs"]
        );
        assert_eq!(found(&paths, "shell/pal"), ["src/ui/shell/palette.rs"]);
        assert_eq!(found(&paths, r"SHELL\pal"), ["src/ui/shell/palette.rs"]);
        assert_eq!(found(&paths, "shell/")[0], "src/shell/ui.rs");
        assert_eq!(
            found(&paths, "src/ui/shell/palette.rs"),
            ["src/ui/shell/palette.rs"]
        );
        assert!(found(&paths, "pal/shell").is_empty());
        assert_eq!(
            found(&paths, "/").len(),
            4,
            "a bare slash rules out nothing"
        );
    }

    #[test]
    fn initials_and_near_misses_find_names_and_loose_letters_do_not() {
        assert_eq!(
            found(&["five.rs", "file_viewer.rs", "FileViewer.tsx"], "fv"),
            ["FileViewer.tsx", "file_viewer.rs"]
        );
        assert_eq!(found(&["src/palette.rs"], "pltte").len(), 1);
        assert!(found(&["diagonal.rs", "d/a/n/a.rs"], "dana").is_empty());
        assert_eq!(found(&["file_viewer.rs"], "fiview").len(), 1);
        let long = format!("{}_viewer.rs", "f".repeat(130));
        assert!(found(&[&long], "fv").is_empty(), "too long for initials");
        assert_eq!(found(&[&long], "viewer").len(), 1);
    }

    /// Lower-casing makes `Ⱥ` longer and `ẞ` shorter: the path keeps its
    /// length, but its name starts at another byte.
    #[test]
    fn letters_that_change_length_in_lower_case_are_searched() {
        let paths = ["Ⱥ/ẞ.txt", "İ/FileViewer.rs"];
        assert_eq!(found(&paths, "x"), ["Ⱥ/ẞ.txt"]);
        assert_eq!(found(&paths, "ß"), ["Ⱥ/ẞ.txt"]);
        assert_eq!(found(&paths, "fv"), ["İ/FileViewer.rs"]);
        assert_eq!(found(&paths, "ⱥ/"), ["Ⱥ/ẞ.txt"]);
    }

    #[test]
    fn nothing_typed_lists_the_last_changes_then_the_top() {
        let files = [
            File::new("a/deep/file.rs".into(), 600),
            File::new("b.rs".into(), 601),
            File::new("c/new.rs".into(), 6000),
        ];
        assert_eq!(rank(&files, " ", 2), (vec![2, 1], true));
        assert_eq!(rank(&files, "", 3), (vec![2, 1, 0], false));
        assert_eq!(rank(&[], "x", 3), (vec![], false));
    }
}
