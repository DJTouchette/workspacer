//! Provider-neutral subagent rows.

use serde::{Deserialize, Serialize};

/// Provider-neutral subagent row surfaced on session snapshots. Claude hooks
/// and confined transcript artifacts enrich this same daemon-owned shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub agent_type: String,
    pub status: SubagentStatus,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, rename = "costUSD", skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    /// The run of a Claude workflow it is an agent of (`wf_…`), and the phase
    /// of that. Such rows go out as `workflow_agents`, apart from the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_phase: Option<String>,
}

impl SubagentInfo {
    /// One at work, of which nothing more is known.
    pub fn new(id: &str, agent_type: &str, started_at: i64) -> Self {
        Self {
            id: id.into(),
            agent_type: agent_type.into(),
            status: SubagentStatus::Running,
            started_at,
            completed_at: None,
            description: None,
            tool_use_id: None,
            model: None,
            last_tool_name: None,
            last_tool_summary: None,
            tokens: None,
            cost_usd: None,
            tool_calls: None,
            workflow_run: None,
            workflow_phase: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentUpdate {
    pub id: String,
    pub agent_type: Option<String>,
    pub status: SubagentStatus,
    pub description: Option<String>,
    pub tool_use_id: Option<String>,
    pub model: Option<String>,
    pub last_tool_name: Option<String>,
    pub last_tool_summary: Option<String>,
}
