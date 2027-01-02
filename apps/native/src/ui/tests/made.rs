//! The cards of pull requests, tickets and agents in the chat: what they
//! say, and where they lead. Boards have their own tests.
use super::*;
use serde_json::{Value, json};
use wks_native::{requests::WorkspaceRequest, workspace::pull_requests::Link};

const PR: &str = "https://github.com/acme/app/pull/12";

fn pull_request(action: &str) -> Value {
    json!({"kind": "pull_request", "id": "github.com/acme/app#12", "repo": "acme/app",
        "number": 12, "title": "Faster start", "action": action,
        "link": {"open": "url", "target": PR}})
}

fn ticket(key: &str, action: &str) -> Value {
    json!({"kind": "ticket", "id": format!("jira.test/{key}"), "key": key, "title": "Login fails",
        "action": action,
        "link": {"open": "url", "target": format!("https://jira.test/browse/{key}")}})
}

fn agent(id: &str) -> Value {
    json!({"kind": "agent", "id": id, "label": "Review", "provider": "codex",
        "link": {"open": "session", "target": id}})
}

fn chat(items: Value) -> View {
    let mut view = state("a");
    let items: Vec<Item> = serde_json::from_value(items).unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

struct Shown {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

fn show(cx: &mut TestAppContext, view: View) -> Shown {
    let (workspace, mut visual, commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1500.), px(1400.)));
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| ws.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    Shown {
        workspace,
        visual,
        commands,
        _updates,
    }
}

impl Shown {
    fn screen(&self) -> Screen {
        self.workspace.read_with(&self.visual, |ws, _| ws.screen)
    }
}

#[gpui::test]
fn a_pull_request_opens_here_when_it_is_the_sessions_own(cx: &mut TestAppContext) {
    for (linked, here) in [
        (Some(PR), true),
        (Some("https://x/1"), false),
        (None, false),
    ] {
        for action in ["created", "attached"] {
            let mut view = chat(json!([{"kind": "user_message", "text": "Go"},
                pull_request(action)]));
            Arc::make_mut(&mut view.sessions.roster)[0].pull_request = linked
                .map(|url| Link::parse(&json!({"url": url, "state": "merged", "number": 12})))
                .map(Option::unwrap);
            let mut shown = show(cx, view);
            assert!(
                shown
                    .visual
                    .debug_bounds("made-pull-request-card")
                    .is_some()
            );
            // How it is now is only known of the session's own.
            let now = shown.visual.debug_bounds("made-now-Merged");
            assert_eq!(now.is_some(), here);
            click(&mut shown.visual, "made-open");
            assert_eq!(shown.screen() == Screen::PullRequest, here);
            let opened = shown.visual.opened_url();
            assert_eq!(opened.as_deref(), (!here).then_some(PR));
        }
    }
}

#[gpui::test]
fn a_ticket_opens_here_when_its_tracker_is_the_hubs(cx: &mut TestAppContext) {
    for (site, here) in [("https://jira.test", true), ("https://other.test", false)] {
        let mut view = chat(json!([{"kind": "user_message", "text": "Go"},
            ticket("PROJ-7", "attached")]));
        let tracker = json!({"id": "jira", "site": site, "available": true});
        view.put_request(wks_native::requests::RequestState {
            number: 1,
            request: WorkspaceRequest::TicketProviders.into(),
            loading: false,
            error: None,
            value: Arc::new(json!([tracker])),
        });
        let mut shown = show(cx, view);
        assert!(shown.visual.debug_bounds("made-ticket-card").is_some());
        click(&mut shown.visual, "made-open");
        assert_eq!(shown.screen() == Screen::Tickets, here);
        let opened = shown.visual.opened_url();
        let page = "https://jira.test/browse/PROJ-7";
        assert_eq!(opened.as_deref(), (!here).then_some(page));
    }
}

#[gpui::test]
fn what_was_only_mentioned_has_no_card(cx: &mut TestAppContext) {
    let mut shown = show(
        cx,
        chat(json!([{"kind": "user_message", "text": "Go"},
            pull_request("mentioned"), ticket("PROJ-7", "mentioned"),
            {"kind": "assistant_text", "text": "See those."}])),
    );
    for card in ["made-pull-request-card", "made-ticket-card", "made-open"] {
        assert!(shown.visual.debug_bounds(card).is_none(), "{card}");
    }
}

/// An agent the roster has no more still says it was started, in Simplified
/// chat too, and leads nowhere.
#[gpui::test]
fn an_agent_that_is_gone_keeps_its_card(cx: &mut TestAppContext) {
    for simplified in [false, true] {
        let mut shown = show(cx, state("a"));
        let view = chat(
            json!([{"kind": "user_message", "text": "Go"}, agent("gone"),
            {"kind": "assistant_text", "text": "Started."}]),
        );
        shown.visual.update(|window, cx| {
            shown.workspace.update(cx, |ws, cx| {
                ws.settings.simplified_chat = simplified;
                ws.update_view(Arc::new(view), window, cx)
            })
        });
        shown.visual.run_until_parked();
        effects(&mut shown.commands);
        assert!(shown.visual.debug_bounds("made-agent-card").is_some());
        click(&mut shown.visual, "open-spawned-session");
        let sent = effects(&mut shown.commands);
        assert!(!sent.iter().any(|c| matches!(c, Command::Select(_))));
    }
}

/// One that was moved under another session since is still the one it names.
#[gpui::test]
fn an_agent_that_moved_still_opens(cx: &mut TestAppContext) {
    let mut view = chat(json!([{"kind": "user_message", "text": "Go"}, agent("b")]));
    Arc::make_mut(&mut view.sessions.roster)
        .iter_mut()
        .find(|s| s.id == "b")
        .unwrap()
        .parent_session_id = "elsewhere".into();
    let mut shown = show(cx, view);
    effects(&mut shown.commands);
    click(&mut shown.visual, "open-spawned-session");
    let sent = effects(&mut shown.commands);
    assert!(
        sent.iter()
            .any(|c| matches!(c, Command::Select(id) if id == "b"))
    );
}
