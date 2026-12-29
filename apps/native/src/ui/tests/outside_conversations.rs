//! History's "From a terminal": conversations started with plain claude or
//! codex, found by the page's search and continued in a copy.
use super::*;
use serde_json::{Value, json};
use std::time::Duration;
use wks_native::kernel::{Provider, methods};
use wks_native::launch::Permission;
use wks_native::requests::{LaunchRequest, SessionsRequest};

fn row(provider: &str, id: &str, title: &str, folder_exists: bool) -> Value {
    json!({"provider": provider, "id": id, "cwd": "C:\\work\\größe", "title": title,
           "updatedAt": 900, "folderExists": folder_exists})
}

fn page(query: &str, next: Option<&str>, rows: Vec<Value>) -> Value {
    json!({"query": query, "page": {"conversations": rows, "next": next, "truncated": false}})
}

fn asked(query: &str, cursor: Option<&str>) -> ContextRequest {
    ContextRequest::Sessions(SessionsRequest::Outside {
        query: query.into(),
        cursor: cursor.map(str::to_owned),
    })
}

fn opened(
    cx: &mut TestAppContext,
    allowed: Option<&[&str]>,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
) {
    let (workspace, mut visual, commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = View::default();
            view.shell.connected = true;
            view.shell.methods = allowed
                .map(|names| Arc::new(names.iter().map(|name| (*name).to_owned()).collect()));
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Recent, window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Sessions(SessionsRequest::Recent),
        1,
        json!({"history": true, "query": "", "sessions": []}),
    );
    (workspace, visual, commands)
}

fn outside_requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Sessions(SessionsRequest::Outside {
                query,
                cursor,
            })) => Some(format!("{query}|{}", cursor.unwrap_or_default())),
            Command::Request(ContextRequest::Launch(LaunchRequest::ContinueOutside {
                provider,
                id,
                permission_mode,
                skip_permissions,
                ..
            })) => Some(format!(
                "continue {provider} {id} {permission_mode} {skip_permissions}"
            )),
            _ => None,
        })
        .collect()
}

fn settle_continue(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    id: &str,
    error: Option<&str>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Launch(LaunchRequest::ContinueOutside {
                    provider: Provider::Codex,
                    id: id.into(),
                    cwd: "/w".into(),
                    title: "T".into(),
                    permission_mode: "ask",
                    skip_permissions: false,
                }),
                number,
                loading: false,
                error: error.map(str::to_owned),
                value: Arc::new(json!({"sessionId": "copy"})),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

#[gpui::test]
fn a_terminal_conversation_is_found_from_history_and_continued(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, None);
    assert_eq!(outside_requests(&mut commands), ["|"], "asked on opening");
    request_state(
        &workspace,
        &mut visual,
        asked("", None),
        2,
        page(
            "",
            Some("900:codex:x2"),
            vec![
                row("claude", "c1", "Plan the retry", false),
                row("codex", "x2", "Name the parser", true),
            ],
        ),
    );
    // One line under All sessions leads to them.
    bounds_of(&mut visual, "history-outside-hint");
    click(&mut visual, "history-outside-show");
    workspace.read_with(&visual, |this, _| assert!(this.showing_outside()));
    bounds_of(&mut visual, "outside-gone-0");
    click(&mut visual, "history-outside-more");
    assert_eq!(outside_requests(&mut commands), ["|900:codex:x2"]);

    // Its folder is gone: Continue does nothing.
    click(&mut visual, "outside-continue-0");
    assert!(outside_requests(&mut commands).is_empty());
    // This one goes on with the access a new Codex session starts with, once.
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.settings.default_codex_access = Permission::FullAccess
        })
    });
    click(&mut visual, "outside-continue-1");
    click(&mut visual, "outside-continue-1");
    assert_eq!(
        outside_requests(&mut commands),
        ["continue codex x2 yolo true"]
    );
    // Refused: the page stays, says why, and it can be tried again.
    settle_continue(&workspace, &mut visual, 3, "x2", Some("Update Codex"));
    bounds_of(&mut visual, "history-outside-refused");
    workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Recent));
    // Old news once the page is opened again; a new refusal is not.
    let open = |screen, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.show_screen(Screen::Conversation, window, cx);
                this.open_feature(screen, window, cx);
            })
        });
        visual.run_until_parked();
    };
    open(Screen::Recent, &mut visual);
    assert!(visual.debug_bounds("history-outside-refused").is_none());
    let _ = effects(&mut commands);
    click(&mut visual, "outside-continue-1");
    assert_eq!(outside_requests(&mut commands).len(), 1);
    settle_continue(&workspace, &mut visual, 4, "x2", Some("Update Codex"));
    bounds_of(&mut visual, "history-outside-refused");
    click(&mut visual, "outside-continue-1");
    assert_eq!(outside_requests(&mut commands).len(), 1);
    // Made: its conversation opens.
    settle_continue(&workspace, &mut visual, 5, "x2", None);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation);
        assert!(this.extras.recent.outside.continuing.is_none());
    });
}

#[gpui::test]
fn the_pages_search_and_keyboard_work_on_them(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, None);
    request_state(
        &workspace,
        &mut visual,
        asked("", None),
        2,
        page("", None, vec![row("claude", "c1", "Plan the retry", true)]),
    );
    click(&mut visual, "history-filter-2");
    let _ = effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this.extras.recent.query.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.simulate_input("parser");
    visual.executor().advance_clock(Duration::from_millis(400));
    visual.run_until_parked();
    assert_eq!(outside_requests(&mut commands), ["parser|"]);
    // The answer to what was typed before is not shown for it.
    workspace.read_with(&visual, |this, cx| assert!(this.outside_list(cx).is_none()));
    request_state(
        &workspace,
        &mut visual,
        asked("parser", None),
        3,
        page(
            "parser",
            None,
            vec![
                row("codex", "x1", "A parser", true),
                row("claude", "c2", "The parser", true),
            ],
        ),
    );
    press(&mut visual, "down");
    press(&mut visual, "enter");
    assert_eq!(
        outside_requests(&mut commands),
        ["continue claude c2 default false"]
    );
}

#[gpui::test]
fn neither_an_older_hub_nor_a_view_only_link_offers_them(cx: &mut TestAppContext) {
    for allowed in [
        &[methods::SESSIONS_HISTORY][..],
        &[methods::SESSIONS_HISTORY, methods::SESSIONS_OUTSIDE][..],
    ] {
        let (workspace, mut visual, mut commands) = opened(cx, Some(allowed));
        assert!(outside_requests(&mut commands).is_empty());
        assert!(visual.debug_bounds("history-filter-1").is_some());
        assert!(visual.debug_bounds("history-filter-2").is_none());
        visual.simulate_input("x");
        visual.executor().advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        assert!(outside_requests(&mut commands).is_empty());
        workspace.read_with(&visual, |this, _| assert!(!this.showing_outside()));
    }
}
