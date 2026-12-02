//! The agent's plan / checklist.

use serde::{Deserialize, Serialize};

/// The agent's current plan / checklist, surfaced as first-class session state.
///
/// A single last-write-wins snapshot: whenever the agent rewrites its plan
/// (Claude Code's `TodoWrite`, Codex's `update_plan` / todo list), the whole
/// plan is replaced. Both the live SSE delta and a resync replay carry it (as a
/// `plan` conversation item), so clients keep the newest one they see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
    /// When the plan was last rewritten, in the same RFC3339 format the
    /// conversation items carry. Absent when the source event has no timestamp.
    #[serde(rename = "updatedAt", default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// One step of a [`Plan`]. Mirrors a Claude Code `TodoWrite` todo
/// (`content` / `status` / `activeForm`); Codex plan steps map onto the same
/// shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub content: String,
    pub status: PlanStatus,
    /// Present-tense label shown while the step is in progress (Claude's
    /// `activeForm`). Absent for providers that don't supply one.
    #[serde(
        rename = "activeForm",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub active_form: Option<String>,
}

/// Lifecycle of a [`PlanStep`]. Serializes to the wire vocabulary shared by
/// Claude's `TodoWrite` and Codex's plan tool (`pending` / `in_progress` /
/// `completed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

impl PlanStatus {
    /// Map a raw status string onto the enum, defensively — any unrecognized
    /// value (or a provider that spells "done" instead of "completed") lands on
    /// a sane default rather than being dropped. Aligns with the status
    /// vocabulary `transcript::summarize_todos` already recognizes.
    pub fn from_wire(s: &str) -> Self {
        match s {
            "in_progress" | "inprogress" | "in-progress" | "inProgress" => Self::InProgress,
            "completed" | "complete" | "done" => Self::Completed,
            _ => Self::Pending,
        }
    }
}
