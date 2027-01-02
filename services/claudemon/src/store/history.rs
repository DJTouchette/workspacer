//! Permanent session history (docs/session-roster.md §5).
//!
//! Every session the daemon has seen working keeps its `sessions` row for good.
//! Rows used to be born only from Claude hook events, so stream and managed
//! (Codex, OpenCode, Pi, Copilot) sessions never reached SQLite at all. The
//! history recorder (`daemon::history`) now writes those rows from the
//! session-update stream through [`Db::record_history`].
//!
//! The History list reads SQLite in pages ([`Db::history_page`]), never the
//! in-memory map, which still evicts stopped sessions after seven days.
//! [`Db::forget_history`] (an explicit delete from History) is the only path
//! that removes a session row.
//!
//! Transcript copies: the provider owns its transcript and may delete it
//! (Claude Code's own cleanup). The daemon keeps a copy under
//! `<data>/transcripts/<provider>/<id>.<ext>` and records it in the
//! `transcript_copy` column as a [`CopyRecord`].

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::{CachedStatements, Db};
use crate::session::pasted::start_without_mark;
use crate::session::state::{transcript_id, Plan, SubagentInfo, Used};
use crate::session::{
    windows::{restore_persisted_model_selection, PersistedModelSelection},
    SessionMode, SessionState,
};

/// Default and maximum History page sizes.
pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 200;
/// Longest title or first prompt kept on a row. These are search and display
/// hints; the transcript stays the source of truth.
const TEXT_MAX_CHARS: usize = 500;
/// Transcripts larger than this are not copied. The original is left alone
/// and the skip is logged.
pub const MAX_COPY_BYTES: u64 = 1024 * 1024 * 1024;

/// What the recorder persists about one session, taken from its live state.
#[derive(Debug, Clone)]
pub struct HistoryFacts {
    pub id: String,
    pub cwd: String,
    pub provider: String,
    /// `None` when nothing recorded it (`SessionState::transport_assumed`).
    pub transport: Option<String>,
    pub title: Option<String>,
    pub transcript_path: Option<String>,
    /// Every one that is known to be its own, if it has several: an older
    /// engine that resumes the session puts another into `transcript_path`.
    pub transcripts: Vec<String>,
    pub config_root: Option<String>,
    pub requested: Option<PersistedModelSelection>,
    pub tool_calls: u64,
    pub user_prompts: u64,
    pub first_prompt: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
    /// When the state was this, to the full precision of its clock: decides
    /// whether a delete from History came after it.
    pub as_of: OffsetDateTime,
    pub stopped: bool,
    /// Why it stopped, when the engine stopped it (`"idle"`).
    pub stop_reason: Option<String>,
    /// How its last turn ended, as a restarted engine should read it.
    pub last_turn: Option<crate::session::state::TurnEnd>,
    /// See [`SessionState::surfaced_at`].
    pub surfaced_at: Option<i64>,
    /// `None` for Claude, whose transcript tells.
    pub used: Option<Used>,
    pub plan: Option<Plan>,
    pub subagents: Vec<SubagentInfo>,
}

/// What a session's row showed that neither its chat nor its transcript is
/// asked for.
#[derive(Debug, Default)]
pub struct Shown {
    pub used: Option<Used>,
    pub plan: Option<Plan>,
}

impl HistoryFacts {
    pub fn from_state(state: &SessionState) -> Self {
        Self {
            id: state.session_id.clone(),
            cwd: state.cwd.clone().unwrap_or_default(),
            provider: state.provider.to_string(),
            transport: (!state.transport_assumed).then(|| state.transport.to_string()),
            title: state
                .thread_name
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(clip),
            transcript_path: state.transcript_path.clone(),
            transcripts: match &state.earlier_transcripts[..] {
                [] => Vec::new(),
                own if state.may_be_anothers => own.to_vec(),
                _ => state.transcripts().cloned().collect(),
            },
            config_root: state.config_root.clone(),
            requested: state
                .requested_selection
                .clone()
                .map(PersistedModelSelection::from_selection),
            tool_calls: state.tool_calls,
            user_prompts: state.user_prompts,
            first_prompt: state.first_prompt.as_deref().and_then(clip_prompt),
            started_at: state.started_at.unix_timestamp(),
            updated_at: state.updated_at.unix_timestamp(),
            as_of: state.updated_at,
            stopped: state.mode == SessionMode::Stopped,
            stop_reason: state.stop_reason.clone(),
            last_turn: state.last_turn_on_record(),
            surfaced_at: state.surfaced_at,
            used: (state.status_line.as_ref())
                .filter(|_| !state.provider.is_claude())
                .map(Used::from),
            plan: state.plan.clone(),
            subagents: state.subagents.clone(),
        }
    }
}

/// Whether the recorder may CREATE a history row for this state, as opposed
/// to only updating one that exists. A terminal shell is registered exactly
/// like a Claude PTY spawn and never leaves `Unknown` until it stops, so a row
/// is created only for a session that has been seen in an agent mode.
pub fn agent_mode(mode: SessionMode) -> bool {
    !matches!(mode, SessionMode::Unknown | SessionMode::Stopped)
}

/// `transcript_copy` column contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyRecord {
    /// Where the copy lives (under [`Db::transcript_copies_dir`]).
    pub copy: String,
    /// The provider's own path, where a resume expects the file.
    pub original: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub copied_at: i64,
}

/// One History query.
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    pub before: Option<String>,
    pub limit: Option<usize>,
    pub q: Option<String>,
    pub cwd: Option<String>,
}

/// One History page: rows newest first and, when more remain, the cursor for
/// the next page.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub sessions: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// One history row as stored.
#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub id: String,
    pub cwd: String,
    pub name: String,
    pub provider: Option<String>,
    pub transport: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub requested_model: Option<String>,
    pub requested_identity: Option<String>,
    pub requested_window: Option<i64>,
    pub transcript_path: Option<String>,
    pub earlier_transcripts: Vec<String>,
    /// See [`SessionState::may_be_anothers`].
    pub may_be_anothers: bool,
    pub config_root: Option<String>,
    pub created_at: i64,
    pub last_event_at: i64,
    pub ended_at: Option<i64>,
    /// Why this engine run stopped it (`"idle"`), as on the live row, so it
    /// is still told apart from an ended one once evicted from memory. `None`
    /// is an end, or not known: a stop from before the engine started (see
    /// [`Db::forget_stop_reasons`]) or before the column existed.
    pub stop_reason: Option<String>,
    pub tool_calls: u64,
    pub user_prompts: u64,
    pub first_prompt: Option<String>,
    pub copy: Option<CopyRecord>,
    /// How its last turn ended is on record.
    pub had_turn: bool,
}

impl HistoryRow {
    /// Whether something says that it was used. Not all that were do: a Codex
    /// session's prompts are not counted.
    pub fn was_used(&self) -> bool {
        let named = self.first_prompt.is_some() || self.title.is_some();
        named
            || self.user_prompts > 0
            || self.tool_calls > 0
            || self.copy.is_some()
            || self.had_turn
    }

    /// Hook-born rows predate the provider column; only Claude fires hooks.
    pub fn provider(&self) -> &str {
        self.provider.as_deref().unwrap_or("claude")
    }

    pub fn transport(&self) -> &str {
        self.transport.as_deref().unwrap_or("pty")
    }

    /// The JSON the API serves: snake_case like every other claudemon row, a
    /// stopped `mode` (history rows carry no liveness; callers merge live state
    /// themselves), RFC 3339 `updated_at`/`started_at` like `/sessions`, and
    /// epoch-second `created_at`/`last_event_at`/`ended_at`.
    pub fn to_json(&self) -> Value {
        let selection = restore_persisted_model_selection(
            self.requested_identity.as_deref(),
            self.requested_window,
            self.requested_model.as_deref(),
        );
        json!({
            "session_id": self.id,
            "cwd": (!self.cwd.is_empty()).then_some(&self.cwd),
            "name": self.name,
            "mode": "stopped",
            "provider": self.provider(),
            "transport": self.transport(),
            "transport_assumed": self.transport.is_none(),
            "title": self.title,
            "model": self.model,
            "requested_model": self.requested_model,
            "requested_selection": selection,
            "transcript_path": self.transcript_path,
            "config_root": self.config_root,
            "started_at": rfc3339(self.created_at),
            "updated_at": rfc3339(self.last_event_at),
            "created_at": self.created_at,
            "last_event_at": self.last_event_at,
            "ended_at": self.ended_at,
            "stop_reason": self.stop_reason,
            "tool_calls": self.tool_calls,
            "user_prompts": self.user_prompts,
            // An old Claude session recorded its launch preamble as its
            // first prompt; show what the user typed, or nothing.
            "first_prompt": self.first_prompt.as_deref().and_then(|prompt| {
                crate::session::launch_preamble::visible_prompt(&self.id, prompt)
            }),
            "transcript_copy": self.copy.as_ref().is_some_and(|c| Path::new(&c.copy).is_file()),
            "history": true,
        })
    }
}

fn rfc3339(unix: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(unix)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

fn clip(text: &str) -> String {
    text.chars().take(TEXT_MAX_CHARS).collect()
}

/// Truncate a prompt for the `first_prompt` column.
pub(crate) fn clip_prompt(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| clip(text))
}

/// `"<last_event_at>:<id>"`. Opaque to callers; `:` never occurs in a valid id.
fn cursor(ts: i64, id: &str) -> String {
    format!("{ts}:{id}")
}

fn parse_cursor(raw: &str) -> Result<(i64, String)> {
    let Some((ts, id)) = raw.split_once(':') else {
        bail!("invalid history cursor");
    };
    let ts: i64 = ts
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid history cursor"))?;
    if !crate::daemon::api::valid_session_id(id) {
        bail!("invalid history cursor");
    }
    Ok((ts, id.to_owned()))
}

const ROW_COLUMNS: &str = "s.id, s.cwd, s.name, s.provider, s.transport, s.title, s.model,
    s.requested_model, s.requested_model_identity, s.requested_context_window,
    s.transcript_path, s.config_root, s.created_at, s.last_event_at, s.ended_at,
    s.tool_call_count,
    MAX(COALESCE(s.user_prompt_count, 0),
        (SELECT COUNT(*) FROM events e
          WHERE e.session_id = s.id AND e.event_type = 'UserPromptSubmit')),
    s.first_prompt, s.transcript_copy, s.stop_reason, s.last_turn IS NOT NULL,
    s.earlier_transcripts";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryRow> {
    let text = |i: usize| -> rusqlite::Result<Option<String>> {
        Ok(match r.get_ref(i)? {
            rusqlite::types::ValueRef::Text(v) => std::str::from_utf8(v)
                .ok()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            _ => None,
        })
    };
    let int = |i: usize| -> rusqlite::Result<Option<i64>> {
        Ok(match r.get_ref(i)? {
            rusqlite::types::ValueRef::Integer(v) => Some(v),
            _ => None,
        })
    };
    Ok(HistoryRow {
        id: r.get(0)?,
        cwd: text(1)?.unwrap_or_default(),
        name: text(2)?.unwrap_or_default(),
        provider: text(3)?,
        transport: text(4)?,
        title: text(5)?,
        model: text(6)?,
        requested_model: text(7)?,
        requested_identity: text(8)?,
        requested_window: int(9)?,
        transcript_path: text(10)?,
        // `Some("")` is the default account, a known answer.
        config_root: match r.get_ref(11)? {
            rusqlite::types::ValueRef::Text(v) => std::str::from_utf8(v)
                .ok()
                .map(crate::session::account_usage::normalize_root),
            _ => None,
        },
        created_at: int(12)?.unwrap_or(0),
        last_event_at: int(13)?.unwrap_or(0),
        ended_at: int(14)?,
        tool_calls: int(15)?.unwrap_or(0).max(0) as u64,
        user_prompts: int(16)?.unwrap_or(0).max(0) as u64,
        first_prompt: text(17)?.map(|prompt| start_without_mark(&prompt).into_owned()),
        copy: text(18)?.and_then(|raw| serde_json::from_str(&raw).ok()),
        stop_reason: text(19)?,
        had_turn: r.get(20)?,
        may_be_anothers: may_be_anothers(text(21)?, text(10)?.as_deref()),
        earlier_transcripts: earlier_in(text(21)?, text(10)?.as_deref()),
    })
}

/// What a row's `earlier_transcripts` says of those but `now`, its
/// `transcript_path`.
pub(super) fn earlier_in(all: Option<String>, now: Option<&str>) -> Vec<String> {
    let all = all.and_then(|raw| serde_json::from_str(&raw).ok());
    crate::session::state::all_but(all.unwrap_or_default(), now)
}

/// Whether an engine without such a list put `now` there: the list lacks it.
pub(super) fn may_be_anothers(all: Option<String>, now: Option<&str>) -> bool {
    let all: Option<Vec<String>> = all.and_then(|raw| serde_json::from_str(&raw).ok());
    let now = now.and_then(transcript_id);
    now.is_some() && all.is_some_and(|all| all.iter().all(|path| transcript_id(path) != now))
}

/// Shared `SET` list for a recorder write. `?1` is the id; the remaining
/// placeholders follow the order in [`Db::record_history`].
const RECORD_SET: &str = "
    last_event_at = MAX(sessions.last_event_at, ?11),
    cwd = CASE WHEN sessions.cwd = '' THEN ?2 ELSE sessions.cwd END,
    provider = ?3,
    transport = COALESCE(?4, sessions.transport),
    title = COALESCE(?5, sessions.title),
    transcript_path = COALESCE(?6, sessions.transcript_path),
    config_root = COALESCE(sessions.config_root, ?7),
    requested_model = CASE WHEN ?9 IS NOT NULL THEN ?8 ELSE sessions.requested_model END,
    requested_model_identity = CASE WHEN ?9 IS NOT NULL THEN ?9
        ELSE sessions.requested_model_identity END,
    requested_context_window = CASE WHEN ?9 IS NOT NULL THEN ?10
        ELSE sessions.requested_context_window END,
    tool_call_count = MAX(COALESCE(sessions.tool_call_count, 0), ?12),
    user_prompt_count = MAX(COALESCE(sessions.user_prompt_count, 0), ?13),
    first_prompt = COALESCE(sessions.first_prompt, ?17),
    ended_at = CASE WHEN ?14 THEN COALESCE(sessions.ended_at, ?11) ELSE NULL END,
    stop_reason = CASE WHEN ?14 THEN ?18 ELSE NULL END,
    last_turn = ?19,
    surfaced_at = COALESCE(?20, sessions.surfaced_at),
    used = COALESCE(?21, sessions.used),
    plan = COALESCE(?22, sessions.plan),
    subagents = COALESCE(?23, sessions.subagents),
    earlier_transcripts = COALESCE(?24, sessions.earlier_transcripts)";

impl Db {
    /// Begin the list of the Claude sessions that an engine without one left in
    /// another transcript than their first. It did that with whoever was cleared
    /// in their folder, so the other one is listed only for a session that was
    /// alone there and whose first conversation ended before.
    pub fn list_transcripts(&self) -> Result<()> {
        /// Taken apart once: each session is held against all of them.
        struct Transcript {
            path: String,
            id: Option<String>,
            folder: Option<PathBuf>,
        }
        impl From<String> for Transcript {
            fn from(path: String) -> Self {
                Self {
                    id: transcript_id(&path).map(str::to_owned),
                    folder: Path::new(&path).parent().map(Path::to_owned),
                    path,
                }
            }
        }
        struct Session {
            id: String,
            now: Transcript,
            cwd: String,
            from: i64,
            last: i64,
            /// It may still run without one.
            ended: Option<i64>,
            has_list: bool,
        }
        struct Hook {
            session: String,
            at: i64,
            ends: bool,
            of: Transcript,
        }
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let tx = guard.transaction()?;
        let sessions = tx
            .prepare(
                "SELECT id, transcript_path, cwd, created_at, last_event_at, ended_at,
                        earlier_transcripts IS NOT NULL
                   FROM sessions
                  WHERE COALESCE(provider, '') IN ('', 'claude') AND transcript_path <> ''",
            )?
            .query_map([], |r| {
                Ok(Session {
                    id: r.get(0)?,
                    now: r.get::<_, String>(1)?.into(),
                    cwd: r.get(2)?,
                    from: r.get(3)?,
                    last: r.get(4)?,
                    ended: r.get(5)?,
                    has_list: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let is_first = |s: &Session| s.now.id.as_ref() == Some(&s.id);
        if sessions.iter().all(|s| s.has_list || is_first(s)) {
            return Ok(());
        }
        let hooks = tx
            .prepare(
                "SELECT session_id, timestamp, event_type = 'SessionEnd',
                        json_extract(payload_json, '$.transcript_path') AS path
                   FROM events
                  WHERE event_type IN ('SessionStart', 'SessionEnd') AND json_valid(payload_json)
                    AND path <> ''
                  ORDER BY id",
            )?
            .query_map([], |r| {
                Ok(Hook {
                    session: r.get(0)?,
                    at: r.get(1)?,
                    ends: r.get(2)?,
                    of: r.get::<_, String>(3)?.into(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for s in sessions.iter().filter(|s| !s.has_list && !is_first(s)) {
            let own = Path::new(&s.now.path).with_file_name(format!("{}.jsonl", s.id));
            let in_first = |hook: &Hook| hook.of.id.as_ref() == Some(&s.id);
            let own_hooks = hooks.iter().filter(|hook| hook.session == s.id);
            // Claude does not always take the session's id.
            if !own_hooks.clone().any(in_first) && !own.is_file() {
                continue;
            }
            let left_first = own_hooks
                .take_while(|hook| in_first(hook))
                .last()
                .is_some_and(|hook| hook.ends);
            let could_be = |other: &Session| {
                let then = other.from <= s.last && other.ended.is_none_or(|end| end >= s.from);
                let was_there = then && (other.cwd == s.cwd || other.now.folder == s.now.folder);
                other.id != s.id && (was_there || other.now.id == s.now.id)
            };
            let of_another = |hook: &Hook| {
                (s.from..=s.last).contains(&hook.at)
                    && !in_first(hook)
                    && hook.of.id != s.now.id
                    && hook.of.folder == s.now.folder
            };
            let is_its =
                left_first && !sessions.iter().any(could_be) && !hooks.iter().any(of_another);
            let mut list = vec![own.to_string_lossy().into_owned()];
            list.extend(is_its.then(|| s.now.path.clone()));
            tx.execute_cached(
                "UPDATE sessions SET earlier_transcripts = ?2 WHERE id = ?1",
                params![s.id, serde_json::to_string(&list)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Whether the session `id`, which still runs, went on in the transcript at
    /// `path` itself: its hooks named that one right after they ended its
    /// first, and nobody else in that folder ended one then.
    pub fn went_on_itself(&self, id: &str, path: &str) -> Result<bool> {
        /// The next one begins at once.
        const JUST_BEFORE_SECS: i64 = 10;
        let guard = self.conn.lock().expect("db mutex poisoned");
        let hooks = guard
            .prepare(
                "SELECT session_id = ?1, timestamp, event_type = 'SessionEnd',
                        json_extract(payload_json, '$.transcript_path') AS path
                   FROM events
                  WHERE event_type IN ('SessionStart', 'SessionEnd') AND json_valid(payload_json)
                    AND path <> ''
                  ORDER BY id",
            )?
            .query_map([id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<(bool, i64, bool, String)>>>()?;
        let is_first = |path: &str| transcript_id(path) == Some(id);
        let folder = |path: &str| Path::new(path).parent().map(Path::to_owned);
        let mut own = hooks.iter().filter(|hook| hook.0).peekable();
        let mut left = None;
        while let Some(hook) = own.next_if(|hook| is_first(&hook.3)) {
            left = hook.2.then_some(hook.1);
        }
        let (Some(left), Some((_, began, _, other))) = (left, own.next()) else {
            return Ok(false);
        };
        let mut others = hooks.iter().filter(|hook| !hook.0 && hook.2);
        Ok(transcript_id(other) == transcript_id(path)
            && began - left <= JUST_BEFORE_SECS
            && !others.any(|(_, at, _, path)| {
                (began - JUST_BEFORE_SECS..=*began).contains(at) && folder(path) == folder(other)
            }))
    }

    /// The transcript of another session that an engine without such a list put
    /// the session `id` in, now that its hooks told that it never left its
    /// first, and whether anything says whose it is. `its` are its own.
    pub fn was_put_in(&self, id: &str, its: &[String]) -> Result<Option<(String, bool)>> {
        let Some(first) = its.first().and_then(|path| transcript_id(path)) else {
            return Ok(None);
        };
        let its: Vec<_> = its.iter().filter_map(|path| transcript_id(path)).collect();
        let found = {
            let guard = self.conn.lock().expect("db mutex poisoned");
            let starts = guard
                .prepare(
                    "SELECT id, json_extract(payload_json, '$.transcript_path') FROM events
                      WHERE session_id = ?1 AND event_type = 'SessionStart'
                        AND json_valid(payload_json)
                      ORDER BY id DESC",
                )?
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, Option<String>)>>>()?;
            // Where it began in a transcript itself, hooks of that one follow.
            // A Claude that only ends may have found nothing to resume.
            let mut stays = guard.prepare(
                "SELECT EXISTS (SELECT 1 FROM events
                  WHERE session_id = ?1 AND id > ?2 AND id < ?3
                    AND event_type NOT IN ('SessionStart', 'SessionEnd')
                    AND instr(json_extract(payload_json, '$.transcript_path'), ?4)
                    AND json_valid(payload_json))",
            )?;
            let (mut next, mut found) = (i64::MAX, None);
            for (at, path) in starts {
                let path = path.filter(|path| {
                    transcript_id(path).is_some_and(|conversation| !its.contains(&conversation))
                });
                if path.is_some() && stays.query_row(params![id, at, next, first], |r| r.get(0))? {
                    found = path;
                    break;
                }
                next = at;
            }
            found
        };
        let Some(path) = found else {
            return Ok(None);
        };
        let is_known = self.is_anothers(id, &path)?;
        Ok(Some((path, is_known)))
    }

    /// Whether anything says that the transcript at `path` is of another session
    /// than `id`: it has its id, or its row or a hook of it names the file.
    pub fn is_anothers(&self, id: &str, path: &str) -> Result<bool> {
        let Some(conversation) = transcript_id(path) else {
            return Ok(false);
        };
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut named = guard.prepare(
            "SELECT transcript_path FROM sessions
              WHERE id <> ?1 AND instr(transcript_path, ?2)
             UNION
             SELECT json_extract(payload_json, '$.transcript_path') FROM events
              WHERE session_id <> ?1 AND instr(payload_json, ?2) AND json_valid(payload_json)
             UNION
             SELECT id FROM sessions WHERE id <> ?1 AND id = ?2",
        )?;
        let mut named = named.query([id, conversation])?;
        while let Some(row) = named.next()? {
            let path: Option<String> = row.get(0)?;
            if path.as_deref().and_then(transcript_id) == Some(conversation) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Directory holding transcript copies: `<db dir>/transcripts`. Asking
    /// for it also lets transcript readers open files inside it
    /// (`transcript::allow_copy_root`).
    pub fn transcript_copies_dir(&self) -> PathBuf {
        let dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
            .join("transcripts");
        crate::session::transcript::allow_copy_root(dir.clone());
        dir
    }

    /// Persist recorder facts in one transaction. `create` says, per fact,
    /// whether a missing row may be inserted (see [`agent_mode`]); otherwise
    /// only an existing row is updated. Facts from before their session was
    /// deleted from History are left out.
    pub fn record_history(&self, facts: &[(HistoryFacts, bool)]) -> Result<()> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let tx = guard.transaction()?;
        let forgotten = self.forgotten.lock().expect("forgotten mutex poisoned");
        for (f, create) in facts {
            if forgotten.covers(&f.id, f.as_of) {
                continue;
            }
            record_one(&tx, f, *create)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// What a session's chat says it was used for, never less than its row
    /// says. Only a row that is there, and whose driver does not count.
    pub fn raise_use(&self, id: &str, used: &crate::session::evidence::SessionUse) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.prepare_cached(
            "UPDATE sessions SET
                user_prompt_count = MAX(COALESCE(user_prompt_count, 0), ?2),
                tool_call_count = MAX(COALESCE(tool_call_count, 0), ?3),
                first_prompt = COALESCE(first_prompt, ?4)
              WHERE id = ?1 AND COALESCE(provider, 'claude') <> 'claude'",
        )?
        .execute(params![
            id,
            used.prompts as i64,
            used.tool_calls as i64,
            used.first_prompt.as_deref().and_then(clip_prompt)
        ])?;
        Ok(())
    }

    /// The sessions of any agent but Claude whose first prompt is not known.
    pub fn never_prompted(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut found = conn.prepare_cached(
            "SELECT id FROM sessions
              WHERE first_prompt IS NULL AND COALESCE(provider, 'claude') <> 'claude'",
        )?;
        let ids = found.query_map([], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// One History page, newest first by last activity.
    pub fn history_page(&self, query: &HistoryQuery) -> Result<HistoryPage> {
        let (rows, next) = self.history_query(query)?;
        Ok(HistoryPage {
            sessions: rows.iter().map(HistoryRow::to_json).collect(),
            next,
        })
    }

    /// Rows newest first, from the cursor `before` (a page's `next`), and
    /// the cursor for the page after them when more remain.
    pub fn history_rows(
        &self,
        before: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<HistoryRow>, Option<String>)> {
        self.history_query(&HistoryQuery {
            before: before.map(str::to_owned),
            limit: Some(limit),
            q: None,
            cwd: None,
        })
    }

    fn history_query(&self, query: &HistoryQuery) -> Result<(Vec<HistoryRow>, Option<String>)> {
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let before = query.before.as_deref().map(parse_cursor).transpose()?;
        let needle = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let cwd = query.cwd.as_deref().filter(|c| !c.is_empty());
        let guard = self.conn.lock().expect("db mutex poisoned");
        let sql = format!(
            "SELECT {ROW_COLUMNS} FROM sessions s
              WHERE (?1 IS NULL OR s.last_event_at < ?1
                     OR (s.last_event_at = ?1 AND s.id < ?2))
                AND (?3 IS NULL OR s.cwd = ?3)
                AND (?4 IS NULL OR instr(lower(
                        s.id || ' ' || s.cwd || ' ' || COALESCE(s.name, '') || ' '
                        || COALESCE(s.title, '') || ' ' || COALESCE(s.first_prompt, '')),
                     ?4) > 0)
              ORDER BY s.last_event_at DESC, s.id DESC
              LIMIT ?5"
        );
        let mut stmt = guard.prepare_cached(&sql)?;
        let mut rows = stmt
            .query_map(
                params![
                    before.as_ref().map(|(ts, _)| *ts),
                    before.as_ref().map(|(_, id)| id.as_str()),
                    cwd,
                    needle,
                    (limit + 1) as i64
                ],
                row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = more
            .then(|| rows.last().map(|r| cursor(r.last_event_at, &r.id)))
            .flatten();
        Ok((rows, next))
    }

    /// Every id History knows a conversation by: each row's own, and the
    /// provider's where its transcript is named otherwise.
    pub fn history_ids(&self) -> Result<std::collections::HashSet<String>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut rows = guard.prepare_cached("SELECT id, transcript_path FROM sessions")?;
        let mut ids = std::collections::HashSet::new();
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            ids.insert(row.get(0)?);
            let path: Option<String> = row.get(1)?;
            ids.extend(
                path.as_deref()
                    .and_then(|path| Path::new(path).file_stem()?.to_str().map(str::to_owned)),
            );
        }
        Ok(ids)
    }

    /// One session's history row, if it has one.
    pub fn history_row(&self, id: &str) -> Result<Option<HistoryRow>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let sql = format!("SELECT {ROW_COLUMNS} FROM sessions s WHERE s.id = ?1");
        Ok(guard.query_row_cached(&sql, [id], row).optional()?)
    }

    pub fn shown(&self, id: &str) -> Result<Shown> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let sql = "SELECT used, plan FROM sessions WHERE id = ?1";
        let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
        let row: Option<(Option<String>, Option<String>)> =
            guard.query_row_cached(sql, [id], read).optional()?;
        let (used, plan) = row.unwrap_or_default();
        Ok(Shown {
            used: used.and_then(|json| serde_json::from_str(&json).ok()),
            plan: plan.and_then(|json| serde_json::from_str(&json).ok()),
        })
    }

    /// Delete a session from History: its row and everything kept about it, in
    /// one transaction. Returns the deleted row so the caller can remove the
    /// transcript copy. The only way a session row is ever deleted.
    ///
    /// The recorder and the hook writer run behind the live state, so either
    /// can still hold a write from before this: it is refused from here on,
    /// even when there was no row yet.
    pub fn forget_history(&self, id: &str) -> Result<Option<HistoryRow>> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let deleted = self.delete_session(&mut guard, id);
        // The log holds older versions of the pages.
        if let Err(err) = super::compact::truncate_log(&guard) {
            tracing::warn!(?err, "emptying the database log after a delete failed");
        }
        deleted
    }

    fn delete_session(&self, conn: &mut Connection, id: &str) -> Result<Option<HistoryRow>> {
        let tx = conn.transaction()?;
        let sql = format!("SELECT {ROW_COLUMNS} FROM sessions s WHERE s.id = ?1");
        let found = tx.query_row_cached(&sql, [id], row).optional()?;
        tx.execute_cached("DELETE FROM events WHERE session_id = ?1", [id])?;
        tx.execute_cached("DELETE FROM sessions WHERE id = ?1", [id])?;
        // These can be there without a row: they are written before it.
        for table in [
            "launch_preambles",
            "decisions",
            "reactions",
            "execution_leases",
            "begun_deletes",
            "unsent",
        ] {
            tx.execute_cached(&format!("DELETE FROM {table} WHERE session_id = ?1"), [id])?;
        }
        // The trigger did if there was a row; a chat can be there without one.
        tx.execute_cached(
            "INSERT OR IGNORE INTO deleted_sessions (session_id) VALUES (?1)",
            [id],
        )?;
        tx.commit()?;
        // Still under the connection's lock: no write comes in between.
        self.forgotten
            .lock()
            .expect("forgotten mutex poisoned")
            .note(id, OffsetDateTime::now_utc());
        Ok(found)
    }

    /// The saved chat of `id` goes next and its row last. Until then this
    /// note is what finishes the delete after a crash. An error means nothing
    /// may be deleted: the row could not be either.
    pub fn begin_delete(&self, id: &str) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        guard.execute_cached(
            "INSERT OR REPLACE INTO begun_deletes (session_id, last_event_at)
             VALUES (?1, (SELECT last_event_at FROM sessions WHERE id = ?1))",
            [id],
        )?;
        Ok(())
    }

    /// The delete of `id` was refused before anything of it was gone.
    pub fn call_off_delete(&self, id: &str) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        guard.execute_cached("DELETE FROM begun_deletes WHERE session_id = ?1", [id])?;
        Ok(())
    }

    /// Finish the deletes a crash cut off, before any session is listed. One
    /// whose session was used since (by an older engine, which knows of no
    /// such note) is called off instead.
    pub fn finish_deletes(&self) -> Result<usize> {
        let ids: Vec<String> = {
            let guard = self.conn.lock().expect("db mutex poisoned");
            guard.execute_cached(
                "DELETE FROM begun_deletes WHERE EXISTS (SELECT 1 FROM sessions s
                 WHERE s.id = session_id AND s.last_event_at IS NOT begun_deletes.last_event_at)",
                [],
            )?;
            let mut stmt = guard.prepare_cached("SELECT session_id FROM begun_deletes")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in &ids {
            self.forget_history(id)?;
        }
        Ok(ids.len())
    }

    /// The sessions deleted from History whose saved chat may still be there:
    /// by this engine, or by an older one that knows of no chats.
    pub fn deleted_sessions(&self) -> Result<Vec<String>> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = guard.prepare_cached("SELECT session_id FROM deleted_sessions")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Their chats are gone.
    pub fn clear_deleted_sessions(&self, sessions: &[String]) -> Result<()> {
        let mut guard = self.conn.lock().expect("db mutex poisoned");
        let tx = guard.transaction()?;
        for session in sessions {
            tx.execute_cached(
                "DELETE FROM deleted_sessions WHERE session_id = ?1",
                [session],
            )?;
        }
        Ok(tx.commit()?)
    }

    /// Forget why every session stopped. Called as an engine starts, before
    /// it writes any row: a stop reason lets a message resume the session,
    /// and it holds only for the engine run that stopped it (hydration
    /// restores none either). It also drops one left behind by an older
    /// binary, which ran and ended the session without knowing the column.
    pub fn forget_stop_reasons(&self) -> Result<usize> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        Ok(guard.execute_cached(
            "UPDATE sessions SET stop_reason = NULL WHERE stop_reason IS NOT NULL",
            [],
        )?)
    }

    /// End a session its idle shutdown left resumable, or one whose last turn
    /// failed or was cut off: its row no longer says so. Whether it did.
    pub fn end_idle_stopped(&self, id: &str) -> Result<bool> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        Ok(guard.execute_cached(
            "UPDATE sessions SET stop_reason = NULL,
                last_turn = CASE WHEN json_extract(last_turn, '$.outcome')
                    IN ('finished', 'stopped') THEN last_turn END
              WHERE id = ?1 AND (stop_reason IS NOT NULL OR json_extract(last_turn, '$.outcome')
                NOT IN ('finished', 'stopped'))",
            [id],
        )? > 0)
    }

    /// Record (or replace) a session's transcript copy.
    /// `false` when the session has no row (any more).
    pub fn set_transcript_copy(&self, id: &str, record: &CopyRecord) -> Result<bool> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        let rows = guard.execute_cached(
            "UPDATE sessions SET transcript_copy = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(record)?],
        )?;
        Ok(rows > 0)
    }

    /// Remember a transcript path learned outside hooks (stream sessions
    /// discover theirs), without replacing one a hook already recorded.
    pub fn note_transcript_path(&self, id: &str, path: &str) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        guard.execute_cached(
            "UPDATE sessions SET transcript_path = ?2 WHERE id = ?1 AND transcript_path IS NULL",
            params![id, path],
        )?;
        Ok(())
    }

    /// The session goes on on another Claude account: the one time its
    /// `config_root` changes (every other write keeps the first).
    pub fn move_account(&self, id: &str, root: &str, transcript: &str) -> Result<()> {
        let guard = self.conn.lock().expect("db mutex poisoned");
        guard.execute_cached(
            "UPDATE sessions SET config_root = ?2, transcript_path = ?3 WHERE id = ?1",
            params![
                id,
                crate::session::account_usage::root_to_store(root),
                transcript
            ],
        )?;
        Ok(())
    }
}

fn as_json(value: Option<&impl serde::Serialize>) -> Option<String> {
    value.and_then(|value| serde_json::to_string(value).ok())
}

fn record_one(tx: &Connection, f: &HistoryFacts, create: bool) -> Result<()> {
    let requested_model = f.requested.as_ref().map(|s| s.legacy_model.as_str());
    let identity = f.requested.as_ref().map(|s| s.selection.model.as_str());
    let window = f
        .requested
        .as_ref()
        .and_then(|s| s.selection.context_window)
        .map(|w| w as i64);
    let values = params![
        f.id,
        f.cwd,
        f.provider,
        f.transport,
        f.title,
        f.transcript_path,
        f.config_root
            .as_deref()
            .map(crate::session::account_usage::root_to_store),
        requested_model,
        identity,
        window,
        f.updated_at,
        f.tool_calls as i64,
        f.user_prompts as i64,
        f.stopped,
        f.started_at,
        super::derive_name_from_cwd(&f.cwd),
        f.first_prompt,
        f.stop_reason,
        as_json(f.last_turn.as_ref()),
        f.surfaced_at,
        as_json(f.used.as_ref()),
        as_json(f.plan.as_ref()),
        as_json((!f.subagents.is_empty()).then_some(&f.subagents)),
        as_json((!f.transcripts.is_empty()).then_some(&f.transcripts)),
    ];
    if create {
        tx.execute_cached(
            &format!(
                "INSERT INTO sessions (
                    id, name, project, cwd, worktree_path, state, created_at, last_event_at,
                    tool_call_count, provider, transport, title, transcript_path, config_root,
                    requested_model, requested_model_identity, requested_context_window,
                    user_prompt_count, first_prompt, ended_at, stop_reason, last_turn,
                    surfaced_at, used, plan, subagents, earlier_transcripts
                 ) VALUES (?1, ?16, ?16, ?2, ?2, 'working', ?15, ?11, ?12, ?3, ?4, ?5, ?6, ?7,
                           ?8, ?9, ?10, ?13, ?17, CASE WHEN ?14 THEN ?11 ELSE NULL END,
                           CASE WHEN ?14 THEN ?18 ELSE NULL END, ?19, ?20,
                           ?21, ?22, ?23, ?24)
                 ON CONFLICT(id) DO UPDATE SET {RECORD_SET}"
            ),
            values,
        )?;
    } else {
        tx.execute_cached(
            &format!(
                "UPDATE sessions SET {} WHERE id = ?1 AND (?15 IS NOT NULL OR ?16 IS NOT NULL)",
                RECORD_SET.replace("sessions.", "")
            ),
            values,
        )?;
    }
    Ok(())
}

// --- transcript copies ------------------------------------------------------

/// Path-safe single segment (`provider`, file extension).
fn segment(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    if clean.is_empty() {
        fallback.to_owned()
    } else {
        clean
    }
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Copy `original` into the copy store if it changed since the recorded copy.
/// Blocking; run it on the blocking pool. Returns the new record when a copy
/// was written, `None` when nothing changed (or the session has no row).
///
/// A transcript mostly grows at its end, so a copy that is still the
/// beginning of the original only gets the rest appended
/// ([`append_to_copy`]). Any other is replaced whole.
pub fn copy_transcript(
    db: &Db,
    id: &str,
    provider: &str,
    original: &Path,
) -> Result<Option<CopyRecord>> {
    if !crate::daemon::api::valid_session_id(id) {
        bail!("invalid session id");
    }
    let Some(existing) = db.history_row(id)? else {
        return Ok(None);
    };
    let meta = std::fs::metadata(original)?;
    if !meta.is_file() {
        bail!("transcript is not a file");
    }
    if meta.len() > MAX_COPY_BYTES {
        tracing::warn!(session = %id, size = meta.len(), "transcript too large to copy");
        return Ok(None);
    }
    let mtime = mtime_ms(&meta);
    let original_text = original.to_string_lossy().into_owned();
    if let Some(prior) = &existing.copy {
        if prior.size == meta.len()
            && prior.mtime_ms == mtime
            && prior.original == original_text
            // One that lost its end in a power cut is not up to date.
            && std::fs::metadata(&prior.copy).is_ok_and(|c| c.is_file() && c.len() == prior.size)
        {
            return Ok(None);
        }
    }
    let ext = original
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| segment(e, "jsonl"))
        .unwrap_or_else(|| "jsonl".into());
    let dir = db
        .transcript_copies_dir()
        .join(segment(provider, "unknown"));
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("{id}.{ext}"));
    let tmp = dir.join(format!(".{id}.{ext}.tmp"));
    let same_file = existing.copy.as_ref().is_some_and(|prior| {
        prior.original == original_text && Path::new(&prior.copy) == dest.as_path()
    });
    let appended = if same_file {
        append_to_copy(original, &dest)?
    } else {
        None
    };
    let (size, mtime) = match appended {
        Some(done) => done,
        None => {
            // The transcript can grow while it is read: what was written is
            // the size, and the time from before the read makes the next
            // sweep look again.
            let written = match std::fs::copy(original, &tmp) {
                Ok(written) => written,
                Err(err) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err.into());
                }
            };
            std::fs::rename(&tmp, &dest)?;
            (written, mtime)
        }
    };
    let record = CopyRecord {
        copy: dest.to_string_lossy().into_owned(),
        original: original_text,
        size,
        mtime_ms: mtime,
        copied_at: OffsetDateTime::now_utc().unix_timestamp(),
    };
    if !db.set_transcript_copy(id, &record)? {
        // Deleted from History while it was copied.
        remove_copy(db, &record)?;
        return Ok(None);
    }
    Ok(Some(record))
}

/// How much of the two files [`append_to_copy`] compares at a time.
const COMPARE_BYTES: usize = 256 * 1024;

/// Bring `copy` up to date by appending what `original` has after it, when
/// the whole of `copy` is the beginning of `original`. Returns the size it
/// has then and the original's modification time (from before the read), or
/// `None` when only a whole copy will do.
///
/// Every byte is compared, not only the last few: a transcript rewritten
/// further up can end just as it did. That also makes what is recorded about
/// the copy irrelevant here. An append is not atomic, but one that was cut
/// short left the beginning of the original too, and the next goes on from
/// there; anything else a crash can leave does not match and is replaced.
fn append_to_copy(original: &Path, copy: &Path) -> std::io::Result<Option<(u64, i64)>> {
    use std::io::{Read, Seek, SeekFrom};
    // Never write through a link.
    if !std::fs::symlink_metadata(copy).is_ok_and(|meta| meta.is_file()) {
        return Ok(None);
    }
    let mut source = std::fs::File::open(original)?;
    let meta = source.metadata()?;
    let Ok(mut target) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(copy)
    else {
        return Ok(None);
    };
    let have = target.metadata()?.len();
    let Some(missing) = meta.len().checked_sub(have) else {
        return Ok(None);
    };
    let (mut ours, mut theirs) = (vec![0; COMPARE_BYTES], vec![0; COMPARE_BYTES]);
    let mut left = have;
    while left > 0 {
        let n = left.min(COMPARE_BYTES as u64) as usize;
        let read = target
            .read_exact(&mut ours[..n])
            .and_then(|()| source.read_exact(&mut theirs[..n]));
        // Either file changing underneath is a reason to start over.
        if read.is_err() || ours[..n] != theirs[..n] {
            return Ok(None);
        }
        left -= n as u64;
    }
    if missing > 0 {
        source.seek(SeekFrom::Start(have))?;
        target.seek(SeekFrom::Start(have))?;
        let written = std::io::copy(&mut (&mut source).take(missing), &mut target)
            // The only good copy was just written to in place: it is on disk
            // before the row says so.
            .and_then(|written| target.sync_data().map(|()| written));
        match written {
            Ok(written) if written == missing => {}
            // Cut short: the original shrank, or the disk is full. Put the
            // copy back as it was.
            other => {
                target.set_len(have)?;
                return other.map(|_| None);
            }
        }
    }
    Ok(Some((meta.len(), mtime_ms(&meta))))
}

/// Whether `copy` is a file inside this database's copy store. A row's
/// recorded copy path is only trusted when it is.
fn inside_copies(db: &Db, copy: &Path) -> bool {
    let (Ok(root), Ok(copy)) = (
        std::fs::canonicalize(db.transcript_copies_dir()),
        std::fs::canonicalize(copy),
    ) else {
        return false;
    };
    copy.starts_with(root) && copy.is_file()
}

/// Whether the history of `id` shows the agent answered in it: a tool call (of
/// Claude's: the others' count what a copy began with), a finished turn, or a
/// transcript once copied. Blocking.
pub fn went_on(db: &Db, id: &str) -> bool {
    let finished = || -> Result<bool> {
        let guard = db.conn.lock().expect("db mutex poisoned");
        let sql = "SELECT COALESCE(json_extract(last_turn, '$.outcome') = 'finished', 0)
                     FROM sessions WHERE id = ?1";
        let found = guard
            .query_row_cached(sql, [id], |row| row.get(0))
            .optional()?;
        Ok(found.unwrap_or(false))
    };
    // The calls of any other provider count those it was copied with.
    let called = |row: &HistoryRow| row.tool_calls > 0 && row.provider() == "claude";
    matches!(db.history_row(id), Ok(Some(row)) if called(&row) || row.copy.is_some())
        || finished().unwrap_or(false)
}

/// Whether [`restore_before_resume`] has a copy to put back for `id`. Blocking.
pub fn can_restore(db: &Db, id: &str) -> bool {
    let Ok(Some(row)) = db.history_row(id) else {
        return false;
    };
    row.copy.is_some_and(|record| {
        inside_copies(db, Path::new(&record.copy))
            && restore_target_allowed(
                row.provider.as_deref().unwrap_or("claude"),
                Path::new(&record.original),
            )
    })
}

/// Before a resume: when the provider's transcript is gone and a copy exists,
/// put the copy back at the provider's path so the provider can resume it.
/// Never overwrites an existing file. Blocking. Returns the restored path.
pub fn restore_before_resume(db: &Db, id: &str) -> Result<Option<PathBuf>> {
    if !crate::daemon::api::valid_session_id(id) {
        return Ok(None);
    }
    let Some(row) = db.history_row(id)? else {
        return Ok(None);
    };
    let Some(record) = row.copy else {
        return Ok(None);
    };
    let original = PathBuf::from(&record.original);
    if original.exists() {
        return Ok(None);
    }
    let copy = PathBuf::from(&record.copy);
    if !inside_copies(db, &copy) {
        return Ok(None);
    }
    if !restore_target_allowed(row.provider.as_deref().unwrap_or("claude"), &original) {
        bail!("refusing to restore a transcript outside the provider's own directory");
    }
    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // `create_new` is the no-overwrite guarantee: a file that appeared since
    // the check above wins.
    let mut target = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&original)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let restored = std::fs::File::open(&copy).and_then(|mut source| {
        let whole = whole_lines(&mut source, record.size)?;
        std::io::copy(&mut std::io::Read::take(source, whole), &mut target)
    });
    if let Err(err) = restored {
        drop(target);
        let _ = std::fs::remove_file(&original);
        return Err(err.into());
    }
    target.sync_all()?;
    tracing::info!(session = %id, path = %original.display(), "restored transcript from history copy");
    Ok(Some(original))
}

/// How much of a copy to restore: all of it, unless a crash interrupted an
/// append to it. Then it is longer than its record says, and may end inside
/// a line, which the provider should not be given to read. `copy` is left at
/// its start.
fn whole_lines(copy: &mut std::fs::File, recorded: u64) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let len = copy.metadata()?.len();
    let mut end = len;
    let mut buf = vec![0; 64 * 1024];
    while end > recorded {
        let n = (end - recorded).min(buf.len() as u64) as usize;
        copy.seek(SeekFrom::Start(end - n as u64))?;
        copy.read_exact(&mut buf[..n])?;
        if let Some(newline) = buf[..n].iter().rposition(|b| *b == b'\n') {
            end = end - n as u64 + newline as u64 + 1;
            break;
        }
        end -= n as u64;
    }
    copy.rewind()?;
    Ok(end)
}

/// A restore writes where the provider reads: Claude's projects roots, or the
/// folders a Codex home keeps rollouts in. Anything else recorded on a row is
/// refused.
fn restore_target_allowed(provider: &str, path: &Path) -> bool {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    match provider {
        "claude" => crate::session::transcript::path_is_allowed(path),
        "codex" => crate::providers::codex_rollout::is_rollout_path(path),
        _ => false,
    }
}

/// Remove a session's transcript copy, if it lives in the copy store. Whether
/// there was one; an error when it is still there.
pub fn remove_copy(db: &Db, record: &CopyRecord) -> std::io::Result<bool> {
    let copy = match std::fs::canonicalize(&record.copy) {
        Ok(copy) => copy,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if !copy.starts_with(std::fs::canonicalize(db.transcript_copies_dir())?) {
        return Ok(false);
    }
    remove_if_there(&copy)
}

/// Remove a file. `false` when there is none.
pub(crate) fn remove_if_there(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::conversation::tests::{transcript_fixture, two_turn_rows, Scratch};
    use crate::session::Transport;

    fn db() -> Db {
        Db::open(crate::testtmp::db_path("history-test")).unwrap()
    }

    fn state(id: &str, provider: &str, mode: SessionMode, updated_at: i64) -> SessionState {
        let mut s = SessionState::new(id.into(), Some("/work".into()));
        s.provider = provider.into();
        s.transport = Transport::Stream;
        s.mode = mode;
        s.updated_at = OffsetDateTime::from_unix_timestamp(updated_at).unwrap();
        s.started_at = OffsetDateTime::from_unix_timestamp(updated_at - 5).unwrap();
        s
    }

    fn record(db: &Db, s: &SessionState, create: bool) {
        db.record_history(&[(HistoryFacts::from_state(s), create)])
            .unwrap();
    }

    fn hook(event: &str, id: &str, at: Option<i64>) -> crate::session::HookEvent {
        crate::session::HookEvent {
            event: event.into(),
            session_id: id.into(),
            cwd: Some("/w".into()),
            timestamp: at.and_then(|at| OffsetDateTime::from_unix_timestamp(at).ok()),
            payload: serde_json::Map::new(),
        }
    }

    #[test]
    fn managed_sessions_get_rows_and_shells_only_update_existing_ones() {
        let db = db();
        record(
            &db,
            &state("codex-1", "codex", SessionMode::Input, 100),
            true,
        );
        let row = db.history_row("codex-1").unwrap().unwrap();
        assert_eq!((row.provider(), row.transport()), ("codex", "stream"));
        assert_eq!(row.cwd, "/work");
        assert_eq!(row.ended_at, None);

        // Never seen in an agent mode (a shell): no row is invented.
        record(
            &db,
            &state("shell", "claude", SessionMode::Stopped, 100),
            false,
        );
        assert!(db.history_row("shell").unwrap().is_none());

        // A hook-born row (no provider column yet) is enriched in place.
        db.record_event(&hook("SessionStart", "hooked", Some(50)))
            .unwrap();
        assert_eq!(db.history_row("hooked").unwrap().unwrap().provider, None);
        record(
            &db,
            &state("hooked", "claude", SessionMode::Input, 60),
            false,
        );
        let row = db.history_row("hooked").unwrap().unwrap();
        assert_eq!(row.provider.as_deref(), Some("claude"));
        assert_eq!(row.cwd, "/w", "the first nonempty cwd sticks");
        assert_eq!(row.last_event_at, 60);
        // An older recorder write never moves last activity backwards.
        db.record_event(&hook("Stop", "hooked", Some(90))).unwrap();
        record(
            &db,
            &state("hooked", "claude", SessionMode::Input, 70),
            false,
        );
        assert_eq!(db.history_row("hooked").unwrap().unwrap().last_event_at, 90);
    }

    /// How the last turn ended comes back with the row; one that ran when
    /// its engine went away comes back as cut off, until it is ended.
    #[test]
    fn when_it_surfaced_is_kept() {
        let db = db();
        let mut row = state("s", "claude", SessionMode::Responding, 100);
        row.surfaced_at = Some(5);
        record(&db, &row, true);
        row.surfaced_at = None;
        record(&db, &row, false);
        let kept = db.load_recent_sessions(10).unwrap().remove(0);
        assert_eq!(kept.surfaced_at, Some(5));
    }

    #[test]
    fn a_last_turn_is_kept_and_a_running_one_reads_as_cut_off() {
        use crate::session::state::{TurnEnd, TurnOutcome};
        let db = db();
        let kept = || db.load_recent_sessions(10).unwrap().remove(0).last_turn;
        let mut row = state("s", "claude", SessionMode::Input, 100);
        record(&db, &row, true);
        assert_eq!(kept(), None);
        row.last_turn = Some(TurnEnd {
            outcome: TurnOutcome::Failed,
            reason: Some("boom".into()),
            reply: None,
            at: 7,
        });
        record(&db, &row, true);
        assert_eq!(kept(), row.last_turn);
        assert!(db.end_idle_stopped("s").unwrap());
        assert_eq!(kept(), None, "ended: the failure asks nothing any more");
        row.last_turn.as_mut().unwrap().outcome = TurnOutcome::Finished;
        record(&db, &row, true);
        assert!(!db.end_idle_stopped("s").unwrap(), "nothing to settle");
        assert_eq!(kept(), row.last_turn);

        let running = state("s", "claude", SessionMode::Responding, 200);
        record(&db, &running, true);
        assert_eq!(kept().unwrap().outcome, TurnOutcome::Interrupted);
        assert!(db.end_idle_stopped("s").unwrap());
        assert_eq!(kept(), None);
    }

    #[test]
    fn a_sessions_subagents_are_listed_after_a_restart_and_none_still_runs() {
        use crate::session::state::SubagentStatus;
        let db = db();
        let mut row = state("s", "codex", SessionMode::Responding, 100);
        row.subagents = serde_json::from_value(json!([
            {"id": "a", "type": "worker", "status": "complete", "startedAt": 5, "completedAt": 9},
            {"id": "b", "type": "worker", "status": "running", "startedAt": 7, "description": "looks"},
        ]))
        .unwrap();
        record(&db, &row, true);
        // An older entry of the same session knows none.
        record(&db, &state("s", "codex", SessionMode::Input, 101), false);
        let store = crate::session::SessionStore::new();
        store.hydrate(db.load_recent_sessions(10).unwrap());
        let listed = store.get("s").unwrap().subagents;
        assert_eq!(listed[0], row.subagents[0]);
        assert_eq!(listed[1].status, SubagentStatus::Complete);
        assert_eq!(listed[1].description.as_deref(), Some("looks"));
        assert_eq!(listed[1].completed_at, Some(101_000));
    }

    /// Why a session stopped is kept with the stop, and only with it: a
    /// resume, a later end, an explicit end and a new engine all drop it.
    #[test]
    fn stop_reason_is_kept_with_an_idle_stop_only() {
        let db = db();
        let reason =
            |id: &str| db.history_row(id).unwrap().unwrap().to_json()["stop_reason"].clone();
        let mut idle = state("s", "claude", SessionMode::Stopped, 200);
        idle.stop_reason = Some("idle".into());
        record(&db, &idle, true);
        assert_eq!(reason("s"), "idle");
        record(&db, &state("s", "claude", SessionMode::Input, 300), true);
        assert_eq!(reason("s"), Value::Null, "resumed");
        record(&db, &idle, false);
        assert_eq!(reason("s"), "idle", "an update alone keeps it too");
        record(&db, &state("s", "claude", SessionMode::Stopped, 400), true);
        assert_eq!(reason("s"), Value::Null, "ended");

        record(&db, &idle, true);
        assert!(db.end_idle_stopped("s").unwrap());
        assert!(!db.end_idle_stopped("s").unwrap(), "once");
        assert_eq!(reason("s"), Value::Null);

        record(&db, &idle, true);
        assert_eq!(db.forget_stop_reasons().unwrap(), 1);
        assert_eq!(reason("s"), Value::Null);
    }

    #[test]
    fn ended_at_marks_a_stop_and_clears_on_resume() {
        let db = db();
        record(
            &db,
            &state("s", "claude", SessionMode::Responding, 100),
            true,
        );
        record(&db, &state("s", "claude", SessionMode::Stopped, 200), true);
        assert_eq!(db.history_row("s").unwrap().unwrap().ended_at, Some(200));
        // A repeated stopped write keeps the first stop time.
        record(&db, &state("s", "claude", SessionMode::Stopped, 250), true);
        assert_eq!(db.history_row("s").unwrap().unwrap().ended_at, Some(200));
        record(&db, &state("s", "claude", SessionMode::Input, 300), true);
        assert_eq!(db.history_row("s").unwrap().unwrap().ended_at, None);
    }

    #[test]
    fn history_pages_newest_first_with_a_stable_cursor_through_ties() {
        let db = db();
        // Seven sessions; three share one timestamp to put a page edge in a tie.
        for (id, at) in [
            ("a", 10),
            ("b", 20),
            ("c", 30),
            ("t1", 40),
            ("t2", 40),
            ("t3", 40),
            ("z", 50),
        ] {
            record(&db, &state(id, "codex", SessionMode::Input, at), true);
        }
        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let page = db
                .history_page(&HistoryQuery {
                    before: before.clone(),
                    limit: Some(2),
                    ..Default::default()
                })
                .unwrap();
            seen.extend(
                page.sessions
                    .iter()
                    .map(|r| r["session_id"].as_str().unwrap().to_owned()),
            );
            match page.next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, ["z", "t3", "t2", "t1", "c", "b", "a"]);

        let all = db.history_page(&HistoryQuery::default()).unwrap();
        assert_eq!(all.sessions.len(), 7);
        assert!(all.next.is_none());
        let row = &all.sessions[0];
        assert_eq!(row["mode"], "stopped");
        assert_eq!(row["provider"], "codex");
        assert_eq!(row["updated_at"], "1970-01-01T00:00:50Z");
        assert_eq!(row["transcript_copy"], false);

        for bad in ["garbage", "10:../x", "x:abc"] {
            assert!(
                db.history_page(&HistoryQuery {
                    before: Some(bad.into()),
                    ..Default::default()
                })
                .is_err(),
                "{bad}"
            );
        }
        // Limits clamp to [1, MAX_LIMIT].
        let one = db
            .history_page(&HistoryQuery {
                limit: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(one.sessions.len(), 1);
    }

    #[test]
    fn history_search_matches_prompts_titles_and_filters_by_cwd() {
        let db = db();
        let mut titled = state("titled", "codex", SessionMode::Input, 10);
        titled.thread_name = Some("Refactor Billing".into());
        record(&db, &titled, true);
        let mut elsewhere = state("elsewhere", "codex", SessionMode::Input, 20);
        elsewhere.cwd = Some("/other".into());
        record(&db, &elsewhere, true);
        let mut prompt = hook("UserPromptSubmit", "prompted", Some(30));
        prompt.cwd = Some("/work".into());
        prompt
            .payload
            .insert("prompt".into(), json!("Fix the LOGIN flow"));
        db.record_event(&prompt).unwrap();

        let ids = |q: HistoryQuery| -> Vec<String> {
            db.history_page(&q)
                .unwrap()
                .sessions
                .iter()
                .map(|r| r["session_id"].as_str().unwrap().to_owned())
                .collect()
        };
        let q = |text: &str| HistoryQuery {
            q: Some(text.into()),
            ..Default::default()
        };
        assert_eq!(ids(q("billing")), ["titled"]);
        assert_eq!(ids(q("login")), ["prompted"]);
        assert_eq!(ids(q("/other")), ["elsewhere"]);
        assert!(ids(q("nothing-matches")).is_empty());
        assert_eq!(
            ids(HistoryQuery {
                cwd: Some("/work".into()),
                ..Default::default()
            }),
            ["prompted", "titled"]
        );
        let row = db.history_row("prompted").unwrap().unwrap();
        assert_eq!(row.user_prompts, 1);
        assert_eq!(row.first_prompt.as_deref(), Some("Fix the LOGIN flow"));
    }

    #[test]
    fn copies_are_written_on_change_only_and_restored_without_overwriting() {
        let db = db();
        let (_dir, original) = transcript_fixture(&two_turn_rows());
        let original = PathBuf::from(original);
        let mut s = state("resumable", "claude", SessionMode::Stopped, 100);
        s.transcript_path = Some(original.to_string_lossy().into_owned());
        record(&db, &s, true);

        let first = copy_transcript(&db, "resumable", "claude", &original)
            .unwrap()
            .expect("first copy is written");
        assert!(Path::new(&first.copy).ends_with("claude/resumable.jsonl"));
        assert_eq!(
            std::fs::read(&first.copy).unwrap(),
            std::fs::read(&original).unwrap()
        );
        assert!(
            copy_transcript(&db, "resumable", "claude", &original)
                .unwrap()
                .is_none(),
            "an unchanged transcript is not copied again"
        );
        let grown = format!(
            "{}{}\n",
            std::fs::read_to_string(&original).unwrap(),
            two_turn_rows()[0]
        );
        std::fs::write(&original, &grown).unwrap();
        let second = copy_transcript(&db, "resumable", "claude", &original)
            .unwrap()
            .expect("a changed transcript is copied again");
        assert_eq!(std::fs::read_to_string(&second.copy).unwrap(), grown);
        assert_eq!(
            db.history_row("resumable").unwrap().unwrap().copy,
            Some(second.clone())
        );

        // A session with no history row gets no copy.
        assert!(copy_transcript(&db, "unknown", "claude", &original)
            .unwrap()
            .is_none());

        // Present original: nothing is restored or touched.
        assert!(restore_before_resume(&db, "resumable").unwrap().is_none());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), grown);
        // The provider deleted it: a resume puts the copy back where the
        // provider looks.
        std::fs::remove_file(&original).unwrap();
        let restored = restore_before_resume(&db, "resumable")
            .unwrap()
            .expect("restored");
        assert_eq!(restored, original);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), grown);
    }

    /// A session whose transcript was copied once, for tests of what the next
    /// copy does.
    #[cfg(unix)]
    struct Copied {
        db: Db,
        /// The tests share a copy store.
        id: String,
        original: PathBuf,
        record: CopyRecord,
        _scratch: Scratch,
    }

    #[cfg(unix)]
    impl Copied {
        /// Longer than one comparison, so a difference can be far from both ends.
        fn new() -> Self {
            let rows: String = (0..6000)
                .map(|n| format!("{{\"row\":{n},\"text\":\"{}\"}}\n", "x".repeat(60)))
                .collect();
            assert!(rows.len() > COMPARE_BYTES);
            let (db, scratch) = (db(), Scratch::new());
            let id = uuid::Uuid::new_v4().to_string();
            let original = scratch.0.join("t.jsonl");
            std::fs::write(&original, rows).unwrap();
            record(&db, &state(&id, "claude", SessionMode::Input, 1), true);
            let record = copy_transcript(&db, &id, "claude", &original)
                .unwrap()
                .unwrap();
            Self {
                db,
                id,
                original,
                record,
                _scratch: scratch,
            }
        }

        fn append(&self, text: &str) {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.original)
                .unwrap();
            file.write_all(text.as_bytes()).unwrap();
        }

        /// The next sweep: the copy is the original again and its record says
        /// so. Returns whether it was appended to, not replaced.
        fn sweep(&self) -> bool {
            let inode = |path: &str| {
                use std::os::unix::fs::MetadataExt;
                std::fs::metadata(path).unwrap().ino()
            };
            let before = inode(&self.record.copy);
            // A link keeps the inode number from being used again.
            let held = self
                .original
                .with_extension(uuid::Uuid::new_v4().to_string());
            std::fs::hard_link(&self.record.copy, held).unwrap();
            let now = copy_transcript(&self.db, &self.id, "claude", &self.original)
                .unwrap()
                .expect("a changed transcript is copied");
            let original = std::fs::read(&self.original).unwrap();
            assert!(std::fs::read(&now.copy).unwrap() == original);
            assert_eq!(now.size, original.len() as u64);
            assert_eq!(
                self.db.history_row(&self.id).unwrap().unwrap().copy,
                Some(now)
            );
            assert!(
                copy_transcript(&self.db, &self.id, "claude", &self.original)
                    .unwrap()
                    .is_none()
            );
            before == inode(&self.record.copy)
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_grown_transcript_is_appended_to_its_copy() {
        let c = Copied::new();
        c.append("{\"row\":\"new\"}\n");
        assert!(c.sweep());
        // Caught in the middle of a line, then with the rest of it.
        c.append("{\"row\":");
        assert!(c.sweep());
        c.append("1}\n");
        assert!(c.sweep());
    }

    #[cfg(unix)]
    #[test]
    fn a_transcript_that_is_not_its_copy_grown_is_copied_whole() {
        let rewrite = |change: fn(&mut Vec<u8>)| {
            let c = Copied::new();
            let mut bytes = std::fs::read(&c.original).unwrap();
            change(&mut bytes);
            std::fs::write(&c.original, bytes).unwrap();
            assert!(!c.sweep());
        };
        // Truncated; truncated and grown past where it was; replaced.
        rewrite(|b| b.truncate(b.len() / 2));
        rewrite(|b| {
            b.truncate(b.len() / 2);
            b.extend(vec![b'y'; b.len() * 2]);
        });
        rewrite(|b| *b = b"{\"another\":1}\n".repeat(40_000));
        // One byte near the start, the end as it was, with and without more.
        rewrite(|b| {
            b[10] = b'z';
            b.extend(b"{}\n");
        });
        let c = Copied::new();
        let mut bytes = std::fs::read(&c.original).unwrap();
        bytes[10] = b'z';
        std::fs::write(&c.original, bytes).unwrap();
        // The same length: only its time says it changed.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&c.original)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(!c.sweep());

        // The session's transcript is another file now.
        let mut c = Copied::new();
        let moved = c.original.with_file_name("moved.jsonl");
        std::fs::copy(&c.original, &moved).unwrap();
        c.original = moved;
        c.append("{}\n");
        assert!(!c.sweep());
    }

    /// A crash between an append and its record, at any point of it, or a
    /// copy that lost or garbled its end with the power.
    #[cfg(unix)]
    #[test]
    fn the_next_copy_repairs_what_a_crash_left() {
        let new = "{\"row\":\"new\"}\n";
        for landed in [1, new.len() - 1, new.len()] {
            let c = Copied::new();
            c.append(new);
            let original = std::fs::read(&c.original).unwrap();
            let torn = c.record.size as usize + landed;
            std::fs::write(&c.record.copy, &original[..torn]).unwrap();
            assert!(c.sweep(), "the rest is appended");
        }
        let c = Copied::new();
        let whole = std::fs::read(&c.original).unwrap();
        std::fs::write(&c.record.copy, &whole[..whole.len() - 100]).unwrap();
        assert!(c.sweep(), "shorter than recorded, the original unchanged");
        let c = Copied::new();
        c.append(new);
        let mut zeros = std::fs::read(&c.original).unwrap();
        let end = zeros.len();
        zeros[end - 5..].fill(0);
        std::fs::write(&c.record.copy, zeros).unwrap();
        assert!(!c.sweep(), "not the original's bytes");
        let c = Copied::new();
        std::fs::remove_file(&c.record.copy).unwrap();
        assert!(copy_transcript(&c.db, &c.id, "claude", &c.original)
            .unwrap()
            .is_some());
    }

    /// The provider's file goes away before the next sweep could repair the
    /// copy: what is restored ends with a whole line, and loses nothing the
    /// last finished copy had.
    #[test]
    fn a_copy_cut_inside_a_line_is_read_back_to_its_last_whole_one() {
        let scratch = Scratch::new();
        let path = scratch.0.join("copy");
        let restored = |bytes: &str, recorded: u64| {
            std::fs::write(&path, bytes).unwrap();
            let mut file = std::fs::File::open(&path).unwrap();
            let end = whole_lines(&mut file, recorded).unwrap();
            bytes[..end as usize].to_owned()
        };
        assert_eq!(restored("a\nb\n", 4), "a\nb\n");
        assert_eq!(restored("a\nb\nc\nd", 4), "a\nb\nc\n");
        assert_eq!(restored("a\nb\nc", 4), "a\nb\n");
        // As it was recorded, even inside a line.
        assert_eq!(restored("a\nb", 3), "a\nb");
        assert_eq!(restored("a\nbcd", 3), "a\nb");
        let long = format!("a\n{}", "x".repeat(200_000));
        assert_eq!(restored(&long, 2), "a\n");
    }

    /// The same through a resume: the file put back has no half line.
    #[test]
    fn a_resume_restores_a_copy_cut_inside_a_line_without_the_half_line() {
        let db = db();
        let (_dir, original) = transcript_fixture(&two_turn_rows());
        let original = PathBuf::from(original);
        let id = uuid::Uuid::new_v4().to_string();
        record(&db, &state(&id, "claude", SessionMode::Stopped, 1), true);
        let copied = copy_transcript(&db, &id, "claude", &original)
            .unwrap()
            .unwrap();
        let whole = std::fs::read_to_string(&original).unwrap();
        let torn = format!("{whole}{{\"row\":1}}\n{{\"ro");
        std::fs::write(&copied.copy, torn).unwrap();
        std::fs::remove_file(&original).unwrap();
        restore_before_resume(&db, &id).unwrap().expect("restored");
        assert_eq!(
            std::fs::read_to_string(&original).unwrap(),
            format!("{whole}{{\"row\":1}}\n")
        );
    }

    /// The transcript is written all the while it is copied: the copy is
    /// always a beginning of it, and its record says how long a one.
    #[cfg(unix)]
    #[test]
    fn a_transcript_growing_during_the_copy_is_recorded_as_copied() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        let c = Copied::new();
        let rounds = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let grow = || c.append(&"{\"row\":\"grown while copying\"}\n".repeat(50));
                for _ in 0..400 {
                    grow();
                    std::thread::sleep(Duration::from_micros(500));
                }
                // A slow disk copies less often: go on until it has. Bounded: a
                // failed assertion below must not leave it running.
                let until = Instant::now() + Duration::from_secs(30);
                while rounds.load(Ordering::Relaxed) <= 4 && Instant::now() < until {
                    grow();
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let mut round = 0;
            while !writer.is_finished() {
                if round % 4 == 0 {
                    // Every way in: this one copies whole.
                    std::fs::write(&c.record.copy, "not the same").unwrap();
                }
                round += 1;
                rounds.store(round, Ordering::Relaxed);
                let copied = copy_transcript(&c.db, &c.id, "claude", &c.original).unwrap();
                let Some(now) = copied else { continue };
                let copy = std::fs::read(&now.copy).unwrap();
                assert_eq!(now.size, copy.len() as u64);
                assert!(std::fs::read(&c.original).unwrap().starts_with(&copy));
            }
            assert!(round > 4, "copied while it grew");
        });
        c.append("{}\n");
        assert!(c.sweep());
    }

    #[test]
    fn restore_refuses_targets_outside_the_providers_directory() {
        let db = db();
        let scratch = Scratch::new();
        let original = scratch.0.join("notes.jsonl");
        std::fs::write(&original, "{}\n").unwrap();
        record(&db, &state("odd", "claude", SessionMode::Stopped, 1), true);
        copy_transcript(&db, "odd", "claude", &original)
            .unwrap()
            .unwrap();
        std::fs::remove_file(&original).unwrap();
        assert!(restore_before_resume(&db, "odd").is_err());
        assert!(!original.exists());
        // Providers without a file transcript never restore.
        assert!(!restore_target_allowed("opencode", &original));
    }

    #[test]
    fn forgetting_deletes_the_row_its_events_and_its_copy() {
        let db = db();
        let (_dir, original) = transcript_fixture(&two_turn_rows());
        record(
            &db,
            &state("gone", "claude", SessionMode::Stopped, 10),
            true,
        );
        let mut event = hook("UserPromptSubmit", "gone", None);
        event.payload.insert("prompt".into(), json!("hello"));
        db.record_event(&event).unwrap();
        let copied = copy_transcript(&db, "gone", "claude", Path::new(&original))
            .unwrap()
            .unwrap();
        let row = db.forget_history("gone").unwrap().expect("deleted row");
        assert!(remove_copy(&db, row.copy.as_ref().unwrap()).unwrap());
        assert!(!Path::new(&copied.copy).exists());
        assert!(
            Path::new(&original).exists(),
            "the provider's file is untouched"
        );
        assert!(db.history_row("gone").unwrap().is_none());
        let events: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE session_id = 'gone'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(events, 0);
        assert!(db.forget_history("gone").unwrap().is_none());
    }

    /// The recorder and the hook writer run behind the live state: what they
    /// still hold when a session is deleted must not bring it back.
    #[test]
    fn writes_from_before_a_delete_do_not_bring_the_session_back() {
        let db = db();
        let now = OffsetDateTime::now_utc();
        let mut late = state("gone", "claude", SessionMode::Stopped, 10);
        late.updated_at = now;
        let mut late_hook = hook("SessionEnd", "gone", None);
        late_hook.timestamp = Some(now);
        let write_hook = |event: &crate::session::HookEvent| {
            db.record_events_with_spawn_facts([(event, crate::store::SpawnFacts::default())])
                .unwrap()
                .len()
        };
        // Deleted before its row was ever written.
        assert!(db.forget_history("gone").unwrap().is_none());
        record(&db, &late, true);
        assert_eq!(write_hook(&late_hook), 0);
        assert!(db.history_row("gone").unwrap().is_none());

        // Another session is not affected, and a later life of this id is
        // recorded again.
        record(&db, &state("kept", "claude", SessionMode::Input, 10), true);
        assert!(db.history_row("kept").unwrap().is_some());
        late_hook.timestamp = Some(OffsetDateTime::now_utc() + time::Duration::SECOND);
        assert_eq!(write_hook(&late_hook), 1);
        assert!(db.history_row("gone").unwrap().is_some());
        assert!(db.forget_history("gone").unwrap().is_some());
        late.updated_at = OffsetDateTime::now_utc() + time::Duration::SECOND;
        record(&db, &late, true);
        assert!(db.history_row("gone").unwrap().is_some());
    }

    #[test]
    fn hydration_restores_the_provider_and_transport_of_managed_rows() {
        let db = db();
        record(
            &db,
            &state("codex-1", "codex", SessionMode::Stopped, 100),
            true,
        );
        let restored = db.load_recent_sessions(10).unwrap();
        let store = crate::session::SessionStore::new();
        store.hydrate(restored);
        let state = store.get("codex-1").unwrap();
        assert_eq!(state.provider, "codex");
        assert_eq!(state.transport, Transport::Stream);
        assert_eq!(state.mode, SessionMode::Stopped);
    }

    /// Sessions of an engine that kept no list of transcripts: each id with the
    /// conversation its row names, when it was made and when it ended. Hooks are
    /// `(session, at, what, conversation)`.
    fn listed(
        sessions: &[(&str, &str, i64, Option<i64>)],
        hooks: &[(&str, i64, &str, &str)],
    ) -> impl Fn(&str) -> (Vec<String>, bool) {
        let db = mem_with(sessions, hooks);
        move |id| {
            db.list_transcripts().unwrap();
            let row = db.history_row(id).unwrap().unwrap();
            let all = row.earlier_transcripts.iter();
            let ids = all
                .filter_map(|path| transcript_id(path))
                .map(str::to_owned);
            (ids.collect(), row.may_be_anothers)
        }
    }

    fn mem_with(
        sessions: &[(&str, &str, i64, Option<i64>)],
        hooks: &[(&str, i64, &str, &str)],
    ) -> Db {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let path = |id: &str| format!("/p/{id}.jsonl");
        for (id, now, made, ended) in sessions {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO sessions (id, name, project, cwd, worktree_path, state, created_at,
                                       last_event_at, transcript_path, ended_at)
                 VALUES (?1, 'n', 'p', '/w', '/w', 'idle', ?2, 150, ?3, ?4)",
                params![id, made, path(now), ended],
            )
            .unwrap();
        }
        for (session, at, event, now) in hooks {
            let payload = json!({ "transcript_path": path(now) });
            db.record_event(&crate::session::HookEvent {
                event: (*event).into(),
                session_id: (*session).into(),
                cwd: Some("/w".into()),
                timestamp: OffsetDateTime::from_unix_timestamp(*at).ok(),
                payload: payload.as_object().unwrap().clone(),
            })
            .unwrap();
        }
        db
    }

    const CLEARED: [(&str, i64, &str, &str); 3] = [
        ("a", 100, "SessionStart", "a"),
        ("a", 110, "SessionEnd", "a"),
        ("a", 110, "SessionStart", "a2"),
    ];

    #[test]
    fn a_session_that_was_alone_in_its_folder_is_in_the_transcript_its_row_names() {
        // One was there before it, and one came after.
        let others = [("b", "b", 10, Some(90)), ("c", "c", 160, None)];
        let sessions = [&[("a", "a2", 100, Some(150))], &others[..]].concat();
        let own = (vec!["a".to_owned()], false);
        let listed = listed(&sessions, &CLEARED);
        assert_eq!(listed("a"), own);
        assert_eq!(listed("a"), own);
        assert_eq!(listed("b"), (vec![], false));
    }

    #[test]
    fn a_session_may_be_in_anothers_transcript_where_somebody_else_could_be() {
        let a = ("a", "a2", 100, Some(150));
        let by_hand = ("a", 105, "SessionEnd", "h");
        let again = ("a", 120, "SessionStart", "a2");
        for (others, hooks) in [
            // Open in the folder, or nobody knows when it ended.
            (&[("b", "b", 10, Some(100))][..], &CLEARED[..]),
            (&[("b", "b", 10, None)], &CLEARED),
            // A session of its own, or also another's.
            (&[("a2", "a2", 160, None)], &CLEARED),
            (&[("b", "a2", 10, Some(90))], &CLEARED),
            // A Claude that was begun by hand.
            (&[], &[CLEARED[0], by_hand, CLEARED[1], CLEARED[2]]),
            // It did not end its first one before, or not that anybody heard.
            (&[], &[CLEARED[0], CLEARED[2], CLEARED[1], again]),
            (&[], &[CLEARED[0], CLEARED[2]]),
            (&[], &[CLEARED[0], CLEARED[1], CLEARED[0], CLEARED[2]]),
        ] {
            let listed = listed(&[&[a], others].concat(), hooks);
            assert_eq!(listed("a"), (vec!["a".to_owned()], true), "{others:?}");
            assert_eq!(listed("a"), (vec!["a".to_owned()], true), "{others:?}");
        }
    }

    #[test]
    fn a_transcript_is_anothers_if_its_row_or_hooks_name_it_or_it_has_its_id() {
        let is = |session: (&str, &str), hook: (&str, &str)| {
            let sessions = [("a", "a2", 100, None), (session.0, session.1, 100, None)];
            let hooks = [
                ("a", 100, "SessionStart", "a2"),
                (hook.0, 100, "Stop", hook.1),
            ];
            let db = mem_with(&sessions, &hooks);
            db.is_anothers("a", "/p/a2.jsonl").unwrap()
        };
        assert!(!is(("b", "b"), ("b", "xa2")));
        assert!(is(("b", "a2"), ("c", "c")));
        assert!(is(("a2", "b"), ("c", "c")));
        assert!(is(("b", "b"), ("c", "a2")));
    }

    #[test]
    fn a_session_was_put_in_anothers_if_its_hooks_go_on_in_its_first() {
        let begins = "SessionStart";
        let was = |hooks: &[(&str, i64, &str, &str)], its: &[&str]| {
            let db = mem_with(&[("a", "a", 100, None), ("b", "b2", 100, None)], hooks);
            let its: Vec<_> = its.iter().map(|id| format!("/p/{id}.jsonl")).collect();
            db.was_put_in("a", &its).unwrap()
        };
        let (first, put) = (("a", 1, begins, "a"), ("a", 2, begins, "b2"));
        let others = ("a", 3, "Stop", "b2");
        let own = ("a", 4, "UserPromptSubmit", "a");
        let left = Some(("/p/b2.jsonl".to_owned(), true));
        assert_eq!(was(&[first, put, others, own], &["a"]), left);
        assert_eq!(was(&[first, put, others], &["a"]), None);
        // It found nothing to resume in its first.
        let found_none = ("a", 4, "SessionEnd", "a");
        assert_eq!(was(&[first, put, others, found_none], &["a"]), None);
        // It was in there itself, and came back.
        let back = ("a", 3, begins, "a");
        assert_eq!(was(&[first, put, others, back, own], &["a"]), None);
        assert_eq!(was(&[first, put, others, own], &["a", "b2"]), None);
        // Nobody else is known to be in there.
        let nobodys = ("a", 2, begins, "c");
        let whose = Some(("/p/c.jsonl".to_owned(), false));
        assert_eq!(was(&[first, nobodys, own], &["a"]), whose);
        // It went on in a third one later.
        let third = ("a", 5, begins, "a3");
        assert_eq!(was(&[first, put, own, third], &["a", "a3"]), left);
        assert_eq!(was(&[], &["a"]), None);
        assert_eq!(was(&[], &[]), None);
    }

    #[test]
    fn a_session_went_on_itself_if_it_and_nobody_else_ended_one_just_before() {
        let (begins, ends) = ("SessionStart", "SessionEnd");
        let went = |hooks: &[(&str, i64, &str, &str)]| {
            let db = mem_with(&[("a", "a2", 100, None)], hooks);
            db.went_on_itself("a", "/p/a2.jsonl").unwrap()
        };
        let itself = [
            ("a", 100, begins, "a"),
            ("b", 110, ends, "b"),
            ("a", 150, ends, "a"),
            ("a", 151, begins, "a2"),
        ];
        assert!(went(&itself));
        let mut elsewhere = itself;
        elsewhere[3].3 = "a3";
        assert!(!went(&elsewhere));
        // Another was cleared.
        assert!(!went(&[("a", 100, begins, "a"), ("a", 151, begins, "a2")]));
        let mut both = itself;
        both[1].1 = 149;
        assert!(!went(&both));
        // It was resumed in its first meanwhile.
        let resumed = [
            ("a", 150, ends, "a"),
            ("a", 150, begins, "a"),
            ("a", 151, begins, "a2"),
        ];
        assert!(!went(&resumed));
        assert!(!went(&[("a", 100, ends, "a"), ("a", 151, begins, "a2")]));
        assert!(!went(&[]));
    }

    #[test]
    fn a_claude_that_did_not_take_the_sessions_id_has_one_transcript() {
        let listed = listed(&[("a", "p", 100, None)], &[("a", 100, "SessionStart", "p")]);
        assert_eq!(listed("a"), (vec![], false));
    }
}
