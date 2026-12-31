//! Whether a transcript could hold a search match, read from its raw bytes.
//!
//! Most transcripts do not hold a given word, and parsing one costs far more
//! than reading it. So before a file is parsed, each of its rows is looked at
//! as bytes, and only the rows that could produce a match are parsed. A file
//! with no such row is skipped; any other is searched the ordinary way, so
//! results never depend on this module.
//!
//! What is looked for is the query's runs of ASCII letters and digits. JSON
//! writes such a run as it is, and everything that builds an item's text out
//! of a row joins its parts with something else, so a run in the text is a run
//! in the row. The exceptions are listed at [`Prefilter::doubtful`], and a row
//! with one is parsed whatever it holds. A query with no such run (accents
//! only, Chinese, punctuation) has no prefilter.

use std::io::BufRead;
use std::path::Path;

use memchr::memmem::Finder;
use serde_json::Value;
use workspacer_kernel::search_text::Words;

use super::searchable;
use crate::session::conversation::{
    codex_row_item, items_from_row, ApiErrorMarking, ConversationItem,
};
use crate::session::Provider;

/// Row bytes parsed without a match before the file is handed to the ordinary
/// path, which parses it once and keeps its text: a word every row holds
/// outside what was said (`uuid`, `message`) must not cost more than it did.
const MAX_PARSED: usize = 2 * 1024 * 1024;

/// How a transcript's rows become conversation items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rows {
    Claude,
    CodexRollout,
}

impl Rows {
    pub(super) fn of(provider: &Provider) -> Self {
        match provider {
            Provider::Codex => Self::CodexRollout,
            _ => Self::Claude,
        }
    }

    fn items(self, row: &str) -> Vec<ConversationItem> {
        match self {
            Self::Claude => serde_json::from_str::<Value>(row)
                .map(|value| items_from_row(&value, ApiErrorMarking::Tailer))
                .unwrap_or_default(),
            Self::CodexRollout => codex_row_item(row).into_iter().collect(),
        }
    }
}

/// A query's raw test; see the module docs.
pub(super) struct Prefilter {
    query: Words,
    /// The query's runs of ASCII letters and digits, longest first.
    words: Vec<Finder<'static>>,
    /// One of them could be (part of) a number, which JSON may spell
    /// differently from the text it becomes (`1e3`, `1000.0`).
    number: bool,
    /// Letters some other character lowercases into.
    has_i: bool,
    has_k: bool,
    escape: Finder<'static>,
}

impl Prefilter {
    /// The test for `query`, or `None` when raw bytes cannot answer for it.
    pub(super) fn new(query: &Words) -> Option<Self> {
        // A sigma's lowercase form depends on what follows it, which the
        // clipping of a long text changes.
        if query.iter().any(|word| word.contains(['σ', 'ς'])) {
            return None;
        }
        let mut words: Vec<&str> = query
            .iter()
            .flat_map(|word| word.split(|c: char| !c.is_ascii_alphanumeric()))
            // Any part of what is written into the text for a missing input
            // or tool name.
            .filter(|word| !["null", "tool"].iter().any(|made| made.contains(word)))
            .collect();
        if words.is_empty() {
            return None;
        }
        words.sort_by_key(|word| std::cmp::Reverse(word.len()));
        words.dedup();
        let number = words.iter().any(|word| {
            word.bytes().all(|b| b.is_ascii_digit() || b == b'e')
                && word.bytes().any(|b| b.is_ascii_digit())
        });
        Some(Self {
            query: query.clone(),
            number,
            has_i: words.iter().any(|word| word.contains('i')),
            has_k: words.iter().any(|word| word.contains('k')),
            words: words
                .iter()
                .map(|word| Finder::new(word.as_bytes()).into_owned())
                .collect(),
            escape: Finder::new(b"\\u").into_owned(),
        })
    }

    /// Whether the transcript at `path` could hold a match. Blocking. A file
    /// that cannot be read is left to the ordinary path.
    pub(super) fn may_match(&self, path: &Path, rows: Rows) -> bool {
        self.scan(path, rows).unwrap_or(true)
    }

    fn scan(&self, path: &Path, rows: Rows) -> std::io::Result<bool> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::with_capacity(256 * 1024, file);
        let (mut row, mut lower) = (Vec::new(), Vec::new());
        let mut parsed = 0;
        loop {
            row.clear();
            if reader.read_until(b'\n', &mut row)? == 0 {
                return Ok(false);
            }
            // It builds on another file.
            if rows == Rows::CodexRollout && holds(&row, b"\"history_base\":{") {
                return Ok(true);
            }
            lower.clear();
            lower.extend_from_slice(&row);
            lower.make_ascii_lowercase();
            if !self.words.iter().all(|word| word.find(&lower).is_some())
                && !self.doubtful(&lower, rows)
            {
                continue;
            }
            parsed += row.len();
            if parsed > MAX_PARSED || self.holds(&rows.items(&String::from_utf8_lossy(&row))) {
                return Ok(true);
            }
        }
    }

    /// Whether any of a row's items holds every word. Looser than the search
    /// itself, which also clips long texts, strips launch preambles and wants
    /// whole numbers: all of those only take matches away.
    fn holds(&self, items: &[ConversationItem]) -> bool {
        items.iter().any(|item| {
            searchable(item).is_some_and(|(_, text, _)| {
                let lower = text.to_lowercase();
                self.query.iter().all(|word| lower.contains(word))
            })
        })
    }

    /// Whether a word could be in this row's text and not in its bytes
    /// (`row` is lowercased).
    fn doubtful(&self, row: &[u8], rows: Rows) -> bool {
        // The only characters outside ASCII whose lowercase holds an ASCII
        // letter: the Kelvin sign and the dotted capital I.
        if (self.has_k && holds(row, "\u{212a}".as_bytes()))
            || (self.has_i && holds(row, "\u{130}".as_bytes()))
        {
            return true;
        }
        if self.escape.find_iter(row).any(|at| {
            let code = row
                .get(at + 2..at + 6)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u32::from_str_radix(hex, 16).ok());
            match code {
                // The same two, escaped.
                Some(0x212a | 0x130) => true,
                // Written as `\n` and the like when a tool's input or output
                // is shown as JSON.
                Some(0x08 | 0x09 | 0x0a | 0x0c | 0x0d) => true,
                // Terminal codes are cut out of a slash command's output, and
                // what stood on either side meets.
                Some(0x1b) => holds(row, b"command-std"),
                // A letter or digit written as an escape, or the backslash of
                // an escape in JSON inside JSON.
                Some(code) => u8::try_from(code)
                    .is_ok_and(|byte| byte.is_ascii_alphanumeric() || byte == b'\\'),
                None => false,
            }
        }) {
            return true;
        }
        match rows {
            Rows::Claude => self.number && !every_value(row, b"\"input\"", |v| starts(v, b"{\"")),
            Rows::CodexRollout => {
                // A message's parts are joined with nothing between them, and
                // a plan gets a heading.
                memchr::memmem::find_iter(row, b"\"text\"").nth(1).is_some()
                    || holds(row, b"\"plan\"")
                    || self.number
                        && !(every_value(row, b"\"output\"", |v| starts(v, b"\""))
                            && every_value(row, b"\"arguments\"", |v| {
                                starts(v, b"{")
                                    || v.strip_prefix(b"\"").is_some_and(|v| starts(v, b"{"))
                            }))
            }
        }
    }
}

fn holds(row: &[u8], bytes: &[u8]) -> bool {
    memchr::memmem::find(row, bytes).is_some()
}

fn starts(value: &[u8], with: &[u8]) -> bool {
    value.first().is_some_and(|first| with.contains(first))
}

/// Whether `test` passes for what follows each `key` and its colon.
fn every_value(row: &[u8], key: &[u8], test: impl Fn(&[u8]) -> bool) -> bool {
    memchr::memmem::find_iter(row, key).all(|at| {
        let rest = row[at + key.len()..].trim_ascii_start();
        // Not a key here: the word itself, as somebody's value.
        rest.strip_prefix(b":")
            .is_none_or(|value| test(value.trim_ascii_start()))
    })
}

#[cfg(test)]
mod tests {
    use super::super::extract;
    use super::*;

    /// Only these fold into ASCII: what [`Prefilter::doubtful`] looks for.
    #[test]
    fn two_characters_outside_ascii_lowercase_into_ascii() {
        let folding: Vec<char> = ('\u{80}'..=char::MAX)
            .filter(|c| c.to_lowercase().any(|lower| lower.is_ascii()))
            .collect();
        assert_eq!(folding, ['\u{130}', '\u{212a}']);
    }

    struct Dice(u64);
    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((self.0 >> 33) as usize) % sides
        }
        fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
            of[self.roll(of.len())]
        }
        /// Text of the kinds JSON, Unicode and the row parsers treat apart.
        fn text(&mut self) -> String {
            const PIECES: [&str; 32] = [
                "foo",
                "Bar",
                "kit",
                "ink",
                "\u{212a}",
                "\u{130}",
                "stra\u{df}e",
                "\u{391}\u{3a3}",
                "\u{c9}t\u{e9}",
                "\n",
                "\t",
                "\r",
                "\u{8}",
                "\u{c}",
                "\"",
                "\\",
                "\\u0041",
                "/",
                " ",
                " ",
                "-",
                "_",
                "12",
                "3.50",
                "1e3",
                "\u{1b}[1m",
                "\u{1b}x",
                "\u{65e5}\u{672c}",
                "\u{1f600}",
                "null",
                "{",
                "PROJ-7",
            ];
            (0..1 + self.roll(7)).map(|_| self.pick(&PIECES)).collect()
        }
        /// `text` as a JSON string, each character written in any of the ways
        /// JSON allows.
        fn string(&mut self, text: &str) -> String {
            let plain = self.roll(3) > 0;
            let mut out = String::from("\"");
            for c in text.chars() {
                if plain || self.roll(4) > 0 {
                    let quoted = serde_json::to_string(&c).unwrap();
                    out.push_str(&quoted[1..quoted.len() - 1]);
                } else if c == '/' {
                    out.push_str("\\/");
                } else {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        let hex = if self.roll(2) == 0 {
                            format!("\\u{unit:04x}")
                        } else {
                            format!("\\u{unit:04X}")
                        };
                        out.push_str(&hex);
                    }
                }
            }
            out + "\""
        }
        fn said(&mut self) -> String {
            let text = self.text();
            self.string(&text)
        }
        /// Any JSON value, numbers spelled as a writer might.
        fn value(&mut self) -> String {
            match self.roll(7) {
                0 => self
                    .pick(&[
                        "1e3",
                        "3.50",
                        "1E+2",
                        "-0",
                        "12",
                        "123456789012345678901234",
                    ])
                    .into(),
                1 => self.pick(&["null", "true"]).into(),
                2 => format!("[{}, {}]", self.said(), self.value()),
                3 => self.said(),
                _ => format!(
                    "{{\"a\":{},{} : {}}}",
                    self.said(),
                    self.said(),
                    self.value()
                ),
            }
        }
        fn claude_row(&mut self) -> String {
            let (role, content) = match self.roll(8) {
                0 => ("user", self.said()),
                1 => (
                    "user",
                    format!(
                        "[{{\"type\":\"text\",\"text\":{}}},{{\"type\":\"text\",\"text\":{}}}]",
                        self.said(),
                        self.said()
                    ),
                ),
                2 => {
                    let (name, args, out) = (self.text(), self.text(), self.text());
                    let text = format!(
                        "<command-name>/{name}</command-name><command-args>{args}</command-args>\
                         <local-command-stdout>{out}</local-command-stdout>"
                    );
                    ("user", self.string(&text))
                }
                3 => (
                    "user",
                    format!(
                        "[{{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}]",
                        self.said()
                    ),
                ),
                4 => ("assistant", "[{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\"}]".into()),
                5 | 6 => (
                    "assistant",
                    format!(
                        "[{{\"type\":\"tool_use\",\"id\":\"t\",\"name\":{},\"input\" : {}}}]",
                        self.said(),
                        self.value()
                    ),
                ),
                _ => ("assistant", format!("[{{\"type\":\"text\",\"text\":{}}}]", self.said())),
            };
            let failed = self.roll(5) == 0;
            format!(
                "{{\"type\":\"{role}\",\"isApiErrorMessage\":{failed},\"message\":{{\"role\":\"{role}\",\"content\":{content}}}}}"
            )
        }
        fn codex_row(&mut self) -> String {
            let payload = match self.roll(6) {
                0 | 1 => {
                    let parts: Vec<String> = (0..1 + self.roll(3))
                        .map(|_| format!("{{\"type\":\"input_text\",\"text\":{}}}", self.said()))
                        .collect();
                    format!(
                        "\"type\":\"message\",\"role\":\"{}\",\"content\":[{}]",
                        self.pick(&["user", "assistant"]),
                        parts.join(",")
                    )
                }
                2 => {
                    let arguments = match self.roll(4) {
                        0 => self.value(),
                        1 => return "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\"}}".into(),
                        // JSON inside a JSON string, escaped twice.
                        _ => {
                            let inner = self.value();
                            self.string(&inner)
                        }
                    };
                    format!(
                        "\"type\":\"function_call\",\"name\":{},\"arguments\":{arguments}",
                        self.said()
                    )
                }
                3 => {
                    let patch = format!("*** Update File: {}\n+{}", self.text(), self.text());
                    format!(
                        "\"type\":\"custom_tool_call\",\"name\":\"apply_patch\",\"input\":{}",
                        self.string(&patch)
                    )
                }
                4 => {
                    let envelope = format!(
                        "{{\"output\":{},\"metadata\":{{\"exit_code\":0}}}}",
                        self.said()
                    );
                    format!(
                        "\"type\":\"custom_tool_call_output\",\"output\":{}",
                        self.string(&envelope)
                    )
                }
                _ => format!(
                    "\"type\":\"function_call_output\",\"output\":{}",
                    self.value()
                ),
            };
            format!("{{\"type\":\"response_item\",\"payload\":{{{payload}}}}}")
        }
    }

    /// Any piece of any text a search would look in is one the prefilter lets
    /// through, however the transcript spells it.
    #[test]
    fn nothing_findable_is_filtered_out() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut dice = Dice(7);
        let (mut asked, mut refused) = (0, 0);
        for round in 0..6000 {
            let rows = [Rows::Claude, Rows::CodexRollout][round % 2];
            let row = match rows {
                Rows::Claude => dice.claude_row(),
                Rows::CodexRollout => dice.codex_row(),
            };
            std::fs::write(file.path(), format!("{{}}\n{row}\n")).unwrap();
            for entry in extract(&rows.items(&row)) {
                let chars: Vec<char> = entry.lower.chars().collect();
                for _ in 0..8 {
                    let from = dice.roll(chars.len());
                    let piece: String = chars[from..].iter().take(2 + dice.roll(9)).collect();
                    let needle = Words::new(&piece);
                    if needle.chars() < 2 || !needle.all_in(&entry.lower) {
                        continue;
                    }
                    let Some(prefilter) = Prefilter::new(&needle) else {
                        continue;
                    };
                    asked += 1;
                    assert!(
                        prefilter.may_match(file.path(), rows),
                        "{needle:?} is in {:?}, from {row}",
                        entry.text
                    );
                }
            }
            // And it does refuse: a word no row holds.
            let absent = Prefilter::new(&Words::new("zebra crossing")).unwrap();
            refused += usize::from(!absent.may_match(file.path(), rows));
        }
        assert!(asked > 10_000, "{asked} pieces asked about");
        assert_eq!(refused, 6000);
    }

    #[test]
    fn a_word_every_row_holds_outside_its_text_is_left_to_the_ordinary_path() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let row = format!(
            "{{\"type\":\"user\",\"uuid\":\"u\",\"message\":{{\"role\":\"user\",\"content\":\"{}\"}}}}\n",
            "said ".repeat(2000)
        );
        let uuid = Prefilter::new(&Words::new("uuid")).unwrap();
        std::fs::write(file.path(), row.repeat(3)).unwrap();
        assert!(
            !uuid.may_match(file.path(), Rows::Claude),
            "parsed, not said"
        );
        std::fs::write(file.path(), row.repeat(MAX_PARSED / row.len() + 1)).unwrap();
        assert!(uuid.may_match(file.path(), Rows::Claude));
    }
}
