//! Stop and Continue on a row whose chat is not the open one.
use super::*;
use serde_json::json;

/// `open` is the chat on screen; `other` works, `cut` waits at its prompt.
async fn controller_loop() -> ControllerLoop {
    let config = Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
    let mut ctl = ControllerLoop::new(Backend::connect(config).0);
    ctl.event(Event::Connected).await;
    for (id, mode) in [("open", "input"), ("other", "working"), ("cut", "input")] {
        ctl.event(Event::Data {
            topic: events::SESSIONS_SNAPSHOT.into(),
            data: json!({"sessionId": id, "mode": mode, "transport": "stream", "provider": "claude"}),
            hub: None,
        })
        .await;
    }
    ctl.view.sessions.selected = Some("open".into());
    ctl.view.shell.notice = "The open chat's own".into();
    ctl.in_flight.clear();
    ctl
}

fn error(ctl: &ControllerLoop) -> Option<&str> {
    ctl.view.sessions.receipt.as_ref()?.error.as_deref()
}

#[tokio::test]
async fn stop_and_continue_reach_a_chat_that_is_not_open() {
    for (id, action) in [("other", Action::Stop), ("cut", Action::Continue)] {
        let mut ctl = controller_loop().await;
        ctl.act(id.into(), action.clone());
        assert_eq!(error(&ctl), None, "{action:?} refused");
        assert_eq!(ctl.in_flight.len(), 1, "{action:?} sent");
        // What the hub answers is not about the chat on screen.
        ctl.action_settled(1, id.into(), action, Err(anyhow!("no such session")));
        assert_eq!(error(&ctl), Some("no such session"));
        assert_eq!(ctl.view.shell.notice, "The open chat's own");
    }
}

/// What reads the open chat's card or transcript still needs it open.
#[tokio::test]
async fn other_actions_still_need_their_chat_open() {
    let mut ctl = controller_loop().await;
    ctl.act("other".into(), Action::Send("hello".into()));
    assert!(error(&ctl).is_some());
    assert!(ctl.in_flight.is_empty());
}

/// The other chat's machine may take long to answer.
#[tokio::test]
async fn an_unopened_chats_stop_holds_nothing_else() {
    let mut ctl = controller_loop().await;
    ctl.act("other".into(), Action::Stop);
    assert!(!ctl.view.shell.busy, "the open chat can be used");
    ctl.act("cut".into(), Action::Continue);
    assert_eq!((ctl.in_flight.len(), error(&ctl)), (2, None));
    // Only its own row waits, and says so.
    ctl.send_notice = Some("open".into());
    ctl.act("other".into(), Action::Stop);
    assert_eq!(ctl.in_flight.len(), 2);
    assert!(error(&ctl).is_some_and(|e| e.starts_with("Another change")));
    assert!(ctl.send_notice.is_some(), "still the open chat's to clear");

    // An answer about it does not free what the open chat waits for, though
    // it was opened meanwhile.
    ctl.view.sessions.selected = Some("other".into());
    ctl.view.shell.busy = true;
    let number = ctl.beside_out[0].0;
    ctl.action_settled(number, "other".into(), Action::Stop, Ok(json!({})));
    assert!(ctl.view.shell.busy);
    ctl.view.shell.busy = false;
    ctl.act("other".into(), Action::Stop);
    assert!(ctl.view.shell.busy, "the open chat's own holds it");
}

/// Nor does what the open chat waits for hold a row.
#[tokio::test]
async fn a_row_stops_its_chat_while_the_open_one_waits() {
    let mut ctl = controller_loop().await;
    ctl.view.shell.busy = true;
    ctl.act("other".into(), Action::Stop);
    assert_eq!((ctl.in_flight.len(), error(&ctl)), (1, None));
    let number = ctl.beside_out[0].0;
    ctl.action_settled(number, "other".into(), Action::Stop, Ok(json!({})));
    assert!(ctl.view.shell.busy);
}
