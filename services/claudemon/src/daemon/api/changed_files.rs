//! `GET /sessions/:id/changed-files`: the files an agent changed in a chat, or
//! in a part of it, whichever provider and tool. From the chat's own items; of
//! an older chat, which has none for files, from its tool calls
//! ([`crate::session::conversation::changed_files`]).

use axum::extract::{Path, Query};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::conversation::{retained_conversation, unreadable, withheld};
use super::*;
use crate::session::conversation::changed_files::Gather;

/// Items read at a time, newest first.
const PAGE: usize = 1_000;
/// Pages read before the part asked for, to find the calls of its results and
/// the message its first turn began with.
const PAGES_BEFORE: usize = 3;
const DEFAULT_FILES: usize = 100;
const MAX_FILES: usize = 1_000;

#[derive(Debug, Deserialize)]
pub(super) struct ChangedFilesParams {
    /// Only what came after this sequence number of the chat.
    since: Option<u64>,
    /// Only what came before this one.
    before: Option<u64>,
    /// The newest so many files.
    limit: Option<usize>,
}

pub(super) async fn get_changed_files(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Query(p): Query<ChangedFilesParams>,
) -> impl IntoResponse {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let log = retained_conversation(&store, &conv, &db, &id).await;
    let row = db.history_row(&id).ok().flatten();
    let cwd = store.get(&id).and_then(|state| state.cwd);
    let cwd = cwd.or_else(|| row.map(|row| row.cwd).filter(|cwd| !cwd.is_empty()));
    let mut gather = Gather::new(cwd, p.since);
    let mut position = None;
    let (mut before, mut pages_before) = (p.before, 0);
    let mut older_omitted = false;
    loop {
        let window = match log.snapshot_window(&id, None, before, Some(PAGE)).await {
            Ok(Some(window)) => window,
            Ok(None) => break,
            Err(err) if position.is_none() => return unreadable(&err),
            // What came after it was looked through.
            Err(_) => {
                older_omitted = true;
                break;
            }
        };
        let (first, oldest) = (window.window_first_seq, window.first_seq);
        position.get_or_insert((window.seq, window.epoch, oldest));
        // Inputs and results can be long, and are looked through.
        let looked = tokio::task::spawn_blocking(move || {
            gather.add(&window.items, &window.item_ids);
            gather
        });
        gather = match looked.await {
            Ok(looked) => looked,
            Err(err) => return not_looked_through(&err),
        };
        if first.is_none_or(|first| first <= oldest) {
            older_omitted |= first.is_none() && before.is_some() && before > Some(oldest);
            break;
        }
        if p.since.is_some() && first <= p.since.map(|since| since + 1) {
            if gather.is_done() || pages_before == PAGES_BEFORE {
                break;
            }
            pages_before += 1;
        }
        before = first;
    }
    if position.is_none() {
        if let Some(why) = withheld(&store, &conv, &db, &id) {
            return unreadable(&why);
        }
    }
    let (seq, epoch, first_seq) = position.unwrap_or_default();
    older_omitted |= p.since.is_none_or(|since| since < first_seq) && log.truncated(&id);
    let from = gather.from().and_then(|at| {
        use time::format_description::well_known::Rfc3339;
        let at = time::OffsetDateTime::parse(at, &Rfc3339).ok()?;
        Some((at.unix_timestamp_nanos() / 1_000_000) as i64)
    });
    let (mut checked, mut why) = store.checkpoints().files_checked(&id, from);
    if checked == Some(true) && conv.has_files_waiting(&id) {
        let waits = "the files of the last turn wait for the message being written";
        (checked, why) = (Some(false), Some(waits.into()));
    }
    let limit = p.limit.unwrap_or(DEFAULT_FILES).clamp(1, MAX_FILES);
    let found = match tokio::task::spawn_blocking(move || gather.files(limit)).await {
        Ok(found) => found,
        Err(err) => return not_looked_through(&err),
    };
    let mut reply = json!({
        "session_id": id,
        "seq": seq,
        "first_seq": first_seq,
        "files": found.files,
        "more": found.more,
        // Whether what commands changed is in here too.
        "commands": { "checked": checked, "reason": why },
    });
    if let Some(epoch) = epoch {
        reply["epoch"] = json!(epoch);
    }
    if older_omitted {
        reply["older_omitted"] = json!(true);
    }
    Json(reply).into_response()
}

fn not_looked_through(err: &tokio::task::JoinError) -> axum::response::Response {
    tracing::warn!(?err, "looking for changed files panicked");
    let why = "the chat could not be looked through";
    (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
}

#[cfg(test)]
mod tests;
