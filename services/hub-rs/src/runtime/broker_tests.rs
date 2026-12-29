//! Retained broker assertions against actual actor queues and admission state.
use super::*;

fn event(mail: &mut Mailbox) -> Event {
    mail.events
        .try_recv()
        .expect("expected enqueued event")
        .event
        .clone()
}
#[tokio::test]
async fn matching_fanout_topic_changes_and_disconnect_close_actual_queues() {
    let mut core = core();
    let mut a = peer(&mut core, 1, Identity::host("a"), 8);
    let mut b = peer(&mut core, 2, Identity::host("b"), 8);
    let mut silent = peer(&mut core, 3, Identity::host("silent"), 8);
    topics(&mut core, 1, "subscribe", &["agent.*", "agent.*"]);
    assert_eq!(take(&mut a).topics, vec!["agent.*"]);
    topics(&mut core, 2, "subscribe", &["*"]);
    take(&mut b);
    core.publish(Event::new("git.changed", "fixture", Value::Null));
    assert!(a.events.try_recv().is_err());
    assert_eq!(event(&mut b).topic, "git.changed");
    core.publish(Event::new("agent.spawned", "fixture", json!({"id":"one"})));
    let first = event(&mut a);
    assert_eq!(event(&mut b), first);
    assert!(first.id.starts_with("ev-"));
    assert!(chrono::DateTime::parse_from_rfc3339(&first.time).is_ok());
    assert!(
        silent.events.try_recv().is_err(),
        "empty topic list must match nothing"
    );
    topics(&mut core, 1, "unsubscribe", &["agent.*"]);
    assert!(take(&mut a).topics.is_empty());
    core.publish(Event::new("agent.spawned", "fixture", Value::Null));
    assert!(a.events.try_recv().is_err());
    event(&mut b);
    topics(&mut core, 1, "subscribe", &["agent.*"]);
    assert_eq!(take(&mut a).topics, vec!["agent.*"]);
    core.disconnect(2);
    core.disconnect(2); // repeat removal is inert
    assert!(!core.peers.contains_key(&2));
    assert_eq!(
        b.events.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    );
    core.publish(Event::new("agent.done", "fixture", Value::Null));
    assert_eq!(event(&mut a).topic, "agent.done");
    assert!(silent.events.try_recv().is_err());
}

#[tokio::test]
async fn subscription_admission_is_bounded_before_processing_large_batches() {
    let mut core = core();
    let mut subscriber = peer(&mut core, 1, scoped(Scope::View, vec![]), 8);
    let huge: Vec<_> = (0..100_000).map(|i| format!("topic.{i}")).collect();
    let started = Instant::now();
    core.frame(
        1,
        Frame {
            topics: huge.clone(),
            ..Frame::op("subscribe")
        },
    );
    assert!(!take(&mut subscriber).error.is_empty());
    assert!(core.peers[&1].topics.is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "oversized frame processing stalled broker"
    );
    for chunk in huge[..768].chunks(256) {
        core.frame(
            1,
            Frame {
                topics: chunk.to_vec(),
                ..Frame::op("subscribe")
            },
        );
        take(&mut subscriber);
    }
    assert_eq!(core.peers[&1].topics.len(), 512);
    assert_eq!(core.peers[&1].topics[511], "topic.511");
    core.frame(
        1,
        Frame {
            topics: huge.clone(),
            ..Frame::op("unsubscribe")
        },
    );
    assert!(!take(&mut subscriber).error.is_empty());
    assert_eq!(
        core.peers[&1].topics.len(),
        512,
        "rejected frame changed membership"
    );
    for chunk in huge[..512].chunks(256) {
        core.frame(
            1,
            Frame {
                topics: chunk.to_vec(),
                ..Frame::op("unsubscribe")
            },
        );
        take(&mut subscriber);
    }
    assert!(core.peers[&1].topics.is_empty());
    topics(&mut core, 1, "subscribe", &["topic.0", "topic.0"]);
    assert_eq!(take(&mut subscriber).topics, vec!["topic.0"]);
}

#[tokio::test]
async fn denied_and_closed_consumers_cost_no_event_slot_or_desync_bookkeeping() {
    let mut core = core();
    let mut denied = peer(&mut core, 1, scoped(Scope::View, vec![]), 1);
    let mut closed = peer(&mut core, 2, Identity::host("closed"), 1);
    for (id, mail) in [(1, &mut denied), (2, &mut closed)] {
        topics(&mut core, id, "subscribe", &["*"]);
        take(mail);
    }
    core.peers[&2].closed.send_replace(true);
    for _ in 0..200 {
        core.publish(Event::new(
            "pty.bytes.SECRET-42",
            "fixture",
            json!({"bytes":"secret"}),
        ));
    }
    for id in [1, 2] {
        assert_eq!(
            core.peers[&id].events.capacity(),
            1,
            "unauthorized event occupied a queue slot"
        );
        assert!(
            core.peers[&id].desynced.lock().unwrap().is_empty(),
            "unauthorized stream left a named repair record"
        );
    }
    core.publish(Event::new(
        "sessions.snapshot",
        "fixture",
        json!({"id":"public"}),
    ));
    assert_eq!(
        event(&mut denied).topic,
        "sessions.snapshot",
        "admission must not mute allowed events"
    );
    assert!(closed.events.try_recv().is_err());
}

#[tokio::test]
async fn idle_actor_sleeps_until_its_next_deadline() {
    let mut core = core();
    let mut caller = peer(&mut core, 1, Identity::host("caller"), 8);
    let mut provider = peer(&mut core, 2, Identity::host("provider"), 8);
    let revalidation = core.last_revalidation + REVALIDATE_EVERY;
    assert_eq!(core.next_sweep(), revalidation, "idle actor polled early");
    register(&mut core, 2, "fixture.slow");
    take(&mut provider);
    call(&mut core, 1, "slow", "fixture.slow", Value::Null);
    take(&mut provider);
    assert_eq!(core.pending.len(), 1);
    let deadline = Instant::now() + Duration::from_secs(1);
    core.pending
        .values_mut()
        .for_each(|p| p.deadline = deadline);
    assert_eq!(core.next_sweep(), deadline);
    core.pending
        .values_mut()
        .for_each(|p| p.deadline = Instant::now());
    core.sweep();
    assert!(core.pending.is_empty());
    assert!(!take(&mut caller).error.is_empty(), "timeout not reported");
    core.peers[&2].closed.send_replace(true);
    assert!(
        core.next_sweep() <= Instant::now(),
        "closed peer must be reaped"
    );
    core.sweep();
    assert!(!core.peers.contains_key(&2));
    assert_eq!(core.next_sweep(), revalidation);
}

#[tokio::test]
async fn fanout_shares_one_event_and_serializes_it_once() {
    let mut core = core();
    let mut a = peer(&mut core, 1, Identity::host("a"), 8);
    let mut b = peer(&mut core, 2, Identity::host("b"), 8);
    for (id, mail) in [(1, &mut a), (2, &mut b)] {
        topics(&mut core, id, "subscribe", &["pty.bytes.*"]);
        take(mail);
    }
    core.publish(Event::new(
        "pty.bytes.one",
        "fixture",
        json!({"bytes":"QUJD","seq":1}),
    ));
    let first = a.events.try_recv().unwrap();
    let second = b.events.try_recv().unwrap();
    assert!(Arc::ptr_eq(&first, &second), "subscribers got deep copies");
    let wire = Outgoing::Event(first.clone()).to_json().unwrap();
    assert!(std::ptr::eq(first.json().unwrap(), second.json().unwrap()));
    let expected = serde_json::to_string(&Outgoing::Event(second).into_frame()).unwrap();
    assert_eq!(wire, expected);
    assert_eq!(
        Frame::decode(wire.as_bytes()).unwrap().event.unwrap(),
        first.event
    );
}

#[tokio::test]
async fn a_noisy_terminal_leaves_a_links_other_events_their_room() {
    let mut core = core();
    let mut link = Identity::host("link");
    link.federated = true;
    let mut linked = peer(&mut core, 1, link, 8);
    let mut window = peer(&mut core, 2, Identity::host("window"), 8);
    for (id, mail) in [(1, &mut linked), (2, &mut window)] {
        topics(&mut core, id, "subscribe", &["*"]);
        take(mail);
    }
    for _ in 0..6 {
        core.publish(Event::new("pty.bytes.t1", "fixture", Value::Null));
    }
    core.publish(Event::new("agent.spawned", "fixture", Value::Null));
    let sent = |mail: &mut Mailbox| {
        std::iter::from_fn(|| mail.events.try_recv().ok())
            .map(|event| event.event.topic.clone())
            .collect::<Vec<_>>()
    };
    let over = sent(&mut linked);
    assert_eq!(over.iter().filter(|t| *t == "pty.bytes.t1").count(), 4);
    assert_eq!(over.last().unwrap(), "agent.spawned");
    // It is told to attach again, and that it missed nothing else.
    let marks = core.peers[&1].desynced.lock().unwrap().clone();
    assert_eq!(marks.into_iter().collect::<Vec<_>>(), ["pty.bytes.t1"]);
    assert_eq!(sent(&mut window).len(), 7);
}

#[tokio::test]
async fn slow_consumer_drops_are_nonblocking_bounded_and_stream_specific() {
    let mut core = core();
    let mut slow = peer(&mut core, 1, Identity::host("slow"), 1);
    let mut fast = peer(&mut core, 2, Identity::host("fast"), 1);
    for (id, mail) in [(1, &mut slow), (2, &mut fast)] {
        topics(&mut core, id, "subscribe", &["*"]);
        take(mail);
    }
    core.publish(Event::new("pty.bytes.filler", "fixture", Value::Null));
    assert!(
        core.peers[&1].desynced.lock().unwrap().is_empty(),
        "delivered stream marked corrupt"
    );
    event(&mut fast);
    let started = Instant::now();
    for i in 0..1000 {
        core.publish(Event::new(
            format!("pty.bytes.session-{i}"),
            "fixture",
            Value::Null,
        ));
        assert_eq!(event(&mut fast).topic, format!("pty.bytes.session-{i}"));
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "full queue stalled publisher or healthy consumer"
    );
    // 64 streams by name, and one mark for all that is past those.
    assert_eq!(core.peers[&1].desynced.lock().unwrap().len(), 65);
    assert!(core.peers[&2].desynced.lock().unwrap().is_empty());
    let repairs = std::mem::take(&mut *core.peers[&1].desynced.lock().unwrap());
    assert!(repairs.contains("pty.bytes.session-0"));
    assert!(std::mem::take(&mut *core.peers[&1].desynced.lock().unwrap()).is_empty());
    assert_eq!(event(&mut slow).topic, "pty.bytes.filler");
    core.publish(Event::new("agent.spawned", "fixture", Value::Null));
    core.publish(Event::new("agent.spawned", "fixture", Value::Null));
    assert_eq!(
        *core.peers[&1].desynced.lock().unwrap(),
        BTreeSet::from([MISSED.to_owned()]),
        "a discrete drop is marked, and invents no stream repair"
    );
    assert_eq!(event(&mut slow).topic, "agent.spawned");
}

#[tokio::test]
async fn envelope_stamp_preserves_existing_identity_and_typed_json_payload() {
    let mut core = core();
    let mut subscriber = peer(&mut core, 1, Identity::host("fixture"), 4);
    topics(&mut core, 1, "subscribe", &["*"]);
    take(&mut subscriber);
    let supplied = Event {
        id: "upstream-event".into(),
        time: "2026-01-02T03:04:05Z".into(),
        hub: "peer".into(),
        ..Event::new(
            "agent.done",
            "fixture",
            json!({"number":9007199254740993_u64}),
        )
    };
    core.publish(supplied.clone());
    assert_eq!(event(&mut subscriber), supplied);
    core.publish(Event {
        time: "0001-01-01T00:00:00Z".into(),
        ..Event::new("agent.done", "fixture", Value::Null)
    });
    let stamped = event(&mut subscriber);
    assert_eq!(stamped.id, "ev-1");
    assert_ne!(stamped.time, "0001-01-01T00:00:00Z");
    let encoded = serde_json::to_value(&supplied).unwrap();
    assert_eq!(encoded["data"]["number"], 9007199254740993_u64);
    assert_eq!(encoded["type"], "agent.done");
    assert_eq!(encoded["hub"], "peer");
    assert!(
        serde_json::to_value(Event::default())
            .unwrap()
            .get("data")
            .is_none()
    );
    assert!(
        serde_json::to_value(Event::default())
            .unwrap()
            .get("hub")
            .is_none()
    );
}
