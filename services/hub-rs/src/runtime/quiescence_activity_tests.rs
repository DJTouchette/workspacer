use super::*;
#[tokio::test]
async fn passive_polling_preserves_interaction_and_internal_identity_is_host_owned() {
    let options = Options::default()
        .handler("sessions.snapshots", |_, _| async {
            Ok(Value::Array(vec![]))
        })
        .handler("fleet.quiescence", |caller, _| async move {
            Ok(serde_json::json!({"sequence":caller.activity_seq}))
        });
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let mut native = handle.connect().await.unwrap();
    let internal = handle.connect_service().await.unwrap();
    native
        .send(Frame {
            op: "activity".into(),
            ..Default::default()
        })
        .unwrap();
    let before = handle
        .quiescence_clients()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.connection_id == native.id)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;
    native
        .send(Frame {
            op: "call".into(),
            id: "q1".into(),
            method: "sessions.snapshots".into(),
            ..Default::default()
        })
        .unwrap();
    while native.recv().await.unwrap().id != "q1" {}
    let rows = handle.quiescence_clients().await.unwrap();
    let after = rows.iter().find(|c| c.connection_id == native.id).unwrap();
    assert_eq!(before.idle_active_ms, after.idle_active_ms);
    assert!(after.activity_seq > before.activity_seq);
    assert!(!after.internal);
    assert!(
        rows.iter()
            .find(|c| c.connection_id == internal.id)
            .unwrap()
            .internal
    );
    native
        .send(Frame {
            op: "call".into(),
            id: "q2".into(),
            method: "fleet.quiescence".into(),
            ..Default::default()
        })
        .unwrap();
    let sequence = loop {
        let reply = native.recv().await.unwrap();
        if reply.id == "q2" {
            break reply.result.unwrap()["sequence"].as_u64().unwrap();
        }
    };
    native
        .send(Frame {
            op: "activity".into(),
            ..Default::default()
        })
        .unwrap();
    let later = handle
        .quiescence_clients()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.connection_id == native.id)
        .unwrap();
    assert!(
        later.activity_seq > sequence,
        "later input invalidates query self-exclusion even within one clock tick"
    );
    drop(native);
    drop(internal);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}
