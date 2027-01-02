//! Cross-provider session handoff — distill a session's conversation into a
//! markdown brief a *different* agent can pick up from.
//!
//! The brief is provider-neutral: it's built from the shared
//! [`ConversationItem`] timeline (which every adapter and the claude
//! transcript tailer feed), so any harness can hand off to any other. It gets
//! persisted under `~/.workspacer/handoffs/` and the successor agent's first
//! message just points at the file — every harness can read a file, and the
//! brief stays inspectable after the fact.
//!
//! Deliberately deterministic (no model in the loop): metadata header, the
//! spine of user requests, files touched, and the tail of the exchange with
//! the final assistant message kept fattest — that's where "where we left
//! off" lives. An agent-authored brief can layer on top later; this one always
//! works, even for a session that's already dead.
//!
//! The brief is small on purpose (the successor reads all of it), so a
//! persisted one names a transcript beside it: the retained conversation with
//! every message in full. A conversation that already moved between providers
//! is several sessions; [`Part`]s carry them all, oldest first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::conversation::changed_files::{absolute, changed_files, Entry, Gather};
use super::conversation::{ConversationItem, FileChange, Outcome, Via};
use super::state::{PlanStatus, PlanStep, SessionState};
use workspacer_kernel::TAKEOVER_LEAD;

/// Per-message caps (chars). The final assistant message gets the big one.
const USER_SPINE_CAP: usize = 240;
const RECENT_TEXT_CAP: usize = 1_600;
const FINAL_ASSISTANT_CAP: usize = 5_000;
const TOOL_INPUT_CAP: usize = 200;
/// Overall soft budget for the "recent exchange" section.
const RECENT_BUDGET: usize = 10_000;
const MAX_FILES: usize = 40;
const MAX_USER_SPINE: usize = 25;

/// Truncate on a char boundary with an ellipsis marker.
fn clip(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_string();
    }
    let cut: String = s.chars().take(cap).collect();
    format!("{cut}… [truncated]")
}

/// Pull a file path out of a tool input, across harness vocabularies
/// (claude `file_path`, codex/opencode `path`/`filePath`, antigravity `Path`).
fn tool_path(input: &Value) -> Option<String> {
    ["file_path", "path", "filePath", "notebook_path", "Path"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str))
        .map(str::to_owned)
}

/// One compact line for a tool call: `Bash: cargo test` / `Edit: src/main.rs`.
fn tool_line(name: &str, input: &Value) -> String {
    let detail = tool_path(input)
        .or_else(|| {
            input
                .get("command")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            input
                .get("pattern")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            input
                .get("query")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            let s = input.to_string();
            if s == "null" || s == "{}" {
                String::new()
            } else {
                s
            }
        });
    if detail.is_empty() {
        name.to_string()
    } else {
        format!("{name}: {}", clip(&detail, TOOL_INPUT_CAP))
    }
}

/// One session's share of the conversation being handed off.
pub struct Part {
    pub session_id: String,
    pub provider: Option<String>,
    /// The folder it ran in, where it is known.
    pub cwd: Option<String>,
    pub items: Vec<ConversationItem>,
    /// The daemon's bounded log let go of older items.
    pub truncated: bool,
}

/// Drop each later part's takeover message: it tells that agent to read a
/// brief of the part before it, which is here in full. It stays when that
/// part could not be read, since its brief is then all that is left of it.
pub fn strip_takeovers(parts: &mut [Part]) {
    for ix in 1..parts.len() {
        if parts[ix - 1].items.is_empty() {
            continue;
        }
        let first = parts[ix]
            .items
            .iter()
            .position(|i| matches!(i, ConversationItem::UserMessage { .. }));
        if let Some(at) = first {
            if matches!(&parts[ix].items[at], ConversationItem::UserMessage { text, .. }
                if text.starts_with(TAKEOVER_LEAD))
            {
                parts[ix].items.remove(at);
            }
        }
    }
}

/// Every retained message in full, with one line per tool call. Tool output,
/// command output and reasoning are left out, as in the brief.
pub fn build_transcript(parts: &[Part]) -> String {
    let mut out = String::from(
        "# Conversation transcript\n\nOldest first. Messages are complete; tool calls are one \
         line each and their output is left out. A very long session keeps only its newest \
         items.\n",
    );
    for part in parts {
        out.push_str(&format!(
            "\n## Session `{}` ({})\n\n",
            part.session_id,
            part.provider.as_deref().unwrap_or("unknown provider")
        ));
        if part.items.is_empty() {
            out.push_str("_(this part of the conversation is no longer available)_\n");
        } else if part.truncated {
            out.push_str("_(older items of this session are no longer available)_\n\n");
        }
        for item in &part.items {
            let block = match item {
                ConversationItem::Plan { steps, .. } if !steps.is_empty() => plan_block(steps),
                other => match exchange_block(other, usize::MAX) {
                    Some(block) => block,
                    None => continue,
                },
            };
            out.push_str(&block);
            out.push('\n');
        }
    }
    out
}

fn plan_block(steps: &[PlanStep]) -> String {
    let lines = steps
        .iter()
        .map(|s| {
            let mark = match s.status {
                PlanStatus::Completed => "[x]",
                PlanStatus::InProgress => "[~]",
                PlanStatus::Pending => "[ ]",
            };
            format!("  {mark} {}", s.content)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("**Plan:**\n{lines}\n")
}

/// One item as both documents show it, its text clipped to `cap`; `None` for
/// what a successor is not told. Plans are the caller's ([`plan_block`]).
fn exchange_block(item: &ConversationItem, cap: usize) -> Option<String> {
    Some(match item {
        ConversationItem::UserMessage { text, .. } => {
            format!("**User:**\n{}\n", clip(text, cap))
        }
        ConversationItem::AssistantText { text, .. }
        | ConversationItem::AssistantQuestions { text, .. } => {
            format!("**Agent:**\n{}\n", clip(text, cap))
        }
        ConversationItem::ToolUse { name, input, .. } => {
            format!("- [tool] {}\n", tool_line(name, input))
        }
        ConversationItem::ToolResult { is_error: true, .. } => {
            "- [tool result] ERROR\n".to_string()
        }
        ConversationItem::SlashCommand { name, args, .. } => match args {
            Some(args) => format!("**User ran:** /{name} {}\n", clip(args, cap)),
            None => format!("**User ran:** /{name}\n"),
        },
        // Successful results and local command output add bulk, not signal.
        // Reasoning is the source model's private working, not the exchange;
        // a compaction boundary or model switch is bookkeeping. What an agent
        // made or touched is in the calls and messages it came from.
        ConversationItem::ToolResult { .. }
        | ConversationItem::CommandOutput { .. }
        | ConversationItem::AssistantNotice { .. }
        | ConversationItem::Reasoning { .. }
        | ConversationItem::Compaction { .. }
        | ConversationItem::ModelSwitch { .. }
        | ConversationItem::Decision(_)
        | ConversationItem::Plan { .. }
        | ConversationItem::Board { .. }
        | ConversationItem::PullRequest { .. }
        | ConversationItem::Ticket { .. }
        | ConversationItem::File { .. }
        | ConversationItem::Agent { .. } => return None,
    })
}

/// A line for each file, the one touched last at the end.
struct FilesTouched {
    modified: Vec<String>,
    /// How many more were modified before those.
    more: usize,
    read: Vec<String>,
}

fn files_touched(parts: &[Part]) -> FilesTouched {
    let mut gather = Gather::default();
    let mut end = parts
        .iter()
        .map(|part| part.items.len() as u64)
        .sum::<u64>();
    for part in parts.iter().rev() {
        // An id is a place in all of them.
        let start = end - part.items.len() as u64;
        gather.before_it(part.cwd.clone());
        gather.add(&part.items, &(start..end).collect::<Vec<_>>());
        end = start;
    }
    let changed = gather.files(usize::MAX);
    let (changed, more) = (changed.files, changed.more as usize);
    let mut modified: Vec<String> = changed.iter().map(changed_line).collect();
    let mut known: HashSet<String> = HashSet::new();
    for entry in changed {
        known.extend(entry.file.old_path);
        known.insert(entry.file.path);
    }
    for path in parts.last().map_or(Vec::new(), cut_off) {
        if known.insert(path.clone()) {
            modified.push(format!("`{path}` (may have been changed: cut off)"));
        }
    }

    let mut read = Vec::new();
    for part in parts {
        for item in &part.items {
            let ConversationItem::ToolUse { name, input, .. } = item else {
                continue;
            };
            let path = tool_path(input).filter(|_| only_reads(name, input));
            if let Some(path) = path.map(|path| absolute(&path, part.cwd.as_deref())) {
                if known.insert(path.clone()) {
                    read.push(format!("`{path}`"));
                }
            }
        }
    }
    FilesTouched {
        modified,
        more,
        read,
    }
}

fn changed_line(entry: &Entry) -> String {
    let mut notes = Vec::new();
    match (entry.file.change, &entry.file.old_path) {
        (FileChange::Deleted, _) => notes.push("deleted".to_owned()),
        (_, Some(old)) => notes.push(format!("was `{old}`")),
        _ => {}
    }
    if entry.via == Via::Folder {
        notes.push("changed during its turns".to_owned());
        if entry.shared {
            notes.push("perhaps by another agent".to_owned());
        }
    }
    match notes.is_empty() {
        true => format!("`{}`", entry.file.path),
        false => format!("`{}` ({})", entry.file.path, notes.join(", ")),
    }
}

/// The files that a call would change if it went well.
fn would_change(name: &str, input: &Value, cwd: Option<&str>) -> Vec<String> {
    let files = changed_files(name, input, ("Success", false), cwd);
    files.into_iter().map(|file| file.path).collect()
}

/// The files of the calls that `part` ends with and that have no result: the
/// agent was stopped, or is still at it.
fn cut_off(part: &Part) -> Vec<String> {
    let mut over: HashSet<&str> = HashSet::new();
    let mut calls = Vec::new();
    for item in part.items.iter().rev() {
        match item {
            ConversationItem::ToolResult { tool_use_id, .. } => {
                over.insert(tool_use_id);
            }
            ConversationItem::Decision(decision) => {
                if !matches!(decision.outcome, Outcome::Allowed | Outcome::AllowedAlways) {
                    over.extend(decision.tool_use_id.as_deref());
                }
            }
            ConversationItem::ToolUse {
                id, name, input, ..
            } if !over.remove(id.as_str()) => {
                calls.push(would_change(name, input, part.cwd.as_deref()))
            }
            // It went on after what came before.
            ConversationItem::UserMessage { .. }
            | ConversationItem::AssistantText { error: None, .. } => break,
            _ => {}
        }
    }
    calls.into_iter().rev().flatten().collect()
}

fn only_reads(name: &str, input: &Value) -> bool {
    let name = name.to_ascii_lowercase();
    let reads = ["read", "view", "grep", "glob", "search", "list", "find"];
    // One tool of Copilot's for both.
    (name == "str_replace_editor" && input["command"] == "view")
        || ["ls", "rg", "cat"].contains(&name.as_str())
        || reads.iter().any(|word| name.contains(word))
            && would_change(&name, input, None).is_empty()
}

/// Build the handoff brief for the last of `parts` (the others are the
/// sessions it continues, oldest first). `state` enriches the header when the
/// session is still known to the store; the conversation alone is enough
/// otherwise. `transcript` is where [`build_transcript`]'s document is.
pub fn build_brief(
    session_id: &str,
    state: Option<&SessionState>,
    parts: &[Part],
    transcript: Option<&Path>,
) -> String {
    let items: Vec<&ConversationItem> = parts.iter().flat_map(|p| &p.items).collect();
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default();
    let mut out = String::with_capacity(16 * 1024);

    out.push_str("# Session handoff brief\n\n");
    out.push_str(
        "You are taking over an in-progress working session from another AI coding agent.\n",
    );
    out.push_str("Read this brief, then continue the work — do not start over, do not redo completed steps.\n\n");
    out.push_str(&source_line(session_id));
    if let Some(s) = state {
        if let Some(cwd) = &s.cwd {
            out.push_str(&format!("- Working directory: `{cwd}`\n"));
        }
        if let Some(model) = s
            .status_line
            .as_ref()
            .and_then(|sl| sl.model_display.as_deref())
        {
            out.push_str(&format!("- Source agent model: {model}\n"));
        }
        // Only Claude's are counted: 0 can mean that nobody did.
        if s.tool_calls > 0 {
            out.push_str(&format!("- Tool calls made: {}\n", s.tool_calls));
        }
    }
    if parts.len() > 1 {
        let earlier: Vec<String> = parts[..parts.len() - 1]
            .iter()
            .map(|p| {
                let provider = p.provider.as_deref().unwrap_or("unknown provider");
                let lost = if p.items.is_empty() {
                    ", no longer available"
                } else {
                    ""
                };
                format!("`{}` ({provider}{lost})", p.session_id)
            })
            .collect();
        out.push_str(&format!(
            "- The conversation began in earlier sessions, included below: {}\n",
            earlier.join(", ")
        ));
    }
    if let Some(path) = transcript {
        out.push_str(&format!(
            "- Full conversation: `{}` — every message uncut. This brief shortens them; search \
             or read that file whenever a request, decision or detail here is unclear or cut \
             off. It can be long.\n",
            path.display()
        ));
    }
    out.push_str(&format!("- Brief generated: {now}\n"));

    // ── The spine: every user request, oldest → newest ──
    let user_msgs: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            ConversationItem::UserMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if !user_msgs.is_empty() {
        out.push_str("\n## What the user asked for (oldest first)\n\n");
        let skip = user_msgs.len().saturating_sub(MAX_USER_SPINE);
        if skip > 0 {
            out.push_str(&format!("_({skip} earlier requests omitted)_\n"));
        }
        for text in user_msgs.iter().skip(skip) {
            out.push_str(&format!(
                "- {}\n",
                clip(&text.replace('\n', " "), USER_SPINE_CAP)
            ));
        }
    }

    // ── Files touched ──
    let files = files_touched(parts);
    for (heading, lines, before) in [
        ("Files modified", files.modified, files.more),
        ("Files read/inspected (not modified)", files.read, 0),
    ] {
        if lines.is_empty() {
            continue;
        }
        out.push_str(&format!("\n## {heading}\n\n"));
        let over = lines.len().saturating_sub(MAX_FILES);
        for line in lines.iter().skip(over) {
            out.push_str(&format!("- {line}\n"));
        }
        let more = before + over;
        if more > 0 {
            out.push_str(&format!("- _…and {more} more, before these_\n"));
        }
    }

    // ── The tail of the exchange, newest-heavy, within a char budget ──
    // Walk backwards collecting rendered blocks until the budget runs out,
    // then emit them in timeline order. The last assistant message gets the
    // big cap — it's usually the "state of the world" summary.
    let mut blocks: Vec<String> = Vec::new();
    let mut spent = 0usize;
    let mut last_assistant_seen = false;
    // Only the most recent plan is signal — earlier revisions are superseded.
    let mut plan_seen = false;
    for item in items.iter().rev() {
        let block = match item {
            ConversationItem::Plan { steps, .. } => {
                // Reverse iteration → the first plan we hit is the latest; skip
                // the superseded earlier ones.
                if plan_seen || steps.is_empty() {
                    continue;
                }
                plan_seen = true;
                plan_block(steps)
            }
            other => {
                let assistant = matches!(
                    other,
                    ConversationItem::AssistantText { .. }
                        | ConversationItem::AssistantQuestions { .. }
                );
                let cap = if assistant && !last_assistant_seen {
                    FINAL_ASSISTANT_CAP
                } else {
                    RECENT_TEXT_CAP
                };
                last_assistant_seen |= assistant;
                match exchange_block(other, cap) {
                    Some(block) => block,
                    None => continue,
                }
            }
        };
        if spent + block.len() > RECENT_BUDGET && !blocks.is_empty() {
            break;
        }
        spent += block.len();
        blocks.push(block);
    }
    if !blocks.is_empty() {
        out.push_str("\n## Recent exchange (oldest first, ends where the session left off)\n\n");
        for b in blocks.iter().rev() {
            out.push_str(b);
            out.push('\n');
        }
    }

    out.push_str("\n## Your job\n\n");
    out.push_str(
        "Continue this work in the working directory above. Verify anything you depend on \
                  with your own tools (read the files, run the checks) rather than trusting this \
                  summary blindly — it is lossy. If the last exchange left an explicit next step, \
                  do that first.\n",
    );
    out
}

/// `~/.workspacer/handoffs`, created on demand.
pub fn handoffs_dir() -> Option<PathBuf> {
    let dir = BaseDirs::new()?
        .home_dir()
        .join(".workspacer")
        .join("handoffs");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Write the brief and, beside it, the transcript it names, into `dir`;
/// returns the brief's markdown and path. Filenames are sortable and name the
/// source session so stale briefs are self-explanatory.
pub fn persist(
    dir: &Path,
    session_id: &str,
    state: Option<&SessionState>,
    parts: &[Part],
) -> std::io::Result<(String, PathBuf)> {
    let ts = OffsetDateTime::now_utc()
        .format(
            &time::format_description::parse_borrowed::<2>(
                "[year][month][day]-[hour][minute][second]",
            )
            .expect("static format"),
        )
        .unwrap_or_default();
    let sid: String = session_id.chars().take(8).collect();
    let transcript = dir.join(format!("{ts}-{sid}-transcript.md"));
    write_private(&transcript, &build_transcript(parts))?;
    let markdown = build_brief(session_id, state, parts, Some(&transcript));
    let path = dir.join(format!("{ts}-{sid}.md"));
    write_private(&path, &markdown)?;
    Ok((markdown, path))
}

fn source_line(session_id: &str) -> String {
    format!("- Source session: `{session_id}`\n")
}

/// Remove the briefs of `session_id` and their transcripts from `dir`: it was
/// deleted from History. A file name holds only the start of the id, so the
/// brief itself has to name it.
pub fn forget(dir: &Path, session_id: &str) -> std::io::Result<()> {
    let sid: String = session_id.chars().take(8).collect();
    let end = format!("-{sid}.md");
    let source = source_line(session_id);
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(stamp) = name.to_str().and_then(|name| name.strip_suffix(&end)) else {
            continue;
        };
        let brief = dir.join(&name);
        // Only its own line: what it quotes can hold another brief's.
        let text = std::fs::read(&brief)?;
        let text = String::from_utf8_lossy(&text);
        let own = text
            .lines()
            .find(|line| line.starts_with("- Source session: "));
        if own != Some(source.trim_end()) {
            continue;
        }
        // The brief last: it is how the transcript is found again.
        let transcript = dir.join(format!("{stamp}-{sid}-transcript.md"));
        crate::store::history::remove_if_there(&transcript)?;
        crate::store::history::remove_if_there(&brief)?;
    }
    Ok(())
}

/// Conversations can hold anything the user typed: only they may read these.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::conversation::changed_files::{folder_items, Changed};
    use serde_json::json;

    fn user(text: &str) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }
    }
    #[test]
    fn a_deleted_sessions_briefs_go_and_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let parts = [part("any", "claude", vec![user("the secret plan")])];
        let written = |id: &str| persist(dir.path(), id, None, &parts).unwrap().1;
        let kept = written("12345678-other");
        std::fs::rename(&kept, dir.path().join("20200101-000000-12345678.md")).unwrap();
        written("12345678-gone");
        let quoted = format!("see {}", source_line("12345678-gone"));
        let quoting = [part("any", "claude", vec![user(&quoted)])];
        let kept = persist(dir.path(), "12345678-quotes", None, &quoting);
        std::fs::rename(
            kept.unwrap().1,
            dir.path().join("20200102-000000-12345678.md"),
        )
        .unwrap();
        written("12345678-gone");
        forget(dir.path(), "12345678-gone").unwrap();
        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["20200101-000000-12345678.md", "20200102-000000-12345678.md"]
        );
    }

    fn agent(text: &str) -> ConversationItem {
        ConversationItem::AssistantText {
            text: text.into(),
            message_id: None,
            timestamp: None,
            error: None,
        }
    }
    fn tool(name: &str, input: Value) -> ConversationItem {
        ConversationItem::ToolUse {
            id: "t1".into(),
            name: name.into(),
            input,
            timestamp: None,
        }
    }

    fn result(id: &str, text: &str, is_error: bool) -> ConversationItem {
        ConversationItem::ToolResult {
            tool_use_id: id.into(),
            content: text.into(),
            is_error,
            timestamp: None,
        }
    }
    /// A call that went well.
    fn done(name: &str, input: Value) -> [ConversationItem; 2] {
        [tool(name, input), result("t1", "Success", false)]
    }
    /// The lines under `heading`.
    fn section<'a>(brief: &'a str, heading: &str) -> Vec<&'a str> {
        let mut lines = brief.lines().skip_while(|line| *line != heading).skip(2);
        let lines = std::iter::from_fn(|| lines.next().filter(|line| !line.is_empty()));
        lines.collect()
    }
    const MODIFIED: &str = "## Files modified";
    const READ: &str = "## Files read/inspected (not modified)";

    fn part(id: &str, provider: &str, items: Vec<ConversationItem>) -> Part {
        Part {
            session_id: id.into(),
            provider: Some(provider.into()),
            cwd: Some("/w".into()),
            items,
            truncated: false,
        }
    }
    /// The brief of a conversation that never changed provider.
    fn build_brief(id: &str, state: Option<&SessionState>, items: &[ConversationItem]) -> String {
        super::build_brief(id, state, &[part(id, "claude", items.to_vec())], None)
    }

    /// What the brief cuts, the transcript beside it carries whole.
    #[test]
    fn persisted_brief_names_a_transcript_with_every_message_uncut() {
        let request = format!("{} and keep the old API", "detail ".repeat(400));
        let mut items = vec![user(&request)];
        for n in 0..60 {
            items.push(agent(&format!("step {n}: {}", "x".repeat(1_000))));
        }
        items.push(ConversationItem::Reasoning {
            item_id: "r".into(),
            text: "PRIVATE-THOUGHT".into(),
            timestamp: None,
        });
        items.push(ConversationItem::ToolResult {
            tool_use_id: "t".into(),
            content: "TOOL-OUTPUT".into(),
            is_error: false,
            timestamp: None,
        });
        let dir = tempfile::tempdir().unwrap();
        let mut only = part("abc12345-xyz", "claude", items);
        only.truncated = true;
        let (brief, path) = persist(dir.path(), "abc12345-xyz", None, &[only]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), brief);
        assert!(!brief.contains("keep the old API"), "cut from the brief");
        assert!(!brief.contains("step 0:"));
        let transcript = PathBuf::from(path.to_str().unwrap().replace(".md", "-transcript.md"));
        assert!(brief.contains(transcript.to_str().unwrap()));
        let text = std::fs::read_to_string(&transcript).unwrap();
        assert!(text.contains("keep the old API") && !text.contains("[truncated]"));
        assert!(text.contains("step 0:") && text.contains("step 59:"));
        assert!(text.contains("older items of this session are no longer"));
        assert!(!text.contains("PRIVATE-THOUGHT") && !text.contains("TOOL-OUTPUT"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&transcript).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// Claude → Codex → Claude: the third agent is told what the first was
    /// asked, not only what happened since the last switch.
    #[test]
    fn a_second_switch_carries_the_first_providers_conversation() {
        let takeover = format!("{TAKEOVER_LEAD} First read the handoff brief at /h/a.md");
        let mut parts = vec![
            part(
                "a",
                "claude",
                vec![user("fix the login bug"), agent("found it")],
            ),
            part(
                "b",
                "codex",
                vec![user(&takeover), agent("resuming"), user("ship it")],
            ),
        ];
        strip_takeovers(&mut parts);
        let brief = super::build_brief("b", None, &parts, None);
        assert!(brief.contains("`a` (claude)") && !brief.contains(TAKEOVER_LEAD));
        let at = |text: &str| {
            brief
                .rfind(text)
                .unwrap_or_else(|| panic!("{text}: {brief}"))
        };
        assert!(at("fix the login bug") < at("found it") && at("found it") < at("ship it"));
        let transcript = build_transcript(&parts);
        assert!(transcript.contains("Session `a` (claude)"));
        assert!(transcript.contains("Session `b` (codex)"));
    }

    /// An unreadable earlier part is said to be missing, and the takeover
    /// message naming its brief is kept: that file is what is left of it.
    #[test]
    fn a_lost_earlier_part_keeps_the_takeover_that_names_its_brief() {
        let takeover = format!("{TAKEOVER_LEAD} First read the handoff brief at /h/a.md");
        let mut parts = vec![
            part("a", "claude", vec![]),
            part("b", "codex", vec![user(&takeover)]),
        ];
        strip_takeovers(&mut parts);
        let brief = super::build_brief("b", None, &parts, None);
        assert!(brief.contains("no longer available") && brief.contains("/h/a.md"));
        assert!(build_transcript(&parts).contains("no longer available"));
    }

    #[test]
    fn brief_carries_spine_files_and_tail() {
        let items = [
            vec![user("fix the login bug")],
            done("Edit", json!({ "file_path": "src/login.rs" })).to_vec(),
            done("Read", json!({ "file_path": "src/auth.rs" })).to_vec(),
            vec![agent("Fixed the null check in login.rs; tests pass.")],
        ]
        .concat();
        let brief = build_brief("abc12345-xyz", None, &items);
        assert!(brief.contains("fix the login bug"));
        assert!(brief.contains("`/w/src/login.rs`"), "edited file listed");
        assert!(brief.contains("Files modified"));
        assert!(brief.contains("`/w/src/auth.rs`"), "read file listed");
        assert!(brief.contains("Fixed the null check"));
        assert!(brief.contains("abc12345-xyz"));
    }

    #[test]
    fn brief_says_no_number_of_tool_calls_that_it_does_not_know() {
        let mut state = SessionState::new("s".into(), None);
        let calls = done("Edit", json!({ "file_path": "src/login.rs" }));
        assert!(!build_brief("s", Some(&state), &calls).contains("Tool calls made"));
        state.tool_calls = 3;
        assert!(build_brief("s", Some(&state), &calls).contains("- Tool calls made: 3\n"));
    }

    /// The source model's reasoning and compaction bookkeeping are not part
    /// of what a successor is told.
    #[test]
    fn brief_leaves_out_reasoning_and_compaction() {
        let items = vec![
            user("fix the login bug"),
            ConversationItem::Reasoning {
                item_id: "r1".into(),
                text: "PRIVATE-THOUGHT".into(),
                timestamp: None,
            },
            ConversationItem::Compaction {
                trigger: Some("auto".into()),
                pre_tokens: Some(1),
                post_tokens: None,
                timestamp: None,
            },
            agent("Fixed it."),
        ];
        let brief = build_brief("abc12345-xyz", None, &items);
        assert!(brief.contains("Fixed it."));
        assert!(!brief.contains("PRIVATE-THOUGHT"));
        assert!(!brief.contains("compaction"));
    }

    #[test]
    fn file_read_then_edited_is_not_listed_as_read_only() {
        // A file that was both Read and Edited must appear only under "Files
        // modified", never also under "read/inspected (not modified)".
        let items = [
            done("Read", json!({ "file_path": "a.rs" })),
            done("Edit", json!({ "file_path": "a.rs" })),
        ]
        .concat();
        let brief = build_brief("s", None, &items);
        assert!(
            brief.contains("Files modified"),
            "should be listed as modified"
        );
        assert!(brief.contains("`/w/a.rs`"));
        assert!(
            !brief.contains("not modified"),
            "an edited file must not also appear as read-only:\n{brief}"
        );
    }

    #[test]
    fn edit_shaped_codex_tools_count_as_modified() {
        let items = done("fileChange", json!({ "path": "lib/a.ts" }));
        let brief = build_brief("s", None, &items);
        assert!(brief.contains("Files modified"));
        assert!(brief.contains("`/w/lib/a.ts`"));
    }

    #[test]
    fn files_modified_are_those_that_calls_changed() {
        let changes = json!([
            { "path": "/w/new.rs", "kind": { "type": "add" } },
            { "path": "/w/b.rs", "kind": { "type": "update", "move_path": "/w/c.rs" } },
            { "path": "/w/old.rs", "kind": { "type": "delete" } },
        ]);
        let items = [
            done("Read", json!({ "file_path": "b.rs" })).to_vec(),
            done("view", json!({ "path": "/w/only.rs" })).to_vec(),
            done(
                "apply_patch",
                json!({ "path": "/w/new.rs", "changes": changes }),
            )
            .to_vec(),
            done("create", json!({ "path": "made.rs", "file_text": "x" })).to_vec(),
            // Failed, so neither changed nor only read.
            vec![
                tool("edit", json!({ "path": "/w/failed.rs", "old_str": "a" })),
                result("t1", "no such text", true),
            ],
            vec![agent("done")],
        ]
        .concat();
        let state = SessionState::new("s".into(), Some("/w".into()));
        let brief = build_brief("s", Some(&state), &items);
        assert_eq!(
            section(&brief, MODIFIED),
            [
                "- `/w/new.rs`",
                "- `/w/c.rs` (was `/w/b.rs`)",
                "- `/w/old.rs` (deleted)",
                "- `/w/made.rs`"
            ]
        );
        assert_eq!(section(&brief, READ), ["- `/w/only.rs`"]);
    }

    #[test]
    fn what_the_folder_shows_is_marked() {
        let file = |path: &str| Changed::new(path, FileChange::Modified);
        let mut items = vec![user("go")];
        items.extend(folder_items(vec![file("/w/gen.rs")], false, None));
        items.extend(folder_items(vec![file("/w/other.rs")], true, None));
        assert_eq!(
            section(&build_brief("s", None, &items), MODIFIED),
            [
                "- `/w/gen.rs` (changed during its turns)",
                "- `/w/other.rs` (changed during its turns, perhaps by another agent)",
            ]
        );
    }

    #[test]
    fn a_call_cut_off_may_have_changed_its_file() {
        let edit = |id: &str, path: &str| ConversationItem::ToolUse {
            id: id.into(),
            name: "Edit".into(),
            input: json!({ "file_path": path }),
            timestamp: None,
        };
        let items = [
            // Never answered, but the agent went on.
            edit("t1", "/w/lost.rs"),
            agent("next"),
            edit("t1", "/w/a.rs"),
            edit("t2", "/w/b.rs"),
            edit("t3", "/w/c.rs"),
            result("t2", "Success", false),
        ];
        let brief = build_brief("s", None, &items);
        let cut = |path: &str| format!("- `{path}` (may have been changed: cut off)");
        assert_eq!(
            section(&brief, MODIFIED),
            ["- `/w/b.rs`".to_owned(), cut("/w/a.rs"), cut("/w/c.rs")]
        );
        assert!(section(&brief, READ).is_empty());
    }

    /// Ids of calls are used again in the next session.
    #[test]
    fn files_of_all_parts_are_told_once_in_order() {
        let edit = |path: &str| done("Edit", json!({ "file_path": path }));
        let parts = [
            part(
                "a",
                "claude",
                [
                    &edit("/w/a.rs")[..],
                    &edit("/w/b.rs"),
                    &edit("/w/gone.rs")[..1],
                ]
                .concat(),
            ),
            part(
                "b",
                "codex",
                [&edit("/w/gone.rs")[1..], &edit("/w/a.rs"), &edit("/w/c.rs")].concat(),
            ),
        ];
        let brief = super::build_brief("b", None, &parts, None);
        assert_eq!(
            section(&brief, MODIFIED),
            ["- `/w/b.rs`", "- `/w/a.rs`", "- `/w/c.rs`"]
        );

        let many: Vec<_> = (0..MAX_FILES + 2)
            .flat_map(|n| edit(&format!("/w/{n}")))
            .collect();
        let brief = build_brief("s", None, &many);
        let lines = section(&brief, MODIFIED);
        assert_eq!(lines.len(), MAX_FILES + 1);
        assert_eq!((lines[0], lines[MAX_FILES - 1]), ("- `/w/2`", "- `/w/41`"));
        assert!(lines[MAX_FILES].contains("2 more"));
    }

    #[test]
    fn long_final_assistant_message_gets_the_big_cap() {
        let long = "x".repeat(3_000);
        let items = vec![user("go"), agent(&long)];
        let brief = build_brief("s", None, &items);
        // Would be clipped at RECENT_TEXT_CAP if it weren't the final message.
        assert!(brief.contains(&"x".repeat(2_500)));
    }
}
