//! Turn checkpoints in the chat: the badge under each recorded turn, its
//! files and diff, and "Restore files to before this turn" (preview, the
//! later-edits warning, confirm, Undo) for providers without a rewind of
//! their own; when the list is read.
use super::*;
use serde_json::json;
use wks_native::sessions::checkpoints::RestoreTarget;

const T1: &str = "2026-12-01T10:00:00Z";
const T1_END: &str = "2026-12-01T10:00:05Z";
const T2: &str = "2026-12-01T10:01:00Z";
const T2_END: &str = "2026-12-01T10:01:03Z";

fn ms(stamp: &str) -> i64 {
    wks_native::conversation::timing::parse_timestamp(stamp).unwrap()
}

/// Session "a" of `provider` on `transport` with two timestamped turns.
fn chat(provider: &str, transport: &str, mode: &str) -> View {
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.provider = provider.into();
    session.transport = transport.into();
    session.mode = Some(mode.into());
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Write it","timestamp":T1},
        {"kind":"assistant_text","text":"Done.","timestamp":T1_END},
        {"kind":"user_message","text":"Again","timestamp":T2},
        {"kind":"assistant_text","text":"Again done.","timestamp":T2_END}
    ]))
    .unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: SessionsRequest,
    number: u64,
    value: serde_json::Value,
) {
    request_state(workspace, visual, request.into(), number, value);
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn sessions_requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<SessionsRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Sessions(request)) => Some(request),
            _ => None,
        })
        .collect()
}

/// Turn 1 changed two files (and HEAD moved); turn 2 one file.
fn list() -> serde_json::Value {
    json!({"sessionId":"a","enabled":true,"available":true,"working":false,"turns":[
        {"turn":1,"complete":true,"files":2,"insertions":3,"deletions":1,
         "startedAt":ms(T1),"endedAt":ms(T1_END) + 1500,"anchorAt":ms(T1_END),"headMoved":true},
        {"turn":2,"complete":true,"files":1,"insertions":1,"deletions":0,
         // The engine's clock is minutes off: the anchor still places it.
         "startedAt":ms(T1) - 600_000,"anchorAt":ms(T2_END)}
    ]})
}

fn list_request() -> SessionsRequest {
    SessionsRequest::Checkpoints {
        session: "a".into(),
    }
}

/// A read of session "a"'s checkpoints is among `requests`.
fn reads_list(requests: &[SessionsRequest]) -> bool {
    requests
        .iter()
        .any(|r| matches!(r, SessionsRequest::Checkpoints { session } if session == "a"))
}

/// `requests` is exactly one restore of session "a" with this target.
fn one_restore(requests: &[SessionsRequest], want: &RestoreTarget, want_preview: bool) -> bool {
    matches!(requests, [SessionsRequest::RestoreCheckpoint { session, target, preview }]
        if session == "a" && target == want && *preview == want_preview)
}

#[gpui::test]
fn a_recorded_turn_opens_its_diff_and_restores_with_preview_confirm_and_undo(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    assert!(
        reads_list(&sessions_requests(&mut commands)),
        "selecting the session reads its checkpoints"
    );
    answer(&workspace, &mut visual, list_request(), 1, list());
    workspace.read_with(&visual, |this, _| {
        let placed: Vec<(usize, Vec<u64>)> = this
            .turn_changes
            .placed
            .iter()
            .map(|(ix, turns)| (*ix, turns.iter().map(|t| t.turn).collect()))
            .collect();
        assert_eq!(placed, [(1, vec![1]), (3, vec![2])]);
    });
    assert!(visual.debug_bounds("turn-changes-badge-1").is_some());
    assert!(visual.debug_bounds("turn-changes-badge-2").is_some());
    assert!(visual.debug_bounds("turn-changes-panel").is_none());

    tap(&mut visual, "turn-changes-badge-1");
    let diff = SessionsRequest::TurnDiff {
        session: "a".into(),
        turn: 1,
    };
    assert!(sessions_requests(&mut commands).iter().any(|r| matches!(r,
        SessionsRequest::TurnDiff { session, turn: 1 } if session == "a")));
    assert!(visual.debug_bounds("turn-changes-panel").is_some());
    assert!(visual.debug_bounds("turn-changes-head-moved").is_some());
    answer(
        &workspace,
        &mut visual,
        diff,
        2,
        json!({"sessionId":"a","turn":1,"truncated":false,"headMoved":true,
            "files":[{"path":"a.txt","status":"modified","insertions":2,"deletions":1,"binary":false},
                     {"path":"new.txt","status":"added","insertions":1,"deletions":0,"binary":false}],
            "patch":"diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n-one\n+two\n+three\n"}),
    );
    assert!(visual.debug_bounds("turn-changes-files").is_some());
    assert!(visual.debug_bounds("turn-changes-diff").is_some());

    // Restore: a preview first, nothing changes until it is confirmed.
    tap(&mut visual, "turn-restore");
    let preview = SessionsRequest::RestoreCheckpoint {
        session: "a".into(),
        target: RestoreTarget::Turn(1),
        preview: true,
    };
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Turn(1),
        true
    ));
    assert!(visual.debug_bounds("turn-restore-confirm").is_none());
    answer(
        &workspace,
        &mut visual,
        preview,
        3,
        json!({"applied":false,"restore":["a.txt"],"delete":["new.txt"],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"headMoved":true}),
    );
    assert!(
        visual.debug_bounds("turn-restore-outside").is_some(),
        "later edits that would be lost are named"
    );
    tap(&mut visual, "turn-restore-confirm");
    let apply = SessionsRequest::RestoreCheckpoint {
        session: "a".into(),
        target: RestoreTarget::Turn(1),
        preview: false,
    };
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Turn(1),
        false
    ));
    answer(
        &workspace,
        &mut visual,
        apply,
        4,
        json!({"applied":true,"restore":["a.txt"],"delete":["new.txt"],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"undo":"1764583265000"}),
    );
    assert!(visual.debug_bounds("turn-restore-status").is_some());
    tap(&mut visual, "turn-restore-undo");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Undo("1764583265000".into()),
        false
    ));
}

#[gpui::test]
fn a_failed_restore_offers_the_undo_it_names(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    answer(&workspace, &mut visual, list_request(), 1, list());
    tap(&mut visual, "turn-changes-badge-2");
    tap(&mut visual, "turn-restore");
    let preview = SessionsRequest::RestoreCheckpoint {
        session: "a".into(),
        target: RestoreTarget::Turn(2),
        preview: true,
    };
    answer(
        &workspace,
        &mut visual,
        preview,
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],"skipped":[]}),
    );
    assert!(visual.debug_bounds("turn-restore-outside").is_none());
    tap(&mut visual, "turn-restore-confirm");
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                request: SessionsRequest::RestoreCheckpoint {
                    session: "a".into(),
                    target: RestoreTarget::Turn(2),
                    preview: false,
                }
                .into(),
                number: 3,
                loading: false,
                error: Some("restoring stopped part way: disk full (undo: 1764583265000)".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("turn-restore-status").is_some());
    tap(&mut visual, "turn-restore-undo");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Undo("1764583265000".into()),
        false
    ));
}

#[gpui::test]
fn claude_stream_and_codex_keep_their_own_rewind_and_offer_no_restore(cx: &mut TestAppContext) {
    for (provider, transport) in [("claude", "stream"), ("codex", "stream")] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1200.), px(1600.)));
        show(&workspace, &mut visual, chat(provider, transport, "input"));
        answer(&workspace, &mut visual, list_request(), 1, list());
        tap(&mut visual, "turn-changes-badge-1");
        assert!(
            visual.debug_bounds("turn-changes-panel").is_some(),
            "{provider}"
        );
        assert!(visual.debug_bounds("turn-restore").is_none(), "{provider}");
        // The badge closes its panel again.
        // (The test platform keeps a removed element's debug bounds, so the
        // state is checked, as the rewind panel's tests do.)
        tap(&mut visual, "turn-changes-badge-1");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.turn_changes.open, None, "{provider}")
        });
    }
}

#[gpui::test]
fn restoring_waits_while_the_agent_works(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(
        &workspace,
        &mut visual,
        chat("opencode", "stream", "responding"),
    );
    answer(&workspace, &mut visual, list_request(), 1, list());
    tap(&mut visual, "turn-changes-badge-1");
    effects(&mut commands);
    tap(&mut visual, "turn-restore");
    assert!(
        !sessions_requests(&mut commands)
            .iter()
            .any(|r| matches!(r, SessionsRequest::RestoreCheckpoint { .. })),
        "no restore is asked for while the session works"
    );
}

#[gpui::test]
fn the_list_is_read_when_a_turn_ends_and_once_more_shortly_after(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(
        &workspace,
        &mut visual,
        chat("opencode", "stream", "responding"),
    );
    assert!(reads_list(&sessions_requests(&mut commands)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    assert!(
        reads_list(&sessions_requests(&mut commands)),
        "the turn's end reads the list"
    );
    visual.executor().advance_clock(
        crate::ui::sessions::turn_changes::REREAD_AFTER + std::time::Duration::from_millis(100),
    );
    visual.run_until_parked();
    assert!(
        reads_list(&sessions_requests(&mut commands)),
        "and once more a moment later"
    );
    // Nothing placed without timestamps on the transcript's side.
    let mut view = chat("opencode", "stream", "input");
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Write it"},
        {"kind":"assistant_text","text":"Done."}
    ]))
    .unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 9,
        first_seq: 8,
        items,
    });
    show(&workspace, &mut visual, view);
    answer(&workspace, &mut visual, list_request(), 2, list());
    assert!(visual.debug_bounds("turn-changes-badge-1").is_none());
}
