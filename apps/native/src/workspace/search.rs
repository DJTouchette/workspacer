//! Text search in a project's files (`search.project`), as the file explorer
//! shows it: matches grouped by file, one row per line, the words found
//! marked in it. Parsed in `wire::dto::workspace`.
use serde_json::{Value, json};
use std::ops::Range;

/// Matches asked for; the hub says when there are more.
pub const MAX_MATCHES: usize = 500;

/// How the words are looked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// One search: an answer belongs to the whole of it, its folder included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub cwd: String,
    pub text: String,
    pub options: Options,
    /// Look in git-ignored files too, as the file tree is set to list them.
    pub include_ignored: bool,
}

impl Query {
    /// Dotfiles are searched because the tree lists them. An older hub skips
    /// them, and matches capitals exactly when the query has any.
    pub fn params(&self) -> Value {
        json!({
            "cwd": self.cwd,
            "query": self.text,
            "caseSensitive": self.options.match_case,
            "ignoreCase": !self.options.match_case,
            "wholeWord": self.options.whole_word,
            "regex": self.options.regex,
            "includeHidden": true,
            "includeIgnored": self.include_ignored,
            "preview": true,
            "maxResults": MAX_MATCHES,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub files: Vec<FileMatches>,
    /// There are more than these.
    pub truncated: bool,
    /// The hub stopped looking before it had been through every file.
    pub timed_out: bool,
    /// Some files could not be read to their end, so may hold more.
    pub skipped: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileMatches {
    /// The file on the session's machine.
    pub file: String,
    /// Its path in the project.
    pub path: String,
    /// Matches in it, counting each one on a line.
    pub count: usize,
    pub lines: Vec<LineMatch>,
}

/// A line, or a stretch of a long one, with what matched in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineMatch {
    pub line: u32,
    /// The first match's character in the line, from 1; an older hub counts
    /// only bytes, which say nothing here.
    pub character: Option<u32>,
    pub text: String,
    /// Byte ranges of `text` that matched.
    pub marks: Vec<Range<usize>>,
}

impl LineMatch {
    /// The text from `before` characters ahead of the first mark, so a match
    /// far along a line is in view, and the marks in it.
    pub fn from_match(&self, before: usize) -> (String, Vec<Range<usize>>) {
        let first = self.marks.first().map_or(0, |mark| mark.start);
        let cut = match self.text[..first].char_indices().rev().nth(before) {
            Some((ix, c)) => ix + c.len_utf8(),
            None => return (self.text.clone(), self.marks.clone()),
        };
        let lead = "…";
        let marks = self
            .marks
            .iter()
            .map(|m| m.start - cut + lead.len()..m.end - cut + lead.len())
            .collect();
        (format!("{lead}{}", &self.text[cut..]), marks)
    }
}

impl Matches {
    pub fn count(&self) -> usize {
        self.files.iter().map(|file| file.count).sum()
    }

    /// The hub's reply; `None` when it lists no results.
    pub fn read(reply: &Value) -> Option<Self> {
        let files = reply["results"]
            .as_array()?
            .iter()
            .filter_map(read_file)
            .collect();
        Some(Self {
            files,
            truncated: reply["truncated"] == true,
            timed_out: reply["timedOut"] == true,
            skipped: reply["skipped"].as_u64().is_some_and(|files| files > 0),
        })
    }
}

fn read_file(value: &Value) -> Option<FileMatches> {
    let file = value["file"].as_str().filter(|file| !file.is_empty())?;
    let found = value["matches"].as_array()?;
    let mut lines: Vec<LineMatch> = Vec::new();
    for found in found {
        let Some(next) = read_line(found) else {
            continue;
        };
        // Several matches on a line share its text: one row, each marked.
        match lines.last_mut() {
            Some(last) if last.line == next.line && last.text == next.text => {
                last.marks.extend(next.marks)
            }
            _ => lines.push(next),
        }
    }
    (!lines.is_empty()).then(|| FileMatches {
        file: file.to_owned(),
        path: value["path"].as_str().unwrap_or(file).to_owned(),
        count: found.len(),
        lines,
    })
}

fn read_line(value: &Value) -> Option<LineMatch> {
    let number = |key: &str| value[key].as_u64().and_then(|n| u32::try_from(n).ok());
    let text = value["preview"].as_str().or(value["text"].as_str())?;
    // Its characters, as byte offsets into it.
    let at = |chars: u32| {
        text.char_indices()
            .nth(chars as usize)
            .map_or(text.len(), |(ix, _)| ix)
    };
    let mark = number("start")
        .zip(number("end"))
        .map(|(a, b)| at(a)..at(b));
    Some(LineMatch {
        line: number("line")?,
        character: number("character"),
        // A tab or a control character draws as nothing, or as a box; each
        // of them is one byte, so the marks still fit.
        text: text.replace(|c: char| c.is_ascii_control(), " "),
        marks: mark.into_iter().filter(|m| m.start < m.end).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_on_one_line_share_a_row_and_marks_are_byte_ranges() {
        let reply = json!({"results":[{"file":"/w/src/a.rs","path":"src/a.rs","matches":[
            {"line":3,"column":9,"character":7,"text":"é\tcafé café","preview":"é\tcafé café","start":2,"end":6},
            {"line":3,"column":15,"character":12,"text":"é\tcafé café","preview":"é\tcafé café","start":7,"end":11},
            {"line":9,"column":1,"character":1,"text":"café","preview":"café","start":0,"end":4},
        ]}],"truncated":true});
        let matches = Matches::read(&reply).unwrap();
        assert_eq!((matches.count(), matches.truncated), (3, true));
        assert!(!matches.timed_out);
        let lines = &matches.files[0].lines;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "é café café");
        let marked: Vec<_> = lines[0]
            .marks
            .iter()
            .map(|m| &lines[0].text[m.clone()])
            .collect();
        assert_eq!(marked, ["café", "café"]);
        assert_eq!((lines[0].line, lines[0].character), (3, Some(7)));
    }

    #[test]
    fn a_match_far_along_its_line_is_brought_into_view() {
        let text = format!("{}needle needle", "é".repeat(30));
        let line = LineMatch {
            marks: vec![60..66, 67..73],
            text,
            ..Default::default()
        };
        let (text, marks) = line.from_match(4);
        assert_eq!(text, "…éééé".to_owned() + "needle needle");
        assert_eq!(
            (&text[marks[0].clone()], &text[marks[1].clone()]),
            ("needle", "needle")
        );
        assert_eq!(line.from_match(30).0, line.text);
    }

    #[test]
    fn an_older_hub_shows_lines_without_marks_and_malformed_rows_are_left_out() {
        let reply = json!({"results":[
            {"file":"/w/a","matches":[{"line":2,"column":5,"text":"x needle"},{"column":1}]},
            {"file":"","matches":[{"line":1,"column":1,"text":"x"}]},
            {"file":"/w/b","matches":[]},
        ],"truncated":false});
        let matches = Matches::read(&reply).unwrap();
        assert_eq!(matches.files.len(), 1);
        assert_eq!(matches.files[0].path, "/w/a");
        assert_eq!(
            matches.files[0].lines,
            [LineMatch {
                line: 2,
                character: None,
                text: "x needle".into(),
                marks: vec![],
            }]
        );
        assert_eq!(Matches::read(&json!({"ok":true})), None);
        // Marks past the text do not reach outside it.
        let odd = json!({"results":[{"file":"/w/a","matches":[
            {"line":1,"text":"ab","preview":"ab","start":1,"end":99},
            {"line":2,"text":"ab","preview":"ab","start":5,"end":2},
        ]}]});
        let lines = &Matches::read(&odd).unwrap().files[0].lines;
        assert_eq!(lines[0].marks, vec![1..2]);
        assert!(lines[1].marks.is_empty());
    }
}
