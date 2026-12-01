use std::{collections::VecDeque, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_ROWS: usize = 2_000;
pub const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ROW_BYTES: usize = 64 * 1024;

/// Deliberately project only sidebar/control fields: rich snapshots may carry
/// megabytes of conversation, which belongs to the selected transcript alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: String,
    pub label: String,
    pub cwd: String,
    pub state: String,
    /// The hub lists this row as launching or resuming (`starting: true`):
    /// no runtime event yet. See [`Session::starting`].
    pub starting_flag: bool,
    pub transport: String,
    pub provider: String,
    pub parent_session_id: String,
    /// The hub job that launched this session (`jobId`); empty otherwise.
    pub job_id: String,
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
    pub pending_request_id: Option<String>,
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

/// One entry of the composer's `/` menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: String,
    /// The text the menu inserts (`/compact`, Codex's `$skill`).
    pub insert: String,
    pub description: String,
    /// The hub's `kind`: `"command"` or `"skill"` (empty when it sent none).
    pub kind: String,
}

/// Most menu entries kept per session.
pub const MAX_SLASH_COMMANDS: usize = 400;
/// Rows the composer's `/` menu shows before it scrolls.
pub const SLASH_MENU_ROWS: usize = 8;

/// The section a `/` menu entry is listed under while the user browses
/// (a bare `/`): built-in commands, skills, then each MCP server's prompts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlashGroup<'a> {
    Commands,
    Skills,
    Mcp(&'a str),
}

impl SlashGroup<'_> {
    pub fn label(&self) -> String {
        match self {
            Self::Commands => "Commands".into(),
            Self::Skills => "Skills".into(),
            Self::Mcp(server) => format!("MCP: {server}"),
        }
    }
}

/// The server and prompt of a Claude MCP prompt's command name
/// (`mcp__<server>__<prompt>`).
pub fn mcp_prompt_parts(name: &str) -> Option<(&str, &str)> {
    let (server, prompt) = name.strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty() && !prompt.is_empty()).then_some((server, prompt))
}

/// A sent command as the transcript reads it: an MCP prompt
/// (`/mcp__demo__greet Bob`) as its server, prompt and arguments; `None`
/// for anything else, which keeps its raw text.
pub fn mcp_prompt_invocation(text: &str) -> Option<(&str, &str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (command, args) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(command, args)| (command, args.trim()));
    let (server, prompt) = mcp_prompt_parts(command)?;
    Some((server, prompt, args))
}

impl SlashCommand {
    /// The server and prompt when this is a Claude MCP prompt.
    pub fn mcp(&self) -> Option<(&str, &str)> {
        mcp_prompt_parts(&self.name)
    }

    pub fn group(&self) -> SlashGroup<'_> {
        match self.mcp() {
            Some((server, _)) => SlashGroup::Mcp(server),
            None if self.kind == "skill"
                || (self.kind.is_empty() && self.insert.starts_with('$')) =>
            {
                SlashGroup::Skills
            }
            None => SlashGroup::Commands,
        }
    }

    /// What the menu shows: `demo: greet` for an MCP prompt (the composer
    /// still gets [`Self::insert`], the name the CLI invokes), else the
    /// inserted text itself.
    pub fn label(&self) -> String {
        match self.mcp() {
            Some((server, prompt)) => format!("{server}: {prompt}"),
            None => self.insert.clone(),
        }
    }

    /// How well this entry answers a typed `/query` (lowercase): 0 when the
    /// name — or an MCP prompt's server or prompt on its own — starts with
    /// it, 1 when one only contains it, `None` when nothing does.
    fn rank(&self, query: &str) -> Option<u8> {
        let mut keys = vec![self.name.to_lowercase()];
        if let Some((server, prompt)) = self.mcp() {
            keys.push(server.to_lowercase());
            keys.push(prompt.to_lowercase());
        }
        if keys.iter().any(|k| k.starts_with(query)) {
            Some(0)
        } else if keys.iter().any(|k| k.contains(query)) {
            Some(1)
        } else {
            None
        }
    }
}

/// The menu for a composer draft: open only while the draft is a single
/// `/token` (nothing typed after it yet). A bare `/` browses everything by
/// section ([`SlashGroup`], built-ins first); a token ranks entries whose
/// name, MCP server or prompt starts with it above those that only contain
/// it, in catalog order within each. Empty means the menu is shut.
pub fn slash_matches<'a>(commands: &'a [SlashCommand], draft: &str) -> Vec<&'a SlashCommand> {
    let Some(query) = draft.strip_prefix('/') else {
        return Vec::new();
    };
    if query.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    if query.is_empty() {
        return browse(commands);
    }
    let query = query.to_lowercase();
    let mut out: Vec<(u8, &SlashCommand)> = commands
        .iter()
        .filter_map(|c| c.rank(&query).map(|rank| (rank, c)))
        .collect();
    out.sort_by_key(|(rank, _)| *rank);
    out.into_iter().map(|(_, c)| c).collect()
}

/// Every entry by section: commands, skills, then MCP servers in the order
/// the catalog first names them.
fn browse(commands: &[SlashCommand]) -> Vec<&SlashCommand> {
    let mut servers: Vec<&str> = Vec::new();
    for command in commands {
        if let SlashGroup::Mcp(server) = command.group()
            && !servers.contains(&server)
        {
            servers.push(server);
        }
    }
    let order = |c: &SlashCommand| match c.group() {
        SlashGroup::Commands => 0,
        SlashGroup::Skills => 1,
        SlashGroup::Mcp(server) => 2 + servers.iter().position(|s| *s == server).unwrap_or(0),
    };
    let mut out: Vec<&SlashCommand> = commands.iter().collect();
    out.sort_by_key(|c| order(c));
    out
}

/// Where the menu's section labels go: `(row, label)` for each row that
/// starts a section. Only a bare `/` (browsing) is sectioned; a typed token
/// is one ranked list, whose MCP rows already name their server.
pub fn slash_sections(rows: &[SlashCommand], draft: &str) -> Vec<(usize, String)> {
    if draft != "/" {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut last = None;
    for (ix, row) in rows.iter().enumerate() {
        let group = row.group();
        if last != Some(group) {
            out.push((ix, group.label()));
            last = Some(group);
        }
    }
    out
}

impl SlashCommand {
    fn parse(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let name = row.get("name")?.as_str()?.trim();
                let insert = row
                    .get("insert")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("/{name}"));
                let token = |t: &str| {
                    !t.is_empty() && t.len() <= 129 && !t.chars().any(char::is_whitespace)
                };
                let description = row.get("description").and_then(Value::as_str).unwrap_or("");
                let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
                (token(name) && token(&insert) && insert.starts_with(['/', '$'])).then(|| Self {
                    name: name.to_owned(),
                    insert,
                    description: crate::conversation::presentation::head(description, 200),
                    kind: crate::conversation::presentation::head(kind, 16),
                })
            })
            .take(MAX_SLASH_COMMANDS)
            .collect()
    }
}

/// One account's usage windows from a session's status line: what decides
/// whether the session can go on, and when it can again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageWindows {
    pub five_hour_pct: Option<f64>,
    /// Unix seconds.
    pub five_hour_resets_at: Option<i64>,
    pub seven_day_pct: Option<f64>,
    pub seven_day_resets_at: Option<i64>,
    /// The provider's own "you are close" message, cleared when comfortable.
    pub warning: Option<String>,
}

impl UsageWindows {
    /// The window that stops work, if one is spent: 5-hour before weekly,
    /// with its reset. 99.5 rather than 100: the endpoint rounds, and a capped
    /// account can report either (TWIN: desktop `windowExhausted`).
    pub fn exhausted(&self) -> Option<(&'static str, Option<i64>)> {
        let spent = |pct: Option<f64>| pct.is_some_and(|p| p >= 99.5);
        if spent(self.five_hour_pct) {
            Some(("5-hour", self.five_hour_resets_at))
        } else if spent(self.seven_day_pct) {
            Some(("weekly", self.seven_day_resets_at))
        } else {
            None
        }
    }

    fn merge(&mut self, status: &Value) {
        let field = |names: &[&str]| names.iter().find_map(|name| status.get(*name));
        let pct = |names: &[&str]| {
            field(names)
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite())
        };
        let at = |names: &[&str]| field(names).and_then(Value::as_i64).filter(|t| *t > 0);
        self.five_hour_pct = pct(&["fiveHourPct", "five_hour_pct"]);
        self.five_hour_resets_at = at(&["fiveHourResetsAt", "five_hour_resets_at"]);
        self.seven_day_pct = pct(&["sevenDayPct", "seven_day_pct"]);
        self.seven_day_resets_at = at(&["sevenDayResetsAt", "seven_day_resets_at"]);
        self.warning = field(&["rateLimitWarning", "rate_limit_warning"])
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(|w| crate::conversation::presentation::head(w, 240));
    }
}

/// When a session's prompt cache expires and what a message costs after it
/// has. The snapshot says when, never whether: [`PromptCache::cold_at`]
/// judges against the reader's clock, so a row goes cold without a new one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptCache {
    pub ttl_seconds: u64,
    /// The last request that read or wrote the cache, Unix ms.
    pub last_request_at: i64,
    /// Unix ms; `last_request_at + ttl`.
    pub expires_at: i64,
    /// What the next message resends: all of it, at the write price, once cold.
    pub context_tokens: u64,
    /// The lifetime is assumed, not reported (Codex always).
    pub estimated: bool,
    /// USD for that resend with the cache expired, and with it warm. `None`
    /// when the model has no price.
    pub cold_cost_usd: Option<f64>,
    pub warm_cost_usd: Option<f64>,
}

impl PromptCache {
    fn parse(value: &Value) -> Option<Self> {
        let field = |names: &[&str]| names.iter().find_map(|name| value.get(*name));
        let int = |names: &[&str]| field(names).and_then(Value::as_i64);
        let cost = |names: &[&str]| {
            field(names)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.)
        };
        Some(Self {
            ttl_seconds: field(&["ttlSeconds", "ttl_seconds"])?.as_u64()?,
            last_request_at: int(&["lastRequestAt", "last_request_at"])?,
            expires_at: int(&["expiresAt", "expires_at"])?,
            context_tokens: field(&["contextTokens", "context_tokens"])
                .and_then(Value::as_u64)
                .unwrap_or(0),
            estimated: field(&["estimated"])
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cold_cost_usd: cost(&["coldCostUSD", "cold_cost_usd"]),
            warm_cost_usd: cost(&["warmCostUSD", "warm_cost_usd"]),
        })
    }

    /// Whether the cache has expired by `now` (Unix ms).
    pub fn cold_at(&self, now: i64) -> bool {
        now >= self.expires_at
    }
}

/// Context-window occupancy as the runtime reports it: the status line's
/// percentage/window pair, transcript-derived tokens held, and the daemon's
/// resolved window. Each source is replaced whole when a snapshot carries it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextUsage {
    pub status_pct: Option<f64>,
    pub status_window: Option<u64>,
    /// The provider knows its window but not current-request usage.
    pub waiting: bool,
    pub held_tokens: u64,
    pub usage_limit: Option<u64>,
    pub resolved_window: Option<u64>,
}

/// What the context meter shows; `pct` is 0–100.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextReading {
    pub pct: f64,
    pub tokens: Option<u64>,
    pub window: Option<u64>,
}

impl ContextUsage {
    fn merge(&mut self, value: &Value) {
        let field = |object: &Value, names: &[&str]| {
            names
                .iter()
                .find_map(|name| object.get(*name))
                .filter(|v| !v.is_null())
                .cloned()
        };
        if let Some(status) = field(value, &["statusLine", "status_line"]) {
            self.status_pct = field(&status, &["contextUsedPct", "context_used_pct"])
                .and_then(|v| v.as_f64())
                .filter(|pct| pct.is_finite());
            self.status_window = field(&status, &["contextWindowSize", "context_window_size"])
                .and_then(|v| v.as_u64())
                .filter(|w| *w > 0);
            self.waiting = matches!(
                field(&status, &["contextUsageState", "context_usage_state"])
                    .as_ref()
                    .and_then(Value::as_str),
                Some("waitingForRuntimeUsage" | "waiting_for_runtime_usage")
            );
        }
        if let Some(usage) = field(value, &["usage"]) {
            self.held_tokens = field(&usage, &["contextTokens", "context_tokens"])
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            self.usage_limit = field(&usage, &["contextLimit", "context_limit"])
                .and_then(|v| v.as_u64())
                .filter(|w| *w > 0);
        }
        if let Some(window) = field(value, &["resolvedContextWindow", "resolved_context_window"])
            .and_then(|v| v.as_u64())
            .filter(|w| *w > 0)
        {
            self.resolved_window = Some(window);
        }
    }

    /// TWIN: `derive_stats` in apps/tui/src/types.rs and desktop
    /// `deriveSessionStats`. A status percentage and its window are one claim;
    /// when the session demonstrably holds more than that window (past the
    /// shared 2% tolerance) both are rejected for the resolved window.
    pub fn reading(&self) -> Option<ContextReading> {
        if self.waiting {
            return None;
        }
        let owner = self.resolved_window.or(self.usage_limit);
        let from_usage = || {
            let window = owner?;
            (self.held_tokens > 0).then(|| ContextReading {
                pct: self.held_tokens as f64 / window as f64 * 100.,
                tokens: Some(self.held_tokens),
                window: Some(window),
            })
        };
        let disproved = self
            .status_window
            .is_some_and(|window| self.held_tokens > window.saturating_mul(102) / 100);
        if disproved {
            return from_usage();
        }
        match self.status_pct {
            Some(pct) => {
                let window = self.status_window.or(owner);
                Some(ContextReading {
                    pct,
                    tokens: match (self.status_window, self.held_tokens) {
                        (Some(window), _) => Some((pct / 100. * window as f64).round() as u64),
                        (None, held) if held > 0 => Some(held),
                        _ => None,
                    },
                    window,
                })
            }
            None => from_usage(),
        }
    }
}

impl Session {
    /// The provider id, with an unreported provider read as Claude (the
    /// only harness older daemons ran).
    pub fn provider_id(&self) -> &str {
        if self.provider.is_empty() {
            "claude"
        } else {
            &self.provider
        }
    }

    /// Whether the hub hands this session's attached images to the provider
    /// as real image input (Claude stream, Codex) rather than as a path the
    /// agent must read.
    pub fn takes_images(&self) -> bool {
        match self.provider_id() {
            "claude" => self.transport == "stream",
            "codex" | "antigravity" => true,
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
        for (target, names) in [
            (&mut self.id, &["sessionId", "session_id"][..]),
            (
                &mut self.label,
                &["label", "customName", "name", "title"][..],
            ),
            (&mut self.provider, &["provider"][..]),
            (
                &mut self.parent_session_id,
                &["parentSessionId", "parent_session_id"][..],
            ),
            (&mut self.job_id, &["jobId"][..]),
            (&mut self.model, &["model"][..]),
            (&mut self.cwd, &["cwd"][..]),
            (&mut self.state, &["mode", "ambientState"][..]),
            (&mut self.transport, &["transport"][..]),
        ] {
            if let Some(s) = names
                .iter()
                .find_map(|name| value.get(name).and_then(Value::as_str))
            {
                *target = s.to_owned();
            }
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
            self.state = "stopped".into();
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
                .map(str::to_owned);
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
        self.provider_id() == "codex" && self.collaboration_mode.is_some()
    }

    pub fn in_plan_mode(&self) -> bool {
        self.plan_mode_available() && self.collaboration_mode.as_deref() == Some("plan")
    }

    /// The card a decision or answer is for, as this view shows it.
    pub fn card(&self) -> Option<String> {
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
            &self.id
        }
    }

    pub fn working(&self) -> bool {
        !self.stopped()
            && self.approval.is_none()
            && self.questions.is_none()
            && matches!(
                self.state.as_str(),
                "responding" | "working" | "thinking" | "streaming" | "running"
            )
    }

    pub fn stopped(&self) -> bool {
        self.state == "stopped" || self.state == "ended"
    }

    /// Launching or resuming, before its first runtime event: the hub's
    /// `starting` mark, or a row still in `unknown` (the hub lists those only
    /// while they start; shells are filtered out before this). Never stopped.
    pub fn starting(&self) -> bool {
        !self.stopped()
            && (self.starting_flag || matches!(self.state.as_str(), "unknown" | "starting"))
    }

    /// Mid-turn, or waiting on the user's decision: a message sent now is
    /// read inside the running turn (steered) rather than starting one, and
    /// the hub's queue holds anything that should wait for the turn to end.
    pub fn busy(&self) -> bool {
        !self.stopped()
            && (self.approval.is_some()
                || self.questions.is_some()
                || !matches!(
                    self.state.as_str(),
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

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Item {
    #[serde(default, alias = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub tool_use_id: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub steps: Value,
    #[serde(default, alias = "updatedAt")]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub args: Option<String>,
    /// Non-blocking questions on an `assistant_text` item (Codex's async
    /// user input); see [`crate::sessions::questions`].
    #[serde(default)]
    pub questions: Vec<Value>,
    #[serde(default, rename = "async")]
    pub is_async: bool,
    /// A driver notice on an `assistant_text` item: the daemon speaking, not
    /// the agent.
    #[serde(default)]
    pub notice: bool,
    /// The provider's id for the item (Codex's question item, which a reply
    /// names).
    #[serde(default)]
    pub item_id: String,
    /// A `user_message`'s provider-facing id: what a rewind or fork names.
    /// Absent when unknown, and on messages steered into a running turn.
    #[serde(default)]
    pub uuid: String,
    /// A `compaction` item's trigger (`manual` / `auto`) and token counts.
    #[serde(default)]
    pub trigger: Option<String>,
    #[serde(default)]
    pub pre_tokens: Option<u64>,
    #[serde(default)]
    pub post_tokens: Option<u64>,
}

impl Item {
    pub fn display(self) -> Option<(&'static str, String)> {
        Some(match self.kind.as_str() {
            "user_message" => ("You", self.text),
            // The model's shown reasoning: its own role, never merged into
            // the reply, and folded by `item_id` as it streams.
            "reasoning" => ("Thinking", self.text),
            "compaction" => (
                "Compaction",
                crate::sessions::session_controls::compaction_label(
                    self.trigger.as_deref(),
                    self.pre_tokens,
                    self.post_tokens,
                ),
            ),
            // Their own roles, so streamed assistant text never merges into
            // them (or them into it).
            "assistant_text" if self.notice => ("Notice", self.text),
            "assistant_text" if self.is_async || !self.questions.is_empty() => {
                ("Questions", self.text)
            }
            "assistant_text" => ("Assistant", self.text),
            "tool_use" => ("Tool", format!("{}\n{}", self.name, self.input)),
            "tool_result" => (
                if self.is_error {
                    "Tool error"
                } else {
                    "Tool result"
                },
                self.content,
            ),
            "slash_command" => ("Command", {
                let args = self.args.unwrap_or_default();
                match args.trim() {
                    "" => format!("/{}", self.name),
                    args => format!("/{} {args}", self.name),
                }
            }),
            "command_output" => (
                if self.is_error {
                    "Command error"
                } else {
                    "Command output"
                },
                self.output,
            ),
            "plan" => (
                "Plan",
                serde_json::to_string_pretty(&self.steps).unwrap_or_default(),
            ),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConversationSnapshot {
    pub seq: u64,
    #[serde(default)]
    pub first_seq: u64,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Delta {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub key: u64,
    pub role: String,
    pub text: String,
    pub truncated: bool,
    pub timestamp: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub tool: Option<crate::conversation::presentation::Tool>,
    pub result_id: String,
    /// A `Questions` row's questions, and the provider item they belong to.
    pub questions: Vec<crate::sessions::questions::AsyncQuestion>,
    /// A `Questions` row's provider item, or the `Thinking` block it folds.
    pub item_id: String,
    /// A `You` row's provider uuid (see [`Item::uuid`]); empty when unknown.
    pub uuid: String,
}

impl Row {
    pub fn same_content(&self, other: &Self) -> bool {
        self.role == other.role
            && self.text == other.text
            && self.truncated == other.truncated
            && self.timestamp == other.timestamp
            && self.timestamp_ms == other.timestamp_ms
            && self.tool == other.tool
            && self.result_id == other.result_id
            && self.questions == other.questions
            && self.item_id == other.item_id
            && self.uuid == other.uuid
    }

    pub fn copy_text(&self) -> String {
        self.tool
            .as_ref()
            .map(|t| format!("{}\n{}\n{}", t.name, t.input, t.output))
            .unwrap_or_else(|| self.text.clone())
    }

    fn identity(&self) -> String {
        // A thinking block grows as it streams: its item is its identity.
        if self.role == "Thinking" && !self.item_id.is_empty() {
            return format!("Thinking:{}", self.item_id);
        }
        let identity = self
            .tool
            .as_ref()
            .map(|t| t.id.clone())
            .filter(|id| !id.is_empty())
            .or_else(|| self.timestamp.clone())
            .unwrap_or_else(|| crate::conversation::presentation::head(&self.text, 64));
        format!("{}:{identity}", self.role)
    }
    pub fn bytes(&self) -> usize {
        self.text.len()
            + self.timestamp.as_ref().map_or(0, String::len)
            + self.result_id.len()
            + self
                .tool
                .as_ref()
                .map_or(0, crate::conversation::presentation::Tool::bytes)
            + self.item_id.len()
            + self.uuid.len()
            + self
                .questions
                .iter()
                .map(|q| q.title.len() + q.options.iter().map(String::len).sum::<usize>())
                .sum::<usize>()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    Changed,
    Unchanged,
    Gap,
}

/// Hold a delta that arrived while a conversation read is in flight, folding
/// it into the previous held delta when the two are contiguous. Stream
/// transports send one delta per token chunk, so counting them would overflow
/// any small buffer within a single read and force a resync that the next
/// burst overflows again. Returns how many deltas are held.
pub fn buffer_delta(buffer: &mut Vec<Delta>, delta: Delta) -> usize {
    if let Some(last) = buffer.last_mut()
        && !last.reset
        && !last.ready
        && !delta.reset
        && !delta.ready
        && delta.seq.checked_sub(delta.items.len() as u64) == Some(last.seq)
    {
        last.seq = delta.seq;
        last.items.extend(delta.items);
    } else {
        buffer.push(delta);
    }
    buffer.len()
}

/// Sequence numbers count raw events, not coalesced rows. Only a full snapshot
/// or a contiguous delta may advance the cursor. This type has no UI/runtime.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub rows: VecDeque<Arc<Row>>,
    pub seq: Option<u64>,
    pub bytes: usize,
    pub omitted: bool,
    /// The daemon retains older items than this window; page back for them.
    pub has_older: bool,
    /// The client's row/byte budget dropped rows from the front.
    trimmed: bool,
    /// The items the rows were folded from, and the daemon's sequence for the
    /// first of them: held only while older pages can still be fetched, so one
    /// lands by folding it together with these (see [`Self::prepend_page`]).
    raw: Vec<Item>,
    window_first_seq: Option<u64>,
    pub revision: u64,
    next_key: u64,
    history: bool,
}

impl Transcript {
    pub(crate) fn append_history(&mut self, item: Item) {
        self.history = true;
        self.push(item, false);
    }

    pub fn snapshot(&mut self, snapshot: ConversationSnapshot) {
        self.snapshot_for_transport(snapshot, false);
    }

    /// Apply the same fragment folding on initial reads, resyncs and live updates.
    pub fn snapshot_for_transport(&mut self, snapshot: ConversationSnapshot, streaming: bool) {
        let previous_order = self.rows.clone();
        let mut previous = std::collections::HashMap::<String, VecDeque<Arc<Row>>>::new();
        for row in self.rows.drain(..) {
            previous.entry(row.identity()).or_default().push_back(row);
        }
        self.bytes = 0;
        self.omitted = snapshot.first_seq > 1;
        self.trimmed = false;
        self.has_older = false;
        self.raw = Vec::new();
        self.window_first_seq = None;
        for item in snapshot.items {
            self.push(item, streaming);
        }
        for (ix, row) in self.rows.iter_mut().enumerate() {
            let old = previous
                .get_mut(&row.identity())
                .and_then(VecDeque::pop_front)
                .or_else(|| {
                    // A timestamp-free streamed reply may grow on reseed. Keep
                    // its key only when it remains at the same position and the
                    // old row has not already been reused by an exact match.
                    let old = previous_order.get(ix)?;
                    if row.role != old.role
                        || row.tool.is_some()
                        || old.tool.is_some()
                        || !row.text.starts_with(&old.text)
                    {
                        return None;
                    }
                    let candidates = previous.get_mut(&old.identity())?;
                    if candidates.front()?.key != old.key {
                        return None;
                    }
                    candidates.pop_front()
                });
            if let Some(old) = old {
                Arc::make_mut(row).key = old.key;
                if **row == *old {
                    *row = old;
                }
            }
        }
        self.seq = Some(snapshot.seq);
        self.revision += 1;
    }

    /// A limited read: `window_first_seq` is the daemon's sequence for the
    /// first returned item (absent from daemons without paging, whose reads
    /// are complete). Older retained items exist while it exceeds `first_seq`;
    /// paging stops at the client budget, past which History owns the rest.
    pub fn snapshot_page(
        &mut self,
        snapshot: ConversationSnapshot,
        window_first_seq: Option<u64>,
        streaming: bool,
    ) {
        let first_seq = snapshot.first_seq.max(1);
        let window_first_seq = window_first_seq.filter(|w| *w > first_seq);
        // Only a window with older items behind it is worth holding.
        let raw = window_first_seq.map(|_| snapshot.items.clone());
        self.snapshot_for_transport(snapshot, streaming);
        self.hold_window(raw, window_first_seq);
    }

    fn hold_window(&mut self, raw: Option<Vec<Item>>, window_first_seq: Option<u64>) {
        self.has_older = !self.trimmed && window_first_seq.is_some();
        if self.has_older {
            self.raw = raw.unwrap_or_default();
            self.window_first_seq = window_first_seq;
        } else {
            self.raw = Vec::new();
            self.window_first_seq = None;
        }
    }

    /// The sequence to page back from (`beforeSeq`): the first item of the
    /// held window. `None` when there is nothing older, or the window is no
    /// longer held whole; the caller then re-reads a larger window instead.
    pub fn page_cursor(&self) -> Option<u64> {
        self.window_first_seq
            .filter(|_| self.has_older && !self.trimmed && !self.raw.is_empty())
    }

    /// The page of items just older than the held window (a `beforeSeq`
    /// read) lands in front of it. The page and the held items are folded
    /// together from scratch, exactly as one wider read would be: a tool call
    /// on one side of the seam still takes its result from the other, and
    /// rows already on screen keep their keys. The live cursor (`seq`) is
    /// untouched; the page's own `seq` describes the log, not what this
    /// transcript has applied. False when the page no longer joins the
    /// window (it was re-read or trimmed while the page was in flight).
    pub fn prepend_page(
        &mut self,
        page: ConversationSnapshot,
        before: u64,
        window_first_seq: Option<u64>,
        streaming: bool,
    ) -> bool {
        if self.page_cursor() != Some(before) {
            return false;
        }
        let Some(page_first) = window_first_seq.filter(|_| !page.items.is_empty()) else {
            // Nothing precedes the window after all.
            self.hold_window(None, None);
            self.revision += 1;
            return true;
        };
        let seq = self.seq;
        let first_seq = page.first_seq.max(1);
        let mut items = page.items;
        items.append(&mut self.raw);
        let raw = items.clone();
        self.snapshot_for_transport(
            ConversationSnapshot {
                seq: seq.unwrap_or(page.seq),
                first_seq: page.first_seq,
                items,
            },
            streaming,
        );
        self.seq = seq;
        // The page starts at `page_first`, so that is where the rows start.
        self.omitted = page_first > 1 || self.trimmed;
        self.hold_window(Some(raw), Some(page_first).filter(|w| *w > first_seq));
        true
    }

    pub fn delta(&mut self, delta: Delta, streaming: bool) -> Fold {
        if delta.ready {
            return Fold::Unchanged;
        }
        if delta.reset {
            self.snapshot_for_transport(
                ConversationSnapshot {
                    seq: delta.seq,
                    first_seq: 0,
                    items: delta.items,
                },
                streaming,
            );
            return Fold::Changed;
        }
        let Some(seq) = self.seq else {
            return Fold::Gap;
        };
        if delta.seq <= seq {
            return Fold::Unchanged;
        }
        // Each item carries one sequence number, so a delta that straddles the
        // cursor (a snapshot read mid-batch) applies only its unseen tail.
        let Some(first) = delta.seq.checked_sub(delta.items.len() as u64) else {
            return Fold::Gap;
        };
        if first > seq {
            return Fold::Gap;
        }
        let holding = self.window_first_seq.is_some();
        for item in delta.items.into_iter().skip((seq - first) as usize) {
            if holding {
                self.raw.push(item.clone());
            }
            self.push(item, streaming);
        }
        // Rows fell off the front: the held window is no longer whole, and a
        // long-lived live session must not hold its items forever.
        if holding && self.trimmed {
            self.raw = Vec::new();
            self.window_first_seq = None;
        }
        self.seq = Some(delta.seq);
        self.revision += 1;
        Fold::Changed
    }

    fn push(&mut self, item: Item, streaming: bool) {
        let timestamp_ms = item
            .timestamp
            .as_deref()
            .and_then(crate::conversation::timing::parse_timestamp);
        let timestamp = item
            .timestamp
            .clone()
            .map(|s| crate::conversation::presentation::head(&s, 128));
        let result_id = if item.tool_use_id.len() <= 512 {
            item.tool_use_id.clone()
        } else {
            String::new()
        };
        if item.kind == "tool_result"
            && !result_id.is_empty()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .find(|r| r.tool.as_ref().is_some_and(|t| t.id == result_id))
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            let tool = row.tool.as_mut().unwrap();
            tool.output = item.content;
            if !self.history {
                row.truncated |= truncate(&mut tool.output, MAX_ROW_BYTES / 2);
            }
            tool.is_error = item.is_error;
            tool.complete = true;
            tool.completed_at_ms = timestamp_ms.or(tool.completed_at_ms);
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        let tool = (item.kind == "tool_use").then(|| {
            let mut tool = crate::conversation::presentation::Tool::from_item(&item);
            if self.history {
                tool.input = serde_json::to_string(&item.input).unwrap_or_default();
                tool.clipped = false;
            }
            tool
        });
        // An empty failed result still communicates a failure, including when
        // the matching call was outside the retained conversation window.
        let empty_error = item.is_error
            && ((item.kind == "tool_result" && item.content.is_empty())
                || (item.kind == "command_output" && item.output.is_empty()));
        let questions = crate::sessions::questions::parse(&item.questions);
        let item_id = crate::conversation::presentation::head(&item.item_id, 256);
        let uuid = if item.kind == "user_message"
            && crate::sessions::session_controls::usable_uuid(&item.uuid)
        {
            item.uuid.clone()
        } else {
            String::new()
        };
        let Some((role, text)) = item.display() else {
            return;
        };
        let (questions, item_id) = match role {
            "Questions" => (questions, item_id),
            "Thinking" => (Vec::new(), item_id),
            _ => (Vec::new(), String::new()),
        };
        // Reasoning streams as fragments of one item: each appends to the
        // block it belongs to, wherever the reply has got to meanwhile.
        if role == "Thinking"
            && !item_id.is_empty()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .take(16)
                .find(|r| r.role == "Thinking" && r.item_id == item_id)
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            row.text.push_str(&text);
            if !self.history {
                row.truncated |= truncate(&mut row.text, MAX_ROW_BYTES);
            }
            row.timestamp_ms = row.timestamp_ms.or(timestamp_ms);
            row.timestamp = row.timestamp.take().or(timestamp);
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        // Stream sends are echoed without a timestamp, then the provider's
        // transcript tailer delivers the same turn with its real timestamp.
        // Merge that acknowledgement in place, including full snapshots.
        // Fresh timestamp-less sends and distinct timestamps remain separate.
        if matches!(role, "You" | "Assistant")
            && timestamp.is_some()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .take(5)
                .take_while(|r| role != "Assistant" || r.role != "You")
                .find(|r| {
                    r.role == role
                        && r.text == text
                        && (r.timestamp.is_none() || r.timestamp == timestamp)
                })
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            row.timestamp = timestamp;
            row.timestamp_ms = timestamp_ms;
            if row.uuid.is_empty() {
                row.uuid = uuid;
            }
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        let text = if empty_error {
            "Failed without output".into()
        } else {
            text
        };
        if text.is_empty() && tool.is_none() && questions.is_empty() {
            return;
        }
        // Only stream transports coalesce fragments; PTY transcript blocks are
        // already complete. Accumulated provider chunks replace their prefix.
        if streaming
            && role == "Assistant"
            && let Some(last) = self.rows.back_mut().filter(|r| r.role == role)
        {
            self.bytes -= last.bytes();
            let last = Arc::make_mut(last);
            last.timestamp_ms = last.timestamp_ms.or(timestamp_ms);
            last.timestamp = last.timestamp.take().or(timestamp.clone());
            if text.starts_with(&last.text) && !last.truncated {
                last.text = text;
            } else {
                last.text.push_str(&text);
            }
            last.truncated |= truncate(&mut last.text, MAX_ROW_BYTES);
            self.bytes += last.bytes();
        } else {
            let mut text = text;
            let truncated = !self.history && truncate(&mut text, MAX_ROW_BYTES);
            let row = Row {
                key: self.next_key,
                role: role.into(),
                text: if let Some(t) = &tool {
                    t.name.clone()
                } else {
                    text
                },
                truncated: truncated || tool.as_ref().is_some_and(|t| t.clipped),
                timestamp,
                timestamp_ms,
                tool,
                result_id,
                questions,
                item_id,
                uuid,
            };
            self.bytes += row.bytes();
            self.rows.push_back(Arc::new(row));
            self.next_key += 1;
        }
        self.enforce_bounds();
    }

    fn enforce_bounds(&mut self) {
        if self.history {
            return;
        }
        while self.rows.len() > MAX_ROWS || self.bytes > MAX_TRANSCRIPT_BYTES {
            self.bytes -= self
                .rows
                .pop_front()
                .expect("over budget implies a row")
                .bytes();
            self.omitted = true;
            self.trimmed = true;
        }
    }
}

/// Preserve a UTF-8 boundary and the newest content. The UI labels clipping.
fn truncate(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // drain() would leave the original (possibly multi-megabyte) capacity
    // allocated behind a short string, defeating the retained-text budget.
    *text = text[start..].to_owned();
    true
}

/// The provider whose brand a model id belongs to, when the id says so.
pub fn model_provider(id: &str) -> Option<&'static str> {
    let lower = id.trim().to_ascii_lowercase();
    let base = split_window(&lower).0;
    if lower.starts_with("claude")
        || lower.contains("anthropic")
        || claude_parts(&base).is_some()
        || opus_plan_version(&base).is_some()
    {
        return Some("claude");
    }
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    if lower.starts_with("gpt") || lower.contains("codex") {
        Some("codex")
    } else if lower.starts_with("gemini") {
        Some("antigravity")
    } else {
        None
    }
}

/// Claude model families; a bare family name is Claude Code's alias for its
/// newest version.
const CLAUDE_FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// Newest version per Claude family: `opus` → [5, 5].
pub type VersionTable = std::collections::BTreeMap<&'static str, Vec<u64>>;

/// Versions the Claude aliases resolve to, newest per family, never
/// hardcoded, so a new release shows its version as soon as anything says so.
/// Two sources, and an alias reads as the newer of the two:
/// - `seen`: live sessions' own reports ([`learn_alias_version`]), the
///   strongest signal. Saved ([`remember_alias_versions`]) so the next launch
///   shows them from its first frame.
/// - `guessed`: the hub catalog's guess from the newest model it has seen run
///   ([`guess_alias_version`]). Kept for this connection only: forgotten
///   ([`forget_alias_guesses`]) whenever the hub connection starts over, so a
///   wrong guess never outlives the hub that made it.
struct AliasVersions {
    seen: VersionTable,
    guessed: VersionTable,
    /// Bumped whenever what an alias reads as changes; see
    /// [`alias_versions_generation`].
    generation: u64,
    /// Where `seen` is saved; set once at startup, never under test.
    store: Option<std::path::PathBuf>,
}

impl AliasVersions {
    const fn new() -> Self {
        Self {
            seen: std::collections::BTreeMap::new(),
            guessed: std::collections::BTreeMap::new(),
            generation: 0,
            store: None,
        }
    }

    fn version(&self, family: &str) -> Option<Vec<u64>> {
        self.seen
            .get(family)
            .into_iter()
            .chain(self.guessed.get(family))
            .max()
            .cloned()
    }

    /// Keep `version` in its table when it is newer than what that table
    /// holds. True when the table changed.
    fn offer(&mut self, live: bool, family: &'static str, version: Vec<u64>) -> bool {
        let before = self.version(family);
        let table = if live {
            &mut self.seen
        } else {
            &mut self.guessed
        };
        if table.get(family).is_some_and(|current| version <= *current) {
            return false;
        }
        table.insert(family, version);
        if self.version(family) != before {
            self.generation += 1;
        }
        true
    }

    /// Drop every hub guess, bumping the generation when what an alias
    /// reads as changed.
    fn forget_guesses(&mut self) {
        let families: Vec<_> = self.guessed.keys().copied().collect();
        let before: Vec<_> = families.iter().map(|f| self.version(f)).collect();
        self.guessed.clear();
        if families
            .iter()
            .zip(before)
            .any(|(family, before)| self.version(family) != before)
        {
            self.generation += 1;
        }
    }
}

/// Per thread under test so parallel tests cannot see each other's sessions.
#[cfg(not(test))]
static ALIAS_VERSIONS: std::sync::RwLock<AliasVersions> =
    std::sync::RwLock::new(AliasVersions::new());
#[cfg(test)]
thread_local! {
    static ALIAS_VERSIONS: std::cell::RefCell<AliasVersions> =
        const { std::cell::RefCell::new(AliasVersions::new()) };
}

fn read_aliases<R>(read: impl FnOnce(&AliasVersions) -> R) -> R {
    #[cfg(not(test))]
    return read(&ALIAS_VERSIONS.read().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    return ALIAS_VERSIONS.with(|v| read(&v.borrow()));
}

fn write_aliases<R>(write: impl FnOnce(&mut AliasVersions) -> R) -> R {
    #[cfg(not(test))]
    return write(&mut ALIAS_VERSIONS.write().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    return ALIAS_VERSIONS.with(|v| write(&mut v.borrow_mut()));
}

fn alias_version(family: &str) -> Option<Vec<u64>> {
    read_aliases(|v| v.version(family))
}

/// Changes whenever an alias's name changes ("Opus" → "Opus 5.5"), so a
/// list that cached names (the model menus) knows to rebuild them.
pub fn alias_versions_generation() -> u64 {
    read_aliases(|v| v.generation)
}

/// A bare alias's family and a versioned name's version when they agree:
/// (`opus[1m]`, `claude-opus-5-5`) → (`opus`, [5, 5]).
fn alias_resolution(alias: &str, resolved: &str) -> Option<(&'static str, Vec<u64>)> {
    let (family, alias_version) = claude_parts(&split_window(alias).0)?;
    let (resolved_family, version) = claude_parts(&split_window(resolved).0)?;
    (alias_version.is_empty() && !version.is_empty() && family == resolved_family)
        .then_some((family, version))
}

/// Record that `alias` (a bare family such as `opus` or `opus[1m]`) ran as
/// `resolved` (`claude-opus-5-5`, or the status line's "Opus 5.5 (1M
/// context)"). Keeps the newest version per family and saves it for the next
/// launch; anything that is not a bare alias resolving to a versioned model
/// of the same family is ignored.
pub fn learn_alias_version(alias: &str, resolved: &str) {
    let Some((family, version)) = alias_resolution(alias, resolved) else {
        return;
    };
    // Every merge of an alias session lands here and most repeat what is
    // known, so those only read.
    if read_aliases(|v| v.seen.get(family).is_some_and(|c| version <= *c)) {
        return;
    }
    let store = write_aliases(|v| {
        if !v.offer(true, family, version) {
            return None;
        }
        v.store.clone()
    });
    if let Some(path) = store
        && let Err(error) = persist_seen(&path)
    {
        eprintln!("Could not save model versions: {error}");
    }
}

/// Serializes saves within this process, so two writers never interleave
/// their read-merge-write of the file.
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Save what this run has seen, merged with whatever the file holds now:
/// another app instance may have saved newer versions, which this run then
/// shows too. A snapshot taken before another save finished is harmless:
/// the merge keeps the newest version either way.
fn persist_seen(path: &std::path::Path) -> anyhow::Result<()> {
    let seen = read_aliases(|v| v.seen.clone());
    let merged = save_version_table(path, &seen)?;
    write_aliases(|v| {
        for (family, version) in merged {
            v.offer(true, family, version);
        }
    });
    Ok(())
}

/// Record the hub catalog's guess that `alias` means `label` ("Opus 5.5",
/// from the newest Opus the hub has seen an alias session run). A newer guess
/// beats an older report and the other way round; a guess is never saved.
pub fn guess_alias_version(alias: &str, label: &str) {
    if let Some((family, version)) = alias_resolution(alias, label) {
        write_aliases(|v| v.offer(false, family, version));
    }
}

/// Forget every hub guess. Called whenever the hub connection starts over,
/// so only the hub now connected names the aliases; bumps
/// [`alias_versions_generation`] when a name changes.
pub fn forget_alias_guesses() {
    if read_aliases(|v| !v.guessed.is_empty()) {
        write_aliases(AliasVersions::forget_guesses);
    }
}

/// The saved table, `{"opus": "5.5"}`; unknown families and malformed
/// versions are skipped. A missing file is an empty table.
pub fn load_version_table(path: &std::path::Path) -> anyhow::Result<VersionTable> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(VersionTable::new()),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(bytes.len() <= 64 * 1024, "Model versions file is too large");
    let raw: std::collections::BTreeMap<String, String> = serde_json::from_slice(&bytes)?;
    Ok(raw
        .iter()
        .filter_map(|(family, version)| {
            let family = CLAUDE_FAMILIES.iter().find(|f| **f == family.as_str())?;
            let version = trim_version(version_number(version.trim())?);
            Some((*family, version))
        })
        .collect())
}

/// Whether a load failed because the file could not be read at all, rather
/// than because it holds something this build cannot parse.
fn unreadable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some()
}

/// Move a file this build cannot parse (corrupt, or a newer format) aside as
/// `<name>.corrupt-<unix seconds>` instead of overwriting it.
fn set_aside(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".corrupt-{stamp}"));
    let aside = path.with_file_name(name);
    std::fs::rename(path, &aside)?;
    Ok(aside)
}

/// Merge `table` into the file, newest version per family, and return what
/// the file now holds. A version another app instance saved is never lowered.
/// The file is replaced whole (a temp file unique to this writer, synced
/// before the rename), so a crash or a concurrent writer never leaves half of
/// one. A file that does not parse is set aside first, never overwritten.
pub fn save_version_table(
    path: &std::path::Path,
    table: &VersionTable,
) -> anyhow::Result<VersionTable> {
    use std::io::Write as _;
    static TEMP_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut merged = match load_version_table(path) {
        Ok(on_disk) => on_disk,
        Err(error) if unreadable(&error) => return Err(error),
        Err(error) => {
            let aside = set_aside(path)?;
            eprintln!(
                "Model versions file was unreadable ({error}); kept it as {}",
                aside.display()
            );
            VersionTable::new()
        }
    };
    for (family, version) in table {
        let slot = merged.entry(family).or_default();
        if version > slot {
            slot.clone_from(version);
        }
    }
    let raw: std::collections::BTreeMap<&str, String> = merged
        .iter()
        .map(|(family, version)| (*family, join_version(version)))
        .collect();
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    let serial = TEMP_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{serial}.tmp", std::process::id()));
    let temp = path.with_file_name(name);
    let written = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(&serde_json::to_vec_pretty(&raw)?)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        anyhow::Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    // Make the rename itself durable, where a directory can be synced.
    #[cfg(unix)]
    if let Some(parent) = parent
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(merged)
}

/// At startup: read the versions earlier runs saw from `path`, and save each
/// newer one there from now on. Newest still wins: a version this run already
/// learned is kept, and written back when the file was behind. A file this
/// build cannot parse is set aside (and reported) before anything is saved;
/// one that cannot be read at all is left alone, and nothing is saved there.
pub fn remember_alias_versions(path: std::path::PathBuf) -> anyhow::Result<()> {
    let (loaded, problem) = match load_version_table(&path) {
        Ok(table) => (table, None),
        Err(error) if unreadable(&error) => return Err(error),
        Err(error) => {
            let aside = set_aside(&path).map_err(|e| {
                anyhow::anyhow!(
                    "{} is unreadable ({error}) and could not be moved aside: {e}",
                    path.display()
                )
            })?;
            let problem = anyhow::anyhow!(
                "{} was unreadable ({error}); kept it as {} and started a new one",
                path.display(),
                aside.display()
            );
            (VersionTable::new(), Some(problem))
        }
    };
    let behind = write_aliases(|v| {
        v.store = Some(path.clone());
        for (family, version) in &loaded {
            v.offer(true, family, version.clone());
        }
        v.seen != loaded
    });
    if behind {
        persist_seen(&path)?;
    }
    problem.map_or(Ok(()), Err)
}

/// Where the saved versions live: beside `native-settings.json`.
pub fn alias_versions_path() -> Option<std::path::PathBuf> {
    Some(crate::shell::appearance::preference_path()?.with_file_name("native-model-versions.json"))
}

/// `200K`, `1M`: a context window as model names and pickers show it.
pub fn context_window_label(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else {
        format!("{}K", tokens / 1000)
    }
}

/// Split a context-window marker off a model id: `opus[1m]` → (`opus`,
/// `1M`), "Opus 4.8 (1M context)" → ("Opus 4.8", `1M`), "Opus 5.5 · 1M" →
/// ("Opus 5.5", `1M`). The window is empty when the id names none.
fn split_window(id: &str) -> (String, String) {
    let id = id.trim();
    let label = |w: &str| {
        let upper = w.trim().to_ascii_uppercase();
        let upper = upper.trim_end_matches("CONTEXT").trim();
        let valid = upper.len() > 1
            && upper.ends_with(['K', 'M'])
            && upper[..upper.len() - 1].bytes().all(|b| b.is_ascii_digit());
        valid.then(|| upper.to_owned())
    };
    if let Some((base, rest)) = id.split_once('[')
        && let Some(inner) = rest.strip_suffix(']')
        && let Some(window) = label(inner)
    {
        return (base.trim().to_owned(), window);
    }
    if let Some((base, rest)) = id.rsplit_once(" (")
        && let Some(inner) = rest.strip_suffix(')')
        && inner.to_ascii_lowercase().ends_with("context")
        && let Some(window) = label(inner)
    {
        return (base.trim().to_owned(), window);
    }
    if let Some((base, rest)) = id.rsplit_once(" · ")
        && let Some(window) = label(rest)
    {
        return (base.trim().to_owned(), window);
    }
    (id.to_owned(), String::new())
}

/// Words of an id, without a provider prefix or a date/build stamp:
/// `us.anthropic.claude-opus-4-1-20250805-v1:0` → `claude opus 4 1`.
fn model_words(id: &str) -> Vec<String> {
    let lower = id.trim().to_ascii_lowercase();
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    let lower = lower
        .rsplit_once("anthropic.")
        .map_or(lower, |(_, rest)| rest);
    // Bedrock's `:0` revision is not part of the version.
    let lower = lower.split(':').next().unwrap_or(lower);
    lower
        .split(['-', ' ', '_', '@'])
        .filter(|w| !w.is_empty())
        .filter(|w| !(w.len() >= 6 && w.bytes().all(|b| b.is_ascii_digit())))
        .filter(|w| {
            !(w.len() >= 2 && w.starts_with('v') && w[1..].bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
        .collect()
}

/// Trailing zeros name the same version (`5.0` is `5`), as the hub's
/// comparison treats them.
fn trim_version(mut version: Vec<u64>) -> Vec<u64> {
    while version.len() > 1 && version.last() == Some(&0) {
        version.pop();
    }
    version
}

/// `5`, `4.8` → its numbers; anything else → `None`.
fn version_number(word: &str) -> Option<Vec<u64>> {
    word.split('.')
        .map(|n| {
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                n.parse().ok()
            } else {
                None
            }
        })
        .collect()
}

/// A Claude id's family and version (empty for an alias): `claude-opus-5-5`
/// → (`opus`, [5, 5]), `claude-3-5-sonnet-20241022` → (`sonnet`, [3, 5]),
/// "Claude 3.5 Haiku" → (`haiku`, [3, 5]), "Opus 4.8" → (`opus`, [4, 8]),
/// `opus` → (`opus`, []). Only a real Claude id (`claude-…`, also behind a
/// Bedrock, Vertex or provider prefix) or a family name followed by nothing
/// but a version counts: `my-sonnet-finetune` is not Claude.
fn claude_parts(id: &str) -> Option<(&'static str, Vec<u64>)> {
    let words = model_words(id);
    let family_of = |w: &str| CLAUDE_FAMILIES.iter().find(|f| **f == w).copied();
    let family = match words.first().map(String::as_str) {
        Some("claude") => words.iter().find_map(|w| family_of(w))?,
        Some(first) => {
            let family = family_of(first)?;
            words[1..]
                .iter()
                .all(|w| version_number(w).is_some())
                .then_some(family)?
        }
        None => return None,
    };
    let version = words
        .iter()
        .filter_map(|w| version_number(w))
        .flatten()
        .collect();
    Some((family, trim_version(version)))
}

/// Claude Code's `opusplan` alias (Opus while planning, Sonnet after), as
/// the id or its display name ("Opus Plan 5.5"): its Opus version, empty for
/// the bare alias.
fn opus_plan_version(base: &str) -> Option<Vec<u64>> {
    let words = model_words(base);
    let rest = match words.as_slice() {
        [first, rest @ ..] if first == "opusplan" => rest,
        [first, second, rest @ ..] if first == "opus" && second == "plan" => rest,
        _ => return None,
    };
    let version: Option<Vec<Vec<u64>>> = rest.iter().map(|w| version_number(w)).collect();
    Some(trim_version(version?.concat()))
}

/// The words before a trailing date stamp: `… 2024 08 06` (YYYY-MM-DD) or
/// `… 05 20` (MM-DD) is dropped. The first word is always kept.
fn without_date_stamp<S: AsRef<str>>(words: &[S]) -> &[S] {
    let number = |w: &S, len: usize, max: u32| {
        let w = w.as_ref();
        w.len() == len
            && w.bytes().all(|b| b.is_ascii_digit())
            && w.parse::<u32>().is_ok_and(|n| (1..=max).contains(&n))
    };
    let month_day = |at: usize| number(&words[at], 2, 12) && number(&words[at + 1], 2, 31);
    let n = words.len();
    if n >= 4 && number(&words[n - 3], 4, 9999) && month_day(n - 2) {
        &words[..n - 3]
    } else if n >= 3 && month_day(n - 2) {
        &words[..n - 2]
    } else {
        words
    }
}

fn join_version(version: &[u64]) -> String {
    version
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

/// The model line an id belongs to, for telling whether two reports name the
/// same model: `opus`, `opus[1m]`, `claude-opus-5-5` and "Opus 4.8 (1M
/// context)" are all `opus`; any other id compares as its lowercased base.
pub fn model_family(id: &str) -> String {
    let (base, _) = split_window(id);
    match claude_parts(&base) {
        Some((family, _)) => family.to_owned(),
        None => base.to_ascii_lowercase(),
    }
}

/// Whether an id names a concrete version rather than an alias that moves.
pub fn model_is_pinned(id: &str) -> bool {
    let (base, _) = split_window(id);
    match claude_parts(&base) {
        Some((_, version)) => !version.is_empty(),
        None => base.chars().any(|c| c.is_ascii_digit()),
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// The pretty name without a window, or `None` for an id this does not know.
fn base_display_name(base: &str) -> Option<String> {
    let words = model_words(base);
    let plan_version = opus_plan_version(base);
    let plan = plan_version.is_some();
    let parts = match plan_version {
        Some(version) => Some(("opus", version)),
        None => claude_parts(base),
    };
    if let Some((family, mut version)) = parts {
        if version.is_empty() {
            version = alias_version(family).unwrap_or_default();
        }
        let family = if plan {
            "Opus Plan".into()
        } else {
            capitalize(family)
        };
        let name = format!("{family} {}", join_version(&version));
        return Some(name.trim().to_owned());
    }
    let lower = base.trim().to_ascii_lowercase();
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    if let Some(rest) = lower.strip_prefix("gpt-") {
        let words: Vec<&str> = rest.split(['-', ' ']).filter(|w| !w.is_empty()).collect();
        let mut words = without_date_stamp(&words).iter();
        let mut name = format!("GPT-{}", words.next()?);
        for word in words {
            name.push(' ');
            name.push_str(&capitalize(word));
        }
        return Some(name);
    }
    if lower.starts_with("gemini") {
        let words: Vec<String> = without_date_stamp(&words)
            .iter()
            .map(|w| capitalize(w))
            .collect();
        return Some(words.join(" "));
    }
    None
}

/// The one name the app shows for a model, stable for the same model however
/// it is reported:
/// - Claude ids and status-line names → family and version: `claude-opus-5-5`,
///   `anthropic/claude-opus-5-5` and "Opus 5.5" all read "Opus 5.5";
///   `claude-3-5-sonnet-20241022` → "Sonnet 3.5".
/// - A bare alias (`opus`) → the version that alias was seen running as
///   ("Opus 5.5", see [`learn_alias_version`]), else the family ("Opus").
/// - A context-window marker is kept as a suffix: `opus[1m]` and "Opus 5.5
///   (1M context)" → "Opus 5.5 · 1M".
/// - `gpt-5.6-sol` → "GPT-5.6 Sol"; `gemini-3-pro` → "Gemini 3 Pro".
/// - Anything else (`o3`, a custom id) is returned unchanged.
pub fn model_display_name(id: &str) -> String {
    let (base, window) = split_window(id);
    match base_display_name(&base) {
        Some(name) if window.is_empty() => name,
        Some(name) => format!("{name} · {window}"),
        None => id.trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_line_limits_say_which_window_stops_work() {
        let mut s = Session::default();
        s.merge(&json!({"statusLine":{"fiveHourPct":42.0,"sevenDayPct":10.0}}));
        assert_eq!(s.limits.exhausted(), None);
        s.merge(
            &json!({"statusLine":{"fiveHourPct":99.6,"fiveHourResetsAt":1_800_000_000,
            "sevenDayPct":100.0,"rateLimitWarning":"Approaching your limit"}}),
        );
        assert_eq!(s.limits.exhausted(), Some(("5-hour", Some(1_800_000_000))));
        assert_eq!(s.limits.warning.as_deref(), Some("Approaching your limit"));
        s.merge(&json!({"statusLine":{"five_hour_pct":3.0,"seven_day_pct":99.5}}));
        assert_eq!(s.limits.exhausted(), Some(("weekly", None)));
        assert_eq!(s.limits.warning, None, "a cleared warning clears");
    }

    use super::*;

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
        assert!(session("", "stream").takes_images());
        assert!(session("codex", "").takes_images());
        assert!(!session("claude", "pty").takes_images());
        assert!(!session("opencode", "stream").takes_images());
    }

    #[test]
    fn slash_menu_parses_the_snapshot_and_filters_a_single_token_draft() {
        let mut session = Session::default();
        session.merge(&serde_json::json!({"slashCommands": [
            {"name": "compact", "insert": "/compact", "description": "Compact the context", "kind": "command"},
            {"name": "code-review", "insert": "/code-review", "kind": "skill"},
            {"name": "review-pr", "insert": "$review-pr", "kind": "skill"},
            {"name": "bad name", "insert": "/bad name"},
            {"name": "evil", "insert": "rm -rf"},
            {"name": "legacy"}
        ]}));
        let names = |draft: &str| {
            slash_matches(&session.slash_commands, draft)
                .iter()
                .map(|c| c.insert.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            session.slash_commands.len(),
            4,
            "malformed rows are dropped"
        );
        assert_eq!(session.slash_commands[0].description, "Compact the context");
        // A bare `/` browses by section: commands, then skills.
        assert_eq!(
            names("/"),
            ["/compact", "/legacy", "/code-review", "$review-pr"]
        );
        assert_eq!(names("/co"), ["/compact", "/code-review"]);
        // Prefix matches first, then names containing the token.
        assert_eq!(names("/rev"), ["$review-pr", "/code-review"]);
        assert_eq!(names("/CO"), ["/compact", "/code-review"]);
        assert!(
            names("/compact ").is_empty(),
            "shut once an argument starts"
        );
        assert!(names("compact").is_empty());
        assert!(names("/zzz").is_empty());
        // A row without the key keeps the list; an explicit list replaces it.
        session.merge(&serde_json::json!({"mode": "input"}));
        assert_eq!(session.slash_commands.len(), 4);
        session.merge(&serde_json::json!({"slashCommands": []}));
        assert!(session.slash_commands.is_empty());
    }

    #[test]
    fn mcp_prompts_name_their_server_in_the_menu_and_read_as_a_command_row() {
        let mut session = Session::default();
        session.merge(&serde_json::json!({"slashCommands": [
            {"name": "mcp__demo__greet", "insert": "/mcp__demo__greet", "description": "Greet someone by name", "kind": "command"},
            {"name": "mcp__demo__review-pr", "insert": "/mcp__demo__review-pr", "kind": "command"},
            {"name": "mcp__", "insert": "/mcp__", "kind": "command"}
        ]}));
        let rows: Vec<_> = slash_matches(&session.slash_commands, "/greet")
            .into_iter()
            .chain(slash_matches(&session.slash_commands, "/review"))
            .map(|c| (c.label(), c.insert.as_str(), c.description.as_str()))
            .collect();
        // The label names the server; the description is the prompt's own;
        // the inserted text stays the name the CLI invokes.
        assert_eq!(
            rows,
            [
                (
                    "demo: greet".into(),
                    "/mcp__demo__greet",
                    "Greet someone by name"
                ),
                ("demo: review-pr".into(), "/mcp__demo__review-pr", ""),
            ]
        );
        assert_eq!(session.slash_commands[1].mcp(), Some(("demo", "review-pr")));
        assert_eq!(session.slash_commands[2].label(), "/mcp__", "not a prompt");
        assert_eq!(session.slash_commands[2].mcp(), None);

        let item = |args: Option<&str>| Item {
            kind: "slash_command".into(),
            name: "mcp__demo__greet".into(),
            args: args.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            item(Some("Bob cheerful")).display(),
            Some(("Command", "/mcp__demo__greet Bob cheerful".to_string()))
        );
        assert_eq!(
            item(None).display(),
            Some(("Command", "/mcp__demo__greet".to_string()))
        );
        // The transcript reads the raw row back as server, prompt and args.
        assert_eq!(
            mcp_prompt_invocation("/mcp__demo__greet Bob cheerful"),
            Some(("demo", "greet", "Bob cheerful"))
        );
        assert_eq!(
            mcp_prompt_invocation("/mcp__demo__greet"),
            Some(("demo", "greet", ""))
        );
        assert_eq!(mcp_prompt_invocation("/compact"), None);
        assert_eq!(mcp_prompt_invocation("mcp__demo__greet"), None);
    }

    /// `/greet` finds a prompt by its own name and `/demo` by its server;
    /// names that start with the token rank above names that only contain
    /// it; a bare `/` lists every entry under its section, built-ins first.
    #[test]
    fn slash_menu_ranks_prefixes_first_and_matches_mcp_server_and_prompt() {
        let command = |name: &str, kind: &str| SlashCommand {
            name: name.into(),
            insert: format!("/{name}"),
            description: String::new(),
            kind: kind.into(),
        };
        let commands = [
            command("mcp__github__review-pr", "command"),
            command("compact", "command"),
            command("code-review", "skill"),
            command("mcp__demo__greet", "command"),
            command("review", "command"),
            command("regreet", "skill"),
            command("mcp__demo__wave", "command"),
            command("demos", "skill"),
        ];
        let names = |draft: &str| {
            slash_matches(&commands, draft)
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("/greet"), ["mcp__demo__greet", "regreet"]);
        assert_eq!(
            names("/demo"),
            ["mcp__demo__greet", "mcp__demo__wave", "demos"]
        );
        assert_eq!(names("/GRE"), ["mcp__demo__greet", "regreet"]);
        // `review` and the github prompt start with it; code-review contains it.
        assert_eq!(
            names("/review"),
            ["mcp__github__review-pr", "review", "code-review"]
        );
        // The invocable name still matches as typed.
        assert_eq!(names("/mcp__demo"), ["mcp__demo__greet", "mcp__demo__wave"]);
        assert_eq!(names("/github"), ["mcp__github__review-pr"]);

        let browse: Vec<SlashCommand> =
            slash_matches(&commands, "/").into_iter().cloned().collect();
        assert_eq!(
            browse.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            [
                "compact",
                "review",
                "code-review",
                "regreet",
                "demos",
                "mcp__github__review-pr",
                "mcp__demo__greet",
                "mcp__demo__wave",
            ]
        );
        assert_eq!(
            slash_sections(&browse, "/"),
            [
                (0, "Commands".to_string()),
                (2, "Skills".to_string()),
                (5, "MCP: github".to_string()),
                (6, "MCP: demo".to_string()),
            ]
        );
        assert!(
            slash_sections(&browse, "/re").is_empty(),
            "a typed token is one ranked list"
        );
        // Nothing is cut: the menu scrolls instead.
        let many: Vec<SlashCommand> = (0..30).map(|i| command(&format!("c{i}"), "")).collect();
        assert_eq!(slash_matches(&many, "/").len(), 30);
        assert_eq!(slash_matches(&many, "/c").len(), 30);
    }
    use serde_json::json;

    /// The hub's camelCase row (and the daemon's own snake_case one) carry
    /// when the cache expires; a row without the key keeps it, null clears it.
    #[test]
    fn prompt_cache_follows_the_row_and_goes_cold_on_the_clock() {
        let mut session = Session::default();
        session.merge(&json!({"sessionId":"s","promptCache":{
            "ttlSeconds":3600,"lastRequestAt":1_000,"expiresAt":3_601_000,
            "contextTokens":624_000,"estimated":false,"coldCostUSD":6.24,"warmCostUSD":0.312}}));
        let cache = session.prompt_cache.clone().unwrap();
        assert_eq!(cache.context_tokens, 624_000);
        assert_eq!(cache.cold_cost_usd, Some(6.24));
        assert!(!cache.cold_at(3_600_999));
        assert!(cache.cold_at(3_601_000));
        session.merge(&json!({"sessionId":"s","mode":"stopped"}));
        assert_eq!(session.prompt_cache.as_ref(), Some(&cache));
        session.merge(&json!({"session_id":"s","prompt_cache":{
            "ttl_seconds":600,"last_request_at":5,"expires_at":600_005,
            "context_tokens":9,"estimated":true}}));
        let codex = session.prompt_cache.clone().unwrap();
        assert!(codex.estimated);
        assert_eq!(codex.cold_cost_usd, None);
        session.merge(&json!({"sessionId":"s","promptCache":null}));
        assert_eq!(session.prompt_cache, None);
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
    fn context_reading_follows_the_runtime_and_rejects_disproved_windows() {
        let mut session = Session::default();
        assert_eq!(session.context.reading(), None);
        session.merge(&json!({"usage":{"contextTokens":50_000,"contextLimit":200_000}}));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 25.);
        assert_eq!(reading.tokens, Some(50_000));
        // The status line is authoritative and supplies its own window.
        session.merge(&json!({"statusLine":{"contextUsedPct":42.0,"contextWindowSize":200_000}}));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 42.);
        assert_eq!(reading.tokens, Some(84_000));
        // Snapshots without the sources keep the last reading.
        session.merge(&json!({"mode":"responding"}));
        assert_eq!(session.context.reading().unwrap().pct, 42.);
        // Holding more than the claimed window disproves the pair.
        session.merge(&json!({
            "usage":{"contextTokens":400_000,"contextLimit":1_000_000},
            "resolvedContextWindow":1_000_000
        }));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 40.);
        assert_eq!(reading.window, Some(1_000_000));
        // Waiting for current-request usage shows nothing rather than a guess.
        session.merge(&json!({"statusLine":{"contextWindowSize":200_000,"contextUsageState":"waitingForRuntimeUsage"}}));
        assert!(session.context.waiting);
        assert_eq!(session.context.reading(), None);
        // claudemon's snake_case spelling reads the same.
        let mut raw = Session::default();
        raw.merge(
            &json!({"status_line":{"context_used_pct":10.0,"context_window_size":1_000_000}}),
        );
        assert_eq!(raw.context.reading().unwrap().tokens, Some(100_000));
    }

    #[test]
    fn model_ids_name_their_provider() {
        assert_eq!(model_provider("claude-sonnet-4-6"), Some("claude"));
        assert_eq!(model_provider("opus"), Some("claude"));
        assert_eq!(model_provider("anthropic/claude-haiku-4-5"), Some("claude"));
        assert_eq!(model_provider("gpt-5.6-luna"), Some("codex"));
        assert_eq!(model_provider("gpt-5-codex"), Some("codex"));
        assert_eq!(model_provider("llama-3"), None);
        assert_eq!(model_provider(""), None);
    }

    #[test]
    fn timestamped_provider_echoes_converge_in_snapshots_and_live_deltas() {
        let user = Item {
            kind: "user_message".into(),
            text: "Try spawning an agent".into(),
            ..Default::default()
        };
        let assistant = assistant("Which task should it work on?");
        let stamp = |mut item: Item| {
            item.timestamp = Some("2026-09-30T22:03:27Z".into());
            item
        };
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: vec![
                user.clone(),
                stamp(user.clone()),
                assistant.clone(),
                stamp(assistant.clone()),
            ],
        });
        assert_eq!(transcript.rows.len(), 2);
        assert!(transcript.rows.iter().all(|r| r.timestamp_ms.is_some()));
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
        // Sequence cursors still count raw events, even when echoes share a row.
        assert_eq!(
            transcript.delta(
                Delta {
                    seq: 5,
                    items: vec![stamp(assistant)],
                    ..Default::default()
                },
                true
            ),
            Fold::Changed
        );
        assert_eq!(transcript.rows.len(), 2);
        assert_eq!(transcript.seq, Some(5));
        let mut repeated = stamp(user.clone());
        repeated.timestamp = Some("2026-09-30T22:04:27Z".into());
        transcript.delta(
            Delta {
                seq: 6,
                items: vec![repeated],
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            transcript.rows.len(),
            3,
            "a genuine repeat with a new timestamp survives"
        );
        transcript.delta(
            Delta {
                seq: 8,
                items: vec![user.clone(), user],
                ..Default::default()
            },
            true,
        );
        assert_eq!(transcript.rows.len(), 5, "two fresh sends remain distinct");
    }

    /// An older page lands by cursor: folded with the held window, so a tool
    /// call on the page takes its result from the window, live deltas keep
    /// their cursor, and rows on screen keep their keys.
    #[test]
    fn an_older_page_folds_across_the_seam_and_keeps_the_live_cursor() {
        let items =
            |value: serde_json::Value| -> Vec<Item> { serde_json::from_value(value).unwrap() };
        let mut transcript = Transcript::default();
        // The log holds 6 items; the window is its newest two (seq 5..6): a
        // result whose call is on the page before, and the reply after it.
        transcript.snapshot_page(
            ConversationSnapshot {
                seq: 6,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"tool_result","tool_use_id":"t1","content":"3 files"},
                    {"kind":"assistant_text","text":"Three files changed."}
                ])),
            },
            Some(5),
            false,
        );
        assert!(transcript.has_older);
        assert_eq!(transcript.page_cursor(), Some(5));
        assert!(
            transcript.rows.iter().all(|r| r.tool.is_none()),
            "the call is not in the window, so there is no tool row yet"
        );
        let reply_key = transcript.rows.back().unwrap().key;
        // A live delta arrives before the page does.
        assert_eq!(
            transcript.delta(
                Delta {
                    seq: 7,
                    items: vec![Item {
                        kind: "user_message".into(),
                        text: "Thanks".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                false
            ),
            Fold::Changed
        );
        // A page for some other window is refused and changes nothing.
        let before = transcript.rows.len();
        assert!(!transcript.prepend_page(
            ConversationSnapshot {
                seq: 7,
                first_seq: 1,
                items: items(serde_json::json!([{"kind":"user_message","text":"stale"}])),
            },
            4,
            Some(3),
            false,
        ));
        assert_eq!(transcript.rows.len(), before);
        // The page before seq 5: items 3..4 (the question and the tool call).
        assert!(transcript.prepend_page(
            ConversationSnapshot {
                seq: 9,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"user_message","text":"What changed?"},
                    {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"git status"}}
                ])),
            },
            5,
            Some(3),
            false,
        ));
        let texts: Vec<&str> = transcript.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts.first(), Some(&"What changed?"));
        assert_eq!(texts.last(), Some(&"Thanks"));
        let tool = transcript
            .rows
            .iter()
            .find_map(|r| r.tool.as_ref())
            .expect("the call arrived with the page");
        assert!(tool.complete, "and took its result from the window held");
        assert_eq!(tool.output, "3 files");
        assert_eq!(
            transcript
                .rows
                .iter()
                .find(|r| r.text == "Three files changed.")
                .unwrap()
                .key,
            reply_key,
            "rows already on screen keep their keys"
        );
        // The page's own seq (9) is the log's, not what was applied here.
        assert_eq!(transcript.seq, Some(7));
        assert_eq!(transcript.delta(delta(8, "next"), false), Fold::Changed);
        assert!(transcript.has_older && transcript.omitted);
        assert_eq!(transcript.page_cursor(), Some(3));
        // The last page reaches the first retained item: nothing is older.
        assert!(transcript.prepend_page(
            ConversationSnapshot {
                seq: 9,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"user_message","text":"first"},
                    {"kind":"assistant_text","text":"second"}
                ])),
            },
            3,
            Some(1),
            false,
        ));
        assert!(!transcript.has_older && !transcript.omitted);
        assert_eq!(transcript.page_cursor(), None);
        assert_eq!(transcript.rows.front().unwrap().text, "first");
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
    }

    fn assistant(text: &str) -> Item {
        Item {
            kind: "assistant_text".into(),
            text: text.into(),
            ..Default::default()
        }
    }
    fn delta(seq: u64, text: &str) -> Delta {
        Delta {
            seq,
            items: vec![assistant(text)],
            ..Default::default()
        }
    }

    /// Codex's async questions and driver notices arrive as `assistant_text`
    /// but are rows of their own: streamed text never merges into them, nor
    /// they into it, from a delta or a full snapshot.
    #[test]
    fn async_questions_and_notices_never_merge_with_streamed_text() {
        let items: Vec<Item> = serde_json::from_value(serde_json::json!([
            {"kind":"assistant_text","text":"Looking."},
            {"kind":"assistant_text","text":"Which DB?\n1. Postgres","questions":[{"title":"Which DB?","options":["Postgres"]}],"async":true,"item_id":"q-1"},
            {"kind":"assistant_text","text":" More"},
            {"kind":"assistant_text","text":"An MCP server asked for input","notice":true},
            {"kind":"assistant_text","text":" and more"}
        ]))
        .unwrap();
        let mut live = Transcript::default();
        live.snapshot_for_transport(
            ConversationSnapshot {
                seq: 0,
                first_seq: 1,
                items: Vec::new(),
            },
            true,
        );
        for (n, item) in items.iter().cloned().enumerate() {
            live.delta(
                Delta {
                    seq: n as u64 + 1,
                    items: vec![item],
                    ..Default::default()
                },
                true,
            );
        }
        let mut read = Transcript::default();
        read.snapshot_for_transport(
            ConversationSnapshot {
                seq: 5,
                first_seq: 1,
                items,
            },
            true,
        );
        for transcript in [live, read] {
            let rows = transcript
                .rows
                .iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(
                rows,
                [
                    ("Assistant", "Looking."),
                    ("Questions", "Which DB?\n1. Postgres"),
                    ("Assistant", " More"),
                    ("Notice", "An MCP server asked for input"),
                    ("Assistant", " and more"),
                ]
            );
            let questions = &transcript.rows[1];
            assert_eq!(questions.item_id, "q-1");
            assert_eq!(questions.questions[0].options, ["Postgres"]);
        }
    }

    #[test]
    fn token_deltas_held_during_a_read_fold_into_one() {
        let mut held = Vec::new();
        for seq in 1..=500 {
            assert_eq!(buffer_delta(&mut held, delta(seq, "x")), 1);
        }
        assert_eq!(held[0].seq, 500);
        assert_eq!(held[0].items.len(), 500);
        // A gap or a reset starts a new held delta rather than corrupting the run.
        assert_eq!(buffer_delta(&mut held, delta(502, "y")), 2);
        let reset = Delta {
            reset: true,
            ..delta(1, "z")
        };
        assert_eq!(buffer_delta(&mut held, reset), 3);
        assert_eq!(buffer_delta(&mut held, delta(2, "w")), 4);
    }

    #[test]
    fn held_deltas_straddling_a_snapshot_apply_only_their_unseen_tail() {
        let mut held = Vec::new();
        for (seq, text) in [(3, "c"), (4, "d"), (5, "e")] {
            buffer_delta(&mut held, delta(seq, text));
        }
        let mut t = Transcript::default();
        // The read landed after seq 4 was produced but before seq 5.
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 4,
                first_seq: 1,
                items: vec![
                    assistant("a"),
                    assistant("b"),
                    assistant("c"),
                    assistant("d"),
                ],
            },
            true,
        );
        let key = t.rows[0].key;
        assert_eq!(t.delta(held.remove(0), true), Fold::Changed);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].text, "abcde");
        assert_eq!(t.rows[0].key, key);
        assert_eq!(t.seq, Some(5));
        // A delta starting past the cursor is still a gap.
        assert_eq!(t.delta(delta(7, "g"), true), Fold::Gap);
    }

    #[test]
    fn stream_snapshot_and_reset_preserve_markdown_across_fragments() {
        let parts = vec![
            assistant("Both scouts are running:\n- **Workspacer"),
            assistant(" child:** WS feature scout\n- **Native subagent:** native_scout"),
        ];
        let mut t = Transcript::default();
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 2,
                first_seq: 1,
                items: parts.clone(),
            },
            true,
        );
        assert_eq!(t.rows.len(), 1);
        assert_eq!(
            t.rows[0].text,
            "Both scouts are running:\n- **Workspacer child:** WS feature scout\n- **Native subagent:** native_scout"
        );
        let key = t.rows[0].key;
        t.delta(
            Delta {
                seq: 2,
                reset: true,
                items: parts.clone(),
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].key, key);
        t.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: parts,
        });
        assert_eq!(t.rows.len(), 2, "PTY blocks remain separate");
    }

    #[test]
    fn coalesced_snapshot_sequence_is_not_row_count() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 100,
            first_seq: 1,
            items: vec![assistant("hello")],
        });
        assert_eq!(t.delta(delta(101, " world"), true), Fold::Changed);
        assert_eq!(t.rows[0].text, "hello world");
        assert_eq!(t.delta(delta(101, " world"), true), Fold::Unchanged);
        assert_eq!(t.delta(delta(103, "lost"), true), Fold::Gap);
        assert_eq!(t.seq, Some(101));
    }

    #[test]
    fn reset_can_move_sequence_backwards_and_accumulated_chunks_replace() {
        let mut t = Transcript::default();
        t.delta(
            Delta {
                seq: 40,
                reset: true,
                items: vec![assistant("old")],
                ..Default::default()
            },
            true,
        );
        t.delta(
            Delta {
                seq: 1,
                reset: true,
                items: vec![assistant("new")],
                ..Default::default()
            },
            true,
        );
        t.delta(delta(2, "new text"), true);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].text, "new text");
    }

    #[test]
    fn bounded_history_preserves_utf8_and_published_rows() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![assistant("hello")],
        });
        let before = t.clone();
        t.delta(delta(2, " world"), true);
        assert_eq!(before.rows[0].text, "hello");
        for _ in 0..3_000 {
            t.push(assistant(&"🦀".repeat(20_000)), false);
        }
        assert!(t.rows.len() <= MAX_ROWS);
        assert!(t.bytes <= MAX_TRANSCRIPT_BYTES);
        assert!(
            t.rows
                .iter()
                .all(|r| r.text.len() <= MAX_ROW_BYTES && r.truncated)
        );
        assert!(t.omitted);
        assert!(t.rows.iter().all(|r| r.text.capacity() <= MAX_ROW_BYTES));
    }

    #[test]
    fn tools_pair_by_id_preserve_empty_errors_and_survive_refresh() {
        let items = vec![
            Item {
                kind: "tool_use".into(),
                id: "a".into(),
                name: "Read".into(),
                input: json!({"file_path":"a.rs"}),
                ..Default::default()
            },
            Item {
                kind: "tool_use".into(),
                id: "b".into(),
                name: "Edit".into(),
                input: json!({"file_path":"b.rs","old_string":"a","new_string":"b"}),
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "b".into(),
                content: "".into(),
                is_error: true,
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "a".into(),
                content: "1 code".into(),
                ..Default::default()
            },
        ];
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: items.clone(),
        });
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0].tool.as_ref().unwrap().output, "1 code");
        assert!(t.rows[1].tool.as_ref().unwrap().is_error);
        assert!(t.rows[1].tool.as_ref().unwrap().complete);
        let before = t.rows[0].clone();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items,
        });
        assert!(Arc::ptr_eq(&before, &t.rows[0]));
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
        assert_eq!(
            t.delta(
                Delta {
                    seq: 5,
                    items: vec![Item {
                        kind: "tool_result".into(),
                        tool_use_id: "evicted".into(),
                        content: "Still visible".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                true
            ),
            Fold::Changed
        );
        assert_eq!(t.rows.back().unwrap().text, "Still visible");
    }
    #[test]
    fn failed_results_outside_the_window_and_command_stderr_stay_visible() {
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 10,
            items: vec![
                Item {
                    kind: "tool_result".into(),
                    tool_use_id: "missing".into(),
                    is_error: true,
                    ..Default::default()
                },
                Item {
                    kind: "command_output".into(),
                    output: "permission denied".into(),
                    is_error: true,
                    ..Default::default()
                },
                Item {
                    kind: "command_output".into(),
                    is_error: true,
                    ..Default::default()
                },
            ],
        });
        assert_eq!(transcript.rows.len(), 3);
        assert_eq!(transcript.rows[0].role, "Tool error");
        assert_eq!(transcript.rows[0].text, "Failed without output");
        assert_eq!(transcript.rows[1].role, "Command error");
        assert_eq!(transcript.rows[1].text, "permission denied");
        assert_eq!(transcript.rows[2].text, "Failed without output");
    }

    #[test]
    fn structured_payloads_obey_the_transcript_budget() {
        let mut t = Transcript::default();
        for n in 0..100 {
            t.push(
                Item {
                    kind: "tool_use".into(),
                    id: n.to_string(),
                    name: "Write".into(),
                    input: json!({"content":"x".repeat(100000)}),
                    ..Default::default()
                },
                false,
            );
            t.push(
                Item {
                    kind: "tool_result".into(),
                    tool_use_id: n.to_string(),
                    content: "y".repeat(100000),
                    ..Default::default()
                },
                false,
            );
        }
        assert!(t.bytes <= MAX_TRANSCRIPT_BYTES);
        assert!(t.omitted);
        assert!(t.rows.iter().all(|r| r.truncated));
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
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
    fn model_names_read_like_product_names() {
        for (id, name) in [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("anthropic/claude-sonnet-4-6", "Sonnet 4.6"),
            ("claude-sonnet-5-5", "Sonnet 5.5"),
            ("claude-haiku-5-5", "Haiku 5.5"),
            ("claude-fable-5-2", "Fable 5.2"),
            ("claude-opus-5-5[1m]", "Opus 5.5 · 1M"),
            ("us.anthropic.claude-opus-4-1-20250805-v1:0", "Opus 4.1"),
            ("claude-opus-4-1@20250805", "Opus 4.1"),
            // Claude Code's own status-line names read the same as the ids.
            ("Opus 5.5", "Opus 5.5"),
            ("Opus 4.8 (1M context)", "Opus 4.8 · 1M"),
            ("Claude 3.5 Haiku", "Haiku 3.5"),
            // An alias nothing has resolved yet names its family only.
            ("opus", "Opus"),
            ("opus[1m]", "Opus · 1M"),
            ("fable", "Fable"),
            ("opusplan", "Opus Plan"),
            ("gpt-5.6-sol", "GPT-5.6 Sol"),
            ("gpt-5.4", "GPT-5.4"),
            ("gpt-5.5-codex", "GPT-5.5 Codex"),
            ("gpt-5.4-mini", "GPT-5.4 Mini"),
            ("gemini-3-pro", "Gemini 3 Pro"),
            ("gemini-2.5-flash-lite", "Gemini 2.5 Flash Lite"),
            ("Gemini 3.8 Flash", "Gemini 3.8 Flash"),
            ("o3", "o3"),
            ("my-custom-model", "my-custom-model"),
            ("custom[1m]", "custom[1m]"),
            ("", ""),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
            // Formatting a formatted name changes nothing.
            assert_eq!(model_display_name(name), name, "{name}");
        }
    }

    #[test]
    fn aliases_read_as_the_version_a_session_saw_them_run_as() {
        assert_eq!(model_display_name("opus"), "Opus");
        // Only an alias resolving to the same family teaches anything.
        learn_alias_version("claude-opus-4-8", "claude-opus-5-5");
        learn_alias_version("opus", "claude-sonnet-5-5");
        learn_alias_version("opus", "opus");
        assert_eq!(model_display_name("opus"), "Opus");
        learn_alias_version("opus[1m]", "Opus 4.8 (1M context)");
        assert_eq!(model_display_name("opus"), "Opus 4.8");
        learn_alias_version("opus", "claude-opus-5-5");
        // Newest wins: a stale report of the old version does not undo it.
        learn_alias_version("opus", "claude-opus-4-8");
        for (id, name) in [
            ("opus", "Opus 5.5"),
            ("opus[1m]", "Opus 5.5 · 1M"),
            ("Opus", "Opus 5.5"),
            ("opusplan", "Opus Plan 5.5"),
            // Pinned ids keep their own version.
            ("claude-opus-4-8", "Opus 4.8"),
            ("sonnet", "Sonnet"),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
        }
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"sonnet"},
            "statusLine":{"modelDisplay":"Sonnet 5.5"}}));
        assert_eq!(model_display_name("sonnet"), "Sonnet 5.5");
        // A session that has not reported yet already shows the version.
        let mut fresh = Session::default();
        fresh.merge(&json!({"requestedSelection":{"model":"sonnet"}}));
        assert_eq!(fresh.display_model(), "Sonnet 5.5");
    }

    fn version_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-model-versions-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("workspacer/native-model-versions.json")
    }

    #[test]
    fn saved_alias_versions_round_trip_and_skip_what_they_do_not_know() {
        let path = version_file("round-trip");
        assert!(load_version_table(&path).unwrap().is_empty());
        let table: VersionTable = [("opus", vec![5, 5]), ("haiku", vec![5])].into();
        save_version_table(&path, &table).unwrap();
        assert_eq!(load_version_table(&path).unwrap(), table);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""opus": "5.5""#), "{text}");
        std::fs::write(
            &path,
            r#"{"opus":"5.5","gpt":"5","sonnet":"latest","fable":"","haiku":"4.10"}"#,
        )
        .unwrap();
        let table = load_version_table(&path).unwrap();
        assert_eq!(table, [("opus", vec![5, 5]), ("haiku", vec![4, 10])].into());
        std::fs::write(&path, "not json").unwrap();
        assert!(load_version_table(&path).is_err());
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn aliases_read_as_the_saved_version_from_startup_and_only_move_forward() {
        let path = version_file("startup");
        save_version_table(
            &path,
            &[("opus", vec![5, 1]), ("sonnet", vec![5, 5])].into(),
        )
        .unwrap();
        assert_eq!(model_display_name("opus"), "Opus");
        let generation = alias_versions_generation();
        remember_alias_versions(path.clone()).unwrap();
        // Before any session has reported: the versions an earlier run saw.
        assert_eq!(model_display_name("opus"), "Opus 5.1");
        assert_eq!(model_display_name("sonnet[1m]"), "Sonnet 5.5 · 1M");
        assert_eq!(model_display_name("haiku"), "Haiku");
        assert!(alias_versions_generation() > generation);
        // A live report newer than the saved one wins, and is saved.
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"opus"},
            "statusLine":{"modelDisplay":"Opus 5.5"}}));
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        let saved = load_version_table(&path).unwrap();
        assert_eq!(saved.get("opus"), Some(&vec![5, 5]));
        assert_eq!(saved.get("sonnet"), Some(&vec![5, 5]));
        // A stale report of an older version does not downgrade either.
        let generation = alias_versions_generation();
        learn_alias_version("opus", "claude-opus-4-8");
        learn_alias_version("sonnet", "claude-sonnet-5-1");
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        assert_eq!(model_display_name("sonnet"), "Sonnet 5.5");
        assert_eq!(alias_versions_generation(), generation);
        assert_eq!(load_version_table(&path).unwrap(), saved);
        // A hub guess is shown when newer but never saved.
        guess_alias_version("haiku", "Haiku 5");
        assert_eq!(model_display_name("haiku"), "Haiku 5");
        assert_eq!(load_version_table(&path).unwrap(), saved);
        // A file that fell behind what this run already knew is caught up.
        std::fs::write(&path, r#"{"opus":"4.8"}"#).unwrap();
        remember_alias_versions(path.clone()).unwrap();
        assert_eq!(load_version_table(&path).unwrap(), saved);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn saving_merges_with_the_file_and_never_lowers_another_writers_version() {
        let path = version_file("merge");
        remember_alias_versions(path.clone()).unwrap();
        learn_alias_version("opus", "claude-opus-5-5");
        // Another app instance saves a newer Sonnet and a newer Opus.
        std::fs::write(&path, r#"{"opus":"6.1","sonnet":"6"}"#).unwrap();
        // This run's next save keeps both, and this run shows them too.
        learn_alias_version("haiku", "claude-haiku-5-2");
        assert_eq!(
            load_version_table(&path).unwrap(),
            [
                ("opus", vec![6, 1]),
                ("sonnet", vec![6]),
                ("haiku", vec![5, 2])
            ]
            .into()
        );
        assert_eq!(model_display_name("opus"), "Opus 6.1");
        assert_eq!(model_display_name("sonnet"), "Sonnet 6");
        // Writers in this process never lose each other's families, and no
        // temp file is left behind.
        let families = ["opus", "sonnet", "haiku", "fable"];
        std::thread::scope(|scope| {
            for (n, family) in families.iter().enumerate() {
                let path = &path;
                scope.spawn(move || {
                    let table: VersionTable = [(*family, vec![9, n as u64 + 1])].into();
                    save_version_table(path, &table).unwrap();
                });
            }
        });
        let table = load_version_table(&path).unwrap();
        for (n, family) in families.iter().enumerate() {
            assert_eq!(table.get(family), Some(&vec![9, n as u64 + 1]), "{family}");
        }
        let dir = path.parent().unwrap();
        let names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["native-model-versions.json"]);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_unparsable_versions_file_is_kept_aside_not_overwritten() {
        for (name, content) in [
            ("corrupt", "not json"),
            // A newer format this build does not understand.
            ("newer", r#"{"opus":{"version":[5,5],"seen":"2026-11-01"}}"#),
        ] {
            let path = version_file(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            let error = remember_alias_versions(path.clone())
                .unwrap_err()
                .to_string();
            assert!(error.contains("kept it as"), "{error}");
            let dir = path.parent().unwrap();
            let aside: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().contains(".corrupt-"))
                .collect();
            assert_eq!(aside.len(), 1, "{name}");
            assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), content);
            // Saving starts a fresh file beside the kept one.
            learn_alias_version("fable", "claude-fable-5");
            assert_eq!(
                load_version_table(&path).unwrap(),
                [("fable", vec![5])].into()
            );
            assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), content);
            std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_versions_file_that_cannot_be_read_is_never_written() {
        let path = version_file("unreadable");
        // A directory where the file should be: reading fails outright.
        std::fs::create_dir_all(&path).unwrap();
        assert!(remember_alias_versions(path.clone()).is_err());
        learn_alias_version("opus", "claude-opus-5-5");
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_kept_runtime_report_does_not_teach_a_new_alias_selection() {
        let mut s = Session::default();
        s.merge(&json!({"requestedSelection":{"model":"claude-opus-4-1"},
            "statusLine":{"modelDisplay":"Opus 4.1"}}));
        assert_eq!(model_display_name("opus"), "Opus");
        // Switched to the alias: the hub repeats the old status line until
        // Claude reports again, so the alias learns nothing from it and the
        // session does not show the old pinned version.
        for _ in 0..2 {
            s.merge(&json!({"requestedSelection":{"model":"opus"},
                "statusLine":{"modelDisplay":"Opus 4.1"}}));
            assert_eq!(model_display_name("opus"), "Opus");
            assert_eq!(s.display_model(), "Opus");
        }
        // An update that carries no report teaches nothing either.
        s.merge(&json!({"label":"renamed"}));
        assert_eq!(model_display_name("opus"), "Opus");
        // The new report is learned.
        s.merge(&json!({"statusLine":{"modelDisplay":"Opus 5.5"}}));
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        assert_eq!(s.display_model(), "Opus 5.5");
        // Switching back: the pinned model's own report shows again, and a
        // pinned report never teaches the alias.
        s.merge(&json!({"requestedSelection":{"model":"claude-opus-4-1"}}));
        s.merge(&json!({"statusLine":{"modelDisplay":"Opus 4.1"}}));
        assert_eq!(s.display_model(), "Opus 4.1");
        assert_eq!(model_display_name("opus"), "Opus 5.5");
    }

    #[test]
    fn only_real_claude_ids_and_aliases_read_as_claude() {
        for (id, name, provider) in [
            ("my-sonnet-finetune", "my-sonnet-finetune", None),
            ("sonnet-finetune", "sonnet-finetune", None),
            ("org/opus-distilled-7b", "org/opus-distilled-7b", None),
            ("opusplan", "Opus Plan", Some("claude")),
            ("opusplan[1m]", "Opus Plan · 1M", Some("claude")),
            ("haiku[1m]", "Haiku · 1M", Some("claude")),
            ("claude-opus-4-1@20250805", "Opus 4.1", Some("claude")),
            (
                "us.anthropic.claude-opus-4-1-20250805-v1:0",
                "Opus 4.1",
                Some("claude"),
            ),
            ("Claude 3.5 Haiku", "Haiku 3.5", Some("claude")),
            ("Opus 4.8 (1M context)", "Opus 4.8 · 1M", Some("claude")),
            (
                "gemini-2.5-flash-preview-05-20",
                "Gemini 2.5 Flash Preview",
                Some("antigravity"),
            ),
            ("gpt-4o-2024-08-06", "GPT-4o", Some("codex")),
            ("gpt-4o-mini-2024-07-18", "GPT-4o Mini", Some("codex")),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
            assert_eq!(model_display_name(name), name, "{name}");
            assert_eq!(model_provider(id), provider, "{id}");
            assert_eq!(model_provider(name), provider, "{name}");
        }
        assert_eq!(model_family("my-sonnet-finetune"), "my-sonnet-finetune");
        assert_ne!(model_family("my-sonnet-finetune"), model_family("sonnet"));
        // Not an alias, so it never learns or is shown as one.
        learn_alias_version("my-sonnet-finetune", "claude-sonnet-5-5");
        learn_alias_version("sonnet", "my-sonnet-5-finetune");
        assert_eq!(model_display_name("sonnet"), "Sonnet");
    }

    #[test]
    fn trailing_zero_versions_are_the_same_version() {
        assert_eq!(model_display_name("Sonnet 6.0"), "Sonnet 6");
        assert_eq!(model_display_name("claude-sonnet-6-0"), "Sonnet 6");
        learn_alias_version("sonnet", "Sonnet 6.0");
        assert_eq!(model_display_name("sonnet"), "Sonnet 6");
        let generation = alias_versions_generation();
        learn_alias_version("sonnet", "claude-sonnet-6");
        guess_alias_version("sonnet", "Sonnet 6.0.0");
        assert_eq!(alias_versions_generation(), generation);
        let path = version_file("zeros");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"opus":"5.0"}"#).unwrap();
        assert_eq!(
            load_version_table(&path).unwrap(),
            [("opus", vec![5])].into()
        );
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn model_helpers_compare_lines_and_windows() {
        assert_eq!(model_family("opus[1m]"), "opus");
        assert_eq!(model_family("Opus 4.8 (1M context)"), "opus");
        assert_eq!(model_family("claude-opus-5-5"), "opus");
        assert_eq!(model_family("gpt-5.5-codex"), "gpt-5.5-codex");
        assert!(model_is_pinned("claude-opus-5-5"));
        assert!(!model_is_pinned("opus[1m]"));
        assert!(model_is_pinned("gpt-5.4"));
        assert!(!model_is_pinned(""));
        assert_eq!(context_window_label(1_000_000), "1M");
        assert_eq!(context_window_label(200_000), "200K");
        assert_eq!(model_provider("opus[1m]"), Some("claude"));
        assert_eq!(model_provider("Claude 3.5 Haiku"), Some("claude"));
        assert_eq!(model_provider("gpt-5.5-codex"), Some("codex"));
        assert_eq!(model_provider("gemini-3-pro"), Some("antigravity"));
        assert_eq!(model_provider("o3"), None);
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
    fn message_times_keep_stream_start_and_join_tool_completion() {
        let start = "2026-09-27T12:00:00Z";
        let end = "2026-09-27T12:00:07Z";
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "assistant_text".into(),
                text: "Hello".into(),
                timestamp: Some(start.into()),
                ..Default::default()
            }],
        });
        t.delta(
            Delta {
                seq: 2,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: " world".into(),
                    timestamp: Some(end.into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            t.rows[0].timestamp_ms,
            crate::conversation::timing::parse_timestamp(start)
        );
        t.push(
            Item {
                kind: "tool_use".into(),
                id: "t1".into(),
                name: "Read".into(),
                timestamp: Some(start.into()),
                ..Default::default()
            },
            false,
        );
        t.push(
            Item {
                kind: "tool_result".into(),
                tool_use_id: "t1".into(),
                content: "result".into(),
                timestamp: Some(end.into()),
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            t.rows[1].timestamp_ms,
            crate::conversation::timing::parse_timestamp(start)
        );
        assert_eq!(
            t.rows[1].tool.as_ref().unwrap().completed_at_ms,
            crate::conversation::timing::parse_timestamp(end)
        );
        let missing: Item =
            serde_json::from_value(json!({"kind":"user_message","text":"legacy"})).unwrap();
        assert!(missing.timestamp.is_none());
    }
    #[test]
    fn reseeding_history_preserves_unchanged_rows_and_streaming_identity() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: vec![assistant("First"), assistant("Second")],
        });
        let before = t.clone();
        t.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 1,
            items: vec![assistant("First"), assistant("Second grows")],
        });
        assert!(Arc::ptr_eq(&t.rows[0], &before.rows[0]));
        assert!(!Arc::ptr_eq(&t.rows[1], &before.rows[1]));
        assert_eq!(t.rows[1].key, before.rows[1].key);
        assert_eq!(before.rows[1].text, "Second");
    }

    #[test]
    fn reasoning_fragments_fold_by_item_and_never_into_the_reply() {
        let thinking = |id: &str, text: &str| {
            serde_json::from_value::<Item>(json!({"kind":"reasoning","item_id":id,"text":text}))
                .unwrap()
        };
        let mut t = Transcript::default();
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![thinking("m1:0", "Reading the ")],
            },
            true,
        );
        for (seq, item) in [
            (2, thinking("m1:0", "parser first.")),
            (3, assistant("Here is the fix.")),
            (4, thinking("m1:0", " Then the tests.")),
            (5, assistant(" Done.")),
        ] {
            t.delta(
                Delta {
                    seq,
                    items: vec![item],
                    ..Default::default()
                },
                true,
            );
        }
        let roles: Vec<_> = t.rows.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["Thinking", "Assistant"]);
        assert_eq!(t.rows[0].text, "Reading the parser first. Then the tests.");
        assert_eq!(t.rows[1].text, "Here is the fix. Done.");
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
        // A reseed keeps the growing block's key.
        let key = t.rows[0].key;
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 6,
                first_seq: 1,
                items: vec![thinking(
                    "m1:0",
                    "Reading the parser first. Then the tests. More",
                )],
            },
            true,
        );
        assert_eq!(t.rows[0].key, key);
        // Another block is its own row.
        t.delta(
            Delta {
                seq: 7,
                items: vec![thinking("m2:0", "Second thought")],
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 2);
    }

    #[test]
    fn compaction_dividers_and_user_uuids_come_through() {
        let items: Vec<Item> = serde_json::from_value(json!([
            {"kind":"user_message","text":"first","uuid":"6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c3d"},
            {"kind":"compaction","trigger":"auto","pre_tokens":25000,"post_tokens":2800},
            {"kind":"user_message","text":"steered"},
            {"kind":"user_message","text":"bad id","uuid":"not a uuid"}
        ]))
        .unwrap();
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items,
        });
        assert_eq!(t.rows[0].uuid, "6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c3d");
        assert_eq!(t.rows[1].role, "Compaction");
        assert_eq!(
            t.rows[1].text,
            "Context compacted (auto) · 25k → 2.8k tokens"
        );
        assert_eq!(t.rows[2].uuid, "");
        assert_eq!(t.rows[3].uuid, "");
        // The transcript tailer's timestamped echo carries the uuid in.
        let echo = Item {
            kind: "user_message".into(),
            text: "steered".into(),
            uuid: "u-2".into(),
            timestamp: Some("2026-10-14T10:00:00Z".into()),
            ..Default::default()
        };
        t.delta(
            Delta {
                seq: 5,
                items: vec![echo],
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[2].uuid, "u-2");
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
        assert_eq!(s.card().as_deref(), Some("req-7"));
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
        assert_eq!(s.card().as_deref(), Some("req-7"));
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
