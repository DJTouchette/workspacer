//! A client over a command queue nobody empties until the test does.
use super::*;
use crate::client::Client;

#[tokio::test]
async fn a_call_given_up_on_while_it_waits_for_room_is_never_made() {
    let (tx, mut commands) = mpsc::channel(1);
    let (_state, status) = watch::channel(Status::Starting);
    let (_reliable, reliable) = mpsc::channel(1);
    let (_events, events) = mpsc::channel(1);
    let (_closed, closed) = watch::channel(false);
    let filler = || Command::Publish(Event::new("fixture.filler", "fixture", Value::Null));
    tx.try_send(filler()).ok().unwrap();
    let client = Client::from_connection(Connection {
        close_code: Arc::default(),
        network: Arc::default(),
        close_done: watch::channel(false).0,
        id: 1,
        handle: Handle { tx, status },
        reliable,
        events,
        desynced: Arc::default(),
        desync_frames: VecDeque::new(),
        closed,
        release: mpsc::unbounded_channel().0,
    });
    let soon = Duration::from_millis(50);
    let gone = client.call_with_timeout("fixture.gone", Value::Null, soon);
    assert!(gone.await.is_err());
    assert_eq!(client.disconnect_reason(), None, "busy is not gone");
    let waiting = client.clone();
    let waiting = tokio::spawn(async move { waiting.call("fixture.next", Value::Null).await });
    assert!(matches!(commands.recv().await, Some(Command::Publish(_))));
    // Neither the call nor a cancel for it.
    let next = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await;
    let Ok(Some(Command::Frame(1, frame))) = next else {
        panic!("the next call was not made");
    };
    assert_eq!(
        (frame.op.as_str(), frame.method.as_str()),
        ("call", "fixture.next")
    );
    waiting.abort();
}
