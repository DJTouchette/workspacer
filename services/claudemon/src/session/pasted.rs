//! The marks Claude's terminal puts around what is pasted there.
//!
//! A long text, or one of many lines, goes to the model between
//! `<pasted_content id="da83">` and the same id closed (seen on 2.1.358), and
//! so it is in the hook and the transcript. The app pastes every message:
//! nobody wrote these marks. Messages that waited for a turn to end come as one
//! prompt, each with its own.

use std::borrow::Cow;

/// `text` in pieces, each with whether it stood between marks, which are not in
/// any of them.
fn pieces(text: &str) -> Vec<(bool, &str)> {
    const OPEN: &str = "<pasted_content id=\"";
    let (mut pieces, mut rest, mut from) = (Vec::new(), text, 0);
    while let Some(at) = rest[from..].find(OPEN).map(|at| from + at) {
        from = at + OPEN.len();
        let marked = || {
            let (id, marked) = rest[from..].split_once('"')?;
            let end = format!("\n</pasted_content id=\"{id}\">");
            marked.strip_prefix(">\n")?.split_once(&end)
        };
        if let Some((inside, after)) = marked() {
            pieces.extend([(false, &rest[..at]), (true, inside)]);
            (rest, from) = (after, 0);
        }
    }
    pieces.push((false, rest));
    pieces
}

/// What is between the marks where they hold all of `text`, and else `text`:
/// what a person typed beside a paste stays as it is, and the marks with it.
pub fn without_marks(text: &str) -> Cow<'_, str> {
    let pieces = pieces(text);
    let typed = pieces
        .iter()
        .any(|(marked, piece)| !marked && !piece.trim().is_empty());
    match &pieces[..] {
        _ if typed => text.into(),
        [_, all @ .., _] => all.iter().map(|(_, piece)| *piece).collect(),
        _ => text.into(),
    }
}

/// [`without_marks`] for the start of a text, which may end before its mark does.
pub fn start_without_mark(text: &str) -> Cow<'_, str> {
    let marked = text.trim().strip_prefix("<pasted_content id=\"");
    match marked.and_then(|marked| marked.split_once("\">\n")) {
        Some((_, start)) if !start.contains("</pasted_content id=\"") => start.into(),
        _ => without_marks(text),
    }
}

/// `text` without any such tag, also of a spelling that Claude does not read as
/// one: a tag that stands in the text it writes as `<\pasted_content id="1">`.
fn without_tags(text: &str) -> String {
    let (mut kept, mut rest) = (String::new(), text);
    while let Some(at) = rest.find('<') {
        let inside = &rest[at + 1..];
        let name = inside.trim_start_matches(['\\', '/', ' ']);
        let after = name.strip_prefix("pasted_content");
        let after = after.filter(|after| after.starts_with(['>', ' ', '/']));
        let end = after.and_then(|after| after.find(['>', '<', '\n']).map(|end| &after[end..]));
        let tag_end = end.and_then(|end| end.strip_prefix('>'));
        kept.push_str(&rest[..at + usize::from(tag_end.is_none())]);
        rest = tag_end.unwrap_or(inside);
    }
    kept + rest
}

/// The characters of `text` that tell whether it is the one that was sent:
/// without any tags, and without what a terminal changes, tabs and line ends.
pub(crate) fn plain(text: &str) -> String {
    let kept = |c: &char| !c.is_whitespace() && !c.is_control();
    let plain: String = without_tags(text).chars().filter(kept).collect();
    if !plain.is_empty() {
        return plain;
    }
    // It says nothing else.
    without_marks(text)
        .chars()
        .filter(|c| kept(c) && *c != '\\')
        .collect()
}

/// Only the letters and digits of it, whatever else an agent may change: colours
/// go, and `a` with its dots becomes one letter.
pub(crate) fn letters(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let text = without_tags(text);
    let mut parts = text.split("\x1b[");
    let first = parts.next().unwrap_or_default();
    let is_end = |c: char| ('@'..='~').contains(&c);
    let behind = parts.map(|part| part.split_once(is_end).map_or(part, |(_, text)| text));
    let all: String = std::iter::once(first).chain(behind).collect();
    all.nfc().filter(|c| c.is_alphanumeric()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(id: &str, text: &str) -> String {
        format!("\n\n<pasted_content id=\"{id}\">\n{text}\n</pasted_content id=\"{id}\">\n")
    }

    #[test]
    fn a_message_that_is_all_pasted_loses_its_marks() {
        assert_eq!(
            without_marks(&marked("da83", "  one\n\ntwo\n")),
            "  one\n\ntwo\n"
        );
        // What it says of such a mark is its own.
        let other = marked("1", "x");
        assert_eq!(without_marks(&marked("da83", &other)), other);
        // Two that Claude took as one.
        let both = marked("da83", "one") + &marked("da84", "two");
        assert_eq!(without_marks(&both), "one\n\n\ntwo");
    }

    #[test]
    fn anything_else_stays_as_it_is() {
        let paste = marked("da83", "one");
        for text in [
            "",
            "one",
            &format!("see {paste}"),
            &format!("{paste}\nwhat is this?"),
            &format!("{paste}and{paste}"),
            "<pasted_content id=\"da83\">\none\n</pasted_content id=\"da84\">",
            "<pasted_content id=\"da83\">\none\n</pasted_content>",
            "<pasted_content id=\"da83\">\none",
            "<pasted_content id=\"da83\" path=\"/tmp/a\">\none\n</pasted_content id=\"da83\">",
        ] {
            assert_eq!(without_marks(text), text);
        }
    }

    #[test]
    fn the_start_of_a_paste_loses_its_mark_too() {
        let whole = marked("da83", "one");
        for (text, start) in [
            ("<pasted_content id=\"da83\">\none tw", "one tw"),
            (&whole, "one"),
            ("one tw", "one tw"),
        ] {
            assert_eq!(start_without_mark(text), start);
        }
        let more = format!("{whole}and");
        assert_eq!(start_without_mark(&more), more);
    }

    #[test]
    fn a_text_is_known_by_its_characters_wherever_a_mark_stands() {
        let taken = format!("say ä{}", marked("da83", "one\n    two \u{1f600}"));
        assert_eq!(plain(&taken), plain("say äone\r\n\ttwo \u{1f600}"));
        for (sent, taken) in [
            (
                "see <pasted_content id=\"1\">\nx\n</pasted_content id=\"1\"> ?",
                "see <\\pasted_content id=\"1\">\nx\n<\\/pasted_content id=\"1\"> ?",
            ),
            (
                "mine: <pasted_content>x</pasted_content>",
                "mine: <\\pasted_content>x<\\/pasted_content>",
            ),
            ("<pasted_content>", "<\\pasted_content>"),
        ] {
            assert_eq!(plain(&marked("da83", taken)), plain(&marked("da84", sent)));
            assert_eq!(plain(taken), plain(sent));
            assert_eq!(letters(taken), letters(sent));
            assert_ne!(plain(sent), "");
        }
        assert_eq!(letters("a \x1b[1;31mre\u{301}d\x1b[0m!"), "ar\u{e9}d");
        // No such tag.
        for text in ["a<b>", "<pasted_contents>", "<pasted_content", "1<2\\", "<"] {
            assert_eq!(plain(text), text);
        }
    }
}
