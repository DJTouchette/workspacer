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

#[tokio::test]
async fn a_second_stop_while_one_is_out_is_answered() {
    let mut ctl = controller_loop().await;
    ctl.act("open".into(), Action::Stop);
    ctl.act("other".into(), Action::Stop);
    assert_eq!(ctl.in_flight.len(), 1);
    assert!(error(&ctl).is_some_and(|e| e.starts_with("Another change")));
}
