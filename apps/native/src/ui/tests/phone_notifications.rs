//! Settings → Remote → Phone notifications.
use super::*;

/// Opening Remote reads the devices subscribed to phone notifications; each
/// shows its push service, access level, last delivery and failure, and its
/// test button asks the hub to test that one device.
#[gpui::test]
fn remote_settings_read_push_devices_and_send_a_test(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(2400.)));
    let list = serde_json::json!({"subscriptions":[
        {"endpoint":"https://fcm.googleapis.com/fcm/send/a","service":"fcm.googleapis.com",
         "client":"/m-next · Android","scope":"triage","revoked":false,
         "delivery":{"lastSuccess":"2026-12-05T10:00:00Z","delivered":3,"failures":0}},
        {"endpoint":"https://web.push.apple.com/b","service":"web.push.apple.com",
         "client":"/m · iPhone","scope":"view","revoked":false,
         "delivery":{"lastFailure":"2026-12-05T09:00:00Z","failures":2,"lastStatus":403,
             "lastError":"the push service refused this hub's VAPID credentials (403)"}}
    ]});
    let sent = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|c| match c {
                Command::Request(ContextRequest::Topology(request)) => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::Remote, cx);
            let mut next = state("a");
            next.topology.push_devices = RequestState {
                number: 1,
                request: TopologyRequest::PushDevices.into(),
                loading: false,
                value: Arc::new(list.clone()),
                error: None,
            }
            .into();
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        sent(&mut commands)
            .iter()
            .any(|r| matches!(r, TopologyRequest::PushDevices)),
        "opening Remote reads the phone-notification devices"
    );
    workspace.read_with(&visual, |this, _| {
        let devices = &this.view.topology.push_devices().unwrap().devices;
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].access(), "Triage");
        assert!(devices[1].problem().unwrap().contains("VAPID"));
    });
    assert!(visual.debug_bounds("push-device-0").is_some());
    assert!(visual.debug_bounds("push-device-1").is_some());

    let test = visual.debug_bounds("push-test-1").unwrap();
    visual.simulate_click(test.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        sent(&mut commands).iter().any(|r| matches!(r,
            TopologyRequest::PushTest(endpoint) if endpoint == "https://web.push.apple.com/b")),
        "the button tests that one device"
    );

    // The answer names why, and its fresh list replaces the older read.
    let mut after = list.clone();
    after["subscriptions"][1]["delivery"]["failures"] = 3.into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.topology.push_devices = RequestState {
                number: 1,
                request: TopologyRequest::PushDevices.into(),
                loading: false,
                value: Arc::new(list.clone()),
                error: None,
            }
            .into();
            next.topology.push_test = RequestState {
                number: 2,
                request: TopologyRequest::PushTest("https://web.push.apple.com/b".into()).into(),
                loading: false,
                value: Arc::new(serde_json::json!({
                    "endpoint":"https://web.push.apple.com/b",
                    "test":{"devices":1,"results":[{"service":"web.push.apple.com","delivered":false,
                        "status":403,"reason":"the push service refused this hub's VAPID credentials (403)"}]},
                    "devices":after
                })),
                error: None,
            }
            .into();
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        let tested = this.view.topology.push_test.ready().unwrap();
        assert!(!tested.delivered);
        assert!(tested.message.starts_with("Not delivered: "));
        assert_eq!(
            this.view.topology.push_devices().unwrap().devices[1].failures,
            3
        );
    });
    assert!(visual.debug_bounds("push-test-1").is_some());
}
