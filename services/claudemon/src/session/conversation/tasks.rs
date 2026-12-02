//! Task-tool plan folding: `TaskCreate` / `TaskUpdate` / `TaskList` into a [`Plan`].

use serde_json::Value;

use crate::session::state::{Plan, PlanStatus, PlanStep};
use crate::session::transcript::flatten_tool_result;

// ── Task-tool plan folding ──────────────────────────────────────────────────

/// Folds Claude Code's incremental task tools into the same [`Plan`] that
/// `TodoWrite` rows produce, so task-tool sessions light up every plan surface
/// (status bar, fleet cards, chat) instead of leaving a stale checklist.
///
/// Creation is two-phase in the transcript: the assistant's `TaskCreate`
/// tool_use carries the subject, and the paired tool_result assigns the id
/// ("Task #3 created successfully: …") — so creates wait in `pending` until
/// their result lands (an `is_error` result drops them). `TaskUpdate` mutates
/// by `taskId`: `status` (with `"deleted"` removing the task), `subject`, and
/// `activeForm`; ownership/dependency edits don't change the visible list and
/// are ignored. A `TaskList` result is the CLI's own snapshot and replaces the
/// list (keeping each surviving task's `activeForm`, which it omits). Skips
/// meta/sidechain rows like [`plan_from_row`].
///
/// The same fold serves both shapes Claude Code writes: transcript rows (the
/// structured result rides as `toolUseResult`) and stream-json frames
/// (`tool_use_result`), so the headless driver reuses it per frame. A stream
/// caller must drop subagent frames (`parent_tool_use_id` set) itself — they
/// carry no `isSidechain` marker.
#[derive(Debug, Clone, Default)]
pub struct TaskFold {
    /// Confirmed tasks, in creation order.
    tasks: Vec<TaskEntry>,
    /// `TaskCreate`s awaiting their tool_result, keyed by tool_use id.
    pending: std::collections::HashMap<String, TaskEntry>,
    /// `TaskList` calls awaiting their tool_result, by tool_use id.
    listing: std::collections::HashSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct TaskEntry {
    id: String,
    subject: String,
    active_form: Option<String>,
    status: PlanStatus,
}

impl TaskFold {
    pub fn to_plan(&self, updated_at: Option<String>) -> Plan {
        Plan {
            steps: self
                .tasks
                .iter()
                .map(|t| PlanStep {
                    content: t.subject.clone(),
                    status: t.status,
                    active_form: t.active_form.clone(),
                })
                .collect(),
            updated_at,
        }
    }

    /// Fold one transcript row. Returns true when the visible task list
    /// changed — i.e. when a fresh [`Plan`] should be emitted.
    pub fn fold_row(&mut self, value: &Value) -> bool {
        if value
            .get("isMeta")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value
                .get("isSidechain")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return false;
        }
        let Some(content) = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return false;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => self.fold_tool_uses(content),
            Some("user") => {
                let structured = value
                    .get("toolUseResult")
                    .or_else(|| value.get("tool_use_result"))
                    .filter(|v| v.is_object());
                self.fold_tool_results(content, structured)
            }
            _ => false,
        }
    }

    fn fold_tool_uses(&mut self, content: &[Value]) -> bool {
        let mut changed = false;
        for b in content {
            if b.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let input = b.get("input").unwrap_or(&Value::Null);
            match b.get("name").and_then(Value::as_str) {
                Some("TaskCreate") => {
                    let Some(tool_id) = b.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let subject = input
                        .get("subject")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            input
                                .get("description")
                                .and_then(Value::as_str)
                                .and_then(|d| d.lines().next())
                                .map(str::to_owned)
                        })
                        .unwrap_or_default();
                    if subject.is_empty() {
                        continue;
                    }
                    self.pending.insert(
                        tool_id.to_owned(),
                        TaskEntry {
                            id: String::new(),
                            subject,
                            active_form: input
                                .get("activeForm")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            status: PlanStatus::Pending,
                        },
                    );
                }
                Some("TaskList") => {
                    if let Some(tool_id) = b.get("id").and_then(Value::as_str) {
                        self.listing.insert(tool_id.to_owned());
                    }
                }
                Some("TaskUpdate") => {
                    let Some(id) = task_id_of(input) else {
                        continue;
                    };
                    let Some(pos) = self.tasks.iter().position(|t| t.id == id) else {
                        continue;
                    };
                    let status = input.get("status").and_then(Value::as_str);
                    if matches!(status, Some("deleted") | Some("cancelled")) {
                        self.tasks.remove(pos);
                        changed = true;
                        continue;
                    }
                    let t = &mut self.tasks[pos];
                    if let Some(s) = status {
                        let next = PlanStatus::from_wire(s);
                        if t.status != next {
                            t.status = next;
                            changed = true;
                        }
                    }
                    if let Some(s) = input.get("subject").and_then(Value::as_str) {
                        if t.subject != s {
                            t.subject = s.to_owned();
                            changed = true;
                        }
                    }
                    if let Some(s) = input.get("activeForm").and_then(Value::as_str) {
                        if t.active_form.as_deref() != Some(s) {
                            t.active_form = Some(s.to_owned());
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        }
        changed
    }

    fn fold_tool_results(&mut self, content: &[Value], structured: Option<&Value>) -> bool {
        let mut changed = false;
        // The row-level structured result belongs to the row's tool_result;
        // with several results in one row it can't be attributed, so it is
        // only trusted when there is exactly one.
        let results = content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            .count();
        let structured = structured.filter(|_| results == 1);
        for b in content {
            if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            if self.listing.remove(tid) {
                if !is_error {
                    if let Some(listed) = structured.and_then(|v| v.get("tasks")) {
                        changed |= self.replace_from_list(listed);
                    }
                }
                continue;
            }
            let Some(mut entry) = self.pending.remove(tid) else {
                continue;
            };
            if is_error {
                continue; // rejected/failed create — never became a task
            }
            let text = b
                .get("content")
                .map(flatten_tool_result)
                .unwrap_or_default();
            // The structured `{task:{id}}` is authoritative; then the result
            // text; then the tool_use id, so the task still shows — later
            // TaskUpdates by numeric id just won't match it.
            entry.id = structured
                .and_then(|v| v.get("task"))
                .and_then(task_id_of)
                .or_else(|| parse_created_task_id(&text))
                .unwrap_or_else(|| tid.to_owned());
            if self.tasks.iter().any(|t| t.id == entry.id) {
                continue; // replayed result — don't duplicate
            }
            self.tasks.push(entry);
            changed = true;
        }
        changed
    }
}

impl TaskFold {
    /// Replace the list with a `TaskList` snapshot (`[{id, subject, status}]`,
    /// deleted tasks already absent). The snapshot carries no `activeForm`, so
    /// a surviving task keeps the one we had. Returns whether anything changed.
    fn replace_from_list(&mut self, listed: &Value) -> bool {
        let Some(listed) = listed.as_array() else {
            return false;
        };
        let next: Vec<TaskEntry> = listed
            .iter()
            .filter_map(|t| {
                let id = task_id_of(t)?;
                let subject = t.get("subject").and_then(Value::as_str)?.to_owned();
                let status = t
                    .get("status")
                    .and_then(Value::as_str)
                    .map(PlanStatus::from_wire)
                    .unwrap_or(PlanStatus::Pending);
                let active_form = self
                    .tasks
                    .iter()
                    .find(|known| known.id == id)
                    .and_then(|known| known.active_form.clone());
                Some(TaskEntry {
                    id,
                    subject,
                    active_form,
                    status,
                })
            })
            .collect();
        if next == self.tasks {
            return false;
        }
        self.tasks = next;
        true
    }
}

/// A task id read defensively: `taskId` / `task_id` / `id`, as text or number.
fn task_id_of(v: &Value) -> Option<String> {
    ["taskId", "task_id", "id"]
        .iter()
        .find_map(|k| match v.get(*k) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        })
}

/// Pull the assigned id out of a `TaskCreate` result
/// ("Task #3 created successfully: …").
pub(super) fn parse_created_task_id(text: &str) -> Option<String> {
    let rest = &text[text.find("Task #")? + "Task #".len()..];
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    (!id.is_empty()).then_some(id)
}
