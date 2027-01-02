//! Session rows: the hub's `sessions.snapshot` / `sessions.snapshots` row (and the
//! engine fields it relays) parsed into the [`Session`] read model.
//!
//! The row is loose JSON with camelCase and snake_case aliases, partial
//! reconciliations and whole daemon rows; this module is where those shapes
//! are known. [`Session`] itself (in `sessions::session`) only answers
//! questions about the state it holds.
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::decode::{lenient, non_empty, present};
use crate::kernel::{
    JobId, PendingRequestId, ProjectPath, Provider, SessionId, SessionMode, SessionStatus,
    Transport,
};
use crate::launch::model_catalog::learn_alias_version;
use crate::sessions::approval::{AlwaysOption, Approval, MAX_ALWAYS_OPTIONS};
use crate::sessions::child_agents::Subagent;
use crate::sessions::inventory::{Skill, WorkflowRun};
use crate::sessions::question_card::{Question, QuestionOption, QuestionSet};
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

/// A `sessions.snapshots` row with the lists it left out as empty: that read
/// says all there is of a session, unlike an event's patch, and the engine
/// omits a list with nothing in it. Without this, a row merged into a session
/// kept across the read would leave it the children it had before.
pub fn whole_row(mut row: Value) -> Value {
    if let Some(fields) = row.as_object_mut() {
        for list in ["subagents", "workflows", "workflowAgents"] {
            fields.entry(list).or_insert_with(|| Value::Array(vec![]));
        }
    }
    row
}

/// The rows of a `sessions.snapshots` reply this hub owns, up to `limit`
/// (a row a peer relayed names its `hub`); `None` unless an array.
pub fn roster_rows(reply: Value, limit: usize) -> Option<Vec<Value>> {
    let Value::Array(rows) = reply else {
        return None;
    };
    Some(
        rows.into_iter()
            .take(limit)
            .filter(|row| !relayed(row))
            .collect(),
    )
}

/// Whether a row or event names another hub (`hub`): a federated session
/// this client never treats as its own.
pub fn relayed(row: &Value) -> bool {
    #[derive(Default, Deserialize)]
    struct Owner {
        #[serde(default, deserialize_with = "lenient")]
        hub: Option<String>,
    }
    non_empty(super::decode::object::<Owner>(row).hub).is_some()
}

/// The session a reply or event names (`{sessionId}`: a spawn, a fork, a
/// started shell, a PTY exit), when it names a non-empty one.
pub fn named_session(value: &Value) -> Option<SessionId> {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Named {
        #[serde(default, deserialize_with = "lenient")]
        session_id: Option<SessionId>,
    }
    non_empty(super::decode::object::<Named>(value).session_id)
}

/// A pending question card as the row holds it: a bare array of
/// questions, or `{questions: [...]}`; anything else is a card with no
/// questions it can show.
pub fn question_set(card: &Value) -> QuestionSet {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WireQuestion {
        #[serde(default, deserialize_with = "lenient")]
        header: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        question: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        options: Option<Vec<Value>>,
        #[serde(default, deserialize_with = "super::decode::exactly_true")]
        multi_select: bool,
        #[serde(
            rename = "multi_select",
            default,
            deserialize_with = "super::decode::exactly_true"
        )]
        multi_select_alias: bool,
        #[serde(default, deserialize_with = "super::decode::exactly_true")]
        secret: bool,
    }
    #[derive(Default, Deserialize)]
    struct WireOption {
        #[serde(default, deserialize_with = "lenient")]
        label: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        description: Option<String>,
    }
    #[derive(Default, Deserialize)]
    struct Wrapped {
        #[serde(default, deserialize_with = "lenient")]
        questions: Option<Vec<Value>>,
    }
    let wrapped;
    let rows = match card {
        Value::Array(rows) => rows.as_slice(),
        _ => {
            wrapped = super::decode::object::<Wrapped>(card).questions;
            wrapped.as_deref().unwrap_or_default()
        }
    };
    let questions = rows
        .iter()
        .map(|row| {
            let wire: WireQuestion = super::decode::object(row);
            Question {
                header: wire.header,
                question: wire.question,
                options: wire
                    .options
                    .unwrap_or_default()
                    .into_iter()
                    .map(|option| match option {
                        Value::String(label) => QuestionOption {
                            label: Some(label),
                            description: None,
                        },
                        option => {
                            let WireOption { label, description } = super::decode::object(&option);
                            QuestionOption { label, description }
                        }
                    })
                    .collect(),
                multi_select: wire.multi_select,
                multi_select_alias: wire.multi_select_alias,
                secret: wire.secret,
            }
        })
        .collect();
    let revision = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        card.to_string().hash(&mut hasher);
        hasher.finish()
    };
    QuestionSet {
        questions,
        revision,
    }
}

/// A pending Approval (`pendingApproval`, or a `pending` document of kind
/// `approval`) as the session holds it.
pub fn approval(document: &Value) -> Approval {
    let plan = document
        .get("toolName")
        .and_then(Value::as_str)
        .filter(|tool| *tool == "ExitPlanMode")
        .and(document.pointer("/toolInput/plan"))
        .and_then(Value::as_str)
        .filter(|plan| !plan.trim().is_empty())
        .map(str::to_owned);
    let label = document
        .get("toolName")
        .or_else(|| document.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("Tool")
        .to_owned();
    let summary = document
        .pointer("/toolInput/command")
        .or_else(|| document.pointer("/toolInput/file_path"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let details = serde_json::to_string_pretty(
        document
            .get("toolInput")
            .or_else(|| document.get("raw"))
            .unwrap_or(document),
    )
    .unwrap_or_default();
    let same = match document["toolInput"].as_object() {
        Some(input) if label != "ExitPlanMode" => {
            // Its own words about the command do not make it another.
            let mut input = input.clone();
            input.remove("description");
            (!input.is_empty()).then(|| format!("{label} {}", Value::Object(input)))
        }
        _ => None,
    }
    .unwrap_or_default();
    Approval {
        plan,
        same,
        label,
        summary,
        details,
        always: always_options(document),
        request_id: document
            .get("requestId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        revision: revision(document),
    }
}

/// The Approval's session-scoped grants, in the hub's order. Options
/// without an id or a label are dropped: a button must say exactly what it
/// allows.
fn always_options(document: &Value) -> Vec<AlwaysOption> {
    document["alwaysOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| {
            let id = option["id"].as_str().filter(|id| !id.is_empty())?;
            let label = option["label"]
                .as_str()
                .map(str::trim)
                .filter(|l| !l.is_empty())?;
            (option["scope"].as_str().unwrap_or("session") == "session").then(|| AlwaysOption {
                id: crate::conversation::presentation::head(id, 256),
                label: crate::conversation::presentation::head(label, 240),
                kind: crate::conversation::presentation::head(
                    option["kind"].as_str().unwrap_or(""),
                    64,
                ),
            })
        })
        .take(MAX_ALWAYS_OPTIONS)
        .collect()
}

/// A hash of the whole document: any change to it is a new revision.
fn revision(document: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    document.to_string().hash(&mut hasher);
    hasher.finish()
}

/// The skill inventory (`statusLine.capabilities.inventory.skills`),
/// bounded as the session keeps it.
fn skills(items: &Value) -> Vec<Skill> {
    #[derive(Default, Deserialize)]
    struct Row {
        #[serde(default, deserialize_with = "lenient")]
        name: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        description: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        origin: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        path: Option<String>,
    }
    rows::<Row>(items, SKILL_FIELDS)
        .map(|row| Skill {
            name: row.name,
            description: row.description,
            origin: row.origin,
            path: row.path,
        })
        .collect()
}

const SKILL_FIELDS: &[&str] = &["name", "description", "origin", "path"];
const WORKFLOW_FIELDS: &[&str] = &["runId", "toolUseId", "name", "description", "status"];

/// A `workflows` array, bounded as the session keeps it.
pub fn workflows(items: &Value) -> Vec<WorkflowRun> {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(default, deserialize_with = "lenient")]
        run_id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        tool_use_id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        name: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        description: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        status: Option<String>,
    }
    rows::<Row>(items, WORKFLOW_FIELDS)
        .map(|row| WorkflowRun {
            run_id: row.run_id,
            tool_use_id: row.tool_use_id,
            name: row.name,
            description: row.description,
            status: row.status,
        })
        .collect()
}

/// The `workflows` array a session's runs fold back from (a fleet overlay).
pub fn workflow_rows(runs: &[WorkflowRun]) -> Value {
    Value::Array(
        runs.iter()
            .map(|run| {
                let mut row = serde_json::Map::new();
                for (key, value) in [
                    ("runId", &run.run_id),
                    ("toolUseId", &run.tool_use_id),
                    ("name", &run.name),
                    ("description", &run.description),
                    ("status", &run.status),
                ] {
                    if let Some(value) = value {
                        row.insert(key.into(), Value::String(value.clone()));
                    }
                }
                Value::Object(row)
            })
            .collect(),
    )
}

/// The bounded projection of an inventory array, each row read as `T`.
fn rows<'a, T: Default + serde::de::DeserializeOwned + 'a>(
    items: &Value,
    fields: &[&str],
) -> impl Iterator<Item = T> + 'a {
    let Value::Array(rows) = bounded_inventory(items, fields) else {
        unreachable!("bounded_inventory builds an array")
    };
    rows.into_iter().map(|row| super::decode::object::<T>(&row))
}

/// What the hub answered a live control (`sessions.send`, `.stop`, a
/// decision...): whether it was queued, the uuid stamped on a delivered
/// send, an interrupt's report and the `{ok, error}` refusal.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ActionReply {
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    queued: bool,
    #[serde(default, deserialize_with = "lenient")]
    disposition: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub interrupt_error: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub message_uuid: Option<String>,
    /// The images reached the agent only as file paths.
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    pub images_as_markers: bool,
    /// The message resumed the stopped session it went to.
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    pub resumed: bool,
    /// It went to `session_id`, not the session written to.
    #[serde(default, deserialize_with = "super::decode::exactly_true")]
    redirected: bool,
    #[serde(default, deserialize_with = "lenient")]
    session_id: Option<String>,
}

impl ActionReply {
    pub fn parse(reply: &Value) -> Self {
        super::decode::object(reply)
    }

    /// The session a routed message went to instead of the one written to.
    pub fn went_to(&self) -> Option<&str> {
        self.session_id.as_deref().filter(|_| self.redirected)
    }

    /// The hub held it for later (`queued: true` or `disposition: "queued"`).
    pub fn queued(&self) -> bool {
        self.queued || self.disposition.as_deref() == Some("queued")
    }

    /// The session is not running: the change waits for its next start.
    pub fn next_start(&self) -> bool {
        self.disposition.as_deref() == Some(workspacer_kernel::MODEL_NEXT_START)
    }
}

/// Whose log a `sessions.taskOutput` read returned (`task_id`, and the
/// `session_id` newer daemons add).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct TaskLogOwner {
    #[serde(default, deserialize_with = "lenient")]
    task_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    session_id: Option<String>,
}

impl TaskLogOwner {
    pub fn parse(reply: &Value) -> Self {
        super::decode::object(reply)
    }

    /// The log is `task`'s, under `session` (or a daemon that does not say).
    pub fn is(&self, session: &str, task: &str) -> bool {
        self.task_id.as_deref() == Some(task)
            && self.session_id.as_deref().is_none_or(|id| id == session)
    }
}

/// The part of a session row a fleet read already in flight could roll back,
/// and what a launch receipt says about a session the hub has not listed
/// yet: a typed, bounded projection (`ControllerLoop::fleet_overlay` and
/// `created_row`), never a whole snapshot with its transcript. It folds into
/// a [`Session`] as the row it projects ([`SessionPatch::row`]).
///
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPatch {
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_id: Option<SessionId>,
    /// The engine's spelling of `sessionId`.
    #[serde(
        rename = "session_id",
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub engine_session_id: Option<SessionId>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub label: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub custom_name: Option<String>,
    /// The project path the session runs in.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub cwd: Option<ProjectPath>,
    /// The project a worktree session is about.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub project_cwd: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub mode: Option<SessionMode>,
    /// The hub's overlay of `mode`.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub ambient_state: Option<SessionMode>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub starting: Option<bool>,
    /// The hub's session status (`active`, `ended`, ...).
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub status: Option<SessionStatus>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub transport: Option<Transport>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<Provider>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_session_id: Option<SessionId>,
    /// The engine's spelling of `parentSessionId`.
    #[serde(
        rename = "parent_session_id",
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub engine_parent_session_id: Option<SessionId>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<String>,
    // Nested documents [`Session::merge`] reads itself, kept as sent:
    // `Some(Value::Null)` is an explicit clear.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub requested_selection: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub settings: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_approval: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_questions: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub continued_on: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub moved_from: Option<Value>,
    /// Completed tool calls as the session last counted them (`Some(None)`:
    /// none reported). Set from the folded [`Session`], never read off a row.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Option<u64>>,
    /// The session's bounded subagent and workflow inventories, as folded.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Value>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<Value>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub workflow_agents: Option<Value>,
    /// Whether its latest life was refused a resume, as folded: a roster
    /// read may still say so of the life before.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub resume_refused: Option<bool>,
    /// Why its latest life's start failed, as folded (empty: it did not),
    /// for the same reason.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub start_failed: Option<String>,
}

impl SessionPatch {
    /// The projection of a snapshot event's row (whatever else it carries).
    pub fn project(row: &Value) -> Self {
        super::decode::object(row)
    }

    /// The session this patch is about (`sessionId`, else `session_id`).
    pub fn id(&self) -> Option<&SessionId> {
        self.session_id
            .as_ref()
            .or(self.engine_session_id.as_ref())
            .filter(|id| !id.is_empty())
    }

    /// Whether the row this was projected from counted tool calls.
    pub fn counts_tool_calls(row: &Value) -> bool {
        ["toolCalls", "totalToolCalls", "tool_calls"]
            .iter()
            .any(|key| row.get(*key).is_some())
    }

    /// Whether the row carried `key` (`subagents`, `workflows`, `workflowAgents`).
    pub fn carries(row: &Value, key: &str) -> bool {
        row.get(key).is_some()
    }

    /// Lay `newer` over this patch: every field it carries replaces this
    /// one's, every field it omits stays.
    pub fn absorb(&mut self, newer: SessionPatch) {
        macro_rules! over {
            ($($field:ident),*) => {
                $(if newer.$field.is_some() {
                    self.$field = newer.$field;
                })*
            };
        }
        over!(
            session_id,
            engine_session_id,
            label,
            custom_name,
            cwd,
            project_cwd,
            mode,
            ambient_state,
            starting,
            status,
            transport,
            provider,
            parent_session_id,
            engine_parent_session_id,
            model,
            requested_selection,
            settings,
            pending,
            pending_approval,
            pending_questions,
            continued_on,
            moved_from,
            tool_calls,
            subagents,
            workflows,
            workflow_agents,
            resume_refused,
            start_failed
        );
    }

    /// The hub took a resume of a session whose held row still says it
    /// ended: it reads Starting until the hub's next row. This client's own
    /// guess, never the hub's word that the session is up
    /// ([`Session::reported_up`]).
    pub fn resume_taken(session: SessionId) -> Self {
        Self {
            session_id: Some(session),
            mode: Some(SessionMode::Unknown),
            starting: Some(true),
            ..Default::default()
        }
    }

    /// The session row this patch projects, as [`Session::merge`] folds it.
    pub fn row(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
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
        self.cost.merge(value);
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
        ] {
            if let Some(s) = text(names) {
                *target = s.to_owned();
            }
        }
        if let Some(cwd) = text(&["cwd"]) {
            self.cwd = cwd.into();
        }
        if let Some(project) = text(&["projectCwd"]) {
            self.project_cwd = project.to_owned();
        }
        if let Some(profile) = value.pointer("/settings/profileId").and_then(Value::as_str) {
            if self.profile_id != profile {
                let read = std::mem::take(&mut self.limits);
                // First told its account, it has not left one.
                self.left_limits = (!self.profile_id.is_empty()).then_some(read);
            }
            self.profile_id = profile.to_owned();
        }
        if let Some(id) = text(&["sessionId", "session_id"]) {
            self.id = id.into();
        }
        if let Some(parent) = text(&["parentSessionId", "parent_session_id"]) {
            self.parent_session_id = parent.into();
        }
        if let Some(source) = text(&["continuesFrom"]) {
            self.continues_from = source.into();
        }
        for (mark, key) in [
            (&mut self.continued_on, "continuedOn"),
            (&mut self.moved_from, "movedFrom"),
        ] {
            if let Some(value) = value.get(key) {
                *mark = crate::topology::session_move::Mark::parse(value);
            }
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
        if let Some(items) = value.pointer("/statusLine/capabilities/inventory/skills") {
            replace_shared(&mut self.skills, skills(items));
        }
        if let Some(items) = value.get("subagents") {
            let previous = inventory_row(&self.subagents);
            // Keep unfinished children before filling remaining slots with
            // recent finishes. Appending a completed sibling must never evict
            // an older child that is still running or waiting for approval.
            let selected = prioritized_children(items, &previous);
            let mut projected = bounded_inventory(&selected, SUBAGENT_FIELDS);
            // A supplied array owns membership; sparse entries preserve their
            // previously reported measurements without keeping removed agents.
            if let Some(rows) = projected.as_array_mut() {
                for row in rows {
                    if let Some(previous) = previous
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
            let subagents = typed_subagents(projected);
            if *self.subagents != subagents {
                self.subagents = Arc::new(subagents);
            }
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
        if let Some(items) = value.get("workflowAgents") {
            replace_shared(&mut self.workflow_agents, workflow_agents(items));
        }
        if let Some(items) = value.get("workflows") {
            replace_shared(&mut self.workflows, workflows(items));
        }
        // The hub's lifecycle stamp, kept beside the mode: a row is stopped
        // when its mode is `stopped` or its status is `ended`. A later row
        // that names a mode without a status is newer than an `ended` stamp
        // (the engine is running the session again), so the stamp goes.
        if let Some(status) = value.get("status").and_then(Value::as_str) {
            self.session_status = Some(SessionStatus::from(status));
        } else if text(&["mode", "ambientState"]).is_some_and(|m| !m.is_empty())
            && self
                .session_status
                .as_ref()
                .is_some_and(SessionStatus::is_ended)
        {
            self.session_status = None;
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
        // Like the manager mark: a row without it keeps what was said.
        if let Some(lookout) = value
            .get("lookout")
            .or_else(|| value.pointer("/metadata/lookout"))
            .and_then(Value::as_bool)
        {
            self.lookout = lookout;
        }
        if let Some(status) = ["statusLine", "status_line"]
            .iter()
            .find_map(|name| value.get(*name))
            .filter(|status| status.is_object())
        {
            let mut limits = self.limits.clone();
            limits.merge(status);
            if self.left_limits.as_ref() != Some(&limits) {
                self.left_limits = None;
                self.limits = limits;
            }
        }
        if let Some(asks) = value.pointer("/settings/toolsAsk") {
            self.tools_ask = asks == true;
        }
        // Which configured ACP agent ran it; a row without them keeps what
        // the last one said.
        for (pointer, slot) in [
            ("/settings/acpAgent", &mut self.acp_agent),
            ("/settings/acpAgentName", &mut self.acp_agent_name),
        ] {
            if let Some(value) = value.pointer(pointer).and_then(Value::as_str) {
                *slot = crate::conversation::presentation::head(value.trim(), 80);
            }
        }
        if let Some(mode) = ["/livePermissionMode", "/settings/permissionMode"]
            .iter()
            .find_map(|path| value.pointer(path).and_then(Value::as_str))
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
        {
            self.permission_mode = crate::conversation::presentation::head(mode, 32);
        }
        if let Some(v) = value.get("pendingApproval") {
            self.approval = (!v.is_null()).then(|| approval(v));
        }
        if let Some(v) = value.get("pendingQuestions") {
            self.questions = (!v.is_null()).then(|| question_set(v));
        }
        if let Some(pending) = value.get("pending") {
            if value.get("pendingApproval").is_none() {
                self.approval = (pending["kind"] == "approval").then(|| approval(pending));
            }
            if value.get("pendingQuestions").is_none() {
                self.questions =
                    (pending["kind"] == "question").then(|| question_set(&pending["questions"]));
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
                .or_else(|| self.approval.as_ref().and_then(|a| a.request_id.as_deref()))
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
        // Omitted while not resting, so only a whole row clears it.
        match field(&["resting_until", "restingUntil"]) {
            Some(at) => self.resting_until = at.as_i64().filter(|ms| *ms > 0),
            None if full => self.resting_until = None,
            None => {}
        }
        match field(&["previous_turn_ended_at", "previousTurnEndedAt"]) {
            Some(at) => self.previous_turn_ended_at = at.as_i64().filter(|ms| *ms > 0),
            None if full => self.previous_turn_ended_at = None,
            None => {}
        }
        for (target, names) in [
            (&mut self.surfaced_at, ["surfaced_at", "surfacedAt"]),
            (&mut self.quiet_since, ["quiet_since", "quietSince"]),
            (
                &mut self.interrupt_unanswered,
                ["interrupt_unanswered", "interruptUnanswered"],
            ),
        ] {
            match field(&names) {
                Some(at) => *target = at.as_i64().filter(|ms| *ms > 0),
                None if full => *target = None,
                None => {}
            }
        }
        match field(&["browserAsk"]) {
            Some(ask) => {
                self.site_ask =
                    ask["site"]
                        .as_str()
                        .map(|site| crate::sessions::session::HeldSite {
                            id: ask["id"].as_str().unwrap_or("").to_owned(),
                            site: site.to_owned(),
                        });
            }
            None if full => self.site_ask = None,
            None => {}
        }
        match field(&["last_turn", "lastTurn"]) {
            Some(turn) => self.last_turn = crate::kernel::turn::TurnEnd::read(turn),
            None if full => self.last_turn = None,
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
        match field(&["references"]) {
            Some(list) => {
                self.references =
                    crate::sessions::session_references::SessionReference::parse_list(list)
            }
            None if full => self.references.clear(),
            None => {}
        }
        match field(&["collaborationMode", "collaboration_mode"]) {
            Some(mode) => self.collaboration_mode = Some(text(mode, 32)).filter(|m| !m.is_empty()),
            None if full => self.collaboration_mode = None,
            None => {}
        }
    }
}

/// The fields a subagent inventory row keeps.
const SUBAGENT_FIELDS: &[&str] = &[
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
    "workflowRun",
    "workflowPhase",
];
/// The engine lists no more of them.
const MAX_WORKFLOW_AGENTS: usize = 128;

/// A subagent inventory as the rows it was read from (bounded), for folding
/// the next report over it or carrying it in a [`SessionPatch`].
pub fn inventory_row(subagents: &[Subagent]) -> Value {
    Value::Array(
        subagents
            .iter()
            .map(|sub| Value::Object(sub.row.clone()))
            .collect(),
    )
}

/// A raw `subagents` array read as the session holds it (bounded, without
/// a previous inventory to fold over): fixtures and tests.
pub fn subagent_inventory(items: &Value) -> Arc<Vec<Subagent>> {
    Arc::new(typed_subagents(bounded_inventory(items, SUBAGENT_FIELDS)))
}

/// A raw `workflowAgents` array, in the order they began.
fn workflow_agents(items: &Value) -> Vec<Subagent> {
    let rows = inventory_from(items, 0, MAX_WORKFLOW_AGENTS, SUBAGENT_FIELDS);
    let mut agents = typed_subagents(rows);
    agents.sort_by_key(|agent| (agent.telemetry.started_at_ms, agent.id.clone()));
    agents
}

/// Bounded inventory rows read into [`Subagent`]s.
fn typed_subagents(projected: Value) -> Vec<Subagent> {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Fields {
        #[serde(default, deserialize_with = "lenient")]
        id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        tool_use_id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        description: Option<String>,
        #[serde(rename = "type", default, deserialize_with = "lenient")]
        agent_type: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        status: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        model: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        workflow_run: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        workflow_phase: Option<String>,
    }
    let Value::Array(rows) = projected else {
        return Vec::new();
    };
    rows.into_iter()
        .map(|row| {
            let fields: Fields = super::decode::object(&row);
            let mut telemetry = crate::sessions::child_agents::Telemetry::default();
            telemetry.merge(&row);
            Subagent {
                id: fields.id,
                tool_use_id: fields.tool_use_id,
                description: fields.description,
                agent_type: fields.agent_type,
                status: fields.status,
                model: fields.model,
                workflow_run: fields.workflow_run,
                workflow_phase: fields.workflow_phase,
                telemetry,
                row: match row {
                    Value::Object(row) => row,
                    _ => serde_json::Map::new(),
                },
            }
        })
        .collect()
}

fn prioritized_children(value: &Value, previous: &Value) -> Value {
    use crate::sessions::child_agents::provider_terminal;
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
    let reported: Vec<_> = rows
        .iter()
        .map(|row| crate::kernel::sidebar::Reported {
            status: status(row, previous).unwrap_or(""),
            was_live: previous.as_array().into_iter().flatten().any(|old| {
                old["id"] == row["id"]
                    && row["id"].is_string()
                    && !provider_terminal(old["status"].as_str().unwrap_or(""))
            }),
        })
        .collect();
    let keep = crate::kernel::sidebar::kept_subagents(&reported);
    Value::Array(keep.into_iter().map(|ix| rows[ix].clone()).collect())
}

/// Swap in `value` only when it differs, so an unchanged inventory keeps
/// sharing the allocation every published session list points at.
fn replace_shared<T: PartialEq>(field: &mut Arc<T>, value: T) {
    if **field != value {
        *field = Arc::new(value);
    }
}

fn bounded_inventory(value: &Value, fields: &[&str]) -> Value {
    inventory_from(value, 0, 32, fields)
}

fn inventory_from(value: &Value, skip: usize, most: usize, fields: &[&str]) -> Value {
    Value::Array(
        value
            .as_array()
            .into_iter()
            .flatten()
            .skip(skip)
            .take(most)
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
            .filter_map(|row| {
                // One of a linked machine is keyed as its live row is.
                let linked = row["hub"].as_str().filter(|host| !host.is_empty());
                let linked = match linked {
                    None => None,
                    Some(host) => {
                        let mut row = row.clone();
                        row.as_object_mut()?.remove("hub");
                        Some(crate::topology::federation::qualify_row(host, row)?)
                    }
                };
                let row = linked.as_ref().unwrap_or(row);
                let mut session = Session::default();
                merge_session_row(&mut session, row);
                Some(crate::sessions::history::HistoryRow {
                    session,
                    updated_at: row["updatedAt"].as_i64().unwrap_or(0),
                    hidden: row["hidden"] == true,
                })
            })
            .collect();
        let reach = workspacer_kernel::linked::Reach::of(reply);
        Some(Self {
            paged: reply["history"] == true,
            query: reply["query"].as_str().unwrap_or("").to_owned(),
            linked: reach.asked(),
            missing: reach.missing("listed"),
            next: reply["next"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            rows,
        })
    }
}

/// `sessions.outside`'s page (see
/// [`crate::sessions::outside::outside_page`]).
impl crate::requests::Reply for crate::sessions::outside::OutsideList {
    fn parse(reply: &Value) -> Option<Self> {
        let page = &reply["page"];
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_owned();
        let rows = page["conversations"]
            .as_array()?
            .iter()
            .map(|row| crate::sessions::outside::OutsideRow {
                provider: text(row, "provider").as_str().into(),
                id: text(row, "id"),
                cwd: text(row, "cwd"),
                title: text(row, "title"),
                updated_at: row["updatedAt"].as_i64().unwrap_or(0),
                folder_exists: row["folderExists"] != false,
                account: row["account"].as_str().map(str::to_owned),
            })
            .filter(|row| !row.id.is_empty())
            .collect();
        Some(Self {
            query: text(reply, "query"),
            next: page["next"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            truncated: page["truncated"] == true,
            rows,
        })
    }
}

/// `sessions.servers`; a row without a port is left out.
impl crate::requests::Reply for crate::sessions::servers::Servers {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = reply["servers"].as_array()?.iter().filter_map(|row| {
            let text = |value: &Value| value.as_str().map(str::to_owned);
            Some(crate::sessions::servers::Server {
                port: u16::try_from(row["port"].as_u64()?).ok()?,
                host: text(&row["host"]).unwrap_or_else(|| "localhost".into()),
                exposed: row["exposed"] == true,
                pid: { row["pid"].as_u64() }.and_then(|pid| pid.try_into().ok())?,
                program: text(&row["program"]).unwrap_or_default(),
                folder: text(&row["folder"]).unwrap_or_default(),
                session: row["sessionId"].as_str().map(Into::into),
                terminal: text(&row["terminalId"]),
                command: text(&row["command"]["name"]),
                sessions: { row["sessions"].as_array().into_iter().flatten() }
                    .filter_map(|id| Some(id.as_str()?.into()))
                    .collect(),
            })
        });
        Some(Self {
            rows: rows.collect(),
        })
    }
}

/// `sessions.chatImport` and `sessions.importChats`.
impl crate::requests::Reply for crate::sessions::chat_import::ChatImport {
    fn parse(reply: &Value) -> Option<Self> {
        let count = |key: &str| reply[key].as_u64().unwrap_or(0);
        let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
        // Nothing more is saved while the engine cannot save at all.
        let stuck = !text(&reply["problem"]).is_empty();
        Some(Self {
            going: !stuck && (reply["running"] == true || count("waiting") > 0),
            summary: text(reply.get("summary")?),
            failed: { reply["failed"].as_array().into_iter().flatten() }
                .map(|row| crate::sessions::chat_import::Failed {
                    title: text(&row["title"]),
                    why: text(&row["why"]),
                })
                .collect(),
            gone: count("gone") > 0,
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

/// `sessions.checkpoints`.
impl crate::requests::Reply for crate::sessions::checkpoints::CheckpointList {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `sessions.turnDiff`.
impl crate::requests::Reply for crate::sessions::checkpoints::TurnDiff {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `sessions.changedFiles`.
impl crate::requests::Reply for crate::conversation::changed::ChangedFiles {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `sessions.restoreCheckpoint` (a preview, a restore or an Undo).
impl crate::requests::Reply for crate::sessions::checkpoints::RestorePlan {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `sessions.rewindFiles` (a preview or a real rewind).
impl crate::requests::Reply for crate::sessions::session_controls::Rewind {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Self::parse(reply))
    }
}

#[cfg(test)]
mod tests {
    /// The hub marks the Lookout's own Session; a row without the mark keeps
    /// what an earlier row said, and anything but a bool is no mark.
    #[test]
    fn the_lookout_mark_is_read_off_the_row() {
        let mut session = Session::default();
        session.merge(&serde_json::json!({"sessionId": "look", "lookout": true}));
        assert!(session.lookout);
        session.merge(&serde_json::json!({"sessionId": "look", "mode": "input"}));
        assert!(session.lookout);
        session.merge(&serde_json::json!({"lookout": "yes"}));
        assert!(session.lookout);
        session.merge(&serde_json::json!({"lookout": false}));
        assert!(!session.lookout);
        session.merge(&serde_json::json!({"metadata": {"lookout": true}}));
        assert!(session.lookout);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn always_options_keep_the_hub_words_and_need_an_id() {
        let document = json!({"alwaysOptions":[
            {"id":"r1:0","label":"Always allow Bash(npm test:*) this session","scope":"session","kind":"addRules"},
            {"id":"","label":"No id"},
            {"id":"r1:2","label":"  "},
            {"id":"r1:3","label":"Forever","scope":"always"},
            {"id":"r1:1","label":"Allow all edits this session","scope":"session","kind":"setMode"}
        ]});
        let options = approval(&document).always;
        assert_eq!(
            options
                .iter()
                .map(|o| (o.id.as_str(), o.label.as_str()))
                .collect::<Vec<_>>(),
            [
                ("r1:0", "Always allow Bash(npm test:*) this session"),
                ("r1:1", "Allow all edits this session")
            ]
        );
        assert!(approval(&json!({"toolName":"Bash"})).always.is_empty());
    }

    /// An Approval reads what its card shows; any change to the document
    /// is a new revision, even one its card does not show.
    #[test]
    fn approvals_decode_what_their_card_shows() {
        let bash = approval(&json!({"toolName":"Bash","requestId":"r-1",
            "toolInput":{"command":"cargo test\necho done"}}));
        assert_eq!(bash.label, "Bash");
        assert_eq!(bash.summary, "cargo test");
        assert_eq!(bash.request_id.as_deref(), Some("r-1"));
        assert!(bash.plan.is_none());
        assert!(bash.details.contains("\"command\""));
        let plan = approval(&json!({"toolName":"ExitPlanMode","toolInput":{"plan":"## Plan"}}));
        assert_eq!(plan.plan.as_deref(), Some("## Plan"));
        let raw = approval(&json!({"tool":"Read","raw":{"x":1}}));
        assert_eq!(raw.label, "Read");
        assert_eq!(raw.details, "{\n  \"x\": 1\n}");
        assert_eq!(approval(&json!({})).label, "Tool");
        let again = approval(&json!({"toolName":"Bash","requestId":"r-1",
            "toolInput":{"command":"cargo test\necho done"},"at":2}));
        assert_eq!(
            (again.label.as_str(), again.summary.as_str()),
            ("Bash", "cargo test")
        );
        assert_ne!(again, bash);
    }

    /// Skill and workflow inventories keep text fields, bounded; anything
    /// else reads as absent, and a run folds back into the row it came from.
    #[test]
    fn inventories_decode_text_fields_and_fold_back() {
        let mut session = Session::default();
        session.merge(
            &json!({"statusLine":{"capabilities":{"inventory":{"skills":[
                {"name":"review","description":"Review a diff","origin":"user","extra":"x"},
                {"name":7}
            ]}}}, "workflows":[
                {"runId":"w-1","toolUseId":"t-1","name":"Ship","status":"running","n":1},
                {"runId":2,"name":null}
            ]}),
        );
        assert_eq!(session.skills.len(), 2);
        assert_eq!(session.skills[0].name.as_deref(), Some("review"));
        assert_eq!(session.skills[0].origin.as_deref(), Some("user"));
        assert_eq!(session.skills[1].name, None);
        assert_eq!(session.workflows[0].run_id.as_deref(), Some("w-1"));
        assert_eq!(session.workflows[0].status.as_deref(), Some("running"));
        assert_eq!(session.workflows[1], WorkflowRun::default());
        let rows = workflow_rows(&session.workflows);
        assert_eq!(
            rows[0],
            json!({"runId":"w-1","toolUseId":"t-1","name":"Ship","status":"running"})
        );
        assert_eq!(workflows(&rows), *session.workflows);
    }

    /// The fields a patch keeps fold into a session exactly as the raw row
    /// they came from would.
    #[test]
    fn a_patch_folds_like_the_row_it_projects() {
        let row = json!({
            "sessionId": "s1", "label": "Fix", "customName": "Fixer", "cwd": "/w",
            "mode": "responding", "ambientState": "working", "starting": false,
            "status": "ended", "transport": "stream", "provider": "codex",
            "parentSessionId": "p1", "model": "gpt", "settings": {"effort": "high"},
            "requestedSelection": {"model": "gpt-5", "contextWindow": 9},
            "pendingApproval": null, "pending": {"kind": "question", "questions": [{"question": "?"}]},
            "transcript": ["dropped"]
        });
        let patch = SessionPatch::project(&row);
        assert_eq!(patch.id().map(SessionId::as_str), Some("s1"));
        assert_eq!(patch.pending_approval, Some(Value::Null));
        assert!(patch.row().get("transcript").is_none());
        let (mut raw, mut typed) = (Session::default(), Session::default());
        raw.merge(&row);
        typed.merge(&patch.row());
        assert_eq!(raw, typed);
    }

    #[test]
    fn a_newer_patch_overrides_only_what_it_carries() {
        let mut held =
            SessionPatch::project(&json!({"sessionId": "s1", "label": "A", "cwd": "/a"}));
        held.absorb(SessionPatch::project(
            &json!({"session_id": "s1", "label": "B", "pendingQuestions": null}),
        ));
        assert_eq!(held.label.as_deref(), Some("B"));
        assert_eq!(held.cwd.as_ref().map(ProjectPath::as_str), Some("/a"));
        assert_eq!(held.pending_questions, Some(Value::Null));
        assert_eq!(
            held.row(),
            json!({"sessionId": "s1", "session_id": "s1", "label": "B", "cwd": "/a", "pendingQuestions": null})
        );
        assert!(
            SessionPatch::project(&json!({"sessionId": ""}))
                .id()
                .is_none()
        );
    }

    #[test]
    fn roster_rows_drop_peer_rows_after_the_cap() {
        let rows = roster_rows(
            json!([{"sessionId": "a"}, {"sessionId": "b", "hub": "peer"}, {"sessionId": "c", "hub": ""}, {"sessionId": "d"}]),
            3,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(roster_rows(json!({}), 3).is_none());
        assert_eq!(
            named_session(&json!({"sessionId": "x"})).unwrap().as_str(),
            "x"
        );
        assert!(named_session(&json!({"sessionId": ""})).is_none());
    }
}
