use super::*;

/// The kernel types adopted here must leave the snapshot wire exactly as
/// it was: same strings, same defaults for rows that omit the fields.
#[test]
fn kernel_provider_transport_and_mode_keep_the_wire() {
    let mut state = SessionState::new("s".into(), None);
    let json = crate::session::snapshot::SessionSnapshot::from_state(&state, None).to_value();
    assert_eq!(json["provider"], "claude");
    assert_eq!(json["transport"], "pty");
    assert_eq!(json["mode"], "unknown");

    state.provider = Provider::OpenCode;
    state.transport = Transport::Stream;
    let mut json = crate::session::snapshot::SessionSnapshot::from_state(&state, None).to_value();
    assert_eq!(json["provider"], "opencode");
    assert_eq!(json["transport"], "stream");

    // Old rows predate both fields: Claude over a PTY.
    let fields = json.as_object_mut().unwrap();
    fields.remove("provider");
    fields.remove("transport");
    let old: SessionState = serde_json::from_value(json).unwrap();
    assert_eq!(old.provider, Provider::Claude);
    assert_eq!(old.transport, Transport::Pty);

    for mode in [
        SessionMode::Unknown,
        SessionMode::Input,
        SessionMode::Responding,
        SessionMode::Approval,
        SessionMode::Question,
        SessionMode::Stopped,
    ] {
        let kernel = workspacer_kernel::SessionMode::from(mode);
        assert_eq!(
            serde_json::to_value(mode).unwrap(),
            serde_json::to_value(&kernel).unwrap()
        );
        assert_eq!(SessionMode::try_from(kernel), Ok(mode));
    }
    let newer = workspacer_kernel::SessionMode::from("compacting");
    assert_eq!(SessionMode::try_from(newer.clone()), Err(newer));
}

/// ABSURD NUMBERS, at the producer.
///
/// `context_used_pct` is rendered straight by the TUI, /m and remote.html,
/// and the desktop MULTIPLIES it by the window to derive a token count for
/// providers that report none. So an out-of-range percentage is not a
/// cosmetic oddity — it becomes a session claiming to hold many times what
/// it can. Clamped here, where the payload is read, rather than in each of
/// the four places that consume it.
#[test]
fn context_percentage_is_clamped_to_a_percentage() {
    let pct = |v: serde_json::Value| {
        StatusLine::from_claude_json(&serde_json::json!({ "context_window": v })).context_used_pct
    };
    assert_eq!(
        pct(serde_json::json!({ "used_percentage": 42.5 })),
        Some(42.5)
    );
    assert_eq!(
        pct(serde_json::json!({ "used_percentage": 4_300.0 })),
        Some(100.0),
        "a running total where a percentage was expected must not multiply the window by 43"
    );
    assert_eq!(
        pct(serde_json::json!({ "used_percentage": -5.0 })),
        Some(0.0)
    );
    // Non-finite is not a reading at all.
    assert_eq!(pct(serde_json::json!({ "used_percentage": "nope" })), None);
    assert_eq!(pct(serde_json::json!({})), None);
}

#[test]
fn claude_context_health_requires_a_direct_current_usage_and_window_pair() {
    let confirmed = StatusLine::from_claude_json(&serde_json::json!({
        "context_window": {
            "used_percentage": 60,
            "context_window_size": 200_000,
            "current_usage": {
                "input_tokens": 10,
                "cache_read_input_tokens": 119_990,
                "cache_creation_input_tokens": 0
            }
        }
    }));
    let health = confirmed.context_health.expect("runtime pair");
    assert_eq!(health.used_tokens, 120_000);
    assert_eq!(health.window_tokens, 200_000);
    assert_eq!(health.used_pct, 60.0);

    for raw in [
        // Real Claude pre-first-message shape: the field is explicit null.
        serde_json::json!({ "context_window": {
            "used_percentage": 0, "context_window_size": 200_000,
            "current_usage": null
        }}),
        // Also observed before the first confirmed model call. Empty is not
        // a trustworthy zero-token measurement.
        serde_json::json!({ "context_window": {
            "used_percentage": 0, "context_window_size": 200_000,
            "current_usage": {}
        }}),
        serde_json::json!({ "context_window": {
            "used_percentage": 60, "context_window_size": 200_000
        }}),
        serde_json::json!({ "context_window": {
            "used_percentage": 60,
            "current_usage": { "input_tokens": 120_000 }
        }}),
    ] {
        assert!(
            StatusLine::from_claude_json(&raw).context_health.is_none(),
            "a percentage-only or denominator-free display sample is not health evidence"
        );
    }
}

#[test]
fn process_local_context_epoch_is_not_serialized() {
    let mut state = SessionState::new("s".into(), Some("/tmp".into()));
    state.context_telemetry_epoch = 42;
    let wire = crate::session::snapshot::SessionSnapshot::from_state(&state, None).to_value();
    assert!(wire.get("context_telemetry_epoch").is_none());
    let restored: SessionState = serde_json::from_value(wire).unwrap();
    assert_eq!(restored.context_telemetry_epoch, 0);
}

#[test]
fn context_health_epoch_is_an_exact_production_scale_wire_string() {
    let epoch = 1_788_888_888_888_888_901u64;
    let health = ContextHealth {
        used_tokens: 1,
        window_tokens: 2,
        used_pct: 50.0,
        window_source: "runtime".into(),
        observed_at: OffsetDateTime::now_utc(),
        epoch,
        provider: "codex".into(),
    };
    let wire = serde_json::to_value(&health).unwrap();
    assert_eq!(wire["epoch"], epoch.to_string());
    let restored: ContextHealth = serde_json::from_value(wire).unwrap();
    assert_eq!(restored.epoch, epoch);
}

/// Claude never spells a window's length out, so the daemon stamps it from
/// the window's own name, and only for the windows that actually reported.
#[test]
fn claude_status_line_stamps_window_lengths_it_knows() {
    let sl = StatusLine::from_claude_json(&serde_json::json!({
        "rate_limits": {
            "five_hour": { "used_percentage": 11.0, "resets_at": 1787593199 },
            "seven_day": { "used_percentage": 2.0 }
        }
    }));
    assert_eq!(
        sl.five_hour_window_minutes,
        Some(CLAUDE_FIVE_HOUR_WINDOW_MINUTES)
    );
    assert_eq!(
        sl.seven_day_window_minutes,
        Some(CLAUDE_SEVEN_DAY_WINDOW_MINUTES)
    );
    // No monthly window in the payload, so nothing is claimed for it: not a
    // length, not a percentage.
    assert_eq!(sl.monthly_pct, None);
    assert_eq!(sl.monthly_window_minutes, None);
}

/// A statusLine with no rate_limits block at all (most accounts) must leave
/// every window untouched rather than stamping lengths onto empty slots.
#[test]
fn claude_status_line_without_windows_stamps_nothing() {
    let sl = StatusLine::from_claude_json(&serde_json::json!({
        "model": { "display_name": "Opus" }
    }));
    assert_eq!(sl.five_hour_window_minutes, None);
    assert_eq!(sl.seven_day_window_minutes, None);
    assert_eq!(sl.monthly_window_minutes, None);
}

/// Build a minimal HookEvent with an empty payload.
fn make_event(name: &str) -> HookEvent {
    HookEvent {
        event: name.to_string(),
        session_id: "test-session".to_string(),
        cwd: None,
        timestamp: None,
        payload: serde_json::Map::new(),
    }
}

/// Build a HookEvent with a pre-populated JSON payload.
fn make_event_with_payload(name: &str, payload: serde_json::Value) -> HookEvent {
    let map = match payload {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    HookEvent {
        event: name.to_string(),
        session_id: "test-session".to_string(),
        cwd: None,
        timestamp: None,
        payload: map,
    }
}

#[test]
fn compaction_hooks_bracket_the_compacting_flag() {
    let mut state = SessionState::new("s".into(), None);
    assert!(!state.compacting);
    assert_eq!(state.compaction_count, 0);

    state.apply(&make_event("PreCompact"));
    assert!(state.compacting, "PreCompact starts compaction");

    state.apply(&make_event("PostCompact"));
    assert!(!state.compacting, "PostCompact ends compaction");
    assert_eq!(state.compaction_count, 1);
    assert!(state.last_compact_at.is_some());
}

#[test]
fn is_archived_only_for_stopped_and_stale_sessions() {
    let base = 1_000_000_000i64;
    let mut state = SessionState::new("s".into(), None);
    state.updated_at = OffsetDateTime::from_unix_timestamp(base).unwrap();

    // Stopped but recently active → not archived.
    state.mode = SessionMode::Stopped;
    assert!(!state.is_archived(base + 60));
    // Stopped and idle past the window → archived.
    assert!(state.is_archived(base + ARCHIVE_AFTER_SECONDS + 1));
    // Live (any non-stopped mode) is never archived, however old.
    state.mode = SessionMode::Input;
    assert!(!state.is_archived(base + ARCHIVE_AFTER_SECONDS + 1));
}

/// Oldest first and each once, also where the first one known is not its own.
#[test]
fn a_session_keeps_the_transcripts_it_left_behind() {
    let mut state = SessionState::new("s1".into(), None);
    for to in ["s1", "s1", "a", "b", "a"] {
        state.goes_on_in(&format!("/p/{to}.jsonl"));
    }
    assert_eq!(state.transcript_path.as_deref(), Some("/p/a.jsonl"));
    assert_eq!(
        state.earlier_transcripts,
        ["/p/s1.jsonl", "/p/b.jsonl"].map(String::from)
    );

    let mut state = SessionState::new("s1".into(), None);
    for to in ["a", "b"] {
        state.goes_on_in(&format!("/p/{to}.jsonl"));
    }
    assert_eq!(state.earlier_transcripts, ["/p/a.jsonl"]);
}

#[test]
fn a_transcript_that_may_be_anothers_is_left_for_good_unless_the_session_is_in_it() {
    for (to, others) in [("s1", &[][..]), ("a", &["/p/s1.jsonl"])] {
        let mut state = SessionState::new("s1".into(), None);
        state.transcript_path = Some("/p/a.jsonl".into());
        state.earlier_transcripts = vec!["/p/s1.jsonl".into()];
        state.may_be_anothers = true;
        state.goes_on_in(&format!("/p/{to}.jsonl"));
        assert_eq!(state.earlier_transcripts, others);
        assert!(!state.may_be_anothers);
    }
}

#[test]
fn a_session_whose_hook_names_its_first_transcript_was_not_in_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let path = |id: &str| dir.path().join(format!("{id}.jsonl")).display().to_string();
    for (event, written, to, leaves, stays_in_doubt) in [
        ("UserPromptSubmit", true, "s1", true, false),
        // Claude writes it after the first message.
        ("UserPromptSubmit", false, "s1", true, false),
        ("SessionEnd", true, "s1", true, false),
        // It found no conversation to resume.
        ("SessionEnd", false, "s1", false, true),
        // It may come back from there.
        ("SessionStart", true, "s1", false, false),
        ("UserPromptSubmit", true, "a", false, false),
        ("UserPromptSubmit", true, "b", false, false),
    ] {
        let case = format!("{event} {written} {to}");
        let _ = std::fs::remove_file(path("s1"));
        if written {
            std::fs::write(path("s1"), "").unwrap();
        }
        let mut state = SessionState::new("s1".into(), None);
        state.transcript_path = Some(path("a"));
        state.earlier_transcripts = vec![path("s1")];
        state.may_be_anothers = true;
        state.apply(&HookEvent {
            event: event.into(),
            session_id: "s1".into(),
            cwd: None,
            timestamp: None,
            payload: [("transcript_path".into(), Value::String(path(to)))]
                .into_iter()
                .collect(),
        });
        assert_eq!(
            state.anothers_transcript,
            leaves.then(|| path("a")),
            "{case}"
        );
        assert_eq!(state.may_be_anothers, stays_in_doubt, "{case}");
        let now = if stays_in_doubt { "a" } else { to };
        assert_eq!(state.transcript_path, Some(path(now)), "{case}");
    }
}

#[test]
fn captures_transcript_path_from_hook() {
    let mut state = SessionState::new("spawn-uuid".into(), Some("/tmp".into()));
    let mut payload = serde_json::Map::new();
    payload.insert(
        "transcript_path".into(),
        Value::String("/home/u/.claude/projects/p/real-id.jsonl".into()),
    );
    let event = HookEvent {
        event: "SessionStart".into(),
        session_id: "claude-real-id".into(),
        cwd: Some("/tmp".into()),
        timestamp: None,
        payload,
    };
    state.apply(&event);
    assert_eq!(
        state.transcript_path.as_deref(),
        Some("/home/u/.claude/projects/p/real-id.jsonl")
    );
}

#[test]
fn empty_stopped_gates_only_unused_claude_sessions() {
    // Spawned but never prompted → empty once stopped.
    let mut s = SessionState::new("s".into(), Some("/w".into()));
    s.apply(&make_event("SessionStart"));
    assert!(!s.is_empty_stopped(), "not stopped yet");
    s.apply(&make_event("SessionEnd"));
    assert!(
        !s.is_empty_stopped(),
        "counts of zero are not proof: a stream session's were never counted"
    );
    s.never_written = true;
    assert!(
        s.is_empty_stopped(),
        "stopped, nothing recorded, and no transcript was ever written"
    );
    // Anything recorded outweighs a transcript that is gone.
    s.conversation_on_record = true;
    assert!(!s.is_empty_stopped());
    s.conversation_on_record = false;
    // A new life says nothing yet.
    s.apply(&make_event("SessionStart"));
    s.apply(&make_event("SessionEnd"));
    assert!(!s.is_empty_stopped());

    // One real prompt → no longer empty, even after it stops.
    let mut used = SessionState::new("u".into(), Some("/w".into()));
    used.apply(&make_event("UserPromptSubmit"));
    used.apply(&make_event("SessionEnd"));
    assert_eq!(used.user_prompts, 1);
    assert_eq!(used.previous_turn_ended_at, None, "its first turn");
    assert!(
        !used.is_empty_stopped(),
        "a prompted session is never empty"
    );

    // A tool call alone also counts as real use (guards against a prompt
    // event lost to a lagging persistence broadcast).
    let mut tooled = SessionState::new("t".into(), Some("/w".into()));
    tooled.tool_calls = 1;
    tooled.mode = SessionMode::Stopped;
    assert!(!tooled.is_empty_stopped());

    // Non-claude managed providers have no hook signal — never gate them.
    let mut codex = SessionState::new("c".into(), Some("/w".into()));
    codex.provider = "codex".into();
    codex.mode = SessionMode::Stopped;
    assert!(
        !codex.is_empty_stopped(),
        "codex/opencode/pi lack the prompt signal and must not be gated"
    );
}

// ------------------------------------------------------------------ //
// apply() — characterization tests for every event arm                //
// ------------------------------------------------------------------ //

/// The desktop, the web client and `/m` all read `pending` off this
/// struct's JSON. Privatising the field and adding the ownership
/// bookkeeping beside it must not have moved one byte of that wire shape:
/// the card still serialises as `pending`, and the bookkeeping is not
/// client state and must not leak.
#[test]
fn the_pending_card_still_serialises_under_its_own_name_and_nothing_else_does() {
    let mut state = SessionState::new("s".into(), None);
    state.park_pending(
        SessionMode::Approval,
        Pending::Approval {
            tool: Some("Bash".into()),
            summary: Some("ls".into()),
            raw: Value::Null,
        },
    );

    let wire = crate::session::snapshot::SessionSnapshot::from_state(&state, None).to_value();
    assert_eq!(wire["pending"]["kind"], "approval");
    assert_eq!(wire["pending"]["tool"], "Bash");
    assert!(
        wire.get("pending_owner").is_none() && wire.get("displaced_pending").is_none(),
        "slot bookkeeping must never reach a client: {wire}"
    );
    assert!(
        wire.get("pending_card").is_none(),
        "the field rename must not have leaked: {wire}"
    );
}

#[test]
fn apply_user_prompt_submit_sets_responding_clears_pending() {
    let mut state = SessionState::new("s".into(), None);
    // Precondition: put state in Approval to confirm the arm always overrides it.
    state.park_pending(
        SessionMode::Approval,
        Pending::Approval {
            tool: Some("Bash".into()),
            summary: None,
            raw: Value::Null,
        },
    );

    state.apply(&make_event("UserPromptSubmit"));

    assert_eq!(state.mode, SessionMode::Responding);
    assert!(state.pending().is_none());
    assert_eq!(state.last_event.as_deref(), Some("UserPromptSubmit"));
}

#[test]
fn apply_pre_tool_use_ask_user_question_sets_question_mode() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;

    let payload = serde_json::json!({
        "tool_name": "AskUserQuestion",
        "tool_input": {
            "questions": [
                {
                    "question": "Which approach?",
                    "options": [{"label": "A"}, {"label": "B"}]
                }
            ]
        }
    });
    state.apply(&make_event_with_payload("PreToolUse", payload));

    assert_eq!(state.mode, SessionMode::Question);
    assert!(state.pending().is_some());
    match state.pending().as_ref().unwrap() {
        Pending::Question { questions, .. } => {
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0].question, "Which approach?");
            assert_eq!(questions[0].options.len(), 2);
            assert_eq!(questions[0].options[0].label, "A");
        }
        other => panic!("expected Pending::Question, got {:?}", other),
    }
    // tool_calls counter incremented
    assert_eq!(state.tool_calls, 1);
}

#[test]
fn apply_pre_tool_use_ask_user_question_empty_questions_still_sets_question_mode() {
    let mut state = SessionState::new("s".into(), None);
    let payload = serde_json::json!({
        "tool_name": "AskUserQuestion",
        "tool_input": {}
    });
    state.apply(&make_event_with_payload("PreToolUse", payload));

    assert_eq!(state.mode, SessionMode::Question);
    match state.pending().as_ref().unwrap() {
        Pending::Question { questions, .. } => {
            assert!(questions.is_empty(), "no questions parsed from empty input");
        }
        other => panic!("expected Pending::Question, got {:?}", other),
    }
}

#[test]
fn apply_pre_tool_use_other_tool_sets_responding_when_not_blocked() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Input;

    let payload = serde_json::json!({ "tool_name": "Bash", "tool_input": {"command": "ls"} });
    state.apply(&make_event_with_payload("PreToolUse", payload));

    assert_eq!(state.mode, SessionMode::Responding);
    assert!(state.pending().is_none());
    assert_eq!(state.tool_calls, 1);
}

#[test]
fn apply_pre_tool_use_other_tool_does_not_override_approval() {
    // When mode is Approval, a non-AskUserQuestion PreToolUse must NOT change the mode.
    let mut state = SessionState::new("s".into(), None);
    state.park_pending(
        SessionMode::Approval,
        Pending::Approval {
            tool: Some("Write".into()),
            summary: Some("overwrite /etc/passwd".into()),
            raw: Value::Null,
        },
    );

    let payload = serde_json::json!({ "tool_name": "Read", "tool_input": {"file_path": "/x"} });
    state.apply(&make_event_with_payload("PreToolUse", payload));

    // Mode stays Approval; tool_calls still incremented.
    assert_eq!(state.mode, SessionMode::Approval);
    assert_eq!(state.tool_calls, 1);
}

#[test]
fn apply_pre_tool_use_other_tool_does_not_override_question() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Question;

    let payload = serde_json::json!({ "tool_name": "Bash", "tool_input": {} });
    state.apply(&make_event_with_payload("PreToolUse", payload));

    assert_eq!(state.mode, SessionMode::Question);
    assert_eq!(state.tool_calls, 1);
}

#[test]
fn apply_post_tool_use_sets_responding_clears_pending() {
    let mut state = SessionState::new("s".into(), None);
    state.park_pending(
        SessionMode::Approval,
        Pending::Approval {
            tool: Some("Bash".into()),
            summary: None,
            raw: Value::Null,
        },
    );

    state.apply(&make_event("PostToolUse"));

    assert_eq!(state.mode, SessionMode::Responding);
    assert!(state.pending().is_none());
}

#[test]
fn apply_post_tool_use_failure_also_sets_responding_clears_pending() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Question;
    state.apply(&make_event("PostToolUseFailure"));

    assert_eq!(state.mode, SessionMode::Responding);
    assert!(state.pending().is_none());
}

#[test]
fn apply_permission_request_sets_approval_mode_with_tool_and_summary() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;

    let payload = serde_json::json!({
        "tool_name": "Write",
        "summary": "Overwrite config file"
    });
    state.apply(&make_event_with_payload("PermissionRequest", payload));

    assert_eq!(state.mode, SessionMode::Approval);
    match state.pending().as_ref().unwrap() {
        Pending::Approval { tool, summary, raw } => {
            assert_eq!(tool.as_deref(), Some("Write"));
            assert_eq!(summary.as_deref(), Some("Overwrite config file"));
            // raw is the whole payload wrapped in an Object
            assert!(raw.is_object());
            assert_eq!(raw.get("tool_name").and_then(Value::as_str), Some("Write"));
        }
        other => panic!("expected Pending::Approval, got {:?}", other),
    }
}

#[test]
fn apply_permission_request_falls_back_to_message_field_for_summary() {
    let mut state = SessionState::new("s".into(), None);
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "message": "Run dangerous command"
    });
    state.apply(&make_event_with_payload("PermissionRequest", payload));

    assert_eq!(state.mode, SessionMode::Approval);
    match state.pending().as_ref().unwrap() {
        Pending::Approval { summary, .. } => {
            assert_eq!(summary.as_deref(), Some("Run dangerous command"));
        }
        other => panic!("expected Pending::Approval, got {:?}", other),
    }
}

#[test]
fn apply_permission_request_no_tool_name_yields_none_tool() {
    let mut state = SessionState::new("s".into(), None);
    let payload = serde_json::json!({ "summary": "something" });
    state.apply(&make_event_with_payload("PermissionRequest", payload));

    assert_eq!(state.mode, SessionMode::Approval);
    match state.pending().as_ref().unwrap() {
        Pending::Approval { tool, .. } => assert!(tool.is_none()),
        other => panic!("expected Pending::Approval, got {:?}", other),
    }
}

/// The claudemon half of `contracts/permission-request-hook-cases.json`
/// (the desktop half is `hookEventRouter.permissionRequestContract.test.ts`).
/// Two readers pick different fields off this one frame, so a CLI rename
/// must break a test rather than silently produce an unanswerable prompt.
#[test]
fn permission_request_contract_cases() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        #[serde(rename = "hookEventName")]
        hook_event_name: String,
        registerable: bool,
        cases: Vec<Case>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        payload: Value,
        claudemon: Expected,
    }
    #[derive(serde::Deserialize)]
    struct Expected {
        mode: SessionMode,
        #[serde(rename = "pendingKind")]
        pending_kind: String,
        tool: Option<String>,
        summary: Option<String>,
    }

    const FIXTURE: &str =
        include_str!("../../../../../contracts/permission-request-hook-cases.json");
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture parses");

    // The registration half: while this said `false` the hook was never
    // written into ~/.claude/settings.json and a PTY session's permission
    // prompt produced no approvable record at all.
    assert_eq!(
        fixture.hook_event_name,
        HookEventKind::PermissionRequest.as_str()
    );
    assert_eq!(
        fixture.registerable,
        HookEventKind::REGISTERABLE.contains(&HookEventKind::PermissionRequest),
        "contract and REGISTERABLE disagree about installing the PermissionRequest hook"
    );

    for case in &fixture.cases {
        let mut state = SessionState::new("s".into(), None);
        state.mode = SessionMode::Responding;
        state.apply(&make_event_with_payload(
            &fixture.hook_event_name,
            case.payload.clone(),
        ));

        assert_eq!(
            state.mode, case.claudemon.mode,
            "mode for case {:?}",
            case.name
        );
        match state.pending().as_ref() {
            Some(Pending::Approval { tool, summary, raw }) => {
                assert_eq!(
                    case.claudemon.pending_kind, "approval",
                    "case {:?}",
                    case.name
                );
                assert_eq!(
                    tool.as_deref(),
                    case.claudemon.tool.as_deref(),
                    "tool for case {:?}",
                    case.name
                );
                assert_eq!(
                    summary.as_deref(),
                    case.claudemon.summary.as_deref(),
                    "summary for case {:?}",
                    case.name
                );
                // `raw` is what a client renders from, so the payload must
                // survive the fold verbatim rather than being summarized away.
                assert_eq!(raw, &case.payload, "raw for case {:?}", case.name);
            }
            other => panic!(
                "expected Pending::Approval for case {:?}, got {:?}",
                case.name, other
            ),
        }
    }
}

#[test]
fn apply_subagent_start_sets_responding_when_not_blocked() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Input;
    state.apply(&make_event("SubagentStart"));
    assert_eq!(state.mode, SessionMode::Responding);
}

#[test]
fn apply_subagent_stop_sets_responding_when_not_blocked() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Input;
    state.apply(&make_event("SubagentStop"));
    assert_eq!(state.mode, SessionMode::Responding);
}

#[test]
fn apply_subagent_start_does_not_override_approval() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Approval;
    state.apply(&make_event("SubagentStart"));
    assert_eq!(state.mode, SessionMode::Approval);
}

#[test]
fn apply_subagent_stop_does_not_override_question() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Question;
    state.apply(&make_event("SubagentStop"));
    assert_eq!(state.mode, SessionMode::Question);
}

#[test]
fn stop_holds_responding_while_a_background_subagent_runs() {
    // Parent launches a background subagent, then its own turn ends (Stop)
    // while the subagent is still working — the session must NOT go idle.
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;
    state.apply(&make_event("SubagentStart"));
    assert_eq!(state.live_subagents, 1);

    state.apply(&make_event("Stop"));
    assert_eq!(state.mode, SessionMode::Responding);
    assert!(state.parent_turn_ended);

    // The real idle rides in on the trailing SubagentStop.
    state.apply(&make_event("SubagentStop"));
    assert_eq!(state.mode, SessionMode::Input);
    assert_eq!(state.live_subagents, 0);
    assert!(!state.parent_turn_ended);
}

#[test]
fn stop_idles_immediately_with_no_background_subagent() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;
    state.apply(&make_event("Stop"));
    assert_eq!(state.mode, SessionMode::Input);
    assert!(!state.parent_turn_ended);
}

#[test]
fn subagent_finishing_mid_turn_keeps_parent_responding() {
    // A subagent that completes while the parent is still streaming (no Stop
    // yet) must not idle the parent.
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;
    state.apply(&make_event("SubagentStart"));
    state.apply(&make_event("SubagentStop"));
    assert_eq!(state.mode, SessionMode::Responding);
    assert!(!state.parent_turn_ended);
}

#[test]
fn stop_waits_for_all_parallel_subagents_to_drain() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;
    state.apply(&make_event("SubagentStart"));
    state.apply(&make_event("SubagentStart"));
    state.apply(&make_event("Stop"));
    assert_eq!(state.mode, SessionMode::Responding);

    state.apply(&make_event("SubagentStop"));
    // One still running — stay busy.
    assert_eq!(state.mode, SessionMode::Responding);
    state.apply(&make_event("SubagentStop"));
    // Last one drained — now idle.
    assert_eq!(state.mode, SessionMode::Input);
}

#[test]
fn user_prompt_resets_pending_background_subagent_state() {
    let mut state = SessionState::new("s".into(), None);
    state.apply(&make_event("SubagentStart"));
    state.apply(&make_event("Stop"));
    assert!(state.parent_turn_ended);
    // A new turn supersedes any stuck background bookkeeping.
    state.apply(&make_event("UserPromptSubmit"));
    assert_eq!(state.live_subagents, 0);
    assert!(!state.parent_turn_ended);
    assert_eq!(state.mode, SessionMode::Responding);
}

#[test]
fn apply_stop_sets_input_clears_pending() {
    let mut state = SessionState::new("s".into(), None);
    state.park_pending(
        SessionMode::Responding,
        Pending::Approval {
            tool: None,
            summary: None,
            raw: Value::Null,
        },
    );

    state.apply(&make_event("Stop"));

    assert_eq!(state.mode, SessionMode::Input);
    assert!(state.pending().is_none());
}

#[test]
fn apply_session_end_sets_stopped_clears_pending() {
    let mut state = SessionState::new("s".into(), None);
    state.park_pending(
        SessionMode::Responding,
        Pending::Approval {
            tool: None,
            summary: None,
            raw: Value::Null,
        },
    );

    state.apply(&make_event("SessionEnd"));

    assert_eq!(state.mode, SessionMode::Stopped);
    assert!(state.pending().is_none());
}

#[test]
fn apply_notification_is_noop_for_mode() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Responding;
    state.apply(&make_event("Notification"));
    // Mode must not change; last_event should be updated.
    assert_eq!(state.mode, SessionMode::Responding);
    assert_eq!(state.last_event.as_deref(), Some("Notification"));
}

#[test]
fn apply_unknown_event_is_noop_for_mode() {
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Input;
    state.apply(&make_event("SomeFutureEvent"));
    assert_eq!(state.mode, SessionMode::Input);
    assert_eq!(state.last_event.as_deref(), Some("SomeFutureEvent"));
}

#[test]
fn apply_always_updates_last_event_and_updated_at() {
    let mut state = SessionState::new("s".into(), None);
    let before = state.updated_at;
    // Sleep a tiny bit isn't needed — we just confirm the field is set.
    state.apply(&make_event("Stop"));
    assert_eq!(state.last_event.as_deref(), Some("Stop"));
    // updated_at must be >= before (monotone).
    assert!(state.updated_at >= before);
}

#[test]
fn apply_sets_cwd_from_event_when_state_has_none() {
    let mut state = SessionState::new("s".into(), None);
    assert!(state.cwd.is_none());

    let mut event = make_event("Stop");
    event.cwd = Some("/project/dir".into());
    state.apply(&event);

    assert_eq!(state.cwd.as_deref(), Some("/project/dir"));
}

#[test]
fn apply_does_not_overwrite_existing_cwd() {
    let mut state = SessionState::new("s".into(), Some("/original".into()));

    let mut event = make_event("Stop");
    event.cwd = Some("/new".into());
    state.apply(&event);

    assert_eq!(state.cwd.as_deref(), Some("/original"));
}

#[test]
fn tool_calls_accumulate_across_pre_tool_use_events() {
    let mut state = SessionState::new("s".into(), None);
    for _ in 0..5 {
        let payload = serde_json::json!({ "tool_name": "Bash" });
        state.apply(&make_event_with_payload("PreToolUse", payload));
    }
    assert_eq!(state.tool_calls, 5);
}

#[test]
fn apply_pre_tool_use_without_tool_name_field_increments_counter_and_sets_responding() {
    // When tool_name is absent, the arm sees "" which is not "AskUserQuestion",
    // so it falls through to the else-if branch.
    let mut state = SessionState::new("s".into(), None);
    state.mode = SessionMode::Input;
    let payload = serde_json::json!({});
    state.apply(&make_event_with_payload("PreToolUse", payload));
    assert_eq!(state.tool_calls, 1);
    assert_eq!(state.mode, SessionMode::Responding);
}

// ------------------------------------------------------------------ //
// HookEventKind — serialization round-trip                            //
// ------------------------------------------------------------------ //

#[test]
fn plan_status_from_wire_maps_defensively() {
    assert_eq!(PlanStatus::from_wire("pending"), PlanStatus::Pending);
    assert_eq!(PlanStatus::from_wire("in_progress"), PlanStatus::InProgress);
    assert_eq!(PlanStatus::from_wire("completed"), PlanStatus::Completed);
    // Codex/alt spellings.
    assert_eq!(PlanStatus::from_wire("done"), PlanStatus::Completed);
    assert_eq!(PlanStatus::from_wire("in-progress"), PlanStatus::InProgress);
    assert_eq!(PlanStatus::from_wire("inProgress"), PlanStatus::InProgress);
    // Anything unrecognized falls back to Pending rather than being dropped.
    assert_eq!(PlanStatus::from_wire("garbage"), PlanStatus::Pending);
}

#[test]
fn plan_status_serializes_to_wire_vocabulary() {
    assert_eq!(
        serde_json::to_string(&PlanStatus::InProgress).unwrap(),
        "\"in_progress\""
    );
    assert_eq!(
        serde_json::to_string(&PlanStatus::Completed).unwrap(),
        "\"completed\""
    );
}

#[test]
fn plan_serializes_with_camelcase_wire_fields() {
    let plan = Plan {
        steps: vec![PlanStep {
            content: "do it".into(),
            status: PlanStatus::InProgress,
            active_form: Some("Doing it".into()),
        }],
        updated_at: Some("2026-07-04T10:00:00Z".into()),
    };
    let v = serde_json::to_value(&plan).unwrap();
    assert_eq!(v["updatedAt"], "2026-07-04T10:00:00Z");
    assert_eq!(v["steps"][0]["content"], "do it");
    assert_eq!(v["steps"][0]["status"], "in_progress");
    assert_eq!(v["steps"][0]["activeForm"], "Doing it");
}

#[test]
fn hook_event_kind_serializes_to_pascal_case_strings() {
    let cases: &[(HookEventKind, &str)] = &[
        (HookEventKind::SessionStart, "\"SessionStart\""),
        (HookEventKind::SessionEnd, "\"SessionEnd\""),
        (HookEventKind::UserPromptSubmit, "\"UserPromptSubmit\""),
        (HookEventKind::PreToolUse, "\"PreToolUse\""),
        (HookEventKind::PostToolUse, "\"PostToolUse\""),
        (HookEventKind::PostToolUseFailure, "\"PostToolUseFailure\""),
        (HookEventKind::Notification, "\"Notification\""),
        (HookEventKind::Stop, "\"Stop\""),
        (HookEventKind::SubagentStart, "\"SubagentStart\""),
        (HookEventKind::SubagentStop, "\"SubagentStop\""),
        (HookEventKind::PermissionRequest, "\"PermissionRequest\""),
        (HookEventKind::Elicitation, "\"Elicitation\""),
    ];
    for (variant, expected_json) in cases {
        let serialized = serde_json::to_string(variant).unwrap();
        assert_eq!(
            &serialized, expected_json,
            "wrong serialization for {variant:?}"
        );
        // Also verify round-trip deserialization.
        let deserialized: HookEventKind = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, *variant, "round-trip failed for {variant:?}");
    }
}

#[test]
fn hook_event_kind_as_str_matches_serde() {
    let all = [
        HookEventKind::SessionStart,
        HookEventKind::SessionEnd,
        HookEventKind::UserPromptSubmit,
        HookEventKind::PreToolUse,
        HookEventKind::PostToolUse,
        HookEventKind::PostToolUseFailure,
        HookEventKind::Notification,
        HookEventKind::Stop,
        HookEventKind::SubagentStart,
        HookEventKind::SubagentStop,
        HookEventKind::PermissionRequest,
        HookEventKind::Elicitation,
    ];
    for variant in all {
        let serde_str = serde_json::to_string(&variant).unwrap();
        // serde produces a quoted string; strip the quotes.
        let unquoted = serde_str.trim_matches('"');
        assert_eq!(
            variant.as_str(),
            unquoted,
            "as_str() diverges from serde for {variant:?}"
        );
    }
}

#[test]
fn pending_question_accepts_both_multi_select_spellings() {
    // The AskUserQuestion tool input spells it camelCase; clients read the
    // serialized snake_case form.
    let camel: PendingQuestion = serde_json::from_value(serde_json::json!({
        "question": "Pick several", "multiSelect": true,
        "options": [{ "label": "a" }]
    }))
    .unwrap();
    assert!(camel.multi_select);
    let snake: PendingQuestion = serde_json::from_value(serde_json::json!({
        "question": "Pick several", "multi_select": true,
        "options": [{ "label": "a" }]
    }))
    .unwrap();
    assert!(snake.multi_select);
    assert!(serde_json::to_value(&camel)
        .unwrap()
        .get("multi_select")
        .and_then(serde_json::Value::as_bool)
        .unwrap());
}

/// THE SYMLINK ATTRIBUTION HAZARD, proved rather than asserted.
///
/// Workspacer's "Add Claude Account" gives a second login its own config
/// root but shares memories and transcripts by symlinking
/// `<root>/projects` at the primary `~/.claude/projects`. So both accounts
/// write their JSONL into ONE physical directory, and the ONLY thing that
/// distinguishes them is the un-resolved path string the CLI happened to
/// use. This test builds that exact layout on disk — a real symlink, not a
/// mocked one — and shows both halves:
///
///   1. the fallback source IS lossy under canonicalization. A resolved
///      path from the `work` account names the PRIMARY root. No error, no
///      signal: the two accounts' usage merges and nothing says so.
///   2. attribution nevertheless survives, because the spawn-recorded
///      `config_root` never came from a path.
///
/// Assertion (2) is the regression guard, and it FAILS on the previous
/// implementation: `claude_config_root` read only `transcript_path`, so
/// handed the canonicalized path it returned the primary root — silently
/// billing the `work` account's tokens to the default account.
#[cfg(unix)]
#[test]
fn account_attribution_survives_a_canonicalized_transcript_path() {
    let base = std::env::temp_dir().join(format!(
        "wks-symlink-attr-{}-{:?}",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_dir_all(&base);
    let primary = base.join(".claude");
    let shared_projects = primary.join("projects").join("-home-u-work");
    let work_root = primary.join("accounts").join("work");
    std::fs::create_dir_all(&shared_projects).unwrap();
    std::fs::create_dir_all(&work_root).unwrap();
    // The hazard itself: the profile's `projects` IS the primary's.
    std::os::unix::fs::symlink(primary.join("projects"), work_root.join("projects")).unwrap();
    let transcript = work_root
        .join("projects")
        .join("-home-u-work")
        .join("abc.jsonl");
    std::fs::write(&transcript, "").unwrap();

    let as_spelled = transcript.to_string_lossy().into_owned();
    let resolved = std::fs::canonicalize(&transcript)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // The symlink really did collapse the two roots into one directory.
    assert_ne!(
        as_spelled, resolved,
        "fixture must actually traverse a symlink"
    );

    // (1) The fallback source, on each spelling of the SAME file.
    let root_of = |p: &str| {
        super::super::account_usage::normalize_root(
            &super::super::account_usage::root_from_transcript(p).unwrap(),
        )
    };
    assert_eq!(
        root_of(&as_spelled),
        work_root.to_string_lossy(),
        "un-resolved, the path still names the account that wrote it",
    );
    assert_eq!(
        root_of(&resolved),
        primary.to_string_lossy(),
        "RESOLVED, the same file names the PRIMARY account — this is the \
             silent merge, and it is why the transcript path cannot be the \
             only source of attribution",
    );

    // (2) The regression guard. Same canonicalized path, but the session
    // remembers what it was spawned with.
    let mut merged = SessionState::new("s-merged".into(), None);
    merged.transcript_path = Some(resolved.clone());
    assert_eq!(
        merged.claude_config_root(),
        primary.to_string_lossy(),
        "without the spawn stamp there is nothing left to attribute with",
    );

    let mut stamped = SessionState::new("s-stamped".into(), None);
    stamped.transcript_path = Some(resolved);
    stamped.config_root = Some(work_root.to_string_lossy().into_owned());
    assert_eq!(
        stamped.claude_config_root(),
        work_root.to_string_lossy(),
        "the spawn-recorded root wins over any path, resolved or not",
    );

    let _ = std::fs::remove_dir_all(&base);
}

/// The spawn env is the attribution source, and "no CLAUDE_CONFIG_DIR" is
/// a real answer (the default account) rather than an absent one.
#[test]
fn spawn_env_names_the_account() {
    use std::collections::HashMap;
    let root_from_spawn_env = super::super::account_usage::root_from_spawn_env;
    assert_eq!(root_from_spawn_env(&HashMap::new()), "");
    let mut env = HashMap::new();
    env.insert("CLAUDE_CONFIG_DIR".to_string(), "  ".to_string());
    assert_eq!(root_from_spawn_env(&env), "", "blank is not a root");
    env.insert(
        "CLAUDE_CONFIG_DIR".to_string(),
        "/home/u/.claude/accounts/work/".to_string(),
    );
    assert_eq!(
        root_from_spawn_env(&env),
        "/home/u/.claude/accounts/work",
        "trailing separator trimmed, so it keys the same as the poller's",
    );
}
