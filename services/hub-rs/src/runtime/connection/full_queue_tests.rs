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
        link: false,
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

#[tokio::test]
async fn an_answer_does_not_wait_behind_a_drained_backlog() {
    let (tx, _commands) = mpsc::channel(1);
    let (_state, status) = watch::channel(Status::Starting);
    let (answers, reliable) = mpsc::channel(1);
    let (publish, events) = mpsc::channel(4);
    let (_closed, closed) = watch::channel(false);
    for row in ["a", "b"] {
        let event = Event::new("sessions.snapshot", "brain", json!(row));
        publish.try_send(SharedEvent::new(event)).unwrap();
    }
    let mut connection = Connection {
        close_code: Arc::default(),
        network: Arc::default(),
        close_done: watch::channel(false).0,
        id: 1,
        handle: Handle { tx, status },
        reliable,
        events,
        desynced: Arc::new(Mutex::new([MISSED.to_owned()].into())),
        desync_frames: VecDeque::new(),
        link: false,
        closed,
        release: mpsc::unbounded_channel().0,
    };
    let mut got = Vec::new();
    for turn in 0..4 {
        let frame = connection.recv_or_missed().await.unwrap();
        got.push(frame.event.map_or(frame.op, |event| event.topic));
        if turn == 0 {
            answers.try_send(Frame::op("result")).unwrap();
        }
    }
    let row = "sessions.snapshot";
    assert_eq!(got, [row, "result", row, EVENTS_MISSED]);
}

/// Told at once, it would ask for the whole screen again while the queue is
/// still full, lose part of that too, and so on.
#[tokio::test]
async fn a_link_is_told_to_start_a_terminal_over_only_once_its_queue_is_empty() {
    for (link, expected) in [(true, 3), (false, 1)] {
        let (tx, _commands) = mpsc::channel(1);
        let (_state, status) = watch::channel(Status::Starting);
        let (_answers, reliable) = mpsc::channel(1);
        let (publish, events) = mpsc::channel(4);
        let (_closed, closed) = watch::channel(false);
        for _ in 0..3 {
            let event = Event::new("pty.bytes.t1", "brain", json!("aGk="));
            publish.try_send(SharedEvent::new(event)).unwrap();
        }
        let mut connection = Connection {
            close_code: Arc::default(),
            network: Arc::default(),
            close_done: watch::channel(false).0,
            id: 1,
            handle: Handle { tx, status },
            reliable,
            events,
            desynced: Arc::new(Mutex::new(["pty.bytes.t1".to_owned()].into())),
            desync_frames: VecDeque::new(),
            link,
            closed,
            release: mpsc::unbounded_channel().0,
        };
        let mut got = Vec::new();
        for _ in 0..4 {
            let frame = connection.recv_or_missed().await.unwrap();
            got.push(frame.event.unwrap().topic);
        }
        assert_eq!(got.iter().position(|t| t == "pty.desync"), Some(expected));
    }
}
