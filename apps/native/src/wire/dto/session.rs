//! Session rows: the hub's `sessions.snapshot` / `sessions.snapshots` row (and the
//! engine fields it relays) parsed into the [`Session`] read model.
//!
//! The row is loose JSON with camelCase and snake_case aliases, partial
//! reconciliations and whole daemon rows; this module is where those shapes
//! are known. [`Session`] itself (in `sessions::session`) only answers
//! questions about the state it holds.
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::{JobId, PendingRequestId, Provider, SessionMode, Transport};
use crate::launch::model_catalog::learn_alias_version;
use crate::sessions::session::Session;
use crate::sessions::slash_commands::SlashCommand;
use crate::usage::prompt_cache::PromptCache;

/// The session id a row names (`sessionId`, or the engine's `session_id`),
/// when it names one.
pub fn session_id(row: &Value) -> Option<&str> {
    Session::id_of(row)
}

/// Fold one row into `session`: fields the row carries replace what it held,
/// fields it omits keep their value (see [`Session::merge`]).
pub fn merge_session_row(session: &mut Session, row: &Value) {
    session.merge(row);
}

impl Session {
    pub fn id_of(value: &Value) -> Option<&str> {
        value
            .get("sessionId")
            .or_else(|| value.get("session_id"))?
            .as_str()
            .filter(|s| !s.is_empty())
    }

    pub fn merge(&mut self, value: &Value) {
        self.telemetry.merge(value);
        self.context.merge(value);
        self.queue.merge(value);
        // A whole daemon row always carries `compacting`; an optional field it
        // omits has cleared. Partial rows (state-only reconciliations, a
        // launch receipt) leave those fields as they were.
        let full = value.get("compacting").is_some_and(Value::is_boolean);
        self.status.merge(value, full);
        self.merge_extras(value, full);
        if let Some(plan) = value.get("plan") {
            self.plan = crate::conversation::plan::Plan::from_row(plan);
        }
        let text = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| value.get(name).and_then(Value::as_str))
        };
        for (target, names) in [
            (
                &mut self.label,
                &["label", "customName", "name", "title"][..],
            ),
            (&mut self.model, &["model"][..]),
            (&mut self.cwd, &["cwd"][..]),
        ] {
            if let Some(s) = text(names) {
                *target = s.to_owned();
            }
        }
        if let Some(id) = text(&["sessionId", "session_id"]) {
            self.id = id.into();
        }
        if let Some(parent) = text(&["parentSessionId", "parent_session_id"]) {
            self.parent_session_id = parent.into();
        }
        if let Some(job) = text(&["jobId"]) {
            self.job_id = Some(job.into()).filter(|job: &JobId| !job.is_empty());
        }
        // An empty provider or transport is an unreported one.
        if let Some(provider) = text(&["provider"]) {
            self.provider = Some(provider)
                .filter(|p| !p.is_empty())
                .map(Provider::from)
                .unwrap_or_default();
        }
        if let Some(transport) = text(&["transport"]) {
            self.transport = Some(transport)
                .filter(|t| !t.is_empty())
                .map(Transport::from)
                .unwrap_or_default();
        }
        if let Some(mode) = text(&["mode", "ambientState"]) {
            self.mode = Some(mode).filter(|m| !m.is_empty()).map(SessionMode::from);
        }
        // The hub marks only starting rows; a row that names a state without
        // the mark has left that phase.
        if let Some(starting) = value.get("starting").and_then(Value::as_bool) {
            self.starting_flag = starting;
        } else if value.get("mode").is_some() || value.get("ambientState").is_some() {
            self.starting_flag = false;
        }
        let selected_before = self.model.clone();
        if let Some(model) = value
            .pointer("/requestedSelection/model")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/settings/model").and_then(Value::as_str))
        {
            self.model = model.to_owned();
            self.context_window = if value.get("requestedSelection").is_some() {
                value
                    .pointer("/requestedSelection/contextWindow")
                    .and_then(Value::as_u64)
            } else {
                value
                    .pointer("/settings/contextWindow")
                    .and_then(Value::as_u64)
            };
        } else if value.get("model").is_none()
            && let Some(model) = value.pointer("/usage/model").and_then(Value::as_str)
            && !model.is_empty()
        {
            self.model = model.to_owned();
        }
        // A new selection makes the last runtime report describe the old one.
        if self.model != selected_before {
            let stale = std::mem::take(&mut self.runtime_model);
            if !stale.is_empty() {
                self.stale_runtime_model = stale;
            }
        }
        if let Some(effort) = value
            .pointer("/settings/effort")
            .or_else(|| value.get("effort"))
            .and_then(Value::as_str)
        {
            self.effort = crate::conversation::presentation::head(effort.trim(), 32);
        }
        if let Some(model) = [
            "/statusLine/modelDisplay",
            "/status_line/model_display",
            "/usage/model",
        ]
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_str))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| crate::conversation::presentation::head(m, 128))
        .filter(|m| *m != self.stale_runtime_model)
        {
            self.stale_runtime_model.clear();
            self.runtime_model = model;
            // An alias session that reports its running model in this update
            // says which version that alias means now, for every label that
            // only knows the alias. A report kept from an earlier update
            // (perhaps of another selection) teaches nothing.
            learn_alias_version(&self.model, &self.runtime_model);
        }
        if let Some(commands) = value.get("slashCommands") {
            self.slash_commands = SlashCommand::parse(commands);
        }
        if let Some(skills) = value.pointer("/statusLine/capabilities/inventory/skills") {
            replace_shared(
                &mut self.skills,
                bounded_inventory(skills, &["name", "description", "origin", "path"]),
            );
        }
        if let Some(items) = value.get("subagents") {
            // Keep unfinished children before filling remaining slots with
            // recent finishes. Appending a completed sibling must never evict
            // an older child that is still running or waiting for approval.
            let selected = prioritized_children(items, &self.subagents);
            let mut projected = bounded_inventory(
                &selected,
                &[
                    "id",
                    "toolUseId",
                    "description",
                    "type",
                    "status",
                    "model",
                    "lastToolName",
                    "lastToolSummary",
                    "tokens",
                    "costUSD",
                    "toolCalls",
                    "startedAt",
                    "completedAt",
                    "sessionId",
                    "lastActivity",
                    "tokenCount",
                    "totalCostUsd",
                    "durationMs",
                ],
            );
            // A supplied array owns membership; sparse entries preserve their
            // previously reported measurements without keeping removed agents.
            if let Some(rows) = projected.as_array_mut() {
                for row in rows {
                    if let Some(previous) = self
                        .subagents
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|previous| previous["id"] == row["id"] && row["id"].is_string())
                        .and_then(Value::as_object)
                    {
                        let old = Value::Object(previous.clone());
                        let stamp = crate::sessions::child_agents::timestamp;
                        let before = stamp(&old, &["startedAt"]);
                        let incoming = stamp(row, &["startedAt"]);
                        let older_run = matches!((before, incoming), (Some(a), Some(b)) if b < a);
                        let older_finish = before == incoming
                            && crate::sessions::child_agents::provider_terminal(
                                row["status"].as_str().unwrap_or(""),
                            )
                            && matches!((stamp(&old, &["completedAt"]), stamp(row, &["completedAt"])), (Some(a), Some(b)) if b < a);
                        if older_run || older_finish {
                            *row = old;
                            continue;
                        }
                        for (key, value) in previous {
                            row.as_object_mut()
                                .unwrap()
                                .entry(key.clone())
                                .or_insert_with(|| value.clone());
                        }
                    }
                    if crate::sessions::child_agents::provider_active(
                        row["status"].as_str().unwrap_or(""),
                    ) {
                        row["completedAt"] = Value::Null;
                        row["durationMs"] = Value::Null;
                    }
                }
            }
            replace_shared(&mut self.subagents, projected);
        }
        if let Some(count) = ["background_tasks", "backgroundTasks"]
            .iter()
            .find_map(|key| value.get(*key).and_then(Value::as_u64))
        {
            self.background_tasks = u32::try_from(count).unwrap_or(u32::MAX);
            // The daemon always sends the count and omits an empty list, so a
            // row with the count and no list has no tasks left.
            if value.get("background_task_list").is_none() {
                self.tasks.clear();
            }
        }
        if let Some(list) = value.get("background_task_list") {
            self.tasks = crate::sessions::background_tasks::parse(list);
        }
        if let Some(items) = value.get("workflows") {
            replace_shared(
                &mut self.workflows,
                bounded_inventory(
                    items,
                    &["runId", "toolUseId", "name", "description", "status"],
                ),
            );
        }
        if value.get("status").and_then(Value::as_str) == Some("ended") {
            self.mode = Some(SessionMode::Stopped);
        }
        // A row without the key (a state-only reconciliation) keeps what the
        // last full one said; an explicit null clears it.
        if let Some(cache) = ["promptCache", "prompt_cache"]
            .iter()
            .find_map(|name| value.get(*name))
        {
            self.prompt_cache = PromptCache::parse(cache);
        }
        if let Some(manager) = ["isWakeTarget", "isFleetManager"]
            .iter()
            .filter_map(|name| value.get(*name).and_then(Value::as_bool))
            .reduce(|a, b| a || b)
        {
            self.wake_target = manager;
        }
        if let Some(status) = ["statusLine", "status_line"]
            .iter()
            .find_map(|name| value.get(*name))
            .filter(|status| status.is_object())
        {
            self.limits.merge(status);
        }
        if let Some(mode) = ["/livePermissionMode", "/settings/permissionMode"]
            .iter()
            .find_map(|path| value.pointer(path).and_then(Value::as_str))
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
        {
            self.permission_mode = crate::conversation::presentation::head(mode, 32);
        }
        for (target, name) in [
            (&mut self.approval, "pendingApproval"),
            (&mut self.questions, "pendingQuestions"),
        ] {
            if let Some(v) = value.get(name) {
                *target = (!v.is_null()).then(|| v.clone());
            }
        }
        if let Some(pending) = value.get("pending") {
            if value.get("pendingApproval").is_none() {
                self.approval = (pending["kind"] == "approval").then(|| pending.clone());
            }
            if value.get("pendingQuestions").is_none() {
                self.questions =
                    (pending["kind"] == "question").then(|| pending["questions"].clone());
            }
        }
        // The card id moves with the card: any row that says what is pending
        // says which card it is (the hub drops `pendingRequestId` when the
        // card has none).
        if full
            || [
                "pendingRequestId",
                "pendingApproval",
                "pendingQuestions",
                "pending",
            ]
            .iter()
            .any(|key| value.get(*key).is_some())
        {
            self.pending_request_id = value
                .get("pendingRequestId")
                .and_then(Value::as_str)
                .or_else(|| {
                    self.approval
                        .as_ref()
                        .and_then(|a| a.get("requestId"))
                        .and_then(Value::as_str)
                })
                .filter(|id| !id.is_empty() && id.len() <= 256)
                .map(PendingRequestId::from);
            self.elicitation_server = (value.get("pendingQuestionSource").and_then(Value::as_str)
                == Some("elicitation"))
            .then(|| value.get("elicitationServer").and_then(Value::as_str))
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| crate::conversation::presentation::head(s, 128));
        }
        if self.approval.is_none() && self.questions.is_none() {
            self.pending_request_id = None;
        }
        if self.questions.is_none() {
            self.elicitation_server = None;
        }
    }

    /// Compaction state, the CLI's observed mode and the Codex extras.
    fn merge_extras(&mut self, value: &Value, full: bool) {
        let field = |names: &[&str]| names.iter().find_map(|name| value.get(*name));
        let text = |v: &Value, limit: usize| {
            crate::conversation::presentation::head(v.as_str().unwrap_or("").trim(), limit)
        };
        if let Some(compacting) = field(&["compacting"]).and_then(Value::as_bool) {
            self.compacting = compacting;
        }
        if let Some(count) = field(&["compaction_count", "compactionCount"]).and_then(Value::as_u64)
        {
            self.compaction_count = count;
        }
        match field(&["last_compact_at", "lastCompactAt"]) {
            // claudemon reports Unix seconds; the row keeps milliseconds.
            Some(at) => {
                self.last_compact_at = at
                    .as_i64()
                    .filter(|s| *s > 0)
                    .map(|s| s.saturating_mul(1000))
            }
            None if full => self.last_compact_at = None,
            None => {}
        }
        match field(&["observedPermissionMode", "permission_mode"]) {
            Some(mode) => self.observed_permission_mode = text(mode, 32),
            None if full => self.observed_permission_mode.clear(),
            None => {}
        }
        match field(&["goal"]) {
            Some(goal) => self.goal = crate::sessions::codex_extras::Goal::parse(goal),
            None if full => self.goal = None,
            None => {}
        }
        match field(&["threadName", "thread_name"]) {
            Some(name) => self.thread_name = text(name, 200),
            None if full => self.thread_name.clear(),
            None => {}
        }
        match field(&["windowsSandbox", "windows_sandbox"]) {
            Some(sandbox) => {
                self.windows_sandbox = crate::sessions::codex_extras::Sandbox::parse(sandbox)
            }
            None if full => self.windows_sandbox = None,
            None => {}
        }
        match field(&["pullRequest"]) {
            Some(link) => self.pull_request = crate::workspace::pull_requests::Link::parse(link),
            None if full => self.pull_request = None,
            None => {}
        }
        match field(&["collaborationMode", "collaboration_mode"]) {
            Some(mode) => self.collaboration_mode = Some(text(mode, 32)).filter(|m| !m.is_empty()),
            None if full => self.collaboration_mode = None,
            None => {}
        }
    }
}

fn prioritized_children(value: &Value, previous: &Value) -> Value {
    use crate::sessions::child_agents::{MAX_PROVIDER_CHILDREN, provider_terminal};
    let Some(rows) = value.as_array() else {
        return Value::Array(Vec::new());
    };
    fn status<'a>(row: &'a Value, previous: &'a Value) -> Option<&'a str> {
        row["status"].as_str().or_else(|| {
            previous
                .as_array()?
                .iter()
                .find(|old| old["id"] == row["id"] && row["id"].is_string())?["status"]
                .as_str()
        })
    }
    let mut keep = std::collections::BTreeSet::new();
    for priority in 0..3 {
        for (ix, row) in rows.iter().enumerate() {
            let state = status(row, previous).unwrap_or("");
            if provider_terminal(state) {
                continue;
            }
            let was_live = previous.as_array().into_iter().flatten().any(|old| {
                old["id"] == row["id"]
                    && row["id"].is_string()
                    && !provider_terminal(old["status"].as_str().unwrap_or(""))
            });
            let rank = if was_live {
                0
            } else if !state.is_empty() && state != "unknown" {
                1
            } else {
                2
            };
            if rank == priority && keep.len() < MAX_PROVIDER_CHILDREN {
                keep.insert(ix);
            }
        }
    }
    for ix in (0..rows.len()).rev() {
        if keep.len() == MAX_PROVIDER_CHILDREN {
            break;
        }
        keep.insert(ix);
    }
    Value::Array(keep.into_iter().map(|ix| rows[ix].clone()).collect())
}

/// Swap in `value` only when it differs, so an unchanged inventory keeps
/// sharing the allocation every published session list points at.
fn replace_shared(field: &mut Arc<Value>, value: Value) {
    if **field != value {
        *field = Arc::new(value);
    }
}

fn bounded_inventory(value: &Value, fields: &[&str]) -> Value {
    inventory_from(value, 0, fields)
}

fn inventory_from(value: &Value, skip: usize, fields: &[&str]) -> Value {
    Value::Array(
        value
            .as_array()
            .into_iter()
            .flatten()
            .skip(skip)
            .take(32)
            .map(|item| {
                let mut projected = serde_json::Map::new();
                for field in fields {
                    if let Some(text) = item[*field].as_str() {
                        projected.insert(
                            (*field).into(),
                            Value::String(crate::conversation::presentation::head(text, 512)),
                        );
                    }
                    if item[*field].is_number() {
                        projected.insert((*field).into(), item[*field].clone());
                    }
                    if item.get(*field).is_some_and(Value::is_null) {
                        projected.insert((*field).into(), Value::Null);
                    }
                }
                Value::Object(projected)
            })
            .collect(),
    )
}

/// A `recent` reply: `sessions.history`'s page (see
/// [`crate::sessions::history::history_page`]) or an older hub's bare
/// `sessions.recent` array. Anything else is no answer.
impl crate::requests::Reply for crate::sessions::history::HistoryList {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = reply
            .as_array()
            .or_else(|| reply.get("sessions").and_then(Value::as_array))?;
        let rows = rows
            .iter()
            .map(|row| {
                let mut session = Session::default();
                merge_session_row(&mut session, row);
                crate::sessions::history::HistoryRow {
                    session,
                    updated_at: row["updatedAt"].as_i64().unwrap_or(0),
                    hidden: row["hidden"] == true,
                }
            })
            .collect();
        Some(Self {
            paged: reply["history"] == true,
            query: reply["query"].as_str().unwrap_or("").to_owned(),
            next: reply["next"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            rows,
        })
    }
}

/// `agents.autoTitle` as `crate::sessions::titles::title_settings` reads
/// it; no answer unless an object.
impl crate::requests::Reply for crate::sessions::titles::TitleSettings {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(Self {
            enabled: reply["enabled"] != false,
            provider: reply["provider"].as_str().unwrap_or("").to_owned(),
            models: reply["models"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect(),
            legacy_model: reply["legacyModel"].as_str().unwrap_or("").to_owned(),
        })
    }
}

/// The default-shell setting (`crate::sessions::terminal::shell_settings`);
/// no answer unless an object.
impl crate::requests::Reply for crate::sessions::terminal::ShellSettings {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(Self {
            shell: reply["shell"].as_str().unwrap_or("").to_owned(),
            list_error: reply["listError"].as_str().map(str::to_owned),
            choices: crate::sessions::terminal::shell_choices(reply),
        })
    }
}

/// `sessions.rewindFiles` (a preview or a real rewind).
impl crate::requests::Reply for crate::sessions::session_controls::Rewind {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Self::parse(reply))
    }
}
