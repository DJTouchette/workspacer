//! [`SessionSnapshot`]: the published, client-facing projection of a
//! session (domain-model §4 "Snapshot DTO", glossary "Snapshot").
//!
//! [`SessionState`] is the engine's state machine. It used to be published by
//! serializing it directly, so its serde attributes were the wire contract and
//! any field added to the state machine leaked onto the wire. This DTO is the
//! only thing the daemon publishes now: `GET /sessions` (both the default and
//! `state_only` rows), `GET /sessions/:id`, the `/events` `session.update`
//! frame and therefore the embedded client, which dispatches through the same
//! router. `SessionState` no longer implements `Serialize`.
//!
//! The JSON shape is unchanged from the direct serialization, byte for byte
//! (`contracts/schemas/session-snapshot-cases.json` was captured before the split and
//! is replayed by `daemon::api::sessions`), and is described by
//! `contracts/schemas/session-snapshot.schema.json`.
//!
//! Field order here follows the old struct, but it is not what fixes key
//! order on the wire: every publishing route goes through
//! [`serde_json::to_value`], whose map is sorted (claudemon does not enable
//! `preserve_order`). Publish through [`SessionSnapshot::to_value`] to keep
//! that property.
//!
//! Nested value objects (`Pending`, `StatusLine`, `Plan`, `SubagentInfo`,
//! `BackgroundTask`, the Codex extras, `ModelSelection`, `ProviderStatus`,
//! `EngineLease`, `PromptCache`, `Usage`) are borrowed and keep their own
//! serde: they were built as wire shapes and have no state-machine
//! bookkeeping beyond their own `#[serde(skip)]` fields.

use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;
use workspacer_kernel::{ProjectPath, Provider, SessionId, SessionMode, Transport};

use super::background_tasks::BackgroundTask;
use super::codex_controls::{CodexGoal, WindowsSandboxStatus};
use super::prompt_cache::PromptCache;
use super::provider_status::ProviderStatus;
use super::slash_commands::SlashCommand;
use super::state::{Pending, Plan, SessionState, StatusLine, SubagentInfo, TurnEnd};
use super::usage::Usage;
use super::windows::ModelSelection;
use crate::execution::EngineLease;

/// One published session row. See the module docs.
///
/// Optional-ness and omission rules are part of the contract: a key that is
/// `null` today (`cwd`, `pending`, `last_event`, `transcript_path`) is always
/// present, and every `skip_serializing_if` key is absent until known.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSnapshot<'a> {
    /// Host-owned execution identity; absent on old peers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_engine: Option<&'a EngineLease>,
    pub session_id: SessionId,
    /// The directory the Provider CLI runs in: the kernel's Project path.
    /// Always present, `null` until known.
    pub cwd: Option<ProjectPath>,
    pub mode: SessionMode,
    /// The single displayed card. Always present, `null` when there is none.
    /// The displaced card and its owner are never published.
    pub pending: Option<&'a Pending>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub tool_calls: u64,
    pub user_prompts: u64,
    /// `true` on a stopped Claude session proven never used
    /// ([`SessionState::is_empty_stopped`]): there is nothing to resume.
    /// Omitted otherwise, which is no claim that it was used.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub never_written: bool,
    pub last_event: Option<&'a str>,
    pub transcript_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_root: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_line: Option<&'a StatusLine>,
    pub provider: Provider,
    pub transport: Transport,
    /// `true` when nothing recorded the transport and `transport` is only the
    /// default. Omitted otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub transport_assumed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<&'a Plan>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<&'a SubagentInfo>,
    /// The agents of its Claude workflow runs, which no client is to take for
    /// its own subagents. Their chats open the same way.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workflow_agents: Vec<&'a SubagentInfo>,
    pub compacting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_compact_at: Option<i64>,
    pub compaction_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resting_until: Option<i64>,
    /// See [`SessionState::previous_turn_ended_at`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_turn_ended_at: Option<i64>,
    /// See [`SessionState::last_turn`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn: Option<&'a TurnEnd>,
    /// See [`SessionState::surfaced_at`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surfaced_at: Option<i64>,
    /// See [`SessionState::quiet_since`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<i64>,
    /// See [`SessionState::interrupt_unanswered`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt_unanswered: Option<i64>,
    pub background_tasks: u32,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub background_task_list: &'a [BackgroundTask],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<&'a CodexGoal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_sandbox: Option<&'a WindowsSandboxStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collaboration_mode: Option<&'a str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub slash_commands: &'a [SlashCommand],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_selection: Option<&'a ModelSelection>,
    /// `message_receipts`, `mcp_servers`, `active_hooks`, `fast_mode`,
    /// `fast_mode_disabled_reason`, `resume_refused`, `start_failed`,
    /// `prompt_suggestion` as top-level keys.
    #[serde(flatten)]
    pub provider_status: &'a ProviderStatus,
    /// The window `usage.context_limit` resolved to, from the same owner
    /// resolver. Present only when a usage fold was supplied and resolved one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_context_window: Option<u64>,
    /// When the prompt cache expires (see [`super::prompt_cache::derive`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache: Option<PromptCache>,
    /// The transcript-derived usage fold. REST rows only; the event stream
    /// and `state_only` rows never carry it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<&'a Usage>,
    /// `true` when `ready_usage` was asked for and this session's transcript
    /// still has to be read: `usage` and what derives from it are not known
    /// yet, and `GET /sessions/:id` reads it. Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub usage_pending: bool,
    /// Stopped and idle past the archive window. REST list/get rows only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

impl<'a> SessionSnapshot<'a> {
    /// Project `state`. With `usage` (the fold `usage_for_session` produced
    /// for this state), also publish what is derived from it:
    /// `resolved_context_window` and `prompt_cache`. The fold itself is only
    /// published by [`Self::with_usage`].
    pub fn from_state(state: &'a SessionState, usage: Option<&Usage>) -> Self {
        let (workflow_agents, subagents) = { state.subagents.iter() }
            .partition(|child: &&SubagentInfo| child.workflow_run.is_some());
        Self {
            execution_engine: state.execution_engine.as_ref(),
            session_id: SessionId::from(&state.session_id),
            cwd: state.cwd.as_deref().map(ProjectPath::from),
            mode: state.mode.into(),
            pending: state.pending(),
            started_at: state.started_at,
            updated_at: state.updated_at,
            tool_calls: state.tool_calls,
            user_prompts: state.user_prompts,
            never_written: state.is_empty_stopped(),
            last_event: state.last_event.as_deref(),
            transcript_path: state.transcript_path.as_deref(),
            config_root: state.config_root.as_deref(),
            status_line: state.status_line.as_ref(),
            provider: state.provider.clone(),
            transport: state.transport.clone(),
            transport_assumed: state.transport_assumed,
            permission_mode: state.permission_mode.as_deref(),
            stop_reason: state.stop_reason.as_deref(),
            plan: state.plan.as_ref(),
            subagents,
            workflow_agents,
            compacting: state.compacting,
            last_compact_at: state.last_compact_at,
            compaction_count: state.compaction_count,
            resting_until: state.resting_until,
            previous_turn_ended_at: state.previous_turn_ended_at,
            last_turn: state.last_turn.as_ref(),
            surfaced_at: state.surfaced_at,
            quiet_since: state.quiet_since,
            interrupt_unanswered: state.interrupt_unanswered,
            background_tasks: state.background_tasks,
            background_task_list: &state.background_task_list,
            goal: state.goal.as_ref(),
            thread_name: state.thread_name.as_deref(),
            windows_sandbox: state.windows_sandbox.as_ref(),
            collaboration_mode: state.collaboration_mode.as_deref(),
            slash_commands: &state.slash_commands,
            requested_model: state.requested_model.as_deref(),
            requested_selection: state.requested_selection.as_ref(),
            provider_status: &state.provider_status,
            resolved_context_window: usage.and_then(|u| u.context_limit),
            prompt_cache: usage.and_then(|u| super::prompt_cache::derive(state, u)),
            usage: None,
            usage_pending: false,
            archived: None,
        }
    }

    /// Also publish the usage fold as `usage`.
    pub fn with_usage(mut self, usage: &'a Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Say that the usage fold is still to be read.
    pub fn with_usage_pending(mut self) -> Self {
        self.usage_pending = true;
        self
    }

    /// Also publish the `archived` flag.
    pub fn with_archived(mut self, archived: bool) -> Self {
        self.archived = Some(archived);
        self
    }

    /// The snapshot as the JSON value every route publishes. Going through a
    /// `Value` sorts the keys, which is the published key order.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The `/events` `session.update` frame: which session changed, the hook or
/// driver event that changed it, and its snapshot (no `usage`/`archived`).
#[derive(Debug, Clone, Serialize)]
pub struct SessionUpdateFrame<'a> {
    pub session_id: &'a str,
    pub event: &'a str,
    pub state: SessionSnapshot<'a>,
}

#[cfg(test)]
mod schema;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::snapshot_cases;

    /// Each `SessionState` field is either published under the same name or
    /// deliberately internal. A new state field fails here until it is
    /// classified, so the wire never grows by accident.
    #[test]
    fn every_state_field_is_published_or_declared_internal() {
        const INTERNAL: &[&str] = &[
            "pending_card", // published as `pending`
            "pending_owner",
            "displaced_pending",
            "rested_at",
            "replaying",
            "reading_back",
            "compact_asked",
            "turn_continues",
            "card_opened",
            "turn",
            "first_prompt",
            "earlier_transcripts",
            "may_be_anothers",
            "anothers_transcript",
            "conversation_on_record",
            "looked_at",
            "live_subagents",
            "cut_off_agents",
            "parent_turn_ended",
            "heard_at",
            "model_selection_epoch",
            "model_telemetry_epoch",
            "context_telemetry_epoch",
            "pending_model_confirmation",
            "model_confirmation_suppressions_remaining",
            "context_display_confirmation_pending",
            "last_api_request",
            "provider_status", // flattened
        ];
        let source = include_str!("state/mod.rs");
        let start = source.find("pub struct SessionState {").unwrap();
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let snapshot = include_str!("snapshot.rs");
        let dto = &snapshot[snapshot.find("pub struct SessionSnapshot<'a> {").unwrap()..];
        let dto = &dto[..dto.find("\n}\n").unwrap()];
        let mut seen = 0;
        for line in body.lines().map(str::trim) {
            if line.starts_with("//") || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("pub ").unwrap_or(line);
            let Some((name, _)) = line.split_once(": ") else {
                continue;
            };
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                continue;
            }
            seen += 1;
            assert!(
                INTERNAL.contains(&name) || dto.contains(&format!("pub {name}: ")),
                "SessionState::{name} is neither on SessionSnapshot nor declared internal"
            );
        }
        assert!(seen >= 40, "parsed only {seen} SessionState fields");
    }

    /// The snapshot carries no state-machine bookkeeping.
    #[test]
    fn internal_fields_never_reach_the_wire() {
        for case in snapshot_cases::all() {
            let value = SessionSnapshot::from_state(&case.state, Some(&case.usage)).to_value();
            let text = value.to_string();
            for key in [
                "pending_owner",
                "displaced_pending",
                "live_subagents",
                "parent_turn_ended",
                "model_selection_epoch",
                "model_telemetry_epoch",
                "context_telemetry_epoch",
                "pending_model_confirmation",
                "model_confirmation_suppressions_remaining",
                "context_display_confirmation_pending",
                "last_api_request",
                "context_health_updated",
                "peak_context",
                "last_request",
                "claude_session",
            ] {
                assert!(
                    !text.contains(&format!("\"{key}\"")),
                    "{}: {key}",
                    case.name
                );
            }
        }
    }

    /// The kernel enums at the boundary keep the engine's spellings.
    #[test]
    fn kernel_types_keep_the_engine_wire() {
        let mut state = SessionState::new("s".into(), None);
        let value = SessionSnapshot::from_state(&state, None).to_value();
        assert_eq!(value["provider"], "claude");
        assert_eq!(value["transport"], "pty");
        assert_eq!(value["mode"], "unknown");
        assert_eq!(value["session_id"], "s");
        assert_eq!(value["cwd"], serde_json::Value::Null);
        state.cwd = Some("/code/app".into());
        state.provider = Provider::from("future-agent");
        state.transport = Transport::Stream;
        state.mode = crate::session::SessionMode::Question;
        let value = SessionSnapshot::from_state(&state, None).to_value();
        assert_eq!(value["provider"], "future-agent");
        assert_eq!(value["transport"], "stream");
        assert_eq!(value["mode"], "question");
        assert_eq!(value["cwd"], "/code/app");
    }
}
