//! Unified diffs (`git diff` output) as numbered rows for the review view:
//! each line keeps its old and new line numbers, as a Git client shows them.

use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};

/// Rows shown before the view asks the user to open the file instead.
pub const MAX_ROWS: usize = 20_000;
/// The most of one line that is shown, in bytes. Laying out and coloring a
/// line takes time that grows with its square: a minified file is one line of
/// megabytes, which would hold the window for many seconds.
pub const MAX_LINE: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `diff --git`, `index`, mode and rename lines.
    Meta,
    /// `--- a/…` / `+++ b/…`.
    File,
    /// `@@ -a,b +c,d @@ context`.
    Hunk,
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`, `Binary files … differ`.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    /// The line without its `+`/`-`/` ` marker, up to [`MAX_LINE`].
    pub text: String,
    /// The line is longer than `text`.
    pub cut: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub rows: Vec<Row>,
    /// Counted over the whole text, past [`MAX_ROWS`] too.
    pub added: usize,
    pub removed: usize,
    /// Rows beyond [`MAX_ROWS`] were not kept.
    pub truncated: bool,
    pub binary: bool,
}

/// `@@ -12,3 +14,5 @@` → (12, 14).
fn hunk_start(line: &str) -> Option<(u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split(' ');
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let first = |s: &str| s.split(',').next()?.parse::<u32>().ok();
    Some((first(old)?, first(new)?))
}

pub fn parse(text: &str) -> Diff {
    let mut diff = Diff::default();
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for line in text.lines() {
        if let Some((o, n)) = hunk_start(line) {
            (old, new, in_hunk) = (o, n, true);
            diff.push(Kind::Hunk, None, None, line);
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
        }
        if !in_hunk {
            let kind = if line.starts_with("--- ") || line.starts_with("+++ ") {
                Kind::File
            } else if line.starts_with("Binary files ") {
                diff.binary = true;
                Kind::Note
            } else {
                Kind::Meta
            };
            diff.push(kind, None, None, line);
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => {
                diff.added += 1;
                diff.push(Kind::Added, None, Some(new), &line[1..]);
                new += 1;
            }
            Some(b'-') => {
                diff.removed += 1;
                diff.push(Kind::Removed, Some(old), None, &line[1..]);
                old += 1;
            }
            Some(b'\\') => diff.push(Kind::Note, None, None, line),
            Some(b' ') => {
                diff.push(Kind::Context, Some(old), Some(new), &line[1..]);
                old += 1;
                new += 1;
            }
            // An empty line inside a hunk is a blank context line whose
            // leading space was stripped by an editor or transport.
            None => {
                diff.push(Kind::Context, Some(old), Some(new), "");
                old += 1;
                new += 1;
            }
            _ => {
                in_hunk = false;
                diff.push(Kind::Meta, None, None, line);
            }
        }
    }
    diff
}

/// The added and removed lines of the hunk whose heading is line `heading` of
/// `text`, by their line numbers there, which are those of [`Diff::rows`] as
/// far as these go.
pub fn changes_under(text: &str, heading: usize) -> Vec<usize> {
    text.lines()
        .enumerate()
        .skip(heading + 1)
        .take_while(|(_, line)| {
            matches!(
                line.as_bytes().first(),
                Some(b'+' | b'-' | b' ' | b'\\') | None
            )
        })
        .filter(|(_, line)| line.starts_with(['+', '-']))
        .map(|(ix, _)| ix)
        .collect()
}

impl Diff {
    /// Keep a row, unless [`MAX_ROWS`] are kept already.
    fn push(&mut self, kind: Kind, old: Option<u32>, new: Option<u32>, text: &str) {
        if self.rows.len() >= MAX_ROWS {
            self.truncated = true;
            return;
        }
        let end = text.floor_char_boundary(MAX_LINE);
        self.rows.push(Row {
            kind,
            old,
            new,
            text: text[..end].to_owned(),
            cut: end < text.len(),
        });
    }
}

/// `side/path` as git writes it in a `diff --git` line: C-quoted when it holds
/// a control character, a quote, a backslash or anything outside ASCII.
fn header_path(side: char, path: &str) -> String {
    let plain = format!("{side}/{path}");
    if plain
        .bytes()
        .all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
    {
        return plain;
    }
    let mut out = String::from("\"");
    for b in plain.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x07 => out.push_str("\\a"),
            0x08 => out.push_str("\\b"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            0x0b => out.push_str("\\v"),
            0x0c => out.push_str("\\f"),
            b'\r' => out.push_str("\\r"),
            0x20..0x7f => out.push(b as char),
            _ => out.push_str(&format!("\\{b:03o}")),
        }
    }
    out.push('"');
    out
}

/// For each `(old, new)` path in `files`, the rows of `diff` to show under
/// that file's own heading: its hunks and notes, without the `diff --git`,
/// `index` and `---`/`+++` lines the heading already says. A file with no
/// hunks (a rename, a mode change) keeps the lines that say so. Empty when
/// the patch has nothing for the file (it was cut before it).
pub fn rows_by_file<'a>(
    diff: &Diff,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<Vec<usize>> {
    let header = |row: &Row| row.kind == Kind::Meta && row.text.starts_with("diff --git ");
    let starts: Vec<usize> = (0..diff.rows.len())
        .filter(|ix| header(&diff.rows[*ix]))
        .collect();
    // A type change is two sections with one header.
    let mut sections: HashMap<&str, Vec<usize>> = HashMap::new();
    for (n, start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(diff.rows.len());
        let body = start + 1..end;
        let content = |ix: &usize| !matches!(diff.rows[*ix].kind, Kind::Meta | Kind::File);
        let rows: Vec<usize> = if body.clone().any(|ix| content(&ix)) {
            body.filter(content).collect()
        } else {
            body.filter(|ix| !diff.rows[*ix].text.starts_with("index "))
                .collect()
        };
        sections
            .entry(diff.rows[*start].text.as_str())
            .or_default()
            .extend(rows);
    }
    files
        .into_iter()
        .map(|(old, new)| {
            let header = format!(
                "diff --git {} {}",
                header_path('a', old),
                header_path('b', new)
            );
            sections.get(header.as_str()).cloned().unwrap_or_default()
        })
        .collect()
}

fn is_line(row: &Row) -> bool {
    matches!(row.kind, Kind::Context | Kind::Added | Kind::Removed)
}

/// The rows of the hunk that line `ix` is in: how far a selection begun there
/// reaches. `None` for a row that is no line of a file.
pub fn hunk_around(rows: &[Row], ix: usize) -> Option<Range<usize>> {
    rows.get(ix).filter(|row| is_line(row))?;
    let within = |row: &Row| is_line(row) || row.kind == Kind::Note;
    let start = rows[..ix]
        .iter()
        .rposition(|row| !within(row))
        .map_or(0, |at| at + 1);
    let end = rows[ix..]
        .iter()
        .position(|row| !within(row))
        .map_or(rows.len(), |at| ix + at);
    Some(start..end)
}

/// Lines picked out of one hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picked {
    /// `src/lib.rs:41-44`, with the old numbers for lines that are gone.
    pub place: String,
    /// The lines. With removed ones among others, each keeps its marker.
    pub text: String,
    /// Where they are in the file as it is after the change.
    pub line: Option<u32>,
}

/// The lines in `range` of `rows`, from the file `path`.
pub fn pick(rows: &[Row], range: RangeInclusive<usize>, path: &str) -> Option<Picked> {
    let first = *range.start();
    let lines: Vec<&Row> = rows.get(range)?.iter().filter(|row| is_line(row)).collect();
    let gone = lines.iter().all(|row| row.kind == Kind::Removed);
    let marked = !gone && lines.iter().any(|row| row.kind == Kind::Removed);
    let numbers = |row: &&Row| if gone { row.old } else { row.new };
    let from = lines.iter().find_map(numbers)?;
    let to = lines.iter().rev().find_map(numbers)?;
    let mut place = format!("{path}:{from}");
    if to != from {
        place.push_str(&format!("-{to}"));
    }
    if gone {
        place.push_str(if to == from {
            " (removed line)"
        } else {
            " (removed lines)"
        });
    }
    let text: Vec<String> = lines
        .iter()
        .map(|row| {
            let marker = match row.kind {
                _ if !marked => "",
                Kind::Added => "+",
                Kind::Removed => "-",
                _ => " ",
            };
            let more = if row.cut { "…" } else { "" };
            format!("{marker}{}{more}", row.text)
        })
        .collect();
    Some(Picked {
        place,
        text: text.join("\n"),
        line: if gone {
            new_line(rows, first)
        } else {
            Some(from)
        },
    })
}

/// The line of the new file at row `ix`; for a removed one, the line that
/// took its place.
fn new_line(rows: &[Row], ix: usize) -> Option<u32> {
    let hunk = hunk_around(rows, ix)?;
    rows[ix..hunk.end]
        .iter()
        .find_map(|row| row.new)
        .or_else(|| rows[hunk.start..ix].iter().rev().find_map(|row| row.new))
}

/// The first changed line of a file's diff, in the file as it is now.
pub fn first_change(rows: &[Row]) -> Option<u32> {
    let ix = rows
        .iter()
        .position(|row| matches!(row.kind, Kind::Added | Kind::Removed))?;
    new_line(rows, ix)
}

/// The file row `ix` belongs to, by the `---`/`+++` lines above it: its new
/// name, or the old one of a deleted file.
pub fn path_at(rows: &[Row], ix: usize) -> Option<String> {
    rows.get(..ix)?
        .iter()
        .rev()
        .skip_while(|row| row.kind != Kind::File)
        .take_while(|row| row.kind == Kind::File)
        .find_map(|row| {
            // Git ends a name that has spaces with a tab.
            let name = row.text.get(4..)?.trim_end_matches('\t');
            let name = unquote(name);
            (name != "/dev/null").then(|| {
                name.strip_prefix("a/")
                    .or_else(|| name.strip_prefix("b/"))
                    .unwrap_or(&name)
                    .to_owned()
            })
        })
}

/// A name as git C-quotes it ([`header_path`]), read back.
fn unquote(name: &str) -> String {
    let Some(inner) = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) else {
        return name.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = inner.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match bytes.next() {
            Some(b'a') => out.push(0x07),
            Some(b'b') => out.push(0x08),
            Some(b't') => out.push(b'\t'),
            Some(b'n') => out.push(b'\n'),
            Some(b'v') => out.push(0x0b),
            Some(b'f') => out.push(0x0c),
            Some(b'r') => out.push(b'\r'),
            Some(d @ b'0'..=b'7') => {
                let mut value = u32::from(d - b'0');
                for _ in 0..2 {
                    let Some(d @ b'0'..=b'7') = bytes.peek().copied() else {
                        break;
                    };
                    bytes.next();
                    value = value * 8 + u32::from(d - b'0');
                }
                out.push(value as u8);
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Git's one-letter status for a porcelain row, preferring the working tree.
pub fn status_letter(staged: &str, unstaged: &str) -> char {
    let pick = |s: &str| s.chars().next().filter(|c| *c != ' ');
    match (pick(staged), pick(unstaged)) {
        (Some('?'), _) | (_, Some('?')) => '?',
        (_, Some('U')) | (Some('U'), _) => 'U',
        (_, Some(c)) => c,
        (Some(c), None) => c,
        (None, None) => ' ',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,5 @@ fn main() {
 keep
-old
+new
+more

\\ No newline at end of file
";

    #[test]
    fn rows_carry_old_and_new_line_numbers() {
        let diff = parse(SAMPLE);
        let kinds: Vec<_> = diff.rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Meta,
                Kind::Meta,
                Kind::File,
                Kind::File,
                Kind::Hunk,
                Kind::Context,
                Kind::Removed,
                Kind::Added,
                Kind::Added,
                Kind::Context,
                Kind::Note,
            ]
        );
        assert_eq!((diff.rows[5].old, diff.rows[5].new), (Some(10), Some(10)));
        assert_eq!((diff.rows[6].old, diff.rows[6].new), (Some(11), None));
        assert_eq!((diff.rows[7].old, diff.rows[7].new), (None, Some(11)));
        assert_eq!((diff.rows[8].old, diff.rows[8].new), (None, Some(12)));
        assert_eq!((diff.rows[9].old, diff.rows[9].new), (Some(12), Some(13)));
        assert_eq!(diff.rows[7].text, "new");
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert!(!diff.truncated && !diff.binary);
    }

    #[test]
    fn picked_lines_say_where_they_are() {
        let rows = parse(SAMPLE).rows;
        let picked = |range| pick(&rows, range, "src/lib.rs").unwrap();
        // keep, -old, +new, +more, blank, then the note.
        assert_eq!(hunk_around(&rows, 7), Some(5..11));
        assert_eq!(hunk_around(&rows, 4), None, "a heading is no line");
        let one = picked(8..=8);
        assert_eq!(
            (one.place.as_str(), one.text.as_str()),
            ("src/lib.rs:12", "more")
        );
        assert_eq!(one.line, Some(12));
        let added = picked(7..=8);
        assert_eq!(
            (added.place.as_str(), added.text.as_str()),
            ("src/lib.rs:11-12", "new\nmore")
        );
        // Mixed, each line says which side it is on.
        let mixed = picked(5..=10);
        assert_eq!(mixed.place, "src/lib.rs:10-13");
        assert_eq!(mixed.text, " keep\n-old\n+new\n+more\n ");
        // Removed only: the old numbers, and the line now in their place.
        let gone = picked(6..=6);
        assert_eq!(
            (gone.place.as_str(), gone.text.as_str()),
            ("src/lib.rs:11 (removed line)", "old")
        );
        assert_eq!(gone.line, Some(11));
        assert_eq!(first_change(&rows), Some(11));
        assert_eq!(pick(&rows, 10..=10, "x"), None);
        assert_eq!(pick(&rows, 9..=99, "x"), None);
    }

    #[test]
    fn a_row_of_a_longer_patch_knows_its_file() {
        let rows = parse(
            "diff --git a/a b.txt b/a b.txt\n--- a/a b.txt\t\n+++ b/a b.txt\t\n@@ -1 +1 @@\n-one\n+two\ndiff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n--- \"a/caf\\303\\251.txt\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
        )
        .rows;
        assert_eq!(path_at(&rows, 5).as_deref(), Some("a b.txt"));
        assert_eq!(path_at(&rows, rows.len() - 1).as_deref(), Some("café.txt"));
        assert_eq!(path_at(&rows, 1), None);
        // Nothing of the file is left to open at.
        assert_eq!(pick(&rows, 10..=10, "café.txt").unwrap().line, None);
        for name in ["plain.rs", "with \"quotes\"\t\\.rs", "naïve/ü.rs"] {
            assert_eq!(unquote(&header_path('b', name)), format!("b/{name}"));
        }
    }

    #[test]
    fn binary_and_untracked_diffs() {
        let binary = parse(
            "diff --git a/x.png b/x.png\nnew file mode 100644\nBinary files /dev/null and b/x.png differ\n",
        );
        assert!(binary.binary);
        let untracked = parse("--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+a\n+b\n");
        assert_eq!(untracked.rows.last().unwrap().new, Some(2));
        assert_eq!(untracked.added, 2);
    }

    #[test]
    fn a_patch_splits_into_each_files_own_rows() {
        let diff = parse(
            "diff --git a/a b.txt b/a b.txt
index 1..2 100644
--- a/a b.txt
+++ b/a b.txt
@@ -1 +1 @@
-one
+two
diff --git a/old.rs b/new.rs
similarity index 100%
rename from old.rs
rename to new.rs
diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"
new file mode 100644
index 0..1
--- /dev/null
+++ \"b/caf\\303\\251.txt\"
@@ -0,0 +1 @@
+x
diff --git a/x.png b/x.png
index 1..2 100644
Binary files a/x.png and b/x.png differ
diff --git a/link b/link
deleted file mode 100644
--- a/link
+++ /dev/null
@@ -1 +0,0 @@
-file
diff --git a/link b/link
new file mode 120000
--- /dev/null
+++ b/link
@@ -0,0 +1 @@
+target
",
        );
        let files = [
            ("a b.txt", "a b.txt"),
            ("old.rs", "new.rs"),
            ("café.txt", "café.txt"),
            ("x.png", "x.png"),
            ("link", "link"),
            ("cut.rs", "cut.rs"),
        ];
        let text: Vec<Vec<&str>> = rows_by_file(&diff, files)
            .iter()
            .map(|rows| rows.iter().map(|ix| diff.rows[*ix].text.as_str()).collect())
            .collect();
        assert_eq!(text[0], ["@@ -1 +1 @@", "one", "two"]);
        assert_eq!(
            text[1],
            [
                "similarity index 100%",
                "rename from old.rs",
                "rename to new.rs"
            ]
        );
        assert_eq!(text[2], ["@@ -0,0 +1 @@", "x"]);
        assert_eq!(text[3], ["Binary files a/x.png and b/x.png differ"]);
        assert_eq!(
            text[4],
            ["@@ -1 +0,0 @@", "file", "@@ -0,0 +1 @@", "target"],
            "a type change is both of its sections"
        );
        assert!(text[5].is_empty(), "not in the patch");
    }

    #[test]
    fn a_hunks_changes_are_lines_of_the_text_also_past_the_rows() {
        let text = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n-a\r\n+--- b\n\n\\ No\n@@ -9 +9 @@\n-@@ c\n+++ d\n";
        let rows = parse(text).rows;
        assert_eq!(changes_under(text, 3), [4, 5]);
        assert_eq!(changes_under(text, 8), [9, 10]);
        for ix in [4, 5, 9, 10] {
            assert!(matches!(rows[ix].kind, Kind::Added | Kind::Removed));
        }
        let long = format!(
            "@@ -0,0 +1,{0} @@\n{1}",
            MAX_ROWS + 5,
            "+x\n".repeat(MAX_ROWS + 5)
        );
        assert!(parse(&long).truncated);
        assert_eq!(changes_under(&long, 0).len(), MAX_ROWS + 5);
    }

    #[test]
    fn huge_diffs_are_truncated_not_lost_silently() {
        let mut text = String::from("@@ -1,1 +1,30000 @@\n");
        for i in 0..30_000 {
            text.push_str(&format!("+{i}\n"));
        }
        let diff = parse(&text);
        assert!(diff.truncated);
        assert_eq!(diff.rows.len(), MAX_ROWS);
        assert_eq!(diff.added, 30_000, "what is not shown still counts");
    }

    #[test]
    fn a_minified_line_is_cut_on_a_character_boundary() {
        let line = "é".repeat(MAX_LINE);
        let diff = parse(&format!("@@ -1 +1,2 @@\n+a{line}\n+short\n"));
        assert!(diff.rows[1].cut && !diff.rows[2].cut);
        assert_eq!(diff.rows[1].text.len(), MAX_LINE - 1);
        assert_eq!((diff.added, diff.truncated), (2, false));
    }

    #[test]
    fn status_letters_prefer_the_working_tree() {
        assert_eq!(status_letter("?", "?"), '?');
        assert_eq!(status_letter("M", " "), 'M');
        assert_eq!(status_letter("A", "M"), 'M');
        assert_eq!(status_letter(" ", "D"), 'D');
        assert_eq!(status_letter("R", " "), 'R');
        assert_eq!(status_letter("U", "U"), 'U');
    }
}
