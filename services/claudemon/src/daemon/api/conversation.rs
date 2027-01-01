//! Transcript, history and conversation reads, including subagent replay,
//! and the history forget route.

use anyhow::Context;
use axum::{
    extract::{Path, Query},
    Json,
};
use serde::Deserialize;
use serde_json::json;

use super::*;
use crate::providers::adapter::session_adapter;
use crate::session::conversation::{ConversationItem, Deleted, ReplayedLog};
use crate::session::{transcript, Provider, SessionMode, Transport};

#[derive(Debug, Deserialize)]
pub(super) struct TranscriptQuery {
    /// Fallback working directory for sessions this daemon isn't tracking:
    /// with `?cwd=`, an unknown id is resolved against the on-disk JSONL at
    /// `~/.claude/projects/<encoded-cwd>/<id>.jsonl` instead of 404ing, so
    /// clients can fetch historical transcripts recorded before the daemon
    /// started (e.g. a timeline replaying an old session).
    pub(super) cwd: Option<String>,
}

pub(super) async fn get_transcript(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptQuery>,
) -> impl IntoResponse {
    // The id is interpolated into a `<projects>/<cwd>/<id>.jsonl` path below —
    // refuse traversal-shaped ids before any filesystem work.
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let Some(state) = store.get(&id) else {
        // Not a live session. With a cwd hint, serve the historical transcript
        // straight from disk (read_for_session confines the read to the
        // projects root); without one, unknown stays 404.
        let Some(cwd) = q.cwd.filter(|c| !c.is_empty()) else {
            // No hint: permanent history may still know the session and hold
            // its transcript (the original, or the daemon's copy).
            let (owned, history) = (id.clone(), db.clone());
            let result = tokio::task::spawn_blocking(move || {
                crate::store::history::readable_transcript(&history, &owned)
                    .filter(|(_, row)| {
                        crate::providers::adapter::adapter_for(
                            &Provider::from(row.provider()),
                            &Transport::from(row.transport()),
                        )
                        .writes_claude_transcript()
                    })
                    .map(|(path, _)| transcript::read_at(&path.to_string_lossy()))
            })
            .await;
            return match result {
                Ok(Some(Ok(t))) => {
                    Json(without_launch_preambles(&db, &id, t).await).into_response()
                }
                Ok(Some(Err(err))) => {
                    tracing::warn!(?err, "history transcript read failed");
                    (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
                }
                Ok(None) => (StatusCode::NOT_FOUND, "session not found").into_response(),
                Err(err) => {
                    tracing::warn!(?err, "history transcript read task panicked");
                    (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
                }
            };
        };
        let owned = id.clone();
        let result =
            tokio::task::spawn_blocking(move || transcript::read_for_session(&cwd, &owned)).await;
        return match result {
            Ok(Ok(t)) => Json(without_launch_preambles(&db, &id, t).await).into_response(),
            Ok(Err(err)) => {
                tracing::warn!(?err, "historical transcript read failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
            }
            Err(err) => {
                tracing::warn!(?err, "historical transcript read task panicked");
                (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
            }
        };
    };
    // `transcript_path` is only ever set by a Claude `SessionStart` hook, and
    // codex/opencode/pi fire no hooks at all — so for a managed non-claude
    // session both the authoritative path and the cwd-based
    // `~/.claude/projects` fallback below are guaranteed empty, every time.
    // Say so structurally instead of returning silence that reads as "this
    // session has nothing to show": point the caller at get_conversation,
    // which is provider-aware (and even replays the codex rollout for a
    // restarted daemon).
    if !session_adapter(&state).writes_claude_transcript() {
        return Json(transcript::Transcript {
            unsupported: true,
            note: Some(format!(
                "get_transcript is Claude-only — {} sessions never write a ~/.claude/projects JSONL transcript. Use get_conversation (sessions.conversation) instead.",
                state.provider
            )),
            ..Default::default()
        })
        .into_response();
    }
    // Authoritative path captured from the hook — read the exact file. Falls
    // through to cwd-based resolution only if it isn't known yet or is missing.
    // Reading/parsing the JSONL is blocking file I/O; run it off the async
    // runtime so a large transcript doesn't stall a worker + its SSE streams.
    let cwd = state.cwd.clone();
    let tp = state.transcript_path.clone();
    let (owned, history) = (id.clone(), db.clone());
    let result = tokio::task::spawn_blocking(move || {
        let (db, id) = (history, owned);
        // Authoritative path captured from the hook — read the exact file. Falls
        // through to cwd-based resolution only if it isn't known or is missing.
        if let Some(tp) = tp.as_deref() {
            if std::path::Path::new(tp).exists() {
                return transcript::read_at(tp);
            }
        }
        // The provider deleted it: read the daemon's copy before guessing by cwd.
        if let Some((path, _)) = crate::store::history::readable_transcript(&db, &id) {
            return transcript::read_at(&path.to_string_lossy());
        }
        match cwd {
            Some(cwd) => transcript::read_for_session(&cwd, &id),
            None => Ok(transcript::Transcript::default()),
        }
    })
    .await;
    match result {
        Ok(Ok(t)) => Json(without_launch_preambles(&db, &id, t).await).into_response(),
        Ok(Err(err)) => {
            tracing::warn!(?err, "transcript read failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
        }
        Err(err) => {
            tracing::warn!(?err, "transcript read task panicked");
            (StatusCode::INTERNAL_SERVER_ERROR, "transcript read failed").into_response()
        }
    }
}

/// A Claude transcript's user messages without the launch preamble an
/// older stream session prepended to them (`session::launch_preamble`): the
/// recorded prefixes, else the guarded header for this session id. Both the
/// parsed `content` and the raw row's copy lose it.
async fn without_launch_preambles(
    db: &Db,
    id: &str,
    mut transcript: transcript::Transcript,
) -> transcript::Transcript {
    let (db, owned) = (db.clone(), id.to_owned());
    let known = tokio::task::spawn_blocking(move || db.launch_preambles(&owned))
        .await
        .unwrap_or_default();
    for message in transcript
        .messages
        .iter_mut()
        .filter(|message| message.role == "user")
    {
        known.strip_content(id, &mut message.content);
        if let Some(content) = message
            .raw
            .get_mut("message")
            .and_then(|m| m.get_mut("content"))
        {
            known.strip_content(id, content);
        }
    }
    transcript
}

/// A session's permanent history row, read off the async runtime.
pub(super) async fn history_session(
    db: &Db,
    id: &str,
) -> Option<crate::store::history::HistoryRow> {
    if !valid_session_id(id) {
        return None;
    }
    let (db, id) = (db.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || db.history_row(&id))
        .await
        .ok()?
        .ok()?
}

#[derive(Debug, Deserialize)]
pub(super) struct HistoryParams {
    /// Opaque cursor from a previous page's `next`.
    pub(super) before: Option<String>,
    /// Page size; default 50, capped at 200.
    pub(super) limit: Option<usize>,
    /// Case-insensitive text matched against id, cwd, name, title and first
    /// prompt.
    pub(super) q: Option<String>,
    /// Only sessions whose cwd is exactly this.
    pub(super) cwd: Option<String>,
}

/// `GET /history`: every session ever recorded, newest first, from SQLite.
/// `{sessions: [row…], next?}`. Rows carry no liveness (`mode` is always
/// `"stopped"`); callers overlay live state.
pub(super) async fn get_history(
    State(db): State<Db>,
    Query(p): Query<HistoryParams>,
) -> impl IntoResponse {
    let query = crate::store::history::HistoryQuery {
        before: p.before,
        limit: p.limit,
        q: p.q,
        cwd: p.cwd,
    };
    match tokio::task::spawn_blocking(move || db.history_page(&query)).await {
        Ok(Ok(page)) => Json(page).into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
        Err(err) => {
            tracing::warn!(?err, "history read task panicked");
            (StatusCode::INTERNAL_SERVER_ERROR, "history read failed").into_response()
        }
    }
}

/// Remove the turn checkpoints of a session that is about to be deleted.
async fn forget_checkpoints(store: &SessionStore, db: &Db, id: &str, cwd: Option<String>) {
    let (db, owned) = (db.clone(), id.to_owned());
    let found = tokio::task::spawn_blocking(move || {
        let stored = || db.history_row(&owned).ok().flatten().map(|row| row.cwd);
        let cwd = cwd.or_else(stored).filter(|cwd| !cwd.is_empty())?;
        // Where other sessions ran: its repository may be one of theirs when
        // its own folder is gone.
        let rows = db.history_rows(None, 200).map(|(rows, _)| rows);
        let others = rows.unwrap_or_default().into_iter();
        Some((cwd, others.map(|row| row.cwd.into()).collect()))
    });
    if let Ok(Some((cwd, others))) = found.await {
        let checkpoints = store.checkpoints();
        checkpoints
            .forget(store, std::path::Path::new(&cwd), id, others)
            .await;
    }
}

/// A session that was started again while it was being deleted.
#[derive(Debug, thiserror::Error)]
#[error("the session was started again")]
struct StartedAgain;

/// `POST /sessions/:id/forget`: delete a stopped session from History for good:
/// its in-memory row and conversation, its saved chat, its SQLite row and
/// everything stored under its id, its transcript copy, its usage cache and
/// which ACP session it ran on. The provider's own transcript is never touched,
/// and which Codex thread it ran on stays: without it that rollout would be
/// offered as a conversation from outside. 409 for a live session, 404 when
/// nothing is known about the id. `chat_left` in the reply says why the text of
/// the saved chat is still on disk; it goes at the first start that can.
pub(super) async fn forget_session(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let live = || {
        let why = "session is live; stop it before deleting it from history";
        (StatusCode::CONFLICT, why).into_response()
    };
    let state = store.get(&id);
    if state
        .as_ref()
        .is_some_and(|s| s.mode != SessionMode::Stopped)
    {
        return live();
    }
    let (live_cwd, live_transcript) = state
        .map(|state| (state.cwd, state.transcript_path))
        .unwrap_or_default();
    // Its turn checkpoints, while something still says which folder they are in.
    forget_checkpoints(&store, &db, &id, live_cwd).await;
    let resident = match store.forget_stopped(&id) {
        crate::session::store::Forget::Removed => true,
        crate::session::store::Forget::NotResident => false,
        crate::session::store::Forget::Live => return live(),
    };
    store.checkpoints().close(&id);
    // Now, as the id can be started again while the rest is deleted: that is a
    // new chat.
    let had_chat = conv.has_saved(&id);
    let chat = conv.delete_chat(&id);
    // A stopped ACP agent's conversation is still in memory.
    conv.forget(&id);
    let owned = id.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        // The files first: with one of them still there the session stays
        // in History, where the delete can be tried again.
        let known = db.history_row(&owned)?;
        let copied = known.as_ref().and_then(|row| row.copy.as_ref());
        let stored = known.as_ref().and_then(|row| row.transcript_path.as_ref());
        for path in [
            live_transcript.as_ref(),
            stored,
            copied.map(|copy| &copy.original),
        ]
        .into_iter()
        .flatten()
        {
            crate::session::usage::forget_usage(path).context("its usage cache")?;
        }
        if let Some(dir) = crate::session::handoff::handoffs_dir() {
            crate::session::handoff::forget(&dir, &owned).context("its handoff briefs")?;
        }
        crate::providers::acp::Sidecar::forget(&owned).context("its agent's session")?;
        let remove = |row: &crate::store::history::HistoryRow| {
            let copy = row.copy.as_ref();
            copy.map_or(Ok(false), |copy| {
                crate::store::history::remove_copy(&db, copy)
            })
            .context("the copy of its transcript")
        };
        let mut removed = known.as_ref().map_or(Ok(false), remove)?;
        // From here to the row's end a crash is finished by the next start.
        db.begin_delete(&owned).context("its row")?;
        let chat = if store.get(&owned).is_some() {
            // Started again while its files were deleted: the chat is its own.
            Err(anyhow::Error::new(StartedAgain))
        } else {
            chat.finish().context("its saved chat")
        };
        let chat = match chat {
            Ok(chat) => chat,
            Err(err) => {
                if let Err(err) = db.call_off_delete(&owned) {
                    tracing::warn!(?err, session = %owned, "a refused delete is still noted");
                }
                return Err(err);
            }
        };
        // Notes the session, for a chat that is still there.
        let row = db.forget_history(&owned)?;
        let chat_left = match chat {
            Deleted::Gone => {
                if let Err(err) = db.clear_deleted_sessions(std::slice::from_ref(&owned)) {
                    tracing::warn!(?err, session = %owned, "a finished delete is still noted");
                }
                None
            }
            // Of any other provider there is none to be left.
            Deleted::Later(why) => {
                let saves = |row: &crate::store::history::HistoryRow| {
                    let provider = Provider::from(row.provider());
                    crate::providers::adapter::managed_adapter(&provider)
                        .is_some_and(|adapter| adapter.saves_chats())
                };
                row.as_ref().is_none_or(saves).then_some(why)
            }
        };
        let Some(row) = row else {
            return Ok((had_chat, removed, chat_left));
        };
        // One made in between.
        removed |= remove(&row)?;
        Ok((true, removed, chat_left))
    })
    .await;
    match result {
        Ok(Ok((had_row, copy_removed, chat_left))) if had_row || resident => {
            conv.forget_reactions(&id);
            let mut reply = json!({
                "ok": true,
                "session_id": id,
                "transcript_copy_removed": copy_removed,
            });
            if let Some(why) = chat_left {
                reply["chat_left"] = json!(why);
            }
            Json(reply).into_response()
        }
        Ok(Ok(_)) => (StatusCode::NOT_FOUND, "session not found").into_response(),
        Ok(Err(err)) if err.is::<StartedAgain>() => live(),
        Ok(Err(err)) => {
            tracing::warn!(?err, session = %id, "deleting session history failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("history delete failed: {err:#}"),
            )
                .into_response()
        }
        Err(err) => {
            tracing::warn!(?err, "history delete task panicked");
            (StatusCode::INTERNAL_SERVER_ERROR, "history delete failed").into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ConversationQuery {
    /// Versioned, fixed-budget internal status-summary projection.
    pub(super) summary_source: Option<u8>,
    /// Return only items *after* this sequence number (1-based). Lets a client
    /// poll cheap incremental deltas — e.g. a supervisor digesting just the new
    /// turns since it last looked, instead of the whole transcript every time.
    pub(super) since: Option<u64>,
    /// Return only the newest `limit` items (after `since`). The response's
    /// `window_first_seq` is the first returned item's sequence; a client sees
    /// older retained items while it exceeds `first_seq`, and pages back by
    /// asking again with `before` set to it (or, on a daemon without `before`,
    /// with a larger limit).
    pub(super) limit: Option<usize>,
    /// Page back: return only items older than this sequence (the
    /// `window_first_seq` the client holds), newest `limit` of them. The reply
    /// echoes it as `before`, which is how a client tells this daemon from an
    /// older one that ignored the parameter and answered with the newest page.
    pub(super) before: Option<u64>,
    /// Clip each tool result and command output to this many characters. A
    /// client that shows a few thousand characters of a result (a phone) asks
    /// for exactly that, instead of downloading whole file reads and command
    /// logs it then throws away. Absent or 0 sends them whole.
    pub(super) result_chars: Option<usize>,
    /// Clip every string inside each tool call's input to this many
    /// characters (a Write's content, an Edit's strings), keeping its shape
    /// and short fields such as paths. A reader that only wants what a tool
    /// touched (the Lookout's summaries) asks for this instead of whole file
    /// bodies. Absent or 0 sends inputs whole.
    pub(super) input_chars: Option<usize>,
    /// Which end of a clipped tool result or command output is kept, and
    /// that the reply says what was cut. `end` keeps the last `result_chars`
    /// characters (where a long command's outcome is); `start` the first,
    /// as without it. Either way the reply then carries `clipped`: one entry
    /// per cut item, by its position in `items`: `{index, result_chars}`
    /// with the result's whole length in characters, or `{index,
    /// input_strings}` with how many of a tool input's strings were cut
    /// (always at their start). Absent: clip as before, and say nothing.
    pub(super) clip: Option<Clip>,
    /// The `version` of the `reactions` the reader holds. The reply carries
    /// `reactions: {version, items: [{message_id, by, emoji}]}` when the
    /// session's are others; without the parameter, whenever it has any.
    pub(super) reactions: Option<String>,
    /// The uuid of one sent message (see `uuid` on the message route): the
    /// reply says as `message_recorded` whether the provider's own
    /// transcript holds it; see [`message_recorded`].
    pub(super) message: Option<String>,
}

/// `since`: see [`get_subagent_conversation`].
#[derive(Debug, Deserialize)]
pub(super) struct SubagentQuery {
    since: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Clip {
    Start,
    End,
}

/// Clip every string in `value` to at most `chars` characters, in place.
/// Returns how many strings were cut.
fn clip_strings(value: &mut serde_json::Value, chars: usize) -> usize {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            let before = text.len();
            clip_chars(text, chars);
            usize::from(text.len() != before)
        }
        Value::Array(items) => items.iter_mut().map(|v| clip_strings(v, chars)).sum(),
        Value::Object(map) => map.values_mut().map(|v| clip_strings(v, chars)).sum(),
        _ => 0,
    }
}

/// Keep at most the last `chars` characters of `text`, on a character
/// boundary.
fn clip_chars_end(text: &mut String, chars: usize) {
    if chars == 0 {
        text.clear();
    } else if let Some((at, _)) = text.char_indices().rev().nth(chars - 1) {
        text.drain(..at);
    }
}

/// Cut a result to `chars` characters from the end `clip` keeps. Returns its
/// whole length in characters when it was cut.
fn clip_result(text: &mut String, chars: usize, clip: Option<Clip>) -> Option<usize> {
    let before = text.len();
    let total = clip.map(|_| text.chars().count());
    match clip {
        Some(Clip::End) => clip_chars_end(text, chars),
        Some(Clip::Start) | None => clip_chars(text, chars),
    }
    total.filter(|_| text.len() != before)
}

/// Cut `text` to at most `chars` characters, on a character boundary.
pub(super) fn clip_chars(text: &mut String, chars: usize) {
    if let Some((at, _)) = text.char_indices().nth(chars) {
        text.truncate(at);
    }
}

/// A session's conversation for a read: the engine's own (the live log, and
/// the saved chat behind it or without it), or a finished transcript's replay.
pub(super) enum Retained {
    Live(ConversationStore),
    Replayed(ReplayedLog),
    /// Its chat may well be saved in a file that cannot be opened now: why.
    Withheld(String),
}

impl Retained {
    /// Every item there is of it here (of a replay: that it holds). An error
    /// is a saved chat that cannot be read.
    pub(super) async fn snapshot(&self, id: &str) -> anyhow::Result<Option<Vec<ConversationItem>>> {
        Ok(match self {
            Self::Live(conv) => whole_chat(conv, id).await?.map(|chat| chat.items),
            Self::Replayed(log) => Some(log.snapshot(id).1),
            Self::Withheld(why) => anyhow::bail!("{why}"),
        })
    }

    /// Off the async workers when it has to be read from a file. An error is
    /// a saved chat that cannot be read.
    pub(super) async fn snapshot_window(
        &self,
        id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> anyhow::Result<Option<crate::session::conversation::ConversationWindow>> {
        Ok(match self {
            Self::Live(conv) => {
                use crate::session::conversation::Memory;
                if let Memory::Whole(window) = conv.window_in_memory(id, since, before, limit) {
                    return Ok(Some(window));
                }
                let (conv, id) = (conv.clone(), id.to_owned());
                tokio::task::spawn_blocking(move || conv.read_window(&id, since, before, limit))
                    .await??
            }
            Self::Replayed(log) if log.reads_file() => {
                let (log, id) = (log.clone(), id.to_owned());
                tokio::task::spawn_blocking(move || log.snapshot_window(&id, since, before, limit))
                    .await
                    .ok()
            }
            Self::Replayed(log) => Some(log.snapshot_window(id, since, before, limit)),
            Self::Withheld(why) => anyhow::bail!("{why}"),
        })
    }

    /// The file a replay was read from, as it was just before the read.
    pub(super) fn replayed_from(&self) -> Option<&crate::session::conversation::ReplayKeyOf> {
        match self {
            Self::Live(_) | Self::Withheld(_) => None,
            Self::Replayed(log) => log.source(),
        }
    }

    /// The conversation's earlier part exists but was not read: this is a
    /// view of its end (a long Codex rollout's tail).
    pub(super) fn omits_older(&self) -> bool {
        matches!(self, Self::Replayed(log) if log.omits_older())
    }

    /// Some of the conversation's beginning is known to be missing from
    /// [`Self::snapshot`].
    pub(super) fn truncated(&self, id: &str) -> bool {
        match self {
            Self::Live(conv) => conv.history_truncated(id),
            Self::Replayed(log) => log.snapshot_truncated(),
            Self::Withheld(_) => false,
        }
    }

    pub(super) async fn summary_source(
        &self,
        id: &str,
    ) -> anyhow::Result<crate::session::summary_source::SummarySource> {
        match self {
            Self::Live(conv) if !conv.has_conversation(id) && conv.has_saved(id) => {
                let (saved, owned) = (conv.clone(), id.to_owned());
                tokio::task::spawn_blocking(move || saved.summary_source(&owned)).await?
            }
            Self::Live(conv) => conv.summary_source(id),
            Self::Replayed(log) => Ok(log.summary_source(id)),
            Self::Withheld(why) => anyhow::bail!("{why}"),
        }
    }
}

/// [`ConversationStore::whole_chat`], off the async workers when it has to be
/// read from the store.
pub(super) async fn whole_chat(
    conv: &ConversationStore,
    id: &str,
) -> anyhow::Result<Option<crate::session::conversation::WholeChat>> {
    if !conv.has_saved(id) {
        return conv.whole_chat(id);
    }
    let (conv, id) = (conv.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || conv.whole_chat(&id)).await?
}

/// The reply for a chat that is there and cannot be read: never that of an
/// empty one.
pub(super) fn unreadable(err: &anyhow::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response()
}

/// Why nothing is shown of stopped session `id`, when its chat may well be
/// saved in a file that cannot be opened now.
fn withheld(store: &SessionStore, conv: &ConversationStore, db: &Db, id: &str) -> Option<String> {
    let why = conv.chats_unavailable()?;
    let provider = match store.get(id) {
        Some(state) if state.mode != SessionMode::Stopped => return None,
        Some(state) => state.provider,
        None => Provider::from(db.history_row(id).ok()??.provider()),
    };
    crate::providers::adapter::managed_adapter(&provider)
        .is_some_and(|adapter| adapter.saves_chats())
        .then(|| format!("this chat cannot be read now: {why}"))
}

/// `id`'s whole conversation, for a reader that must not work from a view's
/// tail (a handoff brief is built from everything that happened). Where
/// [`retained_conversation`] would serve only the end of a long Codex
/// rollout, the rollout is read whole instead; still read-only, never stored.
pub(super) async fn whole_conversation(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    id: &str,
) -> Retained {
    let retained = retained_conversation(store, conv, db, id).await;
    if !retained.omits_older() {
        return retained;
    }
    let owned = id.to_owned();
    let whole = tokio::task::spawn_blocking(move || {
        let path = crate::providers::codex_rollout::thread_for(&owned)
            .and_then(|tid| crate::providers::codex_rollout::rollout_for_thread(&tid))?;
        Some(crate::providers::codex_rollout::replay_conversation(&path))
    })
    .await
    .ok()
    .flatten()
    .filter(|items| !items.is_empty());
    match whole {
        Some(items) => Retained::Replayed(
            ReplayedLog::new(
                std::sync::Arc::new(items),
                launch_preambles(conv, db, id).await,
            )
            .with_decisions(&decisions(db, id).await),
        ),
        // The rollout went away between the two reads: the tail is what is left.
        None => retained,
    }
}

/// `id`'s conversation: the one answer every reader in the engine works from.
/// A live log or a saved chat is it. Without either (a provider whose chats
/// are not saved yet, a session from before they were) it is replayed from
/// what the provider keeps. A Codex rollout read whole is pushed into `conv` (its tailer never
/// refills it); the tail of a long one is served read-only, so a resume or a
/// fork never inherits a cut log.
/// A stopped Claude session's live log is released once its transcript has
/// drained (and a restarted daemon never had one), so its last content is
/// served from the transcript instead, read-only: storing it would only be
/// dropped again by the tailer, and a resume seeds its own copy. That replay
/// is shared with its cache ([`ReplayedLog`]), never copied into a store.
pub(super) async fn retained_conversation(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    id: &str,
) -> Retained {
    if conv.has_conversation(id) || conv.has_saved(id) {
        return Retained::Live(conv.clone());
    }
    // Only the path that leaves the live log: a replay or a history lookup.
    let started = std::time::Instant::now();
    let mut retained = replayed_conversation(store, conv, db, id).await;
    if let (Retained::Live(_), Some(why)) = (&retained, withheld(store, conv, db, id)) {
        retained = Retained::Withheld(why);
    }
    tracing::debug!(
        session = %id,
        replayed = matches!(retained, Retained::Replayed(_)),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "retained conversation"
    );
    retained
}

async fn replayed_conversation(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    id: &str,
) -> Retained {
    // Every replay below is a provider transcript, whose user messages may
    // carry the launch preamble a driver prepended: take it back off with
    // what the engine recorded for this session (`session::launch_preamble`).
    let preambles = launch_preambles(conv, db, id).await;
    let decided = decisions(db, id).await;
    // A row with a Claude transcript recorded is no Codex thread: skip the
    // sidecar probe for it. Anything less certain is still looked up.
    let claude = store.get(id).is_some_and(|state| {
        state.transcript_path.is_some() && session_adapter(&state).writes_claude_transcript()
    });
    if !claude && !conv.has_conversation(id) {
        // Sidecar, rollout lookup and rollout read are all blocking fs.
        let owned = id.to_owned();
        let read = tokio::task::spawn_blocking(move || {
            let path = crate::providers::codex_rollout::thread_for(&owned)
                .and_then(|tid| crate::providers::codex_rollout::rollout_for_thread(&tid))?;
            Some(codex_view(&path))
        })
        .await
        .ok()
        .flatten();
        match read {
            // A short rollout was read whole: it IS the session's log, kept
            // (its tailer never refills it) for the resume and fork to come.
            Some(CodexView::Whole(items)) if !items.is_empty() => {
                if conv.launch_preambles(id).is_none() {
                    conv.set_launch_preambles(id, preambles.clone());
                }
                conv.set_decisions(id, decided.clone());
                conv.push(id, items);
            }
            // Only the end of a long one: served, never stored. A resume
            // finds no log and seeds the whole rollout; a fork replays it.
            Some(CodexView::Tail(items, source)) if !items.is_empty() => {
                return Retained::Replayed(
                    ReplayedLog::new(items, preambles)
                        .with_decisions(&decided)
                        .tail_of_longer()
                        .from_source(source),
                );
            }
            _ => {}
        }
    }
    if !conv.has_conversation(id) {
        // The recorded path, else the one the provider's layout gives for
        // this id. A session cut off by a reboot or crash never stopped
        // cleanly, so a stream session (no hooks) may have no path recorded
        // and no history copy: discovery is all that finds its transcript.
        if let Some(state) = store.get(id).filter(|s| {
            session_adapter(s).writes_claude_transcript() && s.mode == SessionMode::Stopped
        }) {
            let adapter = session_adapter(&state);
            if let Some(path) = adapter.source_transcript(&state).await {
                let source = stamp_of(&path).await;
                let replay = adapter.replay_transcript_shared(&path).await;
                if !replay.is_empty() {
                    return Retained::Replayed(
                        ReplayedLog::new(replay, preambles)
                            .with_decisions(&decided)
                            .from_source(source),
                    );
                }
            }
        }
    }
    if !conv.has_conversation(id) && store.get(id).is_none_or(|s| s.mode == SessionMode::Stopped) {
        // History: an evicted session, or one whose provider transcript is
        // gone, reads from its original when present and otherwise its copy.
        let (db, owned) = (db.clone(), id.to_owned());
        let found = tokio::task::spawn_blocking(move || {
            crate::store::history::readable_transcript(&db, &owned)
                .map(|(path, row)| (Some(path), row))
                .or_else(|| db.history_row(&owned).ok().flatten().map(|row| (None, row)))
        })
        .await
        .ok()
        .flatten();
        if let Some((path, row)) = found {
            let adapter = crate::providers::adapter::adapter_for(
                &Provider::from(row.provider()),
                &Transport::from(row.transport()),
            );
            // No path recorded and no copy (it never stopped cleanly): find
            // the provider's file for this id and folder.
            let path = match path {
                Some(path) => Some(path),
                None => {
                    let mut probe = crate::session::SessionState::new(
                        row.id.clone(),
                        (!row.cwd.is_empty()).then(|| row.cwd.clone()),
                    );
                    probe.provider = Provider::from(row.provider());
                    probe.transport = Transport::from(row.transport());
                    probe.mode = SessionMode::Stopped;
                    adapter.source_transcript(&probe).await
                }
            };
            let Some(path) = path else {
                return Retained::Live(conv.clone());
            };
            let source = stamp_of(&path).await;
            let replay = adapter.replay_transcript_shared(&path).await;
            if !replay.is_empty() {
                return Retained::Replayed(
                    ReplayedLog::new(replay, preambles)
                        .with_decisions(&decided)
                        .from_source(source),
                );
            }
        }
    }
    Retained::Live(conv.clone())
}

/// Whether `id` is a stopped Claude session that never wrote a transcript,
/// as this engine can vouch (see [`crate::session::evidence`]), so there is
/// nothing to `--resume`. Looked up anew for each read. An empty read alone
/// never says this: a transcript that is only not found (another config dir,
/// a session this engine did not spawn) answers `false`.
pub(super) async fn never_written(store: &SessionStore, id: &str) -> bool {
    store.settle_stopped(id).await;
    store.get(id).is_some_and(|state| state.is_empty_stopped())
}

/// Whether the provider's own transcript holds the message sent with `uuid`:
/// what its CLI took, whatever this engine's log echoed. `false` only of a
/// stopped session, whose CLI has exited: a running one may yet write it.
/// `None` when it cannot be said: that, or the session's driver stamps no
/// uuids, its transcript is not where the provider keeps it or cannot be
/// read whole, or it names the uuid some other way.
async fn message_recorded(store: &SessionStore, id: &str, uuid: &str) -> Option<bool> {
    let state = store
        .get(id)
        .filter(|state| session_adapter(state).stamps_message_uuids())?;
    let path = session_adapter(&state).source_transcript(&state).await?;
    let uuid = uuid.to_owned();
    let recorded = tokio::task::spawn_blocking(move || recorded_in(&path, &uuid))
        .await
        .ok()??;
    // As the session was before the file was read.
    (recorded || state.mode == SessionMode::Stopped).then_some(recorded)
}

/// [`message_recorded`], for the transcript at `path` (blocking fs).
fn recorded_in(path: &std::path::Path, uuid: &str) -> Option<bool> {
    use std::io::BufRead;
    let mut transcript = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let (mut line, mut any, mut named) = (String::new(), false, false);
    while transcript.read_line(&mut line).ok()? > 0 {
        any = true;
        if line.contains(uuid) {
            let row = serde_json::from_str::<serde_json::Value>(&line).unwrap_or_default();
            if row["type"] == "user" && row["uuid"] == uuid {
                return Some(true);
            }
            named = true;
        }
        line.clear();
    }
    (any && !named).then_some(false)
}

/// A stopped Codex session's rollout as its view reads it. A tail carries
/// the rollout's (path, length, mtime) from before it was read.
enum CodexView {
    Whole(Vec<ConversationItem>),
    Tail(
        std::sync::Arc<Vec<ConversationItem>>,
        Option<crate::session::conversation::ReplayKeyOf>,
    ),
}

/// The (path, length, mtime) of a file about to be replayed (blocking fs,
/// off the runtime).
async fn stamp_of(path: &std::path::Path) -> Option<crate::session::conversation::ReplayKeyOf> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || crate::session::conversation::replay_stamp(&path))
        .await
        .ok()
        .flatten()
}

/// Read `path` for a view (blocking). A tail is kept in the replay cache
/// under the file's (path, len, mtime), as a stopped Claude transcript's is:
/// every poll of the view would otherwise read and parse it again.
fn codex_view(path: &std::path::Path) -> CodexView {
    use crate::session::conversation::{cached_replay, remember_replay};
    let key = crate::session::conversation::replay_stamp(path);
    if let Some(items) = key.as_ref().and_then(cached_replay) {
        return CodexView::Tail(items.items, key);
    }
    let recent = crate::providers::codex_rollout::replay_recent(path);
    if recent.whole {
        return CodexView::Whole(recent.items);
    }
    let items = std::sync::Arc::new(recent.items);
    if let Some(key) = key.clone() {
        remember_replay(key, recent.bytes, items.clone().into());
    }
    CodexView::Tail(items, key)
}

/// The launch preambles known for `id`: the live registry's, else the
/// store's (a stopped session's, or any after a daemon restart).
pub(super) async fn launch_preambles(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
) -> crate::session::launch_preamble::Preambles {
    if let Some(known) = conv.launch_preambles(id) {
        return known;
    }
    let (db, owned) = (db.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || db.launch_preambles(&owned))
        .await
        .unwrap_or_default()
}

/// What the store recorded as decided in `id` (see
/// [`crate::session::conversation::Decision`]).
async fn decisions(db: &Db, id: &str) -> Vec<crate::session::conversation::Decision> {
    let (db, owned) = (db.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || db.decisions(&owned))
        .await
        .unwrap_or_default()
}

/// Keep `id`'s reactions on their messages as `source` names those.
pub(super) async fn settle_reactions(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    source: &Retained,
) {
    if conv.reactions(id).is_empty() {
        return;
    }
    let items = match source {
        // A saved chat's messages keep the ids they were given. What a live
        // log let go of was settled while it held it.
        Retained::Live(conv) => conv.snapshot(id).map(|(_, items)| items),
        Retained::Replayed(log) => Some(log.snapshot(id).1),
        Retained::Withheld(_) => None,
    };
    let Some(items) = items else { return };
    let moved = conv.settle_reactions(id, &items);
    if moved.is_empty() {
        return;
    }
    let (db, id) = (db.clone(), id.to_owned());
    let kept = tokio::task::spawn_blocking(move || {
        moved.iter().try_for_each(|(was, reaction)| {
            db.remove_reaction(&id, was, reaction.by)?;
            db.set_reaction(&id, reaction)
        })
    });
    if !matches!(kept.await, Ok(Ok(()))) {
        tracing::warn!("keeping a reaction under its message's new id failed");
    }
}

/// Parsed conversation snapshot for one session: item history + the sequence
/// number of the last item, so a client can join the delta stream without gaps.
/// With `?since=N`, only items after sequence N are returned (the `seq` field is
/// still the latest, so the client advances its cursor to it).
pub(super) async fn get_conversation(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Query(q): Query<ConversationQuery>,
) -> impl IntoResponse {
    // The disk-fallback below joins `id` into the codex-threads root
    // (codex_rollout::thread_for → threads_dir()/{id}.json, then read_to_string),
    // so a traversal-shaped id (`../../../../etc`) escapes that root and reaches
    // the filesystem. Gate it up front, exactly as the id-bearing, fs-touching
    // siblings get_transcript and post_handoff do — an empty snapshot is not a
    // license to skip the check the twin routes enforce.
    if !valid_session_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    // What decides the file a replay reads, taken before it is chosen: the
    // name of a replayed reply (`idle_epoch`) must not claim a row that
    // changed while the read was being served.
    let facts = crate::session::conversation::RowFacts::of(&store, &id);
    let recorded = match q.message.as_deref().filter(|uuid| !uuid.is_empty()) {
        Some(uuid) => message_recorded(&store, &id, uuid).await,
        None => None,
    };
    // Replay before either projection, without first cloning the full log.
    let source = retained_conversation(&store, &conv, &db, &id).await;
    let source = &source;
    // A page or a first read: a log rebuilt from the provider's transcript
    // may name a message otherwise than the log it was reacted to in.
    if q.since.is_none() {
        settle_reactions(&conv, &db, &id, source).await;
    }
    if let Some(version) = q.summary_source {
        if version != 1 {
            return (StatusCode::BAD_REQUEST, "unsupported summary projection").into_response();
        }
        return match source.summary_source(&id).await {
            Ok(summary) => Json(summary).into_response(),
            Err(err) => unreadable(&err),
        };
    }
    let limit = q.limit.filter(|limit| *limit > 0);
    let window = match source.snapshot_window(&id, q.since, q.before, limit).await {
        Ok(window) => window,
        Err(err) => return unreadable(&err),
    };
    let Some(mut window) = window else {
        // Nothing replayed, so nothing named: a reader cannot be told that a
        // file which was not there still is not, and reads again after ready.
        let mut reply =
            json!({ "session_id": id, "seq": 0, "first_seq": 0, "items": [], "item_ids": [] });
        if q.clip.is_some() {
            // Nothing to cut, said as plainly as for a full window: a reply
            // without the list reads as an engine that ignored `clip`.
            reply["clipped"] = json!([]);
        }
        // Said only when known: a client reads its absence (an older
        // engine, a transcript merely not found) as "may have one".
        if q.since.is_none() && never_written(&store, &id).await {
            reply["never_written"] = json!(true);
        }
        if let Some(recorded) = recorded {
            reply["message_recorded"] = json!(recorded);
        }
        return Json(reply).into_response();
    };
    // What was cut, for a caller that asked to be told (`clip`).
    let mut clipped = Vec::new();
    // Only the returned copy is cut; the log keeps every input whole.
    if let Some(chars) = q.input_chars.filter(|chars| *chars > 0) {
        for (index, item) in window.items.iter_mut().enumerate() {
            if let ConversationItem::ToolUse { input, .. } = item {
                let cut = clip_strings(input, chars);
                if cut > 0 {
                    clipped.push(json!({ "index": index, "input_strings": cut }));
                }
            }
        }
    }
    // Only the returned copy is cut; the log keeps every result whole.
    if let Some(chars) = q.result_chars.filter(|chars| *chars > 0) {
        for (index, item) in window.items.iter_mut().enumerate() {
            let total = match item {
                ConversationItem::ToolResult { content, .. } => clip_result(content, chars, q.clip),
                ConversationItem::CommandOutput { output, .. } => {
                    clip_result(output, chars, q.clip)
                }
                _ => None,
            };
            if let Some(total) = total {
                clipped.push(json!({ "index": index, "result_chars": total }));
            }
        }
    }
    // `first_seq` rides along so a client can place the window without
    // reconstructing it from the item count — which coalescing makes wrong.
    let mut reply = json!({
        "session_id": id,
        "seq": window.seq,
        "first_seq": window.first_seq,
        "window_first_seq": window.window_first_seq,
        "items": window.items,
        // Each item's identity, by position: the sequence it was first
        // pushed at, which a fragment folded into it later never moves. A
        // reader keys per-item state on (`epoch`, id), never on `seq` less
        // the item count, which coalescing makes wrong.
        "item_ids": window.item_ids,
    });
    // A live log's sequence space, so a reader can tell a `ready` naming the
    // same `seq` in the same epoch from one after the log was rebuilt.
    if let Some(epoch) = window.epoch {
        reply["epoch"] = json!(epoch);
    } else if let Some(idle) = window.idle_epoch {
        // A saved chat with no live log, named by its revision.
        if !conv.has_conversation(&id) {
            reply["idle_epoch"] = json!(idle);
        }
    } else if let Some(replayed) = source.replayed_from() {
        // Read with no live log (a stopped session's replay): what it served,
        // named by the row facts and the file's (path, length, mtime), so a
        // `ready` naming the same says a read now would serve the same.
        // Absent if a log began while this read was being served (a ready
        // then reports that log instead).
        let idle = conv.note_replayed(&id, &facts, replayed);
        if !conv.has_conversation(&id) {
            reply["idle_epoch"] = json!(idle);
        }
    }
    if let Some(before) = q.before {
        reply["before"] = json!(before);
    }
    // Reactions are not items: they change on messages of any age. The whole
    // list comes with every read, unless the reader names the one it holds.
    let reactions = conv.reactions(&id);
    if reactions.version != q.reactions.as_deref().unwrap_or_default() {
        reply["reactions"] = json!(reactions);
    }
    if source.omits_older() {
        // This is the end of a longer transcript. Its sequences run from 1
        // like any replay's, so `first_seq` cannot say that earlier history
        // exists, and no page reaches it from this read.
        reply["older_omitted"] = json!(true);
    }
    if q.clip.is_some() {
        // Present, even when empty, so the caller can tell this engine
        // understood `clip` from an older one that ignored it.
        clipped.sort_by_key(|entry| entry["index"].as_u64());
        reply["clipped"] = json!(clipped);
    }
    if let Some(recorded) = recorded {
        reply["message_recorded"] = json!(recorded);
    }
    Json(reply).into_response()
}

/// Parsed conversation for one provider-owned child agent. Codex children use
/// rollout files; Claude children use the owning parent transcript's subagents
/// directory. This read path is intentionally scoped
/// through the parent session's current subagent list: a caller may only ask for
/// a child id the daemon already exposed on that parent snapshot.
/// With `?since=N` a reader that holds the items up to sequence N gets only
/// the ones after it, and the reply echoes `since`. It is left out, and the
/// reply whole, when N cannot be continued from: the transcript is shorter
/// than that now, or no longer holds the item after it.
pub(super) async fn get_subagent_conversation(
    State(store): State<SessionStore>,
    Path((id, agent_id)): Path<(String, String)>,
    Query(q): Query<SubagentQuery>,
) -> impl IntoResponse {
    if !valid_session_id(&id) || !valid_session_id(&agent_id) {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    }
    let Some(state) = store.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "session not found" })),
        )
            .into_response();
    };
    let adapter = session_adapter(&state);
    let Some(replay) = adapter.subagent_conversation(&state, &agent_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": "subagent conversation is unavailable for this provider"
            })),
        )
            .into_response();
    };
    if !state.subagents.iter().any(|sub| sub.id == agent_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "subagent not found for that session" })),
        )
            .into_response();
    }
    match replay.await {
        Ok(mut replay) => {
            // Every child replay numbers its items one by one, the last `seq`.
            let new = q
                .since
                .and_then(|since| replay.seq.checked_sub(since))
                .filter(|new| *new <= replay.items.len());
            if let Some(new) = new {
                replay.items.drain(..replay.items.len() - new);
            }
            let mut reply = json!({
                "session_id": id,
                "agent_id": agent_id,
                "seq": replay.seq,
                "items": replay.items,
            });
            if new.is_some() {
                reply["since"] = json!(q.since);
            }
            // Codex rollouts have no window, and their reply never carried one.
            if let Some(first_seq) = replay.first_seq {
                reply["first_seq"] = json!(first_seq);
            }
            Json(reply).into_response()
        }
        Err(error) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {

    use axum::http::StatusCode;

    use serde_json::{json, Value};

    use crate::session::conversation::ConversationItem;

    // for `oneshot`
    use crate::daemon::api::test_support::{get, post_json, request, test_state};

    #[tokio::test]
    async fn get_transcript_unknown_session_is_404() {
        let (status, body) = request(test_state(), get("/sessions/nope/transcript")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    #[tokio::test]
    async fn get_transcript_unknown_session_with_cwd_reads_disk_not_404() {
        // An untracked id + a cwd hint is the historical-transcript path: the
        // handler goes to the on-disk projects dir instead of 404ing. Nothing
        // exists there for this cwd, so it serves an empty transcript.
        let (status, body) = request(
            test_state(),
            get("/sessions/nope/transcript?cwd=/definitely/not/a/project"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["messages"], json!([]));
    }

    #[tokio::test]
    async fn get_transcript_traversal_id_with_cwd_is_rejected() {
        // valid_session_id must gate the disk-fallback path too.
        let (status, _) = request(
            test_state(),
            get("/sessions/..%2F..%2Fetc/transcript?cwd=/tmp"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn get_transcript_with_no_file_returns_empty_transcript() {
        // A live CLAUDE session with no transcript file recorded yet (e.g. the
        // SessionStart hook hasn't fired) → the reader falls through to a
        // default (empty, but SUPPORTED) Transcript rather than erroring.
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let (status, body) = request(state, get("/sessions/sess-1/transcript")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v.is_object(), "transcript is a JSON object");
        assert_eq!(v["messages"], json!([]));
        assert_eq!(v["unsupported"], false);
    }

    // G6: a codex (or opencode/pi) session never fires the SessionStart hook
    // that sets transcript_path, and its cwd would never hold a
    // ~/.claude/projects JSONL either — so the old behaviour silently served
    // an empty transcript indistinguishable from "this session genuinely has
    // nothing yet". A manager reading `messages: []` for both cases has no
    // way to tell "keep polling" from "wrong tool — use get_conversation".
    #[tokio::test]
    async fn get_transcript_for_a_managed_non_claude_session_reports_unsupported() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, body) = request(state, get("/sessions/sess-1/transcript")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["messages"], json!([]));
        assert_eq!(v["unsupported"], true);
        let note = v["note"].as_str().expect("note explains why");
        assert!(
            note.contains("get_conversation"),
            "note should point the caller at get_conversation, got: {note}"
        );
    }

    #[tokio::test]
    async fn get_conversation_with_dotdot_segment_id_is_400() {
        // Sibling of get_transcript_traversal_id_with_cwd_is_rejected /
        // post_handoff_with_dotdot_segment_id_is_400: an unknown-session
        // conversation read falls through to codex_rollout::thread_for(&id), which
        // joins the id into ~/.workspacer/codex-threads/{id}.json and reads it — so
        // a traversal id escapes that root. The guard must reject it before any
        // filesystem work, not serve a 200 "empty snapshot".
        let (status, _) = request(
            test_state(),
            get("/sessions/..%2F..%2F..%2F..%2Fetc/conversation"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn stopped_claude_session_serves_its_last_content_from_the_transcript() {
        let (_dir, path) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        let state = test_state();
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: "ended-1".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(path),
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            last_turn: None,
        }]);
        let (status, body) = request(
            state.clone(),
            get("/sessions/ended-1/conversation?limit=50"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        let text = v["items"].to_string();
        assert!(text.contains("pick this up later"), "{v}");
        assert!(text.contains("Noted where we left off."));
        // Read-only: the live store was not filled, so the tailer has nothing
        // to discard and a resume seeds its own copy.
        assert!(!state.conv.has_conversation("ended-1"));
        // The handoff brief reads the same retained content: a paused session
        // can be continued without resuming it.
        let (status, body) = request(
            state.clone(),
            post_json("/sessions/ended-1/handoff", json!({ "no_persist": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v["markdown"]
            .as_str()
            .unwrap()
            .contains("Noted where we left off."));
        assert!(!state.conv.has_conversation("ended-1"));
    }

    /// A stopped Claude session this engine spawned, never used, with no
    /// transcript where its CLI writes one: its empty read says it was never
    /// written. A transcript merely not found (no recorded config root: the
    /// engine cannot say where the CLI wrote), one the engine saw used, or a
    /// file that is there says nothing of the kind.
    #[tokio::test]
    async fn an_empty_read_says_never_written_only_when_the_engine_can_vouch() {
        let root = crate::testtmp::dir().join(format!("never-written-{}", std::process::id()));
        std::fs::create_dir_all(root.join("projects")).unwrap();
        let empty_file = root.join("empty.jsonl");
        std::fs::write(&empty_file, "").unwrap();
        let state = test_state();
        let restored = |id: &str,
                        root: Option<&std::path::Path>,
                        prompts: u64,
                        path: Option<&std::path::Path>| {
            crate::store::RestoredSession {
                id: id.into(),
                cwd: Some("/work/never-written".into()),
                tool_calls: 0,
                created_at: 1000,
                last_event_at: 2000,
                user_prompt_count: prompts,
                model: None,
                requested_model: None,
                requested_selection: None,
                transcript_path: path.map(|p| p.to_string_lossy().into_owned()),
                config_root: root.map(|r| r.to_string_lossy().into_owned()),
                provider: None,
                transport: Some("stream".into()),
                conversation_on_record: false,
                surfaced_at: None,
                last_turn: None,
            }
        };
        let ids = [
            "nw-0d9f1c2e-never",
            "nw-0d9f1c2e-noroot",
            "nw-0d9f1c2e-used",
            "nw-0d9f1c2e-file",
        ];
        state.store.hydrate(vec![
            restored(ids[0], Some(&root), 0, None),
            restored(ids[1], None, 0, None),
            restored(ids[2], Some(&root), 1, None),
            restored(ids[3], Some(&root), 0, Some(&empty_file)),
        ]);
        let mut said = Vec::new();
        for id in ids {
            let (status, body) = request(
                state.clone(),
                get(&format!("/sessions/{id}/conversation?limit=50")),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let v = serde_json::from_slice::<Value>(&body).unwrap();
            assert_eq!(v["items"], json!([]), "{id}: {v}");
            said.push(v.get("never_written").cloned());
        }
        assert_eq!(said, [Some(json!(true)), None, None, None]);
        // A delta read (`since`) never says it: only the whole read does.
        let (_, body) = request(
            state.clone(),
            get(&format!("/sessions/{}/conversation?since=0", ids[0])),
        )
        .await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v.get("never_written").is_none(), "{v}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn hydrate_ended(state: &crate::daemon::api::ApiState, id: &str, path: String) {
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: id.into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(path),
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            last_turn: None,
        }]);
    }

    /// A stopped chat longer than its replay holds is paged back to its first
    /// message: every item once, numbered from 1, whatever the page size.
    #[tokio::test]
    async fn a_long_stopped_claude_chat_pages_back_to_its_beginning() {
        const TURNS: usize = 280;
        let filler = "x".repeat(40 * 1024);
        let mut rows = Vec::new();
        for n in 0..TURNS {
            rows.push(json!({"type":"user","uuid":format!("u{n}"),
                "message":{"role":"user","content":format!("ask {n}")}}));
            rows.push(
                json!({"type":"assistant","message":{"id":format!("m{n}"),"role":"assistant",
                "usage":{"input_tokens":1,"output_tokens":1},
                "content":[{"type":"text","text":format!("{n} {filler}")}]}}),
            );
        }
        let (_dir, path) = crate::session::conversation::tests::transcript_fixture(&rows);
        assert!(
            std::fs::metadata(&path).unwrap().len()
                > crate::session::conversation::REPLAY_TAIL_BYTES + 1024 * 1024
        );
        let state = test_state();
        hydrate_ended(&state, "ended-long", path.clone());
        let page = |query: String| {
            let state = state.clone();
            async move {
                let url = format!("/sessions/ended-long/conversation?result_chars=9{query}");
                let (status, body) = request(state, get(&url)).await;
                assert_eq!(status, StatusCode::OK);
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let label = |item: &Value| {
            let text = item["text"].as_str().unwrap();
            text.split(" x").next().unwrap().to_owned()
        };
        let all: Vec<String> = (0..TURNS)
            .flat_map(|n| [format!("ask {n}"), n.to_string()])
            .collect();
        for size in [37, 200] {
            let mut read = page(format!("&limit={size}")).await;
            let mut held: Vec<String> = Vec::new();
            loop {
                assert_eq!(read["seq"], 2 * TURNS);
                assert_eq!(read["first_seq"], 1);
                assert_eq!(read.get("older_omitted"), None);
                let first = read["window_first_seq"].as_u64().unwrap();
                let items = read["items"].as_array().unwrap();
                let ids: Vec<u64> = (first..).take(items.len()).collect();
                assert_eq!(read["item_ids"], json!(ids));
                held.splice(0..0, items.iter().map(label));
                assert_eq!(held.len() as u64, 2 * TURNS as u64 + 1 - first);
                if first == 1 {
                    break;
                }
                read = page(format!("&limit={size}&before={first}")).await;
                assert_eq!(read["before"], first);
            }
            assert_eq!(held, all, "pages of {size}");
        }
        // Read whole, it is all there too (as much as a live log would keep).
        let whole = page(String::new()).await;
        assert_eq!(whole["items"].as_array().unwrap().len(), 2 * TURNS);

        // A message only reachable by paging back can be forked from.
        let before = |uuid| crate::session::conversation::replay_transcript_before(&path, uuid);
        let seed = before("u3").await.unwrap().unwrap();
        assert_eq!(seed.len(), 6);
        assert!(before("nope").await.unwrap().is_none());

        // The file replaced behind a held page: no older item is made up.
        std::fs::write(&path, "").unwrap();
        let (status, _) = request(
            state.clone(),
            get("/sessions/ended-long/conversation?limit=5&before=9"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Context size, cost and spend are read off the transcript, never off the
    /// conversation: the numbers here are the ones read when every assistant
    /// row also put a usage item in the chat, and still are now that none does.
    #[tokio::test]
    async fn context_cost_and_spend_read_the_same_without_usage_in_the_chat() {
        let usage = |input: u64, read: u64, output: u64| {
            json!({"input_tokens":input,"cache_read_input_tokens":read,
                "cache_creation_input_tokens":2000,"output_tokens":output,
                "cache_creation":{"ephemeral_5m_input_tokens":500,"ephemeral_1h_input_tokens":1500}})
        };
        let said = |id: &str, block: Value, usage: Value| {
            json!({"type":"assistant","timestamp":"2026-10-07T10:00:05Z","message":{"id":id,
                "role":"assistant","model":"claude-sonnet-4-6","content":[block],"usage":usage}})
        };
        let text = |text: &str| json!({"type":"text","text":text});
        let rows = [
            json!({"type":"user","message":{"role":"user","content":"go"},
                "timestamp":"2026-10-07T10:00:00Z"}),
            // One message in two rows, each repeating its usage.
            said("m1", text("looking"), usage(1000, 0, 100)),
            said(
                "m1",
                json!({"type":"tool_use","id":"t1","name":"Bash","input":{}}),
                usage(1000, 0, 100),
            ),
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            said("m2", text("done"), usage(3000, 40_000, 700)),
        ];
        let (_dir, path) = crate::session::conversation::tests::transcript_fixture(&rows);
        let children =
            std::path::PathBuf::from(path.strip_suffix(".jsonl").unwrap()).join("subagents");
        std::fs::create_dir_all(&children).unwrap();
        let mut child = said("c1", text("child"), usage(5000, 0, 50));
        child["isSidechain"] = json!(true);
        std::fs::write(children.join("agent-c.jsonl"), format!("{child}\n")).unwrap();

        // Stopped (replayed), and live (tailed).
        let stopped = test_state();
        hydrate_ended(&stopped, "spender", path.clone());
        let live = test_state();
        live.store.ingest(
            serde_json::from_value(
                json!({"session_id":"spender","hook_event_name":"SessionStart",
                "cwd":"/work","transcript_path":path}),
            )
            .unwrap(),
        );
        crate::session::conversation::tests::tail_once(&live.store, &live.conv, "spender", &path)
            .await;
        assert!(live.conv.has_conversation("spender"));
        for state in [stopped, live] {
            let (_, body) = request(state.clone(), get("/sessions/spender/conversation")).await;
            let chat = serde_json::from_slice::<Value>(&body).unwrap();
            let kinds: Vec<&str> = chat["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["kind"].as_str().unwrap())
                .collect();
            let (_, body) = request(state.clone(), get("/sessions/spender")).await;
            let row = serde_json::from_slice::<Value>(&body).unwrap();
            let read = &row["usage"];
            assert_eq!(read["context_tokens"], 45_000, "{read}");
            assert_eq!(read["context_limit"], 200_000, "{read}");
            let cost = read["cost_usd"].as_f64().unwrap();
            // Sonnet: $3 in, $15 out; reads 0.1x, writes 1.25x and 2x.
            let write = 500.0 * 3.75 + 1500.0 * 6.0;
            let owed = (9000.0 * 3.0 + 3.0 * write + 40_000.0 * 0.3 + 850.0 * 15.0) / 1e6;
            assert!((cost - owed).abs() < 1e-9, "{cost} is not {owed}");
            // The Usage page's spend is the same fold.
            let report = crate::session::usage_report::build(&state.store);
            let report = serde_json::to_value(report).unwrap();
            let claude = report["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["provider"] == "claude")
                .unwrap()
                .to_string();
            assert!(claude.contains(&cost.to_string()), "{cost} in {claude}");
            assert_eq!(
                kinds,
                [
                    "user_message",
                    "assistant_text",
                    "tool_use",
                    "tool_result",
                    "assistant_text"
                ]
            );
        }
    }

    /// `?message=<uuid>` is answered from the provider's own transcript of a
    /// stream session, so the engine's echo of a send never reads as
    /// its CLI having taken it; anything short of that answers nothing.
    #[tokio::test]
    async fn a_message_is_recorded_only_as_its_transcript_holds_it() {
        const HELD: &str = "0a1b2c3d-0000-4000-8000-000000000001";
        const LOST: &str = "0a1b2c3d-0000-4000-8000-000000000002";
        const TORN: &str = "0a1b2c3d-0000-4000-8000-000000000003";
        let rows = [
            json!({"type":"user","uuid":HELD,"message":{"role":"user","content":"hi"},"timestamp":"2026-10-07T10:00:00Z"}),
            json!({"type":"queue-operation","operation":"enqueue","uuid":TORN,"content":"later"}),
        ];
        let state = test_state();
        let (_a, path) = crate::session::conversation::tests::transcript_fixture(&rows);
        let restored = |id: &str, path: &str, transport: &str| {
            hydrate_ended(&state, id, path.to_owned());
            state
                .store
                .set_transport(id, super::Transport::from(transport));
        };
        restored("rec-stream", &path, "stream");
        restored("rec-pty", &path, "pty");
        restored(
            "rec-gone",
            &path.replace("resumable", "elsewhere"),
            "stream",
        );
        let asked = async |id: &str, uuid: &str| {
            let uri = format!("/sessions/{id}/conversation?limit=5&message={uuid}");
            let (status, body) = request(state.clone(), get(&uri)).await;
            assert_eq!(status, StatusCode::OK);
            let reply = serde_json::from_slice::<Value>(&body).unwrap();
            reply.get("message_recorded").cloned()
        };
        assert_eq!(asked("rec-stream", HELD).await, Some(json!(true)));
        assert_eq!(asked("rec-stream", LOST).await, Some(json!(false)));
        assert_eq!(asked("rec-stream", TORN).await, None, "named another way");
        assert_eq!(asked("rec-pty", HELD).await, None, "no uuid is stamped");
        assert_eq!(asked("rec-gone", LOST).await, None, "no transcript there");
        // The live log's echo of a send is not the CLI's word.
        state.conv.push(
            "rec-stream",
            vec![ConversationItem::UserMessage {
                text: "lost".into(),
                message_id: None,
                timestamp: None,
                uuid: Some(LOST.into()),
                receipt_uuid: None,
            }],
        );
        assert_eq!(asked("rec-stream", LOST).await, Some(json!(false)));
        state
            .store
            .register_managed("rec-stream", "/work", "claude");
        assert_eq!(asked("rec-stream", LOST).await, None, "it runs");
    }

    /// A reboot ends a stream session without a clean stop: no transcript
    /// path was ever recorded (stream sessions fire no hooks) and no history
    /// copy was made. Its conversation is still found by id and folder, as
    /// the tailer and a resume find it, instead of reading back empty.
    #[tokio::test]
    async fn a_session_cut_off_by_a_reboot_still_replays_its_transcript() {
        let (scratch, _) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        crate::session::transcript::allow_root(scratch.0.join(".claude/projects"));
        let state = test_state();
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: "resumable".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            config_root: None,
            provider: Some("claude".into()),
            transport: Some("stream".into()),
            conversation_on_record: false,
            surfaced_at: None,
            last_turn: None,
        }]);
        let (_, body) = request(state, get("/sessions/resumable/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(user_texts(&v), ["pick this up later"]);
    }

    /// A paused session on a profile, in a folder whose name has a dot and an
    /// underscore: after a restart nothing registered the profile's root,
    /// and Claude named the project folder its own way (every
    /// non-alphanumeric is `-`). The transcript is still found and replayed.
    #[tokio::test]
    async fn a_profile_session_in_a_dotted_folder_replays_after_a_restart() {
        let scratch = crate::session::conversation::tests::Scratch::new();
        let profile = scratch.0.join("accounts").join("work");
        let cwd = "/home/dj.t/bi_git";
        let project = profile.join("projects").join("-home-dj-t-bi-git");
        std::fs::create_dir_all(&project).unwrap();
        let body: String = crate::session::conversation::tests::two_turn_rows()
            .iter()
            .map(|row| format!("{row}\n"))
            .collect();
        let id = format!("dotted{}", uuid::Uuid::new_v4().simple());
        std::fs::write(project.join(format!("{id}.jsonl")), body).unwrap();
        let state = test_state();
        state.store.hydrate(vec![crate::store::RestoredSession {
            id: id.clone(),
            cwd: Some(cwd.into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            config_root: Some(profile.to_string_lossy().into_owned()),
            provider: Some("claude".into()),
            transport: Some("stream".into()),
            conversation_on_record: false,
            surfaced_at: None,
            last_turn: None,
        }]);
        let (_, body) = request(state, get(&format!("/sessions/{id}/conversation"))).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(user_texts(&v), ["pick this up later"]);
    }

    /// The same for a session past the hydrate window: only its history row
    /// knows it, with no path and no copy.
    #[tokio::test]
    async fn a_history_only_session_without_a_recorded_path_still_replays() {
        let (scratch, _) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        crate::session::transcript::allow_root(scratch.0.join(".claude/projects"));
        let state = test_state();
        let mut s = crate::session::SessionState::new("resumable".into(), Some("/work".into()));
        s.mode = crate::session::SessionMode::Stopped;
        s.transport = crate::session::Transport::Stream;
        state
            .db
            .record_history(&[(crate::store::history::HistoryFacts::from_state(&s), true)])
            .unwrap();
        assert!(state.store.get("resumable").is_none());
        let (_, body) = request(state, get("/sessions/resumable/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(user_texts(&v), ["pick this up later"]);
    }

    fn user_texts(conversation: &Value) -> Vec<String> {
        conversation["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "user_message")
            .map(|item| item["text"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The reported bug, through every read a client makes: a restored
    /// conversation shows only what the user typed, whether the engine
    /// recorded the exact preamble (a manager doctrine full of blank lines,
    /// prepended once per driver life) or the session predates the record
    /// and only the guarded launch header for its own id can place it.
    #[tokio::test]
    async fn replayed_conversations_never_show_the_launch_preamble() {
        let header = |id: &str| {
            format!(
                "You are running inside Workspacer session {id} with access to the local workspacer MCP facade.\nUse the workspacer MCP tools when they are relevant to the task. Your tool scope for this session is operator."
            )
        };
        let skills = "Workspacer loads these skills into this session: standup (for a digest). If one is missing from your available skills, read its SKILL.md under \"/h/.workspacer/agent-skills/abc/workspacer-fleet/skills\".";
        let row = |text: &str| json!({"type":"user","message":{"role":"user","content":text},"timestamp":"2026-10-07T10:00:00Z"});
        let reply = json!({"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Hi!"}]},"timestamp":"2026-10-07T10:00:05Z"});

        // Recorded: the exact prefix strips, blank lines and all.
        let recorded = format!(
            "{}\nYou are the Fleet Manager.\n\nTURN LOOP\n1. Check.\n\nRULES\n{skills}\n\nOwner note.\n\nwks-result contract",
            header("ended-mgr")
        );
        let (_a, path) = crate::session::conversation::tests::transcript_fixture(&[
            row(&format!("{recorded}\n\nsay hi")),
            reply.clone(),
            row(&format!("{recorded}\n\nresumed\n\nwith a gap")),
        ]);
        let state = test_state();
        hydrate_ended(&state, "ended-mgr", path);
        state.db.record_launch_preamble("ended-mgr", &recorded);
        let (_, body) = request(state.clone(), get("/sessions/ended-mgr/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(user_texts(&v), ["say hi", "resumed\n\nwith a gap"]);
        let (_, body) = request(state.clone(), get("/sessions/ended-mgr/transcript")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["messages"][0]["content"], "say hi");
        assert_eq!(v["messages"][0]["raw"]["message"]["content"], "say hi");
        let (_, body) = request(
            state.clone(),
            post_json("/sessions/ended-mgr/handoff", json!({ "no_persist": true })),
        )
        .await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        let brief = v["markdown"].as_str().unwrap();
        assert!(brief.contains("say hi"), "{brief}");
        assert!(!brief.contains("Workspacer session"), "{brief}");
        let (_, body) = request(
            state.clone(),
            get("/sessions/ended-mgr/conversation?summary_source=1"),
        )
        .await;
        assert!(!String::from_utf8_lossy(&body).contains("Workspacer session"));

        // Unrecorded (launched before the record): the guarded header for
        // this session id places it; a user's look-alike text stays.
        let lookalike = "You are running inside Workspacer session ended-old, right? Explain.";
        let (_b, path) = crate::session::conversation::tests::transcript_fixture(&[
            row(&format!("{}\n{skills}\n\nsay hi", header("ended-old"))),
            reply.clone(),
            row(lookalike),
            reply,
            row(&format!(
                "{}\n{skills}\n\nsomeone else's",
                header("other-id")
            )),
        ]);
        hydrate_ended(&state, "ended-old", path);
        let (_, body) = request(state.clone(), get("/sessions/ended-old/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        let texts = user_texts(&v);
        assert_eq!(texts[0], "say hi");
        assert_eq!(texts[1], lookalike);
        assert!(texts[2].starts_with("You are running inside Workspacer session other-id"));
    }

    #[tokio::test]
    async fn get_conversation_unknown_session_is_empty_snapshot() {
        // Conversation never 404s — an unknown session is just an empty log.
        let (status, body) = request(test_state(), get("/sessions/nope/conversation")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["session_id"], "nope");
        assert_eq!(v["seq"], 0);
        assert_eq!(v["items"], json!([]));
    }

    #[tokio::test]
    async fn get_conversation_summary_projection_is_additive_and_bounded() {
        let state = test_state();
        state.conv.push(
            "summary-1",
            vec![
                ConversationItem::UserMessage {
                    text: "task".into(),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::ToolResult {
                    tool_use_id: "x".into(),
                    content: "PRIVATE".repeat(10000),
                    is_error: false,
                    timestamp: None,
                },
            ],
        );
        let (status, body) = request(
            state.clone(),
            get("/sessions/summary-1/conversation?summary_source=1&since=999"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.len() <= 5000);
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["projection"], "agent-status-source/v1");
        assert_eq!(value["throughSeq"], 2);
        assert_eq!(value["events"][0]["text"], "task");
        assert!(!String::from_utf8_lossy(&body).contains("PRIVATE"));
        let (_, ordinary) = request(state.clone(), get("/sessions/summary-1/conversation")).await;
        assert!(String::from_utf8_lossy(&ordinary).contains("PRIVATE"));
        let (status, _) = request(
            state,
            get("/sessions/summary-1/conversation?summary_source=2"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, empty) = request(
            test_state(),
            get("/sessions/no-such-summary/conversation?summary_source=1"),
        )
        .await;
        let empty: Value = serde_json::from_slice(&empty).unwrap();
        assert_eq!(empty["events"], json!([]));
        assert_eq!(empty["projection"], "agent-status-source/v1");
        let (status, _) = request(
            test_state(),
            get("/sessions/..%2Fetc/conversation?summary_source=1"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn get_conversation_since_keeps_coalesced_replies_and_followups() {
        let state = test_state();
        state.conv.push(
            "poll-stream",
            vec![ConversationItem::UserMessage {
                text: "first prompt".into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
        for _ in 0..100 {
            state.conv.push(
                "poll-stream",
                vec![ConversationItem::AssistantText {
                    text: "x".into(),
                    message_id: None,
                    timestamp: None,
                }],
            );
        }
        // A phone that saw the first chunk must still receive the growing reply.
        let (_, body) = request(
            state.clone(),
            get("/sessions/poll-stream/conversation?since=2"),
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["seq"], 101);
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["text"], "x".repeat(100));
        state.conv.push(
            "poll-stream",
            vec![ConversationItem::UserMessage {
                text: "follow-up".into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
        state.conv.push(
            "poll-stream",
            vec![ConversationItem::AssistantText {
                text: "reply to follow-up".into(),
                message_id: None,
                timestamp: None,
            }],
        );
        let (_, body) = request(
            state.clone(),
            get("/sessions/poll-stream/conversation?since=101"),
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["seq"], 103);
        assert_eq!(v["items"].as_array().unwrap().len(), 2);
        assert_eq!(v["items"][0]["text"], "follow-up");
        assert_eq!(v["items"][1]["text"], "reply to follow-up");
        let (_, body) = request(state, get("/sessions/poll-stream/conversation?since=103")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(v["items"].as_array().unwrap().is_empty());
    }

    /// Each item names itself by the sequence it was first pushed at, which
    /// a fragment folded into it later never moves: a wider read and a
    /// narrower one, with fragments folded in between, name every item alike,
    /// though `seq` less the item count no longer lands on any of them.
    #[tokio::test]
    async fn get_conversation_item_ids_survive_coalescing_between_reads() {
        let state = test_state();
        let user = |text: &str| ConversationItem::UserMessage {
            text: text.into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        };
        let chunk = |text: &str| ConversationItem::AssistantText {
            text: text.into(),
            message_id: None,
            timestamp: None,
        };
        state.conv.push("ids", vec![user("ask")]); // 1
        state.conv.push("ids", vec![chunk("a")]); // 2
        state.conv.push("ids", vec![chunk("b")]); // 3, folded into 2
        state.conv.push("ids", vec![user("again")]); // 4
        state.conv.push("ids", vec![chunk("c")]); // 5
        let read = |query: &'static str| {
            let state = state.clone();
            async move {
                let (_, body) =
                    request(state, get(&format!("/sessions/ids/conversation{query}"))).await;
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let whole = read("").await;
        assert_eq!(whole["item_ids"], json!([1, 2, 4, 5]));
        assert_eq!(whole["items"][1]["text"], "ab");
        let narrow = read("?limit=2").await;
        assert_eq!(narrow["item_ids"], json!([4, 5]));
        // More fragments fold into the last item: its id stays.
        state.conv.push("ids", vec![chunk("d")]); // 6, folded into 5
        state.conv.push("ids", vec![chunk("e")]); // 7, folded into 5
        let wider = read("?limit=3").await;
        assert_eq!(wider["seq"], 7);
        assert_eq!(wider["item_ids"], json!([2, 4, 5]));
        assert_eq!(wider["items"][2]["text"], "cde");
        // An increment re-sends the grown item under the same id.
        let since = read("?since=5").await;
        assert_eq!(since["item_ids"], json!([5]));
        let unknown = request(state, get("/sessions/none/conversation")).await.1;
        let unknown: Value = serde_json::from_slice(&unknown).unwrap();
        assert_eq!(unknown["item_ids"], json!([]));
    }

    #[tokio::test]
    async fn get_conversation_limit_returns_the_newest_page_and_its_first_seq() {
        let state = test_state();
        for i in 0..6 {
            state.conv.push(
                "paged",
                vec![ConversationItem::UserMessage {
                    text: format!("m{i}"),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                }],
            );
        }
        let (_, body) = request(state.clone(), get("/sessions/paged/conversation?limit=2")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["seq"], 6);
        assert_eq!(v["first_seq"], 1);
        assert_eq!(v["window_first_seq"], 5, "older retained items remain");
        assert_eq!(v["items"][0]["text"], "m4");
        assert_eq!(v["items"][1]["text"], "m5");
        // limit=0 is "no limit", like omitting it.
        let (_, body) = request(state, get("/sessions/paged/conversation?limit=0")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 6);
        assert_eq!(v["window_first_seq"], 1);
    }

    #[tokio::test]
    async fn get_conversation_result_chars_clips_results_in_the_reply_only() {
        let state = test_state();
        state.conv.push(
            "clipped",
            vec![
                ConversationItem::AssistantText {
                    text: "a long answer stays whole".into(),
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::ToolResult {
                    tool_use_id: "t1".into(),
                    // Multi-byte, so a byte cut would land inside a character.
                    content: "héllo wörld".into(),
                    is_error: false,
                    timestamp: None,
                },
                ConversationItem::CommandOutput {
                    output: "0123456789".into(),
                    is_error: false,
                    timestamp: None,
                },
            ],
        );
        let (_, body) = request(
            state.clone(),
            get("/sessions/clipped/conversation?result_chars=4"),
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["items"][0]["text"], "a long answer stays whole");
        assert_eq!(v["items"][1]["content"], "héll");
        assert_eq!(v["items"][2]["output"], "0123");
        // The log itself is untouched, and 0 means whole, like omitting it.
        let (_, body) = request(state, get("/sessions/clipped/conversation?result_chars=0")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["items"][1]["content"], "héllo wörld");
        assert_eq!(v["items"][2]["output"], "0123456789");
    }

    /// `clip=end` keeps the END of a result (a long command's outcome), and
    /// either `clip` makes the reply say what it cut, so a client can label
    /// the cut instead of showing a shortened result as whole.
    #[tokio::test]
    async fn get_conversation_clip_keeps_the_chosen_end_and_says_what_was_cut() {
        let state = test_state();
        state.conv.push(
            "ends",
            vec![
                ConversationItem::ToolUse {
                    id: "t1".into(),
                    name: "Edit".into(),
                    input: json!({"file_path": "/w/a.rs", "old_string": "abcdefgh", "new_string": "ijklmnopq"}),
                    timestamp: None,
                },
                ConversationItem::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "héllo wörld".into(),
                    is_error: false,
                    timestamp: None,
                },
                ConversationItem::CommandOutput {
                    output: "ok".into(),
                    is_error: false,
                    timestamp: None,
                },
            ],
        );
        let read = |query: &'static str| {
            let state = state.clone();
            async move {
                let (status, body) =
                    request(state, get(&format!("/sessions/ends/conversation{query}"))).await;
                (
                    status,
                    serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
                )
            }
        };
        let (_, v) = read("?result_chars=4&input_chars=8&clip=end").await;
        assert_eq!(v["items"][1]["content"], "örld");
        assert_eq!(v["items"][2]["output"], "ok", "short enough: whole");
        // Inputs are always cut at their start; the entry counts the strings.
        assert_eq!(v["items"][0]["input"]["new_string"], "ijklmnop");
        assert_eq!(
            v["clipped"],
            json!([{"index": 0, "input_strings": 1}, {"index": 1, "result_chars": 11}])
        );
        let (_, v) = read("?result_chars=4&clip=start").await;
        assert_eq!(v["items"][1]["content"], "héll");
        assert_eq!(v["clipped"], json!([{"index": 1, "result_chars": 11}]));
        // Asked for, nothing cut: an empty list, not a missing one.
        let (_, v) = read("?result_chars=400&clip=end").await;
        assert_eq!(v["clipped"], json!([]));
        // Without `clip` the reply is what it always was.
        let (_, v) = read("?result_chars=4").await;
        assert_eq!(v["items"][1]["content"], "héll");
        assert!(v.get("clipped").is_none());
        let (status, _) = read("?result_chars=4&clip=middle").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn get_conversation_input_chars_clips_tool_inputs_in_the_reply_only() {
        let state = test_state();
        let input = json!({
            "file_path": "/w/a.rs",
            "content": "fn main() { println!(\"héllo\"); }",
            "edits": [{"old_string": "abcdefgh", "new_string": "ijklmnop"}],
            "limit": 400,
        });
        state.conv.push(
            "inputs",
            vec![ConversationItem::ToolUse {
                id: "t1".into(),
                name: "Write".into(),
                input: input.clone(),
                timestamp: None,
            }],
        );
        let (_, body) = request(
            state.clone(),
            get("/sessions/inputs/conversation?input_chars=8"),
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        let clipped = &v["items"][0]["input"];
        assert_eq!(clipped["file_path"], "/w/a.rs");
        assert_eq!(clipped["content"], "fn main(");
        assert_eq!(clipped["edits"][0]["new_string"], "ijklmnop");
        assert_eq!(clipped["limit"], 400);
        let (_, body) = request(state, get("/sessions/inputs/conversation")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["items"][0]["input"], input);
    }

    #[tokio::test]
    async fn get_conversation_before_pages_back_without_overlap() {
        let state = test_state();
        for i in 0..7 {
            state.conv.push(
                "cursor",
                vec![ConversationItem::UserMessage {
                    text: format!("m{i}"),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                }],
            );
        }
        let texts = |v: &Value| -> Vec<String> {
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["text"].as_str().unwrap().to_owned())
                .collect()
        };
        let read = |query: &'static str| {
            let state = state.clone();
            async move {
                let (_, body) =
                    request(state, get(&format!("/sessions/cursor/conversation{query}"))).await;
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let newest = read("?limit=3").await;
        assert_eq!(texts(&newest), ["m4", "m5", "m6"]);
        assert_eq!(newest["window_first_seq"], 5);
        assert!(newest.get("before").is_none(), "only a cursor read echoes");
        // The page before the held window: no item twice, none skipped.
        let older = read("?before=5&limit=3").await;
        assert_eq!(texts(&older), ["m1", "m2", "m3"]);
        assert_eq!(older["window_first_seq"], 2);
        assert_eq!(older["before"], 5);
        assert_eq!(older["seq"], 7, "seq is still the log's newest");
        let oldest = read("?before=2&limit=3").await;
        assert_eq!(texts(&oldest), ["m0"]);
        assert_eq!(oldest["window_first_seq"], 1);
        assert_eq!(oldest["first_seq"], 1);
        // Nothing precedes the first retained item.
        let none = read("?before=1&limit=3").await;
        assert!(texts(&none).is_empty());
        assert!(none["window_first_seq"].is_null());
        assert_eq!(none["before"], 1);
    }

    #[tokio::test]
    async fn get_conversation_since_filters_to_the_delta() {
        let state = test_state();
        state.conv.push(
            "sess-1",
            vec![
                ConversationItem::UserMessage {
                    text: "one".into(),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::AssistantText {
                    text: "two".into(),
                    message_id: None,
                    timestamp: None,
                },
                ConversationItem::UserMessage {
                    text: "three".into(),
                    uuid: None,
                    receipt_uuid: None,
                    message_id: None,
                    timestamp: None,
                },
            ],
        );
        // Full snapshot: seq 3, all three items.
        let (status, body) = request(state.clone(), get("/sessions/sess-1/conversation")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 3);
        assert_eq!(v["items"].as_array().unwrap().len(), 3);
        // `?since=2` advances the cursor: only the 3rd item remains, seq unchanged.
        let (status, body) = request(state, get("/sessions/sess-1/conversation?since=2")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 3);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["text"], "three");
    }

    // The env lock is deliberately held across the awaits: it serializes the
    // process-global CODEX_HOME override, and nothing awaited here ever takes
    // the same lock, so there is no deadlock to guard against.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn get_conversation_replays_codex_rollout_once_not_per_request() {
        use crate::providers::codex_rollout;
        // Restart durability: an empty in-memory conversation whose session
        // maps (via the codex-threads sidecar) to an on-disk rollout is
        // replayed into the store — exactly once, even though the GUI polls
        // this endpoint. Re-appending per request would duplicate the visible
        // history unboundedly.
        let _env = codex_rollout::codex_home_test_lock();
        let codex_home =
            std::env::temp_dir().join(format!("claudemon-api-codex-home-{}", uuid::Uuid::new_v4()));
        let day = codex_home
            .join("sessions")
            .join("2026")
            .join("07")
            .join("10");
        std::fs::create_dir_all(&day).unwrap();
        let thread = format!("th-{}", uuid::Uuid::new_v4());
        let rollout = day.join(format!("rollout-2026-07-10-{thread}.jsonl"));
        let lines = [
            json!({ "type": "response_item", "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "hi" }] } })
            .to_string(),
            json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": "OK" }] } })
            .to_string(),
        ];
        std::fs::write(&rollout, lines.join("\n")).unwrap();
        let prev = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", &codex_home);

        // Throwaway uuid session ids — the sidecar lives in the real
        // ~/.workspacer/codex-threads (cleaned up via forget_thread).
        let sid = format!("wks-api-replay-{}", uuid::Uuid::new_v4());
        codex_rollout::record_thread(&sid, &thread);
        let state = test_state();

        // A summary can be the first read after restart; it must replay once
        // and leave the ordinary transcript endpoint intact.
        let (status, projected) = request(
            state.clone(),
            get(&format!("/sessions/{sid}/conversation?summary_source=1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let projected: Value = serde_json::from_slice(&projected).unwrap();
        assert_eq!(projected["throughSeq"], 2);
        assert_eq!(projected["events"][0]["text"], "hi");
        // Ordinary read sees the same sequence, without replaying again.
        let (status, body) =
            request(state.clone(), get(&format!("/sessions/{sid}/conversation"))).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 2);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["text"], "hi");
        assert_eq!(items[1]["text"], "OK");

        // Second read serves the SAME snapshot — no re-append.
        let (status, body) =
            request(state.clone(), get(&format!("/sessions/{sid}/conversation"))).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 2, "replay pushed exactly once");
        assert_eq!(v["items"].as_array().unwrap().len(), 2);

        // A session with a live in-memory conversation is never touched by
        // replay, even though its sidecar points at the same rollout.
        let sid_live = format!("wks-api-replay-{}", uuid::Uuid::new_v4());
        codex_rollout::record_thread(&sid_live, &thread);
        state.conv.push(
            &sid_live,
            vec![ConversationItem::AssistantText {
                text: "in-memory".into(),
                message_id: None,
                timestamp: None,
            }],
        );
        let (status, body) = request(
            state.clone(),
            get(&format!("/sessions/{sid_live}/conversation")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 1);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "non-empty conversation is left alone");
        assert_eq!(items[0]["text"], "in-memory");

        match prev {
            Some(val) => std::env::set_var("CODEX_HOME", val),
            None => std::env::remove_var("CODEX_HOME"),
        }
        codex_rollout::forget_thread(&sid);
        codex_rollout::forget_thread(&sid_live);
        let _ = std::fs::remove_dir_all(&codex_home);
    }

    /// A reply to a request that carried `clip` always says what was cut,
    /// even when there is no log to cut anything from: a reply without the
    /// list is how a client recognizes an engine that ignored `clip`.
    #[tokio::test]
    async fn a_session_with_no_log_still_answers_clip_with_an_empty_list() {
        let state = test_state();
        for query in [
            "?result_chars=4&clip=end",
            "?clip=start",
            "?limit=20&clip=end",
        ] {
            let (status, body) = request(
                state.clone(),
                get(&format!("/sessions/no-log-yet/conversation{query}")),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{query}");
            let v = serde_json::from_slice::<Value>(&body).unwrap();
            assert_eq!(v["items"], json!([]), "{query}");
            assert_eq!(v["clipped"], json!([]), "{query}");
        }
        // Not asked, not answered: the key stays a statement about `clip`.
        let (_, body) = request(state, get("/sessions/no-log-yet/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(v.get("clipped").is_none());
    }

    /// A read of a live log names the epoch its `seq` counts in, which is
    /// what a `ready` is compared against.
    #[tokio::test]
    async fn a_live_logs_read_names_its_epoch() {
        let state = test_state();
        state.conv.push(
            "epoch-live",
            vec![ConversationItem::AssistantText {
                text: "hello".into(),
                message_id: None,
                timestamp: None,
            }],
        );
        let (seq, epoch) = state.conv.position("epoch-live").unwrap();
        let (status, body) = request(state.clone(), get("/sessions/epoch-live/conversation")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], seq);
        assert_eq!(v["epoch"], epoch);
        // No log at all: nothing to name.
        let (_, body) = request(state, get("/sessions/epoch-none/conversation")).await;
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 0);
        assert!(v.get("epoch").is_none());
    }

    fn idle_of(body: &[u8]) -> Option<u64> {
        serde_json::from_slice::<Value>(body).unwrap()["idle_epoch"].as_u64()
    }

    /// A read with no live log that replayed nothing names nothing: the reader
    /// cannot be told a file that was not there still is not.
    #[tokio::test]
    async fn a_read_that_replayed_nothing_names_nothing() {
        let state = test_state();
        let (_, body) = request(state.clone(), get("/sessions/idle-1/conversation")).await;
        assert_eq!(idle_of(&body), None);
        assert_eq!(state.conv.idle_epoch(&state.store, "idle-1"), None);
    }

    /// A replayed read names what it served; a ready asked at another moment
    /// names the same only while the row facts and the file are the same.
    #[tokio::test]
    async fn a_replayed_read_and_a_ready_agree_only_on_the_same_content() {
        let (_dir, path) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        let state = test_state();
        hydrate_ended(&state, "ended-1", path.clone());
        let (_, body) = request(state.clone(), get("/sessions/ended-1/conversation")).await;
        let read = idle_of(&body).expect("a replayed read is named");
        assert_eq!(
            state.conv.idle_epoch(&state.store, "ended-1"),
            Some(read),
            "nothing changed: the ready names the same"
        );
        let (_, body) = request(state.clone(), get("/sessions/ended-1/conversation")).await;
        assert_eq!(idle_of(&body), Some(read), "and so does a second read");

        // The transcript grows with no live log (appended by hand, a late
        // flush): a read now would serve more, so the ready differs.
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"user","message":{"role":"user","content":"one more"}})
        )
        .unwrap();
        drop(file);
        let after = state.conv.idle_epoch(&state.store, "ended-1");
        assert!(after.is_some() && after != Some(read), "{after:?}");

        // A live log begins: reads name its epoch, and nothing says idle.
        state.conv.push(
            "ended-1",
            vec![ConversationItem::AssistantText {
                text: "hello".into(),
                message_id: None,
                timestamp: None,
            }],
        );
        assert_eq!(state.conv.idle_epoch(&state.store, "ended-1"), None);
        let (_, body) = request(state.clone(), get("/sessions/ended-1/conversation")).await;
        let live = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(live["epoch"].is_u64() && live.get("idle_epoch").is_none());
    }

    /// The finding's interleaving: a stopped session is read and named; it is
    /// resumed, read again with no log yet (served empty), and its process
    /// dies before any log exists. The ready after that must not name what
    /// either earlier read named, or a reader would keep an empty (or stale)
    /// chat.
    #[tokio::test]
    async fn a_resume_that_dies_before_its_log_renames_the_idle_reply() {
        let (_dir, path) = crate::session::conversation::tests::transcript_fixture(
            &crate::session::conversation::tests::two_turn_rows(),
        );
        let state = test_state();
        hydrate_ended(&state, "ended-2", path);
        let (_, body) = request(state.clone(), get("/sessions/ended-2/conversation")).await;
        let stopped = idle_of(&body).expect("named");

        // Resumed: a new spawn generation, a non-stopped row, no log yet.
        state.store.claim_generation("ended-2");
        state.store.set_managed_mode(
            "ended-2",
            crate::session::SessionMode::Unknown,
            crate::session::PendingWrite::Keep,
        );
        assert_ne!(
            state.conv.idle_epoch(&state.store, "ended-2"),
            Some(stopped),
            "a resumed row is not the stopped one"
        );
        let (_, body) = request(state.clone(), get("/sessions/ended-2/conversation")).await;
        let resumed = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(resumed["items"], json!([]));
        assert_eq!(idle_of(&body), None, "an empty reply is never named");

        // The process dies before any log: stopped again, same file.
        state.store.set_managed_mode(
            "ended-2",
            crate::session::SessionMode::Stopped,
            crate::session::PendingWrite::Keep,
        );
        let ready = state.conv.idle_epoch(&state.store, "ended-2");
        assert!(ready.is_some());
        assert_ne!(
            ready,
            Some(stopped),
            "a resume came and went: the reader reads again"
        );
        // A read now names what the ready names.
        let (_, body) = request(state.clone(), get("/sessions/ended-2/conversation")).await;
        assert_eq!(idle_of(&body), ready);
    }

    /// Only the file each session last replayed is remembered, for at most a
    /// bounded number of sessions.
    #[tokio::test]
    async fn the_idle_memo_is_bounded() {
        let state = test_state();
        let facts = crate::session::conversation::RowFacts::of(&state.store, "x");
        let source = ("/nowhere".to_string(), 1, std::time::SystemTime::UNIX_EPOCH);
        for i in 0..3000 {
            state.conv.note_replayed(&format!("s-{i}"), &facts, &source);
        }
        assert!(state.conv.idle_memo_len() <= 1024);
    }

    /// Viewing a stopped session whose rollout is longer than the view reads
    /// must leave nothing behind as the session's log: the resume and the
    /// fork that follow take the whole rollout, not the tail the view showed.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_long_codex_rollouts_view_is_never_the_log_a_resume_or_fork_reads() {
        use crate::providers::codex_rollout;
        let _env = codex_rollout::codex_home_test_lock();
        let codex_home =
            std::env::temp_dir().join(format!("claudemon-api-codex-tail-{}", uuid::Uuid::new_v4()));
        let day = codex_home
            .join("sessions")
            .join("2026")
            .join("07")
            .join("11");
        std::fs::create_dir_all(&day).unwrap();
        let thread = format!("th-{}", uuid::Uuid::new_v4());
        let rollout = day.join(format!("rollout-2026-07-11-{thread}.jsonl"));
        let said = |role: &str, kind: &str, text: &str| {
            json!({ "type": "response_item", "payload": { "type": "message", "role": role,
                "content": [{ "type": kind, "text": text }] } })
            .to_string()
        };
        let filler = "x".repeat(1024 * 1024);
        let mut lines = vec![said("user", "input_text", "first-ask-7c1")];
        lines.extend((0..10).map(|_| said("assistant", "output_text", &filler)));
        lines.push(said("user", "input_text", "last"));
        std::fs::write(&rollout, lines.join("\n")).unwrap();
        let prev = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", &codex_home);
        let sid = format!("wks-api-tail-{}", uuid::Uuid::new_v4());
        codex_rollout::record_thread(&sid, &thread);
        let state = test_state();
        let first_text = |items: &[ConversationItem]| match items.first() {
            Some(ConversationItem::UserMessage { text, .. }) => text.clone(),
            _ => "not a user message".into(),
        };

        // The view: the end of the rollout, twice (the second from the cache).
        for _ in 0..2 {
            let (status, body) = request(
                state.clone(),
                get(&format!("/sessions/{sid}/conversation?limit=3")),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let v = serde_json::from_slice::<Value>(&body).unwrap();
            let items = v["items"].as_array().unwrap();
            assert_eq!(items.last().unwrap()["text"], "last");
            assert_eq!(
                v["older_omitted"], true,
                "the view says its earlier part was not read"
            );
            assert!(
                (7..12).contains(&v["seq"].as_u64().unwrap()),
                "{}",
                v["seq"]
            );
        }
        assert!(
            !state.conv.has_conversation(&sid),
            "a tail is served, never stored as the session's log"
        );

        // A handoff brief is built from the whole rollout, not the view's
        // tail: what the session was first asked is in it.
        let (status, body) = request(
            state.clone(),
            crate::daemon::api::test_support::post_json(
                &format!("/sessions/{sid}/handoff"),
                json!({ "no_persist": true }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let brief = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(
            brief["markdown"]
                .as_str()
                .unwrap()
                .contains("first-ask-7c1"),
            "the brief starts from the tail"
        );
        assert!(
            !state.conv.has_conversation(&sid),
            "reading it whole for a brief stores nothing either"
        );

        // A fork of the stopped session replays the whole rollout.
        let plan = crate::daemon::spawn::codex_fork_plan(&state.store, &state.conv, &sid, None)
            .await
            .unwrap();
        assert_eq!(plan.seed.len(), 12);
        assert_eq!(first_text(&plan.seed), "first-ask-7c1");

        // A resume seeds the whole rollout, and the view is then the log.
        crate::providers::codex::seed_resumed_log(&state.conv, &sid, &thread);
        let (_, log) = state.conv.snapshot(&sid).unwrap();
        assert_eq!(log.len(), 12);
        assert_eq!(first_text(&log), "first-ask-7c1");
        // What a fork of the resumed session (whole, or cut at a message)
        // reads is that log: the message older than the view's cut is in it.
        let plan = crate::daemon::spawn::codex_fork_plan(&state.store, &state.conv, &sid, None)
            .await
            .unwrap();
        assert_eq!(first_text(&plan.seed), "first-ask-7c1");
        // Seeding again adds nothing.
        crate::providers::codex::seed_resumed_log(&state.conv, &sid, &thread);
        assert_eq!(state.conv.snapshot(&sid).unwrap().1.len(), 12);

        match prev {
            Some(val) => std::env::set_var("CODEX_HOME", val),
            None => std::env::remove_var("CODEX_HOME"),
        }
        codex_rollout::forget_thread(&sid);
        let _ = std::fs::remove_dir_all(&codex_home);
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn get_subagent_conversation_replays_codex_child_rollout() {
        use crate::providers::codex_rollout;
        use crate::session::state::{SubagentStatus, SubagentUpdate};

        let _env = codex_rollout::codex_home_test_lock();
        let codex_home = std::env::temp_dir().join(format!(
            "claudemon-api-codex-subagent-home-{}",
            uuid::Uuid::new_v4()
        ));
        let day = codex_home
            .join("sessions")
            .join("2026")
            .join("07")
            .join("10");
        std::fs::create_dir_all(&day).unwrap();
        let agent_id = format!("child-{}", uuid::Uuid::new_v4());
        let rollout = day.join(format!("rollout-2026-07-10-{agent_id}.jsonl"));
        let lines = [
            json!({ "type": "response_item", "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "inspect this" }] } })
            .to_string(),
            json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": "child result" }] } })
            .to_string(),
        ];
        std::fs::write(&rollout, lines.join("\n")).unwrap();
        let prev = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", &codex_home);

        let state = test_state();
        state
            .store
            .register_managed("parent-codex", "/tmp/proj", "codex");
        let (status, _) = request(
            state.clone(),
            get(&format!(
                "/sessions/parent-codex/subagents/{agent_id}/conversation"
            )),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "child thread is not readable until the parent exposed it"
        );

        state.store.apply_subagent_update(
            "parent-codex",
            SubagentUpdate {
                id: agent_id.clone(),
                agent_type: Some("codex".into()),
                status: SubagentStatus::Running,
                description: Some("inspect this".into()),
                tool_use_id: None,
                model: None,
                last_tool_name: None,
                last_tool_summary: None,
            },
        );
        let (status, body) = request(
            state,
            get(&format!(
                "/sessions/parent-codex/subagents/{agent_id}/conversation"
            )),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["seq"], 2);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["text"], "inspect this");
        assert_eq!(items[1]["text"], "child result");

        match prev {
            Some(val) => std::env::set_var("CODEX_HOME", val),
            None => std::env::remove_var("CODEX_HOME"),
        }
        let _ = std::fs::remove_dir_all(&codex_home);
    }

    #[tokio::test]
    async fn get_subagent_conversation_replays_claude_child_only_for_known_parent() {
        use crate::session::{state::HookEvent, transcript};
        let root = std::env::temp_dir().join(format!("claude-api-child-{}", uuid::Uuid::new_v4()));
        let projects = root.join("projects");
        let project = projects.join("-project");
        let directory = project.join("parent-claude/subagents");
        std::fs::create_dir_all(&directory).unwrap();
        transcript::allow_root(projects);
        let main = project.join("parent-claude.jsonl");
        std::fs::write(&main, "").unwrap();
        std::fs::write(directory.join("agent-child.jsonl"),json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"Claude child result"}]}}).to_string()).unwrap();
        let state = test_state();
        state
            .store
            .register_managed("parent-claude", "/project", "claude");
        state
            .store
            .set_transport("parent-claude", crate::session::Transport::Stream);
        let url = "/sessions/parent-claude/subagents/child/conversation";
        assert_eq!(
            request(state.clone(), get(url)).await.0,
            StatusCode::NOT_FOUND
        );
        state.store.ingest(serde_json::from_value::<HookEvent>(json!({"session_id":"parent-claude","hook_event_name":"SubagentStart","cwd":"/project","agent_id":"child","agent_type":"Explore","transcript_path":main})).unwrap());
        let (status, body) = request(state.clone(), get(url)).await;
        assert_eq!(status, StatusCode::OK);
        let replay: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(replay["agent_id"], "child");
        assert_eq!(replay["items"][0]["text"], "Claude child result");
        // A reader that holds some of it is sent the rest, and told so.
        let child = directory.join("agent-child.jsonl");
        let first = std::fs::read_to_string(&child).unwrap();
        let more = first.replace("Claude child result", "and then some");
        std::fs::write(&child, format!("{first}\n{more}\n")).unwrap();
        for (since, echoed, texts) in [
            (0, true, vec!["Claude child result", "and then some"]),
            (1, true, vec!["and then some"]),
            (2, true, vec![]),
            // More than there is: another transcript, sent whole.
            (3, false, vec!["Claude child result", "and then some"]),
        ] {
            let (_, body) = request(state.clone(), get(&format!("{url}?since={since}"))).await;
            let reply: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["seq"], 2);
            assert_eq!(
                reply["since"],
                if echoed { json!(since) } else { Value::Null }
            );
            let got = reply["items"].as_array().unwrap().iter();
            assert_eq!(
                got.map(|i| i["text"].as_str().unwrap()).collect::<Vec<_>>(),
                texts
            );
        }
        state
            .store
            .register_managed("other-parent", "/project", "claude");
        assert_eq!(
            request(
                state.clone(),
                get("/sessions/other-parent/subagents/child/conversation")
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        // Even a known hook child cannot choose an arbitrary artifact path.
        state.store.ingest(serde_json::from_value::<HookEvent>(json!({"session_id":"parent-claude","hook_event_name":"SubagentStart","cwd":"/project","agent_id":"escape","agent_transcript_path":main})).unwrap());
        assert_eq!(
            request(
                state,
                get("/sessions/parent-claude/subagents/escape/conversation")
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod history_api_tests {
    use serde_json::Value;

    use crate::daemon::api::*;
    use crate::session::conversation::tests::{transcript_fixture, two_turn_rows};
    use crate::session::PendingWrite;
    use crate::session::{SessionMode, SessionState};
    use axum::body::Body;
    use tower::ServiceExt;

    fn state() -> ApiState {
        ApiState {
            store: SessionStore::new(),
            db: Db::open(crate::testtmp::db_path("history-api")).unwrap(),
            conv: ConversationStore::new(),
        }
    }

    async fn call(state: &ApiState, method: &str, uri: &str) -> (StatusCode, Value) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(if method == "POST" {
                Body::from("{}")
            } else {
                Body::empty()
            })
            .unwrap();
        let resp = router(state.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value)
    }

    /// A stopped Claude session with a history row, a transcript and a copy,
    /// whose in-memory row is gone (evicted).
    fn evicted_claude(state: &ApiState, id: &str, transcript: &str) {
        let mut s = SessionState::new(id.into(), Some("/work".into()));
        s.mode = SessionMode::Stopped;
        s.transcript_path = Some(transcript.into());
        let facts = crate::store::history::HistoryFacts::from_state(&s);
        state.db.record_history(&[(facts, true)]).unwrap();
        crate::store::history::copy_transcript(
            &state.db,
            id,
            "claude",
            std::path::Path::new(transcript),
        )
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn history_pages_and_evicted_sessions_stay_readable() {
        let state = state();
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        evicted_claude(&state, "old", &transcript);
        state.store.register_managed("live", "/w", "codex");
        let facts =
            crate::store::history::HistoryFacts::from_state(&state.store.get("live").unwrap());
        state.db.record_history(&[(facts, true)]).unwrap();

        let (status, page) = call(&state, "GET", "/history?limit=1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
        let next = page["next"].as_str().expect("a second page").to_owned();
        let (_, second) = call(&state, "GET", &format!("/history?limit=1&before={next}")).await;
        assert_eq!(second["sessions"].as_array().unwrap().len(), 1);
        assert!(second.get("next").is_none());
        let (status, _) = call(&state, "GET", "/history?before=nope").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, searched) = call(&state, "GET", "/history?cwd=/work").await;
        assert_eq!(searched["sessions"][0]["session_id"], "old");
        assert_eq!(searched["sessions"][0]["transcript_copy"], true);

        // Not resident: GET /sessions/:id answers from history.
        let (status, row) = call(&state, "GET", "/sessions/old").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["mode"], "stopped");
        assert_eq!(row["provider"], "claude");
        assert_eq!(row["history"], true);
        let (status, meta) = call(&state, "GET", "/sessions/old?summary_meta=1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(meta["mode"], "stopped");
        let (status, _) = call(&state, "GET", "/sessions/never-seen").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // The provider deleted the transcript: conversation and transcript
        // reads fall back to the daemon's copy.
        std::fs::remove_file(&transcript).unwrap();
        let (status, conversation) = call(&state, "GET", "/sessions/old/conversation").await;
        assert_eq!(status, StatusCode::OK);
        let text = conversation["items"].to_string();
        assert!(text.contains("pick this up later"), "{conversation}");
        let (status, read) = call(&state, "GET", "/sessions/old/transcript").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            read.to_string().contains("Noted where we left off."),
            "{read}"
        );
    }

    #[tokio::test]
    async fn forget_refuses_live_sessions_and_removes_everything_for_stopped_ones() {
        let state = state();
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());

        state.store.register_managed("live", "/w", "codex");
        let (status, _) = call(&state, "POST", "/sessions/live/forget").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(state.store.get("live").is_some());

        evicted_claude(&state, "done", &transcript);
        // Resident too, and stopped.
        state.store.register_managed("done", "/work", "claude");
        state
            .store
            .set_managed_mode("done", SessionMode::Stopped, PendingWrite::Keep);
        let copy = state.db.history_row("done").unwrap().unwrap().copy.unwrap();
        // A stopped ACP agent's conversation stays in memory; its lease and
        // hooks in the database.
        state.conv.push(
            "done",
            vec![
                crate::session::conversation::ConversationItem::AssistantText {
                    text: "a secret".into(),
                    message_id: None,
                    timestamp: None,
                },
            ],
        );
        let engine = crate::execution::EngineRef::default();
        state
            .db
            .claim_execution_lease("done", None, &engine)
            .unwrap();
        let mut removed = state.store.subscribe();
        let (status, body) = call(&state, "POST", "/sessions/done/forget").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["transcript_copy_removed"], true);
        assert!(state.store.get("done").is_none());
        assert!(state.db.history_row("done").unwrap().is_none());
        assert!(!std::path::Path::new(&copy.copy).exists());
        assert!(!state.conv.has_conversation("done"));
        assert!(state.db.execution_lease("done").unwrap().is_none());
        assert!(std::path::Path::new(&transcript).exists());
        let update = removed.try_recv().expect("removal is published");
        assert_eq!(update.event, "SessionRemoved");

        let (status, _) = call(&state, "POST", "/sessions/done/forget").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&state, "POST", "/sessions/..%2Fx/forget").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// Its row goes last, so the session is still in History to try again on.
    #[tokio::test]
    async fn a_copy_that_cannot_be_removed_fails_the_delete_and_can_be_tried_again() {
        let state = state();
        let id = uuid::Uuid::new_v4().to_string();
        let forget = format!("/sessions/{id}/forget");
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        evicted_claude(&state, &id, &transcript);
        let copy = state.db.history_row(&id).unwrap().unwrap().copy.unwrap();
        // A folder in its place cannot be removed as a file, whoever runs this.
        std::fs::remove_file(&copy.copy).unwrap();
        std::fs::create_dir(&copy.copy).unwrap();
        let (status, _) = call(&state, "POST", &forget).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(state.db.history_row(&id).unwrap().is_some());
        std::fs::remove_dir(&copy.copy).unwrap();
        std::fs::write(&copy.copy, "copy").unwrap();
        let (status, body) = call(&state, "POST", &forget).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!std::path::Path::new(&copy.copy).exists());
        assert!(state.db.history_row(&id).unwrap().is_none());
    }

    /// Its worktree is gone, the repository is not: the checkpoints go too,
    /// found through where another session ran, or a folder above.
    #[tokio::test]
    async fn forgetting_a_session_whose_worktree_is_gone_drops_its_checkpoints() {
        use crate::session::checkpoints::tests_support::{refs_of, Fixture};
        let fx = Fixture::new();
        let state = state();
        let history = |id: &str, cwd: &std::path::Path| {
            let mut s = SessionState::new(id.into(), cwd.to_str().map(str::to_owned));
            s.mode = SessionMode::Stopped;
            let facts = crate::store::history::HistoryFacts::from_state(&s);
            state.db.record_history(&[(facts, true)]).unwrap();
        };
        let beside = fx.root.join("beside");
        let inside = fx.top.join("ignored/inside");
        for (id, folder) in [("beside", &beside), ("inside", &inside)] {
            fx.git(&[
                "worktree",
                "add",
                "-q",
                "--detach",
                folder.to_str().unwrap(),
            ]);
            for phase in ["start", "end"] {
                let name = format!("refs/workspacer/checkpoints/{id}/1/{phase}");
                fx.git(&["update-ref", &name, "HEAD^{tree}"]);
            }
            history(id, folder);
            fx.git(&["worktree", "remove", "--force", folder.to_str().unwrap()]);
        }
        let (status, _) = call(&state, "POST", "/sessions/inside/forget").await;
        assert_eq!(status, StatusCode::OK);
        let beside = ["end", "start"].map(|p| format!("refs/workspacer/checkpoints/beside/1/{p}"));
        assert_eq!(refs_of(&fx), beside);
        history("another", &fx.top);
        let (status, _) = call(&state, "POST", "/sessions/beside/forget").await;
        assert_eq!(status, StatusCode::OK);
        assert!(refs_of(&fx).is_empty());
    }
}
