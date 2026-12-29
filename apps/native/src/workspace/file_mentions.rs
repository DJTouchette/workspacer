//! Files of a project by name (the hub's `search.files`): the composer's
//! `@` menu (the token being typed, what a pick writes) and the palette's
//! Files.
use super::references::inside_code;
use crate::kernel::Provider;
use serde_json::Value;

/// The most an `@` query can be; longer stops being a mention.
const MAX_QUERY: usize = 200;
/// Files the menu asks for, and how many it shows before it scrolls.
pub const MENU_FILES: usize = 20;
pub const MENU_ROWS: usize = 8;

/// The `@` token the cursor ends: its byte offset (of the `@`) in the draft
/// and what follows it, without the quote of `@"…`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub query: String,
}

/// The `@…` the cursor sits at the end of, when the `@` starts a word:
/// `@src/pal`, or `@"my fi` with spaces while the quote is open. An address
/// (`me@host`), code (`` `@x` ``) and an `@` with more punctuation than a
/// path has are not mentions.
pub fn token_at(draft: &str, cursor: usize) -> Option<Token> {
    let before = draft.get(..cursor.min(draft.len()))?;
    let opens = |at: usize| {
        before[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\''))
            && !inside_code(&before[..at])
    };
    let token = |start: usize, query: &str| {
        (query.len() <= MAX_QUERY).then(|| Token {
            start,
            query: query.to_owned(),
        })
    };
    if let Some(at) = before.rfind("@\"") {
        let query = &before[at + 2..];
        if opens(at) && !query.contains(['"', '\n']) {
            return token(at, query);
        }
    }
    let word = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(at, c)| at + c.len_utf8());
    // The first that opens: a path may hold an `@` of its own.
    let start = before[word..]
        .match_indices('@')
        .map(|(at, _)| word + at)
        .find(|at| opens(*at))?;
    let query = &before[start + 1..];
    let closes = |open: char, close: char| query.contains(close) && !query.contains(open);
    let odd = query.char_indices().any(|(at, c)| match c {
        '@' => !query[..at].ends_with('/'),
        c => ",;:!?*<>|\"'`".contains(c),
    });
    if odd || closes('(', ')') || closes('[', ']') {
        return None;
    }
    token(start, query)
}

/// Where the token the cursor is in ends: past the rest of its word when the
/// cursor stands inside it (but not past the punctuation after it), or past
/// the closing quote of `@"…"`. `after` is the text that stood behind the
/// token when it was begun, which is never part of it.
pub fn token_end(draft: &str, token: &Token, cursor: usize, after: Option<&str>) -> usize {
    let own = after
        .and_then(|after| draft.strip_suffix(after))
        .map_or(draft.len(), str::len);
    let Some(rest) = draft.get(cursor..own) else {
        return cursor.min(draft.len());
    };
    if draft[token.start..].starts_with("@\"") {
        let line = rest.split('\n').next().unwrap_or_default();
        // A quote after a space opens another; it does not close this one.
        if let Some(at) = line.find('"')
            && !draft[..cursor + at].ends_with(char::is_whitespace)
        {
            return cursor + at + 1;
        }
    }
    let word = rest.split(char::is_whitespace).next().unwrap_or_default();
    let mut end = cursor + word.len();
    while end > cursor
        && let Some(last) = draft[token.start..end].chars().next_back()
    {
        let name = &draft[token.start..end];
        // `copy(1)` keeps the bracket it opened.
        let unopened = |open: char| name.matches(last).count() > name.matches(open).count();
        let ends = match last {
            ',' | ';' | ':' | '!' | '?' | '.' | '"' | '\'' | '`' => true,
            ')' => unopened('('),
            ']' => unopened('['),
            _ => false,
        };
        if !ends {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// Whether Enter alone may turn `query` into `path`: the path has it in one
/// piece. Anything looser may be an ordinary word (`@dana`), and so may a
/// folder (`@src/`) that was all that was meant.
pub fn meant(query: &str, path: &str) -> bool {
    let query = query.to_lowercase().replace('\\', "/");
    !query.trim().is_empty() && !query.ends_with('/') && path.to_lowercase().contains(&query)
}

/// How `path` (relative to the session's folder) is written in a message to
/// `provider`. Claude Code reads `@path` and attaches the file; it needs
/// quotes around a space, and around an end that is no plain letter or
/// digit. Codex's own `@` picker leaves the path alone, without the `@`. The
/// others get the `@` form, which their models read as a path.
pub fn mention(provider: &Provider, path: &str) -> String {
    let spaced = path.contains(char::is_whitespace);
    let (at, quoted) = match provider {
        Provider::Codex => ("", spaced),
        _ => (
            "@",
            spaced || !path.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'),
        ),
    };
    if quoted && !path.contains('"') {
        format!("{at}\"{path}\"")
    } else {
        format!("{at}{path}")
    }
}

/// `src/ui` and `palette.rs` of `src/ui/palette.rs`.
pub fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// `search.files`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileMatches {
    /// Relative to the searched folder, `/` between the parts, best first.
    pub paths: Vec<String>,
    /// The folder is too large for the hub to list in full.
    pub truncated: bool,
}

impl FileMatches {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            paths: value["files"]
                .as_array()?
                .iter()
                .filter_map(|file| file["path"].as_str())
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect(),
            truncated: value["truncated"] == true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_mention_starts_a_word_and_ends_at_the_cursor() {
        let at = |draft: &str| token_at(draft, draft.len()).map(|t| (t.start, t.query));
        let some = |start, query: &str| Some((start, query.to_owned()));
        assert_eq!(at("@"), some(0, ""));
        assert_eq!(at("see @src/pal"), some(4, "src/pal"));
        assert_eq!(at("one\n@été.md"), some(4, "été.md"));
        assert_eq!(at("(@main.rs"), some(1, "main.rs"));
        assert_eq!(at("@app/(group)/[id].tsx"), some(0, "app/(group)/[id].tsx"));
        assert_eq!(
            at("@node_modules/@types/x"),
            some(0, "node_modules/@types/x")
        );
        assert_eq!(at("see @\"my docs/a"), some(4, "my docs/a"));
        assert_eq!(at("mail dana@acme.com"), None);
        assert_eq!(at("git@github.com:o/r"), None);
        assert_eq!(at("@src/main.rs done"), None, "the word ended");
        assert_eq!(at("(@main.rs)"), None);
        assert_eq!(at("@main.rs,"), None);
        assert_eq!(at("@a@b"), None);
        assert_eq!(at("@\"my docs/a.txt\" "), None);
        assert_eq!(at("@\"my docs/a.txt\""), None);
        assert_eq!(at("`@decorator"), None);
        assert_eq!(at("plain"), None);
        assert_eq!(at(&format!("@{}", "x".repeat(201))), None);
        assert_eq!(
            token_at("a @one two", 6).map(|t| t.query),
            Some("one".into())
        );
        assert_eq!(token_at("é@", 1), None, "not a character boundary");
    }

    #[test]
    fn a_pick_replaces_the_whole_token() {
        let replaced = |draft: &str| {
            let cursor = draft.find('|').unwrap();
            let draft = draft.replacen('|', "", 1);
            let token = token_at(&draft, cursor).unwrap();
            draft[token.start..token_end(&draft, &token, cursor, None)].to_owned()
        };
        assert_eq!(replaced("see @src/ma|in.rs now"), "@src/main.rs");
        assert_eq!(replaced("see @src/main.rs|"), "@src/main.rs");
        assert_eq!(replaced("@ma| in.rs"), "@ma");
        assert_eq!(
            replaced("@\"my do|cs/a b.txt\" now"),
            "@\"my docs/a b.txt\""
        );
        assert_eq!(replaced("@\"my do|cs and \"that\""), "@\"my docs");
        assert_eq!(replaced("@\"my é|té\nx\""), "@\"my été");
        assert_eq!(replaced("(@src/ma|in.rs), then"), "@src/main.rs");
        assert_eq!(replaced("@app/(gr|oup)?!"), "@app/(group)");
        assert_eq!(replaced("look at @ma|."), "@ma");
        assert_eq!(replaced("say \"@ma|\""), "@ma");
        assert_eq!(replaced("@app/[i|d]]"), "@app/[id]");
    }

    #[test]
    fn a_pick_leaves_what_stood_behind_it() {
        let end = |draft: &str, after: &str| {
            let cursor = draft.find('|').unwrap();
            let draft = draft.replacen('|', "", 1);
            let token = token_at(&draft, cursor).unwrap();
            let end = token_end(&draft, &token, cursor, Some(after));
            draft[end..].to_owned()
        };
        assert_eq!(end("at @main|this file", "this file"), "this file");
        assert_eq!(end("@ma|in.rs é", " é"), " é", "typed on, then back");
        assert_eq!(end("@ma|in x", "gone"), " x");
        assert_eq!(end("@\"my do|the \"x\"", "the \"x\""), "the \"x\"");
    }

    #[test]
    fn enter_takes_only_what_was_spelled() {
        assert!(meant("pal", "src/ui/palette.rs"));
        assert!(meant("UI\\Pal", "src/ui/palette.rs"));
        assert!(!meant("dana", "src/database_name.rs"));
        assert!(!meant("src/", "src/main.rs"));
        assert!(!meant("", "src/main.rs"));
    }

    /// The forms Claude Code 2.1 attached when tried: `@src/日本` and
    /// `@copy(1)` were not found without quotes.
    #[test]
    fn each_agent_gets_a_mention_it_reads() {
        let claude = |path| mention(&Provider::Claude, path);
        assert_eq!(claude("src/main.rs"), "@src/main.rs");
        assert_eq!(claude("app/(group)/page.tsx"), "@app/(group)/page.tsx");
        assert_eq!(claude("my docs/a b.txt"), "@\"my docs/a b.txt\"");
        assert_eq!(claude("src/日本"), "@\"src/日本\"");
        assert_eq!(claude("copy(1)"), "@\"copy(1)\"");
        assert_eq!(claude("odd\"name"), "@odd\"name");
        let codex = |path| mention(&Provider::Codex, path);
        assert_eq!(codex("src/main.rs"), "src/main.rs");
        assert_eq!(codex("my docs/a.txt"), "\"my docs/a.txt\"");
    }

    #[test]
    fn replies_parse() {
        let found = FileMatches::parse(&json!({"root": "/r", "files": [
            {"path": "src/a.rs"}, {"path": ""}, {}], "more": true, "truncated": true}))
        .unwrap();
        assert_eq!(found.paths, ["src/a.rs"]);
        assert!(found.truncated);
        assert_eq!(FileMatches::parse(&json!({"ok": false})), None);
        assert_eq!(split("src/ui/a.rs"), ("src/ui", "a.rs"));
        assert_eq!(split("a.rs"), ("", "a.rs"));
    }
}
