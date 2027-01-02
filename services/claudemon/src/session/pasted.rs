//! The mark Claude's terminal puts around a long message.
//!
//! Text pasted there that has eight lines or about a thousand characters goes
//! to the model between `<pasted_content id="da83">` and the same id closed
//! (seen on 2.1.358), and so it is in the hook and the transcript. The app
//! pastes every message: nobody wrote that mark.

/// What is between the marks where they hold all of `text`, and else `text`:
/// what a person typed around a paste stays as it is.
pub fn without_mark(text: &str) -> &str {
    let inside = || {
        let marked = text.trim().strip_prefix("<pasted_content id=\"")?;
        let (id, marked) = marked.split_once("\">\n")?;
        let end = format!("</pasted_content id=\"{id}\">");
        let inside = marked.strip_suffix(&end)?.strip_suffix('\n')?;
        (!inside.contains(&end)).then_some(inside)
    };
    inside().unwrap_or(text)
}

/// [`without_mark`] for the start of a text, which may end before its mark does.
pub fn start_without_mark(text: &str) -> &str {
    let marked = text.trim().strip_prefix("<pasted_content id=\"");
    match marked.and_then(|marked| marked.split_once("\">\n")) {
        Some((_, start)) if !start.contains("</pasted_content id=\"") => start,
        _ => without_mark(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_that_is_one_paste_loses_its_mark() {
        let marked =
            "\n\n<pasted_content id=\"da83\">\n  one\n\ntwo\n\n</pasted_content id=\"da83\">\n";
        assert_eq!(without_mark(marked), "  one\n\ntwo\n");
        // What it says of such a mark is its own.
        let other = "<pasted_content id=\"1\">\nx\n</pasted_content id=\"1\">";
        let marked =
            format!("<pasted_content id=\"da83\">\n{other}\n</pasted_content id=\"da83\">");
        assert_eq!(without_mark(&marked), other);
    }

    #[test]
    fn anything_else_stays_as_it_is() {
        let paste = "<pasted_content id=\"da83\">\none\n</pasted_content id=\"da83\">";
        for text in [
            "one",
            &format!("see {paste}"),
            &format!("{paste}\nwhat is this?"),
            &format!("{paste}\n{paste}"),
            "<pasted_content id=\"da83\">\none\n</pasted_content id=\"da84\">",
            "<pasted_content id=\"da83\">\none\n</pasted_content>",
            "<pasted_content id=\"da83\">\none",
            "<pasted_content id=\"da83\" path=\"/tmp/a\">\none\n</pasted_content id=\"da83\">",
        ] {
            assert_eq!(without_mark(text), text);
        }
    }

    #[test]
    fn the_start_of_a_paste_loses_its_mark_too() {
        for (text, start) in [
            ("<pasted_content id=\"da83\">\none tw", "one tw"),
            (
                "<pasted_content id=\"da83\">\none\n</pasted_content id=\"da83\">",
                "one",
            ),
            ("one tw", "one tw"),
        ] {
            assert_eq!(start_without_mark(text), start);
        }
        let more = "<pasted_content id=\"da83\">\none\n</pasted_content id=\"da83\">\nand";
        assert_eq!(start_without_mark(more), more);
    }
}
