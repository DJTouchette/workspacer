//! What a row says it wants or came to, and getting agents going again:
//! Continue, Allow for all, and End and resume.
use super::*;
use serde_json::{Value, json};
use wks_native::kernel::methods;

fn show(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    open: &str,
    rows: &[(&str, Value)],
) {
    let mut view = state(open);
    let roster = Arc::make_mut(&mut view.sessions.roster);
    for (id, row) in rows {
        let at = roster.iter().position(|s| s.id == *id).unwrap_or_else(|| {
            roster.push(Session {
                id: (*id).into(),
                label: (*id).into(),
                ..Default::default()
            });
            roster.len() - 1
        });
        roster[at].provider = "claude".into();
        wks_native::wire::dto::merge_session_row(&mut roster[at], row);
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn asks(cwd: &str, command: &str, request: &str) -> Value {
    json!({"mode":"approval","cwd":cwd,"pendingApproval":{"toolName":"Bash",
        "toolInput":{"command":command,"description":format!("Said for {request}")},
        "requestId":request}})
}

fn line(workspace: &Entity<Workspace>, visual: &VisualTestContext, id: &str) -> Option<String> {
    workspace.read_with(visual, |this, _| {
        let roster = &this.view.sessions.roster;
        this.row_line(roster.iter().find(|s| s.id == id).unwrap())
    })
}

fn acted(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<(String, Value, String)> {
    effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Act { session, action } => {
                let (method, params) = action.wire(session.as_str());
                Some((method.to_owned(), params, session.to_string()))
            }
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_row_that_needs_you_says_what_for_and_is_taller(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    show(
        &workspace,
        &mut visual,
        "a",
        &[("b", json!({"mode":"input"}))],
    );
    assert_eq!(line(&workspace, &visual, "b"), None);
    let plain = bounds_of(&mut visual, "sidebar-session-1").size.height;
    show(
        &workspace,
        &mut visual,
        "a",
        &[("b", asks("/work", "npm test", "r1"))],
    );
    assert_eq!(
        line(&workspace, &visual, "b").as_deref(),
        Some("Bash: npm test")
    );
    let text = bounds_of(&mut visual, "sidebar-line-0");
    let row = bounds_of(&mut visual, "sidebar-session-0");
    assert!(row.size.height > plain);
    assert!(
        text.bottom() <= row.bottom(),
        "the line fits: {text:?} {row:?}"
    );
    show(
        &workspace,
        &mut visual,
        "a",
        &[(
            "b",
            json!({"mode":"responding","browserAsk":{"id":"1","site":"https://a.test"}}),
        )],
    );
    assert_eq!(
        line(&workspace, &visual, "b").as_deref(),
        Some("Open https://a.test in its browser?")
    );
}

#[gpui::test]
fn a_cut_off_turn_goes_on_from_its_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let turn = |outcome: &str| json!({"mode":"input","lastTurn":{"outcome":outcome,"at":5}});
    show(&workspace, &mut visual, "a", &[("b", turn("failed"))]);
    assert!(visual.debug_bounds("sidebar-continue-0").is_none());
    show(&workspace, &mut visual, "a", &[("b", turn("interrupted"))]);
    effects(&mut commands);
    click(&mut visual, "sidebar-continue-0");
    let sent = effects(&mut commands);
    let at = |wanted: &dyn Fn(&Command) -> bool| sent.iter().position(wanted);
    let opened = at(&|c| matches!(c, Command::Select(id) if id == "b")).unwrap();
    let went_on =
        at(&|c| matches!(c, Command::Act { session, action: Action::Continue } if session == "b"));
    assert!(went_on.is_some_and(|at| at > opened), "opened, then sent");
}

#[gpui::test]
fn a_silent_agent_says_so_on_its_row_and_in_the_chat(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let working = |more: Value| {
        let mut row = json!({"mode":"responding"});
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        row
    };
    show(&workspace, &mut visual, "a", &[("a", working(json!({})))]);
    assert!(visual.debug_bounds("sidebar-status-0").is_none(), "loader");
    let since = wks_native::conversation::timing::now_ms() - 6 * 60_000 - 5_000;
    let quiet = json!({"quietSince":since});
    show(&workspace, &mut visual, "a", &[("a", working(quiet))]);
    assert!(visual.debug_bounds("sidebar-status-0").is_some());
    let said = workspace.read_with(&visual, |this, _| {
        assert!(this.cache.clock.is_some(), "the minutes are counted");
        this.quiet_label(wks_native::conversation::timing::now_ms())
    });
    assert_eq!(said.as_deref(), Some("No activity for 6 min"));
}

#[gpui::test]
fn an_agent_deaf_to_the_interrupt_can_be_ended_and_resumed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let row = json!({"mode":"responding"});
    show(&workspace, &mut visual, "a", &[("a", row)]);
    assert!(visual.debug_bounds("deaf-card").is_none());
    let row = json!({"mode":"responding","interruptUnanswered":5});
    show(&workspace, &mut visual, "a", &[("a", row)]);
    effects(&mut commands);
    click(&mut visual, "end-and-resume");
    let [(method, params, _)] = &acted(&mut commands)[..] else {
        panic!("one call");
    };
    assert_eq!(method, methods::SESSIONS_END_AND_RESUME);
    assert_eq!(params, &json!({"sessionId":"a"}));
}

#[gpui::test]
fn the_same_command_is_allowed_for_all_that_wait_on_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let mut tree = asks("/trees/c", "npm test", "r3");
    tree["projectCwd"] = json!("/work");
    let rows = [
        ("a", asks("/work", "npm test", "r1")),
        ("b", asks("/work/", "npm test", "r2")),
        ("c", tree),
        ("d", asks("/other", "npm test", "r4")),
        ("e", asks("/work", "npm test -- --watch", "r5")),
        ("hub:x/f", asks("/work", "npm test", "r6")),
    ];
    show(&workspace, &mut visual, "a", &rows[..1]);
    assert!(visual.debug_bounds("approve-same").is_none(), "only one");
    show(&workspace, &mut visual, "a", &rows);
    effects(&mut commands);
    click(&mut visual, "approve-same");
    let [(method, params, _)] = &acted(&mut commands)[..] else {
        panic!("one call");
    };
    assert_eq!(method, methods::SESSIONS_APPROVE_SAME);
    assert_eq!(
        params,
        &json!({"items":[
            {"sessionId":"a","requestId":"r1"},
            {"sessionId":"b","requestId":"r2"},
            {"sessionId":"c","requestId":"r3"},
        ]})
    );
}
