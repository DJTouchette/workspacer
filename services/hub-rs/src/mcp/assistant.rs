//! The tools of a session launched as the Lookout: the same tools, with what
//! it never uses left out and the few it runs agents with (start, message,
//! list, read, search, stop) loaded from the start.
use crate::client::Client;
use crate::services::{
    launch::result_contracts::REPORTS_TO_LOOKOUT,
    sessions::{agent_ops, row::SessionRow},
};
use anyhow::{Result, ensure};
use rmcp::model::Tool;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use workspacer_kernel::methods;

/// What the Lookout uses in nearly every conversation (`lookout-doctrine.md`).
/// Claude Code hides MCP tools behind its ToolSearch, a request of its own,
/// and loads these from the start. Each one's schema is in every request the
/// Lookout makes, so a rare tool stays behind the search and `spawn_agent`
/// shows it a short schema ([`present`]).
const LOADED: [&str; 11] = [
    "lookout_briefing",
    "list_agents",
    "get_snapshot",
    "get_conversation",
    "search_conversations",
    "lookout_note",
    "lookout_recall",
    "react",
    "spawn_agent",
    "send_message",
    "close_session",
];
/// Fleet Manager and dispatched-worker tools: it is neither. Its jobs have
/// tools of their own (`write_job`, `remove_own_job`).
const HIDDEN: [&str; 12] = [
    "accept_task_outcome",
    "adopt_workers",
    "decide_workflow_step",
    "dispatch_workflow_step",
    "get_manager_request",
    "list_manager_requests",
    "manager_context",
    "next_workflow_step",
    "propose_job",
    "remove_job",
    "report_progress",
    "resolve_manager_request",
];
/// The tool `_meta` key by which Claude Code loads a tool without a search.
const ALWAYS_LOAD: &str = "anthropic/alwaysLoad";
/// How long a session it stops may take to end.
const STOP_BUDGET: Duration = Duration::from_secs(10);

pub(super) fn offers(name: &str) -> bool {
    !HIDDEN.contains(&name)
}
/// `tool` as the Lookout's list shows it. A call is checked against the whole
/// schema, so what the short one leaves out still works.
pub(super) fn present(tool: &mut Tool) {
    if !LOADED.contains(&tool.name.as_ref()) {
        return;
    }
    tool.meta
        .get_or_insert_default()
        .insert(ALWAYS_LOAD.into(), true.into());
    let short = match tool.name.as_ref() {
        "spawn_agent" => json!({
            "description": "Start an agent for the user. It reports to you by itself: when it finishes, is blocked, or has news. Returns its sessionId.",
            "properties": {
                "message": "its task, complete in itself: the goal, what done means, what it must know",
                "cwd": "the project folder it works in",
                "label": "a short name for it",
                "provider": "claude (default if installed), codex, antigravity, copilot, opencode, pi or acp; list_providers says which are there",
                "acpAgent": "with provider acp: which configured agent",
                "model": "only when the user named one",
                "effort": "low, medium, high, xhigh or max; only when the user named one",
                "worktree": "true gives it a git worktree of its own, for code changes",
                "hub": "a linked machine to start it on; it reports to you from there too",
            },
        }),
        "send_message" => json!({
            "description": "Send a message to an agent. One you started reports to you again when it has finished with it.",
            "properties": {
                "sessionId": "the agent",
                "text": "the message",
                "hub": "the linked machine it runs on, if any",
            },
        }),
        "search_conversations" => json!({
            "description": "Find what was said in any saved chat, running or long stopped, here and on linked machines: the user's words, the agents' and yours from earlier conversations. Best matches first, each a quote with its session_id, and hub or agent_id where it has one. Read on there with get_conversation: these ids, a beforeSeq a little past the match's seq, and a limit.",
            "properties": {
                "query": "words that must all be in one message, in any order; quotes keep words together",
                "limit": "how many matches (default 30)",
                "cursor": "the next of an earlier answer, for further matches",
            },
        }),
        "close_session" => json!({
            "description": "Stop an agent you started and close it, or close any session that has finished. Its conversation stays in History. Leave finished agents in the list unless the user wants them gone.",
            "properties": {
                "sessionId": "the session",
                "hub": "the linked machine it runs on, if any",
            },
        }),
        _ => return,
    };
    tool.description = short["description"]
        .as_str()
        .map(|text| text.to_owned().into());
    let mut schema = (*tool.input_schema).clone();
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.retain(|name, _| short["properties"][name].is_string());
        for (name, property) in properties {
            property["description"] = short["properties"][name].clone();
        }
    }
    tool.input_schema = schema.into();
}
/// Its launches are ordinary ones, never tracked tasks, and a model it names
/// is one the user asked for.
pub(super) fn spawn_defaults(params: &mut Value) {
    if params["trackTask"].is_null() {
        params["trackTask"] = false.into();
    }
    if params["exactModel"].is_null() && params["model"].is_string() {
        params["exactModel"] = true.into();
    }
}
/// Before a `close_session`: end the session's work, when the Lookout started
/// it. Any other working session is still refused by the close itself. Whether
/// it was at work: the close then finds it ended already.
pub(super) async fn stop(client: &Client, id: &str) -> Result<bool> {
    let row = || client.call(methods::SESSIONS_SNAPSHOT, json!({"sessionId": id}));
    // A close of a session that is gone succeeds.
    let Ok(known) = row().await else {
        return Ok(false);
    };
    if known[REPORTS_TO_LOOKOUT] != true || agent_ops::validate_close(&known).is_ok() {
        return Ok(false);
    }
    let signal = json!({"sessionId": id, "signal": "SIGTERM"});
    client.call(methods::SESSIONS_SIGNAL, signal).await?;
    let deadline = Instant::now() + STOP_BUDGET;
    while !row()
        .await
        .map_or(true, |row| SessionRow::new(&row).ended())
    {
        ensure!(
            Instant::now() < deadline,
            "close_session: it was told to stop but is still running; try again shortly"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_assistants_tools_exist_and_are_short() {
        let tools = &super::super::catalogs()["operator"];
        let named = |name: &str| tools.iter().find(|tool| tool.name == name).cloned();
        for name in LOADED.iter().chain(&HIDDEN) {
            assert!(named(name).is_some(), "no tool {name}");
        }
        assert!(LOADED.iter().all(|name| offers(name)));
        let mut spawn = named("spawn_agent").unwrap();
        let whole = serde_json::to_string(&spawn).unwrap().len();
        present(&mut spawn);
        let shown = serde_json::to_value(&spawn).unwrap();
        // A property renamed in the catalog would silently vanish here.
        let properties = shown["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 9, "{properties:?}");
        assert!(shown.to_string().len() * 4 < whole, "{shown}");
        for name in ["send_message", "search_conversations", "close_session"] {
            let mut tool = named(name).unwrap();
            present(&mut tool);
            let shown = serde_json::to_value(&tool).unwrap();
            assert_eq!(shown["_meta"][ALWAYS_LOAD], true);
            let required = shown["inputSchema"]["required"].as_array().unwrap();
            for name in required {
                assert!(shown["inputSchema"]["properties"][name.as_str().unwrap()].is_object());
            }
        }
    }

    #[test]
    fn its_launches_are_plain_and_a_named_model_is_exact() {
        let mut params = json!({"message": "go", "model": "opus"});
        spawn_defaults(&mut params);
        assert_eq!(params["trackTask"], false);
        assert_eq!(params["exactModel"], true);
        let mut params = json!({"message": "go"});
        spawn_defaults(&mut params);
        assert!(params["exactModel"].is_null());
    }
}
