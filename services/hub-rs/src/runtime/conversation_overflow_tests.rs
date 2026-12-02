use super::*;
#[tokio::test]
async fn slow_peer_gets_ready_after_old_fragments_are_discarded_and_other_events_retained() {
    let options = Options {
        event_buffer: 3,
        ..Options::default()
    };
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let mut peer = handle.connect().await.unwrap();
    assert_eq!(peer.recv().await.unwrap().op, "hello");
    peer.send(Frame {
        op: "subscribe".into(),
        topics: vec!["sessions.conversation.one".into(), "fixture.other".into()],
        ..Default::default()
    })
    .unwrap();
    handle.health().await.unwrap();
    peer.recv().await.unwrap();
    handle
        .publish_wait(Event::new("fixture.other", "fixture", json!({"keep":true})))
        .await
        .unwrap();
    for seq in 1..=3 {
        handle.publish_wait(Event::new("sessions.conversation.one","fixture",json!({"session_id":"one","seq":seq,"reset":false,"items":[{"kind":"assistant_text","text":format!("old-{seq}")}]}))).await.unwrap();
    }
    handle.health().await.unwrap();
    let other = peer.recv().await.unwrap().event.unwrap();
    assert_eq!(other.topic, "fixture.other");
    assert_eq!(other.data.unwrap()["keep"], true);
    let ready = peer.recv().await.unwrap().event.unwrap();
    assert_eq!(ready.topic, "sessions.conversation.one");
    assert_eq!(
        ready.data.unwrap(),
        json!({"session_id":"one","ready":true})
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(40), peer.recv())
            .await
            .is_err(),
        "an older queued fragment followed ready"
    );
    let next = json!({"session_id":"one","seq":4,"reset":false,"items":[{"kind":"assistant_text","text":"new"}]});
    handle
        .publish_wait(Event::new(
            "sessions.conversation.one",
            "fixture",
            next.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(
        peer.recv().await.unwrap().event.unwrap().data.unwrap(),
        next
    );
    drop(peer);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}
