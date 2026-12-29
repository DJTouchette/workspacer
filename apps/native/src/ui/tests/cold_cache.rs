//! A session whose prompt cache expires turns cold while you watch: a
//! snowflake on its sidebar row and context gauge, and above its composer a
//! note saying what the next message will cost.
use super::*;
use std::time::Duration;
use wks_native::{usage::context_usage::ContextUsage, usage::prompt_cache::PromptCache};

/// 2026-10-07 10:00 UTC.
const T0: i64 = 1_791_367_200_000;
const MINUTE: i64 = 60_000;

/// Holds the warm/cold clock at a chosen time for the test's duration.
struct Clock;

impl Clock {
    fn at(ms: i64) -> Self {
        cache::FAKE_NOW.set(Some(ms));
        Self
    }

    fn set(&self, ms: i64) {
        cache::FAKE_NOW.set(Some(ms));
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        cache::FAKE_NOW.set(None);
    }
}

/// A paused Claude session holding 624K tokens behind a 5-minute cache last
/// used at `T0`.
fn paused(tokens: u64) -> Session {
    Session {
        id: "a".into(),
        label: "Alpha".into(),
        mode: Some("stopped".into()),
        provider: "claude".into(),
        cwd: "/work/project".into(),
        model: "claude-opus-4-8".into(),
        context: ContextUsage {
            held_tokens: tokens,
            resolved_window: Some(1_000_000),
            ..Default::default()
        },
        prompt_cache: Some(PromptCache {
            ttl_seconds: 300,
            last_request_at: T0,
            expires_at: T0 + 5 * MINUTE,
            context_tokens: tokens,
            estimated: false,
            cold_cost_usd: Some(3.9),
            warm_cost_usd: Some(0.312),
        }),
        ..Default::default()
    }
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, session: Session) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new({
                    let mut view = View::default();
                    view.shell.connected = true;
                    view.sessions.selected = Some(session.id.clone());
                    view.sessions.roster = Arc::new(vec![session]);
                    // The hub's open set lists it, not ended: Paused.
                    view.sessions.set_open(Some(
                        wks_native::wire::dto::session_sets::open_set(
                            &serde_json::json!({"version":1,"open":{"a":1},"ended":{}}),
                        )
                        .unwrap(),
                    ));
                    view
                }),
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();
}

fn note(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Option<String> {
    workspace.read_with(visual, |this, _| this.cold_note())
}

#[gpui::test]
fn a_paused_session_goes_cold_while_you_watch(cx: &mut TestAppContext) {
    let clock = Clock::at(T0 + MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused(624_000));

    // Warm: no marker, no note, and a redraw waiting on the expiry.
    assert_eq!(note(&workspace, &visual), None);
    assert!(visual.debug_bounds("cold-cache-note").is_none());
    assert!(visual.debug_bounds("sidebar-cold-0").is_none());
    workspace.read_with(&visual, |this, _| {
        assert!(this.paused(&this.view.sessions.roster[0]));
        assert_eq!(
            this.cache_clock_at(),
            Some(T0 + 5 * MINUTE),
            "armed for the expiry"
        );
    });

    // Time passes. No snapshot arrives; the expiry timer redraws.
    clock.set(T0 + 7 * MINUTE);
    visual
        .executor()
        .advance_clock(Duration::from_millis(6 * MINUTE as u64));
    visual.run_until_parked();

    assert_eq!(
        note(&workspace, &visual).as_deref(),
        Some(
            "Cache expired 2m ago — your next message re-sends ~624K tokens (≈$3.90, vs $0.31 warm)"
        )
    );
    assert!(visual.debug_bounds("cold-cache-note").is_some());
    assert!(visual.debug_bounds("sidebar-cold-0").is_some());
    // The spot the summary handoff's button will join, beside Dismiss.
    let actions = bounds_of(&mut visual, "cold-cache-actions");
    let dismiss = bounds_of(&mut visual, "cold-cache-dismiss");
    assert!(actions.contains(&dismiss.center()));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.cache_clock_at(), None, "nothing left to expire");
    });

    // The note sits above the composer.
    let composer = bounds_of(&mut visual, "chat-composer");
    let cold = bounds_of(&mut visual, "cold-cache-note");
    assert!(cold.bottom() <= composer.top());
}

#[gpui::test]
fn the_context_gauge_carries_the_cold_mark(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused(624_000));
    reveal_title(&workspace, &mut visual);
    let detail = bounds_of(&mut visual, "title-context-detail");
    let cold = bounds_of(&mut visual, "title-context-cold");
    assert!(detail.contains(&cold.center()));
}

#[gpui::test]
fn a_small_context_gets_the_mark_but_no_note(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused(12_000));
    assert!(visual.debug_bounds("sidebar-cold-0").is_some());
    assert_eq!(note(&workspace, &visual), None);
    assert!(visual.debug_bounds("cold-cache-note").is_none());
}

#[gpui::test]
fn a_dismissed_note_stays_closed_until_the_cache_goes_cold_again(cx: &mut TestAppContext) {
    let clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused(624_000));
    assert!(note(&workspace, &visual).is_some());
    click(&mut visual, "cold-cache-dismiss");
    assert_eq!(note(&workspace, &visual), None);
    // The marker still says it.
    assert!(visual.debug_bounds("sidebar-cold-0").is_some());

    // Resumed, used, and left again: a new expiry is news again.
    let mut later = paused(624_000);
    let cache = later.prompt_cache.as_mut().unwrap();
    cache.last_request_at = T0 + 100 * MINUTE;
    cache.expires_at = T0 + 105 * MINUTE;
    clock.set(T0 + 101 * MINUTE);
    show(&workspace, &mut visual, later);
    assert_eq!(note(&workspace, &visual), None, "warm again");
    clock.set(T0 + 106 * MINUTE);
    visual
        .executor()
        .advance_clock(Duration::from_millis(5 * MINUTE as u64));
    visual.run_until_parked();
    assert!(note(&workspace, &visual).is_some());
}

#[gpui::test]
fn a_working_session_is_not_marked_cold(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut working = paused(624_000);
    working.mode = Some("responding".into());
    show(&workspace, &mut visual, working);
    assert_eq!(note(&workspace, &visual), None);
    assert!(visual.debug_bounds("sidebar-cold-0").is_none());
}

#[gpui::test]
fn a_codex_estimate_says_so(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 30 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut codex = paused(200_000);
    codex.provider = "codex".into();
    codex.prompt_cache = Some(PromptCache {
        ttl_seconds: 600,
        last_request_at: T0,
        expires_at: T0 + 10 * MINUTE,
        context_tokens: 200_000,
        estimated: true,
        cold_cost_usd: Some(0.25),
        warm_cost_usd: Some(0.025),
    });
    show(&workspace, &mut visual, codex);
    assert_eq!(
        note(&workspace, &visual).as_deref(),
        Some(
            "Cache likely expired 20m ago (estimate) — your next message re-sends ~200K tokens (≈$0.25, vs $0.03 warm)"
        )
    );
}

#[gpui::test]
fn the_cold_note_offers_to_start_fresh_from_a_summary(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.demo = false);
    show(&workspace, &mut visual, paused(624_000));
    let button = bounds_of(&mut visual, "cold-start-fresh");
    let actions = bounds_of(&mut visual, "cold-cache-actions");
    assert!(actions.contains(&button.center()));
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Handoff);
        assert!(this.extras.handoff_fresh, "a same-provider fresh start");
        assert_eq!(
            this.extras.handoff_brief,
            wks_native::launch::handoff::Brief::Summary
        );
    });
}

/// Compact goes to the driver of a live session, and as a message to a paused
/// Claude one, which starts it again. Nothing is compacted unasked.
#[gpui::test]
fn the_cold_note_compacts_when_pressed(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.demo = false);
    let calls = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        let mut calls = Vec::new();
        while let Ok(command) = commands.try_effect() {
            if let Command::Act { action, .. } = command {
                calls.push(action.wire("a"));
            }
        }
        calls
    };
    let live = |provider: &str| {
        let mut session = paused(624_000);
        session.mode = Some("input".into());
        session.transport = "stream".into();
        session.provider = provider.into();
        session
    };
    let by_message = (
        wks_native::kernel::methods::SESSIONS_SEND_MESSAGE,
        serde_json::json!({"sessionId":"a","text":"/compact","resumePaused":true}),
    );
    let by_driver = (
        wks_native::kernel::methods::SESSIONS_COMPACT,
        serde_json::json!({"sessionId":"a"}),
    );
    let mut terminal = live("claude");
    terminal.transport = "pty".into();
    for (session, expected) in [
        (paused(624_000), &by_message),
        (terminal, &by_message),
        (live("claude"), &by_driver),
        (live("codex"), &by_driver),
    ] {
        show(&workspace, &mut visual, session);
        assert!(calls(&mut commands).is_empty(), "only when pressed");
        let button = bounds_of(&mut visual, "cold-compact");
        assert!(bounds_of(&mut visual, "cold-cache-actions").contains(&button.center()));
        visual.simulate_click(button.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        assert_eq!(calls(&mut commands), std::slice::from_ref(expected));
    }
    // Not where a message would not arrive as `/compact`: a paused Codex
    // session has no driver to ask, a linked machine's is not woken by one,
    // and the hub adds to a Lookout's and picks where a manager's goes.
    let mut codex = paused(624_000);
    codex.provider = "codex".into();
    let mut linked = paused(624_000);
    linked.id = "hub:box/a".into();
    linked.status.paused = true;
    let mut lookout = paused(624_000);
    lookout.lookout = true;
    let mut manager = paused(624_000);
    manager.wake_target = true;
    for session in [codex, linked, lookout, manager] {
        let id = session.id.clone();
        visual.update(|window, _| window.clear_debug_bounds());
        show(&workspace, &mut visual, session);
        workspace.read_with(&visual, |this, _| {
            assert!(this.paused(&this.view.sessions.roster[0]), "{id:?}");
        });
        assert!(visual.debug_bounds("cold-start-fresh").is_some(), "{id:?}");
        assert!(visual.debug_bounds("cold-compact").is_none(), "{id:?}");
    }
}

/// A compaction leaves the last request's reading behind: neither the note
/// nor the marks go on about a context that is no longer sent.
#[gpui::test]
fn a_compacted_session_is_not_cold_until_it_is_used_again(cx: &mut TestAppContext) {
    let clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut session = paused(624_000);
    session.last_compact_at = Some(T0 + 89 * MINUTE);
    show(&workspace, &mut visual, session.clone());
    assert_eq!(note(&workspace, &visual), None);
    assert!(visual.debug_bounds("sidebar-cold-0").is_none());

    let cache = session.prompt_cache.as_mut().unwrap();
    cache.last_request_at = T0 + 91 * MINUTE;
    cache.expires_at = T0 + 96 * MINUTE;
    clock.set(T0 + 97 * MINUTE);
    show(&workspace, &mut visual, session);
    assert!(note(&workspace, &visual).is_some());
}

/// While the agent waits for an answer it is in the middle of a turn: nothing
/// to compact yet, and the status tab leaves the note's buttons free.
#[gpui::test]
fn a_waiting_agent_is_not_compacted(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.demo = false);
    let mut waiting = paused(624_000);
    waiting.mode = Some("approval".into());
    waiting.transport = "stream".into();
    show(&workspace, &mut visual, waiting);
    assert!(visual.debug_bounds("cold-compact").is_none());
    let actions = bounds_of(&mut visual, "cold-cache-actions");
    let tab = bounds_of(&mut visual, "composer-notch");
    assert!(actions.bottom() <= tab.top(), "{actions:?} {tab:?}");
}

/// In a narrow chat the buttons take their own line; the text keeps its width.
#[gpui::test]
fn the_cold_note_wraps_in_a_narrow_chat(cx: &mut TestAppContext) {
    let _clock = Clock::at(T0 + 90 * MINUTE);
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.demo = false);
    visual.simulate_resize(size(px(480.), px(800.)));
    show(&workspace, &mut visual, paused(624_000));
    let note = bounds_of(&mut visual, "cold-cache-note");
    let actions = bounds_of(&mut visual, "cold-cache-actions");
    assert!(note.size.width < px(480.), "{note:?}");
    assert!(note.size.height < px(130.), "{note:?}");
    assert!(actions.left() >= note.left() && actions.right() <= note.right());
    assert!(actions.bottom() <= note.bottom(), "{actions:?} {note:?}");
    for button in ["cold-compact", "cold-start-fresh", "cold-cache-dismiss"] {
        let button = bounds_of(&mut visual, button);
        assert!(actions.contains(&button.center()));
    }
}
