//! Transcript row parsing: one JSONL row into conversation items or a plan.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::Value;

use crate::session::pasted::without_mark;
use crate::session::state::{Plan, PlanStatus, PlanStep};
use crate::session::transcript::{blocks, flatten_tool_result, Block};

use super::ConversationItem;

/// Parse one transcript row into zero or more conversation items.
///
/// Mirrors what clients used to derive themselves: user text, assistant text
/// per content block, tool_use starts and tool_results joined by id. The usage
/// each assistant row carries is no item: context size, cost and spend are
/// folded from the transcript itself (`session::usage`), and as items they took
/// up nearly half of every page.
/// Thinking blocks and meta rows are skipped.
/// Injected, non-conversational user blocks Claude Code writes into the
/// transcript: system reminders, the caveat wrapper around local-command
/// output, and the background-task notifications workflows emit. They're UI
/// noise — never what the user typed — so they're filtered out of the
/// conversation surfaced to clients. Slash-command echoes and local-command
/// output are NOT dropped here anymore: [`command_items_from_text`] parses
/// them into `SlashCommand` / `CommandOutput` items first; this filter only
/// catches the command-shaped tags it didn't recognize (e.g. a stray
/// `<command-message>`-only row, `<local-command-caveat>`).
fn is_injected_meta(text: &str) -> bool {
    const TAGS: [&str; 5] = [
        "<task-notification",
        "<system-reminder",
        "<local-command",
        "<command-name",
        "<command-message",
    ];
    let t = text.trim();
    // One the user typed goes on after it.
    let closed = |tag: &str| t.ends_with('>') && t.contains(&format!("</{}", &tag[1..]));
    TAGS.iter().any(|tag| t.starts_with(tag) && closed(tag))
}

/// Extract the inner text of the first `<tag>…</tag>` pair, if present.
fn tag_content<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(&text[start..end])
}

/// Drop ANSI escape sequences (CSI + two-byte ESC forms). Local-command
/// stdout is captured from a terminal-oriented code path and can carry bold/
/// color codes (e.g. `/model`'s "Set model to \x1b[1mOpus\x1b[22m").
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            // CSI: parameter/intermediate bytes end at a final byte in @..=~.
            for n in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&n) {
                    break;
                }
            }
        } else {
            chars.next(); // two-byte ESC sequence — drop the follower too
        }
    }
    out
}

/// Parse a transcript text blob carrying slash-command markers into items.
///
/// Two shapes, verified live (CLI 2.1.x, both PTY and stream transports):
/// - invocation echo: `<command-name>/foo</command-name>` with optional
///   `<command-message>` and `<command-args>` siblings, in either order —
///   written as a `user` row or (newer CLIs) a `system`/`local_command` row;
/// - local output: `<local-command-stdout>…</local-command-stdout>` (or
///   `-stderr`), same two row homes.
///
/// Returns an empty vec when the text has no command markers.
fn command_items_from_text(text: &str, ts: &Option<String>) -> Vec<ConversationItem> {
    let mut out = Vec::new();
    let begins = |tag: &str| text.trim_start().starts_with(tag);
    if !begins("<command-") && !begins("<local-command-") {
        return out;
    }
    if let Some(name) = tag_content(text, "command-name") {
        // A failed MCP prompt is echoed under its display name
        // (`/srv:prompt (MCP)`, CLI 2.1.332), a successful one under the
        // name it was invoked by: both read as `mcp__srv__prompt`.
        let name = crate::session::slash_commands::claude_command_name(name);
        if !name.is_empty() {
            let args = tag_content(text, "command-args")
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_owned);
            out.push(ConversationItem::SlashCommand {
                name,
                args,
                timestamp: ts.clone(),
            });
        }
    }
    for (tag, is_error) in [
        ("local-command-stdout", false),
        ("local-command-stderr", true),
    ] {
        if let Some(body) = tag_content(text, tag) {
            let output = strip_ansi(body).trim().to_string();
            if !output.is_empty() {
                out.push(ConversationItem::CommandOutput {
                    output,
                    is_error,
                    timestamp: ts.clone(),
                });
            }
        }
    }
    out
}

/// Who owns the agent-error marker for a session's api-error turns.
///
/// The marker is a per-turn failure signal and must have exactly ONE producer.
/// A managed/stream session's driver already emits one (providers/mod.rs folds
/// `AgentUpdate::Error` into a marked assistant turn from the CLI's `result`
/// frame), so a second one from the transcript row is not extra safety: the
/// desktop coalesces a stream session's assistant text into a single bubble, so
/// the two land as `⚠️ Error: <driver text>⚠️ Error: <row text>` whenever the
/// two sources word the failure differently.
///
/// A PTY session has no driver: a real terminal produces no AgentUpdate at all,
/// so there the transcript row is the ONLY signal and the tailer must mark it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApiErrorMarking {
    /// Stamp the marker on `isApiErrorMessage` rows (PTY: nobody else will).
    Tailer,
    /// Leave them unmarked; this session's managed driver already emits one.
    Driver,
}

pub fn items_from_row(value: &Value, marking: ApiErrorMarking) -> Vec<ConversationItem> {
    let mut out = Vec::new();
    if value
        .get("isMeta")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return out;
    }
    // Sub-agent steps (Task tool / workflow agents) tagged `isSidechain: true`
    // belong to the sub-agent's own run — surfaced separately via the
    // subagent/workflow cards — not the main timeline. Without this, every
    // tool call a sub-agent makes (Bash, Read, …) floods the conversation as
    // orphaned rows under the spawning Agent card. Their token usage is real
    // spend, counted by `session::usage` from the transcripts. (Current Claude Code
    // writes sub-agents to their own `subagents/*.jsonl` files — this covers
    // older transcripts that interleave them.)
    if value
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return out;
    }
    // What a compaction left the model: the CLI does not show it either, only
    // the `compact_boundary` before it.
    if value.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
        return out;
    }
    let row_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    let ts = value
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // Newer CLIs write slash-command traffic as `system` rows (subtype
    // `local_command`) with the text in a top-level `content` string — no
    // `message` envelope, so this must run before the message requirement.
    if row_type == "system" {
        match value.get("subtype").and_then(Value::as_str) {
            Some("local_command") => {
                if let Some(text) = value.get("content").and_then(Value::as_str) {
                    out.extend(command_items_from_text(text, &ts));
                }
            }
            Some("compact_boundary") => out.push(compaction_item(value, ts)),
            _ => {}
        }
        return out;
    }
    if row_type == "attachment" {
        out.extend(queued_message(value, ts));
        return out;
    }
    let Some(msg) = value.get("message") else {
        return out;
    };

    match row_type {
        "user" => {
            let content = msg.get("content").unwrap_or(&Value::Null);
            let bs = blocks(content);
            let has_tool_result = bs.iter().any(|b| matches!(b, Block::ToolResult { .. }));
            if has_tool_result {
                // tool_result rows are API plumbing, not user messages —
                // surface them as results joined to their tool calls.
                for b in &bs {
                    if let Block::ToolResult {
                        content,
                        is_error,
                        tool_use_id: Some(tid),
                    } = b
                    {
                        out.push(ConversationItem::ToolResult {
                            tool_use_id: (*tid).to_string(),
                            content: flatten_tool_result(content),
                            is_error: *is_error,
                            timestamp: ts.clone(),
                        });
                    }
                }
            } else {
                let mut texts: Vec<&str> = Vec::new();
                for b in &bs {
                    let Block::Text { text } = b else { continue };
                    // Slash-command traffic first (invocation echoes, local
                    // output) — surfaced as typed items, in timeline order.
                    let cmd = command_items_from_text(text, &ts);
                    if !cmd.is_empty() {
                        out.extend(cmd);
                        continue;
                    }
                    // Then drop the remaining injected, non-conversational
                    // blocks (system reminders, command caveats, our
                    // background-task notifications) — transcript plumbing,
                    // not something the user typed.
                    if !is_injected_meta(text) {
                        texts.push(*text);
                    }
                }
                let mut text = without_mark(&texts.join("\n")).to_owned();
                let image = |b: &Value| b["type"] == "image";
                let images = content.as_array().is_some_and(|b| b.iter().any(image));
                if text.trim().is_empty() && out.is_empty() && images {
                    // Only pictures were sent.
                    text = "[Image]".into();
                }
                if !text.trim().is_empty() {
                    out.push(ConversationItem::UserMessage {
                        text,
                        uuid: value.get("uuid").and_then(Value::as_str).map(str::to_owned),
                        receipt_uuid: None,
                        message_id: None,
                        timestamp: ts,
                    });
                }
            }
        }
        "assistant" => {
            // Claude Code CLI marks a turn it never actually got a model
            // response for — an API refusal (credit balance, rate limit, a
            // 5xx) — with a row-level `isApiErrorMessage: true` (confirmed
            // against the installed CLI/SDK bundle; not documented on the
            // JSONL format). This is the PTY transport's only such signal: a
            // real terminal session has no AgentUpdate::Error to carry the
            // shared marker, so without this the transcript tailer surfaced
            // the exact same text as an ordinary reply and workerFailure.ts's
            // marker check (which the stream/managed-provider path already
            // satisfies via providers/mod.rs) never fired for it.
            //
            // Only when this tailer OWNS the marker for the session. See
            // [`ApiErrorMarking`]. 87 of the 90 api-error rows in a real
            // ~/.claude/projects corpus (2026-09-03) carry `entrypoint:
            // "sdk-cli"`, i.e. they were written by stream-transport sessions
            // whose driver marks the same failure itself.
            let is_api_error = marking == ApiErrorMarking::Tailer
                && value
                    .get("isApiErrorMessage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let own = msg.get("model").and_then(Value::as_str) == Some("<synthetic>");
            for b in blocks(msg.get("content").unwrap_or(&Value::Null)) {
                match b {
                    // The CLI closes a turn that was cut off with this row
                    // when it is resumed. Nobody said it.
                    Block::Text { text } if own && text.trim() == "No response requested." => {}
                    Block::Text { text } if !text.trim().is_empty() => {
                        let text = if is_api_error {
                            format!("⚠️ Error: {}\n", text.trim())
                        } else {
                            text.trim().to_string()
                        };
                        out.push(ConversationItem::AssistantText {
                            text,
                            message_id: msg
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned),
                            timestamp: ts.clone(),
                        });
                    }
                    Block::ToolUse { name, input, id } => {
                        out.push(ConversationItem::ToolUse {
                            id: id.map(str::to_owned).unwrap_or_default(),
                            name: name.to_string(),
                            input: input.clone(),
                            timestamp: ts.clone(),
                        });
                    }
                    // Thinking the CLI showed (an omitted/redacted block is
                    // empty: only its signature is kept).
                    Block::Thinking { text } if !text.trim().is_empty() => {
                        out.push(ConversationItem::Reasoning {
                            item_id: reasoning_row_id(value, msg),
                            text: text.to_string(),
                            timestamp: ts.clone(),
                        });
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// The message an `attachment` row of type `queued_command` holds: one sent
/// while Claude was working, taken into the running turn. The CLI writes no
/// `user` row for it (seen on 2.1.358), so without this it leaves the chat
/// once the transcript replaces the live log. `prompt` is text or a list of
/// content blocks. The same row type carries what the CLI queues for itself,
/// such as task notifications: those say so in `commandMode`, `origin` or
/// their text.
fn queued_message(value: &Value, ts: Option<String>) -> Option<ConversationItem> {
    let queued = value.get("attachment")?;
    let is = |key: &str| queued.get(key).and_then(Value::as_str);
    if is("type") != Some("queued_command")
        || is("commandMode").is_some_and(|mode| mode != "prompt")
        || queued.get("isMeta").and_then(Value::as_bool) == Some(true)
        || queued
            .pointer("/origin/kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "human")
    {
        return None;
    }
    let texts: Vec<&str> = blocks(queued.get("prompt")?)
        .into_iter()
        .filter_map(|block| match block {
            Block::Text { text } if !is_injected_meta(text) => Some(text),
            _ => None,
        })
        .collect();
    let text = without_mark(&texts.join("\n")).to_owned();
    (!text.trim().is_empty()).then(|| ConversationItem::UserMessage {
        text,
        // Nothing can fork from or rewind to it: the CLI looks for a message
        // row. What the live log named its receipts by still names it.
        uuid: None,
        receipt_uuid: is("source_uuid").map(str::to_owned),
        message_id: None,
        timestamp: ts,
    })
}

/// How many of the latest user messages a later row is compared with.
const RECENT_MESSAGES: usize = 64;

/// Reads a transcript's rows in order. A message queued while Claude worked
/// can be there twice, as the `queued_command` it was taken in by and as a
/// `user` row: the second is dropped.
#[derive(Clone, Default)]
pub(crate) struct RowReader {
    recent: VecDeque<Said>,
    /// The latest row repeated a message, which was left out.
    pub(super) repeated: bool,
}

#[derive(Clone)]
struct Said {
    queued: bool,
    /// The message's own uuid, whichever row names it.
    id: Option<String>,
    /// Its text, for a row that names no uuid; only until Claude answers,
    /// since the same words may be sent again later.
    text: Option<u64>,
}

impl RowReader {
    /// [`items_from_row`] for the next row, without a repeated message.
    pub(crate) fn items(
        &mut self,
        value: &Value,
        marking: ApiErrorMarking,
    ) -> Vec<ConversationItem> {
        let mut items = items_from_row(value, marking);
        let queued = value.get("type").and_then(Value::as_str) == Some("attachment");
        self.repeated = false;
        items.retain(|item| match item {
            ConversationItem::UserMessage {
                text,
                uuid,
                receipt_uuid,
                ..
            } => self.first(queued, uuid.as_ref().or(receipt_uuid.as_ref()), text),
            ConversationItem::AssistantText { .. } | ConversationItem::ToolUse { .. } => {
                self.recent.iter_mut().for_each(|said| said.text = None);
                true
            }
            _ => true,
        });
        items
    }

    fn first(&mut self, queued: bool, id: Option<&String>, text: &str) -> bool {
        let mut hasher = DefaultHasher::new();
        text.trim().hash(&mut hasher);
        let hash = hasher.finish();
        let repeated = self.recent.iter().any(|said| {
            said.queued != queued
                && match (&said.id, id) {
                    (Some(a), Some(b)) => a == b,
                    _ => said.text == Some(hash),
                }
        });
        self.repeated |= repeated;
        if !repeated {
            if self.recent.len() == RECENT_MESSAGES {
                self.recent.pop_front();
            }
            self.recent.push_back(Said {
                queued,
                id: id.cloned(),
                text: Some(hash),
            });
        }
        !repeated
    }
}

/// A Claude `compact_boundary` frame or transcript row as a conversation
/// boundary. Stream frames spell the metadata `compact_metadata {trigger,
/// pre_tokens, post_tokens}` (observed live on CLI 2.1.299); transcript rows
/// use camelCase (`compactMetadata {trigger, preTokens}`). Both are read.
pub(crate) fn compaction_item(value: &Value, timestamp: Option<String>) -> ConversationItem {
    let meta = value
        .get("compact_metadata")
        .or_else(|| value.get("compactMetadata"))
        .unwrap_or(&Value::Null);
    let num = |a: &str, b: &str| meta.get(a).or_else(|| meta.get(b)).and_then(Value::as_u64);
    ConversationItem::Compaction {
        trigger: meta
            .get("trigger")
            .and_then(Value::as_str)
            .map(str::to_owned),
        pre_tokens: num("pre_tokens", "preTokens"),
        post_tokens: num("post_tokens", "postTokens"),
        timestamp,
    }
}

/// The reasoning item id for a transcript row's thinking block: the API
/// message id (what the stream driver uses too), else the row's own uuid.
fn reasoning_row_id(row: &Value, msg: &Value) -> String {
    msg.get("id")
        .or_else(|| row.get("uuid"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Extract the agent's current plan from a transcript row, if it carries a
/// `TodoWrite` tool call. Claude Code writes the checklist as a `TodoWrite`
/// tool_use whose input is `{ todos: [{ content, status, activeForm }] }`; the
/// last such call in the row is the current plan (a single row rarely has more
/// than one). Skips meta / sidechain rows exactly like [`items_from_row`], so a
/// sub-agent's private todos don't clobber the main session's plan.
///
/// Returns `Some` for any row that rewrote the plan — including an empty list
/// (a cleared plan is a legitimate last-write). `None` for rows with no
/// `TodoWrite`.
pub fn plan_from_row(value: &Value) -> Option<Plan> {
    if value
        .get("isMeta")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    if value
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    if value.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let content = value.get("message")?.get("content")?.as_array()?;
    let ts = value
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // Last TodoWrite in the row wins (last-write-wins within the row too).
    let input = content
        .iter()
        .rev()
        .find(|b| {
            b.get("type").and_then(Value::as_str) == Some("tool_use")
                && b.get("name").and_then(Value::as_str) == Some("TodoWrite")
        })?
        .get("input")?;
    Some(plan_from_todos(input, ts))
}

/// Build a [`Plan`] from a `TodoWrite` tool input (`{ todos: [...] }`). Unknown
/// statuses map to `Pending` via [`PlanStatus::from_wire`]; a todo missing
/// `content` is skipped.
fn plan_from_todos(input: &Value, updated_at: Option<String>) -> Plan {
    let steps = input
        .get("todos")
        .and_then(Value::as_array)
        .map(|todos| {
            todos
                .iter()
                .filter_map(|t| {
                    let content = t.get("content").and_then(Value::as_str)?.to_string();
                    let status = t
                        .get("status")
                        .and_then(Value::as_str)
                        .map(PlanStatus::from_wire)
                        .unwrap_or(PlanStatus::Pending);
                    let active_form = t
                        .get("activeForm")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Some(PlanStep {
                        content,
                        status,
                        active_form,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Plan { steps, updated_at }
}
