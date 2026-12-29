//! The lines of a diff a comment covers: a range on one side, inside one
//! hunk.
use super::Side;
use crate::conversation::diff::{self, Kind, Row};
use std::ops::RangeInclusive;

/// The most lines a comment keeps, and their bytes: enough to know the place
/// by. The numbers still cover the whole range.
pub const MAX_CODE_LINES: usize = 200;
const MAX_CODE_BYTES: usize = 16 * 1024;

/// Lines on one side of a file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lines {
    pub side: Side,
    /// First and last line, inclusive.
    pub lines: (u32, u32),
    /// The lines as shown; the first ones of a very long range.
    pub code: Vec<String>,
}

/// The side a comment on `row` is on; `None` when it is no line of a file.
pub fn side_of(row: &Row) -> Option<Side> {
    match row.kind {
        Kind::Removed => Some(Side::Old),
        Kind::Added | Kind::Context => Some(Side::New),
        _ => None,
    }
}

/// `row`'s line on `side`. An unchanged line counts as the new side's only:
/// a comment on the old side is about what was removed.
pub fn number(row: &Row, side: Side) -> Option<u32> {
    match side {
        _ if side_of(row) != Some(side) => None,
        Side::Old => row.old,
        Side::New => row.new,
    }
}

/// A line as shown.
pub fn shown(row: &Row) -> String {
    let more = if row.cut { "…" } else { "" };
    format!("{}{more}", row.text)
}

/// The row nearest to `ix` that a range on `side` begun at `anchor` can end
/// at: within the hunk, and for removed lines within the run of them.
pub fn reach(rows: &[Row], anchor: usize, ix: usize, side: Side) -> usize {
    let Some(hunk) = diff::hunk_around(rows, anchor) else {
        return anchor;
    };
    let ix = ix.clamp(hunk.start, hunk.end - 1);
    let path: Box<dyn Iterator<Item = usize>> = if ix >= anchor {
        Box::new(anchor..=ix)
    } else {
        Box::new((ix..=anchor).rev())
    };
    path.take_while(|at| side == Side::New || rows[*at].kind != Kind::Context)
        .filter(|at| number(&rows[*at], side).is_some())
        .last()
        .unwrap_or(anchor)
}

/// The lines among `range` of `rows` on `side`.
pub fn take(rows: &[Row], range: RangeInclusive<usize>, side: Side) -> Option<Lines> {
    let picked: Vec<&Row> = rows
        .get(range)?
        .iter()
        .filter(|row| number(row, side).is_some())
        .collect();
    let first = number(picked.first()?, side)?;
    let last = number(picked.last()?, side)?;
    let mut bytes = 0;
    let code = picked
        .iter()
        .take(MAX_CODE_LINES)
        .map(|row| shown(row))
        .take_while(|line| {
            let fits = bytes == 0 || bytes + line.len() <= MAX_CODE_BYTES;
            bytes += line.len() + 1;
            fits
        })
        .collect();
    Some(Lines {
        side,
        lines: (first, last),
        code,
    })
}

/// The side lines picked without choosing one are on: the old one only when
/// every one of them was removed.
pub fn side_of_all(rows: &[Row]) -> Option<Side> {
    let mut sides = rows.iter().filter_map(side_of).peekable();
    sides.peek()?;
    Some(if sides.all(|side| side == Side::Old) {
        Side::Old
    } else {
        Side::New
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1 @@, 2 keep, 3 -old, 4 -older, 5 +new, 6 keep2, 7 -gone, 8 end, 9 @@, 10 x
    fn rows() -> Vec<Row> {
        diff::parse(
            "--- a/f\n+++ b/f\n@@ -10,6 +10,4 @@\n keep\n-old\n-older\n+new\n keep2\n-gone\n end\n@@ -40 +38 @@\n x\n",
        )
        .rows
        .split_off(1)
    }

    #[test]
    fn a_range_stays_on_its_side_and_in_its_hunk() {
        let rows = rows();
        // From the new line down: past the removed one, not into the next hunk.
        assert_eq!(reach(&rows, 5, 10, Side::New), 8);
        assert_eq!(reach(&rows, 5, 7, Side::New), 6, "the line above it");
        assert_eq!(reach(&rows, 5, 0, Side::New), 2);
        // Removed lines: not over the unchanged one to the next of them.
        assert_eq!(reach(&rows, 3, 8, Side::Old), 4);
        assert_eq!(reach(&rows, 7, 2, Side::Old), 7);
        assert_eq!(reach(&rows, 4, 3, Side::Old), 3);
        assert_eq!(reach(&rows, 1, 5, Side::New), 1, "a heading is no line");
    }

    #[test]
    fn lines_are_taken_from_one_side_only() {
        let rows = rows();
        let new = take(&rows, 2..=8, Side::New).unwrap();
        assert_eq!(new.lines, (10, 13));
        assert_eq!(new.code, ["keep", "new", "keep2", "end"]);
        let old = take(&rows, 3..=5, Side::Old).unwrap();
        assert_eq!((old.lines, old.code.len()), ((11, 12), 2));
        assert_eq!(take(&rows, 5..=5, Side::Old), None);
        assert_eq!(take(&rows, 5..=99, Side::New), None);
        assert_eq!(side_of_all(&rows[3..5]), Some(Side::Old));
        assert_eq!(side_of_all(&rows[3..6]), Some(Side::New));
        assert_eq!(side_of_all(&rows[0..1]), None);
    }

    #[test]
    fn a_huge_range_keeps_its_first_lines() {
        let mut text = String::from("--- a/f\n+++ b/f\n@@ -0,0 +1,3000 @@\n");
        text.push_str(&"+x\n".repeat(3000));
        let all = diff::parse(&text).rows;
        let taken = take(&all, 3..=all.len() - 1, Side::New).unwrap();
        assert_eq!(taken.lines, (1, 3000));
        assert_eq!(taken.code.len(), MAX_CODE_LINES);
        let wide = format!(
            "--- a/f\n+++ b/f\n@@ -0,0 +1,50 @@\n{}",
            format!("+{}\n", "y".repeat(1000)).repeat(50)
        );
        let all = diff::parse(&wide).rows;
        assert_eq!(take(&all, 3..=52, Side::New).unwrap().code.len(), 16);
    }
}
