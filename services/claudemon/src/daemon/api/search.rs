//! `GET /search`: find what was said, in every chat there is. The looking is
//! [`crate::session::conversation::Found`]'s; here it gets the sessions' names.

pub(super) mod in_session;

use std::borrow::Cow;
use std::time::Duration;

use axum::{extract::Query, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::session::conversation::{said, ConversationItem, Found, Hit, Place, Stop};
use workspacer_kernel::search_text::{fold, Words};

const DEFAULT_RESULTS: usize = 30;
const MAX_RESULTS: usize = 100;
/// A search asks for what was said outside of Workspacer to be read again when
/// that was last done longer ago than this.
const IMPORTED_LATELY: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Deserialize)]
pub(super) struct SearchParams {
    pub(super) q: Option<String>,
    pub(super) limit: Option<usize>,
    /// `next` of the page before.
    pub(super) cursor: Option<String>,
}

/// A match, with what names its session.
#[derive(Debug, Serialize)]
struct Named {
    #[serde(flatten)]
    hit: Hit,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// Who it is resumed with.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
}

pub(super) async fn get_search(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Query(p): Query<SearchParams>,
) -> impl IntoResponse {
    let query = p.q.as_deref().map(str::trim).unwrap_or_default().to_owned();
    let words = Words::new(&query);
    if !words.is_enough() {
        let mut reply = json!({ "query": query, "results": [], "truncated": false });
        if !query.is_empty() {
            reply["incomplete"] = json!({ "too_short": true });
        }
        return Json(reply).into_response();
    }
    let from = match p.cursor.as_deref().filter(|cursor| !cursor.is_empty()) {
        None => None,
        Some(cursor) => match cursor.parse::<Place>() {
            Ok(place) => Some(place),
            Err(()) => return (StatusCode::BAD_REQUEST, "invalid cursor").into_response(),
        },
    };
    let imported = conv.all_imported();
    if !conv.importing_all() && imported.is_none_or(|ago| ago > IMPORTED_LATELY) {
        conv.ask_for_import();
    }
    let limit = p.limit.unwrap_or(DEFAULT_RESULTS).clamp(1, MAX_RESULTS);
    // Somebody who types on asks again, and nobody waits for the first answer.
    let stop = Stop::default();
    let _stop = stop.on_drop();
    let importing = !crate::daemon::chat_import::is_ready_to_search(&store, &conv, &db).await;
    let unavailable = conv.chats_unavailable().map(str::to_owned);
    let found = tokio::task::spawn_blocking(move || {
        let found = conv.search(&words, from, limit, &stop)?;
        anyhow::Ok(named(&store, &db, found))
    });
    let (results, found) = match found.await {
        Ok(Ok(found)) => found,
        Ok(Err(err)) => return unreadable(&err),
        Err(err) => return unreadable(&err.into()),
    };
    let mut reply = json!({
        "query": query,
        "results": results,
        "truncated": found.next.is_some(),
    });
    if let Some(from) = found.from {
        reply["from"] = json!(from.to_string());
    }
    if let Some(next) = found.next {
        reply["next"] = json!(next.to_string());
    }
    // What was not looked through, and why.
    let (left_out, damaged) = (found.left_out, found.damaged);
    if left_out > 0 || damaged > 0 || importing || unavailable.is_some() {
        reply["incomplete"] = json!({
            "chats": left_out,
            "damaged": damaged,
            "importing": importing,
            "problem": unavailable,
        });
    }
    Json(reply).into_response()
}

/// The matches with what their sessions are called, where they ran and with whom
/// (blocking), and the rest of what was found.
fn named(store: &SessionStore, db: &Db, mut found: Found) -> (Vec<Named>, Found) {
    let mut known: std::collections::HashMap<String, [Option<String>; 3]> = Default::default();
    let mut names = |id: &str| {
        let name = known.entry(id.to_owned()).or_insert_with(|| {
            let row = db.history_row(id).ok().flatten();
            let title = row.as_ref().and_then(|row| {
                let titles = [row.title.as_deref(), Some(row.name.as_str())];
                let mut titles = titles.into_iter().flatten().map(str::trim);
                titles.find(|t| !t.is_empty()).map(str::to_owned)
            });
            let cwd = store.get(id).and_then(|state| state.cwd);
            let cwd = cwd.or_else(|| row.as_ref().map(|row| row.cwd.clone()));
            let provider = row.map(|row| row.provider().to_owned());
            [cwd.filter(|cwd| !cwd.is_empty()), title, provider]
        });
        name.clone()
    };
    let results = { std::mem::take(&mut found.hits).into_iter() }
        .map(|hit| {
            let [cwd, title, provider] = names(&hit.session_id);
            Named {
                hit,
                cwd,
                title,
                provider,
            }
        })
        .collect();
    (results, found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::api::test_support::{get, request, test_state};
    use serde_json::Value;

    async fn search(state: &ApiState, path: &str) -> Value {
        let (status, body) = request(state.clone(), get(path)).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    fn message(text: &str) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }
    }

    #[tokio::test]
    async fn a_match_names_its_session_and_its_message() {
        let state = test_state();
        state.store.register_managed("live-1", "/repo", "claude");
        state.conv.push(
            "live-1",
            vec![
                message("Hello"),
                message("Please fix the Flaky Parser test"),
            ],
        );
        let v = search(&state, "/search?q=flaky%20parser").await;
        assert_eq!(v["results"].as_array().unwrap().len(), 1);
        let hit = &v["results"][0];
        assert_eq!(hit["snippet"], "Please fix the Flaky Parser test");
        assert_eq!(
            (&hit["kind"], &hit["cwd"]),
            (&json!("user"), &json!("/repo"))
        );
        let read = search(&state, "/sessions/live-1/conversation").await;
        assert_eq!(read["item_ids"][1], hit["item"]);
        assert_eq!((&v["truncated"], v.get("next")), (&json!(false), None));
    }

    #[tokio::test]
    async fn what_is_typed_is_never_an_error() {
        let state = test_state();
        state.conv.push("s", vec![message("a* OR (b) \" NEAR")]);
        for query in [
            "a",
            "%22",
            "%22%22",
            "*",
            "a*%20OR%20(",
            "NEAR(",
            "%00x",
            "'",
        ] {
            let v = search(&state, &format!("/search?q={query}")).await;
            assert!(v["results"].is_array(), "{query}");
        }
        for short in ["a", "%231", "a%20a"] {
            let v = search(&state, &format!("/search?q={short}")).await;
            assert_eq!(v["results"], json!([]));
            assert_eq!(v["incomplete"], json!({"too_short": true}), "{short}");
        }
        assert!(search(&state, "/search?q=").await["incomplete"].is_null());
        let (status, _) = request(state.clone(), get("/search?q=near&cursor=1.x.2")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
