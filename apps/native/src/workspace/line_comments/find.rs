//! Finding a comment's lines in a diff that was read again.
use super::{Side, lines};
use crate::conversation::diff::{self, Diff, Kind};
use std::collections::HashMap;
use std::ops::Range;

/// Where a comment's lines are now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// On these lines, shown by these rows.
    At { lines: (u32, u32), rows: Vec<usize> },
    /// Nowhere, or in more than one place.
    Gone,
    /// The diff was cut short, so there is no telling.
    Unknown,
}

/// A diff's rows by file and side.
pub struct Places<'a> {
    diff: &'a Diff,
    files: Vec<(String, Range<usize>)>,
    /// (row, line number), for the sides asked about so far.
    sides: HashMap<(String, Side), Vec<(usize, u32)>>,
}

impl<'a> Places<'a> {
    pub fn new(diff: &'a Diff) -> Self {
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
            files,
            sides: HashMap::new(),
        }
    }

    fn side(&mut self, path: &str, side: Side) -> &[(usize, u32)] {
        let (diff, files) = (self.diff, &self.files);
        self.sides
            .entry((path.to_owned(), side))
            .or_insert_with(|| {
                files
                    .iter()
                    .filter(|(name, _)| name == path)
                    .flat_map(|(_, range)| range.clone())
                    .filter_map(|ix| Some((ix, lines::number(&diff.rows[ix], side)?)))
                    .collect()
            })
    }

    /// The same text on the same line, else in exactly one other place on
    /// that side of the file.
    pub fn find(
        &mut self,
        path: &str,
        side: Side,
        (from, to): (u32, u32),
        code: &[String],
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
                    if window[0].1 == from {
                        starts = vec![at];
                        break;
                    }
                    starts.push(at);
                }
            }
        }
        let [at] = starts[..] else {
            return if diff.truncated && starts.is_empty() {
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
        let mut places = Places::new(&diff);
        // Twice in the file, but one is on its very line.
        assert_eq!(
            places.find("one.rs", Side::New, (10, 10), &code(&["    new();"])),
            Found::At {
                lines: (10, 10),
                rows: vec![7]
            }
        );
        assert_eq!(
            places.find("one.rs", Side::Old, (9, 9), &code(&["    old();"])),
            Found::At {
                lines: (9, 9),
                rows: vec![5]
            }
        );
        // An unchanged line is not a removed one.
        assert_eq!(
            places.find("one.rs", Side::Old, (8, 8), &code(&["fn a() {"])),
            Found::Gone
        );
        // A place is looked for in its own file.
        assert_eq!(
            places.find("one.rs", Side::New, (1, 1), &code(&["let x = 1;"])),
            Found::Gone
        );
        assert_eq!(
            places.find("gone.rs", Side::New, (1, 1), &code(&["}"])),
            Found::Gone
        );
    }

    #[test]
    fn it_moves_to_the_one_other_place() {
        let diff = two_files(
            "@@ -8,2 +20,4 @@\n fn a() {\n+    one();\n+    two();\n }\n@@ -40,2 +50,2 @@\n     one();\n     three();\n",
        );
        let mut places = Places::new(&diff);
        // The pair is there once, though its first line is there twice.
        assert_eq!(
            places.find(
                "one.rs",
                Side::New,
                (9, 10),
                &code(&["    one();", "    two();"])
            ),
            Found::At {
                lines: (21, 22),
                rows: vec![5, 6]
            }
        );
        assert_eq!(
            places.find("one.rs", Side::New, (9, 9), &code(&["    one();"])),
            Found::Gone,
            "two places"
        );
        // Side by side in the diff, 28 lines apart in the file.
        assert_eq!(
            places.find("one.rs", Side::New, (9, 10), &code(&["}", "    one();"])),
            Found::Gone
        );
    }

    #[test]
    fn a_range_longer_than_what_was_kept_of_it_is_found_whole() {
        let body = "+x\n".repeat(5);
        let diff = diff::parse(&format!(
            "--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,6 @@\n+start\n{body}"
        ));
        let found = Places::new(&diff).find("new.rs", Side::New, (3, 6), &code(&["start", "x"]));
        assert_eq!(
            found,
            Found::At {
                lines: (1, 4),
                rows: vec![3, 4, 5, 6]
            }
        );
    }

    #[test]
    fn a_diff_cut_short_says_nothing_about_the_rest() {
        let mut diff = two_files("@@ -1 +1 @@\n a\n");
        diff.truncated = true;
        let mut places = Places::new(&diff);
        assert_eq!(
            places.find("one.rs", Side::New, (9, 9), &code(&["b"])),
            Found::Unknown
        );
    }

    #[test]
    fn a_shortened_line_is_known_by_its_start() {
        let long = "y".repeat(diff::MAX_LINE + 9);
        let diff = diff::parse(&format!("--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n+{long}\n+…\n"));
        let kept = lines::take(&diff.rows, 3..=3, Side::New).unwrap();
        let mut places = Places::new(&diff);
        assert!(matches!(
            places.find("f", Side::New, kept.lines, &kept.code),
            Found::At { lines: (1, 1), .. }
        ));
    }
}
