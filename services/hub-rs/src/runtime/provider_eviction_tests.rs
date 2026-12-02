use super::*;
#[tokio::test]
async fn stale_probe_cannot_evict_replacement_or_builtin_handler() {
    let hub =
        Hub::start(Options::default().handler("fixture.builtin", |_, _| async { Ok(Value::Null) }))
            .unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    assert_eq!(
        handle.provider_connection("fixture.builtin").await.unwrap(),
        None
    );
    let mut old = handle.connect().await.unwrap();
    old.recv().await.unwrap();
    old.send(Frame {
        methods: vec!["brain.info".into()],
        hub_protocol: crate::protocol::HUB_PROTOCOL,
        ..Frame::op("register")
    })
    .unwrap();
    old.recv().await.unwrap();
    let generation = handle
        .provider_connection("brain.info")
        .await
        .unwrap()
        .unwrap();
    assert!(
        handle
            .evict_provider("brain.info", generation)
            .await
            .unwrap()
    );
    assert!(old.recv().await.is_none());
    let mut new = handle.connect().await.unwrap();
    new.recv().await.unwrap();
    new.send(Frame {
        methods: vec!["brain.info".into()],
        hub_protocol: crate::protocol::HUB_PROTOCOL,
        ..Frame::op("register")
    })
    .unwrap();
    assert_eq!(new.recv().await.unwrap().methods, vec!["brain.info"]);
    let replacement = handle
        .provider_connection("brain.info")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(generation, replacement);
    assert!(
        !handle
            .evict_provider("brain.info", generation)
            .await
            .unwrap()
    );
    assert_eq!(
        handle.provider_connection("brain.info").await.unwrap(),
        Some(replacement)
    );
    assert!(
        !handle
            .evict_provider("fixture.builtin", replacement)
            .await
            .unwrap()
    );
    assert_eq!(new.close_code(), None);
    hub.shutdown().unwrap();
}
