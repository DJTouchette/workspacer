use super::*;

use super::models::{
    cached_or_fetch, model_cache_get, model_cache_put, ModelCacheEntry, MODEL_CACHE,
    MODEL_CACHE_TTL,
};
use crate::session::conversation::{ConversationItem, ErrorScope};
use crate::session::state::{
    Capabilities, Pending, PendingOwner, PendingWrite, Plan, PlanStatus, PlanStep, SessionMode,
    StatusLine,
};
use crate::session::{ConversationStore, SessionStore};

/// A window's length is data, not a convention: a Codex primary window is
/// bucketed into the 5h slot at anything up to 12h, so the slot's name says
/// nothing about how long the window actually is. The reported figure has to
/// ride through, or a 90-minute window gets labelled "5 hours" downstream.
#[test]
fn codex_windows_carry_their_reported_length() {
    let snap = serde_json::json!({
        "primary": { "usedPercent": 40.0, "windowDurationMins": 90, "resetsAt": 1783121345 },
        "secondary": { "usedPercent": 3.0, "windowDurationMins": 10080, "resetsAt": 1783708145 }
    });
    let AgentUpdate::RateLimits {
        five_hour_window_minutes,
        seven_day_window_minutes,
        monthly_window_minutes,
        monthly_pct,
        ..
    } = rate_limits_from(&snap).expect("windows parse")
    else {
        panic!("expected RateLimits");
    };
    assert_eq!(five_hour_window_minutes, Some(90));
    assert_eq!(seven_day_window_minutes, Some(10_080));
    // Codex has no monthly window at all. Nothing may be invented for it:
    // an absent window must stay absent rather than become a 0% meter.
    assert_eq!(monthly_pct, None);
    assert_eq!(monthly_window_minutes, None);
}

/// A window the provider reports without a duration keeps `None`, so the
/// client falls back to the slot's own name instead of a guessed length.
#[test]
fn codex_window_without_a_duration_reports_none() {
    let snap = serde_json::json!({
        "primary": { "usedPercent": 12.0, "resetsAt": 1783121345 }
    });
    let AgentUpdate::RateLimits {
        five_hour_pct,
        five_hour_window_minutes,
        ..
    } = rate_limits_from(&snap).expect("windows parse")
    else {
        panic!("expected RateLimits");
    };
    assert_eq!(five_hour_pct, Some(12.0));
    assert_eq!(five_hour_window_minutes, None);
}

#[test]
fn model_cache_ttl_and_stale_fallback() {
    let key = "test-provider:test-bin-abc123"; // unique: MODEL_CACHE is global
    let models = vec![ModelInfo {
        id: "m1".into(),
        label: "M1".into(),
        default: true,
        effort_levels: vec![],
        default_effort: None,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    }];

    // Fresh entry is served both as a fresh hit and as last-known-good.
    model_cache_put(key, &models);
    assert!(
        model_cache_get(key, Some(MODEL_CACHE_TTL)).is_some(),
        "fresh hit"
    );
    assert!(model_cache_get(key, None).is_some(), "any-age hit");

    // An entry older than the TTL is NOT a fresh hit, but IS still available
    // as the stale fallback (what we serve when a live query fails).
    if let Some(old) = std::time::Instant::now().checked_sub(MODEL_CACHE_TTL * 2) {
        MODEL_CACHE.lock().unwrap().insert(
            key.into(),
            ModelCacheEntry {
                at: Some(old),
                models,
            },
        );
        assert!(
            model_cache_get(key, Some(MODEL_CACHE_TTL)).is_none(),
            "stale is not a fresh hit"
        );
        assert!(
            model_cache_get(key, None).is_some(),
            "stale still served as last-known-good"
        );
    }

    // Unknown key → nothing cached.
    assert!(model_cache_get("test-provider:never-seen", None).is_none());
}

#[tokio::test]
async fn a_stale_model_list_is_served_at_once_and_refreshed_behind() {
    let key = "test-provider:stale-while-refresh";
    let model = |id: &str| ModelInfo {
        id: id.into(),
        label: id.into(),
        default: false,
        effort_levels: Vec::new(),
        default_effort: None,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    };
    // A list read back from disk: known, but never fresh.
    MODEL_CACHE.lock().unwrap().insert(
        key.into(),
        ModelCacheEntry {
            at: None,
            models: vec![model("old")],
        },
    );
    let (release, gate) = tokio::sync::oneshot::channel::<()>();
    let (done, finished) = tokio::sync::oneshot::channel::<()>();
    let served = cached_or_refresh(key.into(), async move {
        let _ = gate.await;
        let _ = done.send(());
        Ok(vec![model("new")])
    })
    .await
    .unwrap();
    assert_eq!(
        served[0].id, "old",
        "the picker never waits on a known list"
    );
    release.send(()).unwrap();
    finished.await.unwrap();
    for _ in 0..100 {
        if model_cache_get(key, Some(MODEL_CACHE_TTL)).is_some_and(|m| m[0].id == "new") {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the background refresh never landed");
}

#[tokio::test]
async fn concurrent_model_cache_misses_share_success_and_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for succeeds in [true, false] {
        let calls = AtomicUsize::new(0);
        let key = format!("test-provider:concurrent-{succeeds}");
        let fetch = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            // Both requests must enter the same in-flight group.
            tokio::task::yield_now().await;
            if succeeds {
                Ok(Vec::new())
            } else {
                anyhow::bail!("offline")
            }
        };
        let (a, b) = tokio::join!(
            cached_or_fetch(key.clone(), fetch()),
            cached_or_fetch(key.clone(), fetch())
        );
        assert_eq!(a.is_ok(), succeeds);
        assert_eq!(b.is_ok(), succeeds);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if !succeeds {
            assert!(
                cached_or_fetch(key, async { Ok(Vec::new()) }).await.is_ok(),
                "failure must not poison later retries"
            );
        }
    }
}

#[tokio::test]
async fn cancelled_model_fetch_releases_waiters_and_other_keys_are_independent() {
    let key = "test-provider:cancelled-query".to_owned();
    let (started, ready) = tokio::sync::oneshot::channel();
    let first_key = key.clone();
    let first = tokio::spawn(async move {
        cached_or_fetch(first_key, async {
            let _ = started.send(());
            std::future::pending().await
        })
        .await
    });
    ready.await.unwrap();
    assert!(
        cached_or_fetch("test-provider:independent".into(), async { Ok(Vec::new()) })
            .await
            .is_ok()
    );
    first.abort();
    let _ = first.await;
    assert!(tokio::time::timeout(
        std::time::Duration::from_secs(1),
        cached_or_fetch(key, async { Ok(Vec::new()) })
    )
    .await
    .unwrap()
    .is_ok());
}

#[test]
fn status_line_sets_only_known_fields() {
    let mut acc = UsageAcc::new();
    acc.merge(
        Some("m".into()),
        Some(10),
        Some(2),
        None,
        Some(0.5),
        None,
        None,
    );
    let sl = acc.status_line();
    assert_eq!(sl.model_display.as_deref(), Some("m"));
    assert_eq!(sl.total_input_tokens, Some(10));
    assert_eq!(sl.total_output_tokens, Some(2));
    assert_eq!(sl.cost_usd, Some(0.5));
    // Unknown model + no reported window → no context meter.
    assert!(sl.context_used_pct.is_none());
    assert!(sl.received_at.is_some());
}

#[test]
fn status_line_estimates_cost_only_when_opted_in() {
    // Codex-shaped: cumulative tokens, no native cost, known model.
    // 2M input (1M cached) + 1M output on gpt-5-codex = 1.25 + 0.125 + 10.
    let mut acc = UsageAcc::new();
    acc.merge(
        Some("gpt-5-codex".into()),
        Some(2_000_000),
        Some(1_000_000),
        Some(1_000_000),
        None,
        None,
        None,
    );
    // Not opted in (Claude-style adapters) → no invented figure.
    assert!(acc.status_line().cost_usd.is_none());
    acc.estimate_costs();
    assert!((acc.status_line().cost_usd.unwrap() - 11.375).abs() < 1e-9);
    // A native cost, once it exists, always wins over the estimate.
    acc.merge(None, None, None, None, Some(2.0), None, None);
    assert_eq!(acc.status_line().cost_usd, Some(2.0));
}

/// Moving to a model with a price does not price what an unpriced one used.
#[test]
fn an_unpriced_model_leaves_the_session_without_an_estimate() {
    let mut acc = UsageAcc::new();
    acc.estimate_costs();
    let mut turn = |model: &str, input| {
        acc.merge(
            Some(model.into()),
            Some(input),
            Some(0),
            None,
            None,
            None,
            None,
        );
        acc.status_line().cost_usd
    };
    assert!(turn("gpt-5-codex", 1_000_000).is_some());
    assert_eq!(turn("gpt-5.6", 2_000_000), None);
    assert_eq!(turn("gpt-5-codex", 3_000_000), None);

    // Nor does resuming it on one, whose totals include that use.
    let mut resumed = UsageAcc::new();
    resumed.estimate_costs();
    resumed.counted_under(["gpt-5-codex".into(), "gpt-5.6".into()]);
    let (model, input) = (Some("gpt-5-codex".into()), Some(3_000_000));
    resumed.merge(model, input, Some(0), None, None, None, None);
    assert_eq!(resumed.status_line().cost_usd, None);
}

#[test]
fn status_line_synthesizes_rate_limit_warning_from_windows() {
    // Providers that never send an explicit warning (Codex) get one
    // synthesized once a window crosses 80% — highest window wins — and
    // it clears when the windows roll back under.
    let mut acc = UsageAcc::new();
    acc.merge_rate_limits(
        WindowReading {
            pct: Some(45.0),
            ..Default::default()
        },
        WindowReading {
            pct: Some(60.0),
            ..Default::default()
        },
        WindowReading::default(),
    );
    assert!(acc.status_line().rate_limit_warning.is_none());
    acc.merge_rate_limits(
        WindowReading {
            pct: Some(85.0),
            ..Default::default()
        },
        WindowReading {
            pct: Some(91.0),
            ..Default::default()
        },
        WindowReading::default(),
    );
    assert_eq!(
        acc.status_line().rate_limit_warning.as_deref(),
        Some("You're close to your 7-day usage limit — 91% used")
    );
    acc.merge_rate_limits(
        WindowReading {
            pct: Some(3.0),
            ..Default::default()
        },
        WindowReading {
            pct: Some(12.0),
            ..Default::default()
        },
        WindowReading::default(),
    );
    assert!(acc.status_line().rate_limit_warning.is_none());
    // An explicit provider warning always wins over the synthesized one.
    acc.merge_rate_limit_status(Some("explicit".into()), None);
    assert_eq!(
        acc.status_line().rate_limit_warning.as_deref(),
        Some("explicit")
    );
}

#[test]
fn rate_limit_reading_without_utilization_still_lands() {
    // Claude's `rate_limit_event` can carry only `resetsAt` (no
    // `utilization`) — the reset time must reach the status line anyway,
    // and a later pct-only reading must not clobber it.
    let mut acc = UsageAcc::new();
    acc.merge_rate_limits(
        WindowReading {
            resets_at: Some(1_783_314_600),
            ..Default::default()
        },
        WindowReading::default(),
        WindowReading::default(),
    );
    acc.merge_rate_limits(
        WindowReading {
            pct: Some(19.0),
            ..Default::default()
        },
        WindowReading::default(),
        WindowReading::default(),
    );
    let sl = acc.status_line();
    assert_eq!(sl.five_hour_resets_at, Some(1_783_314_600));
    assert_eq!(sl.five_hour_pct, Some(19.0));
    assert!(sl.seven_day_pct.is_none());
}

#[test]
fn monthly_overage_window_reaches_status_line() {
    // The `overage` window is a distinct bucket — it must not land in the
    // 5h/7d fields, and its reset time must survive a later pct-only read.
    let mut acc = UsageAcc::new();
    acc.merge_rate_limits(
        WindowReading::default(),
        WindowReading::default(),
        WindowReading {
            pct: Some(42.0),
            resets_at: Some(1_785_000_000),
            ..Default::default()
        },
    );
    acc.merge_rate_limits(
        WindowReading {
            pct: Some(19.0),
            ..Default::default()
        },
        WindowReading::default(),
        WindowReading::default(),
    );
    let sl = acc.status_line();
    assert_eq!(sl.monthly_pct, Some(42.0));
    assert_eq!(sl.monthly_resets_at, Some(1_785_000_000));
    assert_eq!(sl.five_hour_pct, Some(19.0));
}

#[test]
fn status_line_computes_context_pct_from_reported_window() {
    let mut acc = UsageAcc::new();
    acc.merge(
        None,
        Some(10),
        Some(2),
        None,
        None,
        Some(50_000),
        Some(200_000),
    );
    let sl = acc.status_line();
    assert_eq!(sl.context_window_size, Some(200_000));
    assert!((sl.context_used_pct.unwrap() - 25.0).abs() < 0.001);
    let health = sl.context_health.expect("paired runtime sample");
    assert_eq!(health.used_tokens, 50_000);
    assert_eq!(health.window_tokens, 200_000);
    assert_eq!(health.window_source, "runtime");
}

#[test]
fn status_line_falls_back_to_window_table_by_model() {
    let mut acc = UsageAcc::new();
    acc.merge(
        Some("anthropic/claude-sonnet-4-5".into()),
        None,
        None,
        None,
        None,
        Some(100_000),
        None,
    );
    let sl = acc.status_line();
    assert_eq!(sl.context_window_size, Some(200_000));
    assert!((sl.context_used_pct.unwrap() - 50.0).abs() < 0.001);
    assert!(
        sl.context_health.is_none(),
        "a model-table display fallback must never become health evidence"
    );
    // Context % is capped at 100 even if occupancy overshoots the window.
    acc.merge(None, None, None, None, None, Some(999_999), None);
    assert!((acc.status_line().context_used_pct.unwrap() - 100.0).abs() < 0.001);
}

#[test]
fn an_incomplete_successor_sample_clears_prior_context_health() {
    let mut acc = UsageAcc::default();
    acc.merge(None, None, None, None, None, Some(50_000), Some(200_000));
    assert!(acc.status_line().context_health.is_some());

    acc.merge(None, None, None, None, None, Some(40_000), None);
    assert!(
        acc.status_line().context_health.is_none(),
        "the old denominator must not be paired with a newer numerator"
    );
}

#[test]
fn partial_successor_invalidation_survives_usage_acc_and_session_store() {
    let store = SessionStore::new();
    store.register_managed("c1", "/tmp", "codex");
    let conv = ConversationStore::new();
    let mut mode = SessionMode::Input;
    let mut acc = UsageAcc::new();

    apply_updates(
        &store,
        &conv,
        "c1",
        vec![AgentUpdate::Usage {
            model: None,
            input_tokens: Some(10),
            output_tokens: Some(2),
            cached_input_tokens: None,
            cost_usd: None,
            context_tokens: Some(160_000),
            context_window: Some(200_000),
        }],
        &mut mode,
        &mut acc,
    );
    assert!(store
        .get("c1")
        .unwrap()
        .status_line
        .unwrap()
        .context_health
        .is_some());

    apply_updates(
        &store,
        &conv,
        "c1",
        vec![AgentUpdate::Usage {
            model: None,
            input_tokens: Some(20),
            output_tokens: Some(3),
            cached_input_tokens: None,
            cost_usd: None,
            context_tokens: Some(40_000),
            context_window: None,
        }],
        &mut mode,
        &mut acc,
    );
    assert!(
        store
            .get("c1")
            .unwrap()
            .status_line
            .unwrap()
            .context_health
            .is_none(),
        "SessionStore must not resurrect the pair UsageAcc explicitly cleared"
    );

    // A later unrelated cost tick may retain current health, but there is
    // deliberately none after invalidation, so it cannot revive the old pair.
    store.apply_status_line(
        "c1",
        StatusLine {
            cost_usd: Some(1.0),
            ..Default::default()
        },
    );
    assert!(store
        .get("c1")
        .unwrap()
        .status_line
        .unwrap()
        .context_health
        .is_none());
}

#[test]
fn context_tokens_track_latest_not_max() {
    // Compaction shrinks the context — the meter must follow it down.
    let mut acc = UsageAcc::new();
    acc.merge(None, None, None, None, None, Some(150_000), Some(200_000));
    acc.merge(None, None, None, None, None, Some(30_000), None);
    let sl = acc.status_line();
    assert!((sl.context_used_pct.unwrap() - 15.0).abs() < 0.001);
}

#[test]
fn additive_mode_sums_per_message_figures_while_default_maxes() {
    // OpenCode / Pi emit PER-MESSAGE figures. In additive mode the session
    // totals must be the SUM of the messages, not the single biggest one.
    let mut add = UsageAcc::new();
    add.additive();
    add.merge(
        None,
        Some(100),
        Some(10),
        None,
        Some(0.10),
        Some(1_000),
        None,
    );
    add.merge(
        None,
        Some(150),
        Some(20),
        None,
        Some(0.20),
        Some(1_200),
        None,
    );
    assert_eq!(add.input, Some(250), "additive input should sum 100+150");
    assert_eq!(add.output, Some(30), "additive output should sum 10+20");
    assert!(
        add.cost.map(|c| (c - 0.30).abs() < 1e-9).unwrap_or(false),
        "additive cost should sum 0.10+0.20, got {:?}",
        add.cost
    );
    // Context stays LATEST even in additive mode — never summed.
    assert_eq!(
        add.context_tokens,
        Some(1_200),
        "context_tokens must track latest, not sum, in additive mode"
    );

    // Default (Claude/Codex) adapters still MAX cumulative figures.
    let mut def = UsageAcc::new();
    def.merge(None, Some(100), Some(10), None, Some(0.10), None, None);
    def.merge(None, Some(150), Some(20), None, Some(0.20), None, None);
    assert_eq!(def.input, Some(150), "default input should max");
    assert_eq!(def.output, Some(20), "default output should max");
    assert!(
        def.cost.map(|c| (c - 0.20).abs() < 1e-9).unwrap_or(false),
        "default cost should max, got {:?}",
        def.cost
    );
}

#[test]
fn context_window_table_matches_families() {
    assert_eq!(
        context_window_for("anthropic/claude-opus-4-8"),
        Some(200_000)
    );
    assert_eq!(context_window_for("claude-opus-4-8[1m]"), Some(1_000_000));
    // Fable/Mythos are 1M-native with no [1m] marker on the id.
    assert_eq!(context_window_for("claude-fable-5"), Some(1_000_000));
    assert_eq!(context_window_for("claude-mythos-1"), Some(1_000_000));
    assert_eq!(context_window_for("gpt-5-codex"), Some(272_000));
    assert_eq!(context_window_for("google/gemini-2.5-pro"), Some(1_048_576));
    assert_eq!(context_window_for("totally-unknown-model"), None);
}

#[test]
fn requested_window_reads_the_1m_marker_off_bare_aliases() {
    // The marker is now a table row of its own, so the general lookup can
    // answer for the bare alias the composer actually sends too — it used
    // to need a "claude" in the id and returned None here.
    assert_eq!(context_window_for("opus[1m]"), Some(1_000_000));
    assert_eq!(requested_context_window_for("opus[1m]"), Some(1_000_000));
    assert_eq!(requested_context_window_for("sonnet[1m]"), Some(1_000_000));
    assert_eq!(
        requested_context_window_for("claude-opus-5[1m]"),
        Some(1_000_000)
    );
    assert_eq!(requested_context_window_for("fable"), Some(1_000_000));
    // An unmarked alias says NOTHING — not 200k. Callers keep whatever the
    // rates table resolved rather than have a coarse alias pin the window.
    assert_eq!(requested_context_window_for("opus"), None);
    assert_eq!(requested_context_window_for("claude-sonnet-5"), None);
    assert_eq!(requested_context_window_for(""), None);
}

#[test]
fn error_update_surfaces_conversation_item() {
    // A managed-provider Error must reach the GUI as a conversation item,
    // not vanish into a log line.
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let mut mode = SessionMode::Unknown;
    let mut acc = UsageAcc::new();
    apply_updates(
        &store,
        &conv,
        "s-err",
        vec![AgentUpdate::Error("boom: model overloaded".into())],
        &mut mode,
        &mut acc,
    );
    let (_seq, items) = conv
        .snapshot("s-err")
        .expect("conversation exists for session");
    assert_eq!(items.len(), 1, "one item surfaced for the error");
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => {
            assert!(
                text.contains("boom: model overloaded"),
                "error text carried through: {text}"
            );
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }
}

#[test]
fn an_error_beside_the_turn_is_not_the_one_it_ends_in() {
    let conv = ConversationStore::new();
    let error = |scope| ConversationItem::agent_error("e".into(), scope, "lost", None);
    conv.push("s", vec![error(ErrorScope::Session)]);
    assert!(!conv.ends_in_error("s", "lost"));
    conv.push("s", vec![error(ErrorScope::Turn)]);
    assert!(conv.ends_in_error("s", "lost"));
}

/// Every provider's errors take this way into the chat.
#[test]
fn each_error_is_an_item_of_its_own_that_says_what_failed() {
    let (store, conv) = (SessionStore::new(), ConversationStore::new());
    store.register_managed("s", "/tmp", "pi");
    let mut mode = SessionMode::Responding;
    for updates in [
        vec![
            AgentUpdate::AssistantText("Hm".into()),
            AgentUpdate::SideError("extension".into()),
            AgentUpdate::Error("lost".into()),
        ],
        // One by one they come this way too.
        vec![AgentUpdate::Error("lost again".into())],
        vec![AgentUpdate::AssistantText("Done".into())],
    ] {
        apply_updates(&store, &conv, "s", updates, &mut mode, &mut UsageAcc::new());
    }
    let items = serde_json::to_value(conv.snapshot("s").unwrap().1).unwrap();
    let items = items.as_array().unwrap();
    let said: Vec<_> = items
        .iter()
        .map(|item| {
            let error = &item["error"];
            let text = item["text"].as_str().unwrap();
            (text, error["scope"].as_str(), error["message"].as_str())
        })
        .collect();
    assert_eq!(
        said,
        [
            ("Hm", None, None),
            ("⚠️ Error: extension\n", Some("session"), Some("extension")),
            ("⚠️ Error: lost\n", Some("turn"), Some("lost")),
            ("⚠️ Error: lost again\n", Some("turn"), Some("lost again")),
            ("Done", None, None),
        ]
    );
    let ids: std::collections::HashSet<_> = items[1..4]
        .iter()
        .map(|item| item["error"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 3);
    for error in &items[1..4] {
        assert_eq!(error["error"]["by"], serde_json::json!({"who": "agent"}));
        assert!(error.get("message_id").is_none(), "{error}");
    }
}

/// The WRITER half of contracts/agent-error-marker-cases.json.
///
/// An AgentUpdate::Error becomes an assistant turn prefixed with a marker, for
/// readers that do not know its `error` field. The hub's worker-failure reader reads that
/// prefix to tell a worker that DIED from one that FINISHED — a manager
/// that cannot tell those apart records a crash as a landed outcome — so
/// the prefix is a cross-process contract, and this pins our side of it
/// against the same fixture the reader's test (services/hub-rs/tests/wakes.rs)
/// loads.
#[test]
fn error_marker_matches_the_cross_language_contract() {
    const FIXTURE: &str = include_str!("../../../../contracts/agent-error-marker-cases.json");
    let spec: serde_json::Value =
        serde_json::from_str(FIXTURE).expect("agent-error-marker-cases.json parses");
    let marker = spec["marker"].as_str().expect("fixture has a marker");

    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let mut mode = SessionMode::Unknown;
    let mut acc = UsageAcc::new();
    apply_updates(
        &store,
        &conv,
        "s-marker",
        vec![AgentUpdate::Error("Credit balance is too low.".into())],
        &mut mode,
        &mut acc,
    );
    let (_seq, items) = conv.snapshot("s-marker").expect("conversation exists");
    match &items[0] {
        ConversationItem::AssistantText { text, error, .. } => {
            let message = error.as_ref().map(|error| error.message.as_str());
            assert_eq!(message, Some("Credit balance is too low."));
            assert_eq!(
                text.as_str(),
                format!("{marker}Credit balance is too low.\n"),
                "the error turn must be spelled exactly as the contract's marker + message; \
                     changing it here silently blinds the hub's finished-vs-failed check"
            );
            // The trailing newline is the ONLY thing allowed past the
            // message, and it must not disturb the reader: the fixture's
            // own whitespace case pins that a padded turn still matches,
            // and workerFailure.errorMarkerReason trims and reads one line.
            assert_eq!(
                text.trim_end(),
                format!("{marker}Credit balance is too low."),
                "nothing but trailing whitespace may follow the message"
            );
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }

    // Every fixture case the READER must call a failure has to be a string
    // this writer could actually have produced: marker-led. (The non-failure
    // cases are deliberately shapes we never emit.)
    for case in spec["cases"].as_array().expect("fixture has cases") {
        if case["failed"].as_bool() == Some(true) {
            let msg = case["finalMessage"].as_str().unwrap_or_default();
            assert!(
                msg.trim_start().starts_with(marker),
                "fixture case {:?} is marked failed but does not lead with the marker this \
                     writer emits",
                case["name"]
            );
        }
    }
}

#[test]
fn a_notice_that_the_chat_ends_in_is_not_said_again() {
    let conv = ConversationStore::new();
    let texts = || {
        let items = conv.snapshot("s").unwrap().1.into_iter();
        let texts = items.filter_map(|item| match item {
            ConversationItem::AssistantNotice { text, .. } => Some(text),
            _ => None,
        });
        texts.collect::<Vec<_>>()
    };
    for text in ["it stopped", "one is lost", "it stopped", "one is lost"] {
        say(&conv, "s", text.into());
    }
    assert_eq!(texts(), ["it stopped", "one is lost"]);
    conv.push(
        "s",
        vec![ConversationItem::UserMessage {
            text: "Go on".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }],
    );
    say(&conv, "s", "it stopped".into());
    assert_eq!(texts(), ["it stopped", "one is lost", "it stopped"]);
}

/// Reports of background agents each begin a turn, and nobody says anything in
/// between.
#[test]
fn turns_that_fail_in_the_same_words_are_each_in_the_chat() {
    for busy in [vec![AgentUpdate::Busy], vec![]] {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s", "/tmp/proj", "claude");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        for _ in 0..3 {
            let end = vec![AgentUpdate::Error("400 no".into()), AgentUpdate::Idle];
            for updates in [busy.clone(), end] {
                apply_updates(&store, &conv, "s", updates, &mut mode, &mut acc);
            }
        }
        let chat = serde_json::to_string(&conv.snapshot("s").unwrap().1).unwrap();
        assert_eq!(chat.matches("Error: 400 no").count(), 3, "{chat}");
    }
}

/// Codex may end a turn by asking, without waiting for the answer.
#[test]
fn a_turn_that_ends_with_questions_is_answered_with_them() {
    for (text, reply) in [
        ("Which one do you want?", "Which one do you want?"),
        ("", "Blue?"),
    ] {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp/proj", "codex");
        let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
        let question = serde_json::json!([{ "title": "Blue?", "options": [] }]);
        let updates = vec![
            AgentUpdate::Busy,
            AgentUpdate::AssistantText("I looked at both.".into()),
            AgentUpdate::AssistantQuestions {
                text: text.into(),
                questions: serde_json::from_value(question).unwrap(),
                item_id: Some("q".into()),
            },
        ];
        for updates in [updates, vec![AgentUpdate::Idle]] {
            apply_updates(&store, &conv, "s", updates, &mut mode, &mut acc);
        }
        let turn = store.get("s").unwrap().last_turn.unwrap();
        assert_eq!(turn.reply.as_deref(), Some(reply));
    }
}

#[test]
fn a_turn_cut_short_ends_failed_with_the_reason_its_notice_gives() {
    use crate::session::state::TurnOutcome;
    for (reason, words) in [
        ("refusal", Some("refused")),
        ("max_tokens", Some("token limit")),
        ("length", Some("token limit")),
        ("max_turn_requests", Some("model requests")),
        ("end_turn", None),
        ("cancelled", None),
    ] {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s", "/tmp/proj", "acp");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let mut says = |updates| {
            apply_updates(&store, &conv, "s", updates, &mut mode, &mut acc);
        };
        let half = AgentUpdate::AssistantText("Half an answ".into());
        says(vec![AgentUpdate::Busy, half]);
        let cut = cut_short("Agent", reason).into_iter();
        says(cut.chain([AgentUpdate::Idle]).collect());
        let turn = store.get("s").unwrap().last_turn.unwrap();
        let items = conv.snapshot("s").unwrap().1;
        let notice = items.iter().find_map(|item| match item {
            ConversationItem::AssistantNotice { text, .. } => Some(text.as_str()),
            _ => None,
        });
        assert_eq!(turn.reason.as_deref(), notice, "{reason}");
        let Some(words) = words else {
            assert_eq!(turn.outcome, TurnOutcome::Finished);
            continue;
        };
        assert_eq!(turn.outcome, TurnOutcome::Failed);
        assert!(notice.unwrap().contains(words), "{notice:?}");
    }
}

/// DEFECT 2 — "the session state lies". A `Busy` update (the CLI's
/// `system`/`status:requesting` and `stream_event`/`message_start` frames
/// both translate to one) arriving while an approval is parked used to
/// call `set_managed_mode(Responding, None)`: the session then reported
/// `responding` — which `sessions.snapshots` surfaces as `streaming` — while the
/// CLI was still blocked on an unanswered `can_use_tool`, AND the pending
/// card it needed to answer was dropped on the way through.
#[test]
fn busy_never_demotes_a_parked_approval_or_question() {
    for (mode, pending) in [
        (
            SessionMode::Approval,
            Pending::Approval {
                tool: Some("Read".into()),
                summary: Some("~/.workspacer/brief.md".into()),
                raw: serde_json::json!({ "tool_name": "Read" }),
            },
        ),
        (
            SessionMode::Question,
            Pending::Question {
                questions: vec![],
                raw: serde_json::Value::Null,
            },
        ),
    ] {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-block", "/tmp/proj", "claude");
        store.set_managed_mode(
            "s-block",
            mode,
            PendingWrite::Park(PendingOwner::Primary, pending),
        );
        let mut cur = mode;
        let mut acc = UsageAcc::new();

        apply_updates(
            &store,
            &conv,
            "s-block",
            vec![AgentUpdate::Busy],
            &mut cur,
            &mut acc,
        );

        let state = store.get("s-block").expect("session exists");
        assert_eq!(
            state.mode, mode,
            "a Busy ping must not report work while the agent is blocked on the user"
        );
        assert_eq!(cur, mode, "the driver's own mode tracker must agree");
        assert!(
            state.pending().is_some(),
            "the pending card must survive — without it the block is unanswerable"
        );
    }
}

/// The other half of the same guard: a batch that genuinely raises an
/// approval still lands it, whichever order the updates arrive in, and a
/// real turn end (`Idle`, from a `result` frame) still clears the pause.
#[test]
fn approval_still_lands_and_a_real_turn_end_still_clears_it() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-mix", "/tmp/proj", "claude");
    let mut cur = SessionMode::Responding;
    let mut acc = UsageAcc::new();

    // Busy first, PermissionPending second — the pending still wins.
    apply_updates(
        &store,
        &conv,
        "s-mix",
        vec![
            AgentUpdate::Busy,
            AgentUpdate::PermissionPending {
                id: None,
                tool: Some("Read".into()),
                summary: None,
                raw: serde_json::json!({}),
            },
        ],
        &mut cur,
        &mut acc,
    );
    assert_eq!(cur, SessionMode::Approval);
    assert!(store.get("s-mix").is_some_and(|s| s.pending().is_some()));

    // A `result` frame is the CLI saying the turn is over — that must
    // still be able to release the pause, or a session could never leave
    // Approval after an interrupt.
    apply_updates(
        &store,
        &conv,
        "s-mix",
        vec![AgentUpdate::Idle],
        &mut cur,
        &mut acc,
    );
    assert_eq!(cur, SessionMode::Input);
    assert!(store.get("s-mix").is_some_and(|s| s.pending().is_none()));
}

#[test]
fn claude_capabilities_publish_the_composer_slash_commands() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-cmd", "/tmp/proj", "claude");
    let caps = Capabilities {
        inventory: Some(crate::session::state::ContextInventory {
            slash_commands: vec!["compact".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_updates(
        &store,
        &conv,
        "s-cmd",
        vec![AgentUpdate::Capabilities(caps)],
        &mut SessionMode::Input,
        &mut UsageAcc::new(),
    );
    let state =
        crate::session::snapshot::SessionSnapshot::from_state(&store.get("s-cmd").unwrap(), None)
            .to_value();
    assert_eq!(
        state["slash_commands"],
        serde_json::json!([{ "name": "compact", "insert": "/compact", "kind": "command" }])
    );
}

#[test]
fn claude_command_catalog_lists_mcp_prompts_before_init_and_describes_them_after() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-mcp", "/tmp/proj", "claude");
    let mut acc = UsageAcc::new();
    let mut mode = SessionMode::Input;
    let menu = |store: &SessionStore| {
        crate::session::snapshot::SessionSnapshot::from_state(&store.get("s-mcp").unwrap(), None)
            .to_value()["slash_commands"]
            .clone()
    };
    // `commands_changed` as CLI 2.1.332 sends it once a server connects,
    // before any turn (and so before any init frame).
    apply_updates(
        &store,
        &conv,
        "s-mcp",
        vec![AgentUpdate::CommandCatalog(serde_json::json!([
            { "name": "compact", "description": "Free up context", "argumentHint": "" },
            { "name": "demo:greet (MCP)", "description": "Greet someone by name", "argumentHint": "" }
        ]))],
        &mut mode,
        &mut acc,
    );
    assert_eq!(
        menu(&store),
        serde_json::json!([
            { "name": "compact", "insert": "/compact", "description": "Free up context", "kind": "command" },
            { "name": "mcp__demo__greet", "insert": "/mcp__demo__greet",
              "description": "Greet someone by name", "kind": "command" }
        ])
    );
    // The first turn's init names the prompt; the catalog still describes it.
    let caps = Capabilities {
        inventory: Some(crate::session::state::ContextInventory {
            slash_commands: vec!["compact".into(), "mcp__demo__greet".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_updates(
        &store,
        &conv,
        "s-mcp",
        vec![AgentUpdate::Capabilities(caps)],
        &mut mode,
        &mut acc,
    );
    assert_eq!(
        menu(&store)[1],
        serde_json::json!({ "name": "mcp__demo__greet", "insert": "/mcp__demo__greet",
          "description": "Greet someone by name", "kind": "command" })
    );
}

/// A catalog that arrives before init has to guess between the readings
/// of a colon-holding MCP name (last colon first). When init later names
/// the other reading, the stored catalog is re-resolved against it, so
/// the command init lists keeps its description.
#[test]
fn a_later_init_re_resolves_the_catalog_s_mcp_names() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-colon", "/tmp/proj", "claude");
    let mut acc = UsageAcc::new();
    let mut mode = SessionMode::Input;
    let menu = |store: &SessionStore| {
        crate::session::snapshot::SessionSnapshot::from_state(&store.get("s-colon").unwrap(), None)
            .to_value()["slash_commands"]
            .clone()
    };
    apply_updates(
        &store,
        &conv,
        "s-colon",
        vec![AgentUpdate::CommandCatalog(serde_json::json!([
            { "name": "plugin:p:srv:greet (MCP)", "description": "Plugin greet" },
            { "name": "a:b:c (MCP)", "description": "Odd prompt" }
        ]))],
        &mut mode,
        &mut acc,
    );
    assert_eq!(
        menu(&store),
        serde_json::json!([
            { "name": "mcp__plugin_p_srv__greet", "insert": "/mcp__plugin_p_srv__greet",
              "description": "Plugin greet", "kind": "command" },
            { "name": "mcp__a_b__c", "insert": "/mcp__a_b__c",
              "description": "Odd prompt", "kind": "command" }
        ])
    );
    let caps = Capabilities {
        inventory: Some(crate::session::state::ContextInventory {
            slash_commands: vec!["mcp__plugin_p_srv__greet".into(), "mcp__a__b:c".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_updates(
        &store,
        &conv,
        "s-colon",
        vec![AgentUpdate::Capabilities(caps)],
        &mut mode,
        &mut acc,
    );
    assert_eq!(
        menu(&store),
        serde_json::json!([
            { "name": "mcp__plugin_p_srv__greet", "insert": "/mcp__plugin_p_srv__greet",
              "description": "Plugin greet", "kind": "command" },
            { "name": "mcp__a__b:c", "insert": "/mcp__a__b:c",
              "description": "Odd prompt", "kind": "command" }
        ])
    );
}

#[test]
fn apply_updates_plan_stores_state_and_pushes_conversation_item() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-plan", "/tmp/proj", "codex");
    let mut mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let plan = Plan {
        steps: vec![
            PlanStep {
                content: "explore".into(),
                status: PlanStatus::Completed,
                active_form: None,
            },
            PlanStep {
                content: "build".into(),
                status: PlanStatus::InProgress,
                active_form: None,
            },
        ],
        updated_at: None,
    };
    apply_updates(
        &store,
        &conv,
        "s-plan",
        vec![AgentUpdate::Plan(plan.clone())],
        &mut mode,
        &mut acc,
    );
    // Stored on the session state...
    assert_eq!(store.get("s-plan").and_then(|s| s.plan), Some(plan));
    // ...and pushed as a conversation item.
    let (_seq, items) = conv.snapshot("s-plan").expect("conversation exists");
    assert!(items
        .iter()
        .any(|i| matches!(i, ConversationItem::Plan { steps, .. } if steps.len() == 2)));
}

/// Reasoning lands as its own items, one for each block.
#[test]
fn apply_updates_reasoning_streams_into_an_item_for_each_block() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-r", "/tmp/proj", "codex");
    let mut mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let reasoning = |id: &str, text: &str| AgentUpdate::Reasoning {
        item_id: id.into(),
        text: text.into(),
    };
    let mut apply = |updates| apply_updates(&store, &conv, "s-r", updates, &mut mode, &mut acc);
    apply(vec![reasoning("r1", "Plan"), reasoning("r1", "ning.")]);
    apply(vec![reasoning("r2", "Whole block.")]);
    apply(vec![reasoning("r3", "")]);
    let (_, items) = conv.snapshot("s-r").unwrap();
    let texts: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            ConversationItem::Reasoning { item_id, text, .. } => Some(format!("{item_id}={text}")),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["r1=Planning.", "r2=Whole block."]);
    assert!(!items
        .iter()
        .any(|i| matches!(i, ConversationItem::AssistantText { .. })));
}

/// Compaction drives the row (`compacting`, `compaction_count`,
/// `last_compact_at`) and leaves ONE boundary per compaction even when a
/// provider reports it twice.
#[test]
fn apply_updates_compaction_flag_and_single_boundary() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-c", "/tmp/proj", "codex");
    let mut mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    let boundary = AgentUpdate::Compacted {
        trigger: None,
        pre_tokens: None,
        post_tokens: None,
    };
    let mut apply = |updates| apply_updates(&store, &conv, "s-c", updates, &mut mode, &mut acc);
    apply(vec![AgentUpdate::Compacting(true)]);
    assert!(store.get("s-c").unwrap().compacting);
    apply(vec![boundary]);
    let row = store.get("s-c").unwrap();
    assert!(!row.compacting);
    assert_eq!(row.compaction_count, 1);
    assert!(row.last_compact_at.is_some());
    let boundaries = conv
        .snapshot("s-c")
        .unwrap()
        .1
        .iter()
        .filter(|i| matches!(i, ConversationItem::Compaction { .. }))
        .count();
    assert_eq!(boundaries, 1);
    // A failed compaction only clears the flag.
    apply_updates(
        &store,
        &conv,
        "s-c",
        vec![AgentUpdate::Compacting(true)],
        &mut mode,
        &mut acc,
    );
    apply_updates(
        &store,
        &conv,
        "s-c",
        vec![AgentUpdate::Compacting(false)],
        &mut mode,
        &mut acc,
    );
    let row = store.get("s-c").unwrap();
    assert!(!row.compacting);
    assert_eq!(row.compaction_count, 1);
}

/// An interrupted compaction never sends its closing status: the turn's
/// end clears the flag (the message queue waits on it), and so does the
/// session ending.
#[test]
fn an_interrupted_compaction_does_not_leave_compacting_up() {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s-i", "/tmp/proj", "claude");
    let mut mode = SessionMode::Responding;
    let mut acc = UsageAcc::new();
    apply_updates(
        &store,
        &conv,
        "s-i",
        vec![AgentUpdate::Compacting(true)],
        &mut mode,
        &mut acc,
    );
    assert!(store.get("s-i").unwrap().compacting);
    // The user's Esc: an aborted turn's `result` is just Idle.
    apply_updates(
        &store,
        &conv,
        "s-i",
        vec![AgentUpdate::Idle],
        &mut mode,
        &mut acc,
    );
    let row = store.get("s-i").unwrap();
    assert!(!row.compacting, "the turn end closes the bracket");
    assert_eq!(
        row.compaction_count, 0,
        "an aborted compaction is not counted"
    );
    // A boundary and the turn's Idle in one batch still count once.
    apply_updates(
        &store,
        &conv,
        "s-i",
        vec![
            AgentUpdate::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: None,
                post_tokens: None,
            },
            AgentUpdate::Idle,
        ],
        &mut mode,
        &mut acc,
    );
    assert_eq!(store.get("s-i").unwrap().compaction_count, 1);
    // A session that ends mid-compaction is not left compacting.
    apply_updates(
        &store,
        &conv,
        "s-i",
        vec![AgentUpdate::Compacting(true)],
        &mut mode,
        &mut acc,
    );
    let generation = store.claim_generation("s-i");
    assert!(store.deregister_managed("s-i", generation));
    assert!(!store.get("s-i").unwrap().compacting);
}

#[test]
fn plan_from_value_reads_shapes_and_rejects_non_plans() {
    // `update_plan` args shape.
    let p = plan_from_value(&serde_json::json!({ "plan": [
        { "step": "a", "status": "in_progress" }
    ]}))
    .expect("plan shape parses");
    assert_eq!(p.steps.len(), 1);
    assert_eq!(p.steps[0].status, PlanStatus::InProgress);
    // todo-list shape with a boolean completed flag.
    let p = plan_from_value(&serde_json::json!({ "items": [
        { "text": "a", "completed": true }
    ]}))
    .expect("todo shape parses");
    assert_eq!(p.steps[0].status, PlanStatus::Completed);
    // A non-plan value is rejected (safe to probe any item).
    assert!(plan_from_value(&serde_json::json!({ "command": ["ls"] })).is_none());
    assert!(plan_from_value(&serde_json::json!({ "plan": [] })).is_none());
}

#[test]
fn conversation_item_mapping() {
    assert!(matches!(
        conversation_item(&AgentUpdate::AssistantText("x".into())),
        Some(ConversationItem::AssistantText { .. })
    ));
    assert!(matches!(
        conversation_item(&AgentUpdate::UserText("x".into())),
        Some(ConversationItem::UserMessage { .. })
    ));
    assert!(conversation_item(&AgentUpdate::Idle).is_none());
    assert!(conversation_item(&AgentUpdate::Busy).is_none());
    // Plan is applied via set_plan, never mapped to a plain conversation item.
    assert!(conversation_item(&AgentUpdate::Plan(Plan {
        steps: vec![],
        updated_at: None,
    }))
    .is_none());
}

#[test]
fn usage_acc_takes_max_and_latest_model() {
    let mut acc = UsageAcc::new();
    acc.merge(
        Some("a".into()),
        Some(100),
        Some(10),
        None,
        Some(0.1),
        None,
        None,
    );
    acc.merge(
        Some("b".into()),
        Some(80),
        Some(20),
        None,
        Some(0.2),
        None,
        None,
    );
    // model = latest, tokens/cost = max (never regress mid-turn).
    assert_eq!(acc.model.as_deref(), Some("b"));
    assert_eq!(acc.input, Some(100));
    assert_eq!(acc.output, Some(20));
    assert_eq!(acc.cost, Some(0.2));
}

#[test]
fn a_resumed_sessions_usage_counts_on() {
    use crate::session::state::Used;
    let earlier = |cost_usd| Used {
        model: Some("m".into()),
        input_tokens: Some(100),
        output_tokens: Some(10),
        cached_input_tokens: None,
        cost_usd,
    };
    let mut acc = UsageAcc::new();
    acc.additive();
    acc.count_on_from(earlier(Some(3.5)));
    assert_eq!(acc.status_line().total_input_tokens, Some(100));
    assert_eq!(acc.status_line().cost_usd, Some(3.5));
    acc.merge(None, Some(5), Some(1), None, Some(0.5), None, None);
    let line = acc.status_line();
    assert_eq!(
        (line.total_input_tokens, line.total_output_tokens),
        (Some(105), Some(11))
    );
    assert_eq!(line.cost_usd, Some(4.0));

    // What has no price earlier leaves the whole without one.
    acc.count_on_from(earlier(None));
    assert_eq!(acc.status_line().cost_usd, None);
}

#[test]
fn a_session_that_ended_takes_no_message_it_would_lose() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send("one".to_owned()).unwrap();
    assert_eq!(left_in(&mut rx).collect::<Vec<_>>(), ["one"]);
    assert!(tx.send("two".to_owned()).is_err());
}
