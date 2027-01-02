//! The existing desktop/headless snapshot projection. Provider facts are
//! retained alongside camelCase fields; unknown measurements stay unknown.
use crate::services::sessions::row::SessionRow;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use workspacer_kernel::{SessionMode, SessionStatus};

pub fn compat(mut snapshot: Value) -> Value {
    if snapshot["session_id"].as_str().unwrap_or("").is_empty() {
        return snapshot;
    }
    snapshot["sessionId"] = snapshot["session_id"].clone();
    snapshot["sparse"] = json!(true);
    if let Some(value) = snapshot.get("execution_engine").cloned() {
        snapshot["executionEngine"] = value;
    }
    let mode = snapshot["mode"].as_str().unwrap_or("").to_owned();
    snapshot["status"] = json!(SessionStatus::for_mode(&SessionMode::from_wire(&mode)));
    let background = snapshot["background_tasks"]
        .as_f64()
        .unwrap_or(0.0)
        .max(0.0) as u64;
    if background > 0 {
        snapshot["backgroundTasks"] = json!(background);
    }
    let ambient = match mode.as_str() {
        "responding" => Some("streaming"),
        "approval" => Some("waiting_approval"),
        "question" => Some("waiting_input"),
        "input" if background > 0 => Some("background"),
        "input" | "stopped" => Some("idle"),
        _ => None,
    };
    if let Some(ambient) = ambient {
        snapshot["ambientState"] = json!(ambient);
    }
    if let Some(at) = snapshot["updated_at"].as_str().and_then(parse_time) {
        snapshot["lastActivity"] = json!(at.unix_timestamp_nanos() / 1_000_000);
    }
    if let Some(usage) = snapshot["usage"].as_object() {
        let mut mapped = json!({"model":usage.get("model"),"contextTokens":usage.get("context_tokens"),"costUSD":usage.get("cost_usd")});
        for (from, to) in [
            ("context_limit", "contextLimit"),
            ("cache", "cache"),
            ("unpriced_tokens", "unpricedTokens"),
            ("priced_cost_usd", "pricedCostUSD"),
        ] {
            if let Some(value) = usage.get(from).filter(|v| !v.is_null()) {
                mapped[to] = value.clone();
            }
        }
        snapshot["usage"] = mapped;
    }
    // When the prompt cache expires (claudemon `session::prompt_cache`).
    // Clients judge warm/cold against their own clock, so it is copied whole.
    if let Some(cache) = snapshot["prompt_cache"].as_object() {
        let mut mapped = json!({});
        for (from, to) in [
            ("ttl_seconds", "ttlSeconds"),
            ("last_request_at", "lastRequestAt"),
            ("expires_at", "expiresAt"),
            ("context_tokens", "contextTokens"),
            ("estimated", "estimated"),
            ("model", "model"),
            ("cold_cost_usd", "coldCostUSD"),
            ("warm_cost_usd", "warmCostUSD"),
        ] {
            if let Some(value) = cache.get(from).filter(|v| !v.is_null()) {
                mapped[to] = value.clone();
            }
        }
        snapshot["promptCache"] = mapped;
    }
    // Live provider status (claudemon `session::provider_status`): delivery
    // receipts, MCP servers, running hooks and the CLI-reported fast mode.
    // Absent upstream means "nothing reported", and stays absent here. These
    // fields are new, so no client reads their snake_case spelling: they are
    // MOVED to camelCase rather than duplicated on every row.
    let object = snapshot
        .as_object_mut()
        .expect("a snapshot with a session id");
    for (from, to) in [
        ("message_receipts", "messageReceipts"),
        ("mcp_servers", "mcpServers"),
        ("fast_mode", "fastMode"),
        ("fast_mode_disabled_reason", "fastModeDisabledReason"),
        ("resume_refused", "resumeRefused"),
        ("start_failed", "startFailed"),
        ("exit_reason", "exitReason"),
        ("prompt_suggestion", "promptSuggestion"),
        // Stopped and proven never used: nothing to resume.
        ("never_written", "neverWritten"),
        // The agents of its workflow runs (`{…subagent, workflowRun}`).
        ("workflow_agents", "workflowAgents"),
    ] {
        if let Some(value) = object.remove(from).filter(|v| !v.is_null()) {
            object.insert(to.into(), value);
        }
    }
    if let Some(Value::Array(hooks)) = object.remove("active_hooks") {
        let mapped: Vec<Value> = hooks
            .iter()
            .map(|hook| {
                json!({"id":hook["id"],"name":hook["name"],"event":hook["event"],"startedAt":hook["started_at"]})
            })
            .collect();
        object.insert("activeHooks".into(), json!(mapped));
    }
    if let Some(retry) = object.remove("api_retry").filter(Value::is_object) {
        object.insert(
            "apiRetry".into(),
            json!({"attempt":retry["attempt"],"maxRetries":retry["max_retries"],
                "retryAt":retry["retry_at"],"status":retry["status"],"error":retry["error"]}),
        );
    }
    if let Some(value) = snapshot.get("tool_calls").cloned() {
        snapshot["totalToolCalls"] = value;
    }
    // Codex extras (claudemon `session::codex_controls`). `goal` is already
    // one camelCase word with camelCase fields.
    for (from, to) in [
        ("thread_name", "threadName"),
        ("windows_sandbox", "windowsSandbox"),
        ("collaboration_mode", "collaborationMode"),
        // Persistent mode resting between checks (unix ms).
        ("resting_until", "restingUntil"),
        ("previous_turn_ended_at", "previousTurnEndedAt"),
        // How its last turn ended: `{outcome, reason?, at}`.
        ("last_turn", "lastTurn"),
        // When it last asked, began, ended or was written to (unix ms).
        ("surfaced_at", "surfacedAt"),
        // Silent since (unix ms), and the interrupt nobody answered.
        ("quiet_since", "quietSince"),
        ("interrupt_unanswered", "interruptUnanswered"),
    ] {
        if let Some(value) = snapshot.get(from).filter(|v| !v.is_null()).cloned() {
            snapshot[to] = value;
        }
    }
    // The composer's `/` menu (claudemon `session::slash_commands`): each
    // entry is `{name, insert, description?, kind}`, already camel-safe.
    // Carried once: the snake_case original is moved, not copied.
    if let Some(commands) = snapshot
        .as_object_mut()
        .and_then(|row| row.remove("slash_commands"))
        .filter(Value::is_array)
    {
        snapshot["slashCommands"] = commands;
    }
    if let Some(selection) = snapshot["requested_selection"].as_object() {
        let mut mapped = json!({});
        for (from, to) in [("model", "model"), ("context_window", "contextWindow")] {
            if let Some(value) = selection.get(from) {
                mapped[to] = value.clone();
            }
        }
        snapshot["requestedSelection"] = mapped;
    }
    if let Some(value) = snapshot
        .get("resolved_context_window")
        .filter(|v| !v.is_null())
        .cloned()
    {
        snapshot["resolvedContextWindow"] = value;
    }
    if let Some(status) = snapshot["status_line"].as_object() {
        let mut mapped = json!({});
        for (from, to) in [
            ("model_display", "modelDisplay"),
            ("effort", "effort"),
            ("context_used_pct", "contextUsedPct"),
            ("context_window_size", "contextWindowSize"),
            ("total_input_tokens", "totalInputTokens"),
            ("total_output_tokens", "totalOutputTokens"),
            ("cached_input_tokens", "cachedInputTokens"),
            ("cost_usd", "costUSD"),
            ("five_hour_pct", "fiveHourPct"),
            ("five_hour_resets_at", "fiveHourResetsAt"),
            ("five_hour_window_minutes", "fiveHourWindowMins"),
            ("seven_day_pct", "sevenDayPct"),
            ("seven_day_resets_at", "sevenDayResetsAt"),
            ("seven_day_window_minutes", "sevenDayWindowMins"),
            ("monthly_pct", "monthlyPct"),
            ("monthly_resets_at", "monthlyResetsAt"),
            ("monthly_window_minutes", "monthlyWindowMins"),
            ("rate_limit_warning", "rateLimitWarning"),
            ("overage_out_of_credits", "overageOutOfCredits"),
            ("capabilities", "capabilities"),
            ("received_at", "receivedAt"),
        ] {
            mapped[to] = status.get(from).cloned().unwrap_or(Value::Null);
        }
        if status.get("context_usage_state") == Some(&json!("waiting_for_runtime_usage")) {
            mapped["contextUsageState"] = json!("waitingForRuntimeUsage");
        }
        if let Some(health) = status.get("context_health").and_then(Value::as_object) {
            let mut mapped_health = json!({});
            for (from, to) in [
                ("used_tokens", "usedTokens"),
                ("window_tokens", "windowTokens"),
                ("used_pct", "usedPct"),
                ("window_source", "windowSource"),
                ("observed_at", "observedAt"),
                ("epoch", "epoch"),
                ("provider", "provider"),
            ] {
                mapped_health[to] = health.get(from).cloned().unwrap_or(Value::Null);
            }
            mapped["contextHealth"] = mapped_health;
        }
        snapshot["statusLine"] = mapped;
    }
    snapshot["pendingApproval"] = Value::Null;
    snapshot["pendingQuestions"] = Value::Null;
    let pending = snapshot["pending"].clone();
    match pending["kind"].as_str() {
        Some("approval") => {
            let raw = &pending["raw"];
            let input = raw
                .get("tool_input")
                .or_else(|| raw.get("input"))
                .unwrap_or(raw);
            snapshot["pendingApproval"] = json!({"toolName":pending["tool"],"toolInput":input});
            // The card's "Always allow" choices: claudemon's
            // `raw.always_options`, each `{id, label, scope:"session", kind}`.
            // Present only when non-empty. A client grants ONE by sending
            // `sessions.approve {decision:"yes", alwaysOption:<id>}`; the legacy
            // `decision:"always"` stays a plain allow.
            if let Some(options) = raw
                .get("always_options")
                .and_then(Value::as_array)
                .filter(|options| !options.is_empty())
            {
                snapshot["pendingApproval"]["alwaysOptions"] = Value::Array(options.clone());
            }
            if let Some(id) = raw.get("pending_id").filter(|id| id.is_string()) {
                snapshot["pendingApproval"]["requestId"] = id.clone();
            }
        }
        Some("question") => {
            snapshot["pendingQuestions"] = pending["questions"].clone();
            // Who is asking: an MCP server (every question carries the mark
            // only claudemon's elicitation mapping sets, never input) or the
            // agent itself. Clients offer elicitation consent and links only
            // for `"elicitation"`.
            let server = pending["questions"].as_array().and_then(|questions| {
                let marks: Vec<Option<&str>> = questions
                    .iter()
                    .map(|q| q["elicitation"].as_str().filter(|s| !s.is_empty()))
                    .collect();
                marks
                    .iter()
                    .all(Option::is_some)
                    .then(|| marks.first().copied().flatten())
                    .flatten()
            });
            snapshot["pendingQuestionSource"] = json!(if server.is_some() {
                "elicitation"
            } else {
                "question"
            });
            if let Some(server) = server {
                snapshot["elicitationServer"] = json!(server);
            }
        }
        _ => (),
    }
    // The shown card's id, echoed as `requestId` on `sessions.approve` /
    // `sessions.answer` so an answer can never land on a newer card. Absent
    // when unknown (hook approvals, older daemons, OpenCode/Pi).
    match pending["raw"].get("pending_id").filter(|id| id.is_string()) {
        Some(id) => snapshot["pendingRequestId"] = id.clone(),
        None => {
            if let Some(obj) = snapshot.as_object_mut() {
                obj.remove("pendingRequestId");
            }
        }
    }
    // The permission mode the provider itself reports (claudemon
    // `permission_mode`), e.g. after an "Allow all edits this session" grant.
    if let Some(mode) = snapshot.get("permission_mode").filter(|m| m.is_string()) {
        snapshot["observedPermissionMode"] = mode.clone();
    }
    snapshot
}

/// Optional TUI cwd display names never replace a recorded/present label and
/// never label another hub's row using this host's local configuration.
pub fn with_cwd_name(mut row: Value, names: &Value) -> Value {
    if row.get("label").is_none()
        && !SessionRow::new(&row).is_remote()
        && let Some(cwd) = SessionRow::new(&row).cwd().filter(|cwd| !cwd.is_empty())
        && let Some(name) = names[cwd].as_str().filter(|name| !name.is_empty())
    {
        row["label"] = json!(name);
    }
    row
}

/// Lowest-precedence names: a Codex thread's own name (`thread/name/*` — the
/// Codex TUI's `/rename` or its automatic title), then a hub-written automatic
/// title (see `sessions::titles`). A launch label (or `sessions.rename`) and a
/// user's cwd rename both win, so a late title can never replace a name a
/// person gave in Workspacer.
pub fn with_auto_title(mut row: Value) -> Value {
    let unnamed = row["label"]
        .as_str()
        .is_none_or(|label| label.trim().is_empty());
    if unnamed && !SessionRow::new(&row).is_remote() {
        let named = |value: &Value| {
            value
                .as_str()
                .filter(|title| !title.trim().is_empty())
                .map(str::to_owned)
        };
        if let Some(title) =
            named(&row["thread_name"]).or_else(|| named(&row["autoTitle"]["title"]))
        {
            row["label"] = json!(title);
        }
    }
    row
}

pub(crate) fn parse_time(raw: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
}

pub fn layout_ids(layout: &Value) -> (BTreeSet<String>, bool) {
    fn text<'a>(row: &'a Value, key: &str) -> Result<Option<&'a str>, ()> {
        match row.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value)),
            _ => Err(()),
        }
    }
    fn rows(value: &Value) -> Result<&[Value], ()> {
        if value.is_null() {
            Ok(&[])
        } else {
            value.as_array().map(Vec::as_slice).ok_or(())
        }
    }
    fn object(value: &Value) -> Result<(), ()> {
        if value.is_object() || value.is_null() {
            Ok(())
        } else {
            Err(())
        }
    }
    let parsed = (|| -> Result<BTreeSet<String>, ()> {
        // Only a present agents array is a curation decision. Empty data or a
        // null/malformed agents field retains the no-layout fallback.
        let agents = layout
            .get("data")
            .and_then(|data| data.get("agents"))
            .and_then(Value::as_array)
            .ok_or(())?;
        let mut ids = BTreeSet::new();
        for agent in agents {
            object(agent)?;
            let global = match agent.get("global") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(global)) => *global,
                _ => return Err(()),
            };
            let mut selected = Vec::new();
            for key in ["sessionId", "lastSessionId"] {
                if let Some(id) = text(agent, key)?.filter(|id| !id.is_empty()) {
                    selected.push(id);
                }
            }
            for tab in rows(&agent["tabs"])? {
                object(tab)?;
                for pane in rows(&tab["panes"])? {
                    object(pane)?;
                    if let Some(id) = text(pane, "attachSessionId")?.filter(|id| !id.is_empty()) {
                        selected.push(id);
                    }
                }
            }
            // Validate even ignored Overview rows, as the Go typed decoder did.
            if !global {
                ids.extend(selected.into_iter().map(str::to_owned));
            }
        }
        Ok(ids)
    })();
    match parsed {
        Ok(ids) => (ids, true),
        Err(()) => (BTreeSet::new(), false),
    }
}
pub(crate) fn state_fields_valid(snapshot: &Value, strings: &[&str]) -> bool {
    snapshot.is_object()
        && strings
            .iter()
            .all(|key| snapshot[*key].is_null() || snapshot[*key].is_string())
        && (snapshot["archived"].is_null() || snapshot["archived"].is_boolean())
}
/// Process liveness without UI curation or a caller-specific locality rule.
pub fn live(snapshot: &Value) -> bool {
    if !state_fields_valid(snapshot, &["mode", "status"]) || snapshot["archived"] == true {
        return false;
    }
    let mode = snapshot["mode"].as_str().unwrap_or("");
    !matches!(mode, "unknown" | "stopped")
        && !(mode.is_empty() && SessionRow::new(snapshot).status_ended())
}
// Roster membership (which rows are listed and published) lives in
// `crate::services::sessions::roster`; `live` above is process liveness only.
/// One context's facts about a session row that the engine does not know:
/// Launch adds its lifecycle (phase, launch settings), Fleet its manager
/// replacement lineage. Contexts register one on `services::Services`.
pub(crate) trait SnapshotEnricher: Send + Sync {
    fn enrich_snapshot(&self, row: Value) -> Value;
}

/// The registered [`SnapshotEnricher`]s, applied in registration order. The
/// order is fixed where `Services` is built: Launch's lifecycle first, then
/// Fleet's replacement facts, which must see (and keep) the lifecycle's live
/// launch settings.
#[derive(Clone, Default)]
pub(crate) struct SnapshotEnrichers(Vec<Arc<dyn SnapshotEnricher>>);

impl SnapshotEnrichers {
    pub(crate) fn register(&mut self, enricher: Arc<dyn SnapshotEnricher>) {
        self.0.push(enricher);
    }
    /// `row` with every registered context's host metadata.
    pub(crate) fn apply(&self, row: Value) -> Value {
        self.0
            .iter()
            .fold(row, |row, enricher| enricher.enrich_snapshot(row))
    }
}

/// A session row by id, as some context reads it.
pub(crate) type RowLookup = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

/// The session row from the hub projection, with its host metadata: who owns
/// a dispatch record, whom a wake or progress note reaches.
pub(crate) fn local_lookup(rows: crate::services::Rows, enrichers: SnapshotEnrichers) -> RowLookup {
    Arc::new(move |id| {
        let row = rows.read().unwrap().get(id).cloned()?;
        Some(enrichers.apply(row))
    })
}

#[cfg(test)]
mod confirmed_control_tests {
    use super::*;
    use crate::services::{
        fleet::manager_replacements::ReplacementState,
        launch::agent_lifecycle::{LaunchEngine, LaunchPreparation, Lifecycle, Operation},
        launch::spawn_plan::Plan,
    };
    struct NoProcess;
    impl LaunchEngine for NoProcess {
        fn spawn<'a>(&'a self, _: &'a Plan) -> Operation<'a, Value> {
            Box::pin(async { anyhow::bail!("fixture must not launch a process") })
        }
        fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl LaunchPreparation for NoProcess {
        fn prepare<'a>(&'a self, _: &'a mut Plan, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { anyhow::bail!("fixture must not prepare a process") })
        }
        fn revoke<'a>(&'a self, _: &'a str, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    #[test]
    fn slash_commands_reach_clients_as_slash_commands() {
        let commands = json!([{"name": "compact", "insert": "/compact", "kind": "command"}]);
        let row = compat(json!({"session_id": "s", "slash_commands": commands.clone()}));
        assert_eq!(row["slashCommands"], commands);
        assert!(row.get("slash_commands").is_none(), "one copy only");
        assert!(
            compat(json!({"session_id": "s"}))
                .get("slashCommands")
                .is_none()
        );
    }
    #[test]
    fn prompt_cache_reaches_clients_in_camel_case() {
        let row = compat(json!({
            "session_id": "s", "mode": "stopped",
            "prompt_cache": {"ttl_seconds": 3600, "last_request_at": 1_000,
                "expires_at": 3_601_000, "context_tokens": 624_000, "estimated": false,
                "model": "claude-opus-4-8", "cold_cost_usd": 6.24, "warm_cost_usd": 0.312}
        }));
        assert_eq!(
            row["promptCache"],
            json!({"ttlSeconds": 3600, "lastRequestAt": 1_000, "expiresAt": 3_601_000,
                "contextTokens": 624_000, "estimated": false, "model": "claude-opus-4-8",
                "coldCostUSD": 6.24, "warmCostUSD": 0.312})
        );
        // Unknown prices stay absent rather than reading as free.
        let row = compat(
            json!({"session_id": "s", "prompt_cache": {"ttl_seconds": 600,
            "last_request_at": 1, "expires_at": 600_001, "context_tokens": 9, "estimated": true}}),
        );
        assert!(row["promptCache"].get("coldCostUSD").is_none());
        assert!(
            compat(json!({"session_id": "s"}))
                .get("promptCache")
                .is_none()
        );
    }
    #[tokio::test]
    async fn durable_live_controls_survive_lineage_recovery_without_changing_parent_role_or_profile()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launch.json");
        std::fs::write(&path,serde_json::to_vec(&json!({"manager":{"generation":"current","provider":"claude","cwd":dir.path(),"phase":"running","revocationPending":true,"receipt":{},"metadata":{"parentSessionId":"original-parent","settings":{"model":"original","effort":"low","permissionMode":"plan"}}}})).unwrap()).unwrap();
        let lifecycle =
            Lifecycle::open(path.clone(), Arc::new(NoProcess), Arc::new(NoProcess)).unwrap();
        let state = ReplacementState::open(dir.path().join("lineage.json")).unwrap();
        state.remember_child(json!({"sessionId":"manager","cwd":dir.path(),"isWakeTarget":true,"parentSessionId":"adopted-parent","settings":{"model":"saved-model","effort":"low","permissionMode":"plan","profileId":"retained-profile"}})).unwrap();
        assert!(lifecycle.note_live_control("manager","current",&json!({"settings":{"model":"confirmed-model","effort":"high","permissionMode":"default"},"livePermissionMode":"default"})).await.unwrap());
        let lifecycle = Lifecycle::open(path, Arc::new(NoProcess), Arc::new(NoProcess)).unwrap();
        let with_host_metadata =
            |row: Value,
             lifecycle: Option<&Arc<Lifecycle>>,
             state: Option<&Arc<ReplacementState>>| {
                let mut enrichers = SnapshotEnrichers::default();
                if let Some(lifecycle) = lifecycle {
                    enrichers.register(lifecycle.clone());
                }
                if let Some(state) = state {
                    enrichers.register(state.clone());
                }
                enrichers.apply(row)
            };
        let row = with_host_metadata(
            json!({"sessionId":"manager","status":"active"}),
            Some(&lifecycle),
            Some(&state),
        );
        assert_eq!(
            row["settings"],
            json!({"model":"confirmed-model","effort":"high","permissionMode":"default","profileId":"retained-profile"})
        );
        assert_eq!(row["parentSessionId"], "adopted-parent");
        assert_eq!(row["isWakeTarget"], true);
        assert_eq!(row["livePermissionMode"], "default");
        let legacy = with_host_metadata(
            json!({"sessionId":"manager","settings":{"effort":"medium"}}),
            None,
            Some(&state),
        );
        assert_eq!(legacy["settings"]["effort"], "medium");
        assert_eq!(legacy["settings"]["model"], "saved-model");
        let remote = json!({"sessionId":"manager","hub":"peer","settings":{"model":"peer-model"}});
        assert_eq!(
            with_host_metadata(remote.clone(), Some(&lifecycle), Some(&state)),
            remote
        );
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;
    #[tokio::test]
    async fn registered_snapshots_list_the_live_and_curated_set() {
        let _engine_guard = crate::backend::ENGINE_TEST_LOCK.lock().await;
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        use std::sync::{Arc, RwLock};
        let root = tempfile::tempdir().unwrap();
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: root.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )
        .unwrap();
        engine.ready().await.unwrap();
        let mut options = crate::Options::default();
        options.engine = Some(engine.client());
        options.home_dir = Some(root.path().into());
        options.config_dir = Some(root.path().join("config"));
        let layout = Arc::new(RwLock::new(
            json!({"version":1,"data":{"agents":[{"lastSessionId":"stopped-curated"}]}}),
        ));
        options.upstream_layout = Some(layout.clone());
        let rows = options.session_snapshots.clone();
        let hub = crate::Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        for (id, mode) in [
            ("live-idle", "input"),
            ("live-working", "responding"),
            ("terminal", "unknown"),
            ("stopped-curated", "stopped"),
            ("stopped-old", "stopped"),
        ] {
            rows.write().unwrap().insert(
                id.into(),
                compat(json!({"session_id":id,"mode":mode,"updated_at":"2020-01-01T00:00:00Z"})),
            );
        }
        // The roster: no time window, so a just-stopped session that is not on
        // the sidebar (no open set here) and not curated is NOT listed; a stream
        // session still starting is listed and marked.
        let now = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        rows.write().unwrap().insert(
            "stopped-recent".into(),
            compat(json!({"session_id":"stopped-recent","mode":"stopped","updated_at":now})),
        );
        rows.write().unwrap().insert(
            "starting".into(),
            compat(json!({"session_id":"starting","mode":"unknown","transport":"stream"})),
        );
        let client = crate::client::Client::connect(&hub.handle()).await.unwrap();
        for method in ["sessions.snapshots"] {
            let rows = client.call(method, json!({})).await.unwrap();
            let ids: BTreeSet<_> = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["sessionId"].as_str().unwrap())
                .collect();
            assert_eq!(
                ids,
                ["live-idle", "live-working", "stopped-curated", "starting"].into(),
                "{method}"
            );
            let starting = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["sessionId"] == "starting")
                .unwrap();
            assert_eq!(starting["starting"], true, "{method}");
        }
        // Curation only ever adds: dropping it hides just the old curated row.
        *layout.write().unwrap() = json!({"version":2,"data":{"agents":[]}});
        let rows = client.call("sessions.snapshots", json!({})).await.unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 3);
        client.close();
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
        engine.shutdown().await.unwrap();
    }
}
