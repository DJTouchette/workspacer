//! What a lineage summary reads from one member's conversation, with no
//! model: the user's own requests, the latest exchanges, and the files the
//! member edited (from its tool calls). Built from `sessions.conversation`
//! items; [`reading`] is the pure part, [`read`] the bus part. Nothing it
//! returns has been redacted: [`Reading::redacted`] masks credentials before
//! any of it is rendered for a model or shown.
use super::{SUMMARY_MESSAGE, clip};
use crate::{
    client::Client,
    services::sessions::{link_updates, live_controls::summary::redact},
};
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_kernel::methods;

/// Files one member's reading lists at most; the rest are counted.
pub const SUMMARY_FILES: usize = 20;
/// The characters of one user request, and of a request quoted with its
/// exchange.
pub const SUMMARY_REQUEST: usize = 400;
const EXCHANGE_REQUEST: usize = 300;
/// The characters of one file path listed; a longer one keeps its end.
pub const SUMMARY_PATH: usize = 160;
/// Conversation items one read takes (one page), and the pages one read
/// takes at most: a rebuild paging back for every user request in the
/// thread, or a read past a cursor paging back to it.
const READ_ITEMS: u64 = 200;
pub const READ_PAGES: usize = 5;
/// The characters of each string in a tool call's input a read asks for:
/// enough for a path, never a whole file body.
const INPUT_CHARS: u64 = 512;
/// The newest items read for a latest exchange when nothing was said since
/// the last summary.
const LATEST_ITEMS: u64 = 40;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// One request and the reply that ended it (the final run of assistant
/// text before the next user message).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exchange {
    pub request: String,
    pub reply: String,
}

/// What one read of a member's conversation found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The conversation's newest sequence number: where the next update
    /// reads from.
    pub seq: u64,
    /// The user's own messages in what was read, oldest first, each clipped
    /// (never a fleet message, a Peer's tell or a hub notice).
    pub requests: Vec<String>,
    /// The latest exchanges, oldest first (the last is the newest), each
    /// reply clipped to [`SUMMARY_MESSAGE`].
    pub exchanges: Vec<Exchange>,
    /// The files edited in what was read, deduplicated, at most
    /// [`SUMMARY_FILES`].
    pub files: Vec<String>,
    /// Further files edited, not listed.
    pub files_more: usize,
    /// Nothing was said or edited after the cursor: the exchanges are the
    /// latest from before it, read only to say where the member stands.
    pub unchanged: bool,
    /// Conversation entries (sequence numbers) the read could not reach:
    /// between the cursor and the oldest page read, or, in a rebuild, before
    /// it. About, not exact: one entry can be updated more than once.
    pub unread: u64,
}

impl Reading {
    /// The same reading with credential-shaped text masked: requests,
    /// exchanges and file paths.
    pub fn redacted(mut self) -> Self {
        for request in &mut self.requests {
            *request = redact(request);
        }
        for exchange in &mut self.exchanges {
            exchange.request = redact(&exchange.request);
            exchange.reply = redact(&exchange.reply);
        }
        for file in &mut self.files {
            *file = redact(file);
        }
        self
    }
}

/// What to read of one conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Read {
    /// Only what came after this conversation sequence number (the last
    /// summary's cursor); `None`: the newest page.
    pub since: Option<u64>,
    /// How many of the latest exchanges to keep.
    pub exchanges: usize,
    /// Page back for every user request in the thread (a rebuild).
    pub whole: bool,
}

/// Text the hub, a provider or another agent put into a conversation as a
/// user message: never one of the user's own requests. The engine carries
/// no flag for these (a compaction summary arrives as an ordinary user
/// message), so they are told by how they start.
const NOT_THE_USER: [&str; 14] = [
    "[fleet]",
    "[supervisor]",
    "[Message from the assistant on",
    "<task-notification",
    "<system-reminder",
    "<local-command",
    "<command-name",
    "<command-message",
    "<bash-",
    // Claude: the summary a compacted conversation continues from, and the
    // marker an interrupted turn leaves.
    "This session is being continued from a previous conversation",
    "[Request interrupted by user",
    // Codex: the context and instructions it sends as user messages.
    "<environment_context",
    "<user_instructions",
    "# AGENTS.md instructions for",
];

/// Whether a `user_message`'s text is the user's own request: not empty, and
/// not a fleet message (`[fleet] session:… says:`, a worker's wake), a
/// supervisor notice, an update from a linked pull request, a Peer assistant's tell, a compaction summary, an
/// interruption marker, or a provider's own context or notice.
pub fn is_user_request(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty()
        && !NOT_THE_USER.iter().any(|marker| text.starts_with(marker))
        && !link_updates::is_link_update(text)
}

/// The files one `tool_use` item edits: Claude's Edit, Write, MultiEdit and
/// NotebookEdit (their path argument), and Codex's `apply_patch` (its
/// paths, changes, or the patch's own file headers). Anything else edits
/// nothing as far as the hub can tell.
pub fn files_of(item: &Value) -> Vec<String> {
    // A slimmed item (see [`slim`]) carries its files already.
    if let Some(files) = item["files"].as_array() {
        return files
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    edited(item).iter().map(|path| cap_path(path)).collect()
}

/// `path`, at most [`SUMMARY_PATH`] characters: a longer one keeps its end
/// (the file's name) behind an ellipsis.
pub fn cap_path(path: &str) -> String {
    let count = path.chars().count();
    if count <= SUMMARY_PATH {
        return path.to_owned();
    }
    let tail: String = path.chars().skip(count - (SUMMARY_PATH - 1)).collect();
    format!("…{tail}")
}

/// The paths one `tool_use` item edits, whole.
fn edited(item: &Value) -> Vec<String> {
    let name = item["name"].as_str().unwrap_or("").to_ascii_lowercase();
    let input = &item["input"];
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    };
    match name.as_str() {
        "edit" | "write" | "multiedit" | "notebookedit" => {
            ["file_path", "filePath", "notebook_path", "path"]
                .iter()
                .find_map(|key| text(&input[*key]))
                .into_iter()
                .collect()
        }
        "apply_patch" => {
            let mut paths: Vec<String> = input["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(text)
                .collect();
            paths.extend(
                input["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|change| text(&change["path"])),
            );
            if paths.is_empty() {
                let patch = input["diff"]
                    .as_str()
                    .or_else(|| input["input"].as_str())
                    .or_else(|| input["patch"].as_str())
                    .or_else(|| input.as_str())
                    .unwrap_or("");
                for line in patch.lines() {
                    for header in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
                        if let Some(path) = line.strip_prefix(header).map(str::trim)
                            && !path.is_empty()
                        {
                            paths.push(path.to_owned());
                        }
                    }
                }
            }
            if paths.is_empty()
                && let Some(path) = text(&input["path"])
            {
                paths.push(path);
            }
            paths
        }
        _ => Vec::new(),
    }
}

/// A reading of conversation `items` (oldest first) whose newest sequence
/// number is `seq`: the user's requests, the last `exchanges` exchanges and
/// the files edited, all mechanical.
pub fn reading(items: &[Value], seq: u64, exchanges: usize) -> Reading {
    let mut out = Reading {
        seq,
        ..Reading::default()
    };
    let mut done: Vec<Exchange> = Vec::new();
    let mut current: Option<Exchange> = None;
    // The assistant text since the last other item: one reply in fragments.
    let mut in_run = false;
    for item in items {
        match item["kind"].as_str().unwrap_or("") {
            "user_message" => {
                let text = item["text"].as_str().unwrap_or("").trim();
                if is_user_request(text) {
                    out.requests
                        .push(clip(&text.replace(['\n', '\r'], " "), SUMMARY_REQUEST));
                }
                if let Some(exchange) = current.take().filter(|e| !e.reply.is_empty()) {
                    done.push(exchange);
                }
                current = Some(Exchange {
                    request: clip(text, EXCHANGE_REQUEST),
                    reply: String::new(),
                });
                in_run = false;
            }
            "assistant_text" => {
                let text = item["text"].as_str().unwrap_or("");
                if text.trim().is_empty() {
                    continue;
                }
                let exchange = current.get_or_insert_with(Exchange::default);
                if in_run {
                    exchange.reply.push_str("\n\n");
                    exchange.reply.push_str(text);
                } else {
                    exchange.reply = text.to_owned();
                }
                in_run = true;
            }
            // These sit between the fragments of one reply without ending it.
            "usage" | "plan" | "reasoning" | "compaction" | "model_switch" | "decision" => {}
            "tool_use" => {
                for path in files_of(item) {
                    if out.files.contains(&path) {
                        continue;
                    }
                    if out.files.len() < SUMMARY_FILES {
                        out.files.push(path);
                    } else {
                        out.files_more += 1;
                    }
                }
                in_run = false;
            }
            _ => in_run = false,
        }
    }
    if let Some(exchange) = current.filter(|e| !e.reply.is_empty()) {
        done.push(exchange);
    }
    let skip = done.len().saturating_sub(exchanges);
    out.exchanges = done
        .into_iter()
        .skip(skip)
        .map(|exchange| Exchange {
            reply: clip(&exchange.reply, SUMMARY_MESSAGE),
            ..exchange
        })
        .collect();
    out
}

/// One `sessions.conversation` page.
pub(super) async fn page(client: &Client, params: Value) -> Option<Value> {
    client
        .call_with_timeout(methods::SESSIONS_CONVERSATION, params, READ_TIMEOUT)
        .await
        .ok()
}

/// A page's items with only what a reading uses: user and assistant text,
/// the files a tool call edited, and every other item's kind (each still
/// ends a run of assistant text).
fn slim(window: &Value) -> Vec<Value> {
    window["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let kind = item["kind"].as_str().unwrap_or("");
            match kind {
                "user_message" | "assistant_text" => {
                    json!({"kind": kind, "text": item["text"]})
                }
                "tool_use" => json!({"kind": kind, "files": files_of(item)}),
                _ => json!({"kind": kind}),
            }
        })
        .collect()
}

fn full(window: &Value) -> bool {
    window["items"].as_array().map_or(0, Vec::len) as u64 >= READ_ITEMS
}

/// Read `session`'s conversation as `read` asks, over the bus. `None` when
/// the hub cannot read it.
///
/// A window holds the newest [`READ_ITEMS`] items, so a read past a cursor
/// pages back (`beforeSeq`) until it reaches the cursor, and a rebuild
/// until the start of the retained conversation, [`READ_PAGES`] pages in
/// all; what that leaves out is counted in [`Reading::unread`], never
/// skipped silently.
pub(crate) async fn read(client: &Client, session: &str, read: Read) -> Option<Reading> {
    read_pages(|params| page(client, params), session, read).await
}

/// [`read`] over `fetch`, one `sessions.conversation` call each.
async fn read_pages<F, Fut>(fetch: F, session: &str, read: Read) -> Option<Reading>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let gathered = gather(&fetch, session, read.since, read.whole).await?;
    let (items, seq, unread, since) = (
        gathered.items,
        gathered.seq,
        gathered.unread,
        gathered.since,
    );
    let mut out = reading(&items, seq, read.exchanges.max(1));
    out.unread = unread;
    out.unchanged = since.is_some()
        && unread == 0
        && out.requests.is_empty()
        && out.exchanges.is_empty()
        && out.files.is_empty();
    // Nothing was said since the cursor: the latest exchange still names
    // where the member stands.
    if out.exchanges.is_empty()
        && since.is_some()
        && let Some(latest) = fetch(base(session, LATEST_ITEMS)).await
    {
        out.exchanges = reading(&slim(&latest), seq, read.exchanges.max(1)).exchanges;
    }
    Some(out)
}

/// One `sessions.conversation` request's parameters. Tool results are not
/// read and tool inputs only so far as a path goes: one page stays small.
fn base(session: &str, limit: u64) -> Value {
    json!({
        "sessionId": session,
        "limit": limit,
        "resultChars": 1,
        "inputChars": INPUT_CHARS,
    })
}

/// What [`gather`] read: the slimmed items, oldest first, the
/// conversation's newest sequence number, the entries it could not reach
/// and the cursor it really read from (none when the cursor was past the
/// engine's sequence).
pub(crate) struct Gathered {
    pub items: Vec<Value>,
    pub seq: u64,
    pub unread: u64,
    pub since: Option<u64>,
}

/// The slimmed items of `session`'s conversation after `since` (or its
/// newest page; with `whole`, back to its start), paging back at most
/// [`READ_PAGES`] pages.
async fn gather<F, Fut>(
    fetch: &F,
    session: &str,
    since: Option<u64>,
    whole: bool,
) -> Option<Gathered>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let mut since = since;
    let mut params = base(session, READ_ITEMS);
    if let Some(since) = since {
        params["sinceSeq"] = json!(since);
    }
    let mut window = fetch(params).await?;
    let mut seq = window["seq"].as_u64()?;
    // A cursor past the engine's sequence (its log was replayed since):
    // read the newest page instead.
    if since.is_some_and(|since| since > seq) {
        since = None;
        window = fetch(base(session, READ_ITEMS)).await?;
        seq = window["seq"].as_u64()?;
    }
    let mut items = slim(&window);
    // Where paging back stops: just past the cursor, or the first retained
    // item. A newest-page read with no cursor does not page back.
    let floor = match since {
        Some(since) => Some(since + 1),
        None if whole => Some(window["first_seq"].as_u64().unwrap_or(0).max(1)),
        None => None,
    };
    let mut unread = 0;
    if let Some(floor) = floor {
        let mut oldest = window["window_first_seq"].as_u64();
        let mut more = full(&window) && oldest.is_some_and(|at| at > floor);
        let mut pages = 1;
        while more && pages < READ_PAGES {
            let mut params = base(session, READ_ITEMS);
            params["beforeSeq"] = json!(oldest);
            if let Some(since) = since {
                params["sinceSeq"] = json!(since);
            }
            let Some(older) = fetch(params).await else {
                break;
            };
            // An engine that cannot page back answers with the newest items.
            if older.get("before").is_none() {
                break;
            }
            pages += 1;
            let mut older_items = slim(&older);
            if older_items.is_empty() {
                more = false;
                break;
            }
            older_items.append(&mut items);
            items = older_items;
            oldest = older["window_first_seq"].as_u64();
            more = full(&older) && oldest.is_some_and(|at| at > floor);
        }
        if more {
            unread = oldest.map_or(0, |at| at.saturating_sub(floor));
        }
    }
    Some(Gathered {
        items,
        seq,
        unread,
        since,
    })
}

/// The slimmed items of `session`'s conversation after `since` (from its
/// start, as far as [`READ_PAGES`] pages reach, when `None`), over the bus,
/// and its newest sequence number: user and assistant text and the kind of
/// everything else, never a tool result. `None` when the hub cannot read
/// it.
pub(crate) async fn items(
    client: &Client,
    session: &str,
    since: Option<u64>,
) -> Option<(Vec<Value>, u64)> {
    let fetch = |params| page(client, params);
    let gathered = gather(&fetch, session, since, since.is_none()).await?;
    Some((gathered.items, gathered.seq))
}

/// `path` as a member's own project names it: relative to `project` when it
/// lies inside it.
pub fn relative(path: &str, project: Option<&str>) -> String {
    let Some(project) = project.map(|p| p.trim_end_matches(['/', '\\'])) else {
        return path.to_owned();
    };
    if project.is_empty() {
        return path.to_owned();
    }
    path.strip_prefix(project)
        .and_then(|rest| rest.strip_prefix(['/', '\\']))
        .filter(|rest| !rest.is_empty())
        .map_or_else(|| path.to_owned(), str::to_owned)
}

/// The newest of `requests` (oldest first) that fit `budget` characters, at
/// most `max`; and how many older ones were left out.
pub fn newest_requests(requests: &[String], max: usize, budget: usize) -> (Vec<String>, usize) {
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0;
    for request in requests.iter().rev() {
        let size = request.chars().count() + 3;
        if kept.len() >= max || (used + size > budget && !kept.is_empty()) {
            break;
        }
        used += size;
        kept.push(request.clone());
    }
    let left = requests.len() - kept.len();
    kept.reverse();
    (kept, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> Value {
        json!({"kind": "user_message", "text": text})
    }
    fn said(text: &str) -> Value {
        json!({"kind": "assistant_text", "text": text})
    }
    fn tool(name: &str, input: Value) -> Value {
        json!({"kind": "tool_use", "id": "t", "name": name, "input": input})
    }

    #[test]
    fn only_the_users_own_messages_are_requests() {
        let items = vec![
            user("Add CSV export to billing"),
            said("On it."),
            user("[fleet] session:abc (Tests) says:\nall green"),
            user("[fleet] Worker finished:\n- abc"),
            user("[supervisor] An agent is now blocked on a decision:"),
            user(
                "[pull request] New review comments on o/r #3 https://github.com/o/r/pull/3 (1 new):\n\n- a.rs:1 (thread T)\n  rev:\n  > Rename it",
            ),
            user(
                "[Message from the assistant on the linked hub \"desk\" (Peer tell depth 0 of at most 4)]",
            ),
            user("<task-notification>done</task-notification>"),
            json!({"kind": "tool_result", "tool_use_id": "t", "content": "user said hi", "is_error": false}),
            user("  "),
            user("Also add\na header row"),
            said("Done."),
        ];
        let read = reading(&items, 11, 1);
        assert_eq!(
            read.requests,
            ["Add CSV export to billing", "Also add a header row"]
        );
        assert_eq!(read.seq, 11);
    }

    #[test]
    fn exchanges_end_with_the_final_run_of_assistant_text() {
        let items = vec![
            user("one"),
            said("thinking out loud"),
            tool("Bash", json!({"command": "ls"})),
            json!({"kind": "tool_result", "content": "x"}),
            said("part a"),
            json!({"kind": "usage", "usage": {}}),
            said("part b"),
            user("two"),
            said("second answer"),
            user("three"),
            said("third answer"),
            user("four (no reply yet)"),
        ];
        let read = reading(&items, 12, 3);
        let pairs: Vec<(&str, &str)> = read
            .exchanges
            .iter()
            .map(|e| (e.request.as_str(), e.reply.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("one", "part a\n\npart b"),
                ("two", "second answer"),
                ("three", "third answer")
            ]
        );
        assert_eq!(reading(&items, 12, 1).exchanges[0].request, "three");
        // A reply read past a cursor, its request before it.
        let tail = reading(&[said("late reply")], 3, 1);
        assert_eq!(tail.exchanges[0].request, "");
        assert_eq!(tail.exchanges[0].reply, "late reply");
    }

    #[test]
    fn files_touched_come_from_edit_tools_deduplicated_and_capped() {
        let mut items = vec![
            tool(
                "Edit",
                json!({"file_path": "/w/app/src/a.rs", "old_string": "x"}),
            ),
            tool(
                "Write",
                json!({"file_path": "/w/app/src/b.rs", "content": "y"}),
            ),
            tool(
                "MultiEdit",
                json!({"file_path": "/w/app/src/a.rs", "edits": []}),
            ),
            tool("NotebookEdit", json!({"notebook_path": "/w/app/n.ipynb"})),
            tool("Read", json!({"file_path": "/w/app/src/c.rs"})),
            tool("Bash", json!({"command": "rm -rf x"})),
            // Codex: the app-server's changes, the rollout's patch headers.
            tool(
                "apply_patch",
                json!({"path": "src/d.rs", "changes": [{"path": "src/d.rs"}, {"path": "src/e.rs"}]}),
            ),
            tool(
                "apply_patch",
                json!({"diff": "*** Begin Patch\n*** Update File: src/f.rs\n@@\n*** Add File: src/g.rs\n*** End Patch"}),
            ),
        ];
        let read = reading(&items, 1, 1);
        assert_eq!(
            read.files,
            [
                "/w/app/src/a.rs",
                "/w/app/src/b.rs",
                "/w/app/n.ipynb",
                "src/d.rs",
                "src/e.rs",
                "src/f.rs",
                "src/g.rs"
            ]
        );
        assert_eq!(read.files_more, 0);
        for i in 0..30 {
            items.push(tool(
                "Write",
                json!({"file_path": format!("/w/app/f{i}.rs")}),
            ));
        }
        let read = reading(&items, 1, 1);
        assert_eq!(read.files.len(), SUMMARY_FILES);
        assert_eq!(read.files_more, 7 + 30 - SUMMARY_FILES);
        assert_eq!(relative("/w/app/src/a.rs", Some("/w/app/")), "src/a.rs");
        assert_eq!(
            relative("/elsewhere/a.rs", Some("/w/app")),
            "/elsewhere/a.rs"
        );
        assert_eq!(relative("src/d.rs", None), "src/d.rs");
    }

    #[test]
    fn compaction_summaries_interruptions_and_provider_context_are_not_requests() {
        for text in [
            "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion.",
            "[Request interrupted by user]",
            "[Request interrupted by user for tool use]",
            "<environment_context>\n  <cwd>/w/app</cwd>\n</environment_context>",
            "<user_instructions>\nBe terse.\n</user_instructions>",
            "# AGENTS.md instructions for /w/app\n\n<INSTRUCTIONS>…",
        ] {
            assert!(!is_user_request(text), "{text}");
        }
        // The user's own words that merely mention them still count.
        assert!(is_user_request("[pull request] please open one for this"));
        assert!(is_user_request(
            "Why did the session say it is being continued from a previous conversation?"
        ));
        let items = vec![
            user("This session is being continued from a previous conversation. Summary: …"),
            user("<environment_context><cwd>/w</cwd></environment_context>"),
            user("Fix the flaky test"),
            said("Fixed."),
        ];
        assert_eq!(reading(&items, 4, 1).requests, ["Fix the flaky test"]);
    }

    #[test]
    fn long_paths_keep_their_end() {
        let long = format!("/w/{}/main.rs", "deep/".repeat(60));
        let read = reading(&[tool("Write", json!({"file_path": long}))], 1, 1);
        assert_eq!(read.files[0].chars().count(), SUMMARY_PATH);
        assert!(read.files[0].starts_with('…') && read.files[0].ends_with("/main.rs"));
    }

    #[test]
    fn a_reading_is_redacted_before_it_is_used() {
        let secret = "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let items = vec![
            user(&format!("use the key {secret}")),
            said(&format!("Set {secret} in the env.")),
            tool("Write", json!({"file_path": format!("/w/{secret}.env")})),
        ];
        let read = reading(&items, 3, 1).redacted();
        let all = format!("{read:?}");
        assert!(!all.contains(secret), "{all}");
        assert!(read.requests[0].contains("[redacted]"));
    }

    /// A conversation of `count` items (sequence numbers 1..=count), served
    /// the way the engine does: `sinceSeq`, `beforeSeq` and `limit` (the
    /// newest of what matches), echoing `before` when `pages` is set.
    fn engine(count: u64, pages: bool) -> impl Fn(Value) -> std::future::Ready<Option<Value>> {
        move |params: Value| {
            let since = params["sinceSeq"].as_u64().unwrap_or(0);
            let before = params["beforeSeq"].as_u64().filter(|_| pages);
            let limit = params["limit"].as_u64().unwrap_or(u64::MAX);
            let end = before.map_or(count, |b| b.saturating_sub(1)).min(count);
            let start = (since + 1).max(end.saturating_sub(limit) + 1);
            let items: Vec<Value> = (start..=end)
                .map(|seq| {
                    if seq % 2 == 1 {
                        user(&format!("request {seq}"))
                    } else {
                        said(&format!("reply {seq}"))
                    }
                })
                .collect();
            let mut reply = json!({
                "seq": count,
                "first_seq": 1,
                "window_first_seq": (start <= end).then_some(start),
                "items": items,
            });
            if let Some(before) = before {
                reply["before"] = json!(before);
            }
            std::future::ready(Some(reply))
        }
    }

    fn read_now(fetch: impl Fn(Value) -> std::future::Ready<Option<Value>>, read: Read) -> Reading {
        futures_util::FutureExt::now_or_never(read_pages(fetch, "s", read))
            .flatten()
            .unwrap()
    }

    #[test]
    fn a_read_past_a_cursor_pages_back_to_it_and_counts_what_it_could_not_reach() {
        let since = |since| Read {
            since: Some(since),
            exchanges: 1,
            whole: false,
        };
        // 500 items after the cursor: three pages reach it, nothing skipped.
        let read = read_now(engine(600, true), since(100));
        assert_eq!(read.unread, 0);
        assert!(!read.unchanged);
        assert_eq!(
            read.requests.first().map(String::as_str),
            Some("request 101")
        );
        assert_eq!(read.requests.len(), 250);
        assert_eq!(read.exchanges[0].reply, "reply 600");
        // Past the page cap, what was not reached is counted.
        let read = read_now(engine(1_300, true), since(100));
        assert_eq!(
            read.requests.first().map(String::as_str),
            Some("request 301")
        );
        assert_eq!(read.unread, 200);
        // An engine that cannot page back: its one page, the rest counted.
        let read = read_now(engine(600, false), since(100));
        assert_eq!(
            read.requests.first().map(String::as_str),
            Some("request 401")
        );
        assert_eq!(read.unread, 300);
        // Nothing after the cursor: unchanged, the latest exchange still read.
        let read = read_now(engine(600, true), since(600));
        assert!(read.unchanged);
        assert!(read.requests.is_empty());
        assert_eq!(read.exchanges[0].reply, "reply 600");
        // A rebuild pages back to the start when it can.
        let whole = Read {
            since: None,
            exchanges: 3,
            whole: true,
        };
        let read = read_now(engine(900, true), whole);
        assert_eq!(read.unread, 0);
        assert_eq!(read.requests.len(), 450);
        assert_eq!(read.exchanges.len(), 3);
        let read = read_now(engine(1_100, true), whole);
        assert_eq!(read.unread, 100);
    }

    #[test]
    fn the_newest_requests_are_kept_within_the_budget() {
        let requests: Vec<String> = (0..10).map(|i| format!("request {i}")).collect();
        let (kept, left) = newest_requests(&requests, 4, 10_000);
        assert_eq!(kept, ["request 6", "request 7", "request 8", "request 9"]);
        assert_eq!(left, 6);
        // The budget clips oldest first, but the newest always fits.
        let (kept, left) = newest_requests(&requests, 10, 25);
        assert_eq!(kept, ["request 8", "request 9"]);
        assert_eq!(left, 8);
        let (kept, _) = newest_requests(&["x".repeat(50)], 10, 5);
        assert_eq!(kept.len(), 1);
    }
}
