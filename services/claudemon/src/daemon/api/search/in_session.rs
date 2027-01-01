//! `GET /sessions/:id/find`: every place one conversation says something, the
//! part a client has not loaded included. Each match names its item as
//! `/conversation` does (`item_ids`), so the client can read back to it.

use std::collections::{HashMap, VecDeque};

use axum::extract::Path;

use super::*;

/// Items read at a time, newest first.
const PAGE: usize = 1_000;
/// Matches named; past it the oldest are only counted.
const MAX_MATCHES: usize = 500;

#[derive(Debug, Deserialize)]
pub(in crate::daemon::api) struct FindParams {
    q: Option<String>,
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
            let lower = text.to_lowercase();
            if !words.all_in(&lower) {
                continue;
            }
            self.total += 1;
            if self.matches.len() >= MAX_MATCHES {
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
                snippet: palette_snippet(&text, &lower, words),
                timestamp: timestamp.clone(),
            });
        }
    }
}

/// Cut as `/search` cuts it, which holds only the start of a long text: a
/// client goes from its hit to this match by it.
fn palette_snippet(text: &str, lower: &str, words: &Words) -> String {
    if let Some((end, _)) = text.char_indices().nth(MAX_ENTRY_CHARS) {
        let start = &text[..end];
        let start_lower = start.to_lowercase();
        if words.all_in(&start_lower) {
            return snippet(start, &start_lower, words);
        }
    }
    snippet(text, lower, words)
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
    let mut found = Found::default();
    let mut older_omitted = false;
    if !words.is_empty() {
        let log = retained_conversation(&store, &conv, &db, &id).await;
        let mut before = None;
        // An earlier part that cannot be read ends the pages early.
        let mut whole = false;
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
            whole = first.map_or(before.is_none(), |first| first <= oldest);
            if whole || first.is_none() {
                break;
            }
            before = first;
        }
        older_omitted |= match &log {
            Retained::Live(_) | Retained::Withheld(_) => log.truncated(&id),
            // What it does not hold in memory was read from the file above.
            Retained::Replayed(_) => log.omits_older() || (before.is_some() && !whole),
        };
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
    use serde_json::Value;

    fn said(text: &str) -> ConversationItem {
        ConversationItem::AssistantText {
            text: text.into(),
            message_id: Some(text.into()),
            timestamp: Some("2026-10-07T10:00:00Z".into()),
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

    /// The palette holds the start of a long text; both cut the same piece.
    #[test]
    fn a_long_text_is_cut_as_the_palette_cuts_it() {
        let apart = format!("retry {} webhook ", "x ".repeat(200));
        let text = format!("{apart}{} retry webhook at last", "y ".repeat(4_000));
        let item = said(&text);
        let words = Words::new("retry webhook");
        let entries = extract(std::slice::from_ref(&item));
        let hit = snippet(&entries[0].text, &entries[0].lower, &words);
        let mut found = Found::default();
        found.add(&[item], &[1], &words);
        assert_eq!(found.matches[0].snippet, hit);
        let late = Words::new("last");
        let mut found = Found::default();
        found.add(&[said(&text)], &[1], &late);
        assert!(found.matches[0].snippet.contains("at last"));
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
