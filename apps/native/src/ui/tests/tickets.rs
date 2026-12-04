//! The Tickets page: the tracker's setup card, the open tickets assigned to
//! the user, a ticket's details, an attachment's preview and "Send to agent".
use super::*;
use serde_json::json;

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    refresh(visual);
}

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<WorkspaceRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(request)) => Some(request),
            _ => None,
        })
        .collect()
}

fn open_page(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Tickets, window, cx)
        })
    });
    visual.run_until_parked();
    refresh(visual);
    let sent = requests(commands);
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketProviders)),
        "{sent:?}"
    );
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketsMine)),
        "{sent:?}"
    );
}

fn tracker(signed_in: bool) -> serde_json::Value {
    json!([{"id": "jira", "label": "Jira", "site": "https://acme.atlassian.net",
        "projects": ["PROJ"], "problems": [], "available": signed_in, "signedIn": signed_in,
        "transport": "token", "attachments": true, "user": "Dana",
        "error": if signed_in { "" } else { "Set tickets.jira.site and an API token" }}])
}

fn summary(key: &str, title: &str) -> serde_json::Value {
    json!({"provider": "jira", "key": key, "url": format!("https://acme.atlassian.net/browse/{key}"),
        "title": title, "status": "In Progress", "statusCategory": "inProgress",
        "issueType": "Bug", "priority": "High", "assignee": "Dana", "updated": "2026-11-30T10:00:00.000+0000"})
}

fn ticket() -> serde_json::Value {
    let mut ticket = summary("PROJ-7", "Login fails on Safari");
    let extra = json!({"description": "Steps:\n\n1. Open login\n2. Submit",
        "reporter": "Sam", "created": "2026-11-01T09:00:00.000+0000", "labels": ["web"],
        "parent": summary("PROJ-1", "Auth epic"), "subtasks": [],
        "comments": [{"id": "10", "author": "Sam", "body": "Still broken", "created": "2026-11-02T09:00:00.000+0000"}],
        "commentsTruncated": false,
        "attachments": [{"id": "500", "name": "screen.png", "mimeType": "image/png", "size": 2048,
            "author": "Sam", "created": "2026-11-01T09:00:00.000+0000",
            "url": "https://acme.atlassian.net/secure/attachment/500/screen.png", "downloadable": true}]});
    for (k, v) in extra.as_object().unwrap() {
        ticket[k] = v.clone();
    }
    ticket
}

#[gpui::test]
fn an_unconfigured_tracker_shows_how_to_connect_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    open_page(&workspace, &mut visual, &mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        tracker(false),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("tickets-setup").is_some());
    assert!(visual.debug_bounds("ticket-row-PROJ-7").is_none());
}

#[gpui::test]
fn my_tickets_open_into_details_and_go_to_the_agent(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let view = state("a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    open_page(&workspace, &mut visual, &mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        tracker(true),
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketsMine),
        11,
        json!({"tickets": [summary("PROJ-7", "Login fails on Safari"), summary("PROJ-9", "Docs")],
            "truncated": false}),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("ticket-row-PROJ-9").is_some());
    tap(&mut visual, "ticket-row-PROJ-7");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [WorkspaceRequest::Ticket { key }] if key == "PROJ-7"
    ));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::Ticket {
            key: "PROJ-7".into(),
        }),
        12,
        ticket(),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("ticket-header").is_some());
    // (Debug bounds outlive the frame that drew them, so the list's rows
    // cannot be asserted gone; the selection says what shows.)
    let selected = workspace.read_with(&visual, |this, _| this.tickets.selected.clone());
    assert_eq!(selected.as_deref(), Some("PROJ-7"));
    click(&mut visual, "attachment-preview-0");
    refresh(&mut visual);
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [WorkspaceRequest::TicketAttachment { id }] if id == "500"
    ));
    assert!(visual.debug_bounds("attachment-preview").is_some());
    tap(&mut visual, "ticket-send");
    let draft = workspace.read_with(&visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    });
    assert!(
        draft.starts_with("Work on PROJ-7: Login fails on Safari"),
        "{draft}"
    );
    assert!(draft.contains("1. Open login"), "{draft}");
    let screen = workspace.read_with(&visual, |this, _| this.screen);
    assert_eq!(screen, Screen::Conversation);
}

/// Session "a" in `/repo`, with the tracker signed in.
fn ready_session(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/repo".into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        tracker(true),
    );
}

fn draft(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

#[gpui::test]
fn hash_lists_pull_requests_and_tickets_and_inserts_the_pick(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_session(&workspace, &mut visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            })
        })
    });
    visual.run_until_parked();
    requests(&mut commands);
    visual.simulate_input("Fix #log");
    visual.run_until_parked();
    assert!(
        requests(&mut commands).is_empty(),
        "the hub is asked once typing pauses"
    );
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
    let sent = requests(&mut commands);
    assert!(
        sent.iter().any(|r| matches!(r,
            WorkspaceRequest::PrSearch { cwd, query } if cwd == "/repo" && query == "log")),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|r| matches!(r,
            WorkspaceRequest::TicketSearch { query } if query == "log")),
        "{sent:?}"
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrSearch {
            cwd: "/repo".into(),
            query: "log".into(),
        }),
        20,
        json!({"detected": {"provider": "github", "repo": "o/r"}, "pullRequests": [
            {"provider": "github", "url": "https://github.com/o/r/pull/12", "repo": "o/r",
             "number": 12, "title": "Login page", "state": "open", "author": "dj"}]}),
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketSearch {
            query: "log".into(),
        }),
        21,
        json!({"tickets": [summary("PROJ-7", "Login fails on Safari")], "truncated": false}),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("ref-menu").is_some());
    assert!(visual.debug_bounds("ref-item-ticket-PROJ-7").is_some());
    assert!(visual.debug_bounds("ref-item-pr-12").is_some());
    // Words list tickets first; Down then Tab picks the pull request.
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &mut visual), "Fix #12 ");
    // Esc closes the menu for the draft, and Enter is the composer's again.
    visual.simulate_input("#log");
    visual.run_until_parked();
    let open = workspace.read_with(&visual, |this, cx| this.ref_menu(cx).is_some());
    assert!(open);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let open = workspace.read_with(&visual, |this, cx| this.ref_menu(cx).is_some());
    assert!(!open);
    assert_eq!(draft(&workspace, &mut visual), "Fix #12 #log");
}

#[gpui::test]
fn ticket_keys_in_chat_open_the_tickets_page(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_session(&workspace, &mut visual);
    let link = wks_native::conversation::links::classify("/repo", "wks-ticket:PROJ-7");
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.open_link("a", link, cx)));
    visual.run_until_parked();
    refresh(&mut visual);
    let (screen, selected) = workspace.read_with(&visual, |this, _| {
        (this.screen, this.tickets.selected.clone())
    });
    assert_eq!(screen, Screen::Tickets);
    assert_eq!(selected.as_deref(), Some("PROJ-7"));
    assert!(
        requests(&mut commands)
            .iter()
            .any(|r| matches!(r, WorkspaceRequest::Ticket { key } if key == "PROJ-7"))
    );
    // The tracker's configured projects make its keys link.
    assert!(wks_native::workspace::references::ticket_like("PROJ-12"));
    assert!(!wks_native::workspace::references::ticket_like("UTF-8"));
}

#[gpui::test]
fn a_connection_without_tickets_says_so(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.shell.methods = Some(Arc::new(vec!["sessions.list".into()]));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Tickets, window, cx);
        })
    });
    visual.run_until_parked();
    refresh(&mut visual);
    assert!(visual.debug_bounds("tickets-unavailable").is_some());
    assert!(visual.debug_bounds("tickets-setup").is_none());
}
