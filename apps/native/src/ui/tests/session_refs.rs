//! Tickets & links on a session: Session details lists, opens, removes and
//! attaches them, the title shows them, and a sent message attaches the
//! tickets and pull requests picked into it.
use super::*;
use serde_json::json;
use wks_native::sessions::session_references::{Attach, Kind};
use wks_native::workspace::references::{Choice, ChoiceKind};

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<WorkspaceRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(request)) => Some(request),
            _ => None,
        })
        .collect()
}

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn with_references() -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].merge(&json!({"compacting": false, "references": [
        {"kind": "ticket", "key": "PROJ-7", "title": "Login fails", "url": "https://acme.atlassian.net/browse/PROJ-7", "source": "user"},
        {"kind": "link", "key": "https://docs.example.com/spec", "url": "https://docs.example.com/spec", "source": "agent"},
    ]}));
    view
}

#[gpui::test]
fn session_details_lists_removes_and_attaches_references(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(with_references()), window, cx)
        })
    });
    visual.run_until_parked();
    refresh(&mut visual);
    assert!(visual.debug_bounds("title-refs").is_some());
    click(&mut visual, "title-refs");
    refresh(&mut visual);
    assert_eq!(
        workspace.read_with(&visual, |this, _| this.screen),
        Screen::Session
    );
    assert!(visual.debug_bounds("references-card").is_some());
    assert!(visual.debug_bounds("reference-1").is_some());
    assert!(visual.debug_bounds("reference-open-0").is_some());
    effects(&mut commands);

    click(&mut visual, "reference-remove-0");
    let sent = requests(&mut commands);
    assert!(
        matches!(sent.as_slice(),
            [WorkspaceRequest::DetachReference { session, kind: Kind::Ticket, key }]
                if session == "a" && key == "PROJ-7"),
        "{sent:?}"
    );

    // Enter in the field attaches what was typed, and clears it.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session_refs
                .input
                .update(cx, |input, cx| input.focus(window, cx))
        })
    });
    visual.run_until_parked();
    visual.simulate_input("#12");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let sent = requests(&mut commands);
    assert!(
        matches!(sent.as_slice(),
            [WorkspaceRequest::AttachReference { session, attach }]
                if session == "a" && attach.key.as_deref() == Some("#12") && attach.url.is_none()),
        "{sent:?}"
    );
    workspace.read_with(&visual, |this, cx| {
        assert!(this.session_refs.input.read(cx).value().is_empty())
    });
}

/// Each ticket says whether the agent hears about it, and turns that on or
/// off; a link has nothing to turn off.
#[gpui::test]
fn a_tickets_updates_are_muted_and_unmuted_from_its_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let ticket = |key: &str, updates: &str| json!({"kind": "ticket", "key": key, "source": "user", "updates": updates});
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].merge(&json!({"references": [
        ticket("PROJ-7", "on"), ticket("PROJ-8", "muted"), ticket("PROJ-9", "limit"),
        {"kind": "link", "key": "https://docs.example.com/spec"},
    ]}));
    let show = |visual: &mut VisualTestContext, view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view), window, cx);
                this.open_feature(Screen::Session, window, cx);
            })
        });
        visual.run_until_parked();
        refresh(visual);
    };
    // A shared device sees the state without the button.
    let mut device = view.clone();
    device.shell.methods = Some(Arc::new(vec!["sessions.attachReference".into()]));
    show(&mut visual, device);
    assert!(visual.debug_bounds("reference-updates-0-state").is_some());
    assert!(visual.debug_bounds("reference-updates-0").is_none());
    show(&mut visual, view);
    assert!(visual.debug_bounds("reference-updates-limit").is_some());
    assert!(visual.debug_bounds("reference-updates-0-state").is_some());
    assert!(visual.debug_bounds("reference-updates-3").is_none());
    effects(&mut commands);
    for (button, ticket, on) in [
        ("reference-updates-0", "PROJ-7", false),
        ("reference-updates-1", "PROJ-8", true),
        ("reference-updates-2", "PROJ-9", false),
    ] {
        click(&mut visual, button);
        let sent = requests(&mut commands);
        assert!(
            matches!(sent.as_slice(),
                [WorkspaceRequest::SetReferenceNotify { session, key, notify }]
                    if session == "a" && key == ticket && *notify == on),
            "{sent:?}"
        );
    }
}

#[gpui::test]
fn a_sent_message_attaches_the_tickets_picked_into_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let choice = |kind, label: &str, url: &str| Choice {
        kind,
        label: label.into(),
        title: "Login fails".into(),
        status: String::new(),
        finished: false,
        insert: label.into(),
        url: url.into(),
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.add_draft_ref(choice(
                ChoiceKind::Ticket,
                "PROJ-7",
                "https://acme.atlassian.net/browse/PROJ-7",
            ));
            this.add_draft_ref(choice(
                ChoiceKind::PullRequest,
                "#12",
                "https://github.com/o/r/pull/12",
            ));
            // Picked, then deleted from the text: not what the message is about.
            this.add_draft_ref(choice(ChoiceKind::Ticket, "PROJ-9", ""));
            this.composer.update(cx, |input, cx| {
                input.set_value("Work on PROJ-7, see #12", window, cx)
            });
            this.send(&SendMessage, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        requests(&mut commands).is_empty(),
        "nothing attaches before the send lands"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut acknowledged = state("a");
            acknowledged.sessions.receipt = Some(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send("Work on PROJ-7, see #12".into()),
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(acknowledged), window, cx);
        })
    });
    visual.run_until_parked();
    let sent = requests(&mut commands);
    let attached: Vec<&Attach> = sent
        .iter()
        .filter_map(|r| match r {
            WorkspaceRequest::AttachReference { session, attach } if session == "a" => Some(attach),
            _ => None,
        })
        .collect();
    assert_eq!(attached.len(), 2, "{sent:?}");
    assert_eq!(attached[0].kind, Some(Kind::Ticket));
    assert_eq!(attached[0].key.as_deref(), Some("PROJ-7"));
    assert_eq!(attached[0].title.as_deref(), Some("Login fails"));
    assert_eq!(attached[1].kind, Some(Kind::PullRequest));
    assert_eq!(attached[1].key, None, "the hub names it from the URL");
    assert_eq!(
        attached[1].url.as_deref(),
        Some("https://github.com/o/r/pull/12")
    );
}
