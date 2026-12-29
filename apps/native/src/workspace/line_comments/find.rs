//! Finding a comment's lines in a diff that was read again.
use super::{Side, lines};
use crate::conversation::diff::{self, Diff, Kind};
use std::collections::HashMap;
use std::ops::Range;

/// Where a comment's lines are now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// On these lines, shown by these rows.
    At {
        lines: (u32, u32),
        rows: Vec<usize>,
        /// The same text is there more than once.
        repeated: bool,
    },
    /// Nowhere, or in more than one place.
    Gone,
    /// The diff was cut short, so there is no telling.
    Unknown,
}

/// A diff's rows by file and side.
pub struct Places<'a> {
    diff: &'a Diff,
    /// The one file it is all of, where that is known.
    only: Option<&'a str>,
    files: Vec<(String, Range<usize>)>,
    /// (row, line number), for the sides asked about so far.
    sides: HashMap<(String, Side), Vec<(usize, u32)>>,
}

impl<'a> Places<'a> {
    /// `only`: the one file `diff` is of; `None` reads the names in it.
    pub fn new(diff: &'a Diff, only: Option<&'a str>) -> Self {
        let rows = &diff.rows;
        let mut files: Vec<(String, Range<usize>)> = Vec::new();
        let mut open = false;
        for (ix, row) in rows.iter().enumerate() {
            match row.kind {
                Kind::Meta | Kind::File => open = false,
                Kind::Hunk if !open => {
                    if let Some(path) = diff::path_at(rows, ix) {
                        files.push((path, ix..ix));
                        open = true;
                    }
                }
                _ => {}
            }
            if open && let Some((_, range)) = files.last_mut() {
                range.end = ix + 1;
            }
        }
        Self {
            diff,
            only,
            files,
            sides: HashMap::new(),
        }
    }

    fn side(&mut self, path: &str, side: Side) -> &[(usize, u32)] {
        let (diff, files, only) = (self.diff, &self.files, self.only);
        self.sides
            .entry((path.to_owned(), side))
            .or_insert_with(|| {
                files
                    .iter()
                    .filter(|(name, _)| only.unwrap_or(name) == path)
                    .flat_map(|(_, range)| range.clone())
                    .filter_map(|ix| Some((ix, lines::number(&diff.rows[ix], side)?)))
                    .collect()
            })
    }

    /// The same text on the same line, else in exactly one other place on
    /// that side of the file. `repeated`: it was there more than once before,
    /// so one elsewhere may be another of them, and only its own line will do.
    pub fn find(
        &mut self,
        path: &str,
        side: Side,
        (from, to): (u32, u32),
        code: &[String],
        repeated: bool,
    ) -> Found {
        let diff = self.diff;
        let all = self.side(path, side);
        let matches = |window: &[(usize, u32)]| {
            window
                .iter()
                .zip(code)
                .enumerate()
                .all(|(n, ((ix, at), code))| {
                    let row = &diff.rows[*ix];
                    // Next to each other in the file, not only in the diff.
                    *at == window[0].1 + n as u32
                        && match code.strip_suffix('…').filter(|_| row.cut) {
                            Some(start) => row.text == start,
                            None => !row.cut && row.text == *code,
                        }
                })
        };
        let mut starts = Vec::new();
        if !code.is_empty() {
            for (at, window) in all.windows(code.len()).enumerate() {
                if matches(window) {
                    starts.push(at);
                }
            }
        }
        let same = starts.iter().copied().find(|at| all[*at].1 == from);
        let moved = match starts[..] {
            [at] if !repeated => Some(at),
            _ => None,
        };
        let Some(at) = same.or(moved) else {
            return if diff.truncated && (starts.is_empty() || repeated) {
                Found::Unknown
            } else {
                Found::Gone
            };
        };
        let first = all[at].1;
        let last = first + (to - from);
        Found::At {
            lines: (first, last),
            rows: all[at..]
                .iter()
                .take_while(|(_, number)| *number <= last)
                .map(|(ix, _)| *ix)
                .collect(),
            repeated: starts.len() > 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| (*l).to_owned()).collect()
    }

    fn two_files(first: &str) -> Diff {
        diff::parse(&format!(
            "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n{first}diff --git a/two.rs b/two.rs\n--- a/two.rs\n+++ b/two.rs\n@@ -1 +1,2 @@\n let x = 1;\n+}}\n"
        ))
    }

    #[test]
    fn the_same_text_on_the_same_line_is_unchanged() {
        let diff =
            two_files("@@ -8,3 +8,4 @@\n fn a() {\n-    old();\n+    new();\n+    new();\n }\n");
        let mut places = Places::new(&diff, None);
        // Twice in the file, but one is on its very line.
        assert_eq!(
            places.find("one.rs", Side::New, (10, 10), &code(&["    new();"]), false),
            Found::At {
                lines: (10, 10),
                rows: vec![7],
                repeated: true
            }
        );
        assert_eq!(
            places.find("one.rs", Side::Old, (9, 9), &code(&["    old();"]), false),
            Found::At {
                lines: (9, 9),
                rows: vec![5],
                repeated: false
            }
        );
        // An unchanged line is not a removed one.
        assert_eq!(
            places.find("one.rs", Side::Old, (8, 8), &code(&["fn a() {"]), false),
            Found::Gone
        );
        // A place is looked for in its own file.
        assert_eq!(
            places.find("one.rs", Side::New, (1, 1), &code(&["let x = 1;"]), false),
            Found::Gone
        );
        assert_eq!(
            places.find("gone.rs", Side::New, (1, 1), &code(&["}"]), false),
            Found::Gone
        );
    }

    #[test]
    fn it_moves_to_the_one_other_place() {
        let diff = two_files(
            "@@ -8,2 +20,4 @@\n fn a() {\n+    one();\n+    two();\n }\n@@ -40,2 +50,2 @@\n     one();\n     three();\n",
        );
        let mut places = Places::new(&diff, None);
        // The pair is there once, though its first line is there twice.
        assert_eq!(
            places.find(
                "one.rs",
                Side::New,
                (9, 10),
                &code(&["    one();", "    two();"]),
                false
            ),
            Found::At {
                lines: (21, 22),
                rows: vec![5, 6],
                repeated: false
            }
        );
        assert_eq!(
            places.find("one.rs", Side::New, (9, 9), &code(&["    one();"]), false),
            Found::Gone,
            "two places"
        );
        // Side by side in the diff, 28 lines apart in the file.
        assert_eq!(
            places.find(
                "one.rs",
                Side::New,
                (9, 10),
                &code(&["}", "    one();"]),
                false
            ),
            Found::Gone
        );
    }

    #[test]
    fn text_that_was_there_twice_never_moves_to_the_other_one() {
        let twice = two_files("@@ -8,1 +8,3 @@\n+    return;\n x\n+    return;\n");
        let code = code(&["    return;"]);
        let found = Places::new(&twice, None).find("one.rs", Side::New, (8, 8), &code, false);
        assert!(
            matches!(
                found,
                Found::At {
                    lines: (8, 8),
                    repeated: true,
                    ..
                }
            ),
            "{found:?}"
        );
        // The commented one was removed; the other is on its old line 10.
        let once = two_files("@@ -8,1 +8,2 @@\n x\n+    return;\n");
        let mut places = Places::new(&once, None);
        assert_eq!(
            places.find("one.rs", Side::New, (8, 8), &code, true),
            Found::Gone
        );
        assert!(matches!(
            places.find("one.rs", Side::New, (9, 9), &code, true),
            Found::At {
                repeated: false,
                ..
            }
        ));
    }

    #[test]
    fn a_diff_of_one_known_file_needs_no_name_in_it() {
        let diff = diff::parse("--- i/src/f.rs\n+++ w/src/f.rs\n@@ -1 +1,2 @@\n+new\n x\n");
        let find = |only| {
            Places::new(&diff, only).find("src/f.rs", Side::New, (1, 1), &code(&["new"]), false)
        };
        assert_eq!(find(None), Found::Gone);
        assert!(matches!(find(Some("src/f.rs")), Found::At { .. }));
    }

    #[test]
    fn a_range_longer_than_what_was_kept_of_it_is_found_whole() {
        let body = "+x\n".repeat(5);
        let diff = diff::parse(&format!(
            "--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,6 @@\n+start\n{body}"
        ));
        let found = Places::new(&diff, None).find(
            "new.rs",
            Side::New,
            (3, 6),
            &code(&["start", "x"]),
            false,
        );
        assert_eq!(
            found,
            Found::At {
                lines: (1, 4),
                rows: vec![3, 4, 5, 6],
                repeated: false
            }
        );
    }

    #[test]
    fn a_diff_cut_short_says_nothing_about_the_rest() {
        let mut diff = two_files("@@ -1 +1 @@\n a\n");
        diff.truncated = true;
        let mut places = Places::new(&diff, None);
        assert_eq!(
            places.find("one.rs", Side::New, (9, 9), &code(&["b"]), false),
            Found::Unknown
        );
    }

    #[test]
    fn a_shortened_line_is_known_by_its_start() {
        let long = "y".repeat(diff::MAX_LINE + 9);
        let diff = diff::parse(&format!("--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n+{long}\n+…\n"));
        let kept = lines::take(&diff.rows, 3..=3, Side::New).unwrap();
        let mut places = Places::new(&diff, None);
        assert!(matches!(
            places.find("f", Side::New, kept.lines, &kept.code, false),
            Found::At { lines: (1, 1), .. }
        ));
    }
}
