//! Running servers: beside the chat and on their page.
use super::*;
use wks_native::browser::OWN;
use wks_native::requests::{ContextRequest, RequestState, SessionsRequest};

/// Sessions `a` and `b` in /work/app, with `rows` as the hub's servers.
fn view(rows: serde_json::Value) -> View {
    let mut view = state("a");
    view.shell.connected = true;
    for session in Arc::make_mut(&mut view.sessions.roster) {
        session.cwd = "/work/app".into();
    }
    view.put_request(RequestState {
        number: 1,
        request: SessionsRequest::Servers.into(),
        loading: false,
        value: Arc::new(serde_json::json!({"servers": rows})),
        error: None,
    });
    view
}

fn server(port: u16, session: Option<&str>) -> serde_json::Value {
    serde_json::json!({"port": port, "exposed": false, "pid": 7, "program": "vite",
        "sessionId": session, "folder": "/work/app", "sessions": ["a", "b"]})
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            cx.notify();
        })
    });
    visual.run_until_parked();
    settle_title(workspace, visual);
}

/// How often the list was asked for.
fn reads(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> usize {
    let read = |command: &Command| {
        matches!(
            command,
            Command::Request(ContextRequest::Sessions(SessionsRequest::Servers))
        )
    };
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter(read)
        .count()
}

#[gpui::test]
fn the_live_rail_shows_the_sessions_ports(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    // Another session's own server is not this one's.
    let others = view(serde_json::json!([server(4000, Some("b"))]));
    show(&workspace, &mut visual, others);
    assert!(visual.debug_bounds("rail-live-servers").is_none());

    let one = view(serde_json::json!([
        server(4000, Some("b")),
        server(5173, None)
    ]));
    show(&workspace, &mut visual, one);
    click(&mut visual, "rail-live-servers");
    workspace.read_with(&visual, |this, _| {
        assert!(this.browser_showing());
        assert_eq!(this.browser_session(), "a");
    });
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.hide_browser(window, cx)));

    let two = view(serde_json::json!([server(4000, None), server(5173, None)]));
    show(&workspace, &mut visual, two);
    click(&mut visual, "rail-live-servers");
    workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Servers));
}

#[gpui::test]
fn the_page_lists_each_server_and_leads_to_its_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, view(serde_json::json!([])));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Servers, window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("servers-empty").is_some());
    let rows = serde_json::json!([server(4000, Some("b")), server(5173, None)]);
    show(&workspace, &mut visual, view(rows));
    assert!(visual.debug_bounds("servers-empty").is_none());
    for shown in ["server-0", "server-1", "server-open-0"] {
        assert!(visual.debug_bounds(shown).is_some(), "{shown}");
    }
    effects(&mut commands);
    click(&mut visual, "server-session-0");
    let sent = effects(&mut commands);
    assert!({ sent.iter() }.any(|c| matches!(c, Command::Select(id) if id == "b")));
}

/// The page reads the list again every few seconds; a chat does so rarely,
/// or once its turn ends; and nothing else does.
#[gpui::test]
fn the_list_is_read_only_while_something_shows_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, view(serde_json::json!([])));
    let mut after = |visual: &mut VisualTestContext, looks: u32| {
        for _ in 0..looks {
            visual
                .executor()
                .advance_clock(std::time::Duration::from_secs(5));
            visual.run_until_parked();
        }
        reads(&mut commands)
    };
    visual.update(|window, _| window.activate_window());
    assert_eq!(after(&mut visual, 1), 1);
    assert_eq!(after(&mut visual, 5), 0);
    assert_eq!(after(&mut visual, 1), 1);
    let mut working = view(serde_json::json!([]));
    Arc::make_mut(&mut working.sessions.roster)[0].mode = Some("responding".into());
    let busy = working.sessions.roster[0].working();
    show(&workspace, &mut visual, working);
    assert!(busy);
    assert_eq!(after(&mut visual, 1), 1);

    // A read that failed is tried again, or the button would stay as it was.
    let mut failed = view(serde_json::json!([]));
    failed.put_request(RequestState {
        number: 2,
        request: SessionsRequest::Servers.into(),
        loading: false,
        value: Default::default(),
        error: Some("took too long".into()),
    });
    show(&workspace, &mut visual, failed);
    assert_eq!(after(&mut visual, 7), 2);

    let go = |screen, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.open_feature(screen, window, cx))
        });
    };
    go(Screen::Servers, &mut visual);
    assert_eq!(after(&mut visual, 3), 4);
    go(Screen::Hosts, &mut visual);
    assert_eq!(after(&mut visual, 12), 0);
}

/// Open the page of servers and click Open on the first.
fn open_first(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> Vec<Command> {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Servers, window, cx)
        })
    });
    visual.run_until_parked();
    effects(commands);
    click(visual, "server-open-0");
    effects(commands)
}

fn opened_in(sent: &[Command], whose: &str, at: &str) -> bool {
    use wks_native::browser::{Command as B, Go};
    { sent.iter() }.any(|c| {
        matches!(c, Command::Browser(B::Navigate { session, go: Go::Url(url) })
            if session == whose && url == at)
    })
}

/// Open goes to the session that started the server, and the page stays in
/// that session's browser.
#[gpui::test]
fn open_shows_the_page_beside_the_session_that_started_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    let of_b = || {
        let mut row = server(4000, Some("b"));
        row["host"] = "localhost".into();
        view(serde_json::json!([row]))
    };
    let shown = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            (this.browser_showing(), this.browser_session())
        })
    };
    show(&workspace, &mut visual, of_b());
    let sent = open_first(&workspace, &mut visual, &mut commands);
    assert!({ sent.iter() }.any(|c| matches!(c, Command::Select(id) if id == "b")));
    assert!(opened_in(&sent, "b", "http://localhost:4000/"));
    let on = |id: &str| {
        let mut view = of_b();
        view.sessions.selected = Some(id.into());
        view
    };
    show(&workspace, &mut visual, on("b"));
    assert_eq!(shown(&visual), (true, "b".into()));
    // To another chat and back.
    show(&workspace, &mut visual, on("a"));
    assert_eq!(shown(&visual), (true, "a".into()));
    show(&workspace, &mut visual, on("b"));
    assert_eq!(shown(&visual), (true, "b".into()));

    // With that session already open, over the user's own browser.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.show_own_browser(window, cx));
    });
    assert_eq!(shown(&visual).1, OWN);
    let sent = open_first(&workspace, &mut visual, &mut commands);
    assert!(opened_in(&sent, "b", "http://localhost:4000/"));
    assert_eq!(shown(&visual), (true, "b".into()));
}

/// The page the agent is on keeps its tab, unless it is that server's.
#[gpui::test]
fn open_leaves_the_agents_page_alone(cx: &mut TestAppContext) {
    use wks_native::browser::{Browser, Command as B, Go, Tab};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    for (at, new_tab) in [
        ("https://docs.rs/gpui", true),
        ("http://localhost:4000/about", false),
    ] {
        let mut row = server(4000, Some("a"));
        row["host"] = "localhost".into();
        let mut view = view(serde_json::json!([row]));
        let tab = Tab {
            id: "t1".into(),
            url: at.into(),
            active: true,
            ..Default::default()
        };
        let open = Browser {
            session: "a".into(),
            open: true,
            tabs: vec![tab],
            ..Default::default()
        };
        view.browser.browsers.insert("a".into(), Arc::new(open));
        show(&workspace, &mut visual, view);
        let sent = open_first(&workspace, &mut visual, &mut commands);
        let tabs: Vec<bool> = { sent.iter() }
            .filter_map(|c| match c {
                Command::Browser(B::Navigate { session, go }) if session == "a" => {
                    Some(matches!(go, Go::NewTab(_)))
                }
                _ => None,
            })
            .collect();
        assert_eq!(tabs, [new_tab], "{at}");
    }
}

/// The list shows the session Open goes to, whatever project it was cut to.
#[gpui::test]
fn open_shows_a_session_the_project_filter_hid(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    let mut two = view(serde_json::json!([server(4000, Some("b"))]));
    Arc::make_mut(&mut two.sessions.roster)[1].cwd = "/work/other".into();
    show(&workspace, &mut visual, two);
    let mut filter_after = |cut: &str| {
        workspace.update(&mut visual, |this, _| {
            this.project_filter = Some(cut.into())
        });
        open_first(&workspace, &mut visual, &mut commands);
        workspace.read_with(&visual, |this, _| this.project_filter.clone())
    };
    assert_eq!(filter_after("/work/app"), None);
}

/// No session started it, or that one is gone or has ended (the hub gives it
/// no browser): the user's own browser, beside the chat that is open.
#[gpui::test]
fn open_without_a_session_uses_your_own_browser(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    for session in [None, Some("gone"), Some("b")] {
        let mut row = server(4000, session);
        row["host"] = "localhost".into();
        let mut view = view(serde_json::json!([row]));
        Arc::make_mut(&mut view.sessions.roster)[1].mode = Some("stopped".into());
        show(&workspace, &mut visual, view);
        let sent = open_first(&workspace, &mut visual, &mut commands);
        assert!(!sent.iter().any(|c| matches!(c, Command::Select(_))));
        assert!(opened_in(&sent, OWN, "http://localhost:4000/"));
        workspace.read_with(&visual, |this, _| {
            assert!(this.browser_showing());
            assert_eq!(this.browser_session(), OWN);
        });
    }
}
