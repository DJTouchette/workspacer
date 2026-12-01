//! Test fixtures shared by the stream adapter's unit and driver suites.

use serde_json::{json, Value};

use crate::providers::AgentUpdate;
use crate::session::ManagedDecision;

pub(super) fn plans(updates: &[AgentUpdate]) -> Vec<&crate::session::state::Plan> {
    updates
        .iter()
        .filter_map(|u| match u {
            AgentUpdate::Plan(plan) => Some(plan),
            _ => None,
        })
        .collect()
}

pub(super) fn task_create(tool_id: &str, subject: &str) -> Value {
    json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": [
        { "type": "tool_use", "id": tool_id, "name": "TaskCreate",
          "input": { "subject": subject, "description": "d", "activeForm": format!("Doing {subject}") } }
    ]}})
}

pub(super) fn task_created(tool_id: &str, task_id: Value) -> Value {
    json!({ "type": "user", "parent_tool_use_id": null,
        "message": { "content": [
            { "type": "tool_result", "tool_use_id": tool_id, "content": "Task created" }
        ]},
        "tool_use_result": { "task": { "id": task_id, "subject": "x" } } })
}

pub(super) fn task_update(task_id: &str, status: &str) -> Value {
    json!({ "type": "assistant", "message": { "content": [
        { "type": "tool_use", "id": format!("u-{task_id}-{status}"), "name": "TaskUpdate",
          "input": { "taskId": task_id, "status": status } }
    ]}})
}

pub(super) fn suggestions() -> Value {
    json!([
        { "type": "addRules", "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
          "behavior": "allow", "destination": "localSettings" },
        { "type": "addRules", "rules": [ { "toolName": "Bash" } ], "behavior": "deny", "destination": "session" },
        { "type": "replaceRules", "rules": [ { "toolName": "Bash" } ], "behavior": "allow", "destination": "session" },
        { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
        { "type": "setMode", "mode": "bypassPermissions", "destination": "session" },
        { "type": "setMode", "mode": "auto", "destination": "session" },
        { "type": "setMode", "mode": "dontAsk", "destination": "session" },
        { "type": "setMode", "mode": "plan", "destination": "session" },
        { "type": "addDirectories", "directories": ["/tmp/x"], "destination": "projectSettings" },
        { "type": "removeRules", "rules": [ { "toolName": "Read" } ], "behavior": "allow", "destination": "session" }
    ])
}

pub(super) fn bash_request() -> Value {
    json!({ "subtype": "can_use_tool", "tool_name": "Bash",
        "input": { "command": "npm test" }, "permission_suggestions": suggestions() })
}

pub(super) fn decide(approve: bool, option: Option<&str>) -> ManagedDecision {
    ManagedDecision {
        approve,
        always_option: option.map(str::to_owned),
        ..ManagedDecision::default()
    }
}
