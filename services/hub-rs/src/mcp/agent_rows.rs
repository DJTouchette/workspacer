//! `list_agents` is the fleet overview. It shares `sessions.snapshots` with
//! `list_snapshots`, whose catalog entry promises the full verbose rows, and
//! the native app reads the capability inventory and slash commands from the
//! plain rows, so the overview is cut down here, per row.
//!
//! Each row gets the hub's fleet view (`sessions::service::fleet_list`, the
//! phone client's `view:"fleet"`): no slash commands, MCP servers, hooks,
//! receipts, engine, sandbox, goal, or status-line capability inventory, which
//! together cost ~40-60K characters per Claude row. Ended sessions, second
//! spellings and empty fields go too ([`compact`]). The bus's `view:"fleet"`
//! itself is not used: it answers an object, which the federation merge
//! (`mcp::fleet`) would not combine with peer rows.
//!
//! `cwd` is shown without the Win32 verbatim prefix (`\\?\C:\x` -> `C:\x`,
//! `\\?\UNC\host\share` -> `\\host\share`) so callers that compare it with a
//! path they typed, or with `git` output, match. Stored identity keeps the
//! canonical spelling (see `platform::paths::git_argument`); every tool that
//! takes a cwd canonicalizes it again, so either spelling is accepted back.
use crate::services::launch::result_contracts::REPORTS_TO_LOOKOUT;
use crate::services::platform::paths::plain_path;
use crate::services::sessions::{row::SessionRow, service::fleet_list::fleet_view};
use serde_json::Value;

/// Engine bookkeeping no tool takes and no agent acts on.
const OMITS: &[&str] = &[
    "config_root",
    "execution_engine",
    "last_event",
    "sparse",
    "transcript_path",
    "updated_at",
    // A run can have a hundred.
    "workflowAgents",
];

/// The hub's row carries most engine fields twice, as the engine spells them
/// and in camelCase (`snapshots::compat`). One of each is enough here, and a
/// field that says nothing (null, an empty list) is left out.
fn compact(row: &mut Value) {
    let Some(object) = row.as_object_mut() else {
        return;
    };
    let doubled: Vec<String> = object
        .keys()
        .filter(|key| {
            OMITS.contains(&key.as_str()) || (key.contains('_') && object.contains_key(&camel(key)))
        })
        .cloned()
        .collect();
    for key in doubled {
        object.remove(&key);
    }
    // What it waits on is already on the row as `pendingApproval` or
    // `pendingQuestions`, with the card's id in `pendingRequestId`.
    if ["pendingApproval", "pendingQuestions"]
        .iter()
        .any(|key| object.get(*key).is_some_and(|value| !value.is_null()))
    {
        object.remove("pending");
    }
    if object.get("tool_calls") == object.get("totalToolCalls") {
        object.remove("tool_calls");
    }
    if let Some(line) = object.get_mut("statusLine").and_then(Value::as_object_mut) {
        line.retain(|_, value| !value.is_null());
    }
    object.retain(|_, value| {
        !value.is_null() && !value.as_array().is_some_and(|values| values.is_empty())
    });
}
fn camel(key: &str) -> String {
    let mut parts = key.split('_');
    let mut name = parts.next().unwrap_or("").to_owned();
    for part in parts {
        let mut letters = part.chars();
        if let Some(first) = letters.next() {
            name.extend(first.to_uppercase());
            name.push_str(letters.as_str());
        }
    }
    name
}

/// `include_ended` keeps stopped sessions, which the hub holds for days after
/// they end; the overview is of the ones that run or that a message resumes,
/// and of `caller`'s own children that the closing app paused: work it is
/// still waiting for, though only the user can bring them back.
/// `lookout`: the caller is the assistant, whose agents are marked as its own.
pub(super) fn overview(rows: Value, include_ended: bool, caller: &str, lookout: bool) -> Value {
    let own = |row: &Value| {
        !caller.is_empty() && row["parentSessionId"] == caller
            || lookout && row[REPORTS_TO_LOOKOUT] == true
    };
    let paused_child = |row: &Value| row["pausedWithApp"] == true && own(row);
    let Value::Array(rows) = rows else {
        return rows;
    };
    rows.into_iter()
        .filter(|row| include_ended || !SessionRow::new(row).over() || paused_child(row))
        .map(|row| {
            let mut row = fleet_view(row);
            compact(&mut row);
            if let Some(object) = row.as_object_mut()
                && let Some(cwd) = object.get("cwd").and_then(Value::as_str).map(plain_path)
            {
                object.insert("cwd".into(), cwd.into());
            }
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overview_drops_install_inventory_and_keeps_agent_state() {
        let rows = json!([
            {
                "sessionId": "a",
                "mode": "input",
                "cwd": r"\\?\C:\Users\me\work\leroy",
                "slashCommands": [{"name": "checkpoint", "description": "long"}],
                "mcpServers": [{"name": "workspacer", "status": "connected"}],
                "statusLine": {
                    "contextUsedPct": 12,
                    "capabilities": {"skills": 43, "mcp_servers": 25, "inventory": {"skills": [{"name": "x"}]}}
                },
                "status_line": {"capabilities": {"skills": 43, "inventory": {}}},
                "pending": null
            },
            {"sessionId": "b", "hub": "worker", "cwd": "/srv/repo", "slashCommands": [], "statusLine": {"capabilities": {"inventory": {}}}},
            "not-an-object"
        ]);
        assert_eq!(
            overview(rows, false, "", false),
            json!([
                {
                    "sessionId": "a",
                    "mode": "input",
                    "cwd": r"C:\Users\me\work\leroy",
                    "statusLine": {"contextUsedPct": 12, "capabilities": {"skills": 43, "mcp_servers": 25}}
                },
                {"sessionId": "b", "hub": "worker", "cwd": "/srv/repo", "statusLine": {"capabilities": {}}},
                "not-an-object"
            ])
        );
    }

    #[test]
    fn non_array_results_pass_through() {
        assert_eq!(
            overview(json!({"error": "x"}), false, "", false),
            json!({"error": "x"})
        );
        assert_eq!(overview(Value::Null, false, "", false), Value::Null);
    }

    #[test]
    fn ended_sessions_are_left_out_unless_asked_for() {
        let rows = json!([
            {"sessionId": "live", "status": "active", "mode": "input"},
            {"sessionId": "paused", "status": "ended", "mode": "stopped", "stop_reason": "idle"},
            {"sessionId": "over", "status": "ended", "mode": "stopped"},
        ]);
        let ids = |rows: Value| -> Vec<String> {
            let rows = rows.as_array().unwrap().clone();
            rows.iter()
                .map(|row| row["sessionId"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            ids(overview(rows.clone(), false, "", false)),
            ["live", "paused"]
        );
        assert_eq!(
            ids(overview(rows, true, "", false)),
            ["live", "paused", "over"]
        );
    }

    #[test]
    fn a_parent_sees_its_own_children_the_closing_app_paused() {
        let rows = json!([
            {"sessionId": "mine", "status": "ended", "mode": "stopped", "parentSessionId": "p", "pausedWithApp": true},
            {"sessionId": "closed", "status": "ended", "mode": "stopped", "parentSessionId": "p"},
            {"sessionId": "other", "status": "ended", "mode": "stopped", "parentSessionId": "q", "pausedWithApp": true},
        ]);
        let listed = overview(rows.clone(), false, "p", false);
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(listed[0]["sessionId"], "mine");
        assert_eq!(listed[0]["pausedWithApp"], true);
        assert_eq!(overview(rows, false, "", false), json!([]));
    }

    #[test]
    fn a_field_is_sent_once_and_never_lost() {
        let row = json!([{
            "session_id": "a", "sessionId": "a", "status": "active",
            "prompt_cache": {"context_tokens": 5}, "promptCache": {"contextTokens": 5},
            "status_line": {"cost_usd": 1}, "statusLine": {"costUSD": 1, "effort": null},
            "tool_calls": 3, "totalToolCalls": 3,
            "transcript_path": "/x.jsonl", "execution_engine": {"id": "claudemon-v1"},
            "background_tasks": 0, "started_at": "2026-12-24T00:00:00Z", "archived": false,
            "pending": {"kind": "approval", "raw": {"tool_input": {"command": "ls"}}},
            "pendingApproval": {"toolName": "Bash", "toolInput": {"command": "ls", "note": null}},
            "pendingQuestions": null, "pendingRequestId": "r1",
        }]);
        assert_eq!(
            overview(row, false, "", false),
            json!([{
                "sessionId": "a", "status": "active",
                "promptCache": {"contextTokens": 5}, "statusLine": {"costUSD": 1},
                "totalToolCalls": 3, "background_tasks": 0,
                "started_at": "2026-12-24T00:00:00Z", "archived": false,
                "pendingApproval": {"toolName": "Bash", "toolInput": {"command": "ls", "note": null}},
                "pendingRequestId": "r1",
            }])
        );
        // An engine field with no camelCase twin stays, as does a pending
        // request of a kind this list does not know.
        assert_eq!(
            overview(
                json!([{"sessionId": "a", "new_field": 1, "pending": {"kind": "new"}}]),
                false,
                "",
                false
            ),
            json!([{"sessionId": "a", "new_field": 1, "pending": {"kind": "new"}}])
        );
    }
}
