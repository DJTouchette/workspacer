//! Ticket changes agents ask for: the card in the session, the list on the
//! Tickets page and its count. Only a press of Approve sends anything, and
//! it names the revision on screen.
use super::*;
use wks_native::workspace::ticket_proposals::{Change, Decide, Decision};

fn proposal(id: &str, write: serde_json::Value) -> serde_json::Value {
    json!({"id": id, "revision": format!("{id}-r1"), "session": {"id": "a", "name": "Fix login", "project": "shop"},
        "reason": "The fix is in", "write": write,
        "shown": {"title": "Login fails", "url": "https://acme.atlassian.net/browse/PROJ-7",
            "from": "To Do", "to": "Done"},
        "state": "pending", "created": 1, "updated": 10})
}

fn comment(id: &str) -> serde_json::Value {
    proposal(
        id,
        json!({"op": "comment", "key": "PROJ-7", "body": "Fixed in **#12**"}),
    )
}

/// Whether `selector` is on screen now. The harness never forgets an element
/// it once drew, so this looks for one that moves with the window.
fn shows(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    let before = visual.debug_bounds(selector);
    let now = visual.update(|window, _| window.viewport_size());
    visual.simulate_resize(size(now.width + px(40.), now.height + px(4.)));
    refresh(visual);
    refresh(visual);
    let after = visual.debug_bounds(selector);
    after.is_some() && after != before
}

/// The hub's answer to a request.
fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: WorkspaceRequest,
    number: u64,
    value: serde_json::Value,
) {
    let request = ContextRequest::Workspace(request);
    request_state(workspace, visual, request, number, value);
    refresh(visual);
}

/// Session `a` on screen, with `rows` proposed (newest first).
fn chat(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    rows: serde_json::Value,
) {
    visual.simulate_resize(size(px(1400.), px(1600.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    let list = json!({"proposals": rows});
    answer(
        workspace,
        visual,
        WorkspaceRequest::TicketProposals,
        10,
        list,
    );
    requests(commands);
}

fn decisions(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Decide> {
    requests(commands)
        .into_iter()
        .filter_map(|r| match r {
            WorkspaceRequest::TicketDecision(decide) => Some(*decide),
            _ => None,
        })
        .collect()
}

fn one(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Decide {
    let mut sent = decisions(commands);
    assert_eq!(sent.len(), 1, "{sent:?}");
    sent.remove(0)
}

fn decided(decide: &Decide) -> WorkspaceRequest {
    WorkspaceRequest::TicketDecision(Box::new(decide.clone()))
}

#[gpui::test]
fn the_session_shows_what_its_agent_asks_and_one_press_sends_it_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut other = comment("p3");
    other["session"]["id"] = json!("b");
    chat(
        &workspace,
        &mut visual,
        &mut commands,
        json!([comment("p2"), other, comment("p1")]),
    );
    // The one waiting longest, and a way to the rest of this session's.
    assert!(shows(&mut visual, "proposal-p1"));
    assert!(!shows(&mut visual, "proposal-p2"));
    assert!(!shows(&mut visual, "proposal-p3"));
    assert!(shows(&mut visual, "proposals-more"));
    assert!(shows(&mut visual, "proposals-chip"));
    assert_eq!(
        workspace.read_with(&visual, |this, _| this.proposals_waiting()),
        3
    );

    // Typing and Enter belong to the composer.
    visual.simulate_keystrokes("o k enter enter space");
    refresh(&mut visual);
    assert!(decisions(&mut commands).is_empty());

    tap(&mut visual, "proposal-approve");
    tap(&mut visual, "proposal-approve");
    let sent = one(&mut commands);
    assert_eq!(
        sent,
        Decide {
            id: "p1".into(),
            decision: Decision::Approve {
                revision: "p1-r1".into()
            }
        }
    );
    let mut done = comment("p1");
    done["state"] = json!("applied");
    done["updated"] = json!(20);
    done["outcome"] = json!({"outcome": "done", "key": "PROJ-7",
        "url": "https://acme.atlassian.net/browse/PROJ-7?focused=9", "commentId": "9"});
    answer(&workspace, &mut visual, decided(&sent), 20, done);
    // What came of it stays, with the way there, until it is put away. The
    // next one waits for that: its Approve would be under the pointer.
    assert!(shows(&mut visual, "proposal-outcome"));
    assert!(shows(&mut visual, "proposal-p1"));
    assert!(!shows(&mut visual, "proposal-p2"));
    assert_eq!(
        workspace.read_with(&visual, |this, _| this.proposals_waiting()),
        2
    );
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [WorkspaceRequest::TicketProposals]
    ));
    tap(&mut visual, "proposal-close");
    assert!(!shows(&mut visual, "proposal-p1"));
    assert!(shows(&mut visual, "proposal-p2"));
}

#[gpui::test]
fn an_edit_is_shown_before_it_can_be_approved(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    chat(
        &workspace,
        &mut visual,
        &mut commands,
        json!([comment("p1")]),
    );
    tap(&mut visual, "proposal-edit");
    assert!(!shows(&mut visual, "proposal-approve"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let edit = this.tickets.proposals.edit.as_ref().unwrap();
            let text = edit.text.clone().unwrap();
            assert_eq!(text.read(cx).value().as_ref(), "Fixed in **#12**");
            text.update(cx, |i, cx| i.set_value("Fixed.", window, cx));
        })
    });
    tap(&mut visual, "proposal-save");
    let sent = one(&mut commands);
    let Decision::Edit { revision, change } = &sent.decision else {
        panic!("{sent:?}");
    };
    assert_eq!(revision, "p1-r1");
    assert_eq!(
        change,
        &Change::Comment {
            key: "PROJ-7".into(),
            body: "Fixed.".into()
        }
    );
    // Refused: the form stays, with why.
    request_failed(
        &workspace,
        &mut visual,
        decided(&sent).into(),
        20,
        "this proposal changed since it was shown; read it again",
    );
    refresh(&mut visual);
    assert!(shows(&mut visual, "proposal-note"));
    assert!(shows(&mut visual, "proposal-save"));
    requests(&mut commands);
    tap(&mut visual, "proposal-save");
    let sent = one(&mut commands);
    let mut edited = comment("p1");
    edited["write"]["body"] = json!("Fixed.");
    edited["revision"] = json!("p1-r2");
    edited["edited"] = json!(true);
    edited["updated"] = json!(30);
    answer(&workspace, &mut visual, decided(&sent), 30, edited);
    assert!(!shows(&mut visual, "proposal-save"));
    requests(&mut commands);
    tap(&mut visual, "proposal-approve");
    assert_eq!(
        one(&mut commands).decision,
        Decision::Approve {
            revision: "p1-r2".into()
        }
    );
}

#[gpui::test]
fn a_new_tickets_fields_can_be_edited(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let write = json!({"op": "create", "project": "PROJ", "issueType": "1", "title": "Crash",
        "description": "On save", "fields": {"sev": "1", "labels": ["web", "ios"], "assignee": "unassigned"}});
    chat(
        &workspace,
        &mut visual,
        &mut commands,
        json!([proposal("p1", write)]),
    );
    tap(&mut visual, "proposal-edit");
    let form = requests(&mut commands);
    let [WorkspaceRequest::TicketProposalForm(change)] = form.as_slice() else {
        panic!("{form:?}");
    };
    answer(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketProposalForm(change.clone()),
        20,
        json!({"description": "optional", "parent": "absent", "fields": [
            {"id": "sev", "name": "Severity", "kind": "select", "required": true,
                "options": [{"id": "1", "name": "Major"}, {"id": "2", "name": "Minor"}]},
            {"id": "labels", "name": "Labels", "kind": "labels"},
            {"id": "assignee", "name": "Assignee", "kind": "user"},
            {"id": "due", "name": "Due", "kind": "text"}]}),
    );
    // Unchanged fields go back as they came.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let edit = this.tickets.proposals.edit.as_ref().unwrap();
            assert_eq!(edit.fields.as_ref().unwrap().len(), 3);
            let title = edit.title.clone().unwrap();
            title.update(cx, |i, cx| i.set_value("Crash on save", window, cx));
        })
    });
    tap(&mut visual, "proposal-save");
    let sent = one(&mut commands);
    assert_eq!(
        sent.params()["write"],
        json!({"op": "create", "project": "PROJ", "issueType": "1", "title": "Crash on save",
            "description": "On save", "fields": {"sev": "1", "labels": ["web", "ios"], "assignee": "unassigned"}})
    );
}

#[gpui::test]
fn the_page_lists_them_all_and_takes_a_rejection_with_a_reason(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut unsure = proposal(
        "p2",
        json!({"op": "transition", "key": "PROJ-7", "transitionId": "31"}),
    );
    unsure["session"]["id"] = json!("ended");
    unsure["state"] = json!("uncertain");
    unsure["outcome"] =
        json!({"outcome": "uncertain", "message": "Jira did not answer", "url": ""});
    let mut old = comment("p0");
    old["state"] = json!("rejected");
    chat(
        &workspace,
        &mut visual,
        &mut commands,
        json!([unsure, comment("p1"), old]),
    );
    tap(&mut visual, "proposals-chip");
    // Without a tracker answer yet, and with what approval does not cover.
    assert!(shows(&mut visual, "ticket-proposals"));
    assert!(shows(&mut visual, "proposals-cover"));
    assert!(shows(&mut visual, "proposal-p1"));
    assert!(shows(&mut visual, "proposal-p2"));
    assert!(!shows(&mut visual, "proposal-p0"));
    tap(&mut visual, "proposals-decided");
    assert!(shows(&mut visual, "proposal-p0"));
    tap(&mut visual, "proposals-decided");
    requests(&mut commands);

    tap(&mut visual, "proposal-reject");
    assert!(decisions(&mut commands).is_empty(), "asks why first");
    visual.simulate_keystrokes("n o t space y e t");
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
    });
    refresh(&mut visual);
    assert!(decisions(&mut commands).is_empty(), "Enter decides nothing");
    tap(&mut visual, "proposal-reject-send");
    let sent = one(&mut commands);
    assert_eq!(
        sent.decision,
        Decision::Reject {
            reason: "not yet".into()
        }
    );
    let mut rejected = comment("p1");
    rejected["state"] = json!("rejected");
    rejected["rejection"] = json!("not yet");
    rejected["updated"] = json!(20);
    answer(&workspace, &mut visual, decided(&sent), 20, rejected);
    requests(&mut commands);

    // One nobody knows the outcome of can only be settled, not sent again.
    assert!(!shows(&mut visual, "proposal-approve"));
    tap(&mut visual, "proposal-done");
    let sent = one(&mut commands);
    assert_eq!(sent.id, "p2");
    assert_eq!(sent.decision, Decision::Resolve { done: true });
}

#[gpui::test]
fn nothing_shows_where_the_hub_refuses_the_list(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    chat(&workspace, &mut visual, &mut commands, json!([]));
    assert!(!shows(&mut visual, "session-proposals"));
    assert!(!shows(&mut visual, "proposals-chip"));
    request_failed(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketProposals.into(),
        20,
        "owner-only methods require the authenticated server owner's connection",
    );
    refresh(&mut visual);
    open_page(&workspace, &mut visual, &mut commands);
    assert!(!shows(&mut visual, "ticket-proposals"));
    assert_eq!(
        workspace.read_with(&visual, |this, _| this.extras.notice.clone()),
        ""
    );
}

/// A tool that waits for an answer has buttons of its own in the same place:
/// the ticket change shrinks to one line until that is settled.
#[gpui::test]
fn a_waiting_tool_leaves_one_line_of_the_ticket_change(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let rows = json!([comment("p1")]);
    chat(&workspace, &mut visual, &mut commands, rows.clone());
    assert!(shows(&mut visual, "proposal-approve"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = (*this.view).clone();
            let tool = json!({"toolName": "Bash", "toolInput": {"command": "ls"}});
            Arc::make_mut(&mut next.sessions.roster)[0].approval =
                Some(wks_native::wire::dto::session::approval(&tool));
            this.update_view(Arc::new(next), window, cx)
        })
    });
    refresh(&mut visual);
    assert!(shows(&mut visual, "session-proposal-line"));
    assert!(!shows(&mut visual, "proposal-approve"));
    tap(&mut visual, "proposal-review");
    // The page has all of it, and nothing was decided on the way.
    assert!(shows(&mut visual, "ticket-proposals"));
    assert!(shows(&mut visual, "proposal-approve"));
    assert!(decisions(&mut commands).is_empty());
}

#[gpui::test]
fn a_decided_change_says_where_it_was_decided(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut old = comment("p0");
    old["state"] = json!("rejected");
    old["decidedBy"] = json!({"by": "device", "name": "iPhone (paired 3 Dec 2026)"});
    chat(
        &workspace,
        &mut visual,
        &mut commands,
        json!([comment("p1"), old]),
    );
    assert!(!shows(&mut visual, "proposal-decided-by"));
    tap(&mut visual, "proposals-chip");
    tap(&mut visual, "proposals-decided");
    assert!(shows(&mut visual, "proposal-decided-by"));
}
