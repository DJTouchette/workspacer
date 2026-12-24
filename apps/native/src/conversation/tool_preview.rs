//! Pure, bounded presentation of recorded tool arguments. Never reads live files.
use serde_json::Value;
use std::ops::Range;

#[derive(Debug, PartialEq)]
pub struct CodePreview {
    pub label: String,
    pub language: &'static str,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct ToolPreview {
    pub title: String,
    pub description: String,
    pub target: String,
    pub working_directory: String,
    pub blocks: Vec<CodePreview>,
    pub added: usize,
    pub removed: usize,
    pub file_edit: bool,
}

fn field<'a>(value: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| {
            value
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default()
}

/// Decode argv or an unambiguous shell launcher for display only. The retained
/// arguments (and Copy all) stay exact; nothing here is evaluated or executed.
fn command_text(input: &Value) -> String {
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .or_else(|| input.get("CommandLine"));
    let Some(command) = command else {
        return String::new();
    };
    let words = if let Some(args) = command.as_array() {
        args.iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|args| args.into_iter().map(str::to_owned).collect::<Vec<_>>())
    } else {
        command.as_str().and_then(|s| shell_words::split(s).ok())
    };
    if let Some(args) = &words {
        let shell = args
            .first()
            .map(|s| s.rsplit('/').next().unwrap_or(s))
            .unwrap_or_default();
        if args.len() == 3
            && matches!(shell, "bash" | "sh" | "zsh" | "dash")
            && matches!(args[1].as_str(), "-c" | "-lc" | "-cl")
        {
            return args[2].clone();
        }
    }
    command.as_str().map(str::to_owned).unwrap_or_else(|| {
        words
            .map(|args| {
                args.iter()
                    .map(|arg| shell_words::quote(arg).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_else(|| command.to_string())
    })
}

fn command_title(command: &str) -> String {
    let words = shell_words::split(command).unwrap_or_default();
    let executable = words
        .first()
        .map(|s| s.rsplit('/').next().unwrap_or(s))
        .unwrap_or_default();
    if executable.is_empty() {
        return "Run command".into();
    }
    let subcommand = words.get(1).filter(|s| {
        matches!(
            executable,
            "cargo" | "git" | "npm" | "pnpm" | "yarn" | "go" | "make"
        ) && s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
    });
    format!(
        "Run {executable}{}",
        subcommand.map(|s| format!(" {s}")).unwrap_or_default()
    )
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn language(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => "rust",
        "go" => "go",
        "ts" => "typescript",
        "tsx" | "jsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "rb" => "ruby",
        "ex" | "exs" => "elixir",
        "json" | "jsonc" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "html" | "htm" => "html",
        "css" => "css",
        "sql" => "sql",
        "sh" | "bash" | "zsh" => "bash",
        "c" | "h" => "c",
        "cpp" | "hpp" => "cpp",
        "cs" => "csharp",
        "java" => "java",
        "swift" => "swift",
        "md" => "markdown",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

/// A fence longer than every backtick run keeps arbitrary tool output literal.
pub fn fenced(language: &str, text: &str) -> String {
    let mut run = 0;
    let mut longest = 2;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence}{language}\n{text}\n{fence}")
}

impl ToolPreview {
    fn block(&mut self, label: impl Into<String>, language: &'static str, text: &str) {
        if !text.is_empty() {
            self.blocks.push(CodePreview {
                label: label.into(),
                language,
                text: text.into(),
            });
        }
    }

    fn diff(&mut self, path: &str, text: &str) {
        self.added += text
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count();
        self.removed += text
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count();
        self.block(if path.is_empty() { "Patch" } else { path }, "diff", text);
    }

    fn patch(&mut self, fallback_path: &str, patch: &str) {
        // Use the same file boundaries as History and the changed-files footer,
        // including unified deletions whose new path is /dev/null.
        let tool = crate::conversation::presentation::Tool {
            name: "apply_patch".into(),
            input: serde_json::json!({"file_path":fallback_path,"diff":patch}).to_string(),
            ..Default::default()
        };
        let changes = tool.changes();
        if changes.is_empty() {
            self.diff(fallback_path, patch);
            return;
        }
        for change in changes {
            if self.target.is_empty() {
                self.target = change.path.clone();
            }
            self.diff(&change.path, &change.diff);
        }
    }
}

pub fn parse(name: &str, raw: &str, output: Option<&str>) -> ToolPreview {
    let input: Value = serde_json::from_str(raw).unwrap_or(Value::String(raw.into()));
    let short = name.rsplit("__").next().unwrap_or(name);
    let short = short.rsplit('.').next().unwrap_or(short);
    let normalized = short.to_ascii_lowercase();
    let path = field(
        &input,
        &[
            "file_path",
            "filePath",
            "path",
            "Path",
            "filename",
            "TargetFile",
            "AbsolutePath",
        ],
    );
    let mut preview = ToolPreview {
        title: short.into(),
        description: field(&input, &["description", "toolSummary", "title", "summary"])
            .trim()
            .into(),
        target: path.into(),
        working_directory: field(&input, &["workdir", "cwd", "working_directory"]).into(),
        ..Default::default()
    };
    match normalized.as_str() {
        "edit" | "edit_file" | "multiedit" | "str_replace_editor" => {
            preview.title = "Edit file".into();
            preview.file_edit = true;
            let edits = input.get("edits").and_then(Value::as_array);
            for edit in edits
                .map(|v| v.as_slice())
                .unwrap_or(std::slice::from_ref(&input))
            {
                let old = field(
                    edit,
                    &["old_string", "oldString", "old_str", "oldText", "Target"],
                );
                let new = field(
                    edit,
                    &[
                        "new_string",
                        "newString",
                        "new_str",
                        "newText",
                        "Replacement",
                    ],
                );
                preview.removed += old.lines().count();
                preview.added += new.lines().count();
                preview.block("Before", language(path), old);
                preview.block("After", language(path), new);
            }
        }
        "write" | "write_file" | "create_file" => {
            preview.title = "Write file".into();
            preview.file_edit = true;
            let content = field(&input, &["content", "Content", "text", "file_text"]);
            preview.block(path, language(path), content);
        }
        // Codex Persistent mode waiting between checks (no tokens spent).
        "sleep" => {
            preview.title = "Resting".into();
            if let Some(ms) = input.get("durationMs").and_then(Value::as_i64) {
                preview.target = format!(
                    "Waited up to {}",
                    crate::conversation::timing::duration_label(ms)
                );
            }
        }
        "apply_patch" | "patch" => {
            preview.title = "Edit files".into();
            preview.file_edit = true;
            if let Some(changes) = input.get("changes").and_then(Value::as_array) {
                for change in changes {
                    preview.diff(
                        field(change, &["path", "file_path"]),
                        field(change, &["diff", "patch"]),
                    );
                }
            } else {
                let patch = input
                    .as_str()
                    .unwrap_or_else(|| field(&input, &["patch", "diff", "input"]));
                preview.patch(path, patch);
            }
        }
        "read" | "read_file" => {
            preview.title = "Read file".into();
            if let Some(output) = output {
                // Claude's cat -n style prefixes aren't part of the source language.
                let text = output
                    .lines()
                    .map(|l| {
                        if let Some((number, code)) = l.split_once('\t')
                            && number.trim().parse::<usize>().is_ok()
                        {
                            return code;
                        }
                        if let Some((number, code)) = l.split_once('→')
                            && number.trim().parse::<usize>().is_ok()
                        {
                            return code;
                        }
                        l
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                preview.block(path, language(path), &text);
            }
        }
        "bash" | "shell" | "exec_command" | "run_command" | "terminal" => {
            let command = command_text(&input);
            preview.title = command_title(&command);
            preview.target = command
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ↵ ");
            preview.block("Command", "bash", &command);
        }
        // Claude Code's Code Mode: one JavaScript script that makes the real
        // tool calls (each also arrives as a card of its own on the stream).
        "repl" | "eval" => {
            let code = field(&input, &["code"]);
            preview.title = "Run script".into();
            preview.target = one_line(
                code.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or(""),
            );
            if !code.is_empty() {
                preview.block("Script", "javascript", code);
            }
        }
        "grep" | "search" | "search_web" | "grep_search" | "recon_grep" | "recon_search" => {
            preview.title = "Search".into();
            let query = field(&input, &["pattern", "query", "Query"]);
            if !query.is_empty() {
                preview.target = if path.is_empty() {
                    one_line(query)
                } else {
                    format!("{} in {path}", one_line(query))
                };
            }
        }
        "glob" | "find_by_name" => preview.title = "Find files".into(),
        "list" | "list_directory" | "list_dir" => preview.title = "List directory".into(),
        _ => {}
    }
    if !preview.description.is_empty() {
        preview.title = one_line(&preview.description);
    }
    if preview.target.is_empty() {
        preview.target = one_line(field(
            &input,
            &[
                "query", "Query", "pattern", "url", "symbol", "name", "Role", "prompt", "Prompt",
            ],
        ));
    }
    if preview.target.is_empty() {
        if let Some(args) = input.get("args").and_then(Value::as_array) {
            preview.target = args
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
        } else {
            preview.target = one_line(field(&input, &["code", "input", "task", "message"]));
        }
    }
    if preview.blocks.is_empty() {
        let pretty = serde_json::to_string_pretty(&input).unwrap_or_else(|_| raw.into());
        preview.block("Arguments", "json", &pretty);
    }
    if !matches!(normalized.as_str(), "read" | "read_file")
        && let Some(output) = output.filter(|o| !o.is_empty())
    {
        let lang = if serde_json::from_str::<Value>(output).is_ok() {
            "json"
        } else {
            "text"
        };
        preview.block("Output", lang, output);
    }
    preview
}

/// A concise description derived only from recorded arguments.
pub fn overview(name: &str, input: &str) -> String {
    let preview = parse(name, input, None);
    let text = if preview.target.is_empty() || preview.target == preview.title {
        preview.title
    } else {
        format!("{} · {}", preview.title, preview.target)
    };
    let mut chars = text.chars();
    let short: String = chars.by_ref().take(180).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

/// One-line overview of a run of tool calls, as the desktop WorkCard header.
#[derive(Debug, Default, PartialEq)]
pub struct WorkSummary {
    pub text: String,
    pub added: usize,
    pub removed: usize,
    pub failed: usize,
    /// Calls turned down: they never ran, so they are not failures.
    pub denied: usize,
    pub running: usize,
    /// First call to last result, only once every call has finished.
    pub duration_ms: Option<i64>,
}

pub fn summarize_work<'a>(
    rows: impl IntoIterator<Item = &'a crate::conversation::transcript::Row>,
) -> WorkSummary {
    let mut summary = WorkSummary::default();
    let mut files = std::collections::BTreeSet::new();
    let (mut commands, mut reads, mut searches, mut other) = (0, 0, 0, 0);
    let mut scripts = 0;
    let (mut start, mut end, mut finished) = (None::<i64>, None::<i64>, true);
    for row in rows {
        let Some(tool) = &row.tool else { continue };
        let preview = parse(&tool.name, &tool.input, None);
        summary.added += preview.added;
        summary.removed += preview.removed;
        if row.decision.as_ref().is_some_and(|d| d.denied()) {
            summary.denied += 1;
        } else if tool.is_error {
            summary.failed += 1;
        } else if !tool.complete {
            summary.running += 1;
        }
        match tool.category() {
            "Edit" => {
                files.insert(tool.target());
            }
            "Command" => commands += 1,
            "Read" => reads += 1,
            "Search" => searches += 1,
            "Code" => scripts += 1,
            _ => other += 1,
        }
        start = match (start, row.timestamp_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match tool.completed_at_ms {
            Some(done) => end = Some(end.map_or(done, |e: i64| e.max(done))),
            None => finished = false,
        }
    }
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if !files.is_empty() {
        parts.push(plural(files.len(), "file changed", "files changed"));
    }
    if scripts > 0 {
        parts.push(plural(scripts, "script", "scripts"));
    }
    if commands > 0 {
        parts.push(plural(commands, "command", "commands"));
    }
    if reads > 0 {
        parts.push(format!("read {reads}"));
    }
    if searches > 0 {
        parts.push(plural(searches, "search", "searches"));
    }
    if other > 0 {
        parts.push(plural(other, "other tool", "other tools"));
    }
    summary.text = parts.join(" · ");
    summary.duration_ms = match (finished, start, end) {
        (true, Some(start), Some(end)) if end >= start => Some(end - start),
        _ => None,
    };
    summary
}

/// How the transcript folds a turn's work together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Grouping {
    /// A card per run of adjacent tool calls.
    #[default]
    Calls,
    /// One card per turn: the agent's notes between calls join it.
    Turn,
    /// Simple mode: one closed line per run of work. Thinking, plan changes,
    /// skills and short notes between calls fold into it as well.
    Simple,
}

impl Grouping {
    /// Rows one work card may hold.
    fn cap(self) -> usize {
        match self {
            Self::Calls => 12,
            Self::Turn => 48,
            Self::Simple => 96,
        }
    }
}

/// Only regular adjacent tool calls group; orchestration remains independently
/// visible. `Turn` and `Simple` also take in the assistant text *between*
/// regular calls as narration, so a turn's work reads as one card; text before
/// the first call or after the last stays a normal message.
pub fn group_span(rows: &Rows, ix: usize, grouping: Grouping) -> Option<Range<usize>> {
    let member = |i: usize| rows.get(i).is_some_and(|r| part(r, grouping).is_some());
    if !member(ix) {
        return None;
    }
    let mut start = ix;
    while start > 0 && member(start - 1) {
        start -= 1;
    }
    let mut end = ix + 1;
    while member(end) {
        end += 1;
    }
    cards(rows, start..end, grouping).find(|card| card.contains(&ix))
}

/// [`group_span`] of every row, in one pass: a view that draws a long run
/// asks for each of its rows.
pub fn group_spans(rows: &Rows, grouping: Grouping) -> Vec<Option<Range<usize>>> {
    let mut spans = vec![None; rows.len()];
    let mut start = 0;
    for ix in 0..=rows.len() {
        if rows.get(ix).is_some_and(|r| part(r, grouping).is_some()) {
            continue;
        }
        for card in cards(rows, start..ix, grouping) {
            spans[card.clone()].fill(Some(card));
        }
        start = ix + 1;
    }
    spans
}

type Rows = std::collections::VecDeque<std::sync::Arc<crate::conversation::transcript::Row>>;

/// What a row is to a work card.
#[derive(PartialEq)]
enum Part {
    Work,
    Note,
}

fn part(
    row: &std::sync::Arc<crate::conversation::transcript::Row>,
    grouping: Grouping,
) -> Option<Part> {
    let simple = grouping == Grouping::Simple;
    // A question's or a plan's receipt is a card of its own.
    if row.decision.as_ref().is_some_and(|d| d.is_receipt()) {
        return None;
    }
    match &row.tool {
        Some(tool) => match tool.category() {
            "Subagent" | "Workflow" => None,
            "Skill" => simple.then_some(Part::Work),
            _ => Some(Part::Work),
        },
        None if simple && matches!(row.role.as_str(), "Thinking" | "Plan") => Some(Part::Work),
        None => match grouping {
            Grouping::Calls => false,
            Grouping::Turn => is_note(row),
            Grouping::Simple => is_note(row) && is_aside(&row.text),
        }
        .then_some(Part::Note),
    }
}

/// The cards of a run of adjacent members: without the notes at its ends, and
/// bounded, since a long burst must not build thousands of tool cards inside
/// one virtual-list item.
fn cards(rows: &Rows, run: Range<usize>, grouping: Grouping) -> impl Iterator<Item = Range<usize>> {
    let note = |i: usize| part(&rows[i], grouping) == Some(Part::Note);
    let Range { mut start, mut end } = run;
    while start < end && note(start) {
        start += 1;
    }
    while end > start && note(end - 1) {
        end -= 1;
    }
    let cap = grouping.cap();
    (start..end)
        .step_by(cap)
        .map(move |first| first..end.min(first + cap))
}

/// Assistant prose that a merged work card shows as narration between calls.
pub fn is_note(row: &std::sync::Arc<crate::conversation::transcript::Row>) -> bool {
    row.tool.is_none() && row.role == "Assistant"
}

/// A passing remark ("Now the tests."), which simple mode may fold away. An
/// answer, an error or a usage limit stays in view wherever it comes.
fn is_aside(text: &str) -> bool {
    let text = text.trim();
    text.len() <= 280
        && text.lines().count() <= 3
        && !text.starts_with("⚠️")
        && !text.contains("```")
        && !text.ends_with('?')
        && crate::conversation::presentation::usage_limit(text).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overview_uses_actions_and_recorded_targets() {
        assert_eq!(
            overview("Read", r#"{"file_path":"src/main.rs"}"#),
            "Read file · src/main.rs"
        );
        assert_eq!(
            overview(
                "Bash",
                r#"{"command":"cargo test","description":"Check the parser regressions"}"#
            ),
            "Check the parser regressions · cargo test"
        );
        assert_eq!(
            overview(
                "mcp__rivet__recon_search",
                r#"{"args":["timestamp_label"]}"#
            ),
            "Search · timestamp_label"
        );
        assert!(
            overview(
                "Search",
                &serde_json::json!({"query":"é".repeat(500)}).to_string()
            )
            .chars()
            .count()
                <= 181
        );
    }

    #[test]
    fn grouping_stops_at_prose_and_dispatches() {
        use crate::{conversation::presentation::Tool, conversation::transcript::Row};
        use std::{collections::VecDeque, sync::Arc};
        let tool = |name: &str| {
            Arc::new(Row {
                tool: Some(Tool {
                    name: name.into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let rows = VecDeque::from(vec![
            tool("Read"),
            tool("Bash"),
            tool("Grep"),
            Arc::new(Row::default()),
            tool("Read"),
            tool("Read"),
            tool("Task"),
        ]);
        assert_eq!(group_span(&rows, 0, Grouping::Calls), Some(0..3));
        assert_eq!(group_span(&rows, 2, Grouping::Calls), Some(0..3));
        assert_eq!(group_span(&rows, 4, Grouping::Calls), Some(4..6));
        assert_eq!(group_span(&rows, 3, Grouping::Calls), None);
        assert_eq!(group_span(&rows, 6, Grouping::Calls), None);
        let long = (0..40).map(|_| tool("Read")).collect();
        assert_eq!(group_span(&long, 11, Grouping::Calls), Some(0..12));
        assert_eq!(group_span(&long, 12, Grouping::Calls), Some(12..24));
        assert_eq!(group_span(&long, 39, Grouping::Calls), Some(36..40));
    }

    #[test]
    fn merged_turns_carry_notes_between_calls_only() {
        use crate::{conversation::presentation::Tool, conversation::transcript::Row};
        use std::{collections::VecDeque, sync::Arc};
        let tool = |name: &str| {
            Arc::new(Row {
                role: "Assistant".into(),
                tool: Some(Tool {
                    name: name.into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let text = |role: &str| {
            Arc::new(Row {
                role: role.into(),
                text: "Checking the tests next.".into(),
                ..Default::default()
            })
        };
        let rows = VecDeque::from(vec![
            text("You"),
            text("Assistant"),
            tool("Read"),
            text("Assistant"),
            tool("Bash"),
            text("Assistant"),
            text("Assistant"),
            tool("Grep"),
            text("Assistant"),
            tool("Task"),
            tool("Read"),
            text("You"),
        ]);
        // Leading and trailing prose stay messages; interior prose joins.
        assert_eq!(group_span(&rows, 1, Grouping::Turn), None);
        assert_eq!(group_span(&rows, 2, Grouping::Turn), Some(2..8));
        assert_eq!(group_span(&rows, 5, Grouping::Turn), Some(2..8));
        assert_eq!(group_span(&rows, 8, Grouping::Turn), None);
        // Orchestration and user turns still break the card.
        assert_eq!(group_span(&rows, 9, Grouping::Turn), None);
        assert_eq!(group_span(&rows, 10, Grouping::Turn), Some(10..11));
        // Off, prose splits cards exactly as before.
        assert_eq!(group_span(&rows, 3, Grouping::Calls), None);
        assert_eq!(group_span(&rows, 4, Grouping::Calls), Some(4..5));
        let long: VecDeque<_> = (0..100)
            .map(|n| {
                if n % 2 == 0 {
                    tool("Read")
                } else {
                    text("Assistant")
                }
            })
            .collect();
        assert_eq!(group_span(&long, 0, Grouping::Turn), Some(0..48));
        assert_eq!(group_span(&long, 98, Grouping::Turn), Some(96..99));
    }

    #[test]
    fn simple_mode_folds_work_and_asides_but_never_an_answer() {
        use crate::{conversation::presentation::Tool, conversation::transcript::Row};
        use std::{collections::VecDeque, sync::Arc};
        let tool = |name: &str| {
            Arc::new(Row {
                role: "Assistant".into(),
                tool: Some(Tool {
                    name: name.into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let text = |role: &str, text: &str| {
            Arc::new(Row {
                role: role.into(),
                text: text.into(),
                ..Default::default()
            })
        };
        let span = |rows: &VecDeque<_>, ix| group_span(rows, ix, Grouping::Simple);
        let rows = VecDeque::from(vec![
            text("You", "Fix it"),
            text("Thinking", "Where is it?"),
            text("Assistant", "Looking."),
            tool("Read"),
            text("Plan", "1. Fix"),
            tool("Skill"),
            text("Thinking", "Done."),
            text("Assistant", "Fixed."),
            tool("Task"),
            text("Thinking", "Next."),
            text("You", "Thanks"),
        ]);
        for ix in 1..7 {
            assert_eq!(span(&rows, ix), Some(1..7), "row {ix}");
        }
        for ix in [0, 7, 8, 10] {
            assert_eq!(span(&rows, ix), None, "row {ix}");
        }
        assert_eq!(span(&rows, 9), Some(9..10));
        for grouping in [Grouping::Calls, Grouping::Turn, Grouping::Simple] {
            let one_by_one: Vec<_> = (0..rows.len())
                .map(|ix| group_span(&rows, ix, grouping))
                .collect();
            assert_eq!(group_spans(&rows, grouping), one_by_one, "{grouping:?}");
        }
        // Text worth reading splits the work instead of folding into it.
        for kept in [
            "x".repeat(281),
            "a\nb\nc\nd".into(),
            "Use this:\n```sh\nls\n```".into(),
            "⚠️ Error: overloaded".into(),
            "Should I drop the table?".into(),
        ] {
            let rows = VecDeque::from(vec![tool("Read"), text("Assistant", &kept), tool("Bash")]);
            assert_eq!(span(&rows, 0), Some(0..1), "{kept}");
            assert_eq!(span(&rows, 1), None, "{kept}");
            assert_eq!(span(&rows, 2), Some(2..3), "{kept}");
        }
        let long = (0..200).map(|_| tool("Read")).collect();
        assert_eq!(span(&long, 199), Some(192..200));
        assert_eq!(
            group_spans(&long, Grouping::Simple)[199],
            Some(192..200),
            "split at the same places"
        );
    }

    #[test]
    fn work_summary_counts_like_the_desktop_card() {
        use crate::{conversation::presentation::Tool, conversation::transcript::Row};
        let row = |name: &str, input: serde_json::Value, at: i64, done: Option<i64>| Row {
            timestamp_ms: Some(at),
            tool: Some(Tool {
                name: name.into(),
                input: input.to_string(),
                complete: done.is_some(),
                completed_at_ms: done,
                ..Default::default()
            }),
            ..Default::default()
        };
        let rows = [
            row(
                "Edit",
                json!({"file_path":"a.rs","old_string":"x","new_string":"y\nz"}),
                10,
                Some(20),
            ),
            row(
                "Edit",
                json!({"file_path":"a.rs","old_string":"q","new_string":"r"}),
                20,
                Some(30),
            ),
            row("Bash", json!({"command":"cargo test"}), 30, Some(900)),
            row("Read", json!({"file_path":"b.rs"}), 40, Some(50)),
            row("Grep", json!({"pattern":"fn"}), 50, Some(60)),
        ];
        let summary = summarize_work(rows.iter());
        assert_eq!(
            summary.text,
            "1 file changed · 1 command · read 1 · 1 search"
        );
        assert_eq!((summary.added, summary.removed), (3, 2));
        assert_eq!(summary.duration_ms, Some(890));
        let running = [row("Bash", json!({"command":"sleep 9"}), 0, None)];
        let summary = summarize_work(running.iter());
        assert_eq!((summary.running, summary.duration_ms), (1, None));
    }

    #[test]
    fn code_mode_scripts_read_as_scripts_and_their_edits_as_changes() {
        use crate::{conversation::presentation::Tool, conversation::transcript::Row};
        let code = "\n  const [defs] = await Promise.all([$`rg -l retryPolicy src`.text()]);\n  await edit(defs.trim(), 'maxAttempts: 3', 'maxAttempts: 5');";
        let described = parse(
            "REPL",
            &json!({"code": code, "description": "Bump the retry limit"}).to_string(),
            Some("{\"edited\":\"src/retry.ts\"}"),
        );
        assert_eq!(described.title, "Bump the retry limit");
        assert_eq!(
            described.target,
            "const [defs] = await Promise.all([$`rg -l retryPolicy src`.text()]);"
        );
        assert_eq!(described.blocks[0].label, "Script");
        assert_eq!(described.blocks[0].language, "javascript");
        assert_eq!(described.blocks[0].text, code);
        assert_eq!(described.blocks[1].label, "Output");
        let bare = parse("Eval", &json!({"code": "1 + 1"}).to_string(), None);
        assert_eq!(bare.title, "Run script");
        assert_eq!(bare.target, "1 + 1");

        let tool = |id: &str, name: &str, input: Value| Row {
            tool: Some(Tool {
                id: id.into(),
                name: name.into(),
                input: input.to_string(),
                complete: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let script = tool(
            "toolu_1",
            "REPL",
            json!({"code": code, "description": "Bump"}),
        );
        assert_eq!(script.tool.as_ref().unwrap().category(), "Code");
        assert_eq!(script.tool.as_ref().unwrap().target(), "Bump");
        // The script's own Edit (stream cards) counts as a changed file.
        let edit = tool(
            "repl_2",
            "Edit",
            json!({"file_path": "src/retry.ts", "old_string": "maxAttempts: 3", "new_string": "maxAttempts: 5"}),
        );
        let rows = [script, edit];
        assert_eq!(
            summarize_work(rows.iter()).text,
            "1 file changed · 1 script"
        );
        let changes = crate::conversation::presentation::turn_changes(rows.iter());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "src/retry.ts");
    }

    #[test]
    fn command_descriptions_and_wrapped_commands_are_readable() {
        let p = parse("Bash", &json!({"description":"Run the native test suite", "command":"/usr/bin/bash -lc 'cargo test --locked'", "cwd":"/work/project"}).to_string(), Some("passed"));
        assert_eq!(p.title, "Run the native test suite");
        assert_eq!(p.target, "cargo test --locked");
        assert_eq!(p.blocks[0].text, "cargo test --locked");
        assert_eq!(p.working_directory, "/work/project");
        assert_eq!(p.blocks[1].label, "Output");
    }

    #[test]
    fn command_arrays_preserve_quotes_and_complex_shell_commands() {
        let p = parse(
            "shell",
            &json!({"command":["bash","-c","printf '%s' 'hello world'"]}).to_string(),
            None,
        );
        assert_eq!(p.target, "printf '%s' 'hello world'");
        assert_eq!(p.title, "Run printf");
        let p = parse(
            "exec_command",
            &json!({"cmd":"cargo test\nprintf done"}).to_string(),
            None,
        );
        assert_eq!(p.target, "cargo test ↵ printf done");
        assert_eq!(p.blocks[0].text, "cargo test\nprintf done");
        let command = "bash -c 'echo first' && echo second";
        let p = parse("shell", &json!({"command":command}).to_string(), None);
        assert_eq!(p.blocks[0].text, command);
        let p = parse(
            "shell",
            &json!({"command":["rg","hello world","file name.rs"]}).to_string(),
            None,
        );
        assert_eq!(p.blocks[0].text, "rg 'hello world' 'file name.rs'");
    }

    #[test]
    fn claude_edits_keep_both_sides_with_file_language() {
        let p = parse(
            "Edit",
            &json!({"file_path":"src/app.rs","old_string":"let n = 1;", "new_string":"let n = 2;"})
                .to_string(),
            Some("Done"),
        );
        assert!(p.file_edit);
        assert_eq!((p.added, p.removed), (1, 1));
        assert_eq!(p.blocks[0].language, "rust");
        assert_eq!(p.blocks[1].text, "let n = 2;");
    }

    #[test]
    fn codex_multifile_changes_do_not_duplicate_combined_diff() {
        let p = parse("apply_patch", &json!({"diff":"duplicate", "changes":[{"path":"a.ts","diff":"@@\n-old\n+new"},{"path":"b.rs","diff":"@@\n+added"}]}).to_string(), None);
        assert_eq!(p.blocks.len(), 2);
        assert_eq!((p.added, p.removed), (2, 1));
        assert_eq!(p.blocks[1].label, "b.rs");
    }

    #[test]
    fn unified_patch_previews_keep_deleted_files_and_separate_file_sections() {
        let patch = "--- a/old.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n--- a/next.rs\n+++ b/next.rs\n@@ -1 +1 @@\n-before\n+after\n";
        let preview = parse(
            "functions.apply_patch",
            &serde_json::json!({"diff":patch}).to_string(),
            None,
        );
        assert_eq!(preview.target, "old.rs");
        assert_eq!((preview.added, preview.removed), (1, 2));
        assert_eq!(preview.blocks.len(), 2);
        assert_eq!(preview.blocks[0].label, "old.rs");
        assert!(preview.blocks[0].text.contains("+++ /dev/null"));
        assert!(!preview.blocks[0].text.contains("next.rs"));
        assert_eq!(preview.blocks[1].label, "next.rs");
        assert!(preview.blocks[1].text.starts_with("--- a/next.rs"));
    }

    #[test]
    fn raw_patch_and_read_results_are_presented_without_file_io() {
        let p = parse(
            "functions.apply_patch",
            &json!("*** Begin Patch\n*** Update File: app.py\n@@\n-old\n+new\n*** End Patch")
                .to_string(),
            None,
        );
        assert_eq!(p.target, "app.py");
        assert_eq!((p.added, p.removed), (1, 1));
        let read = parse(
            "Read",
            &json!({"file_path":"app.py"}).to_string(),
            Some("  1\tdef greet():\n  2→    return 'hi'"),
        );
        assert_eq!(read.blocks[0].language, "python");
        assert_eq!(read.blocks[0].text, "def greet():\n    return 'hi'");
    }

    #[test]
    fn unknown_malformed_and_markdown_like_output_remains_literal() {
        let p = parse("custom_tool", "{broken", Some("```\n# not a heading\n````"));
        assert_eq!(p.title, "custom_tool");
        assert_eq!(p.blocks.len(), 2);
        assert!(fenced("text", &p.blocks[1].text).starts_with("`````text\n"));
    }
    #[test]
    fn namespaced_tools_keep_main_camel_case_edit_previews() {
        let p = parse(
            "mcp__workspace__Edit",
            &json!({"file_path":"main.rs", "oldString":"before", "newString":"after"}).to_string(),
            None,
        );
        assert!(p.file_edit);
        assert_eq!(p.blocks[0].text, "before");
        assert_eq!(p.blocks[1].text, "after");
        assert_eq!(p.blocks[0].language, "rust");
    }

    #[test]
    fn antigravity_pascal_case_tools_render_clean_previews() {
        let cmd = parse(
            "run_command",
            &json!({"CommandLine":"cargo test --lib","toolSummary":"Run unit tests"}).to_string(),
            Some("ok"),
        );
        assert_eq!(cmd.title, "Run unit tests");
        assert_eq!(cmd.target, "cargo test --lib");
        assert_eq!(cmd.blocks[0].language, "bash");
        assert_eq!(cmd.blocks[0].text, "cargo test --lib");

        let edit = parse(
            "edit_file",
            &json!({"Path":"src/lib.rs","Target":"let a = 1;","Replacement":"let a = 2;\nlet b = 3;"}).to_string(),
            None,
        );
        assert!(edit.file_edit);
        assert_eq!(edit.target, "src/lib.rs");
        assert_eq!((edit.added, edit.removed), (2, 1));
        assert_eq!(edit.blocks[0].language, "rust");
        assert_eq!(edit.blocks[0].text, "let a = 1;");
        assert_eq!(edit.blocks[1].text, "let a = 2;\nlet b = 3;");

        let write = parse(
            "write_file",
            &json!({"Path":"notes.md","Content":"# Hello\nworld"}).to_string(),
            None,
        );
        assert!(write.file_edit);
        assert_eq!(write.target, "notes.md");
        assert_eq!(write.blocks[0].language, "markdown");
        assert_eq!(write.blocks[0].text, "# Hello\nworld");

        let read = parse(
            "read_file",
            &json!({"Path":"src/main.rs","StartLine":10}).to_string(),
            Some("fn main() {}"),
        );
        assert_eq!(read.title, "Read file");
        assert_eq!(read.target, "src/main.rs");
        assert_eq!(read.blocks[0].language, "rust");

        let web = parse(
            "search_web",
            &json!({"query":"rust gpui"}).to_string(),
            None,
        );
        assert_eq!(web.title, "Search");
        assert_eq!(web.target, "rust gpui");
    }
}
