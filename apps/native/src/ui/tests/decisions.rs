//! Decisions in the chat: the pending card at the end of the transcript, and
//! the chip, receipt or line it becomes.
use super::*;

fn items(value: serde_json::Value) -> Vec<Item> {
    serde_json::from_value(value).unwrap()
}

fn view_of(value: serde_json::Value) -> View {
    let mut view = state("a");
    let items = items(value);
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

fn long_chat() -> serde_json::Value {
    (0..40)
        .map(
            |i| serde_json::json!({"kind":"assistant_text","text":format!("Message {i}\n\nMore.")}),
        )
        .collect()
}

fn ask_permission(view: &mut View, id: &str, command: &str) {
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.provider = "claude".into();
    session.approval = Some(wks_native::wire::dto::session::approval(
        &serde_json::json!({"toolName": "Bash", "toolInput": {"command": command}}),
    ));
    session.pending_request_id = Some(id.into());
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    repaint(visual);
}

/// Bounds outlive what they named: forget them, so an absence is one.
fn repaint(visual: &mut VisualTestContext) {
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

#[gpui::test]
fn a_pending_permission_is_a_card_in_the_chat_and_folds_into_its_call(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let call =
        serde_json::json!({"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}});
    let mut view = view_of(serde_json::json!([{"kind":"user_message","text":"go"}, call]));
    ask_permission(&mut view, "r1", "ls");
    show(&workspace, &mut visual, view);
    effects(&mut commands);
    let card = visual.debug_bounds("approval-card").unwrap();
    let row = visual.debug_bounds("last-transcript-row").unwrap();
    let dock = visual.debug_bounds("conversation-dock").unwrap();
    assert!(card.top() > row.top() && card.bottom() <= row.bottom() + px(1.));
    assert!(
        card.bottom() <= dock.top() + px(1.),
        "clear of the composer"
    );
    click(&mut visual, "approve");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::Approve(true, Some(id)), .. }] if id.as_str() == "r1"));

    let settled = |outcome: &str, note: &str| {
        serde_json::json!([{"kind":"user_message","text":"go"}, call,
            {"kind":"decision","subject":"approval","outcome":outcome,"tool_use_id":"t1","note":note},
            {"kind":"tool_result","tool_use_id":"t1","content":"x","is_error":outcome == "denied"}])
    };
    show(&workspace, &mut visual, view_of(settled("allowed", "")));
    assert!(visual.debug_bounds("approval-card").is_none());
    assert!(visual.debug_bounds("decision-allowed").is_some());
    assert!(visual.debug_bounds("decision-note").is_none());
    // A denial says so in place of a failure, with its note, and stays shut.
    show(
        &workspace,
        &mut visual,
        view_of(settled("denied", "Not here")),
    );
    assert!(visual.debug_bounds("decision-denied").is_some());
    assert!(visual.debug_bounds("decision-note").is_some());
    assert!(visual.debug_bounds("tool-details").is_none());
    // Simplified chat folds the work into a closed line, never the denial.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.simplified_chat = true;
            this.remeasure_chat();
            cx.notify();
        })
    });
    repaint(&mut visual);
    assert!(visual.debug_bounds("work-line").is_some());
    assert!(visual.debug_bounds("decision-line").is_some());
    assert!(visual.debug_bounds("decision-note").is_some());
}

#[gpui::test]
fn a_card_out_of_view_leaves_a_way_back_to_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    show(&workspace, &mut visual, view_of(long_chat()));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.pause_follow();
            this.list.scroll_to(ListOffset {
                item_ix: 2,
                offset_in_item: px(0.),
            });
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("jump-latest").is_some());
    let reading = workspace.read_with(&visual, |this, _| this.list.logical_scroll_top());
    let mut view = view_of(long_chat());
    ask_permission(&mut view, "r1", "ls");
    show(&workspace, &mut visual, view);
    // The reader keeps their place; the pill stands in for the card.
    let still = workspace.read_with(&visual, |this, _| this.list.logical_scroll_top());
    assert_eq!(still.item_ix, reading.item_ix);
    assert!(visual.debug_bounds("waiting-on-you").is_some());
    assert!(visual.debug_bounds("jump-latest").is_none());
    click(&mut visual, "waiting-on-you");
    repaint(&mut visual);
    let card = visual.debug_bounds("approval-card").unwrap();
    assert!(card.bottom() <= visual.debug_bounds("conversation-dock").unwrap().top() + px(1.));
    assert!(visual.debug_bounds("waiting-on-you").is_none());
}

#[gpui::test]
fn a_reader_at_the_end_keeps_the_card_whole_as_it_grows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    show(&workspace, &mut visual, view_of(long_chat()));
    let mut view = view_of(long_chat());
    ask_permission(&mut view, "r1", "ls");
    show(&workspace, &mut visual, view);
    let clear = |visual: &mut VisualTestContext| {
        let card = visual.debug_bounds("approval-card").unwrap();
        let dock = visual.debug_bounds("conversation-dock").unwrap();
        assert!(card.bottom() <= dock.top() + px(1.), "{card:?} {dock:?}");
        card.size.height
    };
    let before = clear(&mut visual);
    click(&mut visual, "deny-with-note");
    visual.run_until_parked();
    assert!(clear(&mut visual) > before);
}

#[gpui::test]
fn a_question_set_taller_than_the_chat_opens_at_its_first_question(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(600.)));
    let mut view = view_of(long_chat());
    let questions: Vec<_> = (0..5)
        .map(|n| {
            serde_json::json!({"question": format!("Question {n}?"), "header": format!("Q{n}"),
                "options": [{"label":"One"},{"label":"Two"},{"label":"Three"}]})
        })
        .collect();
    Arc::make_mut(&mut view.sessions.roster)[0]
        .merge(&serde_json::json!({"pendingQuestions": questions, "mode": "question"}));
    show(&workspace, &mut visual, view);
    let header = visual.debug_bounds("question-progress").unwrap();
    assert!(
        header.top() > px(0.) && header.top() < px(200.),
        "{header:?}"
    );
    let card = visual.debug_bounds("question-card").unwrap();
    assert!(
        card.size.height > px(600.),
        "full height, nothing scrolls inside"
    );
    assert!(visual.debug_bounds("waiting-on-you").is_none());
    // Tab to an answer below the fold brings it into view.
    let last = workspace.read_with(&visual, |this, _| this.extras.option_focus[4][2].clone());
    visual.update(|window, _| window.focus(&last));
    visual.run_until_parked();
    let dock = visual.debug_bounds("conversation-dock").unwrap();
    let question = visual.debug_bounds("question-4-text").unwrap();
    assert!(question.bottom() < dock.top(), "{question:?} {dock:?}");
}

#[gpui::test]
fn answers_and_plans_become_receipts_that_open(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    show(
        &workspace,
        &mut visual,
        view_of(serde_json::json!([
            {"kind":"tool_use","id":"q","name":"AskUserQuestion","input":{}},
            {"kind":"decision","subject":"question","outcome":"answered","tool_use_id":"q",
             "questions":[{"question":"Which way?","header":"Way","options":["Left","Right"],"answer":"Left"}]},
        ])),
    );
    assert!(visual.debug_bounds("question-receipt").is_some());
    assert!(visual.debug_bounds("tool-activity-group").is_none());
    assert!(visual.debug_bounds("receipt-chosen").is_none());
    click(&mut visual, "receipt-toggle");
    visual.run_until_parked();
    assert!(visual.debug_bounds("receipt-chosen").is_some());
    assert!(visual.debug_bounds("receipt-option").is_some());

    show(
        &workspace,
        &mut visual,
        view_of(serde_json::json!([
            {"kind":"tool_use","id":"p","name":"ExitPlanMode","input":{"plan":"# Plan\n\nSteps"}},
            {"kind":"decision","subject":"plan","outcome":"denied","tool_use_id":"p","note":"Split it"},
        ])),
    );
    assert!(visual.debug_bounds("plan-receipt").is_some());
    assert!(visual.debug_bounds("decision-note").is_some());
    click(&mut visual, "receipt-toggle");
    visual.run_until_parked();
    assert!(visual.debug_bounds("receipt-plan").is_some());
}

#[gpui::test]
fn a_refused_decision_says_why_on_its_own_card(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let ask = |id: &str| {
        let mut view = view_of(serde_json::json!([{"kind":"user_message","text":"go"}]));
        ask_permission(&mut view, id, "ls");
        view
    };
    show(&workspace, &mut visual, ask("r1"));
    effects(&mut commands);
    click(&mut visual, "approve");
    let mut busy = ask("r1");
    busy.shell.busy = true;
    show(&workspace, &mut visual, busy);
    effects(&mut commands);
    click(&mut visual, "deny");
    assert!(effects(&mut commands).is_empty(), "one decision at a time");
    let mut failed = ask("r1");
    failed.sessions.receipt = Some(ActionReceipt {
        number: 1,
        session: "a".into(),
        action: Action::Approve(true, Some("r1".into())),
        error: Some("The agent is gone".into()),
        refusal: None,
        delivered: Default::default(),
    });
    show(&workspace, &mut visual, failed);
    assert!(visual.debug_bounds("decision-failed").is_some());
    show(&workspace, &mut visual, ask("r2"));
    assert!(visual.debug_bounds("decision-failed").is_none());
}
