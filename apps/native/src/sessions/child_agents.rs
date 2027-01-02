//! Bounded child-agent projection. Provider agent IDs and session IDs are distinct.
use crate::{
    conversation::{made::What, transcript::Row},
    kernel::SessionId,
    sessions::session::Session,
    topology::federation as fed,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildKind {
    Workspacer,
    Provider,
}

/// Whose agents a call starts. A bare `spawn_agent` says neither.
pub fn tool_kind(tool: &crate::conversation::presentation::Tool) -> Option<ChildKind> {
    let name = tool.name.to_ascii_lowercase();
    let ours = [
        "mcp__workspacer__",
        "mcp_workspacer_",
        "workspacer:",
        "workspacer_",
        "workspacer-",
    ];
    if ours.iter().any(|server| name.starts_with(server)) && tool.category() == "Subagent" {
        Some(ChildKind::Workspacer)
    } else if matches!(
        name.as_str(),
        "agent" | "task" | "codex_agent" | "functions.spawn_agent" | "invoke_subagent"
    ) {
        Some(ChildKind::Provider)
    } else {
        None
    }
}
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Telemetry {
    pub tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub observed_model: String,
    pub cost_usd: Option<f64>,
    /// `cost_usd` leaves out tokens on a model without a known price.
    pub unpriced: bool,
    pub tool_calls: Option<u64>,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub last_activity_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    pub last_tool_name: String,
    pub last_tool_summary: String,
}
fn text(v: &Value, names: &[&str]) -> String {
    names
        .iter()
        .find_map(|k| v[*k].as_str())
        .map(|s| crate::conversation::presentation::head(s, 512))
        .unwrap_or_default()
}
pub(crate) fn timestamp(v: &Value, names: &[&str]) -> Option<i64> {
    let value = names.iter().find_map(|k| v.get(*k))?;
    value
        .as_i64()
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp_millis())
        })
        .filter(|timestamp| *timestamp != 0)
}
impl Telemetry {
    pub fn merge(&mut self, v: &Value) {
        fn first<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
            names.iter().find_map(|k| v.get(*k))
        }
        macro_rules! numeric {
            ($field:ident, $names:expr) => {
                if let Some(value) = first(v, $names) {
                    self.$field = value.as_u64();
                }
            };
        }
        macro_rules! at {
            ($field:ident, $names:expr) => {
                if first(v, $names).is_some() {
                    self.$field = timestamp(v, $names);
                }
            };
        }
        numeric!(tokens, &["tokens", "tokenCount", "totalTokens"]);
        numeric!(tool_calls, &["toolCalls", "totalToolCalls", "tool_calls"]);
        numeric!(duration_ms, &["durationMs"]);
        at!(started_at_ms, &["startedAt", "started_at", "createdAt"]);
        at!(completed_at_ms, &["completedAt", "completed_at", "endedAt"]);
        at!(
            last_activity_ms,
            &["lastActivity", "updatedAt", "updated_at"]
        );
        let line = v.get("statusLine").or_else(|| v.get("status_line"));
        let usage = v.get("usage");
        let input = line
            .and_then(|line| first(line, &["totalInputTokens", "total_input_tokens"]))
            .or_else(|| usage.and_then(|usage| first(usage, &["inputTokens", "input_tokens"])));
        let output = line
            .and_then(|line| first(line, &["totalOutputTokens", "total_output_tokens"]))
            .or_else(|| usage.and_then(|usage| first(usage, &["outputTokens", "output_tokens"])));
        if let Some(input) = input {
            self.input_tokens = input.as_u64();
        }
        if let Some(output) = output {
            self.output_tokens = output.as_u64();
        }
        if input.is_some() || output.is_some() {
            self.tokens = self
                .input_tokens
                .zip(self.output_tokens)
                .map(|(i, o)| i.saturating_add(o));
        } else if let Some(value) = usage.and_then(|usage| first(usage, &["totalTokens", "tokens"]))
        {
            self.tokens = value.as_u64();
        }
        // Context tokens are current context, never cumulative consumption.
        let unpriced = usage
            .and_then(|usage| usage.get("unpricedTokens"))
            .or_else(|| v.get("unpricedTokens"))
            .and_then(Value::as_u64);
        if usage.is_some() || unpriced.is_some() {
            self.unpriced = unpriced.is_some_and(|tokens| tokens > 0);
        }
        // The full figure guesses a price for those tokens.
        let priced = usage.and_then(|usage| usage.get("pricedCostUSD"));
        let known = [
            first(v, &["costUSD", "totalCostUsd"]),
            usage.and_then(|usage| first(usage, &["costUSD", "cost_usd"])),
            line.and_then(|line| first(line, &["costUSD", "cost_usd"])),
        ];
        let spent = |cost: &&Value| cost.as_f64().is_some_and(|n| n > 0.);
        // Codex sends an empty `usage` beside the status line's real figures.
        let cost = priced
            .filter(|_| self.unpriced)
            .or_else(|| known.into_iter().flatten().find(spent))
            .or_else(|| known.into_iter().flatten().next());
        if let Some(cost) = cost {
            self.cost_usd = cost.as_f64().filter(|n| n.is_finite() && *n >= 0.);
        }
        // Another provider's tokens without a cost have no known price.
        // (Claude's cost comes with its transcript, a moment later.)
        if line.is_some()
            && !matches!(v["provider"].as_str(), None | Some("" | "claude"))
            && self.tokens.is_some_and(|tokens| tokens > 0)
            && !cost.as_ref().is_some_and(spent)
        {
            self.unpriced = true;
        }
        if let Some(model) = usage
            .and_then(|usage| usage.get("model"))
            .or_else(|| v.get("model"))
        {
            self.observed_model = model
                .as_str()
                .map(|s| crate::conversation::presentation::head(s, 512))
                .unwrap_or_default();
        }
        for (target, names) in [
            (
                &mut self.last_tool_name,
                &["lastToolName", "last_tool_name"][..],
            ),
            (
                &mut self.last_tool_summary,
                &["lastToolSummary", "last_tool_summary"][..],
            ),
        ] {
            if first(v, names).is_some() {
                *target = text(v, names);
            }
        }
        // A resumed worker must not retain a duration or completion from its
        // previous run even when the sparse update omits those fields.
        if provider_active(text(v, &["status", "mode", "ambientState"]).as_str()) {
            self.completed_at_ms = None;
            self.duration_ms = None;
        }
    }
}

/// One provider-native subagent as the session row reports it (the
/// session's `subagents` inventory), parsed in `wire::dto::session`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subagent {
    /// The provider's agent id, when it sent one as text.
    pub id: Option<String>,
    /// The spawning tool call (`toolUseId`).
    pub tool_use_id: Option<String>,
    pub description: Option<String>,
    /// The agent type (`type`).
    pub agent_type: Option<String>,
    pub status: Option<String>,
    pub model: Option<String>,
    /// The Claude workflow run it is an agent of, and the phase of that.
    pub workflow_run: Option<String>,
    pub workflow_phase: Option<String>,
    pub telemetry: Telemetry,
    /// The bounded row the hub reported (truncated text, numbers and
    /// nulls), which the next sparse report is folded over.
    pub(crate) row: serde_json::Map<String, Value>,
}

impl Subagent {
    /// The status as text (`""` when unreported).
    pub fn status(&self) -> &str {
        self.status.as_deref().unwrap_or("")
    }

    /// Whether this is `agent` (by its text id).
    pub fn is(&self, agent: &str) -> bool {
        self.id.as_deref() == Some(agent)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChildAgent {
    pub id: String,
    pub session_id: Option<SessionId>,
    pub label: String,
    pub description: String,
    pub agent_type: String,
    pub status: String,
    pub model: String,
    pub telemetry: Telemetry,
}
impl ChildAgent {
    pub fn running(&self) -> bool {
        matches!(
            self.status.as_str(),
            "running" | "responding" | "streaming" | "working" | "thinking" | "background"
        )
    }
    /// Waiting on an approval or an answer.
    pub fn needs_you(&self) -> bool {
        matches!(
            self.status.as_str(),
            "waiting_approval" | "approval" | "waiting_input" | "question"
        )
    }
    pub fn failed(&self) -> bool {
        matches!(self.status.as_str(), "failed" | "error" | "lost")
    }
    pub fn complete(&self) -> bool {
        matches!(
            self.status.as_str(),
            "complete" | "completed" | "done" | "stopped" | "ended"
        )
    }
    /// Finished for good: done, failed, ended, or a Workspacer child session
    /// back at its prompt.
    pub fn settled(&self) -> bool {
        self.complete()
            || self.failed()
            || (self.session_id.is_some() && matches!(self.status.as_str(), "input" | "idle"))
    }
    pub fn duration_ms(&self, now_ms: i64) -> Option<u64> {
        self.telemetry.duration_ms.or_else(|| {
            let start = self.telemetry.started_at_ms?;
            let end = if self.running() {
                Some(now_ms)
            } else {
                self.telemetry.completed_at_ms.or_else(|| {
                    (self.session_id.is_some()
                        && matches!(self.status.as_str(), "stopped" | "ended"))
                    .then_some(self.telemetry.last_activity_ms)
                    .flatten()
                })
            }?;
            u64::try_from(end.checked_sub(start)?).ok()
        })
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChildAgents {
    /// The provider's own, by the call that started them.
    pub by_tool: BTreeMap<String, Vec<ChildAgent>>,
    /// Sessions with a card in the chat, by their id.
    pub carded: BTreeMap<String, ChildAgent>,
    pub unanchored: Vec<ChildAgent>,
    /// The agents of the session's workflow runs, by the run.
    pub by_run: BTreeMap<String, Vec<ChildAgent>>,
    /// The Workflow call that shows them, by the run: the last one in view,
    /// where it was resumed.
    pub run_calls: BTreeMap<String, String>,
}
impl ChildAgents {
    /// The agents that the card of the Workflow call `tool` of `run` shows.
    pub fn of_run(&self, run: &str, tool: &str) -> Option<&Vec<ChildAgent>> {
        let shows = self.run_calls.get(run).is_some_and(|call| call == tool);
        self.by_run.get(run).filter(|_| shows)
    }
    /// The provider's own: each with a chat that opens by its id.
    pub fn of_provider(&self) -> impl Iterator<Item = &ChildAgent> {
        let by_call = self.by_tool.values().chain(self.by_run.values());
        by_call.flatten().chain(&self.unanchored)
    }
}
fn from_session(s: &Session) -> ChildAgent {
    ChildAgent {
        id: format!("session:{}", s.id),
        session_id: Some(s.id.clone()),
        label: crate::conversation::presentation::head(s.title(), 512),
        status: if s.approval.is_some() {
            "waiting_approval".into()
        } else if s.questions.is_some() {
            "waiting_input".into()
        } else if s.stopped() {
            // An `ended` status as well as a `stopped` mode.
            "stopped".into()
        } else {
            s.mode_str().to_owned()
        },
        model: s.telemetry.observed_model.clone(),
        telemetry: s.telemetry.clone(),
        ..Default::default()
    }
}
/// How the roster names the session `id` that `parent` started: a linked
/// machine's chat names its own sessions.
fn own_key(parent: &Session, id: &str) -> SessionId {
    match fed::host_of(parent.id.as_str()) {
        Some(host) if fed::host_of(id).is_none() => fed::qualify(host, id),
        _ => id.into(),
    }
}
/// The session `id` that `parent` started, as the roster has it now, or by the
/// name it was started under once the roster has it no more.
pub fn started(parent: &Session, id: &str, label: &str, fleet: &[Session]) -> ChildAgent {
    let key = own_key(parent, id);
    // Wherever it stands now: it may have been moved under another.
    match fleet.iter().find(|s| s.id == key) {
        Some(session) => from_session(session),
        None => ChildAgent {
            id: format!("session:{key}"),
            label: label.to_owned(),
            session_id: Some(key),
            status: "unknown".into(),
            ..Default::default()
        },
    }
}
/// Exact anchors first. A provider row carrying an unavailable explicit anchor
/// stays unanchored; it must never be silently attached to another spawn.
pub fn project<'a>(
    parent: &Session,
    fleet: &[Session],
    rows: impl IntoIterator<Item = &'a Row>,
) -> ChildAgents {
    let rows: Vec<&Row> = rows.into_iter().collect();
    let mut out = ChildAgents::default();
    let mut sessions = BTreeSet::new();
    let mut native = Vec::new();
    let mut native_ids = BTreeSet::new();
    let field = |value: &Option<String>| {
        value
            .as_deref()
            .map(|s| crate::conversation::presentation::head(s, 512))
            .unwrap_or_default()
    };
    for sub in parent.subagents.iter().take(32) {
        let id = field(&sub.id);
        if id.is_empty() || !native_ids.insert(id.clone()) {
            continue;
        }
        let child = ChildAgent {
            id,
            label: field(&sub.agent_type.clone().or_else(|| sub.description.clone())),
            description: field(&sub.description),
            agent_type: field(&sub.agent_type),
            status: field(&sub.status),
            model: field(&sub.model),
            telemetry: sub.telemetry.clone(),
            ..Default::default()
        };
        native.push((field(&sub.tool_use_id), child));
    }
    for sub in parent.workflow_agents.iter() {
        let (id, description) = (field(&sub.id), field(&sub.description));
        let (run, phase) = (field(&sub.workflow_run), field(&sub.workflow_phase));
        if id.is_empty() || !native_ids.insert(id.clone()) {
            continue;
        }
        let child = ChildAgent {
            id,
            label: if phase.is_empty() {
                description.clone()
            } else {
                phase
            },
            description,
            agent_type: field(&sub.agent_type),
            status: field(&sub.status),
            model: field(&sub.model),
            telemetry: sub.telemetry.clone(),
            ..Default::default()
        };
        out.by_run.entry(run).or_default().push(child);
    }
    let mut claimed_native = BTreeSet::new();
    for row in &rows {
        if let Some(made) = row.made.as_deref()
            && let What::Agent { label, .. } = &made.what
            && let id = own_key(parent, &made.id)
            && sessions.insert(id.to_string())
        {
            let child = started(parent, &made.id, label, fleet);
            out.carded.insert(made.id.clone(), child);
        }
        let Some(tool) = &row.tool else {
            continue;
        };
        if tool.id.is_empty() {
            continue;
        }
        if tool.category() == "Workflow"
            && let Some(run) = tool.workflow_run_id()
            && out.by_run.contains_key(&run)
        {
            out.run_calls.insert(run, tool.id.clone());
        }
        if tool.category() != "Subagent" {
            continue;
        }
        for (index, (anchor, child)) in native.iter().enumerate() {
            if !anchor.is_empty() && anchor == &tool.id && claimed_native.insert(index) {
                out.by_tool
                    .entry(tool.id.clone())
                    .or_default()
                    .push(child.clone());
            }
        }
    }
    // Legacy Claude hook rows have no toolUseId. Only a complete one-to-one
    // set with timestamps proving order can use the historical order fallback.
    let free: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.tool.as_ref().is_some_and(|t| {
                t.name == "Agent" && !t.id.is_empty() && !out.by_tool.contains_key(&t.id)
            })
        })
        .collect();
    let candidates: Vec<_> = native
        .iter()
        .enumerate()
        .filter(|(i, (a, _))| a.is_empty() && !claimed_native.contains(i))
        .collect();
    if parent.provider.is_claude()
        && !free.is_empty()
        && free.len() == candidates.len()
        && free.iter().zip(&candidates).all(|(row, (_, (_, child)))| {
            row.timestamp_ms
                .zip(child.telemetry.started_at_ms)
                .is_some_and(|(call, start)| call <= start)
        })
        && free
            .windows(2)
            .all(|pair| pair[0].timestamp_ms <= pair[1].timestamp_ms)
        && candidates
            .iter()
            .zip(free.iter().skip(1))
            .all(|((_, (_, child)), next)| {
                child
                    .telemetry
                    .started_at_ms
                    .zip(next.timestamp_ms)
                    .is_some_and(|(start, call)| start < call)
            })
        && candidates
            .windows(2)
            .all(|pair| pair[0].1.1.telemetry.started_at_ms <= pair[1].1.1.telemetry.started_at_ms)
    {
        for (row, (index, (_, child))) in free.iter().zip(&candidates) {
            claimed_native.insert(*index);
            out.by_tool
                .entry(row.tool.as_ref().unwrap().id.clone())
                .or_default()
                .push(child.clone());
        }
    }
    for (index, (_, child)) in native.into_iter().enumerate() {
        if !claimed_native.contains(&index) {
            out.unanchored.push(child);
        }
    }
    for child in fleet
        .iter()
        .filter(|s| s.parent_session_id == parent.id && s.id != parent.id)
        .take(32)
    {
        if sessions.insert(child.id.to_string()) {
            out.unanchored.push(from_session(child));
        }
    }
    out
}

/// Where an unanchored child belongs in the timeline: after the last row that
/// precedes its start, so later messages flow below it. `None` when it has no
/// start time or no row carries a timestamp; the caller then pins it to the
/// row that was newest when the child first appeared.
pub fn overview_anchor<'a>(
    child: &ChildAgent,
    rows: impl IntoIterator<Item = &'a Row>,
) -> Option<usize> {
    let start = child.telemetry.started_at_ms?;
    let mut anchor = None;
    let mut timed = false;
    for (ix, row) in rows.into_iter().enumerate() {
        if let Some(at) = row.timestamp_ms {
            timed = true;
            if at <= start {
                anchor = Some(ix);
            } else {
                break;
            }
        }
    }
    // Started before every retained row: it leads the window.
    timed.then(|| anchor.unwrap_or(0))
}

/// The rules a child's row follows are the shared kernel's.
pub use crate::kernel::sidebar::{
    ClearMark, Delegated, MAX_CLEARED, MAX_PROVIDER_CHILDREN, clear_key_provider,
    clear_key_session, delegated, provider_active, provider_terminal, remember_clear,
    session_finished,
};

/// The mark a clear of this provider-native subagent leaves.
pub fn clear_mark(child: &ChildAgent, now_ms: i64) -> ClearMark {
    ClearMark::of_subagent(
        child.telemetry.started_at_ms,
        child.telemetry.completed_at_ms,
        now_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::presentation::Tool;
    #[test]
    fn delegated_work_is_agents_before_tasks_and_never_a_session_that_speaks_for_itself() {
        let session = |id: &str, parent: &str, state: &str| Session {
            id: id.into(),
            parent_session_id: parent.into(),
            mode: Some(state.into()),
            ..Default::default()
        };
        let idle = session("p", "", "input");
        assert_eq!(delegated(&idle, &[]), None);
        // A spawned session mid-turn, directly or through a waiting manager.
        let fleet = [
            session("p", "", "input"),
            session("m", "p", "input"),
            session("w", "m", "responding"),
            session("other", "x", "responding"),
        ];
        assert_eq!(delegated(&fleet[0], &fleet), Some(Delegated::Agents));
        assert_eq!(delegated(&fleet[1], &fleet), Some(Delegated::Agents));
        assert_eq!(delegated(&fleet[2], &fleet), None, "working says so itself");
        // A child waiting on the user, or done, is not work under way.
        let mut blocked = session("c", "p", "responding");
        blocked.approval = Some(Default::default());
        let quiet = [idle.clone(), blocked, session("d", "p", "stopped")];
        assert_eq!(delegated(&idle, &quiet), None);
        // A malformed cycle ends.
        let cycle = [session("a", "b", "input"), session("b", "a", "input")];
        assert_eq!(delegated(&cycle[0], &cycle), None);
        // Provider subagents and agent tasks; shells are only tasks.
        let mut sub = idle.clone();
        sub.subagents = crate::wire::dto::session::subagent_inventory(
            &serde_json::json!([{"id":"x","status":"running"}]),
        );
        assert_eq!(delegated(&sub, &[]), Some(Delegated::Agents));
        sub.subagents = crate::wire::dto::session::subagent_inventory(
            &serde_json::json!([{"id":"x","status":"completed"}]),
        );
        assert_eq!(delegated(&sub, &[]), None);
        let mut tasks = idle.clone();
        tasks.background_tasks = 1;
        assert_eq!(delegated(&tasks, &[]), Some(Delegated::Tasks));
        tasks.tasks = crate::sessions::background_tasks::parse(&serde_json::json!([
            {"id":"t1","taskType":"local_bash","status":"running"},
            {"id":"t2","taskType":"local_workflow","status":"running"}
        ]));
        assert_eq!(delegated(&tasks, &[]), Some(Delegated::Agents));
        tasks.mode = Some("stopped".into());
        assert_eq!(delegated(&tasks, &[]), None);
    }
    #[test]
    fn overview_pins_children_where_they_started_and_reports_settling() {
        let row = |at: Option<i64>| Row {
            timestamp_ms: at,
            ..Default::default()
        };
        let rows = [row(Some(10)), row(None), row(Some(20)), row(Some(30))];
        let child = |start: Option<i64>| {
            let mut c = ChildAgent::default();
            c.telemetry.started_at_ms = start;
            c
        };
        assert_eq!(overview_anchor(&child(Some(25)), &rows), Some(2));
        assert_eq!(overview_anchor(&child(Some(20)), &rows), Some(2));
        assert_eq!(overview_anchor(&child(Some(99)), &rows), Some(3));
        assert_eq!(overview_anchor(&child(Some(5)), &rows), Some(0));
        assert_eq!(overview_anchor(&child(None), &rows), None);
        assert_eq!(overview_anchor(&child(Some(5)), &[row(None)]), None);
        let mut c = ChildAgent {
            status: "running".into(),
            ..Default::default()
        };
        assert!(!c.settled());
        c.status = "completed".into();
        assert!(c.settled());
        c.status = "input".into();
        assert!(
            !c.settled(),
            "a native child at input is not known to be done"
        );
        c.session_id = Some("s".into());
        assert!(
            c.settled(),
            "a Workspacer child back at its prompt finished its turn"
        );
    }
    use serde_json::json;
    #[test]
    fn card_provenance_distinguishes_provider_dispatch_and_workspacer_spawns() {
        for name in ["Agent", "Task", "functions.spawn_agent", "codex_agent"] {
            let tool = Tool {
                name: name.into(),
                ..Default::default()
            };
            assert_eq!(tool_kind(&tool), Some(ChildKind::Provider));
        }
        let mut tool = Tool {
            name: "spawn_agent".into(),
            ..Default::default()
        };
        assert_eq!(tool_kind(&tool), None, "a bare name is ambiguous");
        tool.name = "mcp__workspacer__spawn_agent".into();
        assert_eq!(tool_kind(&tool), Some(ChildKind::Workspacer));
        tool.name = "workspacer-spawn_agent".into();
        assert_eq!(tool_kind(&tool), Some(ChildKind::Workspacer));
        tool.name = "mcp__workspacer__get_conversation".into();
        assert_eq!(tool_kind(&tool), None);
    }

    #[test]
    fn artifact_unknown_start_does_not_become_epoch_duration() {
        let mut telemetry = Telemetry::default();
        telemetry.merge(&json!({"startedAt":0,"completedAt":4000}));
        let child = ChildAgent {
            status: "complete".into(),
            telemetry,
            ..Default::default()
        };
        assert_eq!(child.duration_ms(9000), None);
    }
    fn call(id: &str, name: &str, output: &str) -> Row {
        Row {
            timestamp_ms: Some(1000),
            tool: Some(Tool {
                id: id.into(),
                name: name.into(),
                output: output.into(),
                complete: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    fn agent_card(id: &str, label: &str) -> Row {
        let item = json!({"kind": "agent", "id": id, "label": label, "provider": "codex",
            "link": {"open": "session", "target": id}});
        let item = serde_json::from_value(item).unwrap();
        Row {
            made: crate::conversation::made::Made::from_item(&item).map(Box::new),
            ..Default::default()
        }
    }
    #[test]
    fn exact_keys_namespace_and_multiple_agents_share_one_tool() {
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"parent","provider":"codex","subagents":[
            {"id":"native-id","toolUseId":"collab","status":"running","tokens":0,"startedAt":1000},
            {"id":"second","toolUseId":"collab","status":"complete","startedAt":1000,"completedAt":3000},
            {"id":"missing","toolUseId":"absent","status":"running"}
        ]}));
        let rows = [
            call("collab", "spawn_agent", "{\"agent_id\":\"native-id\"}"),
            call(
                "managed",
                "mcp__workspacer__spawn_agent",
                "{\"sessionId\":\"child\"}",
            ),
            agent_card("child", "Given name"),
            agent_card("archived", "Given name"),
            // Told twice: one card has it.
            agent_card("child", "Given name"),
        ];
        let mut child = Session::default();
        child.merge(&json!({"sessionId":"child","parentSessionId":"parent","mode":"responding","usage":{"inputTokens":10,"outputTokens":20,"costUSD":0.01}}));
        let result = project(&parent, &[child], rows.iter());
        assert_eq!(result.by_tool["collab"].len(), 2);
        assert_eq!(result.by_tool["collab"][0].id, "native-id");
        assert_eq!(result.by_tool["collab"][0].session_id, None);
        assert_eq!(result.by_tool["collab"][0].telemetry.tokens, Some(0));
        assert_eq!(result.by_tool["collab"][0].duration_ms(4000), Some(3000));
        assert_eq!(result.by_tool["collab"][1].duration_ms(9000), Some(2000));
        // What the call answered is for the agent: the item says who it was.
        assert!(!result.by_tool.contains_key("managed"));
        assert_eq!(result.carded["child"].telemetry.tokens, Some(30));
        assert_eq!(result.carded["child"].session_id, Some("child".into()));
        let archived = &result.carded["archived"];
        assert_eq!(archived.label, "Given name");
        assert_eq!(archived.status, "unknown");
        let unanchored: Vec<_> = result.unanchored.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(unanchored, ["missing"]);
    }
    #[test]
    fn sparse_projection_preserves_numbers_and_does_not_copy_nested_payloads() {
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"parent","started_at":"2026-10-01T00:00:00Z","usage":{"contextTokens":42,"costUSD":0},"subagents":[{"id":"a","tokens":23,"costUSD":0,"startedAt":1000,"lastToolSummary":"reading","conversation":{"huge":"data"}}]}));
        assert_eq!(parent.telemetry.tokens, None);
        assert_eq!(parent.telemetry.cost_usd, Some(0.));
        assert!(parent.telemetry.started_at_ms.is_some());
        parent.merge(&json!({"subagents":[{"id":"a","status":"complete","completedAt":3000}]}));
        let result = project(&parent, &[], std::iter::empty());
        assert_eq!(result.unanchored[0].telemetry.tokens, Some(23));
        assert_eq!(result.unanchored[0].duration_ms(4000), Some(2000));
        assert!(parent.subagents[0].row.get("conversation").is_none());
        parent.merge(&json!({"subagents":[]}));
        assert!(
            project(&parent, &[], std::iter::empty())
                .unanchored
                .is_empty()
        );
    }
    #[test]
    fn explicit_missing_anchor_and_ambiguous_order_never_move_to_another_call() {
        let mut parent = Session::default();
        parent.merge(&json!({"provider":"claude","subagents":[{"id":"a","toolUseId":"not-loaded","startedAt":2000},{"id":"b","startedAt":2000}]}));
        let rows = [call("one", "Agent", ""), call("two", "Agent", "")];
        let projected = project(&parent, &[], rows.iter());
        assert!(projected.by_tool.is_empty());
        assert_eq!(projected.unanchored.len(), 2);
    }
    #[test]
    fn status_line_totals_actual_model_and_nulls_follow_wire() {
        let mut child = Session::default();
        child.merge(&json!({"sessionId":"child", "model":"actual-top", "requestedSelection":{"model":"requested"}, "usage":{"model":"actual-runtime", "contextTokens":999}, "statusLine":{"totalInputTokens":20,"totalOutputTokens":30,"costUSD":0}}));
        assert_eq!(child.model, "requested");
        assert_eq!(from_session(&child).model, "actual-runtime");
        assert_eq!(child.telemetry.tokens, Some(50));
        assert_eq!(child.telemetry.cost_usd, Some(0.));
        child.merge(&json!({"status_line":{"total_input_tokens":25}}));
        assert_eq!(child.telemetry.tokens, Some(55));
        child.merge(&json!({"statusLine":{"totalOutputTokens":null,"costUSD":null}}));
        assert_eq!(child.telemetry.tokens, None);
        assert_eq!(child.telemetry.cost_usd, None);
        child.merge(&json!({"status_line":{"total_input_tokens":0,"total_output_tokens":0,"cost_usd":0},"completedAt":9000,"durationMs":8000}));
        assert_eq!(child.telemetry.tokens, Some(0));
        child.merge(&json!({"mode":"responding","startedAt":10000}));
        assert_eq!(child.telemetry.completed_at_ms, None);
        assert_eq!(child.telemetry.duration_ms, None);
        child.merge(&json!({"startedAt":null,"usage":{"model":null}}));
        assert_eq!(child.telemetry.started_at_ms, None);
        assert_eq!(from_session(&child).model, "");
    }
    #[test]
    fn duplicates_nonspawn_and_empty_tool_ids_do_not_anchor() {
        let mut parent = Session::default();
        parent.merge(&json!({"subagents":[{"id":"same","toolUseId":"read"},{"id":"same","toolUseId":"spawn"}]}));
        let rows = [call("read", "Read", ""), call("", "Agent", "")];
        let projected = project(&parent, &[], rows.iter());
        assert!(projected.by_tool.is_empty());
        assert_eq!(projected.unanchored.len(), 1);
    }
    #[test]
    fn durations_reject_reversed_and_extreme_timestamps_without_overflow() {
        let mut child = ChildAgent {
            status: "running".into(),
            telemetry: Telemetry {
                started_at_ms: Some(i64::MIN),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(child.duration_ms(i64::MAX), None);
        child.telemetry.started_at_ms = Some(2000);
        assert_eq!(child.duration_ms(1000), None);
        assert_eq!(child.duration_ms(2000), Some(0));
        child.status = "complete".into();
        child.telemetry.completed_at_ms = Some(3000);
        assert_eq!(child.duration_ms(i64::MAX), Some(1000));
    }

    #[test]
    fn terminal_managed_duration_uses_reported_activity_but_idle_does_not() {
        let mut session = Session::default();
        session.merge(&json!({"session_id":"child","mode":"stopped","status":"ended", "started_at":"2026-10-01T00:00:00Z", "updated_at":"2026-10-01T00:00:03Z"}));
        assert_eq!(from_session(&session).duration_ms(i64::MAX), Some(3000));
        session.merge(&json!({"mode":"input","status":"active"}));
        assert_eq!(from_session(&session).duration_ms(i64::MAX), None);
        let provider = ChildAgent {
            status: "complete".into(),
            telemetry: session.telemetry.clone(),
            ..Default::default()
        };
        assert_eq!(provider.duration_ms(i64::MAX), None);
        session.merge(&json!({"mode":"stopped","started_at":"2026-10-01T00:00:05Z"}));
        assert_eq!(from_session(&session).duration_ms(i64::MAX), None);
    }

    #[test]
    fn a_child_without_a_known_price_is_never_free() {
        let read = |row: Value| {
            let mut telemetry = Telemetry::default();
            telemetry.merge(&row);
            (telemetry.cost_usd, telemetry.unpriced)
        };
        let codex = |cost: Value| {
            read(
                json!({"provider":"codex","usage":{"costUSD":0},"statusLine":{
                "costUSD":cost,"totalInputTokens":90,"totalOutputTokens":10}}),
            )
        };
        assert_eq!(codex(Value::Null), (Some(0.), true));
        assert_eq!(codex(json!(0.5)), (Some(0.5), false));
        let mixed = json!({"usage":{"costUSD":9,"pricedCostUSD":4,"unpricedTokens":7}});
        assert_eq!(read(mixed), (Some(4.), true));
        assert_eq!(
            read(json!({"costUSD":0.2,"unpricedTokens":7})),
            (Some(0.2), true)
        );
    }

    #[test]
    fn clear_marks_survive_replays_and_late_telemetry_but_not_new_work() {
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"p","subagents":[{"id":"a","status":"complete","startedAt":1000,"completedAt":2000}]}));
        let child = |parent: &Session| {
            project(parent, &[], std::iter::empty())
                .unanchored
                .remove(0)
        };
        let mark = clear_mark(&child(&parent), 5000);
        assert_eq!(
            (mark.started_at_ms, mark.completed_at_ms),
            (Some(1000), Some(2000))
        );
        // The same finish replayed, or backfilled with tool counts and usage.
        parent.merge(&json!({"subagents":[{"id":"a","status":"complete","startedAt":1000,"completedAt":2000,"toolCalls":7,"tokens":9}]}));
        assert!(mark.covers(&clear_mark(&child(&parent), 6000)));
        // Reused for a second run: a later finish is new work.
        parent.merge(&json!({"subagents":[{"id":"a","status":"complete","startedAt":1000,"completedAt":9000}]}));
        assert!(!mark.covers(&clear_mark(&child(&parent), 9500)));
        // A finish time that was unknown when cleared stays the same finish.
        let unknown = ClearMark {
            completed_at_ms: None,
            ..mark.clone()
        };
        assert!(unknown.covers(&clear_mark(&child(&parent), 9500)));

        let mut session = Session::default();
        session.merge(&json!({"sessionId":"c","mode":"input","totalToolCalls":3}));
        let mark = ClearMark::of_session(&session, 1);
        session.merge(&json!({"lastActivity":99,"updated_at":"2026-10-05T00:00:00Z"}));
        assert!(
            mark.covers(&ClearMark::of_session(&session, 2)),
            "activity alone is not work"
        );
        session.merge(&json!({"totalToolCalls":4}));
        assert!(!mark.covers(&ClearMark::of_session(&session, 2)));
    }

    #[test]
    fn finished_sessions_exclude_pending_and_running_children() {
        let mut session = Session::default();
        session.merge(&json!({"sessionId":"c","mode":"input"}));
        assert!(session_finished(&session));
        session.merge(&json!({"subagents":[{"id":"a","status":"running"}]}));
        assert!(!session_finished(&session), "its own child still works");
        session.merge(
            &json!({"subagents":[{"id":"a","status":"complete"}],"pendingApproval":{"id":"x"}}),
        );
        assert!(!session_finished(&session));
        session.merge(&json!({"pendingApproval":null,"mode":"responding"}));
        assert!(!session_finished(&session));
        session.merge(&json!({"mode":"stopped"}));
        assert!(session_finished(&session));
    }

    #[test]
    fn remembered_clears_are_bounded_oldest_first() {
        let mut marks = BTreeMap::new();
        for at in 0..(MAX_CLEARED as i64 + 3) {
            remember_clear(
                &mut marks,
                clear_key_session(&format!("s{at}")),
                ClearMark {
                    cleared_at_ms: at,
                    ..Default::default()
                },
            );
        }
        assert_eq!(marks.len(), MAX_CLEARED);
        assert!(!marks.contains_key("session:s0") && !marks.contains_key("session:s2"));
        assert!(marks.contains_key("session:s3"));
        assert_ne!(clear_key_provider("p", "a"), clear_key_session("p/a"));
    }

    #[test]
    fn past_the_bound_the_newest_children_are_kept() {
        let mut children: Vec<_> = (0..40)
            .map(|ix| json!({"id":format!("c{ix}"),"status":"complete"}))
            .collect();
        children[39]["status"] = json!("running");
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"p","subagents":children}));
        let ids: Vec<_> = project(&parent, &[], std::iter::empty())
            .unanchored
            .into_iter()
            .map(|child| child.id)
            .collect();
        assert_eq!(ids.len(), 32);
        assert_eq!(ids.first().map(String::as_str), Some("c8"));
        assert_eq!(
            ids.last().map(String::as_str),
            Some("c39"),
            "the running child stays"
        );
    }
    #[test]
    fn inventory_keeps_old_running_and_approval_children_ahead_of_new_finishes() {
        let mut children: Vec<_> = (0..40)
            .map(|ix| json!({"id":format!("c{ix}"),"status":"complete"}))
            .collect();
        children[0]["status"] = json!("running");
        children[1]["status"] = json!("waiting_approval");
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"p","mode":"input","subagents":children}));
        let projected = project(&parent, &[], std::iter::empty());
        let ids: Vec<_> = projected.unanchored.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), MAX_PROVIDER_CHILDREN);
        assert_eq!(&ids[..2], &["c0", "c1"]);
        assert_eq!(ids.last(), Some(&"c39"));
        assert!(!session_finished(&parent));
        parent.merge(&json!({"subagents":[{"id":"approval","status":"waiting_approval"}]}));
        assert!(
            !session_finished(&parent),
            "pending native approval is not finished work"
        );
    }

    #[test]
    fn explicit_older_run_and_finish_replays_do_not_regress_a_provider_child() {
        let mut parent = Session::default();
        parent.merge(&json!({"sessionId":"p","subagents":[{"id":"a","status":"complete","startedAt":3000,"completedAt":6000}]}));
        parent.merge(&json!({"subagents":[{"id":"a","status":"running","startedAt":1000}]}));
        assert_eq!(parent.subagents[0].status(), "complete");
        parent.merge(&json!({"subagents":[{"id":"a","status":"complete","startedAt":3000,"completedAt":4000}]}));
        assert_eq!(parent.subagents[0].telemetry.completed_at_ms, Some(6000));
        // A fresh explicit run is not held terminal by the previous one.
        parent.merge(&json!({"subagents":[{"id":"a","status":"running","startedAt":7000}]}));
        assert_eq!(parent.subagents[0].status(), "running");
        assert!(parent.subagents[0].row["completedAt"].is_null());
        assert_ne!(
            clear_key_provider("a/b", "c"),
            clear_key_provider("a", "b/c")
        );
    }
}
