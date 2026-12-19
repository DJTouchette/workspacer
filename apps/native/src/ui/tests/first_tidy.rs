//! The Triage view's first tidy: a one-time offer to move lineages idle for
//! more than a week to Done (`sessionTriage.doneMany`), with an Undo that
//! restores exactly what the hub moved (`sessionTriage.restoreMany`).
//!
//! GPUI's test `debug_bounds` keeps a selector once it has been drawn, so
//! bounds prove the card appeared (and give click targets); that it left is
//! checked through the workspace's own state.
use super::*;
use serde_json::{Value, json};
use wks_native::requests::{Policy, RequestState, SessionsRequest};
use wks_native::shell::navigation::SidebarView;

const DAY: i64 = 24 * 60 * 60 * 1000;

fn row(id: &str, parent: &str, mode: &str, age_days: i64) -> Session {
    let now = timing::now_ms();
    let mut s = Session {
        id: id.into(),
        parent_session_id: parent.into(),
        label: id.into(),
        mode: Some(mode.into()),
        ..Default::default()
    };
    s.telemetry.started_at_ms = Some(now - age_days * DAY - DAY);
    s.telemetry.last_activity_ms = Some(now - age_days * DAY);
    s
}

/// `stale` week-old idle roots (`old0`…), and one lineage of each kind the
/// offer leaves alone: pinned, Later, Done, waiting on the user, working,
/// recently active, a child that is recent, and another machine's.
fn fleet(stale: usize) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    let mut roster: Vec<Session> = (0..stale)
        .map(|i| row(&format!("old{i}"), "", "stopped", 8 + i as i64))
        .collect();
    let mut asking = row("asking", "", "input", 9);
    asking.approval = Some(wks_native::wire::dto::session::approval(
        &json!({"toolName": "Edit"}),
    ));
    roster.extend([
        row("pinned", "", "stopped", 9),
        row("later", "", "stopped", 9),
        row("done", "", "stopped", 9),
        asking,
        row("busy", "", "working", 9),
        row("recent", "", "stopped", 1),
        row("parent", "", "stopped", 9),
        row("kid", "parent", "stopped", 2),
        row("hub:box/x", "", "stopped", 9),
    ]);
    view.sessions.roster = Arc::new(roster);
    view.sessions.set_archive(Some(Default::default()));
    view.sessions.set_unseen(Some(Default::default()));
    view.sessions.set_triage(Some(
        wks_native::wire::dto::session_sets::triage_set(&json!({
            "version": 4,
            "pinned": {"pinned": {"order": 0, "at": 1}},
            "later": {"later": {"until": null, "at": 1}},
            "done": {"done": {"at": 1}},
        }))
        .unwrap(),
    ));
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn in_view(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, sidebar: SidebarView) {
    workspace.update(visual, |this, cx| {
        this.settings.sidebar_view = sidebar;
        cx.notify();
    });
    visual.run_until_parked();
}

fn offer(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Option<Vec<String>> {
    workspace.read_with(visual, |this, _| {
        this.first_tidy_offer().map(|mut roots| {
            roots.sort();
            roots
        })
    })
}

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<SessionsRequest> {
    std::iter::from_fn(|| commands.try_effect().ok())
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Sessions(
                request @ (SessionsRequest::DoneMany { .. } | SessionsRequest::RestoreMany { .. }),
            )) => Some(request),
            _ => None,
        })
        .collect()
}

fn settled(
    view: &mut View,
    number: u64,
    request: SessionsRequest,
    value: Value,
    error: Option<&str>,
) {
    view.put_request(RequestState {
        number,
        request: request.into(),
        loading: false,
        value: Arc::new(value),
        error: error.map(str::to_owned),
    });
}

fn olds(n: usize) -> Vec<String> {
    let mut ids: Vec<String> = (0..n).map(|i| format!("old{i}")).collect();
    ids.sort();
    ids
}

/// A Triage-view window holding `view`.
fn triage_window(
    cx: &mut TestAppContext,
    view: View,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
) {
    let (workspace, mut visual, commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1600.), px(1200.)));
    workspace.update(&mut visual, |this, _| {
        this.settings.sidebar_view = SidebarView::Triage
    });
    show(&workspace, &mut visual, view);
    (workspace, visual, commands)
}

#[gpui::test]
fn offered_for_five_week_old_idle_lineages_and_nothing_else(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands) = triage_window(cx, fleet(5));
    // Pinned, Later, Done, waiting, working, recent, a lineage with a
    // recent child and another machine's are all left out.
    assert_eq!(offer(&workspace, &visual), Some(olds(5)));
    assert!(visual.debug_bounds("first-tidy").is_some());
    // Four are not enough.
    show(&workspace, &mut visual, fleet(4));
    assert_eq!(offer(&workspace, &visual), None);
    // Not in the Status view.
    show(&workspace, &mut visual, fleet(6));
    assert_eq!(offer(&workspace, &visual), Some(olds(6)));
    in_view(&workspace, &mut visual, SidebarView::Status);
    assert_eq!(offer(&workspace, &visual), None);
    in_view(&workspace, &mut visual, SidebarView::Triage);
    assert_eq!(offer(&workspace, &visual), Some(olds(6)));
    // Not while disconnected.
    let mut offline = fleet(6);
    offline.shell.connected = false;
    show(&workspace, &mut visual, offline);
    assert_eq!(offer(&workspace, &visual), None);
    // Not before the triage document is read (everything would look idle).
    let mut unread = fleet(6);
    unread.sessions.set_triage(None);
    show(&workspace, &mut visual, unread);
    assert_eq!(offer(&workspace, &visual), None);
    // A finished turn nobody has opened needs the user: not idle.
    let mut unseen = fleet(5);
    unseen.sessions.set_unseen(Some(
        wks_native::wire::dto::session_sets::unseen_set(&json!({
            "version": 1,
            "unseen": {"old0": timing::now_ms() - 8 * DAY},
        }))
        .unwrap(),
    ));
    show(&workspace, &mut visual, unseen);
    assert_eq!(offer(&workspace, &visual), None);
    // An archived one is not counted.
    let mut archived = fleet(5);
    archived.sessions.set_archive(Some(
        wks_native::wire::dto::session_sets::archive_set(&json!({
            "version": 1,
            "archived": {"old1": 1},
        }))
        .unwrap(),
    ));
    show(&workspace, &mut visual, archived);
    assert_eq!(offer(&workspace, &visual), None);
}

#[gpui::test]
fn move_sends_the_roots_and_undo_restores_what_the_hub_moved(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = triage_window(cx, fleet(6));
    requests(&mut commands);
    click(&mut visual, "first-tidy-move");
    let sent = requests(&mut commands);
    let [SessionsRequest::DoneMany { sessions }] = &sent[..] else {
        panic!("expected one doneMany, got {sent:?}");
    };
    let mut sessions = sessions.clone();
    sessions.sort();
    assert_eq!(sessions, olds(6));
    let request = SessionsRequest::DoneMany {
        sessions: sessions.clone(),
    };
    assert_eq!(request.key(), "session-tidy");
    assert_eq!(request.method(), Some("sessionTriage.doneMany"));
    assert!(request.never_superseded());

    // The hub moved four and skipped two; the Undo names what it moved.
    let mut view = fleet(6);
    settled(
        &mut view,
        3,
        request,
        json!({
            "version": 5,
            "done": {"old0": {"at": 1}, "old1": {"at": 1}, "old2": {"at": 1}, "old3": {"at": 1}},
            "applied": ["old0", "old1", "old2", "old3"],
            "skipped": [{"sessionId": "old4", "reason": "pinned"}, {"sessionId": "old5", "reason": "needsYou"}],
        }),
        None,
    );
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        let undo = this.first_tidy_undo().expect("an Undo");
        assert_eq!(undo.ids, ["old0", "old1", "old2", "old3"]);
        assert_eq!(
            crate::ui::sessions::first_tidy::moved_text(undo.ids.len(), undo.skipped),
            "Moved 4 (2 skipped)"
        );
        assert!(this.settings.first_tidy_decided, "remembered once moved");
    });
    assert_eq!(offer(&workspace, &visual), None);
    assert!(visual.debug_bounds("first-tidy-undo").is_some());
    assert_eq!(
        crate::ui::sessions::first_tidy::moved_text(6, 0),
        "Moved 6 to Done"
    );

    click(&mut visual, "first-tidy-undo-button");
    match &requests(&mut commands)[..] {
        [SessionsRequest::RestoreMany { sessions }] => {
            assert_eq!(sessions, &["old0", "old1", "old2", "old3"])
        }
        other => panic!("expected one restoreMany, got {other:?}"),
    }
    workspace.read_with(&visual, |this, _| assert!(this.first_tidy_undo().is_none()));
    // The same reply seen again does not offer it again.
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| assert!(this.first_tidy_undo().is_none()));
}

#[gpui::test]
fn the_undo_lapses_and_failures_say_why(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands) = triage_window(cx, fleet(6));
    let request = SessionsRequest::DoneMany { sessions: olds(6) };
    let mut view = fleet(6);
    settled(
        &mut view,
        1,
        request.clone(),
        json!({"version": 5, "applied": ["old0"], "skipped": []}),
        None,
    );
    show(&workspace, &mut visual, view);
    workspace.update(&mut visual, |this, _| {
        this.first_tidy.undo.as_mut().unwrap().until = timing::now_ms() - 1;
    });
    workspace.read_with(&visual, |this, _| assert!(this.first_tidy_undo().is_none()));

    // A failed move says why and leaves the offer for another try.
    workspace.update(&mut visual, |this, _| {
        this.settings.first_tidy_decided = false
    });
    let mut view = fleet(6);
    settled(&mut view, 2, request, Value::Null, Some("the hub is busy"));
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not move the sessions to Done: the hub is busy"
        );
        assert!(!this.settings.first_tidy_decided);
    });
    assert_eq!(offer(&workspace, &visual), Some(olds(6)));
    // A failed undo too.
    let mut view = fleet(6);
    settled(
        &mut view,
        3,
        SessionsRequest::RestoreMany {
            sessions: vec!["old0".into()],
        },
        Value::Null,
        Some("the hub is busy"),
    );
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not bring the sessions back: the hub is busy"
        )
    });
}

#[gpui::test]
fn not_now_is_remembered_on_this_device(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!("native-first-tidy-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (workspace, mut visual, mut commands) = triage_window(cx, fleet(6));
    workspace.update(&mut visual, |this, _| {
        this.settings_path = Some(path.clone())
    });
    assert!(visual.debug_bounds("first-tidy").is_some());
    click(&mut visual, "first-tidy-dismiss");
    assert!(
        requests(&mut commands).is_empty(),
        "Not now changes nothing on the hub"
    );
    workspace.read_with(&visual, |this, _| assert!(this.settings.first_tidy_decided));
    assert_eq!(offer(&workspace, &visual), None);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(r#""first_tidy_decided": true"#), "{saved}");
    // A later window on this device loads the answer and never offers it.
    let loaded = wks_native::shell::navigation::Settings::load(&path).unwrap();
    assert!(loaded.first_tidy_decided);
    workspace.update(&mut visual, |this, _| {
        this.settings = loaded;
        this.settings.sidebar_view = SidebarView::Triage;
    });
    show(&workspace, &mut visual, fleet(10));
    assert_eq!(offer(&workspace, &visual), None);
    // A settings file from before the offer reads as not yet answered.
    let older: wks_native::shell::navigation::Settings =
        serde_json::from_str(r#"{"sidebar_view":"triage"}"#).unwrap();
    assert!(!older.first_tidy_decided);
    let _ = std::fs::remove_file(&path);
}

#[gpui::test]
fn a_hub_without_the_bulk_move_is_not_offered_it(cx: &mut TestAppContext) {
    // A token whose tier does not list it.
    let mut limited = fleet(6);
    limited.shell.methods = Some(Arc::new(vec![
        "sessionTriage.get".into(),
        "sessionTriage.done".into(),
    ]));
    let (workspace, mut visual, _commands) = triage_window(cx, limited);
    assert_eq!(offer(&workspace, &visual), None);
    let mut tier = fleet(6);
    tier.shell.methods = Some(Arc::new(vec!["sessionTriage.*".into()]));
    show(&workspace, &mut visual, tier);
    assert_eq!(offer(&workspace, &visual), Some(olds(6)));

    // An older hub answers "unknown method": hidden, and not remembered,
    // so an updated hub may still offer it.
    let mut view = fleet(6);
    settled(
        &mut view,
        1,
        SessionsRequest::DoneMany { sessions: olds(6) },
        Value::Null,
        Some("unknown method: sessionTriage.doneMany"),
    );
    show(&workspace, &mut visual, view.clone());
    assert_eq!(offer(&workspace, &visual), None);
    workspace.read_with(&visual, |this, _| {
        assert!(!this.settings.first_tidy_decided);
        assert!(
            this.extras
                .notice
                .contains("cannot move sessions to Done in bulk")
        );
    });
    // A reconnect asks again.
    let mut offline = view.clone();
    offline.shell.connected = false;
    show(&workspace, &mut visual, offline);
    show(&workspace, &mut visual, view);
    assert_eq!(offer(&workspace, &visual), Some(olds(6)));
}
