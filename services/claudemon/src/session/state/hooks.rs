//! Inbound hook events and the hook names claudemon handles.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

/// Every hook event name that claudemon handles (or is registered for).
///
/// The serialized form is PascalCase — identical to the string literals that
/// were previously used in `match event.event.as_str()` arms.  Adding a new
/// variant here is the single source of truth; `HOOK_EVENTS` in `init.rs`
/// derives the registration list from this enum via `REGISTERABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HookEventKind {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    Notification,
    Stop,
    /// A turn that ended on an API error; fired instead of `Stop`.
    StopFailure,
    SubagentStart,
    SubagentStop,
    PreCompact,
    PostCompact,
    PermissionRequest,
    /// An MCP server asked the user for input (`elicitation/create`). The
    /// hook router answers it for a Workspacer PTY session (see
    /// `daemon::hook`); the state machine itself does nothing with it.
    Elicitation,
}

impl HookEventKind {
    /// Serialized (wire) name for this variant — identical to what serde would
    /// produce, but available at runtime without an allocating round-trip.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::Notification => "Notification",
            Self::Stop => "Stop",
            Self::StopFailure => "StopFailure",
            Self::SubagentStart => "SubagentStart",
            Self::SubagentStop => "SubagentStop",
            Self::PreCompact => "PreCompact",
            Self::PostCompact => "PostCompact",
            Self::PermissionRequest => "PermissionRequest",
            Self::Elicitation => "Elicitation",
        }
    }

    /// The subset of variants that map to real Claude Code hook event names
    /// and must be registered in `~/.claude/settings.json`.
    ///
    /// `PostToolUseFailure` is NOT a real registerable hook — it is an internal
    /// variant only.
    ///
    /// `PermissionRequest` IS real (verified on CLI 2.1.237: registering it
    /// fires the command once per permission prompt, in step with the
    /// `can_use_tool` control requests the stream driver sees). It used to be
    /// excluded here as "forward-compat only", which meant `claudemon init`
    /// never installed it — and since it is the ONLY event that can set
    /// `SessionMode::Approval` for a PTY session (see `apply` below), a PTY
    /// agent's permission prompt produced no approvable record at all. The
    /// wire shapes — and this registration flag — are pinned in
    /// `contracts/permission-request-hook-cases.json`, read by
    /// `permission_request_contract_cases` below and by the desktop's
    /// `permissionRequestContract.test.ts`, so a CLI wording change breaks a
    /// test instead of approvals.
    pub const REGISTERABLE: &'static [HookEventKind] = &[
        Self::SessionStart,
        Self::SessionEnd,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::PermissionRequest,
        Self::Notification,
        Self::Stop,
        Self::StopFailure,
        Self::SubagentStart,
        Self::SubagentStop,
        Self::PreCompact,
        Self::PostCompact,
        Self::Elicitation,
    ];
}

/// Raw inbound hook event. Common fields are typed; everything else lives
/// in `payload` so we don't have to track Claude Code's hook schema lock-step.
///
/// Real Claude Code hooks emit `hook_event_name`; our own synthetic events
/// and curl-based tests use `event`. Accept both.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookEvent {
    #[serde(alias = "hook_event_name")]
    pub event: String,
    pub session_id: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub timestamp: Option<OffsetDateTime>,
    #[serde(flatten)]
    pub payload: serde_json::Map<String, Value>,
}
