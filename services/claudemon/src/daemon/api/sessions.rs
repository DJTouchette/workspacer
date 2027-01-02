//! Session list and read routes, and the publication shaping that keeps
//! the list, `/sessions/:id` and the state stream on one wire form.

use axum::{
    extract::{Path, Query},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::*;
use crate::session::{
    snapshot::{SessionSnapshot, SessionUpdateFrame},
    usage, SessionState,
};

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListSessionsQuery {
    /// Control-plane reconciliation after stream lag/reconnect. Return retained
    /// state only: do not read transcripts to derive usage for the whole fleet.
    #[serde(default)]
    pub(super) state_only: bool,
    /// Do not hold the list back to read transcripts: a row whose usage needs
    /// more than [`READY_USAGE_BYTES`] read goes out without it, marked
    /// `usage_pending`. For clients that show the list first and ask
    /// `GET /sessions/:id` for the rest.
    #[serde(default)]
    pub(super) ready_usage: bool,
    /// Include archived (stopped + long-idle) sessions in the response. Off by
    /// default so the list shows only live and recently-active agents; the UI
    /// opts in (`?include_archived=true`) to browse older ones.
    #[serde(default)]
    pub(super) include_archived: bool,
    /// Include empty sessions — stopped rows that were spawned but never
    /// actually used (no prompt, no tool call), so there's nothing to resume.
    /// Gated SEPARATELY from `include_archived`: the history browser fetches
    /// `?include_archived=true` to show old conversations, and these junk rows
    /// must stay hidden even then (they're what pile up as "stale sessions" on
    /// login). Off by default; nothing currently opts in.
    #[serde(default)]
    pub(super) include_empty: bool,
}

/// What one `ready_usage` answer may read off disk, over all its rows: enough
/// for what sessions append while the daemon restarts.
const READY_USAGE_BYTES: u64 = 16 * 1024 * 1024;

/// A REST row (`GET /sessions`, `GET /sessions/:id`): the [`SessionSnapshot`]
/// with what the usage fold derives (`resolved_context_window`, from the exact
/// same owner resolver as `usage.context_limit`, never from an occupancy
/// percentage or a downstream guess; and `prompt_cache`, from the same fold
/// plus the live feed — clients judge warm/cold against their own clock), the
/// fold itself as `usage`, and the archived flag.
pub(super) fn session_row(state: &SessionState, usage: &usage::Usage, archived: bool) -> Value {
    SessionSnapshot::from_state(state, Some(usage))
        .with_usage(usage)
        .with_archived(archived)
        .to_value()
}

/// [`session_row`] if its usage can be had within `budget`, else the state
/// marked `usage_pending`.
fn ready_row(state: &SessionState, budget: &mut u64, archived: bool) -> Value {
    match usage::usage_for_session_within(state, budget) {
        Some(usage) => session_row(state, &usage, archived),
        None => pending_row(state, archived),
    }
}

/// A `ready_usage` row whose usage is still to be read.
fn pending_row(state: &SessionState, archived: bool) -> Value {
    SessionSnapshot::from_state(state, None)
        .with_usage_pending()
        .with_archived(archived)
        .to_value()
}

/// A `state_only` list row: retained state only, no transcript-derived extras.
pub(super) fn state_only_row(state: &SessionState, archived: bool) -> Value {
    SessionSnapshot::from_state(state, None)
        .with_archived(archived)
        .to_value()
}

pub(super) fn serialize_session_update(
    update: crate::session::store::SessionUpdate,
) -> serde_json::Result<String> {
    let usage = usage::usage_for_session(&update.state);
    let frame = SessionUpdateFrame {
        session_id: &update.session_id,
        event: &update.event,
        state: SessionSnapshot::from_state(&update.state, Some(&usage)),
    };
    // Through a `Value`, like every other route, so keys are sorted.
    serde_json::to_string(&serde_json::to_value(&frame)?)
}

pub(super) async fn list_sessions(
    State(store): State<SessionStore>,
    Query(q): Query<ListSessionsQuery>,
) -> impl IntoResponse {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let states = store.list();
    let include_archived = q.include_archived;
    let include_empty = q.include_empty;
    let state_only = q.state_only;
    let mut ready = q.ready_usage.then_some(READY_USAGE_BYTES);
    // `usage_for_path` reads each session's transcript from disk — doing it inline
    // would block a runtime worker (and its SSE streams) across N file reads, so
    // run the whole fold on the blocking pool.
    let sessions: Vec<Value> = tokio::task::spawn_blocking(move || {
        states
            .into_iter()
            .filter_map(|state| {
                let archived = state.is_archived(now);
                // Default list hides two kinds of dead row, each gated by its own
                // flag (both still reachable via the per-session endpoint):
                //   - archived: stopped and idle past the 7-day window — the
                //     history browser opts in with `?include_archived=true`;
                //   - empty: stopped but never actually used (spawned, no prompt
                //     ever submitted) — nothing to resume. Gated separately so
                //     these stay hidden even in the archived-inclusive browse,
                //     where they'd otherwise pile up as "stale sessions" on login
                //     (see SessionState::is_empty_stopped).
                if archived && !include_archived {
                    return None;
                }
                if state.is_empty_stopped() && !include_empty {
                    return None;
                }
                Some(if state_only {
                    state_only_row(&state, archived)
                } else if let Some(budget) = &mut ready {
                    ready_row(&state, budget, archived)
                } else {
                    session_row(&state, &usage::usage_for_session(&state), archived)
                })
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    Json(sessions)
}

#[derive(Debug, Deserialize)]
pub(super) struct SessionQuery {
    pub(super) summary_meta: Option<u8>,
    /// As on the list ([`ListSessionsQuery::ready_usage`]).
    #[serde(default)]
    pub(super) ready_usage: bool,
}

pub(super) async fn get_session(
    State(store): State<SessionStore>,
    State(db): State<Db>,
    Path(id): Path<String>,
    Query(q): Query<SessionQuery>,
) -> impl IntoResponse {
    match store.get(&id) {
        Some(state) => {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            let archived = state.is_archived(now);
            if let Some(version) = q.summary_meta {
                if version != 1 {
                    return (StatusCode::BAD_REQUEST, "unsupported summary metadata")
                        .into_response();
                }
                // Authorization metadata must never trigger usage/transcript IO.
                return Json(
                    json!({"projection":"agent-status-access/v1", "session_id":state.session_id,
                    "mode":state.mode, "archived":archived}),
                )
                .into_response();
            }
            // Same reason `list_sessions` does this: `usage_for_path` reads (and
            // on a cache miss re-parses) the transcript from disk, which must
            // not happen on a runtime worker — it would stall that worker's SSE
            // streams for the duration.
            let for_usage = state.clone();
            let row = tokio::task::spawn_blocking(move || {
                if q.ready_usage {
                    let mut budget = READY_USAGE_BYTES;
                    ready_row(&for_usage, &mut budget, archived)
                } else {
                    session_row(&for_usage, &usage::usage_for_session(&for_usage), archived)
                }
            })
            .await
            .unwrap_or_else(|_| session_row(&state, &usage::Usage::default(), archived));
            Json(row).into_response()
        }
        // Evicted from memory (stopped and idle past the archive window) but
        // still in permanent history: answer with the sparse stopped row, so a
        // sidebar that still lists the session can read it.
        None => match history_session(&db, &id).await {
            Some(row) => {
                let now = time::OffsetDateTime::now_utc().unix_timestamp();
                let archived = now.saturating_sub(row.last_event_at)
                    > crate::session::state::ARCHIVE_AFTER_SECONDS;
                if let Some(version) = q.summary_meta {
                    if version != 1 {
                        return (StatusCode::BAD_REQUEST, "unsupported summary metadata")
                            .into_response();
                    }
                    return Json(json!({"projection":"agent-status-access/v1",
                        "session_id": row.id, "mode": "stopped", "archived": archived}))
                    .into_response();
                }
                let mut v = row.to_json();
                let children = children_of(&db, &row).await;
                let unused =
                    tokio::task::spawn_blocking(move || crate::session::evidence::row_unused(&row))
                        .await
                        .unwrap_or(false);
                if let Some(obj) = v.as_object_mut() {
                    let (of_runs, own): (Vec<_>, Vec<_>) =
                        { children.into_iter() }.partition(|sub| sub.workflow_run.is_some());
                    for (key, some) in [("subagents", own), ("workflow_agents", of_runs)] {
                        if !some.is_empty() {
                            obj.insert(key.into(), json!(some));
                        }
                    }
                    obj.insert("archived".into(), Value::Bool(archived));
                    if unused {
                        obj.insert("never_written".into(), Value::Bool(true));
                    }
                }
                Json(v).into_response()
            }
            None => (StatusCode::NOT_FOUND, "session not found").into_response(),
        },
    }
}

/// The subagents of a session that is only in History: those that its row has,
/// and with them the agents of its workflow runs if it is from before a row
/// had any.
async fn children_of(
    db: &Db,
    row: &crate::store::history::HistoryRow,
) -> Vec<crate::session::state::SubagentInfo> {
    let (read, id) = (db.clone(), row.id.clone());
    let known = tokio::task::spawn_blocking(move || read.subagents_of(&id)).await;
    let mut known = known.ok().and_then(Result::ok).unwrap_or_default();
    let mut state = crate::daemon::chat_import::state_of(row);
    if state.provider.is_claude() && known.iter().all(|sub| sub.workflow_run.is_none()) {
        crate::daemon::chat_import::allow_account(row.config_root.as_deref());
        state.subagents = known.clone();
        let of_runs = crate::session::claude_subagents::run_artifacts(&state).await;
        known.retain(|sub| of_runs.iter().all(|run| run.id != sub.id));
        known.extend(of_runs);
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    // for `oneshot`
    use crate::daemon::api::test_support::{get, request, test_state};

    /// The published snapshot, per surface, for every case in
    /// `session::snapshot_cases`, pinned byte-for-byte by
    /// `contracts/schemas/session-snapshot-cases.json`. Set
    /// `WKS_UPDATE_SNAPSHOT_GOLDEN=1` to rewrite the file, and only when the
    /// wire is meant to change.
    #[test]
    fn published_snapshots_match_the_golden_cases() {
        use crate::session::snapshot_cases::{self, Surface};
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/schemas/session-snapshot-cases.json"
        );
        let published: Vec<(String, &str, Value)> = snapshot_cases::all()
            .into_iter()
            .map(|case| {
                let value = match case.surface {
                    Surface::Get => session_row(&case.state, &case.usage, case.archived),
                    Surface::StateOnly => state_only_row(&case.state, case.archived),
                    Surface::UsagePending => pending_row(&case.state, case.archived),
                    Surface::Update => serde_json::from_str(
                        &serialize_session_update(crate::session::store::SessionUpdate {
                            session_id: case.state.session_id.clone(),
                            event: "PostToolUse".into(),
                            state: case.state,
                        })
                        .unwrap(),
                    )
                    .unwrap(),
                };
                (case.name.to_string(), case.surface.as_str(), value)
            })
            .collect();
        if std::env::var_os("WKS_UPDATE_SNAPSHOT_GOLDEN").is_some() {
            let cases: Vec<Value> = published
                .iter()
                .map(|(name, surface, value)| {
                    json!({
                        "name": name,
                        "surface": surface,
                        "body": serde_json::to_string(value).unwrap(),
                        "published": value,
                    })
                })
                .collect();
            let file = json!({
                "$comment": "Published claudemon session snapshots, one per case in services/claudemon/src/session/snapshot_cases.rs. Each is validated against session-snapshot.schema.json. Regenerate with WKS_UPDATE_SNAPSHOT_GOLDEN=1 only when the wire is meant to change.",
                "schema": "session-snapshot.schema.json",
                "cases": cases,
            });
            std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
        }
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let golden = golden["cases"].as_array().unwrap();
        assert_eq!(golden.len(), published.len(), "case count");
        for ((name, surface, value), expected) in published.iter().zip(golden) {
            assert_eq!(expected["name"], name.as_str());
            assert_eq!(expected["surface"], *surface, "{name}");
            // Byte identity: every publishing route serializes through a
            // `Value`, so equal compact strings are equal response bodies.
            // `body` holds them verbatim because serde_json's float parser
            // does not round-trip every f64; `published` is the same JSON,
            // readable, for reviewers and the schema test.
            assert_eq!(
                serde_json::to_string(value).unwrap(),
                expected["body"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                serde_json::from_str::<Value>(expected["body"].as_str().unwrap()).unwrap(),
                expected["published"],
                "{name}: body and published disagree"
            );
        }
    }

    #[tokio::test]
    async fn list_sessions_empty_is_empty_array() {
        let (status, body) = request(test_state(), get("/sessions")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!([]));
    }

    #[tokio::test]
    async fn list_sessions_includes_a_registered_session_with_provider() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, body) = request(state, get("/sessions")).await;
        assert_eq!(status, StatusCode::OK);
        let arr = serde_json::from_slice::<Value>(&body).unwrap();
        let sessions = arr.as_array().expect("array");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["session_id"], "sess-1");
        // The additive provider field is surfaced on the wire.
        assert_eq!(sessions[0]["provider"], "codex");
    }

    /// A row from before the transport was kept reads as a terminal one, says
    /// that nothing recorded it, and the guess is not written back.
    #[tokio::test]
    async fn an_unrecorded_transport_is_marked_and_stays_unrecorded() {
        use crate::store::history::HistoryFacts;
        let state = test_state();
        let event = crate::session::HookEvent {
            event: "UserPromptSubmit".into(),
            session_id: "old-row".into(),
            cwd: Some("/tmp/proj".into()),
            timestamp: None,
            payload: serde_json::Map::new(),
        };
        state.db.record_event(&event).unwrap();
        let restored = SessionStore::new();
        restored.hydrate(state.db.load_recent_sessions(10).unwrap());
        let resident = ApiState {
            store: restored.clone(),
            db: state.db.clone(),
            conv: ConversationStore::new(),
        };
        for state in [&state, &resident] {
            let (_, body) = request(state.clone(), get("/sessions/old-row")).await;
            let row: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(row["transport"], "pty");
            assert_eq!(row["transport_assumed"], true, "{row}");
        }
        let rewrite = || {
            let row = restored.get("old-row").unwrap();
            let facts = HistoryFacts::from_state(&row);
            state.db.record_history(&[(facts, true)]).unwrap();
            state.db.history_row("old-row").unwrap().unwrap().transport
        };
        assert_eq!(rewrite(), None);
        restored.set_transport("old-row", crate::session::state::Transport::Pty);
        assert_eq!(rewrite().as_deref(), Some("pty"));
        let (_, body) = request(resident, get("/sessions/old-row")).await;
        let row: Value = serde_json::from_slice(&body).unwrap();
        assert!(row.get("transport_assumed").is_none(), "{row}");
    }

    /// What a restarted engine lists: every session that was used, whatever
    /// its row's counts say, and none that is proven never used. Rows a
    /// stream session left behind before it was counted all say 0/0.
    #[tokio::test]
    async fn a_restarted_engine_lists_every_used_session_and_no_unused_one() {
        use crate::session::state::{SessionMode, Transport};
        use crate::store::history::HistoryFacts;
        let root = crate::testtmp::dir().join(format!("listed-{}", uuid::Uuid::new_v4()));
        let project = root.join("projects/-work-listed");
        std::fs::create_dir_all(&project).unwrap();
        let state = test_state();
        let id = |name: &str| format!("listed-{name}");
        let facts = |name: &str| {
            let mut row = crate::session::SessionState::new(id(name), Some("/work/listed".into()));
            row.transport = Transport::Stream;
            row.mode = SessionMode::Stopped;
            row.config_root = Some(root.to_string_lossy().into_owned());
            HistoryFacts::from_state(&row)
        };
        let mut named = facts("named");
        named.transcript_path = Some(
            project
                .join("listed-named.jsonl")
                .to_string_lossy()
                .into_owned(),
        );
        let mut counted = facts("counted");
        (counted.user_prompts, counted.tool_calls) = (2, 1);
        let mut asked = facts("asked");
        asked.first_prompt = Some("fix it".into());
        let mut nowhere = facts("nowhere");
        nowhere.config_root = None;
        let rows = [
            counted,
            asked,
            facts("written"),
            facts("copied"),
            nowhere,
            facts("unused"),
            // A SessionStart hook names the file before it exists.
            named,
        ];
        state
            .db
            .record_history(&rows.map(|facts| (facts, true)))
            .unwrap();
        std::fs::write(project.join("listed-written.jsonl"), "{}\n").unwrap();
        state
            .db
            .set_transcript_copy(
                &id("copied"),
                &crate::store::history::CopyRecord {
                    copy: "/gone/copy.jsonl".into(),
                    original: "/gone/original.jsonl".into(),
                    size: 3,
                    mtime_ms: 1,
                    copied_at: 1,
                },
            )
            .unwrap();

        let store = SessionStore::new();
        store.hydrate(state.db.load_recent_sessions(50).unwrap());
        store.settle_restored().await;
        let restarted = ApiState {
            store: store.clone(),
            db: state.db,
            conv: ConversationStore::new(),
        };
        let list = |uri: &'static str| {
            let restarted = restarted.clone();
            async move {
                let (_, body) = request(restarted, get(uri)).await;
                let mut rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
                rows.sort_by_key(|row| row["session_id"].to_string());
                rows
            }
        };
        let ids = |rows: &[Value]| -> Vec<String> {
            rows.iter()
                .map(|row| row["session_id"].as_str().unwrap().replace("listed-", ""))
                .collect()
        };
        let default = list("/sessions").await;
        assert_eq!(
            ids(&default),
            ["asked", "copied", "counted", "nowhere", "written"]
        );
        assert!(default.iter().all(|row| row.get("never_written").is_none()));
        let written = default.last().unwrap();
        assert_eq!(written["user_prompts"], 0, "no count is invented");
        let all = list("/sessions?include_empty=true").await;
        let unused: Vec<Value> = all
            .into_iter()
            .filter(|row| row["never_written"] == true)
            .collect();
        assert_eq!(ids(&unused), ["named", "unused"]);

        // Listing looks at the row, not the disk: the answer stands until
        // the session lives again, and a new life withdraws it at once.
        std::fs::write(project.join("listed-unused.jsonl"), "{}\n").unwrap();
        assert_eq!(list("/sessions").await.len(), 5);
        store.register_managed_as("listed-unused", "/work/listed", "claude", None, None);
        assert_eq!(list("/sessions").await.len(), 6);

        // Evicted from memory, the same answers come from history.
        let evicted = ApiState {
            store: SessionStore::new(),
            ..restarted.clone()
        };
        for (name, unused) in [("counted", None), ("copied", None), ("named", Some(true))] {
            let (_, body) = request(evicted.clone(), get(&format!("/sessions/{}", id(name)))).await;
            let row: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(row["never_written"].as_bool(), unused, "{name}: {row}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn state_only_session_list_omits_transcript_derived_usage() {
        let state = test_state();
        state
            .store
            .register_managed("reconcile", "/tmp/proj", "codex");
        let (status, body) = request(state, get("/sessions?state_only=true")).await;
        assert_eq!(status, StatusCode::OK);
        let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(rows[0]["session_id"], "reconcile");
        assert_eq!(rows[0]["mode"], "input");
        assert!(rows[0].get("updated_at").is_some());
        assert!(rows[0].get("usage").is_none());
    }

    /// The first list after an update that saved no usage: it must not wait
    /// for the transcripts, and the per-session read supplies what it left out.
    #[tokio::test]
    async fn a_ready_usage_list_leaves_out_what_a_long_transcript_has_not_given_yet() {
        let state = test_state();
        let dir = std::env::temp_dir().join(format!("claudemon-ready-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::session::transcript::allow_root(&dir);
        let row = format!(
            "{}\n",
            json!({"type": "assistant", "message": {"id": "m1", "model": "claude-opus-4-8",
                "usage": {"input_tokens": 1_000_000, "output_tokens": 0}}})
        );
        let long = format!("{row}{}\n", " ".repeat(READY_USAGE_BYTES as usize));
        for (id, text) in [("short", &row), ("long", &long)] {
            let path = dir.join(format!("{id}.jsonl"));
            std::fs::write(&path, text).unwrap();
            let hook = json!({"hook_event_name": "SessionStart", "session_id": id,
                "cwd": "/tmp/proj", "transcript_path": path});
            state.store.ingest(serde_json::from_value(hook).unwrap());
        }
        let read = |uri: &'static str| {
            let state = state.clone();
            async move {
                let (status, body) = request(state, get(uri)).await;
                assert_eq!(status, StatusCode::OK);
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let row_of = |rows: Value, id: &str| {
            let rows = rows.as_array().unwrap().clone();
            rows.into_iter().find(|r| r["session_id"] == id).unwrap()
        };
        let first = read("/sessions?ready_usage=true").await;
        let short = row_of(first.clone(), "short");
        assert_eq!(short["usage"]["cost_usd"], 5.0);
        assert!(short.get("usage_pending").is_none());
        let pending = row_of(first, "long");
        assert_eq!(pending["usage_pending"], true);
        assert!(pending.get("usage").is_none(), "unknown, not zero");
        let one = read("/sessions/long?ready_usage=true").await;
        assert_eq!(one["usage_pending"], true, "asking did not read it");

        // The read that does wait, after which the list has it too.
        let one = read("/sessions/long").await;
        assert_eq!(one["usage"]["cost_usd"], 5.0);
        assert!(one.get("usage_pending").is_none());
        let after = row_of(read("/sessions?ready_usage=true").await, "long");
        assert_eq!(after["usage"]["cost_usd"], 5.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn local_snapshot_publishes_the_owner_selection_and_resolved_window() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let selection =
            crate::session::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        state
            .store
            .set_requested_model_selection("sess-1", &selection);

        let (status, body) = request(state, get("/sessions/sess-1")).await;
        assert_eq!(status, StatusCode::OK);
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["requested_model"], "opus[1m]");
        assert_eq!(value["requested_selection"]["model"], "opus");
        assert_eq!(value["requested_selection"]["context_window"], 1_000_000);
        assert_eq!(value["resolved_context_window"], 1_000_000);
        assert_eq!(value["usage"]["context_limit"], 1_000_000);
    }

    #[tokio::test]
    async fn a_live_request_publishes_when_the_prompt_cache_expires() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (_, body) = request(state.clone(), get("/sessions/sess-1")).await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("prompt_cache").is_none(), "nothing seen: {value}");

        let conv = ConversationStore::new();
        let mut mode = crate::session::SessionMode::Input;
        let mut acc = crate::providers::UsageAcc::default();
        crate::providers::apply_updates(
            &state.store,
            &conv,
            "sess-1",
            vec![crate::providers::AgentUpdate::ApiRequest {
                at_ms: Some(1_000_000),
                message_id: None,
                ttl_seconds: None,
                context_tokens: 120_000,
                model: Some("gpt-5-codex".into()),
            }],
            &mut mode,
            &mut acc,
        );
        let (_, body) = request(state, get("/sessions/sess-1")).await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        let cache = &value["prompt_cache"];
        assert_eq!(cache["last_request_at"], 1_000_000);
        assert_eq!(cache["expires_at"], 1_600_000);
        assert_eq!(cache["ttl_seconds"], 600);
        assert_eq!(cache["context_tokens"], 120_000);
        assert_eq!(cache["estimated"], true);
        assert!(
            cache["cold_cost_usd"].as_f64().unwrap() > cache["warm_cost_usd"].as_f64().unwrap()
        );
    }

    #[tokio::test]
    async fn sparse_snapshot_keeps_unknown_owner_fields_absent() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");

        let (_, body) = request(state, get("/sessions/sess-1")).await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("requested_selection").is_none(), "{value}");
        assert!(value.get("resolved_context_window").is_none(), "{value}");
        assert!(value.get("requested_model").is_none(), "{value}");
    }

    #[tokio::test]
    async fn canonical_publication_survives_db_restart_and_hydration() {
        let state = test_state();
        let selection =
            crate::session::windows::normalize_persisted_model_selection("sonnet[1m]").unwrap();
        state
            .db
            .record_event_with_spawn_facts(
                &crate::session::HookEvent {
                    event: "SessionStart".into(),
                    session_id: "restored".into(),
                    cwd: Some("/tmp/proj".into()),
                    timestamp: None,
                    payload: serde_json::Map::new(),
                },
                crate::store::SpawnFacts {
                    requested_selection: Some(&selection),
                    ..Default::default()
                },
            )
            .unwrap();

        let restored = SessionStore::new();
        restored.hydrate(state.db.load_recent_sessions(10).unwrap());
        let restarted = ApiState {
            store: restored,
            db: state.db,
            conv: ConversationStore::new(),
        };
        let (_, body) = request(restarted, get("/sessions/restored")).await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["requested_selection"]["model"], "sonnet");
        assert_eq!(value["requested_selection"]["context_window"], 1_000_000);
        assert_eq!(value["resolved_context_window"], 1_000_000);
    }

    #[tokio::test]
    async fn update_and_snapshot_publish_the_same_owner_fields() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let selection =
            crate::session::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        state
            .store
            .set_requested_model_selection("sess-1", &selection);
        let session = state.store.get("sess-1").unwrap();
        let update: Value = serde_json::from_str(
            &serialize_session_update(crate::session::store::SessionUpdate {
                session_id: "sess-1".into(),
                event: "Managed".into(),
                state: session,
            })
            .unwrap(),
        )
        .unwrap();

        let (_, body) = request(state, get("/sessions/sess-1")).await;
        let snapshot: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            update["state"]["requested_selection"],
            snapshot["requested_selection"]
        );
        assert_eq!(
            update["state"]["resolved_context_window"],
            snapshot["resolved_context_window"]
        );
    }

    #[tokio::test]
    async fn early_356380_tokens_disprove_raw_200k_without_erasing_requested_1m() {
        let dir = crate::testtmp::dir();
        crate::session::transcript::allow_root(&dir);
        let transcript_path = dir.join("early-1m.jsonl");
        let row = json!({
            "type": "assistant",
            "message": {
                "id": "msg-1",
                "model": "claude-opus-5",
                "usage": {
                    "input_tokens": 356_380,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 1
                }
            }
        });
        std::fs::write(&transcript_path, format!("{row}\n")).unwrap();

        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        let selection =
            crate::session::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        state
            .store
            .set_requested_model_selection("sess-1", &selection);
        state.store.ingest(crate::session::HookEvent {
            event: "SessionStart".into(),
            session_id: "sess-1".into(),
            cwd: Some("/tmp/proj".into()),
            timestamp: None,
            payload: serde_json::from_value(json!({
                "transcript_path": transcript_path.to_string_lossy()
            }))
            .unwrap(),
        });
        state.store.apply_status_line(
            "sess-1",
            crate::session::StatusLine {
                context_window_size: Some(200_000),
                ..Default::default()
            },
        );

        let (_, body) = request(state, get("/sessions/sess-1")).await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["resolved_context_window"], 1_000_000, "{value}");
        assert_eq!(value["usage"]["context_limit"], 1_000_000, "{value}");
        assert_eq!(
            value["status_line"]["context_window_size"], 200_000,
            "raw provider evidence remains unchanged: {value}"
        );
    }

    #[tokio::test]
    async fn get_unknown_session_is_404() {
        let (status, body) = request(test_state(), get("/sessions/does-not-exist")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, b"session not found");
    }

    // --- list / read routes -------------------------------------------------

    #[tokio::test]
    async fn list_sessions_hides_and_reveals_via_include_archived() {
        // A fresh session is never archived, so it shows in both views; the
        // point here is that the query param parses and both paths return it.
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, body) = request(state.clone(), get("/sessions?include_archived=true")).await;
        assert_eq!(status, StatusCode::OK);
        let arr = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 1);
        // The archived flag is surfaced additively on each row.
        assert_eq!(arr[0]["archived"], false);
    }

    #[tokio::test]
    async fn summary_metadata_never_includes_usage_or_source() {
        let state = test_state();
        state
            .store
            .register_managed("summary-meta", "/private/project", "codex");
        let (status, body) = request(state, get("/sessions/summary-meta?summary_meta=1")).await;
        assert_eq!(status, StatusCode::OK);
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["projection"], "agent-status-access/v1");
        assert_eq!(value["session_id"], "summary-meta");
        assert_eq!(value.as_object().unwrap().len(), 4);
        assert!(!String::from_utf8_lossy(&body).contains("/private"));
        assert!(value.get("usage").is_none());
    }

    #[tokio::test]
    async fn get_session_returns_the_registered_state() {
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        let (status, body) = request(state, get("/sessions/sess-1")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(v["session_id"], "sess-1");
        assert_eq!(v["provider"], "codex");
        // usage + archived are decorated onto the base state.
        assert_eq!(v["archived"], false);
        assert!(v.get("usage").is_some());
    }

    #[tokio::test]
    async fn get_session_surfaces_a_set_plan() {
        use crate::session::state::{Plan, PlanStatus, PlanStep};
        let state = test_state();
        state.store.register_managed("sess-1", "/tmp/proj", "codex");
        state.store.set_plan(
            &state.conv,
            "sess-1",
            Plan {
                steps: vec![
                    PlanStep {
                        content: "explore".into(),
                        status: PlanStatus::Completed,
                        active_form: None,
                    },
                    PlanStep {
                        content: "build".into(),
                        status: PlanStatus::InProgress,
                        active_form: Some("Building".into()),
                    },
                ],
                updated_at: Some("2026-07-04T10:00:00Z".into()),
            },
        );
        let (status, body) = request(state, get("/sessions/sess-1")).await;
        assert_eq!(status, StatusCode::OK);
        let v = serde_json::from_slice::<Value>(&body).unwrap();
        // The plan auto-serializes on the session state, in the fixed wire shape.
        assert_eq!(v["plan"]["updatedAt"], "2026-07-04T10:00:00Z");
        assert_eq!(v["plan"]["steps"][0]["content"], "explore");
        assert_eq!(v["plan"]["steps"][0]["status"], "completed");
        assert_eq!(v["plan"]["steps"][1]["status"], "in_progress");
        assert_eq!(v["plan"]["steps"][1]["activeForm"], "Building");
    }

    #[tokio::test]
    async fn the_snapshot_carries_live_provider_status_at_top_level() {
        let state = test_state();
        state
            .store
            .register_managed("sess-1", "/tmp/proj", "claude");
        state.store.update_provider_status("sess-1", |s| {
            s.record_receipt("u1", "started", 5, false);
            s.set_fast_mode("off", Some("free"));
            s.hook_started(crate::session::provider_status::ActiveHook {
                id: "h".into(),
                name: "Stop".into(),
                event: "Stop".into(),
                started_at: 7,
            })
        });
        let (_, body) = request(state, get("/sessions/sess-1")).await;
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["message_receipts"],
            json!([{ "uuid": "u1", "state": "started", "at": 5 }])
        );
        assert_eq!(body["fast_mode"], "off");
        assert_eq!(body["fast_mode_disabled_reason"], "free");
        assert_eq!(
            body["active_hooks"],
            json!([{ "id": "h", "name": "Stop", "event": "Stop", "started_at": 7 }])
        );
        assert!(body.get("mcp_servers").is_none());
    }

    /// One that only History knows says which agents it had, also those of a
    /// workflow run from before its row had any.
    #[tokio::test]
    async fn a_session_only_history_knows_lists_its_agents() {
        let state = test_state();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("projects");
        crate::session::transcript::allow_root(&root);
        let main = root.join("-work/s.jsonl");
        let run = main.with_extension("").join("subagents/workflows/wf_1");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(&main, "").unwrap();
        let said = json!({"type": "assistant", "timestamp": "2026-01-02T03:04:05Z",
            "message": {"content": [{"type": "text", "text": "looking"}]}});
        std::fs::write(run.join("agent-ran.jsonl"), format!("{said}\n")).unwrap();

        let mut past = crate::session::SessionState::new("s".into(), Some("/work".into()));
        past.provider = "claude".into();
        past.transcript_path = Some(main.to_string_lossy().into_owned());
        let own = crate::session::state::SubagentInfo::new("own", "Explore", 1);
        past.subagents = vec![own];
        let facts = crate::store::history::HistoryFacts::from_state(&past);
        state.db.record_history(&[(facts, true)]).unwrap();

        let (status, body) = request(state.clone(), get("/sessions/s")).await;
        assert_eq!(status, StatusCode::OK);
        let row: Value = serde_json::from_slice(&body).unwrap();
        let ids = |key: &str| -> Vec<Value> {
            let all = row[key].as_array().cloned().unwrap_or_default();
            all.iter().map(|sub| sub["id"].clone()).collect()
        };
        assert_eq!(ids("subagents"), ["own"], "{row}");
        assert_eq!(ids("workflow_agents"), ["ran"]);
        assert_eq!(row["workflow_agents"][0]["workflowRun"], "wf_1");
        assert_eq!(row["workflow_agents"][0]["status"], "complete");
    }

    /// A session the idle shutdown stopped still says so once a week in
    /// memory is over and only its history row answers for it: that is what
    /// the hub resumes it on. One that ended does not, nor one ended while it
    /// was paused, before its eviction or after.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_evicted_idle_stop_is_still_told_apart_from_an_end() {
        use crate::daemon::api::test_support::post_json;
        use crate::session::{PendingWrite, SessionMode};
        use std::time::Duration;
        async fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
            for _ in 0..500 {
                if let Some(value) = probe() {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("condition never held");
        }
        let state = test_state();
        let (store, db) = (state.store.clone(), state.db.clone());
        crate::daemon::history::spawn(store.clone(), db.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut inputs = Vec::new();
        for id in ["paused", "closed", "closed-late", "ended"] {
            store.register_managed(id, "/w", "codex");
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let generation = store.claim_generation(id);
            store.register_managed_input(id, tx);
            store.set_managed_mode(id, SessionMode::Input, PendingWrite::Keep);
            until(|| db.history_row(id).unwrap()).await;
            inputs.push((id, rx, generation));
        }
        assert!(store.terminate_managed("ended"));
        let mut stopped = store.stop_idle_sessions(Duration::ZERO);
        stopped.sort();
        assert_eq!(stopped, ["closed", "closed-late", "paused"]);
        for (id, _, generation) in &inputs {
            assert!(store.deregister_managed(id, *generation));
        }
        let reason = |id: &str| db.history_row(id).unwrap().unwrap().stop_reason;
        until(|| reason("closed-late")).await;
        let end = |id: &str| {
            let end = post_json(
                &format!("/sessions/{id}/signal"),
                serde_json::json!({ "signal": "SIGTERM" }),
            );
            let state = state.clone();
            async move { request(state, end).await.0.as_u16() }
        };
        assert_eq!(end("closed").await, 200);
        assert_eq!(store.get("closed").unwrap().stop_reason, None);
        until(|| reason("closed").is_none().then_some(())).await;
        until(|| {
            let ended = db.history_row("ended").unwrap().unwrap().ended_at;
            ended.filter(|_| reason("paused").is_some())
        })
        .await;

        let later = time::OffsetDateTime::now_utc().unix_timestamp()
            + crate::session::state::ARCHIVE_AFTER_SECONDS
            + 60;
        assert_eq!(store.evict_stale_stopped_at(later), 4);
        assert_eq!(end("closed-late").await, 200);
        assert_eq!(end("ended").await, 404, "there is nothing left to end");
        for (id, reason) in [
            ("paused", Some("idle")),
            ("closed", None),
            ("closed-late", None),
            ("ended", None),
        ] {
            let (status, body) = request(state.clone(), get(&format!("/sessions/{id}"))).await;
            assert_eq!(status.as_u16(), 200);
            let row: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(row["mode"], "stopped", "{row}");
            assert_eq!(row["stop_reason"].as_str(), reason, "{id}: {row}");
        }
    }
}
