//! What a lineage summary reads from one member's conversation, with no
//! model: the user's own requests, the latest exchanges, and the files the
//! member changed. Built from `sessions.conversation` items ([`reading`]), and
//! the files from `sessions.changedFiles`; [`read`] is the bus part. Nothing it
//! returns has been redacted: [`Reading::redacted`] masks credentials before
//! any of it is rendered for a model or shown.
use super::{SUMMARY_MESSAGE, clip, touched::Touched};
use crate::{client::Client, services::sessions::live_controls::summary::redact};
use serde_json::{Value, json};
use std::time::Duration;
pub use workspacer_kernel::user_request::is_user_request;
use workspacer_kernel::{
    chat_item::{Pieces, ends_reply},
    methods,
};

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
/// The newest items read first for a latest exchange when nothing was said
/// since the last summary. The files of a long turn can fill them.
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
    /// The files that changed in what was read, each once, the latest
    /// [`SUMMARY_FILES`].
    pub files: Touched,
    /// Nothing was said or changed after the cursor: the exchanges are the
    /// latest from before it, read only to say where the member stands.
    pub unchanged: bool,
    /// Conversation entries (sequence numbers) the read could not reach:
    /// between the cursor and the oldest page read, or, in a rebuild, before
    /// it. About, not exact: one entry can be updated more than once, and an
    /// engine leaves out numbers, very many, when it picks a chat up again.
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
        self.files = self.files.map(redact);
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

/// A reading of conversation `items` (oldest first) whose newest sequence
/// number is `seq`: the user's requests and the last `exchanges` exchanges, all
/// mechanical.
pub fn reading(items: &[Value], seq: u64, exchanges: usize) -> Reading {
    let mut out = Reading {
        seq,
        ..Reading::default()
    };
    let mut done: Vec<Exchange> = Vec::new();
    let mut current: Option<Exchange> = None;
    // The assistant text since the last other item: one reply in fragments.
    let mut in_run = false;
    let mut pieces = Pieces::default();
    for item in items {
        let kind = item["kind"].as_str().unwrap_or("");
        let is_more = pieces.is_more(kind, item["message_id"].as_str());
        match kind {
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
            // Workspacer's own words, not the agent's.
            "assistant_text" if item["notice"] == true => {}
            "assistant_text" => {
                let text = item["text"].as_str().unwrap_or("");
                if text.trim().is_empty() {
                    continue;
                }
                let exchange = current.get_or_insert_with(Exchange::default);
                if in_run {
                    if !is_more {
                        exchange.reply.push_str("\n\n");
                    }
                    exchange.reply.push_str(text);
                } else {
                    exchange.reply = text.to_owned();
                }
                in_run = true;
            }
            kind if ends_reply(kind) => in_run = false,
            // The rest sits between the fragments of one reply.
            _ => {}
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

/// A page's items with only what a reading uses: user and assistant text, and
/// every other item's kind (which may end a run of assistant text).
fn slim(window: &Value) -> Vec<Value> {
    window["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let kind = item["kind"].as_str().unwrap_or("");
            match kind {
                "user_message" | "assistant_text" => {
                    json!({"kind": kind, "text": item["text"], "notice": item["notice"],
                        "message_id": item["message_id"]})
                }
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
    let files = |params| async move {
        client
            .call_with_timeout(methods::SESSIONS_CHANGED_FILES, params, READ_TIMEOUT)
            .await
            .inspect_err(|err| tracing::debug!(%err, session, "changed files not read"))
            .ok()
    };
    read_pages(|params| page(client, params), files, session, read).await
}

/// [`read`] over `fetch`, one `sessions.conversation` call each, and `files`,
/// the `sessions.changedFiles` call, made only when a file can have changed.
async fn read_pages<F, Fut, G, Files>(
    fetch: F,
    files: G,
    session: &str,
    read: Read,
) -> Option<Reading>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Option<Value>>,
    G: Fn(Value) -> Files,
    Files: Future<Output = Option<Value>>,
{
    let Gathered {
        items,
        seq,
        unread,
        since,
        files_since,
    } = gather(&fetch, session, read.since, read.whole).await?;
    let mut out = reading(&items, seq, read.exchanges.max(1));
    out.unread = unread;
    // Without a tool call or a file in the span no file changed in it.
    let may_have_files = unread > 0
        || items.iter().any(|item| {
            matches!(
                item["kind"].as_str(),
                Some("tool_use" | "tool_result" | "file")
            )
        });
    if may_have_files {
        // The same span: what came after `seq` is for the next read.
        let mut params = json!({
            "sessionId": session,
            "beforeSeq": seq + 1,
            "limit": SUMMARY_FILES,
        });
        if let Some(after) = files_since {
            params["sinceSeq"] = json!(after);
        }
        let mut reply = files(params.clone()).await;
        if reply.is_none() {
            // The next read begins behind this span: they are told now or never.
            reply = files(params).await;
        }
        out.files = Touched::of(reply.as_ref());
    }
    // Files that could not be read may have changed.
    out.unchanged = since.is_some()
        && unread == 0
        && out.requests.is_empty()
        && out.exchanges.is_empty()
        && out.files.is_empty();
    // Nothing was said since the cursor: the latest exchange still names
    // where the member stands.
    if out.exchanges.is_empty() && since.is_some() {
        out.exchanges = latest(&fetch, session, read.exchanges.max(1)).await;
    }
    Some(out)
}

/// The newest exchanges of `session`, paging back at most [`READ_PAGES`] pages
/// until there is one.
async fn latest<F, Fut>(fetch: &F, session: &str, exchanges: usize) -> Vec<Exchange>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Option<Value>>,
{
    let mut items = Vec::new();
    let mut params = base(session, LATEST_ITEMS);
    for _ in 0..READ_PAGES {
        let Some(window) = fetch(params.clone()).await else {
            break;
        };
        // An engine that cannot page back answers with the newest items.
        if params.get("beforeSeq").is_some() && window.get("before").is_none() {
            break;
        }
        let mut older = slim(&window);
        older.append(&mut items);
        items = older;
        let found = reading(&items, 0, exchanges).exchanges;
        let oldest = window["window_first_seq"].as_u64();
        if !found.is_empty() || oldest.is_none_or(|at| at <= 1) {
            return found;
        }
        params = base(session, READ_ITEMS);
        params["beforeSeq"] = json!(oldest);
    }
    Vec::new()
}

/// One `sessions.conversation` request's parameters. What tools were given and
/// gave back is not read: one page stays small.
fn base(session: &str, limit: u64) -> Value {
    json!({
        "sessionId": session,
        "limit": limit,
        "resultChars": 1,
        "inputChars": 1,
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
    /// The files that changed after this entry belong to the same read: the
    /// cursor, or with none the entry before the oldest page read. `None`: all
    /// of them.
    files_since: Option<u64>,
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
    Fut: Future<Output = Option<Value>>,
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
    let mut oldest = window["window_first_seq"].as_u64();
    if let Some(floor) = floor {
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
    let files_since = match since {
        None if !whole || unread > 0 => oldest.map(|at| at.saturating_sub(1)),
        since => since,
    };
    Some(Gathered {
        items,
        seq,
        unread,
        since,
        files_since,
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
            json!({"kind": "assistant_text", "notice": true, "text": "Cut off."}),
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

    /// The engine's answer about changed files, and what it was asked, if it was.
    fn read_files(count: u64, read: Read, reply: Option<Value>) -> (Reading, Option<Value>) {
        let asked = std::cell::RefCell::new(Vec::new());
        let files = |params: Value| {
            asked.borrow_mut().push(params);
            std::future::ready(reply.clone())
        };
        // Every tenth entry is a tool's.
        let fetch = |params: Value| {
            let mut page = engine(count, true)(params).into_inner().unwrap();
            let first = page["window_first_seq"].as_u64().unwrap_or(0);
            let items = page["items"].as_array_mut().unwrap();
            for (item, seq) in items.iter_mut().zip(first..) {
                if seq % 10 == 0 {
                    *item = json!({"kind": "tool_result", "content": "x"});
                }
            }
            std::future::ready(Some(page))
        };
        let out = futures_util::FutureExt::now_or_never(read_pages(fetch, files, "s", read));
        let mut asked = asked.into_inner();
        // A call that failed is made once more.
        let times = if reply.is_none() { 2 } else { 1 };
        assert!(asked.is_empty() || asked.len() == times);
        (out.flatten().unwrap(), asked.pop())
    }

    #[test]
    fn paths_are_relative_to_the_project_they_are_in() {
        assert_eq!(relative("/w/app/src/a.rs", Some("/w/app/")), "src/a.rs");
        assert_eq!(
            relative("/elsewhere/a.rs", Some("/w/app")),
            "/elsewhere/a.rs"
        );
        assert_eq!(relative("src/d.rs", None), "src/d.rs");
    }

    /// A hundred files of one turn are behind the last reply.
    #[test]
    fn many_files_do_not_hide_where_the_member_stands() {
        let fetch = |params: Value| {
            let mut page = engine(300, true)(params).into_inner().unwrap();
            let first = page["window_first_seq"].as_u64().unwrap_or(0);
            let items = page["items"].as_array_mut().unwrap();
            for (item, seq) in items.iter_mut().zip(first..) {
                if seq > 200 {
                    *item = json!({"kind": "file", "path": "/w/a"});
                }
            }
            std::future::ready(Some(page))
        };
        let read = Read {
            since: Some(300),
            exchanges: 1,
            whole: false,
        };
        let read = read_now(fetch, read);
        assert!(read.unchanged);
        assert_eq!(read.exchanges[0].reply, "reply 200");
    }

    #[test]
    fn files_are_asked_for_the_span_that_was_read() {
        let asked = |count: u64, since, whole| {
            let read = Read {
                since,
                exchanges: 1,
                whole,
            };
            let none = json!({"files": [], "more": 0});
            let (read, asked) = read_files(count, read, Some(none));
            assert!(read.files.is_empty());
            let asked = asked.unwrap();
            assert_eq!(asked["sessionId"], "s");
            assert_eq!(asked["beforeSeq"], count + 1);
            assert_eq!(asked["limit"], SUMMARY_FILES);
            asked["sinceSeq"].as_u64()
        };
        assert_eq!(asked(600, Some(100), false), Some(100));
        // The newest page is the entries 401 to 600.
        assert_eq!(asked(600, None, false), Some(400));
        assert_eq!(asked(600, None, true), None);
        // A cursor past the chat is not used.
        assert_eq!(asked(600, Some(9_000), false), Some(400));
        // A rebuild of a long chat stops after its pages, and so do the files;
        // past a cursor they are asked for all the same.
        let reached = READ_ITEMS * READ_PAGES as u64;
        assert_eq!(asked(3_000, None, true), Some(3_000 - reached));
        assert_eq!(asked(3_000, Some(100), false), Some(100));
    }

    #[test]
    fn files_are_not_asked_for_when_nothing_new_can_have_changed_one() {
        let past = |since| Read {
            since: Some(since),
            exchanges: 1,
            whole: false,
        };
        // Nothing new at all: a call that would fail leaves it unchanged.
        let (read, asked) = read_files(600, past(600), None);
        assert!(asked.is_none() && read.unchanged && !read.files.not_read);
        // Only words.
        let (read, asked) = read_files(605, past(600), None);
        assert!(asked.is_none() && !read.unchanged && !read.files.not_read);
        assert_eq!(read.exchanges[0].reply, "reply 604");
    }

    #[test]
    fn files_that_cannot_be_read_neither_fail_a_reading_nor_leave_it_unchanged() {
        // Only the tool's entry is new.
        let read = Read {
            since: Some(599),
            exchanges: 1,
            whole: false,
        };
        let (failed, asked) = read_files(600, read, None);
        assert!(asked.is_some() && failed.files.not_read && !failed.unchanged);
        assert_eq!(failed.exchanges[0].reply, "reply 598");
        let (none, _) = read_files(600, read, Some(json!({"files": [], "more": 0})));
        assert!(none.unchanged && !none.files.not_read);
        // A file the folder showed after the last words is something new.
        let late = json!({"files": [{"path": "/w/a", "via": "folder"}], "more": 0});
        let (late, _) = read_files(600, read, Some(late));
        assert!(!late.unchanged);
        assert_eq!(late.files.in_turns, ["/w/a"]);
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
    fn a_reading_is_redacted_before_it_is_used() {
        let secret = "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let items = vec![
            user(&format!("use the key {secret}")),
            said(&format!("Set {secret} in the env.")),
        ];
        let mut read = reading(&items, 3, 1);
        read.files = Touched {
            edited: vec![format!("/w/{secret}.env")],
            in_turns: vec![format!("/w/{secret}.log")],
            deleted: vec![format!("/w/{secret}.log")],
            ..Touched::default()
        };
        let read = read.redacted();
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
        let files = |_| std::future::ready(Some(json!({"files": [], "more": 0})));
        futures_util::FutureExt::now_or_never(read_pages(fetch, files, "s", read))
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
