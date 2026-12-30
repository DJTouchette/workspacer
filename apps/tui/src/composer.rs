//! The message box's text and the cursor in it: what is typed, pasted and
//! deleted, and how it is laid out on rows of a given width.
//!
//! The cursor is a byte offset that always sits between two graphemes, so an
//! emoji or an accented letter is one step and one Backspace.

use std::ops::{Deref, Range};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A tab is kept in the text and shown as this.
const TAB: &str = "    ";

#[derive(Debug, Clone, Default)]
pub struct Composer {
    text: String,
    cursor: usize,
    /// The column Up and Down aim for, while nothing else moves the cursor.
    column: Option<usize>,
    /// The width the box was last drawn at: Up and Down go by its rows.
    /// `None` before the first draw, when only new lines make rows.
    width: Option<usize>,
    /// The first row shown, when there are more than fit.
    top: usize,
}

/// A step or a deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    Start,
    End,
}

impl Composer {
    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        // A joiner or an accent typed on its own becomes part of what is
        // before it, or takes in what is after it.
        self.cursor = self.boundary_from(self.cursor);
        self.column = None;
    }

    /// Put `text` ahead of everything, leaving the cursor where it was in
    /// what was typed.
    pub fn prepend(&mut self, text: &str) {
        self.text.insert_str(0, text);
        self.cursor = self.boundary_from(self.cursor + text.len());
        self.column = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.column = None;
        self.top = 0;
    }

    /// Take the text away, leaving an empty box.
    pub fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        self.clear();
        text
    }

    /// Replace the text; the cursor goes to its end.
    pub fn set(&mut self, text: String) {
        self.text = text;
        self.cursor = self.text.len();
        self.column = None;
        self.top = 0;
    }

    pub fn go(&mut self, motion: Motion) {
        self.cursor = self.target(motion);
        self.column = None;
    }

    /// Delete from the cursor to where `motion` would take it.
    pub fn delete(&mut self, motion: Motion) {
        let to = self.target(motion);
        let range = self.cursor.min(to)..self.cursor.max(to);
        self.cursor = range.start;
        self.text.replace_range(range, "");
        self.cursor = self.boundary_from(self.cursor);
        self.column = None;
    }

    /// One row up; from the first one, to the start.
    pub fn up(&mut self) {
        let rows = self.rows(self.width.unwrap_or(usize::MAX));
        match self.row_of(&rows).checked_sub(1) {
            Some(row) => self.go_to_row(&rows, row),
            None => self.go(Motion::Start),
        }
    }

    /// One row down; from the last one, to the end.
    pub fn down(&mut self) {
        let rows = self.rows(self.width.unwrap_or(usize::MAX));
        match self.row_of(&rows) + 1 {
            row if row < rows.len() => self.go_to_row(&rows, row),
            _ => self.go(Motion::End),
        }
    }

    fn go_to_row(&mut self, rows: &[Range<usize>], row: usize) {
        let from = rows[self.row_of(rows)].start;
        let column = self
            .column
            .unwrap_or_else(|| width_of(&self.text[from..self.cursor]));
        let mut at = rows[row].start;
        let mut wide = 0;
        for grapheme in self.text[rows[row].clone()].graphemes(true) {
            wide += width_of(grapheme);
            // The end of a wrapped row is the start of the next one.
            let last = at + grapheme.len() == rows[row].end;
            let wrapped = rows.get(row + 1).is_some_and(|n| n.start == rows[row].end);
            if wide > column || (last && wrapped) {
                break;
            }
            at += grapheme.len();
        }
        self.cursor = at;
        self.column = Some(column);
    }

    fn target(&self, motion: Motion) -> usize {
        let (before, after) = self.text.split_at(self.cursor);
        match motion {
            Motion::Left => before
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(at, _)| at),
            Motion::Right => {
                self.cursor + after.graphemes(true).next().map_or(0, |next| next.len())
            }
            Motion::WordLeft => before
                .split_word_bound_indices()
                .rfind(|(_, word)| is_word(word))
                .map_or(0, |(at, _)| at),
            Motion::WordRight => after
                .split_word_bound_indices()
                .find(|(_, word)| is_word(word))
                .map_or(self.text.len(), |(at, word)| self.cursor + at + word.len()),
            Motion::LineStart => before.rfind('\n').map_or(0, |at| at + 1),
            Motion::LineEnd => after
                .find('\n')
                .map_or(self.text.len(), |at| self.cursor + at),
            Motion::Start => 0,
            Motion::End => self.text.len(),
        }
    }

    /// `at`, or the end of the grapheme it is inside of.
    fn boundary_from(&self, at: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .find(|start| *start >= at)
            .unwrap_or(self.text.len())
    }

    /// The text as rows no wider than `width`, broken after a space where
    /// there is one, which may go one column over: there the cursor has room.
    /// A row leaves out the new line that ends it.
    fn rows(&self, width: usize) -> Vec<Range<usize>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in self.text.split('\n') {
            let mut start = line_start;
            let mut wide = 0;
            // After the last space of this row, and how wide the row is there.
            let mut space = None;
            for (at, grapheme) in line.grapheme_indices(true) {
                let at = line_start + at;
                let w = width_of(grapheme);
                let hangs = grapheme == " " && wide == width;
                if wide + w > width && at > start && !hangs {
                    let (next, kept) = space.take().unwrap_or((at, wide));
                    rows.push(start..next);
                    start = next;
                    wide -= kept;
                    // What followed the space may fill the next row by itself.
                    if wide + w > width && at > start {
                        rows.push(start..at);
                        start = at;
                        wide = 0;
                    }
                }
                wide += w;
                if grapheme == " " || grapheme == "\t" {
                    space = Some((at + grapheme.len(), wide));
                }
            }
            let end = line_start + line.len();
            rows.push(start..end);
            // No room left for a cursor behind a space that hangs.
            if wide > width && line.ends_with(' ') {
                rows.push(end..end);
            }
            line_start += line.len() + 1;
        }
        rows
    }

    /// The row the cursor is on. Where one row wraps into the next, it is at
    /// the start of the next.
    fn row_of(&self, rows: &[Range<usize>]) -> usize {
        rows.iter()
            .rposition(|row| row.start <= self.cursor)
            .unwrap_or(0)
    }

    /// How many rows the text takes in a box `width` columns wide.
    pub fn height(&self, width: usize) -> usize {
        self.rows(text_width(width)).len()
    }

    /// The rows to draw in a box of `width` by `height`, scrolled so that the
    /// cursor's is among them, and where the cursor is in them.
    pub fn view(&mut self, width: usize, height: usize) -> View {
        let width = text_width(width);
        self.width = Some(width);
        let rows = self.rows(width);
        let row = self.row_of(&rows);
        let height = height.max(1);
        self.top = self
            .top
            .min(rows.len().saturating_sub(height))
            .clamp((row + 1).saturating_sub(height), row);
        let shown = &rows[self.top..rows.len().min(self.top + height)];
        View {
            rows: shown
                .iter()
                .map(|range| {
                    let text = &self.text[range.clone()];
                    if !(range.start..=range.end).contains(&self.cursor) || *range != rows[row] {
                        return Row::plain(text);
                    }
                    let (before, after) = text.split_at(self.cursor - range.start);
                    let under = after.graphemes(true).next().unwrap_or("");
                    Row {
                        before: shown_as(before),
                        cursor: Some(match under {
                            // Something to draw the cursor on.
                            "" => " ".to_string(),
                            under => shown_as(under),
                        }),
                        after: shown_as(&after[under.len()..]),
                    }
                })
                .collect(),
            above: self.top,
            below: rows.len() - self.top - shown.len(),
        }
    }
}

/// What of a [`Composer`] is on screen.
#[derive(Debug, PartialEq)]
pub struct View {
    pub rows: Vec<Row>,
    /// Rows scrolled out above and below.
    pub above: usize,
    pub below: usize,
}

/// One row, split around the cursor when that is on it.
#[derive(Debug, PartialEq)]
pub struct Row {
    pub before: String,
    pub cursor: Option<String>,
    pub after: String,
}

impl Row {
    fn plain(text: &str) -> Self {
        Row {
            before: shown_as(text),
            cursor: None,
            after: String::new(),
        }
    }
}

/// One column is kept free, for the cursor after the last letter.
fn text_width(width: usize) -> usize {
    width.saturating_sub(1).max(1)
}

fn shown_as(text: &str) -> String {
    text.replace('\t', TAB)
}

fn width_of(text: &str) -> usize {
    // By grapheme, as ratatui lays it out.
    text.graphemes(true)
        .map(|g| if g == "\t" { TAB.len() } else { g.width() })
        .sum()
}

fn is_word(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

/// Pasted text as it goes into a box of many lines: new lines are `\n`
/// (terminals send `\r`), and other control characters are left out.
pub fn pasted(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// [`pasted`], for a box of one line: a copied line's own ending is dropped,
/// and what is inside becomes a space.
pub fn pasted_line(text: &str) -> String {
    let text = pasted(text);
    text.trim_matches('\n').replace(['\n', '\t'], " ")
}

impl Deref for Composer {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<String> for Composer {
    fn from(text: String) -> Self {
        let mut composer = Composer::default();
        composer.set(text);
        composer
    }
}

impl From<&str> for Composer {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl PartialEq<&str> for Composer {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box holding `text`, its cursor at the `|` in it.
    fn at(text: &str) -> Composer {
        let cursor = text.find('|').expect("a cursor");
        let mut composer = Composer::from(text.replacen('|', "", 1));
        composer.cursor = cursor;
        composer
    }

    fn marked(composer: &Composer) -> String {
        let (before, after) = composer.split_at(composer.cursor);
        format!("{before}|{after}")
    }

    fn after(text: &str, act: impl FnOnce(&mut Composer)) -> String {
        let mut composer = at(text);
        act(&mut composer);
        marked(&composer)
    }

    #[test]
    fn typing_and_deleting_happen_at_the_cursor() {
        assert_eq!(after("he|o", |c| c.insert("ll")), "hell|o");
        assert_eq!(after("hel|lo", |c| c.delete(Motion::Left)), "he|lo");
        assert_eq!(after("hel|lo", |c| c.delete(Motion::Right)), "hel|o");
        assert_eq!(after("|lo", |c| c.delete(Motion::Left)), "|lo");
        assert_eq!(after("lo|", |c| c.delete(Motion::Right)), "lo|");
        // Over a new line, two lines become one.
        assert_eq!(after("a\n|b", |c| c.delete(Motion::Left)), "a|b");
    }

    #[test]
    fn a_letter_of_many_code_points_is_one_step() {
        let family = "👨‍👩‍👧";
        assert_eq!(
            after(&format!("a{family}|b"), |c| c.go(Motion::Left)),
            format!("a|{family}b")
        );
        assert_eq!(
            after(&format!("a{family}|b"), |c| c.delete(Motion::Left)),
            "a|b"
        );
        assert_eq!(after("e\u{301}|", |c| c.delete(Motion::Left)), "|");
        // An accent typed on its own joins the letter before it.
        assert_eq!(after("e|x", |c| c.insert("\u{301}")), "e\u{301}|x");
        // Never left inside of one that a deletion or an insertion made.
        assert_eq!(after("🇫|a🇷", |c| c.delete(Motion::Right)), "🇫🇷|");
    }

    #[test]
    fn words_lines_and_the_whole_text() {
        let text = "one, two\nthree fo|ur";
        assert_eq!(
            after(text, |c| c.go(Motion::WordLeft)),
            "one, two\nthree |four"
        );
        assert_eq!(
            after("one, two\n|three", |c| c.go(Motion::WordLeft)),
            "one, |two\nthree"
        );
        assert_eq!(
            after("one|, two\nthree", |c| c.go(Motion::WordRight)),
            "one, two|\nthree"
        );
        assert_eq!(
            after(text, |c| c.delete(Motion::WordLeft)),
            "one, two\nthree |ur"
        );
        assert_eq!(
            after(text, |c| c.go(Motion::LineStart)),
            "one, two\n|three four"
        );
        assert_eq!(after("on|e\ntwo", |c| c.go(Motion::LineEnd)), "one|\ntwo");
        assert_eq!(
            after(text, |c| c.delete(Motion::LineStart)),
            "one, two\n|ur"
        );
        assert_eq!(
            after(text, |c| c.go(Motion::Start)),
            "|one, two\nthree four"
        );
        assert_eq!(after("|", |c| c.go(Motion::WordLeft)), "|");
        assert_eq!(after("|", |c| c.go(Motion::WordRight)), "|");
    }

    #[test]
    fn up_and_down_keep_their_column_past_a_short_line() {
        let mut composer = at("long line\nab\nanother li|ne");
        composer.up();
        assert_eq!(marked(&composer), "long line\nab|\nanother line");
        composer.up();
        assert_eq!(marked(&composer), "long line|\nab\nanother line");
        composer.down();
        composer.down();
        assert_eq!(marked(&composer), "long line\nab\nanother li|ne");
        composer.down();
        assert_eq!(marked(&composer), "long line\nab\nanother line|");
        composer.go(Motion::Start);
        composer.up();
        assert_eq!(composer.cursor, 0);
    }

    fn texts(composer: &Composer, width: usize) -> Vec<&str> {
        let rows = composer.rows(width);
        rows.into_iter().map(|row| &composer.text[row]).collect()
    }

    #[test]
    fn long_lines_wrap_after_a_space_and_lose_nothing() {
        let composer = Composer::from("the quick brown\n\nfox abcdefghijkl z");
        assert_eq!(
            texts(&composer, 6),
            ["the ", "quick ", "brown", "", "fox ", "abcdef", "ghijkl ", "z"]
        );
        let words = Composer::from("hello world ");
        assert_eq!(texts(&words, 5), ["hello ", "world ", ""]);
        // Wide letters count for two columns, and one always fits.
        assert_eq!(texts(&Composer::from("漢字漢"), 5), ["漢字", "漢"]);
        assert_eq!(texts(&Composer::from("漢字"), 1), ["漢", "字"]);
        assert_eq!(texts(&Composer::from("a\n"), 5), ["a", ""]);
        assert_eq!(texts(&Composer::default(), 5), [""]);
    }

    /// Every row of any text at any width fits, and together they are the text.
    #[test]
    fn rows_fit_their_width_and_add_up_to_the_text() {
        let words = [
            "a",
            "bcd ",
            "  ",
            "漢字",
            "\n",
            "\t",
            "👨‍👩‍👧",
            "longerword",
            " e\u{301}",
        ];
        for seed in 0..400usize {
            let text: String = (0..12)
                .map(|n| words[(seed * 7 + n * n * (seed + 3)) % words.len()])
                .collect();
            let composer = Composer::from(text.as_str());
            for width in [1, 2, 4, 7, 15] {
                let rows = composer.rows(width);
                let mut at = 0;
                for (n, row) in rows.iter().enumerate() {
                    if n > 0 && text[at..row.start] == *"\n" {
                        at += 1;
                    }
                    assert_eq!(at, row.start, "{text:?} at {width}");
                    at = row.end;
                    let shown = &text[row.clone()];
                    assert!(
                        width_of(shown.strip_suffix(' ').unwrap_or(shown)) <= width
                            || shown.graphemes(true).count() == 1,
                        "{shown:?} of {text:?} at {width}"
                    );
                }
                assert_eq!(at, text.len(), "{text:?} at {width}");
            }
        }
    }

    #[test]
    fn up_and_down_follow_wrapped_rows_once_drawn() {
        let mut composer = at("the quick brown fo|x");
        // Rows of six: "the ", "quick ", "brown ", "fox".
        composer.view(7, 9);
        composer.up();
        assert_eq!(marked(&composer), "the quick br|own fox");
        composer.go(Motion::End);
        composer.insert("abc");
        composer.up();
        // Six columns in is past "brown ", whose end is the next row's start.
        assert_eq!(marked(&composer), "the quick brown| foxabc");
        composer.down();
        assert_eq!(marked(&composer), "the quick brown foxabc|");
    }

    #[test]
    fn the_view_scrolls_with_the_cursor() {
        let mut composer = Composer::from("1\n2\n3\n4\n5");
        let shown = |composer: &mut Composer| {
            let view = composer.view(10, 3);
            let rows: Vec<String> = view
                .rows
                .iter()
                .map(|r| match &r.cursor {
                    Some(c) => format!("{}[{c}]{}", r.before, r.after),
                    None => r.before.clone(),
                })
                .collect();
            (rows.join(" "), view.above, view.below)
        };
        assert_eq!(shown(&mut composer), ("3 4 5[ ]".into(), 2, 0));
        composer.up();
        composer.up();
        assert_eq!(shown(&mut composer), ("3[ ] 4 5".into(), 2, 0));
        composer.up();
        assert_eq!(shown(&mut composer), ("2[ ] 3 4".into(), 1, 1));
        composer.go(Motion::LineStart);
        assert_eq!(shown(&mut composer), ("[2] 3 4".into(), 1, 1));
        composer.clear();
        assert_eq!(shown(&mut composer), ("[ ]".into(), 0, 0));
    }

    #[test]
    fn the_cursor_is_on_one_row_only_where_a_line_wraps() {
        let mut composer = at("abcd |efgh");
        let view = composer.view(6, 5);
        assert_eq!(view.rows[0].cursor, None);
        assert_eq!(view.rows[1].cursor.as_deref(), Some("e"));
    }

    #[test]
    fn text_put_ahead_leaves_the_cursor_in_what_was_typed() {
        assert_eq!(after("ab|c", |c| c.prepend("x\n\n")), "x\n\nab|c");
    }

    #[test]
    fn pasted_text_keeps_its_lines_and_loses_its_controls() {
        assert_eq!(
            pasted("a\r\nb\rc\n\td\x1b[201~\x07\u{9b}"),
            "a\nb\nc\n\td[201~"
        );
        assert_eq!(pasted_line("/home/me\r"), "/home/me");
        assert_eq!(pasted_line("a\nb\tc\n"), "a b c");
    }
}
