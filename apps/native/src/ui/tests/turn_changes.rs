//! Turn checkpoints in the chat: the card under each recorded turn, its
//! files and their diffs, and "Restore files to before this turn" (preview, the
//! later-edits warning, a confirm bound to the preview, Undo through a
//! preview, Undo withdrawn once the agent works again), also from a Claude
//! message; who shared the folder; when the list is read; the stalled notice.
use super::*;
use serde_json::json;
use wks_native::sessions::checkpoints::RestoreTarget;

const T1: &str = "2026-12-01T10:00:00Z";
const T1_END: &str = "2026-12-01T10:00:05Z";
const T2: &str = "2026-12-01T10:01:00Z";
const T2_END: &str = "2026-12-01T10:01:03Z";
const TREE: &str = "1111111111111111111111111111111111111111";
const TREE2: &str = "2222222222222222222222222222222222222222";
const UNDO: &str = "1764583265000";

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

/// Every Sessions request sent, the checkpoint list reads included.
fn sessions_requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<SessionsRequest> {
    std::iter::from_fn(|| commands.try_recv().ok())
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

/// `requests` is exactly one restore of session "a" with this target,
/// confirming `want_tree` (an apply) or not (a preview).
fn one_restore(
    requests: &[SessionsRequest],
    want: &RestoreTarget,
    want_tree: Option<&str>,
) -> bool {
    matches!(requests, [SessionsRequest::RestoreCheckpoint { session, target, preview, confirms }]
        if session == "a" && target == want && *preview == want_tree.is_none()
            && confirms.as_deref() == want_tree)
}

fn restore(target: RestoreTarget, confirms: Option<&str>) -> SessionsRequest {
    SessionsRequest::RestoreCheckpoint {
        session: "a".into(),
        target,
        preview: confirms.is_none(),
        confirms: confirms.map(str::to_owned),
    }
}

/// Session "a" with turn 1's panel open and its restore applied, Undo
/// offered.
fn restored(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    show(workspace, visual, chat("opencode", "stream", "input"));
    answer(workspace, visual, list_request(), 1, list());
    tap(visual, "turn-changes-badge-1");
    tap(visual, "turn-restore");
    answer(
        workspace,
        visual,
        restore(RestoreTarget::Turn(1), None),
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],
            "skipped":[],"previewTree":TREE}),
    );
    tap(visual, "turn-restore-confirm");
    answer(
        workspace,
        visual,
        restore(RestoreTarget::Turn(1), Some(TREE)),
        3,
        json!({"applied":true,"restore":["a.txt"],"delete":[],"recreate":[],
            "skipped":[],"undo":UNDO}),
    );
    sessions_requests(commands);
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
    let preview = restore(RestoreTarget::Turn(1), None);
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Turn(1),
        None
    ));
    assert!(visual.debug_bounds("turn-restore-confirm").is_none());
    answer(
        &workspace,
        &mut visual,
        preview,
        3,
        json!({"applied":false,"restore":["a.txt"],"delete":["new.txt"],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"headMoved":true,"previewTree":TREE}),
    );
    assert!(visual.debug_bounds("turn-restore-pulled").is_none());
    assert!(
        visual.debug_bounds("turn-restore-outside").is_some(),
        "later edits that would be lost are named"
    );
    tap(&mut visual, "turn-restore-confirm");
    assert!(
        one_restore(
            &sessions_requests(&mut commands),
            &RestoreTarget::Turn(1),
            Some(TREE)
        ),
        "the confirm names the tree its preview compared"
    );
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(1), Some(TREE)),
        4,
        json!({"applied":true,"restore":["a.txt"],"delete":["new.txt"],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"undo":UNDO}),
    );
    assert!(visual.debug_bounds("turn-restore-status").is_some());

    // Undo previews first; with nothing changed since, it goes straight on.
    tap(&mut visual, "turn-restore-undo");
    let undo = RestoreTarget::Undo(UNDO.into());
    assert!(one_restore(&sessions_requests(&mut commands), &undo, None));
    answer(
        &workspace,
        &mut visual,
        restore(undo.clone(), None),
        5,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":["new.txt"],
            "skipped":[],"outsideChanges":[],"previewTree":TREE2}),
    );
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &undo,
        Some(TREE2)
    ));
}

#[gpui::test]
fn a_card_arriving_at_the_end_of_the_chat_is_not_left_behind_the_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(420.)));
    let mut view = chat("opencode", "stream", "input");
    let long = "A line of the answer.\n\n".repeat(40);
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Write it","timestamp":T1},
        {"kind":"assistant_text","text":long,"timestamp":T1_END},
        {"kind":"user_message","text":"Again","timestamp":T2},
        {"kind":"assistant_text","text":long,"timestamp":T2_END}
    ]))
    .unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    show(&workspace, &mut visual, view);
    answer(&workspace, &mut visual, list_request(), 1, list());
    let card = visual.debug_bounds("turn-changes-badge-2").unwrap();
    let reading_bottom = workspace.read_with(&visual, |this, _| {
        this.list.viewport_bounds().bottom() - this.dock_height()
    });
    assert!(
        card.bottom() <= reading_bottom,
        "{card:?} ends below {reading_bottom:?}"
    );

    // Opened there, a card that fits is brought into view as well.
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.run_until_parked();
    tap(&mut visual, "turn-changes-badge-2");
    answer(
        &workspace,
        &mut visual,
        SessionsRequest::TurnDiff {
            session: "a".into(),
            turn: 2,
        },
        2,
        json!({"sessionId":"a","turn":2,"truncated":false,"headMoved":false,
            "files":[{"path":"a.txt","status":"modified","insertions":1,"deletions":0,"binary":false}],
            "patch":"diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n one\n+two\n"}),
    );
    let panel = visual.debug_bounds("turn-changes-panel").unwrap();
    let reading_bottom = workspace.read_with(&visual, |this, _| {
        this.list.viewport_bounds().bottom() - this.dock_height()
    });
    assert!(
        panel.bottom() <= reading_bottom,
        "{panel:?} ends below {reading_bottom:?}"
    );
}

#[gpui::test]
fn a_large_turn_lists_its_files_and_opens_each_diff_from_its_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    answer(&workspace, &mut visual, list_request(), 1, list());
    tap(&mut visual, "turn-changes-badge-1");
    let file = |path: &str, insertions: u64| json!({"path":path,"status":"modified","insertions":insertions,"deletions":0,"binary":false});
    answer(
        &workspace,
        &mut visual,
        SessionsRequest::TurnDiff {
            session: "a".into(),
            turn: 1,
        },
        2,
        json!({"sessionId":"a","turn":1,"truncated":true,"headMoved":false,
            "files":[file("src/a.txt", 1), file("src/b.txt", 60)],
            "patch":"diff --git a/src/a.txt b/src/a.txt\n--- a/src/a.txt\n+++ b/src/a.txt\n@@ -0,0 +1 @@\n+one\n"}),
    );
    assert!(visual.debug_bounds("turn-changes-file-0").is_some());
    assert!(visual.debug_bounds("turn-changes-file-1").is_some());
    assert!(
        visual.debug_bounds("turn-changes-diff").is_none(),
        "a large turn opens as a list"
    );
    // The second file was cut from the patch: its row opens a note instead.
    tap(&mut visual, "turn-changes-file-1");
    assert!(visual.debug_bounds("turn-changes-diff").is_none());
    tap(&mut visual, "turn-changes-file-0");
    assert!(visual.debug_bounds("turn-changes-diff").is_some());
    let open = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            this.chat.open.get("turn-file:a:1:src/a.txt").copied()
        })
    };
    assert_eq!(open(&visual), Some(true));
    tap(&mut visual, "turn-changes-file-0");
    assert_eq!(open(&visual), Some(false));
}

#[gpui::test]
fn a_recorded_turn_marks_what_only_the_folder_shows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let file = |path: &str, via: &str| {
        json!({"kind": "file", "id": path, "path": path, "change": "modified", "via": via,
            "timestamp": T1_END})
    };
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Write it","timestamp":T1},
        file("/w/src/a.txt", "tool"),
        {"kind":"assistant_text","text":"Done.","timestamp":T1_END},
        {"kind":"user_message","text":"Again","timestamp":T2},
        // The folder was looked at once the next turn ran.
        file("/w/b.txt", "folder"),
        {"kind":"assistant_text","text":"Again done.","timestamp":T2_END}
    ]))
    .unwrap();
    let mut view = chat("opencode", "stream", "input");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    let mut recorded = list();
    recorded["repo"] = json!("/w");
    view.put_request(RequestState {
        request: list_request().into(),
        number: 1,
        loading: false,
        error: None,
        value: Arc::new(recorded),
    });
    show(&workspace, &mut visual, view);
    assert!(
        visual.debug_bounds("turn-files-1").is_none(),
        "one card for a turn"
    );
    tap(&mut visual, "turn-changes-badge-1");
    let request = SessionsRequest::TurnDiff {
        session: "a".into(),
        turn: 1,
    };
    let of = |path: &str| {
        json!({"path": path, "status": "modified", "insertions": 50, "deletions": 0,
            "binary": false})
    };
    let diff = json!({"sessionId": "a", "turn": 1, "patch": "",
        "files": [of("b.txt"), of("src/a.txt")]});
    answer(&workspace, &mut visual, request, 2, diff);
    let note = visual.debug_bounds("file-during-turn").expect("marked");
    let row = visual.debug_bounds("turn-changes-file-0").unwrap();
    assert!(note.top() >= row.top() && note.bottom() <= row.bottom());
    let tool = workspace.read_with(&visual, |this, _| this.notes_of_turn(1, "/w"));
    assert_eq!(tool.into_keys().collect::<Vec<_>>(), ["b.txt"]);
}

#[gpui::test]
fn a_message_into_a_running_turn_leaves_it_one_card(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Write it","timestamp":T1},
        {"kind":"assistant_text","text":"On it.","timestamp":T1_END},
        {"kind":"file","id":"/w/a","path":"/w/a","change":"modified","via":"tool"},
        {"kind":"user_message","text":"In blue","timestamp":T2},
        {"kind":"assistant_text","text":"Done.","timestamp":T2_END}
    ]))
    .unwrap();
    let mut view = chat("opencode", "stream", "input");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    for (started, cards) in [(ms(T2), 1), (ms(T1), 0)] {
        let mut view = view.clone();
        view.put_request(RequestState {
            request: list_request().into(),
            number: 1 + started as u64,
            loading: false,
            error: None,
            value: Arc::new(json!({"sessionId":"a","enabled":true,"available":true,
                "turns":[{"turn":1,"complete":true,"files":1,"insertions":1,"deletions":0,
                    "startedAt":started,"anchorAt":ms(T2_END)}]})),
        });
        show(&workspace, &mut visual, view);
        let shown = visual
            .update(|_, cx| workspace.update(cx, |this, cx| this.render_turn_end(1, cx).is_some()));
        assert_eq!(usize::from(shown), cards);
    }
}

#[gpui::test]
fn an_undo_after_later_edits_shows_them_and_waits_for_a_confirm(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    restored(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "turn-restore-undo");
    let undo = RestoreTarget::Undo(UNDO.into());
    sessions_requests(&mut commands);
    answer(
        &workspace,
        &mut visual,
        restore(undo.clone(), None),
        4,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"previewTree":TREE2}),
    );
    assert!(
        sessions_requests(&mut commands).is_empty(),
        "nothing applied without a confirm"
    );
    assert!(visual.debug_bounds("turn-restore-outside").is_some());
    tap(&mut visual, "turn-restore-confirm");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &undo,
        Some(TREE2)
    ));
}

#[gpui::test]
fn undo_is_withdrawn_once_the_agent_starts_its_next_turn(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    restored(&workspace, &mut visual, &mut commands);
    assert!(visual.debug_bounds("turn-restore-undo").is_some());
    workspace.read_with(&visual, |this, _| {
        assert!(!this.turn_changes.undo_withdrawn)
    });
    show(
        &workspace,
        &mut visual,
        chat("opencode", "stream", "responding"),
    );
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.turn_changes.undo_withdrawn,
            "the next turn withdrew it"
        )
    });
    sessions_requests(&mut commands);
    // (The test platform keeps a removed element's debug bounds: a click
    // there must not reach an Undo.)
    tap(&mut visual, "turn-restore-undo");
    assert!(
        !sessions_requests(&mut commands)
            .iter()
            .any(|r| matches!(r, SessionsRequest::RestoreCheckpoint { .. })),
        "no Undo after the agent worked again"
    );
}

#[gpui::test]
fn a_confirm_refused_as_stale_offers_to_check_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    answer(&workspace, &mut visual, list_request(), 1, list());
    tap(&mut visual, "turn-changes-badge-1");
    tap(&mut visual, "turn-restore");
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(1), None),
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],
            "skipped":[],"previewTree":TREE}),
    );
    tap(&mut visual, "turn-restore-confirm");
    sessions_requests(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                request: restore(RestoreTarget::Turn(1), Some(TREE)).into(),
                number: 3,
                loading: false,
                error: Some(
                    "the files changed since the preview; preview the restore again".into(),
                ),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    tap(&mut visual, "turn-restore-again");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Turn(1),
        None
    ));
}

#[gpui::test]
fn captures_that_keep_being_skipped_are_said_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    let mut stalled = list();
    stalled["stalled"] = json!({"count":3,"reason":"a merge is in progress"});
    answer(&workspace, &mut visual, list_request(), 1, stalled);
    assert!(visual.debug_bounds("dismiss-checkpoints-notice").is_some());
    tap(&mut visual, "dismiss-checkpoints-notice");
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.extras
                .dismissed_notices
                .iter()
                .any(|(slot, text)| *slot == "checkpoints" && text.contains("merge")),
            "dismissed, it stays away while the same reason holds"
        )
    });
}

#[gpui::test]
fn a_failed_restore_offers_the_undo_it_names(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    answer(&workspace, &mut visual, list_request(), 1, list());
    tap(&mut visual, "turn-changes-badge-2");
    tap(&mut visual, "turn-restore");
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(2), None),
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],"skipped":[],
            "pulledFiles":2,"switched":{"from":"main","to":"release"},"previewTree":TREE}),
    );
    assert!(visual.debug_bounds("turn-restore-pulled").is_some());
    assert!(visual.debug_bounds("turn-restore-switched").is_some());
    assert!(visual.debug_bounds("turn-restore-outside").is_none());
    tap(&mut visual, "turn-restore-confirm");
    sessions_requests(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                request: restore(RestoreTarget::Turn(2), Some(TREE)).into(),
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
        &RestoreTarget::Undo(UNDO.into()),
        None
    ));
}

#[gpui::test]
fn claude_and_codex_offer_the_restore_too(cx: &mut TestAppContext) {
    for (provider, transport) in [("claude", "stream"), ("claude", "pty"), ("codex", "stream")] {
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1200.), px(1600.)));
        show(&workspace, &mut visual, chat(provider, transport, "input"));
        answer(&workspace, &mut visual, list_request(), 1, list());
        tap(&mut visual, "turn-changes-badge-1");
        sessions_requests(&mut commands);
        tap(&mut visual, "turn-restore");
        assert!(
            one_restore(
                &sessions_requests(&mut commands),
                &RestoreTarget::Turn(1),
                None
            ),
            "{provider} {transport}"
        );
        // The badge closes its panel again.
        // (The test platform keeps a removed element's debug bounds, so the
        // state is checked, as the rewind panel's tests do.)
        tap(&mut visual, "turn-changes-badge-1");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.turn_changes.open, None, "{provider}")
        });
    }
}

/// [`chat`] on Claude, its messages named so they can be rewound to.
fn named(steered: bool) -> View {
    let mut view = chat("claude", "stream", "input");
    let mut items = vec![
        json!({"kind":"user_message","text":"Write it","timestamp":T1,"uuid":"u-1"}),
        json!({"kind":"assistant_text","text":"Done.","timestamp":T1_END}),
        json!({"kind":"user_message","text":"Again","timestamp":T2,"uuid":"u-2"}),
        json!({"kind":"assistant_text","text":"Again done.","timestamp":T2_END}),
    ];
    if steered {
        // Sent into the first turn, whose card then follows this message.
        items.insert(
            1,
            json!({"kind":"user_message","text":"and this","timestamp":"2026-12-01T10:00:02Z","receipt_uuid":"r-1"}),
        );
    }
    let items: Vec<Item> = serde_json::from_value(items.into()).unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

#[gpui::test]
fn rewinding_a_claude_message_restores_its_recorded_turn(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, named(true));
    answer(&workspace, &mut visual, list_request(), 1, list());
    workspace.read_with(&visual, |this, _| {
        let rows = &this.view.conversation.transcript.rows;
        let turns: Vec<_> = rows.iter().map(|r| this.turn_of_message(r.key)).collect();
        assert_eq!(turns[0], Some(1), "past the message steered into it");
        assert_eq!(turns[3], Some(2));
    });
    sessions_requests(&mut commands);
    let first = workspace.read_with(&visual, |this, _| {
        this.view.conversation.transcript.rows[0].clone()
    });
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.open_message_action(
                first.key,
                first.uuid.clone(),
                session_tools::MessageActionKind::Rewind,
                cx,
            )
        })
    });
    visual.run_until_parked();
    assert!(
        one_restore(
            &sessions_requests(&mut commands),
            &RestoreTarget::Turn(1),
            None
        ),
        "the engine's snapshot, not Claude's own rewind"
    );
    // A hand edit made since is named, and what a shell command created goes.
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(1), None),
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":["from-shell.txt"],"recreate":[],
            "skipped":[],"outsideChanges":["a.txt"],"previewTree":TREE}),
    );
    assert!(visual.debug_bounds("message-action-panel").is_some());
    assert!(visual.debug_bounds("turn-restore-outside").is_some());
    tap(&mut visual, "turn-restore-confirm");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Turn(1),
        Some(TREE)
    ));
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(1), Some(TREE)),
        3,
        json!({"applied":true,"restore":["a.txt"],"delete":["from-shell.txt"],"recreate":[],
            "skipped":[],"undo":UNDO}),
    );
    tap(&mut visual, "turn-restore-undo");
    assert!(one_restore(
        &sessions_requests(&mut commands),
        &RestoreTarget::Undo(UNDO.into()),
        None
    ));
}

#[gpui::test]
fn a_claude_message_with_no_recorded_turn_warns_about_claudes_own_rewind(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, named(false));
    let mut only_second = list();
    only_second["turns"].as_array_mut().unwrap().remove(0);
    answer(&workspace, &mut visual, list_request(), 1, only_second);
    sessions_requests(&mut commands);
    let first = workspace.read_with(&visual, |this, _| {
        this.view.conversation.transcript.rows[0].clone()
    });
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.open_message_action(
                first.key,
                first.uuid.clone(),
                session_tools::MessageActionKind::Rewind,
                cx,
            )
        })
    });
    visual.run_until_parked();
    let asked = sessions_requests(&mut commands);
    let [preview @ SessionsRequest::RewindFiles { preview: true, .. }] = asked.as_slice() else {
        panic!("{} requests", asked.len());
    };
    answer(
        &workspace,
        &mut visual,
        preview.clone(),
        2,
        json!({"ok":true,"result":{"canRewind":true,"filesChanged":["/w/a.rs"],"insertions":0,"deletions":3}}),
    );
    assert!(visual.debug_bounds("rewind-files-limits").is_some());
}

#[gpui::test]
fn a_shared_folder_is_said_on_the_card_and_before_a_restore(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("claude", "stream", "input"));
    let mut shared = list();
    shared["turns"][0]["sharedWith"] = json!(["b", "gone"]);
    answer(&workspace, &mut visual, list_request(), 1, shared);
    tap(&mut visual, "turn-changes-badge-2");
    assert!(
        visual.debug_bounds("turn-changes-shared").is_none(),
        "that turn was alone in the folder"
    );
    tap(&mut visual, "turn-changes-badge-1");
    assert!(visual.debug_bounds("turn-changes-shared").is_some());
    tap(&mut visual, "turn-restore");
    answer(
        &workspace,
        &mut visual,
        restore(RestoreTarget::Turn(1), None),
        2,
        json!({"applied":false,"restore":["a.txt"],"delete":[],"recreate":[],"skipped":[],
            "outsideChanges":[],"sharedWith":["b"],"previewTree":TREE}),
    );
    assert!(visual.debug_bounds("turn-restore-shared").is_some());
    assert!(visual.debug_bounds("turn-restore-outside").is_none());
}

/// Opened just after its turn ended: this window never saw it end, and the
/// first answer comes from before the engine recorded the turn.
#[gpui::test]
fn a_chat_opened_as_its_turn_is_recorded_reads_until_it_is(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("claude", "stream", "input"));
    let wait = |visual: &mut VisualTestContext| {
        visual.executor().advance_clock(
            crate::ui::sessions::turn_changes::REREAD_AFTER + std::time::Duration::from_millis(100),
        );
        visual.run_until_parked();
    };
    sessions_requests(&mut commands);
    let mut early = list();
    early["working"] = json!(true);
    early["turns"].as_array_mut().unwrap().pop();
    for number in 1..=3 {
        answer(
            &workspace,
            &mut visual,
            list_request(),
            number,
            early.clone(),
        );
        assert!(!reads_list(&sessions_requests(&mut commands)));
        wait(&mut visual);
        assert!(reads_list(&sessions_requests(&mut commands)), "{number}");
    }
    answer(&workspace, &mut visual, list_request(), 4, list());
    assert!(visual.debug_bounds("turn-changes-badge-2").is_some());
    wait(&mut visual);
    assert!(
        !reads_list(&sessions_requests(&mut commands)),
        "recorded: no more reads"
    );
    // One that never settles is not asked about for ever.
    let mut asked = 0;
    for number in 5..40 {
        answer(
            &workspace,
            &mut visual,
            list_request(),
            number,
            early.clone(),
        );
        wait(&mut visual);
        asked += usize::from(reads_list(&sessions_requests(&mut commands)));
    }
    assert!((5..20).contains(&asked), "{asked}");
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
    sessions_requests(&mut commands);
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

/// The badge lands seconds after its turn ends. A chat at its end stays there,
/// with the badge in view; a reader of history is not moved.
#[gpui::test]
fn a_badge_that_arrives_late_stays_above_the_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(460.)));
    show(&workspace, &mut visual, chat("claude", "pty", "input"));
    answer(&workspace, &mut visual, list_request(), 1, list());
    let badge = visual.debug_bounds("turn-changes-badge-2").unwrap();
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow);
        let dock = this.composer_dock_bounds;
        assert!(badge.bottom() <= dock.top(), "{badge:?} under {dock:?}");
    });

    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(700.), px(150.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(120.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let before = workspace.read_with(&visual, |this, _| {
        assert!(!this.follow, "reading history");
        this.list.logical_scroll_top()
    });
    let mut fewer = list();
    fewer["turns"].as_array_mut().unwrap().pop();
    answer(&workspace, &mut visual, list_request(), 2, fewer);
    workspace.read_with(&visual, |this, _| {
        let after = this.list.logical_scroll_top();
        assert_eq!(
            (after.item_ix, after.offset_in_item),
            (before.item_ix, before.offset_in_item)
        );
    });
}

#[gpui::test]
fn lines_of_a_turns_diff_are_quoted_copied_and_opened(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    use wks_native::requests::WorkspaceRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    show(&workspace, &mut visual, chat("opencode", "stream", "input"));
    let mut listed = list();
    listed["repo"] = json!("/repo");
    answer(&workspace, &mut visual, list_request(), 1, listed);
    tap(&mut visual, "turn-changes-badge-1");
    answer(
        &workspace,
        &mut visual,
        SessionsRequest::TurnDiff {
            session: "a".into(),
            turn: 1,
        },
        2,
        json!({"sessionId":"a","turn":1,"truncated":false,
            "files":[{"path":"src/a.txt","status":"modified","insertions":3,"deletions":1,"binary":false}],
            "patch":"diff --git a/src/a.txt b/src/a.txt\n--- a/src/a.txt\n+++ b/src/a.txt\n@@ -7,2 +7,4 @@\n keep\n-one\n+two\n+three\n+four\n"}),
    );
    // Rows 0-3 are headings; keep is 4, -one 5, +two 6, +three 7, +four 8.
    let line = |visual: &mut VisualTestContext, ix: usize| {
        let row = bounds_of(visual, &format!("diff-line-{ix}"));
        gpui::point(row.left() + px(140.), row.center().y)
    };
    assert!(visual.debug_bounds("diff-line-3").is_none(), "a heading");
    // Drag from three up to two, then ask for the text.
    let (from, to) = (line(&mut visual, 7), line(&mut visual, 6));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("diff-pick").is_none(),
        "not while dragging"
    );
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    tap(&mut visual, "diff-pick-copy");
    assert_eq!(
        visual
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("two\nthree")
    );
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("diff-pick").is_none());

    // A click, then Shift+click further on.
    let (from, to) = (line(&mut visual, 6), line(&mut visual, 8));
    visual.simulate_click(from, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_click(to, Modifiers::shift());
    visual.run_until_parked();
    sessions_requests(&mut commands);
    tap(&mut visual, "diff-pick-quote");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.unsent().quotes["a"],
            ["src/a.txt:8-10\ntwo\nthree\nfour"]
        );
    });
    visual.update(|window, cx| {
        assert!(
            workspace
                .read(cx)
                .composer
                .focus_handle(cx)
                .is_focused(window)
        )
    });

    // One line opens the file there.
    let at = line(&mut visual, 7);
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
    effects(&mut commands);
    tap(&mut visual, "diff-pick-open");
    assert!(effects(&mut commands).iter().any(|c| matches!(c,
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::FilePreview { target, .. }))
            if target.path == "/repo/src/a.txt" && target.line == Some(9))));
}
