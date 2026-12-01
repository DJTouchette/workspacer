//! The Session read model: the sidebar and control fields projected from a
//! hub session row. The selected session's timeline lives in
//! [`crate::conversation::transcript`].
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::{JobId, PendingRequestId, Provider, SessionId, SessionMode, Transport};
use crate::launch::model_catalog::{
    context_window_label, learn_alias_version, model_display_name, model_family, model_is_pinned,
};
use crate::sessions::slash_commands::SlashCommand;
use crate::usage::{
    context_usage::ContextUsage, prompt_cache::PromptCache, usage_window::UsageWindows,
};

/// Deliberately project only sidebar/control fields: rich snapshots may carry
/// megabytes of conversation, which belongs to the selected transcript alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: SessionId,
    pub label: String,
    pub cwd: String,
    /// What the session is doing (`mode`, or the hub's `ambientState`
    /// overlay); `None` until a row reports it. Hub overlay values the
    /// engine's [`SessionMode`] does not name (`idle`, `working`,
    /// `background`, `starting`, `ended`...) arrive as
    /// [`SessionMode::Other`]; [`Session::mode_str`] reads either as text.
    pub mode: Option<SessionMode>,
    /// The hub lists this row as launching or resuming (`starting: true`):
    /// no runtime event yet. See [`Session::starting`].
    pub starting_flag: bool,
    /// How the engine drives the CLI; an unreported transport reads as PTY.
    pub transport: Transport,
    /// The provider family; an unreported provider reads as Claude (the
    /// only harness older daemons ran).
    pub provider: Provider,
    /// The session this one was launched under; empty for a top-level
    /// session. An empty id rather than `Option`, so lineage checks stay
    /// `is_empty()` / `==` against another session's id.
    pub parent_session_id: SessionId,
    /// The hub job that launched this session (`jobId`).
    pub job_id: Option<JobId>,
    /// Shared, not copied: the session list is rebuilt whenever any session
    /// changes, and these inventories are a session's largest fields.
    pub skills: Arc<Value>,
    pub subagents: Arc<Value>,
    pub workflows: Arc<Value>,
    pub model: String,
    /// Resolved model the runtime reports (`claude-opus-5-5`); never cleared
    /// by snapshots that omit it, unlike the selection alias in `model`.
    pub runtime_model: String,
    /// The report `runtime_model` held when the selection last changed. A
    /// snapshot that repeats it still describes the old selection (the status
    /// line has not caught up), so it is neither shown nor learned from.
    pub stale_runtime_model: String,
    pub context_window: Option<u64>,
    /// Reasoning effort the hub recorded for this session (launch or live
    /// switch); empty when it never named one (the provider default).
    pub effort: String,
    pub context: ContextUsage,
    pub telemetry: crate::sessions::child_agents::Telemetry,
    pub approval: Option<Value>,
    pub questions: Option<Value>,
    /// The hub marks a Fleet Manager with `isWakeTarget`. Its role (journal,
    /// tasks, workers) moves only through manager replacement, never through
    /// an ordinary handoff.
    pub wake_target: bool,
    /// Live permission mode when reported, else the launch setting, in the
    /// provider's own vocabulary (`default`, `bypassPermissions`, `ask`, `yolo`…).
    pub permission_mode: String,
    /// Background tasks the daemon counts as live (any transport).
    pub background_tasks: u32,
    /// What those tasks are, newest work first; Claude stream sessions only
    /// (PTY sessions report the count alone). See [`crate::sessions::background_tasks`].
    pub tasks: Vec<crate::sessions::background_tasks::Task>,
    /// When the session's prompt cache expires, as the daemon derives it
    /// (`session::prompt_cache` in claudemon). `None` until it has seen a
    /// request, or for a provider whose caching it cannot describe.
    pub prompt_cache: Option<PromptCache>,
    /// The account's usage windows as the session's status line reports them.
    pub limits: UsageWindows,
    /// Messages the hub holds for this session until its turn ends; see
    /// [`crate::sessions::message_queue`].
    pub queue: crate::sessions::message_queue::Queue,
    /// The task list the row reports (absent from older daemons); the
    /// transcript's `Plan` rows carry the same plan as it streams.
    pub plan: Option<crate::conversation::plan::Plan>,
    /// The id of the card on screen (`pendingRequestId`, or the approval's
    /// `requestId`): echoed on a decision or answer so it can never land on
    /// a newer card. `None` for hook approvals and older daemons.
    pub pending_request_id: Option<PendingRequestId>,
    /// The MCP server asking, when the pending question card is an MCP
    /// elicitation as the hub marks it (`pendingQuestionSource:
    /// "elicitation"` + `elicitationServer`). Never inferred from the card's
    /// shape: an agent can word its own question like anything.
    pub elicitation_server: Option<String>,
    /// The mode the CLI itself reports (`observedPermissionMode`), e.g. after
    /// an "Allow all edits this session" grant. Empty when not reported.
    pub observed_permission_mode: String,
    /// The provider is summarising the conversation out of its context.
    pub compacting: bool,
    pub compaction_count: u64,
    /// Epoch milliseconds of the last compaction (claudemon sends seconds).
    pub last_compact_at: Option<i64>,
    /// Codex: the thread's goal, its own name, Windows sandbox readiness and
    /// collaboration mode (`plan` / `default`; absent while plan mode is
    /// unavailable). See [`crate::sessions::codex_extras`].
    pub goal: Option<crate::sessions::codex_extras::Goal>,
    pub thread_name: String,
    pub windows_sandbox: Option<crate::sessions::codex_extras::Sandbox>,
    pub collaboration_mode: Option<String>,
    /// Receipts, MCP servers, hooks and fast mode as the provider reports
    /// them; see [`crate::sessions::provider_status`].
    pub status: crate::sessions::provider_status::Status,
    /// What the composer offers on `/` (the hub's `slashCommands`): Claude's
    /// commands and skills, Codex's skills. Kept when a row omits it.
    pub slash_commands: Vec<SlashCommand>,
    /// The pull request this session is linked to (the hub's `pullRequest`).
    pub pull_request: Option<crate::workspace::pull_requests::Link>,
}

impl Session {
    /// The provider's wire id (`claude`, `codex`, ...).
    pub fn provider_id(&self) -> &str {
        self.provider.as_str()
    }

    /// The mode as wire text, `""` while unreported. For the hub overlay
    /// values [`SessionMode`] does not name.
    pub fn mode_str(&self) -> &str {
        self.mode.as_ref().map_or("", SessionMode::as_str)
    }

    /// Whether the hub hands this session's attached images to the provider
    /// as real image input (Claude stream, Codex) rather than as a path the
    /// agent must read.
    pub fn takes_images(&self) -> bool {
        match self.provider {
            Provider::Claude => self.transport.is_stream(),
            Provider::Codex | Provider::Antigravity => true,
            _ => false,
        }
    }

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

    /// The access mode to show: what the CLI reports it is in, else the
    /// live or requested mode.
    pub fn access_mode(&self) -> &str {
        if self.observed_permission_mode.is_empty() {
            &self.permission_mode
        } else {
            &self.observed_permission_mode
        }
    }

    /// Codex plan (collaboration) mode is offered: the row says which
    /// collaboration mode is current.
    pub fn plan_mode_available(&self) -> bool {
        self.provider == Provider::Codex && self.collaboration_mode.is_some()
    }

    pub fn in_plan_mode(&self) -> bool {
        self.plan_mode_available() && self.collaboration_mode.as_deref() == Some("plan")
    }

    /// The card a decision or answer is for, as this view shows it.
    pub fn card(&self) -> Option<PendingRequestId> {
        self.pending_request_id.clone()
    }

    /// The model the runtime reports running, when it has said.
    fn observed_model(&self) -> &str {
        if self.runtime_model.is_empty() {
            self.telemetry.observed_model.trim()
        } else {
            self.runtime_model.trim()
        }
    }

    /// Human model name for display (see [`model_display_name`]): a pinned
    /// selection as chosen; otherwise the running model when it is the same
    /// line as the selection (so `opus` reads "Opus 5.5"), else the fresher
    /// selection. A 1M window, chosen or reported, reads "Opus 5.5 · 1M".
    pub fn display_model(&self) -> String {
        let selected = self.model.trim();
        let observed = self.observed_model();
        let id = if model_is_pinned(selected) {
            selected
        } else if !observed.is_empty()
            && (selected.is_empty() || model_family(observed) == model_family(selected))
        {
            observed
        } else {
            selected
        };
        let name = model_display_name(id);
        let windowed = |id: &str| model_display_name(id).contains(" · ");
        let wide = self
            .context_window
            .filter(|w| *w >= 1_000_000)
            .map(context_window_label)
            .or_else(|| {
                // A window the id itself does not carry, but the selection or
                // the report does.
                [selected, observed]
                    .into_iter()
                    .filter(|other| model_family(other) == model_family(id))
                    .find(|other| windowed(other))
                    .and_then(|other| {
                        model_display_name(other)
                            .rsplit_once(" · ")
                            .map(|(_, w)| w.to_owned())
                    })
            });
        match wide {
            Some(window) if !name.is_empty() && !name.contains(" · ") => {
                format!("{name} · {window}")
            }
            _ => name,
        }
    }

    pub fn title(&self) -> &str {
        if !self.label.is_empty() {
            &self.label
        } else if !self.cwd.is_empty() {
            self.cwd
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .unwrap_or(&self.cwd)
        } else {
            self.id.as_str()
        }
    }

    pub fn working(&self) -> bool {
        !self.stopped()
            && self.approval.is_none()
            && self.questions.is_none()
            && matches!(
                self.mode_str(),
                "responding" | "working" | "thinking" | "streaming" | "running"
            )
    }

    pub fn stopped(&self) -> bool {
        // `ended` is the hub's overlay for a finished row.
        self.mode
            .as_ref()
            .is_some_and(|mode| mode.is_stopped() || *mode == "ended")
    }

    /// Launching or resuming, before its first runtime event: the hub's
    /// `starting` mark, or a row still in `unknown` (the hub lists those only
    /// while they start; shells are filtered out before this). Never stopped.
    pub fn starting(&self) -> bool {
        !self.stopped() && (self.starting_flag || matches!(self.mode_str(), "unknown" | "starting"))
    }

    /// Mid-turn, or waiting on the user's decision: a message sent now is
    /// read inside the running turn (steered) rather than starting one, and
    /// the hub's queue holds anything that should wait for the turn to end.
    pub fn busy(&self) -> bool {
        !self.stopped()
            && (self.approval.is_some()
                || self.questions.is_some()
                || !matches!(
                    self.mode_str(),
                    "" | "input" | "idle" | "done" | "background"
                ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn image_sends_carry_upload_paths_and_only_stream_and_codex_take_them() {
        use crate::controller::Action;
        let send = |now| Action::SendImages {
            text: "look".into(),
            images: vec!["/u/m-1-abcdef01.png".into()],
            now,
        };
        let (method, params) = send(false).wire("a");
        assert_eq!(method, "agents.sendMessage");
        assert_eq!(
            params,
            serde_json::json!({"sessionId":"a","text":"look","images":[{"path":"/u/m-1-abcdef01.png"}]})
        );
        assert_eq!(send(true).wire("a").1["delivery"], "now");
        assert_eq!(send(true).draft_text(), Some("look"));
        let session = |provider: &str, transport: &str| Session {
            provider: provider.into(),
            transport: transport.into(),
            ..Default::default()
        };
        assert!(session("claude", "stream").takes_images());
        // A row without a provider reads as Claude.
        let mut unreported = Session::default();
        unreported.merge(&json!({"sessionId":"u","provider":"","transport":"stream"}));
        assert!(unreported.takes_images());
        assert!(session("codex", "").takes_images());
        assert!(!session("claude", "pty").takes_images());
        assert!(!session("opencode", "stream").takes_images());
    }

    /// The task list rides the daemon row: a PTY row has only the count, a
    /// row that drops the list (all tasks aged out) has none, and an update
    /// without either field leaves both alone.
    #[test]
    fn background_tasks_follow_the_daemon_row() {
        let mut session = Session::default();
        session.merge(
            &json!({"session_id":"s","background_tasks":2,"background_task_list":[
                {"id":"a","taskType":"local_bash","status":"running","startedAt":1},
                {"id":"b","taskType":"local_agent","status":"completed","startedAt":1,"endedAt":2}
            ]}),
        );
        assert_eq!(session.background_tasks, 2);
        assert_eq!(session.tasks.len(), 2);
        session.merge(&json!({"label":"renamed"}));
        assert_eq!(session.tasks.len(), 2, "an unrelated update keeps the list");
        session.merge(&json!({"session_id":"s","background_tasks":0}));
        assert_eq!(session.background_tasks, 0);
        assert!(
            session.tasks.is_empty(),
            "a row without the list has no tasks"
        );
        // A PTY row: the hub's camelCase count only.
        let mut pty = Session::default();
        pty.merge(&json!({"sessionId":"p","backgroundTasks":3}));
        assert_eq!(pty.background_tasks, 3);
        assert!(pty.tasks.is_empty());
    }

    #[test]
    fn sparse_aliases_do_not_clear_missing_fields_but_null_clears_approval() {
        let mut s = Session::default();
        s.merge(&json!({"session_id":"s", "sessionId":"s", "label":"Build", "mode":"approval", "pendingApproval":{"toolName":"Bash"}}));
        s.merge(&json!({"sessionId":"s", "cwd":"/tmp/repo"}));
        assert!(s.approval.is_some());
        assert_eq!(s.title(), "Build");
        s.merge(&json!({"sessionId":"s", "pendingApproval":null, "mode":"input"}));
        assert!(s.approval.is_none());
    }

    #[test]
    fn display_model_is_stable_however_the_runtime_reports_it() {
        // PTY sessions report Claude Code's display name, stream sessions
        // the resolved id; both read the same.
        for observed in ["claude-opus-5-5", "Opus 5.5", "Opus 5.5 (1M context)"] {
            let mut session = Session::default();
            session.merge(
                &json!({"requestedSelection":{"model":"opus","contextWindow":1_000_000},
                "statusLine":{"modelDisplay":observed}}),
            );
            assert_eq!(session.display_model(), "Opus 5.5 · 1M", "{observed}");
        }
        let mut session = Session::default();
        session.merge(&json!({"model":"opus[1m]"}));
        session.merge(&json!({"statusLine":{"modelDisplay":"claude-opus-5-5"}}));
        assert_eq!(session.display_model(), "Opus 5.5 · 1M");
        // Codex: the provider default reports its model; a pick is shown as is.
        let mut codex = Session {
            provider: "codex".into(),
            ..Default::default()
        };
        codex.merge(&json!({"statusLine":{"modelDisplay":"gpt-5.5-codex"}}));
        assert_eq!(codex.display_model(), "GPT-5.5 Codex");
        codex.merge(&json!({"requestedSelection":{"model":"gpt-5.4"}}));
        assert_eq!(codex.display_model(), "GPT-5.4");
    }

    #[test]
    fn display_model_prefers_running_model_only_when_it_matches_the_selection() {
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"opus"}, "statusLine":{"modelDisplay":"claude-opus-5-5"}}));
        assert_eq!(session.display_model(), "Opus 5.5");
        // Later snapshots with a bare alias or a null usage model keep it.
        session.merge(&json!({"model":"opus[1m]", "usage":{"model":null}}));
        assert_eq!(session.display_model(), "Opus 5.5 · 1M");
        // A fresh switch shows the new selection until the runtime reports it.
        session.merge(&json!({"requestedSelection":{"model":"sonnet"}}));
        assert_eq!(session.display_model(), "Sonnet");
        session.merge(&json!({"requestedSelection":{"model":"claude-sonnet-4-6"}}));
        assert_eq!(session.display_model(), "Sonnet 4.6");
    }

    #[test]
    fn session_model_uses_reported_usage_when_selection_is_absent() {
        let mut session = Session::default();
        session.merge(&json!({"usage":{"model":"reported-model"}}));
        assert_eq!(session.model, "reported-model");
        session.merge(&json!({"label":"Updated label"}));
        assert_eq!(session.model, "reported-model");
        session.merge(&json!({"requestedSelection":{"model":"selected-model"}, "usage":{"model":"old-model"}}));
        assert_eq!(session.model, "selected-model");
    }

    #[test]
    fn sessions_carry_card_ids_observed_modes_compaction_and_codex_extras() {
        let mut s = Session::default();
        s.merge(&json!({
            "sessionId":"a","provider":"claude","compacting":true,"compaction_count":2,
            "last_compact_at":1_700_000_000_i64,"livePermissionMode":"default",
            "observedPermissionMode":"acceptEdits","pendingRequestId":"req-7",
            "pendingApproval":{"toolName":"Bash","requestId":"req-7",
                "alwaysOptions":[{"id":"req-7:0","label":"Always allow Bash(ls:*) this session","scope":"session","kind":"addRules"}]}
        }));
        assert_eq!(s.card().unwrap(), "req-7");
        assert_eq!(s.access_mode(), "acceptEdits");
        assert!(s.compacting);
        assert_eq!(s.compaction_count, 2);
        assert_eq!(
            s.last_compact_at,
            Some(1_700_000_000_000),
            "seconds become ms"
        );
        // A state-only row keeps the card and the observed mode.
        s.merge(&json!({"sessionId":"a","mode":"approval"}));
        assert_eq!(s.card().unwrap(), "req-7");
        assert_eq!(s.access_mode(), "acceptEdits");
        // The card resolves: a full row without one clears both.
        s.merge(&json!({"sessionId":"a","compacting":false,"pendingApproval":null}));
        assert_eq!(s.card(), None);
        assert_eq!(s.access_mode(), "default");
        assert!(!s.compacting);
        let mut codex = Session::default();
        codex.merge(
            &json!({"sessionId":"c","provider":"codex","compacting":false,
            "goal":{"objective":"Ship it","status":"active"},"threadName":"Parser work",
            "windowsSandbox":{"ready":false,"status":"notConfigured"},"collaborationMode":"plan"}),
        );
        assert_eq!(codex.goal.as_ref().unwrap().objective, "Ship it");
        assert_eq!(codex.thread_name, "Parser work");
        assert!(codex.in_plan_mode());
        assert!(!codex.windows_sandbox.as_ref().unwrap().ready);
        codex.merge(&json!({"sessionId":"c","compacting":false}));
        assert!(codex.goal.is_none() && codex.windows_sandbox.is_none());
        assert!(!codex.plan_mode_available());
    }
}
