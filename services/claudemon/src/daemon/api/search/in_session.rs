//! `GET /sessions/:id/find`: every place one conversation says something, the
//! part a client has not loaded included. Each match names its item as
//! `/conversation` does (`item_ids`), so the client can read back to it.

use std::collections::{HashMap, VecDeque};

use axum::extract::Path;

use workspacer_kernel::hub_blocks;

use super::*;
use crate::session::conversation::is_told_by_message;

/// Items read at a time, newest first.
const PAGE: usize = 1_000;
/// Matches named; past it the oldest are only counted, but for one asked for.
const MAX_MATCHES: usize = 500;

#[derive(Debug, Deserialize)]
pub(in crate::daemon::api) struct FindParams {
    q: Option<String>,
    /// Name the match in this item, however many there are after it.
    item: Option<u64>,
}

#[derive(Debug, Serialize, PartialEq)]
struct Match {
    /// The item that says it.
    item: u64,
    /// The item a client draws it with: a result is shown with its call.
    row: u64,
    /// Items from `row` to the end of the conversation, both counted: how
    /// many to read to have it.
    from_end: usize,
    kind: &'static str,
    snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
}

#[derive(Default)]
struct Found {
    /// Oldest first.
    matches: VecDeque<Match>,
    total: usize,
    /// Items looked at so far.
    read: usize,
    /// Looked for ([`FindParams::item`]).
    wanted: Option<u64>,
    /// Results named here whose call was not come to yet.
    calls: HashMap<String, Vec<u64>>,
}

impl Found {
    /// Look through a page, itself oldest first, that ends where the last one
    /// began.
    fn add(&mut self, items: &[ConversationItem], ids: &[u64], words: &Words) {
        for (item, id) in items.iter().zip(ids).rev() {
            self.read += 1;
            if let ConversationItem::ToolUse { id: call, .. } = item {
                for result in self.calls.remove(call).unwrap_or_default() {
                    if let Some(found) = self.matches.iter_mut().find(|m| m.item == result) {
                        (found.row, found.from_end) = (*id, self.read);
                    }
                }
            }
            let Some((kind, text, timestamp)) = searchable(item) else {
                continue;
            };
            if !words.all_in_text(&text) || is_told_by_message(item, words) {
                continue;
            }
            self.total += 1;
            if self.matches.len() >= MAX_MATCHES && self.wanted != Some(*id) {
                continue;
            }
            if let ConversationItem::ToolResult { tool_use_id, .. } = item {
                let waiting = self.calls.entry(tool_use_id.clone()).or_default();
                waiting.push(*id);
            }
            self.matches.push_front(Match {
                item: *id,
                row: *id,
                from_end: self.read,
                kind,
                snippet: words.snippet(&text),
                timestamp: timestamp.clone(),
            });
        }
    }
}

/// An item's kind, whole text and time, when it is one to look in: what was
/// said, as `/search` has it, and what else the chat shows.
fn searchable(item: &ConversationItem) -> Option<(&'static str, Cow<'_, str>, &Option<String>)> {
    Some(match item {
        ConversationItem::UserMessage {
            text, timestamp, ..
        } => match said(item) {
            Some((kind, text)) => (kind, text.into(), timestamp),
            // The chat shows what Workspacer wrote for the user.
            None => ("user", hub_blocks::user_words(text).into(), timestamp),
        },
        ConversationItem::AssistantText { timestamp, .. }
        | ConversationItem::AssistantQuestions { timestamp, .. }
        | ConversationItem::SlashCommand { timestamp, .. } => {
            let (kind, text) = said(item)?;
            (kind, text.into(), timestamp)
        }
        ConversationItem::Decision(decision) => {
            let (kind, text) = said(item)?;
            (kind, text.into(), &decision.timestamp)
        }
        ConversationItem::AssistantNotice {
            text, timestamp, ..
        } => ("assistant", text.into(), timestamp),
        ConversationItem::ToolUse {
            name,
            input,
            timestamp,
            ..
        } => (
            "tool",
            format!("{name} {}", tool_text(input)).into(),
            timestamp,
        ),
        ConversationItem::ToolResult {
            content, timestamp, ..
        } => ("result", content.into(), timestamp),
        ConversationItem::CommandOutput {
            output, timestamp, ..
        } => ("command", output.into(), timestamp),
        ConversationItem::Board { linked, .. }
        | ConversationItem::PullRequest { linked, .. }
        | ConversationItem::Ticket { linked, .. }
        | ConversationItem::Agent { linked, .. } => {
            let (kind, text) = said(item)?;
            (kind, text.into(), &linked.timestamp)
        }
        _ => return None,
    })
}

/// A tool input as words: its string values, not its JSON punctuation.
fn tool_text(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::Object(map) => map
            .values()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub(in crate::daemon::api) async fn get_find(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Query(p): Query<FindParams>,
) -> impl IntoResponse {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let query = p.q.as_deref().map(str::trim).unwrap_or_default().to_owned();
    let words = Words::new(&query);
    let mut found = Found {
        wanted: p.item,
        ..Found::default()
    };
    let mut older_omitted = false;
    if !words.is_empty() {
        let log = retained_conversation(&store, &conv, &db, &id).await;
        let mut before = None;
        loop {
            let window = match log.snapshot_window(&id, None, before, Some(PAGE)).await {
                Ok(Some(window)) => window,
                Ok(None) => break,
                Err(err) if before.is_none() => return unreadable(&err),
                // What came after it was looked through.
                Err(_) => {
                    older_omitted = true;
                    break;
                }
            };
            let (first, oldest) = (window.window_first_seq, window.first_seq);
            let words = words.clone();
            let looked = tokio::task::spawn_blocking(move || {
                found.add(&window.items, &window.item_ids, &words);
                found
            });
            match looked.await {
                Ok(looked) => found = looked,
                Err(err) => {
                    tracing::warn!(?err, "find in conversation panicked");
                    return (StatusCode::INTERNAL_SERVER_ERROR, "find failed").into_response();
                }
            }
            // No first item is an empty conversation, or, once a page before
            // was asked for, one that could not be read.
            if first.is_none_or(|first| first <= oldest) {
                older_omitted |= first.is_none() && before.is_some();
                break;
            }
            before = first;
        }
        older_omitted |= log.truncated(&id);
    }
    let mut reply = json!({
        "session_id": id,
        "query": query,
        "matches": found.matches,
        "total": found.total,
    });
    if older_omitted {
        // The conversation began before what `/conversation` can page to, and
        // so before what was looked through.
        reply["older_omitted"] = json!(true);
    }
    Json(reply).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::{get, request, test_state};
    use crate::session::{Provider, SessionState, Transport};
    use serde_json::Value;
    use workspacer_kernel::hub_blocks;

    fn said(text: &str) -> ConversationItem {
        ConversationItem::AssistantText {
            text: text.into(),
            message_id: Some(text.into()),
            timestamp: Some("2026-10-07T10:00:00Z".into()),
            error: None,
        }
    }

    async fn find(state: &ApiState, path: &str) -> Value {
        let (status, body) = request(state.clone(), get(path)).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    /// Matches in every page come oldest first, named as `/conversation`
    /// names the same items, and `from_end` is a `limit` that reads each.
    #[tokio::test]
    async fn finds_what_no_client_has_loaded() {
        let state = test_state();
        state.store.register_managed("s", "/repo", "claude");
        let mut items = vec![
            said("the webhook must retry"),
            ConversationItem::ToolUse {
                id: "call".into(),
                name: "Bash".into(),
                input: json!({"command":"cargo test"}),
                timestamp: None,
            },
            ConversationItem::ToolResult {
                tool_use_id: "call".into(),
                content: "ok: RETRY of webhook".into(),
                is_error: false,
                timestamp: None,
            },
        ];
        items.extend((0..PAGE + 5).map(|n| said(&format!("filler {n}"))));
        items.push(said("webhook only"));
        items.push(said("retry the webhook"));
        state.conv.push("s", items);

        let v = find(&state, "/sessions/s/find?q=retry%20webhook").await;
        assert_eq!(v["total"], 3);
        assert!(v.get("older_omitted").is_none());
        let of = |key: &str| -> Vec<u64> {
            let matches = v["matches"].as_array().unwrap();
            matches.iter().map(|m| m[key].as_u64().unwrap()).collect()
        };
        let last = PAGE as u64 + 10;
        assert_eq!(of("item"), [1, 3, last]);
        assert_eq!(of("row"), [1, 2, last], "a result is drawn with its call");
        for (row, from_end) in of("row").into_iter().zip(of("from_end")) {
            let read = find(
                &state,
                &format!("/sessions/s/conversation?limit={from_end}"),
            )
            .await;
            assert_eq!(read["item_ids"][0], row);
        }
        assert_eq!(v["matches"][1]["kind"], "result");
        assert_eq!(v["matches"][1]["snippet"], "ok: RETRY of webhook");

        // More than are named, and the one asked for beside them.
        for (query, named) in [("", 0), ("&item=5", 1)] {
            let v = find(&state, &format!("/sessions/s/find?q=filler{query}")).await;
            assert_eq!(v["total"], PAGE + 5);
            let matches = v["matches"].as_array().unwrap();
            assert_eq!(matches.len(), (PAGE + 5).min(MAX_MATCHES) + named);
            assert_eq!(matches[0]["item"] == 5, named == 1);
        }

        let v = find(&state, "/sessions/s/find?q=%20").await;
        assert_eq!((&v["matches"], &v["total"]), (&json!([]), &json!(0)));
    }

    /// Words the hub wrote before the user's own are shown nowhere.
    #[tokio::test]
    async fn hub_blocks_are_not_found() {
        let state = test_state();
        state.store.register_managed("s", "/repo", "claude");
        let text = format!(
            "{}\n```lookout-notes\nsecret plan\n```\n\nhello plan",
            hub_blocks::NOTES_HEADING
        );
        assert_eq!(hub_blocks::user_words(&text).trim(), "hello plan");
        state.conv.push(
            "s",
            vec![ConversationItem::UserMessage {
                text,
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
        assert_eq!(find(&state, "/sessions/s/find?q=secret").await["total"], 0);
        assert_eq!(find(&state, "/sessions/s/find?q=plan").await["total"], 1);
    }

    /// One longer than what is held in memory is still looked through from
    /// its start, and says so.
    #[tokio::test]
    async fn finds_at_the_start_of_a_long_stopped_transcript() {
        let state = test_state();
        let mut rows = crate::session::conversation::tests::two_turn_rows();
        let filler = "filler ".repeat(16 * 1024);
        rows.extend((0..90).map(|n| {
            json!({"type":"assistant","message":{"id":format!("f{n}"),"role":"assistant","model":"claude-sonnet-4-6",
                "content":[{"type":"text","text":filler}]},"timestamp":"2026-10-07T10:01:00Z"})
        }));
        let (scratch, path) = crate::session::conversation::tests::transcript_fixture(&rows);
        assert!(std::fs::metadata(&path).unwrap().len() > 8 * 1024 * 1024);
        crate::session::transcript::allow_root(scratch.0.join(".claude/projects"));
        let mut session = SessionState::new("found-long".into(), Some("/work".into()));
        session.provider = Provider::from("claude");
        session.transport = Transport::Stream;
        session.transcript_path = Some(path);
        let facts = crate::store::history::HistoryFacts::from_state(&session);
        state.db.record_history(&[(facts, true)]).unwrap();
        let v = find(&state, "/sessions/found-long/find?q=off%20left").await;
        assert_eq!(v["total"], 1);
        assert!(v.get("older_omitted").is_none(), "{v}");
    }

    /// A stopped session's transcript is read whole, not stored.
    #[tokio::test]
    async fn finds_in_a_stopped_transcript() {
        let state = test_state();
        let (scratch, path) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        crate::session::transcript::allow_root(scratch.0.join(".claude/projects"));
        let mut session = SessionState::new("found-stopped".into(), Some("/work".into()));
        session.provider = Provider::from("claude");
        session.transport = Transport::Stream;
        session.transcript_path = Some(path);
        let facts = crate::store::history::HistoryFacts::from_state(&session);
        state.db.record_history(&[(facts, true)]).unwrap();
        let v = find(&state, "/sessions/found-stopped/find?q=off%20left").await;
        assert_eq!(v["total"], 1);
        assert_eq!(v["matches"][0]["snippet"], "Noted where we left off.");
        assert!(!state.conv.has_conversation("found-stopped"));

        let (status, _) = request(state.clone(), get("/sessions/..%2Fx/find?q=ab")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
