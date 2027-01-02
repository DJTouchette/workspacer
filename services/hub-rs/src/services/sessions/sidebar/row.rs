//! One session as the sidebar's shared rules read it, folded from the rows
//! the hub sends every client. Native's session model folds the same rows
//! the same way; `contracts/sidebar-cases.json` holds both to it.
use serde_json::Value;
use workspacer_kernel::sidebar::state::Life;
use workspacer_kernel::sidebar::{
    self, MAX_PROVIDER_CHILDREN, Reported, Work, kept_subagents, provider_active, provider_running,
    provider_terminal,
};
use workspacer_kernel::turn::TurnEnd;
use workspacer_kernel::{Provider, SessionMode};

/// A provider subagent.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Child {
    pub id: String,
    pub description: String,
    pub kind: String,
    pub status: String,
    pub model: String,
    pub started: Option<i64>,
    pub completed: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Session {
    /// Its key: the id, `hub:<peer>/<id>` for a linked machine's.
    pub key: String,
    /// The id its own hub knows it by.
    pub id: String,
    pub host: Option<String>,
    pub parent: String,
    pub continues_from: String,
    pub label: String,
    pub cwd: String,
    pub project_cwd: String,
    pub provider: Provider,
    mode: Option<SessionMode>,
    ended: bool,
    starting: bool,
    approval: bool,
    question: bool,
    site: bool,
    /// What its open card or held page asks, in one line.
    pub asks: Option<String>,
    pub children: Vec<Child>,
    background: u64,
    agent_tasks: bool,
    running_tasks: bool,
    tool_calls: Option<u64>,
    created: Option<i64>,
    last_activity: Option<i64>,
    completed: Option<i64>,
    surfaced: Option<i64>,
    pub last_turn: Option<TurnEnd>,
    /// Its turn has been silent since.
    pub quiet_since: Option<i64>,
    pub start_failed: bool,
    pub resume_refused: bool,
    pub never_written: bool,
    /// A Peer's row: its own hub has it as Paused.
    pub paused: bool,
    pub job: bool,
    pub lookout: bool,
    /// When its prompt cache goes cold.
    pub cache_expires: Option<i64>,
    /// What was chosen, and its window.
    pub model: String,
    pub window: Option<u64>,
    /// What it reports running.
    pub observed: String,
    usage_model: String,
    /// The report that described an earlier choice.
    stale: String,
}

fn text<'a>(row: &'a Value, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| row.get(*name).and_then(Value::as_str))
}

fn field<'a>(row: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| row.get(*name))
}

fn time(row: &Value, names: &[&str]) -> Option<i64> {
    let value = field(row, names)?;
    value
        .as_i64()
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(value.as_str()?)
                .ok()
                .map(|at| at.timestamp_millis())
        })
        .filter(|at| *at != 0)
}

/// What `row`'s open card, or the page its browser holds, asks: the words
/// native's `wanted` reads off the same row.
pub(in crate::services) fn asked(row: &Value) -> Option<String> {
    use sidebar::status::{ASKS_PLAN, asks_answer, asks_site, asks_tool};
    let pending = &row["pending"];
    let approval = if row["pendingApproval"].is_object() {
        &row["pendingApproval"]
    } else if pending["kind"] == "approval" {
        pending
    } else {
        &Value::Null
    };
    if !approval.is_null() {
        let input = &approval["toolInput"];
        let tool = text(approval, &["toolName", "tool"]).unwrap_or("Tool");
        let plan = input["plan"].as_str().unwrap_or("").trim();
        if tool == "ExitPlanMode" && !plan.is_empty() {
            return Some(ASKS_PLAN.to_owned());
        }
        let about = text(input, &["command", "file_path"]).unwrap_or("");
        return Some(asks_tool(tool, about.lines().next().unwrap_or("")));
    }
    let questions = [&row["pendingQuestions"], &pending["questions"]]
        .into_iter()
        .find_map(Value::as_array);
    if let Some(first) = questions.and_then(|questions| questions.first()) {
        let asks = text(first, &["question", "header"])?;
        return Some(asks_answer(asks, questions?.len() - 1));
    }
    row["browserAsk"]["site"].as_str().map(asks_site)
}

impl Session {
    pub fn new(key: String, id: &str, host: Option<&str>) -> Self {
        Self {
            key,
            id: id.to_owned(),
            host: host.map(str::to_owned),
            ..Self::default()
        }
    }

    /// Fold a row in: a whole one, or a partial one that leaves what it does
    /// not name.
    pub fn merge(&mut self, row: &Value) {
        // A whole engine row always carries `compacting`: an optional field
        // it omits has cleared.
        let full = row.get("compacting").is_some_and(Value::is_boolean);
        let set = |target: &mut String, names: &[&str]| {
            if let Some(value) = text(row, names) {
                *target = value.to_owned();
            }
        };
        set(&mut self.label, &["label", "customName", "name", "title"]);
        set(&mut self.cwd, &["cwd"]);
        set(&mut self.project_cwd, &["projectCwd"]);
        let key = |id: &str| match &self.host {
            Some(host) if !id.is_empty() => format!("hub:{host}/{id}"),
            _ => id.to_owned(),
        };
        if let Some(parent) = text(row, &["parentSessionId", "parent_session_id"]) {
            self.parent = key(parent);
        }
        if let Some(source) = text(row, &["continuesFrom"]) {
            self.continues_from = key(source);
        }
        if let Some(job) = text(row, &["jobId"]) {
            self.job = !job.is_empty();
        }
        if let Some(provider) = text(row, &["provider"]) {
            self.provider = Some(provider)
                .filter(|p| !p.is_empty())
                .map(Provider::from)
                .unwrap_or_default();
        }
        self.merge_state(row, full);
        self.merge_model(row);
        self.merge_work(row);
        for (target, names) in [
            (
                &mut self.resume_refused,
                ["resumeRefused", "resume_refused"],
            ),
            (&mut self.never_written, ["neverWritten", "never_written"]),
        ] {
            match field(row, &names) {
                Some(value) => *target = *value == true,
                None if full => *target = false,
                None => {}
            }
        }
        match row.get("paused") {
            Some(paused) => self.paused = *paused == true,
            // Said on every whole row, and by one that says what it does.
            None if full || row.get("mode").is_some() => self.paused = false,
            None => {}
        }
        match field(row, &["startFailed", "start_failed"]) {
            Some(why) => self.start_failed = why.as_str().is_some_and(|w| !w.trim().is_empty()),
            None if full => self.start_failed = false,
            None => {}
        }
        match field(row, &["lastTurn", "last_turn"]) {
            Some(turn) => self.last_turn = TurnEnd::read(turn),
            None if full => self.last_turn = None,
            None => {}
        }
        match field(row, &["surfacedAt", "surfaced_at"]) {
            Some(at) => self.surfaced = at.as_i64().filter(|at| *at > 0),
            None if full => self.surfaced = None,
            None => {}
        }
        match field(row, &["quietSince", "quiet_since"]) {
            Some(at) => self.quiet_since = at.as_i64(),
            None if full => self.quiet_since = None,
            None => {}
        }
        if let Some(cache) = field(row, &["promptCache", "prompt_cache"]) {
            self.cache_expires = field(cache, &["expiresAt", "expires_at"]).and_then(Value::as_i64);
        }
        if let Some(lookout) = row
            .get("lookout")
            .or_else(|| row.pointer("/metadata/lookout"))
            .and_then(Value::as_bool)
        {
            self.lookout = lookout;
        }
    }

    fn merge_state(&mut self, row: &Value, full: bool) {
        let mode = text(row, &["mode", "ambientState"]);
        if let Some(mode) = mode {
            self.mode = Some(mode).filter(|m| !m.is_empty()).map(SessionMode::from);
        }
        if let Some(starting) = row.get("starting").and_then(Value::as_bool) {
            self.starting = starting;
        } else if row.get("mode").is_some() || row.get("ambientState").is_some() {
            self.starting = false;
        }
        // A row that names a mode without a status is newer than an `ended`
        // stamp.
        if let Some(status) = row.get("status").and_then(Value::as_str) {
            self.ended = status == "ended";
        } else if mode.is_some_and(|m| !m.is_empty()) {
            self.ended = false;
        }
        let present = |key: &str| row.get(key).map(|value| !value.is_null());
        let pending = row.get("pending");
        if let Some(approval) = present("pendingApproval")
            .or_else(|| pending.map(|pending| pending["kind"] == "approval"))
        {
            self.approval = approval;
        }
        if let Some(question) = present("pendingQuestions")
            .or_else(|| pending.map(|pending| pending["kind"] == "question"))
        {
            self.question = question;
        }
        match row.get("browserAsk") {
            Some(ask) => self.site = !ask.is_null(),
            None if full => self.site = false,
            None => {}
        }
        if full
            || [
                "pending",
                "pendingApproval",
                "pendingQuestions",
                "browserAsk",
            ]
            .iter()
            .any(|key| row.get(*key).is_some())
        {
            self.asks = asked(row);
        }
    }

    fn merge_model(&mut self, row: &Value) {
        let at = |path: &str| row.pointer(path).and_then(Value::as_str);
        let chosen_before = self.model.clone();
        if let Some(model) = text(row, &["model"]) {
            self.model = model.to_owned();
        }
        if let Some(model) = at("/requestedSelection/model").or_else(|| at("/settings/model")) {
            self.model = model.to_owned();
            let from = if row.get("requestedSelection").is_some() {
                "/requestedSelection/contextWindow"
            } else {
                "/settings/contextWindow"
            };
            self.window = row.pointer(from).and_then(Value::as_u64);
        } else if row.get("model").is_none()
            && let Some(model) = at("/usage/model").filter(|m| !m.is_empty())
        {
            self.model = model.to_owned();
        }
        if self.model != chosen_before {
            let stale = std::mem::take(&mut self.observed);
            if !stale.is_empty() {
                self.stale = stale;
            }
        }
        if let Some(model) = [
            "/statusLine/modelDisplay",
            "/status_line/model_display",
            "/usage/model",
        ]
        .into_iter()
        .find_map(at)
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != self.stale)
        {
            self.observed = model.to_owned();
            self.stale.clear();
        }
        if let Some(model) = row.pointer("/usage/model").or_else(|| row.get("model")) {
            self.usage_model = model.as_str().unwrap_or("").to_owned();
        }
    }

    fn merge_work(&mut self, row: &Value) {
        if let Some(reported) = row.get("subagents") {
            self.merge_children(reported.as_array().map_or(&[][..], Vec::as_slice));
        }
        if let Some(count) =
            field(row, &["background_tasks", "backgroundTasks"]).and_then(Value::as_u64)
        {
            self.background = count;
            if row.get("background_task_list").is_none() {
                (self.agent_tasks, self.running_tasks) = (false, false);
            }
        }
        if let Some(list) = row.get("background_task_list") {
            let running = |task: &&Value| {
                task["id"].as_str().is_some_and(|id| !id.is_empty())
                    && !matches!(
                        task["status"].as_str().unwrap_or("").trim(),
                        "completed" | "failed" | "killed" | "stopped"
                    )
            };
            let tasks: Vec<_> = list
                .as_array()
                .into_iter()
                .flatten()
                .filter(running)
                .collect();
            self.running_tasks = !tasks.is_empty();
            self.agent_tasks = tasks.iter().any(|task| {
                matches!(
                    task["taskType"].as_str().unwrap_or(""),
                    "local_agent" | "in_process_teammate" | "remote_agent" | "local_workflow"
                )
            });
        }
        if let Some(calls) = field(row, &["toolCalls", "totalToolCalls", "tool_calls"]) {
            self.tool_calls = calls.as_u64();
        }
        for (target, names) in [
            (
                &mut self.created,
                &["startedAt", "started_at", "createdAt"][..],
            ),
            (
                &mut self.completed,
                &["completedAt", "completed_at", "endedAt"][..],
            ),
            (
                &mut self.last_activity,
                &["lastActivity", "updatedAt", "updated_at"][..],
            ),
        ] {
            if field(row, names).is_some() {
                *target = time(row, names);
            }
        }
        if provider_active(text(row, &["status", "mode", "ambientState"]).unwrap_or("")) {
            self.completed = None;
        }
    }

    fn merge_children(&mut self, reported: &[Value]) {
        let held = |child: &Value| {
            let id = child["id"].as_str()?;
            self.children.iter().find(|held| held.id == id)
        };
        let kept = kept_subagents(
            &reported
                .iter()
                .map(|child| Reported {
                    status: child["status"]
                        .as_str()
                        .or_else(|| held(child).map(|held| held.status.as_str()))
                        .unwrap_or(""),
                    was_live: held(child).is_some_and(|held| !provider_terminal(&held.status)),
                })
                .collect::<Vec<_>>(),
        );
        let mut children: Vec<Child> = Vec::new();
        for ix in kept {
            let child = &reported[ix];
            let Some(id) = child["id"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            if children.iter().any(|kept| kept.id == id) {
                continue;
            }
            let before = held(child);
            let own = |names: &[&str], before: fn(&Child) -> &String, held: Option<&Child>| {
                text(child, names)
                    .map(str::to_owned)
                    .or_else(|| held.map(|held| before(held).clone()))
                    .unwrap_or_default()
            };
            let mut next = Child {
                id: id.to_owned(),
                description: own(&["description"], |c| &c.description, before),
                kind: own(&["type"], |c| &c.kind, before),
                status: own(&["status"], |c| &c.status, before),
                model: own(&["model"], |c| &c.model, before),
                started: time(child, &["startedAt"]).or_else(|| before.and_then(|c| c.started)),
                completed: time(child, &["completedAt"])
                    .or_else(|| before.and_then(|c| c.completed)),
            };
            // An older run, or an older account of the same finish, says
            // nothing new.
            if let Some(before) = before {
                let older = matches!((before.started, next.started), (Some(a), Some(b)) if b < a)
                    || before.started == next.started
                        && provider_terminal(&next.status)
                        && matches!((before.completed, next.completed), (Some(a), Some(b)) if b < a);
                if older {
                    next = before.clone();
                }
            }
            if provider_active(&next.status) {
                next.completed = None;
            }
            children.push(next);
        }
        self.children = children;
    }

    /// What it reports running, as native's `observed_model` reads it.
    pub fn observed_model(&self) -> &str {
        if self.observed.is_empty() {
            &self.usage_model
        } else {
            &self.observed
        }
    }

    pub fn capped(&self) -> bool {
        self.children.len() == MAX_PROVIDER_CHILDREN
    }

    pub fn project(&self) -> &str {
        if self.project_cwd.is_empty() {
            &self.cwd
        } else {
            &self.project_cwd
        }
    }

    /// A linked machine's assistant: read here, never controlled.
    pub fn read_only(&self) -> bool {
        self.lookout && self.host.is_some()
    }
}

impl Child {
    pub fn settled(&self) -> bool {
        provider_terminal(&self.status)
    }
}

impl sidebar::Row for Session {
    fn id(&self) -> &str {
        &self.key
    }
    fn parent(&self) -> &str {
        &self.parent
    }
    fn provider(&self) -> Provider {
        self.provider.clone()
    }
    fn continues_from(&self) -> &str {
        &self.continues_from
    }
    fn life(&self) -> Life<'_> {
        Life {
            mode: self.mode.as_ref(),
            ended: self.ended,
            starting: self.starting,
            approval: self.approval,
            question: self.question,
            site: self.site,
        }
    }
    fn work(&self) -> Work {
        Work {
            agents: self
                .children
                .iter()
                .any(|child| provider_running(&child.status))
                || self.agent_tasks,
            tasks: self.background > 0,
            listed_tasks: self.running_tasks,
            subagents_ended: self.children.iter().all(Child::settled),
        }
    }
    fn tool_calls(&self) -> Option<u64> {
        self.tool_calls
    }
    fn created(&self) -> Option<i64> {
        self.created
    }
    fn last_activity(&self) -> Option<i64> {
        self.last_activity
    }
    fn completed(&self) -> Option<i64> {
        self.completed
    }
    fn surfaced(&self) -> Option<i64> {
        self.surfaced
    }
    fn last_turn(&self) -> Option<&TurnEnd> {
        self.last_turn.as_ref()
    }
}
