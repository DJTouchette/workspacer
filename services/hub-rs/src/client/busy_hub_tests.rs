//! A hub whose command queue stays full, and a client that falls behind: slow
//! for both, and the end of neither's connection.
use super::*;
use crate::{Hub, Options};
use serde_json::json;

/// More producers than the command queue has slots, each always wanting one.
/// Its slots go to those in line, so whoever only looks finds it full.
struct Flood(tokio::task::JoinSet<()>);
impl Flood {
    async fn start(hub: &Handle, topic: &'static str) -> Self {
        let mut producers = tokio::task::JoinSet::new();
        for _ in 0..600 {
            let hub = hub.clone();
            producers.spawn(async move {
                while hub
                    .publish_wait(Event::new(topic, "fixture", Value::Null))
                    .await
                    .is_ok()
                {}
            });
        }
        // Until a caller that does not wait is refused.
        while hub
            .publish(Event::new("fixture.probe", "fixture", Value::Null))
            .is_ok()
        {
            tokio::task::yield_now().await;
        }
        Self(producers)
    }
}

async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_command_queue_slows_clients_and_services_and_disconnects_none() {
    let mut options =
        Options::default().handler("fixture.echo", |_, params| async move { Ok(params) });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture".into();
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let handle = hub.handle();
    let embedded = Client::connect(&handle).await.unwrap();
    let socket = Client::connect_remote(&format!("ws://{address}/bus"), "fixture")
        .await
        .unwrap();
    let mut flood = Flood::start(&handle, "fixture.flood").await;
    for client in [&embedded, &socket] {
        for n in 0..50 {
            let topics = BTreeSet::from([format!("fixture.topic.{n}")]);
            within("topics", client.topics(topics)).await.unwrap();
            let reply = within("a call", client.call("fixture.echo", json!(n))).await;
            assert_eq!(reply.unwrap(), n);
        }
        let event = Event::new("fixture.said", "fixture", Value::Null);
        within("a publish", client.publish(event)).await.unwrap();
        assert_eq!(client.disconnect_reason(), None);
    }
    // What services ask as they start and run, which ends the hub if it fails.
    within("a service", handle.connect_service()).await.unwrap();
    within("health", handle.health()).await.unwrap();
    flood.0.shutdown().await;
    within("stop", tokio::task::spawn_blocking(move || hub.shutdown()))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn dropped_events_are_told_once_after_every_older_one() {
    let mut options = Options::default();
    options.event_buffer = 3;
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let mut peer = handle.connect().await.unwrap();
    assert_eq!(peer.recv().await.unwrap().op, "hello");
    peer.send(Frame {
        topics: vec!["fixture.state".into(), "sessions.conversation.one".into()],
        ..Frame::op("subscribe")
    })
    .unwrap();
    assert_eq!(peer.recv().await.unwrap().op, "subscribed");
    let publish = async |topic: &str, n: i32| {
        handle
            .publish_wait(Event::new(topic, "fixture", json!(n)))
            .await
            .unwrap()
    };
    for round in 0..2 {
        for n in 0..5 {
            publish("fixture.state", n).await;
        }
        publish("sessions.conversation.one", 5).await;
        handle.health().await.unwrap();
        let mut told = Vec::new();
        for _ in 0..5 {
            let event = peer.recv_or_missed().await.unwrap().event.unwrap();
            told.push((event.topic, event.data.unwrap_or(Value::Null)));
        }
        let ready = json!({"session_id":"one","ready":true});
        assert_eq!(
            told,
            [
                ("fixture.state".to_owned(), json!(0)),
                ("fixture.state".to_owned(), json!(1)),
                ("fixture.state".to_owned(), json!(2)),
                ("sessions.conversation.one".to_owned(), ready),
                (EVENTS_MISSED.to_owned(), Value::Null),
            ],
            "round {round}"
        );
        publish("fixture.state", 6).await;
        let next = peer.recv_or_missed().await.unwrap().event.unwrap();
        assert_eq!(next.data, Some(json!(6)), "told once");
    }
    // Everyone else (a socket's writer) reads what it always has.
    for n in 0..5 {
        publish("fixture.state", n).await;
    }
    handle.health().await.unwrap();
    for n in 0..3 {
        assert_eq!(
            peer.recv().await.unwrap().event.unwrap().data,
            Some(json!(n))
        );
    }
    publish("fixture.state", 7).await;
    assert_eq!(
        peer.recv().await.unwrap().event.unwrap().data,
        Some(json!(7))
    );
    drop(peer);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}
