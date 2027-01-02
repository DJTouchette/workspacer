//! Test-only corpus of session states for the published-snapshot goldens
//! (`contracts/schemas/session-snapshot-cases.json`).
//!
//! Each case is a [`SessionState`] built through the same write paths the
//! engine uses (the pending funnel included), plus what a route adds around
//! it: the transcript-derived `usage`, the `archived` flag and which surface
//! publishes it. Times are fixed so the goldens are byte-stable.

use serde_json::{json, Value};
use time::OffsetDateTime;

use super::prompt_cache::RequestObservation;
use super::state::{
    Pending, PendingOption, PendingOwner, PendingQuestion, PendingWrite, Provider, SessionMode,
    SessionState, Transport, TurnEnd, TurnOutcome,
};
use super::usage::Usage;

/// Which route shape a case is published through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    /// `GET /sessions/:id` and the default `GET /sessions` row: the snapshot
    /// plus `usage` and `archived`.
    Get,
    /// `GET /sessions?state_only=true`: the bare state plus `archived`, no
    /// transcript-derived extras.
    StateOnly,
    /// `GET /sessions?ready_usage=true` for a session whose transcript is
    /// still to be read: the `state_only` row marked `usage_pending`.
    UsagePending,
    /// `/events` `session.update`: `{session_id, event, state}` where `state`
    /// is the snapshot without `usage`/`archived`.
    Update,
}

impl Surface {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Surface::Get => "get",
            Surface::StateOnly => "state_only",
            Surface::UsagePending => "usage_pending",
            Surface::Update => "update",
        }
    }
}

pub(crate) struct Case {
    pub name: &'static str,
    pub surface: Surface,
    pub state: SessionState,
    /// What `usage_for_session` would have folded; `Get` only. `Update`
    /// computes its own (no transcript, so it is deterministic).
    pub usage: Usage,
    pub archived: bool,
}

const T0: i64 = 1_790_000_000;

fn at(unix: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(unix).unwrap()
}

fn base(id: &str, provider: Provider) -> SessionState {
    let mut s = SessionState::new(id.into(), Some("/work/project".into()));
    s.started_at = at(T0);
    s.updated_at = at(T0 + 90);
    s.provider = provider;
    s
}

fn case(name: &'static str, state: SessionState) -> Case {
    Case {
        name,
        surface: Surface::Get,
        state,
        usage: Usage::default(),
        archived: false,
    }
}

fn usage(value: Value) -> Usage {
    serde_json::from_value(value).unwrap()
}

fn park(s: &mut SessionState, owner: PendingOwner, mode: SessionMode, pending: Pending) {
    assert!(s.write_pending(mode, PendingWrite::Park(owner, pending)));
}

fn approval(id: &str) -> Pending {
    Pending::Approval {
        tool: Some("Bash".into()),
        summary: Some("Run the tests".into()),
        raw: json!({
            "pending_id": id,
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test" },
            "permission_suggestions": [{ "type": "addRules", "behavior": "allow" }]
        }),
    }
}

fn question(id: &str) -> Pending {
    Pending::Question {
        questions: vec![
            PendingQuestion {
                question: "Which database?".into(),
                header: Some("Storage".into()),
                multi_select: false,
                options: vec![
                    PendingOption {
                        label: "SQLite".into(),
                        description: Some("Embedded".into()),
                    },
                    PendingOption {
                        label: "Postgres".into(),
                        description: None,
                    },
                ],
                secret: false,
                elicitation: None,
            },
            PendingQuestion {
                question: "Which features?".into(),
                header: None,
                multi_select: true,
                options: vec![PendingOption {
                    label: "Search".into(),
                    description: None,
                }],
                secret: false,
                elicitation: None,
            },
        ],
        raw: json!({ "pending_id": id, "tool_name": "AskUserQuestion" }),
    }
}

fn status_line() -> super::state::StatusLine {
    let mut line: super::state::StatusLine = serde_json::from_value(json!({
        "model_display": "Opus",
        "effort": "high",
        "context_used_pct": 12.5,
        "context_window_size": 1_000_000,
        "context_health": {
            "used_tokens": 125_000,
            "window_tokens": 1_000_000,
            "used_pct": 12.5,
            "window_source": "runtime",
            "observed_at": "2026-09-21T10:00:00Z",
            "epoch": "1788888888888888901",
            "provider": "claude"
        },
        "total_input_tokens": 400_000,
        "total_output_tokens": 12_000,
        "cached_input_tokens": 300_000,
        "cost_usd": 4.25,
        "five_hour_pct": 41.0,
        "five_hour_resets_at": T0 + 3_600,
        "five_hour_window_minutes": 300,
        "seven_day_pct": 12.0,
        "seven_day_resets_at": T0 + 86_400,
        "seven_day_window_minutes": 10_080,
        "monthly_pct": 3.5,
        "monthly_resets_at": T0 + 1_000_000,
        "monthly_window_minutes": 43_200,
        "rate_limit_warning": "approaching 5h limit",
        "overage_out_of_credits": false,
        "capabilities": {
            "fast_mode": true,
            "output_style": "default",
            "api_key_source": "none",
            "mcp_servers": 2,
            "skills": 3,
            "plugins": 1,
            "agents": 4,
            "memory_files": 2,
            "inventory": {
                "mcp_servers": [{ "name": "rivet", "status": "connected" }],
                "skills": [{ "name": "review", "path": "/skills/review", "source": "project",
                            "description": "Review code", "bytes": 1200, "est_tokens": 300 }],
                "tools": ["Bash", "Read"],
                "slash_commands": ["compact"],
                "claude_code_version": "2.1.237"
            }
        },
        "received_at": "2026-09-21T10:00:05Z"
    }))
    .unwrap();
    // Process-local; must never reach the wire.
    line.context_health_updated = true;
    line
}

/// The corpus. Names are stable keys into the golden file.
pub(crate) fn all() -> Vec<Case> {
    let mut cases = Vec::new();

    // Every engine mode, on an otherwise default row.
    for (name, mode) in [
        ("mode_unknown", SessionMode::Unknown),
        ("mode_input", SessionMode::Input),
        ("mode_responding", SessionMode::Responding),
        ("mode_approval_without_card", SessionMode::Approval),
        ("mode_question_without_card", SessionMode::Question),
        ("mode_stopped", SessionMode::Stopped),
    ] {
        let mut s = base(name, Provider::Claude);
        s.mode = mode;
        cases.push(case(name, s));
    }

    // A fresh row exactly as `SessionState::new` leaves it (no cwd).
    {
        let mut s = SessionState::new("fresh".into(), None);
        s.started_at = at(T0);
        s.updated_at = at(T0);
        cases.push(case("fresh_default_row", s));
    }

    // Every known provider and both transports, plus an id this build does
    // not know (a newer engine's provider round-trips verbatim).
    for (name, provider, transport) in [
        ("provider_codex", Provider::Codex, Transport::Pty),
        ("provider_copilot", Provider::Copilot, Transport::Pty),
        (
            "provider_antigravity",
            Provider::Antigravity,
            Transport::Pty,
        ),
        ("provider_pi", Provider::Pi, Transport::Pty),
        ("provider_opencode", Provider::OpenCode, Transport::Pty),
        ("provider_acp", Provider::Acp, Transport::Stream),
        (
            "provider_claude_stream",
            Provider::Claude,
            Transport::Stream,
        ),
        (
            "provider_unknown",
            Provider::from("future-agent"),
            Transport::Stream,
        ),
    ] {
        let mut s = base(name, provider);
        s.transport = transport;
        s.mode = SessionMode::Input;
        cases.push(case(name, s));
    }

    // A rich Claude row: status line, model selection, usage-derived window
    // and prompt cache, execution engine, counters and provider status.
    {
        let mut s = base("claude_rich", Provider::Claude);
        s.transport = Transport::Stream;
        s.mode = SessionMode::Responding;
        s.execution_engine = Some(crate::execution::EngineLease {
            engine: Default::default(),
            generation: 7,
            readiness: "ready".into(),
        });
        s.tool_calls = 42;
        s.user_prompts = 5;
        s.last_event = Some("PostToolUse".into());
        s.transcript_path = Some("/home/u/.claude/projects/p/claude_rich.jsonl".into());
        s.config_root = Some("/home/u/.claude/accounts/work".into());
        s.status_line = Some(status_line());
        s.permission_mode = Some("acceptEdits".into());
        s.compacting = true;
        s.last_compact_at = Some(T0 + 30);
        s.compaction_count = 2;
        s.background_tasks = 2;
        s.subagents = serde_json::from_value(json!([
            {
                "id": "a1", "type": "Explore", "status": "running",
                "startedAt": 1_790_000_010_000i64, "toolUseId": "toolu_2"
            },
            {
                "id": "a2", "type": "workflow-subagent", "status": "complete",
                "startedAt": 1_790_000_011_000i64, "completedAt": 1_790_000_012_000i64,
                "description": "review:api", "workflowRun": "wf_1a2b3c4d-5e6",
                "workflowPhase": "Review"
            }
        ]))
        .unwrap();
        s.background_task_list = serde_json::from_value(json!([
            {
                "id": "task-1", "taskType": "local_bash", "status": "running",
                "description": "Run the dev server", "startedAt": 1_790_000_010_000i64,
                "toolUseId": "toolu_1", "summary": "listening on :3000",
                "lastToolName": "Bash", "hasOutput": true,
                "redirectFile": "dev.log", "command": "npm run dev > dev.log",
                "ambient": true
            },
            {
                "id": "task-2", "taskType": "local_agent", "status": "completed",
                "startedAt": 1_790_000_020_000i64, "endedAt": 1_790_000_080_000i64,
                "subagentType": "explorer", "workflowName": "review",
                "error": "partial", "usage": { "totalTokens": 5000, "toolUses": 9, "durationMs": 60000 },
                "ownedBySubagent": true, "subagentId": "task-2", "hasOutput": false
            }
        ]))
        .unwrap();
        s.slash_commands = serde_json::from_value(json!([
            { "name": "compact", "insert": "/compact", "description": "Compact context", "kind": "command" },
            { "name": "plugin:skill", "insert": "/plugin:skill", "kind": "skill" }
        ]))
        .unwrap();
        let selection = super::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        s.requested_model = Some(selection.legacy_model.clone());
        s.requested_selection = Some(selection.selection);
        s.last_api_request = Some(RequestObservation {
            at_ms: (T0 + 80) * 1000,
            message_id: Some("msg_1".into()),
            ttl_seconds: Some(3600),
            context_tokens: 125_000,
            model: Some("claude-opus-4-5".into()),
        });
        s.provider_status = serde_json::from_value(json!({
            "message_receipts": [{ "uuid": "u1", "state": "started", "at": 5 }],
            "mcp_servers": [
                { "name": "rivet", "status": "connected" },
                { "name": "broken", "status": "failed", "error": "ENOENT" }
            ],
            "active_hooks": [{ "id": "h", "name": "Stop", "event": "Stop", "started_at": 7 }],
            "fast_mode": "off",
            "fast_mode_disabled_reason": "free"
        }))
        .unwrap();
        // Internal bookkeeping that must stay off the wire.
        s.live_subagents = 3;
        s.parent_turn_ended = true;
        s.model_selection_epoch = 4;
        s.model_telemetry_epoch = 3;
        s.context_telemetry_epoch = 9;
        s.pending_model_confirmation = s.requested_selection.clone();
        s.model_confirmation_suppressions_remaining = 2;
        s.context_display_confirmation_pending = true;
        let mut c = case("claude_rich", s);
        c.usage = usage(json!({
            "model": "claude-opus-4-5",
            "context_tokens": 125_000,
            "context_limit": 1_000_000,
            "cost_usd": 4.25,
            "cache": { "fresh": 1000, "write": 24_000, "read": 100_000 }
        }));
        cases.push(c);
    }

    // The same rich row on the other surfaces.
    {
        let rich = cases.iter().find(|c| c.name == "claude_rich").unwrap();
        let (state, usage) = (rich.state.clone(), rich.usage.clone());
        let mut c = case("claude_rich_state_only", state.clone());
        c.surface = Surface::StateOnly;
        c.usage = usage;
        cases.push(c);
        let mut c = case("claude_rich_usage_pending", state.clone());
        c.surface = Surface::UsagePending;
        cases.push(c);
        let mut c = case("claude_rich_update", state);
        c.surface = Surface::Update;
        cases.push(c);
    }

    // A resume the CLI found no conversation for, after it exited.
    {
        let mut s = base("claude_resume_refused", Provider::Claude);
        s.transport = Transport::Stream;
        s.mode = SessionMode::Stopped;
        s.provider_status.resume_refused = true;
        cases.push(case("claude_resume_refused", s));
    }

    // A new session whose CLI exited before it wrote anything.
    {
        let mut s = base("claude_start_failed", Provider::Claude);
        s.transport = Transport::Stream;
        s.mode = SessionMode::Stopped;
        s.user_prompts = 1;
        s.never_written = true;
        s.provider_status.start_failed = Some("error: unknown option".into());
        cases.push(case("claude_start_failed", s));
    }

    // A turn waiting to send a failed API request again.
    {
        let mut s = base("claude_api_retry", Provider::Claude);
        s.transport = Transport::Stream;
        s.mode = SessionMode::Responding;
        s.user_prompts = 1;
        s.provider_status.api_retry = Some(crate::session::provider_status::ApiRetry {
            attempt: 3,
            max_retries: 10,
            retry_at: 1_790_000_000_000,
            status: Some(529),
            error: Some("overloaded".into()),
        });
        cases.push(case("claude_api_retry", s));
    }

    // At rest, with the next prompt the CLI suggests.
    {
        let mut s = base("claude_prompt_suggestion", Provider::Claude);
        s.transport = Transport::Stream;
        s.user_prompts = 1;
        s.provider_status
            .suggest_prompt("sug-1", "run the tests again");
        cases.push(case("claude_prompt_suggestion", s));
    }

    // A session whose process ended although nobody here ended it.
    {
        let mut s = base("claude_stopped_by_signal", Provider::Claude);
        s.transport = Transport::Stream;
        s.mode = SessionMode::Stopped;
        s.user_prompts = 1;
        s.provider_status.exit_reason = Some("it was stopped by signal 9".into());
        cases.push(case("claude_stopped_by_signal", s));
    }

    // A prompt-cache picture folded from the transcript only (no live frame),
    // with no reported TTL: estimated.
    {
        let mut s = base("claude_transcript_cache", Provider::Claude);
        s.mode = SessionMode::Input;
        let mut c = case("claude_transcript_cache", s);
        c.usage = usage(json!({
            "model": "claude-sonnet-4-5",
            "context_tokens": 50_000,
            "context_limit": 200_000,
            "cost_usd": 0.5
        }));
        c.usage.last_request = Some(RequestObservation {
            at_ms: (T0 + 60) * 1000,
            message_id: None,
            ttl_seconds: None,
            context_tokens: 50_000,
            model: None,
        });
        cases.push(c);
    }

    // Pending approval, on the card.
    {
        let mut s = base("pending_approval", Provider::Claude);
        park(
            &mut s,
            PendingOwner::Primary,
            SessionMode::Approval,
            approval("perm-1"),
        );
        cases.push(case("pending_approval", s));
    }

    // Pending multi-question card.
    {
        let mut s = base("pending_question", Provider::Claude);
        park(
            &mut s,
            PendingOwner::Primary,
            SessionMode::Question,
            question("ask-1"),
        );
        cases.push(case("pending_question", s));
    }

    // MCP elicitation mapped onto a secret question.
    {
        let mut s = base("pending_elicitation", Provider::Codex);
        s.transport = Transport::Stream;
        park(
            &mut s,
            PendingOwner::Primary,
            SessionMode::Question,
            Pending::Question {
                questions: vec![PendingQuestion {
                    question: "API token for the tracker".into(),
                    header: Some("tracker".into()),
                    multi_select: false,
                    options: vec![],
                    secret: true,
                    elicitation: Some("tracker-mcp".into()),
                }],
                raw: json!({ "pending_id": "elicit-1", "server": "tracker-mcp" }),
            },
        );
        cases.push(case("pending_elicitation", s));
    }

    // The ask shim's question displaced the driver's approval: only the card
    // on top is published, never the displaced one or its owner.
    {
        let mut s = base("pending_displaced", Provider::Codex);
        park(
            &mut s,
            PendingOwner::Primary,
            SessionMode::Approval,
            approval("perm-2"),
        );
        park(
            &mut s,
            PendingOwner::Ask,
            SessionMode::Question,
            question("ask-2"),
        );
        cases.push(case("pending_displaced", s));
    }

    // A pending card on the event stream.
    {
        let mut s = base("pending_approval_update", Provider::Claude);
        park(
            &mut s,
            PendingOwner::Primary,
            SessionMode::Approval,
            approval("perm-3"),
        );
        let mut c = case("pending_approval_update", s);
        c.surface = Surface::Update;
        cases.push(c);
    }

    // Codex extras: plan, subagents, goal, thread name, Windows sandbox,
    // collaboration mode, effort, live prompt cache with pricing.
    {
        let mut s = base("codex_extras", Provider::Codex);
        s.mode = SessionMode::Responding;
        // Persistent mode resting between checks (`sleep` item in flight).
        s.resting_until = Some((T0 + 120) * 1000);
        s.previous_turn_ended_at = Some((T0 + 30) * 1000);
        s.plan = serde_json::from_value(json!({
            "steps": [
                { "content": "explore", "status": "completed" },
                { "content": "build", "status": "in_progress", "activeForm": "Building" },
                { "content": "ship", "status": "pending" }
            ],
            "updatedAt": "2026-07-04T10:00:00Z"
        }))
        .unwrap();
        s.subagents = serde_json::from_value(json!([
            {
                "id": "sub-1", "type": "explorer", "status": "running", "startedAt": T0 + 5,
                "description": "Map the repo", "toolUseId": "call_1", "model": "gpt-5-codex",
                "lastToolName": "shell", "lastToolSummary": "rg -n foo", "tokens": 1200,
                "costUSD": 0.02, "toolCalls": 4
            },
            { "id": "sub-2", "type": "worker", "status": "complete", "startedAt": T0 + 6, "completedAt": T0 + 60 }
        ]))
        .unwrap();
        s.goal = serde_json::from_value(json!({
            "objective": "Ship the snapshot DTO", "status": "active",
            "tokenBudget": 100_000, "tokensUsed": 2_500, "timeUsedSeconds": 120
        }))
        .unwrap();
        s.thread_name = Some("Snapshot DTO".into());
        s.windows_sandbox = serde_json::from_value(json!({
            "ready": false, "status": "notConfigured", "detail": "run setup"
        }))
        .unwrap();
        s.collaboration_mode = Some("plan".into());
        s.requested_model = Some("gpt-5-codex".into());
        s.status_line = Some(
            serde_json::from_value(json!({
                "model_display": "gpt-5-codex", "effort": "medium",
                "context_window_size": 272_000, "context_usage_state": "waiting_for_runtime_usage"
            }))
            .unwrap(),
        );
        s.last_api_request = Some(RequestObservation {
            at_ms: 1_000_000,
            message_id: None,
            ttl_seconds: None,
            context_tokens: 120_000,
            model: Some("gpt-5-codex".into()),
        });
        let mut c = case("codex_extras", s);
        c.usage = usage(json!({ "model": "gpt-5-codex", "context_tokens": 120_000,
                                "context_limit": 272_000, "cost_usd": 1.5 }));
        cases.push(c);
    }

    // Codex with a goal but no plan and an unpriced model: prompt cache
    // without costs.
    {
        let mut s = base("codex_unpriced_cache", Provider::Codex);
        s.mode = SessionMode::Input;
        s.last_api_request = Some(RequestObservation {
            at_ms: 2_000_000,
            message_id: None,
            ttl_seconds: None,
            context_tokens: 10_000,
            model: Some("some-private-model".into()),
        });
        cases.push(case("codex_unpriced_cache", s));
    }

    // Stopped by idle shutdown, archived, with an empty MCP server list
    // (`Some(vec![])` is a confirmed "no servers").
    {
        let mut s = base("stopped_idle_archived", Provider::Claude);
        s.mode = SessionMode::Stopped;
        s.stop_reason = Some("idle".into());
        s.last_turn = Some(TurnEnd {
            outcome: TurnOutcome::Limit,
            reason: Some("You've hit your session limit · resets 3pm".into()),
            reply: None,
            at: (T0 + 40) * 1000,
        });
        s.provider_status.mcp_servers = Some(vec![]);
        let mut c = case("stopped_idle_archived", s);
        c.archived = true;
        cases.push(c);
    }

    // Mid-turn, silent for minutes, and deaf to the interrupt since.
    {
        let mut s = base("silent_turn", Provider::Claude);
        s.mode = SessionMode::Responding;
        s.surfaced_at = Some((T0 + 30) * 1000);
        s.quiet_since = Some((T0 + 40) * 1000);
        s.interrupt_unanswered = Some((T0 + 400) * 1000);
        cases.push(case("silent_turn", s));
    }

    // Finished, with the first words of its reply.
    {
        let mut s = base("finished_reply", Provider::Claude);
        s.last_turn = Some(TurnEnd {
            outcome: TurnOutcome::Finished,
            reason: None,
            reply: Some("Both tests pass now.".into()),
            at: (T0 + 40) * 1000,
        });
        cases.push(case("finished_reply", s));
    }

    // Stopped without ever being used, as the engine proved.
    {
        let mut s = base("stopped_never_used", Provider::Claude);
        s.mode = SessionMode::Stopped;
        s.transport = Transport::Stream;
        s.never_written = true;
        cases.push(case("stopped_never_used", s));
    }

    // Restored from a row that never recorded its transport.
    {
        let mut s = base("transport_not_recorded", Provider::Claude);
        s.mode = SessionMode::Stopped;
        s.transport_assumed = true;
        cases.push(case("transport_not_recorded", s));
    }

    // A canonical selection without a resolved window (unknown model).
    {
        let mut s = base("selection_without_window", Provider::OpenCode);
        s.mode = SessionMode::Input;
        s.requested_model = Some("anthropic/claude-sonnet".into());
        s.requested_selection = Some(super::windows::ModelSelection {
            model: "anthropic/claude-sonnet".into(),
            context_window: None,
        });
        cases.push(case("selection_without_window", s));
    }

    cases
}
