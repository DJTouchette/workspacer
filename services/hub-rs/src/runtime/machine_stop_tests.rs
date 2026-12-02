use super::*;
use futures_util::StreamExt;
#[tokio::test]
async fn stop_drains_interactive_sockets_with_4001_but_keeps_infrastructure() {
    let options = Options {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        token: "fixture".into(),
        ..Options::default()
    };
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let handle = hub.handle();
    let mut internal = handle.connect_service().await.unwrap();
    internal.recv().await.unwrap();
    let mut provider = handle.connect().await.unwrap();
    provider.recv().await.unwrap();
    provider
        .send(Frame {
            methods: vec!["fixture.provider".into()],
            ..Frame::op("register")
        })
        .unwrap();
    assert_eq!(provider.recv().await.unwrap().op, "registered");
    handle
        .register_plugin(
            "plugin-secret".into(),
            "fixture".into(),
            vec!["fixture.*".into()],
        )
        .await
        .unwrap();
    let mut plugin = handle
        .connect_authenticated("plugin-secret".into(), false)
        .await
        .unwrap();
    plugin.recv().await.unwrap();
    let mut ordinary = handle.connect().await.unwrap();
    ordinary.recv().await.unwrap();
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/bus?token=fixture"))
            .await
            .unwrap();
    socket.next().await.unwrap().unwrap();
    handle.disconnect_for_machine_stop().await.unwrap();
    let close = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let tokio_tungstenite::tungstenite::Message::Close(Some(close)) = close else {
        panic!("expected close frame")
    };
    assert_eq!(u16::from(close.code), 4001);
    assert_eq!(close.reason, "machine stopping; reconnect only to wake");
    assert!(ordinary.recv().await.is_none());
    assert_eq!(ordinary.close_code(), Some(4001));
    for (index, connection) in [&mut internal, &mut provider, &mut plugin]
        .into_iter()
        .enumerate()
    {
        let method = format!("fixture.alive{index}");
        connection
            .send(Frame {
                methods: vec![method.clone()],
                ..Frame::op("register")
            })
            .unwrap();
        let response = connection.recv().await.unwrap();
        assert_eq!(response.op, "registered");
        assert_eq!(response.methods, vec![method]);
        assert_eq!(connection.close_code(), None);
    }
    hub.shutdown().unwrap();
}
