//! Omni search / command palette (`Ctrl+K` / `Cmd+K`): switching sessions,
//! starting a new agent, navigating to screens, and searching Jira tickets
//! and pull requests.
use super::*;
use serde_json::json;

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

pub(super) fn ready_workspace(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/repo".into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            window.focus(&this.focus);
        })
    });
    visual.run_until_parked();
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketProviders),
        10,
        json!([{"id": "jira", "label": "Jira", "site": "https://acme.atlassian.net",
            "projects": ["PROJ"], "problems": [], "available": true, "signedIn": true,
            "transport": "token", "attachments": true, "user": "Dana", "error": ""}]),
    );
    refresh(visual);
}

#[gpui::test]
fn ctrl_k_opens_omni_palette_switches_sessions_and_closes_on_escape(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);

    // Ctrl+K works even when the composer has focus.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    assert!(visual.debug_bounds("omni-palette").is_some());
    assert!(
        visual
            .debug_bounds("omni-item-action-new-session")
            .is_some()
    );

    // Filter to session "beta" and hit Enter to switch to it.
    visual.simulate_input("beta");
    refresh(&mut visual);
    assert!(visual.debug_bounds("omni-item-session-b").is_some());
    visual.simulate_keystrokes("enter");
    refresh(&mut visual);
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "b"))
    );
    assert!(!workspace.read_with(&visual, |this, _| this.omni.open));

    // Ctrl+K then Escape closes without acting.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    assert!(workspace.read_with(&visual, |this, _| this.omni.open));
    visual.simulate_keystrokes("escape");
    refresh(&mut visual);
    assert!(!workspace.read_with(&visual, |this, _| this.omni.open));
}

#[gpui::test]
fn ctrl_k_searches_tickets_and_prs_and_opens_selected_ticket(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);

    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    effects(&mut commands);

    visual.simulate_input("PROJ-7");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
    let ws_sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(r)) => Some(r),
            _ => None,
        })
        .collect();
    assert!(
        ws_sent
            .iter()
            .any(|r| matches!(r, WorkspaceRequest::TicketSearch { query } if query == "PROJ-7")),
        "{ws_sent:?}"
    );
    assert!(
        ws_sent.iter().any(|r| matches!(
            r,
            WorkspaceRequest::PrSearch { cwd, query } if cwd == "/repo" && query == "PROJ-7"
        )),
        "{ws_sent:?}"
    );

    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::TicketSearch {
            query: "PROJ-7".into(),
        }),
        21,
        json!({"tickets": [{"provider": "jira", "key": "PROJ-7",
            "url": "https://acme.atlassian.net/browse/PROJ-7",
            "title": "Login fails on Safari", "status": "In Progress",
            "statusCategory": "inProgress", "issueType": "Bug", "priority": "High",
            "assignee": "Dana", "updated": "2026-11-30T10:00:00.000+0000"}], "truncated": false}),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("omni-item-ticket-PROJ-7").is_some());

    visual.simulate_keystrokes("enter");
    refresh(&mut visual);
    let (screen, selected, open) = workspace.read_with(&visual, |this, _| {
        (this.screen, this.tickets.selected.clone(), this.omni.open)
    });
    assert!(!open);
    assert_eq!(screen, Screen::Tickets);
    assert_eq!(selected.as_deref(), Some("PROJ-7"));
}

#[gpui::test]
fn ctrl_k_can_start_a_new_agent_or_open_settings(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);

    // "New agent" is first when query matches "new agent".
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("new agent");
    refresh(&mut visual);
    visual.simulate_keystrokes("enter");
    refresh(&mut visual);
    assert!(workspace.read_with(&visual, |this, _| this.new_session));

    // "configure jira" jumps straight to Settings -> Integrations.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("configure jira");
    refresh(&mut visual);
    assert!(
        visual
            .debug_bounds("omni-item-action-jira-settings")
            .is_some()
    );
    visual.simulate_keystrokes("enter");
    refresh(&mut visual);
    let (screen, section) =
        workspace.read_with(&visual, |this, _| (this.screen, this.settings_section));
    assert_eq!(screen, Screen::Settings);
    assert_eq!(
        section,
        crate::ui::shell::settings::SettingsSection::Integrations
    );
}

#[gpui::test]
fn one_character_says_why_no_message_is_found_unless_it_can_be_a_word(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);
    visual.simulate_keystrokes("ctrl-k");
    for (typed, is_asked) in [("§", false), ("搜", true)] {
        visual.simulate_keystrokes("backspace");
        effects(&mut commands);
        visual.simulate_input(typed);
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(400));
        visual.update(|window, _| window.clear_debug_bounds());
        refresh(&mut visual);
        let asked = effects(&mut commands).iter().any(|c| {
            matches!(
                c,
                Command::Request(ContextRequest::Sessions(SessionsRequest::Search { .. }))
            )
        });
        assert_eq!(asked, is_asked, "{typed}");
        let told = visual.debug_bounds("omni-missing").is_some();
        assert_eq!(told, !is_asked, "{typed}");
    }
}

#[gpui::test]
fn ctrl_k_searches_what_was_said_and_opens_live_or_history_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);

    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    effects(&mut commands);
    visual.simulate_input("flaky parser");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::Search { query, linked: false }))
                if query == "flaky parser"
        )),
        "the palette asks the hub what was said"
    );

    let reply = json!({"query": "flaky parser", "results": [
        {"session_id": "b", "cwd": "/repo", "kind": "user",
         "snippet": "please fix the flaky parser test"},
        {"session_id": "old-1", "cwd": "/w/api", "title": "Parser rewrite", "provider": "copilot",
         "kind": "assistant", "snippet": "…the flaky parser was the cache"},
        {"session_id": "s9", "hub": "studio", "cwd": "/w", "kind": "user", "item": 4,
         "snippet": "flaky parser there"},
    ], "machines": [{"hub": "studio", "state": "ok"}, {"hub": "barn", "state": "slow"}]});
    let search = |visual: &mut VisualTestContext, number| {
        request_state(
            &workspace,
            visual,
            ContextRequest::Sessions(SessionsRequest::Search {
                query: "flaky parser".into(),
                linked: true,
            }),
            number,
            reply.clone(),
        );
        refresh(visual);
    };
    search(&mut visual, 31);
    assert!(visual.debug_bounds("omni-item-message-0-b").is_some());
    assert!(visual.debug_bounds("omni-item-message-1-old-1").is_some());
    let there = "omni-item-message-2-hub:studio/s9";
    assert!(visual.debug_bounds(there).is_some());
    assert!(visual.debug_bounds("omni-missing").is_some());

    // A session in the sidebar is selected.
    click(&mut visual, "omni-item-message-0-b");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "b"))
    );
    assert!(!workspace.read_with(&visual, |this, _| this.omni.open));

    // One only History knows opens as History opens it.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("flaky parser");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
    search(&mut visual, 32);
    effects(&mut commands);
    click(&mut visual, "omni-item-message-1-old-1");
    let opened = effects(&mut commands);
    assert!(
        opened.iter().any(|c| matches!(
            c,
            Command::OpenRecent(s) if s.id == "old-1" && s.cwd.as_str() == "/w/api" && s.label == "Parser rewrite"
                && s.provider == Provider::Copilot
        )),
        "{} commands",
        opened.len()
    );
}

#[gpui::test]
fn ctrl_k_finds_a_session_by_a_pasted_id_and_asks_about_ticket_keys(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = state("a");
    {
        let roster = Arc::make_mut(&mut view.sessions.roster);
        roster[1].id = "7f3c2a91-4b0e-4c1d-9a55-0d2e8f6b1c42".into();
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            window.focus(&this.focus);
        })
    });
    visual.run_until_parked();

    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    // Its first 8+ characters find it (shorter fragments are
    // `palette::id_tests`).
    visual.simulate_input("7f3c2a91-4b0e");
    refresh(&mut visual);
    assert!(
        visual
            .debug_bounds("omni-item-session-7f3c2a91-4b0e-4c1d-9a55-0d2e8f6b1c42")
            .is_some()
    );

    // A ticket key goes to the hub as typed; matching whole numbers is the
    // engine's (`PROJ-7` never finds `PROJ-71`).
    visual.simulate_keystrokes("escape");
    refresh(&mut visual);
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    effects(&mut commands);
    visual.simulate_input("PROJ-7");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Sessions(SessionsRequest::Search { query, linked: false }))
            if query == "PROJ-7"
    )));
}
