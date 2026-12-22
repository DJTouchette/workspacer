//! Changing tickets: the comment box, the status menu, New ticket and the
//! move a launch makes. Each press sends one change, and a draft lives until
//! the tracker has taken it.
use super::*;
use crate::ui::workspace::ticket_writes::Control;
use wks_native::workspace::ticket_writes::{Answer, Change, Write};

fn writable(can: bool) -> serde_json::Value {
    let mut trackers = tracker(true);
    trackers[0]["canWrite"] = json!(can);
    if !can {
        trackers[0]["writeProblem"] = json!("Only the server's owner can change tickets.");
    }
    trackers
}

fn answered(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: WorkspaceRequest,
    number: u64,
    value: serde_json::Value,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(request),
        number,
        value,
    );
    refresh(visual);
}

/// PROJ-7 on its page, not started, on a connection that may change it.
fn ticket_page(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    open_ticket_page(workspace, visual, commands);
    answered(
        workspace,
        visual,
        WorkspaceRequest::TicketProviders,
        100,
        writable(true),
    );
    let mut waiting = ticket();
    waiting["status"] = json!("To Do");
    waiting["statusCategory"] = json!("todo");
    let key = "PROJ-7".into();
    answered(
        workspace,
        visual,
        WorkspaceRequest::Ticket { key },
        101,
        waiting,
    );
    requests(commands);
}

fn written(requests: Vec<WorkspaceRequest>) -> Vec<Write> {
    requests
        .into_iter()
        .filter_map(|r| match r {
            WorkspaceRequest::TicketWrite(write) => Some(*write),
            _ => None,
        })
        .collect()
}

fn one(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Write {
    let mut sent = written(requests(commands));
    assert_eq!(sent.len(), 1, "{sent:?}");
    sent.remove(0)
}

fn note(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, _| {
        let note = this.tickets.writes.note.as_ref();
        note.map(|(_, note)| note.text.clone()).unwrap_or_default()
    })
}

fn comment_text(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Option<String> {
    workspace.read_with(visual, |this, cx| {
        let input = this.tickets.writes.comments.get("PROJ-7")?;
        Some(input.read(cx).value().to_string())
    })
}

fn moves() -> serde_json::Value {
    json!({"transitions": [
        {"id": "21", "name": "Start", "status": "In Progress", "statusCategory": "inProgress", "fields": []},
        {"id": "31", "name": "Resolve", "status": "Done", "statusCategory": "done", "fields": [
            {"id": "resolution", "name": "Resolution", "kind": "select", "required": true,
                "options": [{"id": "1", "name": "Fixed"}]}]},
        {"id": "41", "name": "Ship", "status": "Released", "statusCategory": "done", "fields": [
            {"id": "fix", "name": "Fix versions", "kind": "unsupported", "required": true}]}]})
}

fn list_moves(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    number: u64,
) {
    tap(visual, "ticket-status");
    assert!(matches!(
        requests(commands).as_slice(),
        [WorkspaceRequest::TicketMoves { key }] if key == "PROJ-7"
    ));
    let key = "PROJ-7".into();
    answered(
        workspace,
        visual,
        WorkspaceRequest::TicketMoves { key },
        number,
        moves(),
    );
}

#[gpui::test]
fn a_comment_draft_lives_until_jira_has_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ticket_page(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "ticket-comment-send");
    assert!(
        written(requests(&mut commands)).is_empty(),
        "nothing to say"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.tickets.writes.comments["PROJ-7"]
                .update(cx, |i, cx| i.set_value("Fixed in **main**", window, cx));
        })
    });
    tap(&mut visual, "ticket-comment-send");
    // A second press while the first is out sends nothing.
    tap(&mut visual, "ticket-comment-send");
    let first = one(&mut commands);
    assert_eq!(
        first.change,
        Change::Comment {
            key: "PROJ-7".into(),
            body: "Fixed in **main**".into()
        }
    );
    let request = |write: &Write| WorkspaceRequest::TicketWrite(Box::new(write.clone()));

    // The hub's answer was lost: the same text goes again under the same id,
    // which the hub answers without posting twice.
    request_failed(
        &workspace,
        &mut visual,
        request(&first).into(),
        110,
        "Hub disconnected; request outcome unknown",
    );
    refresh(&mut visual);
    assert!(note(&workspace, &visual).contains("may have been made"));
    assert_eq!(
        comment_text(&workspace, &visual).as_deref(),
        Some("Fixed in **main**")
    );
    let sent = requests(&mut commands);
    assert!(
        matches!(sent.as_slice(), [WorkspaceRequest::Ticket { .. }]),
        "it looks, it does not send again: {sent:?}"
    );
    tap(&mut visual, "ticket-comment-send");
    let again = one(&mut commands);
    assert_eq!(again, first);

    // Refused: the draft stays, and the next try is a new change.
    answered(
        &workspace,
        &mut visual,
        request(&again),
        111,
        json!({"outcome": "rejected", "message": "Jira: no permission"}),
    );
    assert_eq!(note(&workspace, &visual), "Jira: no permission");
    assert!(comment_text(&workspace, &visual).is_some_and(|t| !t.is_empty()));
    tap(&mut visual, "ticket-comment-send");
    let third = one(&mut commands);
    assert_ne!(third.request_id, first.request_id);
    answered(
        &workspace,
        &mut visual,
        request(&third),
        112,
        json!({"outcome": "done", "key": "PROJ-7", "url": "", "commentId": "11"}),
    );
    assert_eq!(note(&workspace, &visual), "Comment posted.");
    assert!(comment_text(&workspace, &visual).is_none_or(|t| t.is_empty()));
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [WorkspaceRequest::Ticket { key }] if key == "PROJ-7"
    ));
}

#[gpui::test]
fn the_status_menu_makes_the_moves_jira_offers(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ticket_page(&workspace, &mut visual, &mut commands);
    list_moves(&workspace, &mut visual, &mut commands, 110);
    tap(&mut visual, "ticket-move-21");
    let write = one(&mut commands);
    assert!(
        matches!(&write.change, Change::Move { id, fields, .. } if id == "21" && fields.is_empty())
    );
    answered(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketWrite(Box::new(write)),
        111,
        json!({"outcome": "done", "key": "PROJ-7", "url": "", "status": "In Progress"}),
    );
    assert_eq!(note(&workspace, &visual), "Moved to In Progress.");
    let sent = requests(&mut commands);
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::Ticket { .. }))
    );
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketsMine))
    );

    // One that asks for a value gets a form first.
    list_moves(&workspace, &mut visual, &mut commands, 112);
    tap(&mut visual, "ticket-move-31");
    assert!(written(requests(&mut commands)).is_empty());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let form = this.tickets.writes.moving.as_ref().unwrap();
            let Control::Select(picker) = &form.fields[0].control else {
                panic!("a select")
            };
            picker.update(cx, |p, cx| {
                p.set_selected_value(&"1".to_owned(), window, cx)
            });
        })
    });
    tap(&mut visual, "ticket-move-send");
    let write = one(&mut commands);
    assert!(matches!(&write.change, Change::Move { fields, .. }
            if fields["resolution"] == Answer::Text("1".into())));
    answered(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketWrite(Box::new(write)),
        113,
        json!({"outcome": "rejected", "message": "no"}),
    );
    assert!(workspace.read_with(&visual, |this, _| this.tickets.writes.moving.is_some()));

    // One only Jira's form can make says so and sends nothing.
    list_moves(&workspace, &mut visual, &mut commands, 114);
    tap(&mut visual, "ticket-move-41");
    assert!(written(requests(&mut commands)).is_empty());
    assert!(note(&workspace, &visual).contains("Fix versions"));
    assert!(visual.debug_bounds("ticket-note-open").is_some());
}

#[gpui::test]
fn a_new_ticket_is_created_shown_and_its_project_remembered(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ticket_page(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "ticket-new");
    // The settings' project is chosen, and its types are read.
    let sent = requests(&mut commands);
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketProjects { query } if query.is_empty()))
    );
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketTypes { project } if project == "PROJ"))
    );
    answered(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketTypes {
            project: "PROJ".into(),
        },
        110,
        json!({"issueTypes": [{"id": "5", "name": "Sub-task", "subtask": true},
            {"id": "1", "name": "Bug", "subtask": false}, {"id": "2", "name": "Task", "subtask": false}]}),
    );
    let sent = requests(&mut commands);
    let [form @ WorkspaceRequest::TicketForm { issue_type, .. }] = sent.as_slice() else {
        panic!("{sent:?}")
    };
    assert_eq!(issue_type, "2", "Task is the usual one");
    let blocked = json!({"description": "optional", "parent": "absent",
        "url": "https://acme.atlassian.net/browse/PROJ",
        "fields": [{"id": "team", "name": "Team", "kind": "unsupported", "required": true}]});
    answered(&workspace, &mut visual, form.clone(), 111, blocked);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let form = this.tickets.writes.create.as_ref().unwrap();
            form.title
                .update(cx, |i, cx| i.set_value("Search is slow", window, cx));
            form.description
                .update(cx, |i, cx| i.set_value("- one", window, cx));
        })
    });
    refresh(&mut visual);
    assert!(visual.debug_bounds("ticket-create-blocked").is_some());
    tap(&mut visual, "ticket-create-send");
    assert!(
        written(requests(&mut commands)).is_empty(),
        "Jira needs a team"
    );

    let takes = json!({"description": "optional", "parent": "absent", "url": "",
        "fields": [{"id": "assignee", "name": "Assignee", "kind": "user", "required": false},
            {"id": "labels", "name": "Labels", "kind": "labels", "required": true},
            {"id": "points", "name": "Points", "kind": "text", "required": false}]});
    answered(&workspace, &mut visual, form.clone(), 112, takes);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let fields = &mut this.tickets.writes.create.as_mut().unwrap().fields;
            let ids: Vec<_> = fields.iter().map(|f| f.field.id.as_str()).collect();
            assert_eq!(ids, ["assignee", "labels"], "optional fields stay out");
            fields[0].control = Control::Me(true);
            let Control::Text(labels) = &fields[1].control else {
                panic!("text")
            };
            labels.update(cx, |i, cx| i.set_value("web, slow", window, cx));
        })
    });
    refresh(&mut visual);
    tap(&mut visual, "ticket-create-send");
    let write = one(&mut commands);
    assert_eq!(
        write.change,
        Change::Create {
            project: "PROJ".into(),
            issue_type: "2".into(),
            title: "Search is slow".into(),
            description: "- one".into(),
            parent: None,
            fields: [
                ("assignee".to_owned(), Answer::Text("me".into())),
                (
                    "labels".to_owned(),
                    Answer::List(vec!["web".into(), "slow".into()])
                ),
            ]
            .into(),
        }
    );
    // Unknown: the draft stays, and the way to Jira shows.
    let request = |write: &Write| WorkspaceRequest::TicketWrite(Box::new(write.clone()));
    answered(
        &workspace,
        &mut visual,
        request(&write),
        113,
        json!({"outcome": "uncertain", "message": "The ticket may have been created. Check Jira.",
            "url": "https://acme.atlassian.net/browse/PROJ"}),
    );
    workspace.read_with(&visual, |this, cx| {
        let form = this.tickets.writes.create.as_ref().unwrap();
        assert!(form.open);
        assert_eq!(form.title.read(cx).value().as_ref(), "Search is slow");
    });
    assert!(visual.debug_bounds("ticket-note-open").is_some());
    assert!(written(requests(&mut commands)).is_empty());
    tap(&mut visual, "ticket-create-send");
    let write = one(&mut commands);
    answered(
        &workspace,
        &mut visual,
        request(&write),
        114,
        json!({"outcome": "done", "key": "PROJ-41", "url": "https://acme.atlassian.net/browse/PROJ-41"}),
    );
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.tickets.selected.as_deref(), Some("PROJ-41"));
        let form = this.tickets.writes.create.as_ref().unwrap();
        assert!(!form.open);
        assert_eq!(form.title.read(cx).value().as_ref(), "");
        assert_eq!(
            this.settings
                .ticket_create_project
                .get(&this.project_scope)
                .map(String::as_str),
            Some("PROJ")
        );
    });
    let sent = requests(&mut commands);
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::Ticket { key } if key == "PROJ-41"))
    );
}

#[gpui::test]
fn a_caller_that_may_not_change_tickets_sees_no_controls(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    open_ticket_page(&workspace, &mut visual, &mut commands);
    let providers = WorkspaceRequest::TicketProviders;
    answered(&workspace, &mut visual, providers, 100, writable(false));
    for control in ["ticket-comment-send", "ticket-status", "ticket-new"] {
        assert!(visual.debug_bounds(control).is_none(), "{control}");
    }
    assert!(visual.debug_bounds("ticket-write-problem").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.new_ticket(window, cx);
            assert!(this.tickets.writes.create.is_none());
        })
    });
}

#[gpui::test]
fn start_work_moves_the_ticket_only_when_asked_and_only_after_the_launch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ticket_page(&workspace, &mut visual, &mut commands);
    let start = |workspace: &Entity<Workspace>,
                 visual: &mut VisualTestContext,
                 commands: &mut tokio::sync::mpsc::Receiver<Command>,
                 number: u64| {
        tap(visual, "ticket-start");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.select_project("/work/project", window, cx)
            })
        });
        inspected(workspace, visual, number, "/work/project");
        assert!(
            requests(commands)
                .iter()
                .any(|r| matches!(r, WorkspaceRequest::TicketMoves { key } if key == "PROJ-7"))
        );
    };
    start(&workspace, &mut visual, &mut commands, 20);
    assert!(
        visual.debug_bounds("launch-ticket-move").is_none(),
        "not before Jira lists such a move"
    );
    let key = || WorkspaceRequest::TicketMoves {
        key: "PROJ-7".into(),
    };
    answered(&workspace, &mut visual, key(), 110, moves());
    assert!(visual.debug_bounds("launch-ticket-move").is_some());
    // Off unless turned on.
    tap(&mut visual, "launch-start");
    started(&workspace, &mut visual, 1);
    assert!(written(requests(&mut commands)).is_empty());

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Tickets, window, cx)
        })
    });
    refresh(&mut visual);
    requests(&mut commands);
    start(&workspace, &mut visual, &mut commands, 21);
    answered(&workspace, &mut visual, key(), 111, moves());
    tap(&mut visual, "launch-ticket-move");
    assert!(workspace.read_with(&visual, |this, _| this.settings.ticket_start_moves));
    tap(&mut visual, "launch-start");
    assert!(
        written(requests(&mut commands)).is_empty(),
        "the session comes first"
    );
    started(&workspace, &mut visual, 2);
    let write = one(&mut commands);
    assert!(write.launch);
    assert!(matches!(&write.change, Change::Move { key, id, .. } if key == "PROJ-7" && id == "21"));
    answered(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketWrite(Box::new(write)),
        112,
        json!({"outcome": "rejected", "message": "Jira: no permission"}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "PROJ-7 was not moved to In Progress. Jira: no permission"
        );
        assert_eq!(this.screen, Screen::Conversation, "the session runs");
    });
}
