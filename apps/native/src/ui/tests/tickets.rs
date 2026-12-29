//! The Tickets page: the tracker's setup card, the open tickets assigned to
//! the user, a ticket's details, an attachment's preview and "Send to agent".
use super::*;
use serde_json::json;

mod proposals;
mod writes;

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

/// An issue on GitHub says so where the agent and the user read it.
#[test]
fn a_github_issue_names_github() {
    let mut issue = summary("acme/web#12", "Login fails on Safari");
    issue["provider"] = json!("github");
    issue["url"] = json!("https://github.com/acme/web/issues/12");
    issue["description"] = json!("Steps");
    let ticket = wks_native::workspace::tickets::Ticket::parse(&issue).unwrap();
    let brief = crate::ui::workspace::tickets::ticket_brief(&ticket);
    assert!(brief.contains("quoted from GitHub"), "{brief}");
    assert!(
        brief.contains("https://github.com/acme/web/issues/12"),
        "{brief}"
    );
}

/// Jira is set up but signed out, GitLab works: its issues show, under their
/// own names and the reason the others are missing.
#[gpui::test]
fn gitlab_issues_show_beside_a_jira_that_is_signed_out(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let view = state("a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    open_page(&workspace, &mut visual, &mut commands);
    let mut trackers = tracker(false);
    trackers.as_array_mut().unwrap().push(
        json!({"id": "gitlab", "label": "GitLab", "site": "https://git.test",
        "projects": ["team/app"], "problems": [], "available": true, "signedIn": true,
        "transport": "token", "canWrite": true, "user": "dana"}),
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        trackers,
    );
    let mut issue = summary("team/app#12", "Login fails on Safari");
    issue["provider"] = json!("gitlab");
    issue["url"] = json!("https://git.test/team/app/-/issues/12");
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketsMine),
        11,
        json!({"tickets": [issue.clone()], "truncated": false, "problem": "Jira: sign in"}),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("tickets-problem").is_some());
    tap(&mut visual, "ticket-row-team/app#12");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [WorkspaceRequest::Ticket { key }] if key == "team/app#12"
    ));
    issue["description"] = json!("Steps");
    let ticket = wks_native::workspace::tickets::Ticket::parse(&issue).unwrap();
    let brief = crate::ui::workspace::tickets::ticket_brief(&ticket);
    assert!(brief.contains("quoted from GitLab"), "{brief}");
    workspace.read_with(&visual, |this, _| {
        assert!(this.can_write_tickets());
        let url = this.ticket_url("team/app#12");
        assert_eq!(
            url.as_deref(),
            Some("https://git.test/team/app/-/issues/12")
        );
        let jira = this.ticket_url("PROJ-7");
        assert_eq!(
            jira.as_deref(),
            Some("https://acme.atlassian.net/browse/PROJ-7")
        );
    });
}

/// A ticket's page says whether the selected session's agent hears about it,
/// when it is attached there, and mutes it.
#[gpui::test]
fn an_attached_tickets_page_mutes_its_updates(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let show = |visual: &mut VisualTestContext, attached: &str| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster)[0].merge(&json!({"references": [
            {"kind": "ticket", "key": attached, "source": "user", "updates": "on"}]}));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    show(&mut visual, "PROJ-9");
    open_page(&workspace, &mut visual, &mut commands);
    let open = |visual: &mut VisualTestContext, number| {
        request_state(
            &workspace,
            visual,
            ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
            number - 1,
            tracker(true),
        );
        visual
            .update(|_, cx| workspace.update(cx, |this, cx| this.open_ticket("PROJ-7".into(), cx)));
        request_state(
            &workspace,
            visual,
            ContextRequest::Workspace(WorkspaceRequest::Ticket {
                key: "PROJ-7".into(),
            }),
            number,
            ticket(),
        );
        refresh(visual);
    };
    open(&mut visual, 12);
    assert!(visual.debug_bounds("ticket-header").is_some());
    assert!(visual.debug_bounds("ticket-attached").is_none());
    show(&mut visual, "PROJ-7");
    open(&mut visual, 14);
    assert!(visual.debug_bounds("ticket-attached").is_some());
    effects(&mut commands);
    click(&mut visual, "ticket-updates");
    let sent = requests(&mut commands);
    assert!(
        matches!(sent.as_slice(),
            [WorkspaceRequest::SetReferenceNotify { session, key, notify: false }]
                if session == "a" && key == "PROJ-7"),
        "{sent:?}"
    );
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

/// On GitHub `acme/web#12` may be a pull request: what cannot be read as a
/// ticket still opens there.
#[gpui::test]
fn a_ticket_that_cannot_be_read_still_opens_on_its_tracker(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Tickets, window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        json!([{"id": "github", "label": "GitHub", "site": "https://github.com",
            "projects": ["acme/web"], "available": true, "signedIn": true,
            "transport": "gh", "user": "dana"}]),
    );
    for (key, opens) in [("acme/web#12", true), ("other/app#1", false)] {
        workspace.update(&mut visual, |this, cx| {
            this.tickets.selected = Some(key.into());
            cx.notify();
        });
        let request = WorkspaceRequest::Ticket { key: key.into() };
        request_failed(
            &workspace,
            &mut visual,
            ContextRequest::Workspace(request),
            20 + u64::from(!opens),
            "GitHub has no ticket",
        );
        visual.update(|window, _| window.clear_debug_bounds());
        refresh(&mut visual);
        let button = visual.debug_bounds("ticket-open-unread");
        assert_eq!(button.is_some(), opens, "{key}");
    }
}

fn request_failed(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: ContextRequest,
    number: u64,
    error: &str,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request,
                number,
                loading: false,
                error: Some(error.into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

fn pr(number: u64, title: &str) -> serde_json::Value {
    json!({"provider": "github", "url": format!("https://github.com/o/r/pull/{number}"),
        "repo": "o/r", "number": number, "title": title, "state": "open", "author": "dj"})
}

/// An empty composer, focused, in session "a" (`/repo`).
fn empty_composer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    ready_session(workspace, visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            })
        })
    });
    visual.run_until_parked();
    requests(commands);
}

fn wait_for_search(visual: &mut VisualTestContext) {
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
}

/// `#12` is a reference already: Enter keeps its ordinary job (a new line
/// here, a send with "Enter sends") rather than swapping in `#1203`, which
/// the hub also found. The exact number leads the list, and a row picked
/// with the arrows is what Enter inserts.
#[gpui::test]
fn enter_on_a_number_keeps_it_unless_a_row_was_picked(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("Fix #12");
    wait_for_search(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrSearch {
            cwd: "/repo".into(),
            query: "12".into(),
        }),
        20,
        json!({"detected": {"provider": "github", "repo": "o/r"},
            "pullRequests": [pr(1203, "Later"), pr(12, "Login page")]}),
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketSearch { query: "12".into() }),
        21,
        json!({"tickets": [], "truncated": false}),
    );
    refresh(&mut visual);
    let labels = workspace.read_with(&visual, |this, cx| {
        this.ref_menu(cx)
            .map(|m| m.rows.into_iter().map(|r| r.label).collect::<Vec<_>>())
    });
    assert_eq!(labels, Some(vec!["#12".to_owned(), "#1203".to_owned()]));
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &mut visual), "Fix #12\n");
    // Typed again (the answer is still held), Down picks `#1203` and
    // Enter inserts it.
    visual.simulate_input("#12");
    visual.run_until_parked();
    refresh(&mut visual);
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &mut visual), "Fix #12\n#1203 ");
}

/// A failed search says why rather than "Nothing matches", and typing the
/// token again searches again.
#[gpui::test]
fn a_failed_search_says_so_and_retries(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("#log");
    wait_for_search(&mut visual);
    requests(&mut commands);
    let pr_search = ContextRequest::Workspace(WorkspaceRequest::PrSearch {
        cwd: "/repo".into(),
        query: "log".into(),
    });
    request_failed(
        &workspace,
        &mut visual,
        pr_search,
        20,
        "gh is not signed in",
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketSearch {
            query: "log".into(),
        }),
        21,
        json!({"tickets": [], "truncated": false}),
    );
    refresh(&mut visual);
    let menu = workspace.read_with(&visual, |this, cx| {
        this.ref_menu(cx).map(|m| (m.failure, m.searching))
    });
    assert_eq!(
        menu,
        Some((Some("gh is not signed in".to_owned()), false)),
        "settled, with the reason"
    );
    assert!(visual.debug_bounds("ref-menu-failure").is_some());
    // Typing the same token again asks again.
    visual.simulate_keystrokes("backspace");
    visual.simulate_input("g");
    wait_for_search(&mut visual);
    let sent = requests(&mut commands);
    assert!(
        sent.iter().any(|r| matches!(r,
            WorkspaceRequest::PrSearch { query, .. } if query == "log")),
        "{sent:?}"
    );
}

/// Moving the cursor onto a `#12` already in the draft (no typing) still
/// searches for it, instead of reporting that nothing matches.
#[gpui::test]
fn the_cursor_on_a_written_reference_searches_for_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("see #12 later");
    visual.run_until_parked();
    wait_for_search(&mut visual);
    requests(&mut commands);
    // Back over " later": the cursor ends `#12`.
    for _ in 0.." later".len() {
        visual.simulate_keystrokes("left");
    }
    refresh(&mut visual);
    let menu = workspace.read_with(&visual, |this, cx| {
        this.ref_menu(cx).map(|m| (m.token.query, m.searching))
    });
    assert_eq!(menu, Some(("12".to_owned(), true)), "not 'Nothing matches'");
    wait_for_search(&mut visual);
    let sent = requests(&mut commands);
    assert!(
        sent.iter().any(|r| matches!(r,
            WorkspaceRequest::PrSearch { query, .. } if query == "12")),
        "{sent:?}"
    );
}

/// A long list scrolls the highlighted row into view, and a short window
/// shrinks the list instead of pushing the dock over the title.
#[gpui::test]
fn the_hash_menu_scrolls_to_its_highlight_and_fits_the_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("#1");
    wait_for_search(&mut visual);
    let prs: Vec<_> = (10..18).map(|n| pr(n, "A change")).collect();
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrSearch {
            cwd: "/repo".into(),
            query: "1".into(),
        }),
        20,
        json!({"detected": {"provider": "github", "repo": "o/r"}, "pullRequests": prs}),
    );
    let tickets: Vec<_> = (1..9)
        .map(|n| summary(&format!("PROJ-{n}"), "A ticket"))
        .collect();
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketSearch { query: "1".into() }),
        21,
        json!({"tickets": tickets, "truncated": false}),
    );
    refresh(&mut visual);
    let list = visual.debug_bounds("ref-menu-list").unwrap();
    assert!(
        list.size.height <= px(8. * 26.) + px(0.5),
        "eight rows, then it scrolls: {list:?}"
    );
    // Up from the top wraps to the last ticket: the list follows it.
    visual.simulate_keystrokes("up");
    refresh(&mut visual);
    let last = visual.debug_bounds("ref-item-ticket-PROJ-8").unwrap();
    assert!(
        last.top() >= list.top() - px(0.5) && last.bottom() <= list.bottom() + px(0.5),
        "{last:?} in {list:?}"
    );
    // A short window: the list yields, and the dock stays below the title.
    visual.simulate_resize(size(px(1000.), px(360.)));
    refresh(&mut visual);
    refresh(&mut visual);
    let list = visual.debug_bounds("ref-menu-list").unwrap();
    assert!(list.size.height < px(8. * 26.), "{list:?}");
    let dock = visual.debug_bounds("conversation-dock").unwrap();
    assert!(dock.top() >= px(104.) - px(0.5), "{dock:?}");
}

/// Esc closes the menu for one session's draft; the same draft in another
/// session still opens it.
#[gpui::test]
fn esc_closes_the_menu_for_one_session_only(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("#log");
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let open = workspace.read_with(&visual, |this, cx| this.ref_menu(cx).is_some());
    assert!(!open);
    let dismissed = workspace.read_with(&visual, |this, _| this.refs_dismissed());
    assert_eq!(dismissed, Some(("a".to_owned(), "#log".to_owned())));
}

/// Picking a PR or ticket from `#` shows an icon chip above the composer;
/// clicking its remove button drops the chip and strips the token from the
/// draft.
#[gpui::test]
fn picked_refs_show_composer_chips_and_remove_cleanly(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    empty_composer(&workspace, &mut visual, &mut commands);
    visual.simulate_input("Fix #log");
    wait_for_search(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrSearch {
            cwd: "/repo".into(),
            query: "log".into(),
        }),
        20,
        json!({"detected": {"provider": "github", "repo": "o/r"},
            "pullRequests": [pr(12, "Login page")]}),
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
    // Pick the ticket (first row for word queries).
    visual.simulate_keystrokes("tab");
    refresh(&mut visual);
    assert_eq!(draft(&workspace, &mut visual), "Fix PROJ-7 ");
    assert!(visual.debug_bounds("composer-refs").is_some());
    assert!(visual.debug_bounds("draft-ref-ticket-PROJ-7").is_some());
    // Removing the chip strips PROJ-7 from the draft and clears the chip.
    tap(&mut visual, "draft-ref-remove-ticket-PROJ-7");
    assert_eq!(draft(&workspace, &mut visual), "Fix");
    let remaining = workspace.read_with(&visual, |this, cx| this.draft_refs(cx));
    assert!(remaining.is_empty());
}

/// Jira settings live under Settings -> Integrations, load from HubSettings,
/// save to `/tickets/jira`, and are reachable from the Tickets setup card.
#[gpui::test]
fn jira_settings_appear_in_workspace_settings_and_save_to_hub(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.run_until_parked();
    open_page(&workspace, &mut visual, &mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        tracker(false),
    );
    refresh(&mut visual);
    tap(&mut visual, "tickets-open-settings");
    let (screen, section) =
        workspace.read_with(&visual, |this, _| (this.screen, this.settings_section));
    assert_eq!(screen, Screen::Settings);
    assert_eq!(
        section,
        crate::ui::shell::settings::SettingsSection::Integrations
    );
    let hub_reply = wks_native::shell::hub_settings::hub_settings(&json!({
        "tickets": {
            "jira": {
                "site": "https://acme.atlassian.net",
                "email": "dana@acme.com",
                "tokenFile": "~/.config/workspacer/jira-token",
                "api": "cloud",
                "projects": ["PROJ"],
                "jql": "",
            }
        }
    }));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Shell(ShellRequest::HubSettings { set: None }),
        15,
        hub_reply,
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("setting-jira-tickets").is_some());
    let site_val = workspace.read_with(&visual, |this, cx| {
        this.extras.jira_site.read(cx).value().to_string()
    });
    assert_eq!(site_val, "https://acme.atlassian.net");
    effects(&mut commands);
    tap(&mut visual, "jira-settings-save");
    let shell_sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Shell(req)) => Some(req),
            _ => None,
        })
        .collect();
    assert!(
        shell_sent.iter().any(|r| matches!(
            r,
            ShellRequest::HubSettings { set: Some(change) }
                if change.pointer == "/tickets/jira"
                    && change.value["site"] == "https://acme.atlassian.net"
                    && change.value["projects"] == json!(["PROJ"])
        )),
        "{shell_sent:?}"
    );
}

/// Opens PROJ-7's details with no session selected.
fn open_ticket_page(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let mut view = state("a");
    view.sessions.selected = None;
    view.sessions.roster = Default::default();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    open_page(workspace, visual, commands);
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        tracker(true),
    );
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.tickets.back.clear();
            this.tickets.selected = None;
            this.open_ticket("PROJ-7".into(), cx)
        })
    });
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::Ticket {
            key: "PROJ-7".into(),
        }),
        12,
        ticket(),
    );
    refresh(visual);
}

fn inspected(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    path: &str,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::InspectProject { path: path.into() }),
        number,
        json!({"path": path, "exists": true, "git": {"branch": "develop", "changes": 0}}),
    );
    refresh(visual);
}

fn creates(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<NewSession> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn started(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, number: u64) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number,
                session: Some("new".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

#[gpui::test]
fn start_work_fills_in_the_form_and_launches_with_the_ticket(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    open_ticket_page(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "ticket-start");
    workspace.read_with(&visual, |this, cx| {
        assert!(this.new_session, "the form opens, with no session selected");
        assert_eq!(
            this.label.read(cx).value().as_ref(),
            "PROJ-7 Login fails on Safari"
        );
        let message = this.prompt.read(cx).value().to_string();
        assert!(message.starts_with("Work on PROJ-7: Login fails on Safari"));
        assert!(message.contains("> 1. Open login"), "{message}");
        assert!(message.contains("get_ticket"), "it has comments: {message}");
        assert!(
            this.projects.picker_open && this.projects.cwd.is_empty(),
            "the first ticket of a Jira project asks where to work"
        );
    });
    assert!(
        creates(&mut commands).is_empty(),
        "nothing starts by itself"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_project("/work/project", window, cx)
        })
    });
    inspected(&workspace, &mut visual, 20, "/work/project");
    assert!(visual.debug_bounds("launch-ticket").is_some());
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_requested(), "on for a ticket");
        assert!(
            !this
                .settings
                .isolated_worktree(&this.project_scope, "/work/project"),
            "the project's own choice is untouched"
        );
    });
    creates(&mut commands);
    tap(&mut visual, "launch-start");
    let sent = creates(&mut commands);
    let [request] = sent.as_slice() else {
        panic!("one launch: {}", sent.len())
    };
    let params = request.params().unwrap();
    assert_eq!(params["cwd"], "/work/project");
    assert_eq!(params["worktree"], true);
    assert_eq!(params["label"], "PROJ-7 Login fails on Safari");
    assert_eq!(
        params["references"],
        json!([{"kind": "ticket", "key": "PROJ-7", "title": "Login fails on Safari",
            "url": "https://acme.atlassian.net/browse/PROJ-7"}])
    );
    started(&workspace, &mut visual, 1);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.settings.ticket_project(&this.project_scope, "PROJ"),
            Some("/work/project")
        );
        assert!(this.tickets.start.is_none());
        assert_eq!(this.label.read(cx).value().as_ref(), "");
    });

    // The next ticket of the project starts there, whatever was used since.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.projects.cwd = "/work/other".into();
            this.open_feature(Screen::Tickets, window, cx);
        })
    });
    refresh(&mut visual);
    tap(&mut visual, "ticket-start");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.projects.cwd, "/work/project")
    });
}

#[gpui::test]
fn a_started_ticket_leaves_no_trace_in_the_next_form(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    open_ticket_page(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.projects.cwd = "/work/project".into();
            this.settings
                .set_isolated_worktree(&this.project_scope.clone(), "/work/project", true);
            this.prompt
                .update(cx, |input, cx| input.set_value("My own words", window, cx));
        })
    });
    tap(&mut visual, "ticket-start");
    let message = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, cx| this.prompt.read(cx).value().to_string())
    };
    let text = message(&mut visual);
    assert!(text.starts_with("My own words\n\nWork on PROJ-7"), "{text}");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_project("/work/project", window, cx)
        })
    });
    inspected(&workspace, &mut visual, 20, "/work/project");
    // Off for this launch only; dropping the ticket sends none.
    tap(&mut visual, "launch-worktree");
    tap(&mut visual, "launch-ticket-remove");
    workspace.read_with(&visual, |this, _| {
        assert!(!this.worktree_requested());
        assert!(this.launch_references().is_empty());
        assert!(
            this.settings
                .isolated_worktree(&this.project_scope, "/work/project")
        );
    });
    // Left without starting, then a plain new session: only typed text stays.
    let reopen = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.show_screen(Screen::Tickets, window, cx);
                this.show_new_session(window, cx);
            })
        });
        workspace.read_with(visual, |this, cx| {
            assert!(this.tickets.start.is_none());
            assert_eq!(this.label.read(cx).value().as_ref(), "");
            assert!(this.worktree_requested(), "the project's own choice");
        });
    };
    reopen(&mut visual);
    assert_eq!(message(&mut visual), text);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.prompt
                .update(cx, |input, cx| input.set_value("", window, cx));
            this.show_screen(Screen::Tickets, window, cx);
        })
    });
    refresh(&mut visual);
    tap(&mut visual, "ticket-start");
    assert!(message(&mut visual).starts_with("Work on PROJ-7"));
    reopen(&mut visual);
    assert_eq!(message(&mut visual), "");
}

#[gpui::test]
fn start_work_needs_a_connection_that_may_launch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    open_ticket_page(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.shell.methods = Some(Arc::new(vec![
                "tickets.providers".into(),
                "tickets.get".into(),
            ]));
            this.update_view(Arc::new(view), window, cx);
        })
    });
    refresh(&mut visual);
    tap(&mut visual, "ticket-start");
    workspace.read_with(&visual, |this, _| {
        assert!(!this.can_start_ticket());
        assert!(!this.new_session);
    });
}

#[gpui::test]
fn a_ticket_a_session_works_on_is_marked_and_leads_to_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let mut view = state("a");
    let session = Arc::make_mut(&mut view.sessions.roster)
        .iter_mut()
        .find(|s| s.id == *"b")
        .unwrap();
    session.merge(&json!({"references": [{"kind": "ticket", "key": "proj-7", "source": "user"}]}));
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
    assert!(visual.debug_bounds("ticket-session-PROJ-9").is_none());
    effects(&mut commands);
    tap(&mut visual, "ticket-session-PROJ-7");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id.as_str() == "b"))
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation);
        assert!(this.tickets.selected.is_none(), "the row did not open too");
    });
}
