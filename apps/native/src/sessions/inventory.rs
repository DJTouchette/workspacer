//! A session's provider inventories as the row reports them: the skills its
//! CLI can load and the workflow runs it started. Decoded (bounded, each
//! text cut to 512 characters) in `wire::dto::session`; a field the row
//! sent as anything but text reads as absent.

/// One skill the provider reports (`statusLine.capabilities.inventory.skills`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skill {
    pub name: Option<String>,
    pub description: Option<String>,
    /// Where it was loaded from (`user`, `project`, a plugin...).
    pub origin: Option<String>,
    pub path: Option<String>,
}

/// One workflow run the session started (`workflows`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowRun {
    pub run_id: Option<String>,
    /// The tool call that started it.
    pub tool_use_id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
}
