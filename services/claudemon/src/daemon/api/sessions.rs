//! Session list and read routes, and the publication shaping that keeps
//! the list, `/sessions/:id` and the state stream on one wire form.

use axum::{
    extract::{Path, Query},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::*;
use crate::session::{usage, SessionState};

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListSessionsQuery {
    /// Control-plane reconciliation after stream lag/reconnect. Return retained
    /// state only: do not read transcripts to derive usage for the whole fleet.
    #[serde(default)]
    pub(super) state_only: bool,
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

/// The daemon-owned session publication shape. The canonical request rides on
/// `SessionState` itself; the resolved window is deliberately derived from the
/// exact same owner resolver as `usage.context_limit`, never from an occupancy
/// percentage or a downstream guess.
pub(super) fn published_session_value(state: &SessionState, usage: &usage::Usage) -> Value {
    let mut value = serde_json::to_value(state).unwrap_or(Value::Null);
    if let (Some(object), Some(window)) = (value.as_object_mut(), usage.context_limit) {
        object.insert("resolved_context_window".into(), Value::from(window));
    }
    // When the session's prompt cache expires, from the same fold as `usage`
    // plus the live feed. Clients judge warm/cold against their own clock.
    if let (Some(object), Some(cache)) = (
        value.as_object_mut(),
        crate::session::prompt_cache::derive(state, usage),
    ) {
        object.insert(
            "prompt_cache".into(),
            serde_json::to_value(cache).unwrap_or(Value::Null),
        );
    }
    value
}

pub(super) fn serialize_session_update(
    update: crate::session::store::SessionUpdate,
) -> serde_json::Result<String> {
    let usage = usage::usage_for_session(&update.state);
    let state = published_session_value(&update.state, &usage);
    let mut value = serde_json::to_value(update)?;
    if let Some(object) = value.as_object_mut() {
        object.insert("state".into(), state);
    }
    serde_json::to_string(&value)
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
                let mut v = if state_only {
                    serde_json::to_value(&state).unwrap_or(Value::Null)
                } else {
                    let u = usage::usage_for_session(&state);
                    let mut v = published_session_value(&state, &u);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert(
                            "usage".to_string(),
                            serde_json::to_value(&u).unwrap_or(Value::Null),
                        );
                    }
                    v
                };
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("archived".to_string(), Value::Bool(archived));
                }
                Some(v)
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
            let u = tokio::task::spawn_blocking(move || usage::usage_for_session(&for_usage))
                .await
                .unwrap_or_default();
            let mut v = published_session_value(&state, &u);
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "usage".to_string(),
                    serde_json::to_value(&u).unwrap_or(Value::Null),
                );
                obj.insert("archived".to_string(), Value::Bool(archived));
            }
            Json(v).into_response()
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
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("archived".into(), Value::Bool(archived));
                }
                Json(v).into_response()
            }
            None => (StatusCode::NOT_FOUND, "session not found").into_response(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    // for `oneshot`
    use crate::daemon::api::test_support::{get, request, test_state};

    /// The published snapshot, per surface, for every case in
    /// `session::snapshot_cases`, pinned byte-for-byte by
    /// `contracts/session-snapshot-cases.json`. Set
    /// `WKS_UPDATE_SNAPSHOT_GOLDEN=1` to rewrite the file, and only when the
    /// wire is meant to change.
    #[test]
    fn published_snapshots_match_the_golden_cases() {
        use crate::session::snapshot_cases::{self, Surface};
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/session-snapshot-cases.json"
        );
        let published: Vec<(String, &str, Value)> = snapshot_cases::all()
            .into_iter()
            .map(|case| {
                let value = match case.surface {
                    Surface::Get => {
                        let mut v = published_session_value(&case.state, &case.usage);
                        let obj = v.as_object_mut().unwrap();
                        obj.insert("usage".into(), serde_json::to_value(&case.usage).unwrap());
                        obj.insert("archived".into(), Value::Bool(case.archived));
                        v
                    }
                    Surface::StateOnly => {
                        let mut v = serde_json::to_value(&case.state).unwrap();
                        let obj = v.as_object_mut().unwrap();
                        obj.insert("archived".into(), Value::Bool(case.archived));
                        v
                    }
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
            s.record_receipt("u1", "started", 5);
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
}
