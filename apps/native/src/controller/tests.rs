//! Controller loop tests: republishing and the hello access list.
use super::*;
use serde_json::json;

mod republish_tests {
    use super::*;

    fn controller_loop() -> ControllerLoop {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        ControllerLoop::new(Backend::connect(config).0)
    }

    fn data(topic: &str, data: Value) -> Event {
        Event::Data {
            topic: topic.into(),
            data,
            hub: None,
        }
    }

    /// Only a change republishes: a repeated snapshot and terminal bytes
    /// (which wake the window through the feed) leave the view alone.
    #[tokio::test]
    async fn repeated_snapshots_and_terminal_output_do_not_republish() {
        let mut ctl = controller_loop();
        let snapshot = json!({"sessionId":"a","label":"One","mode":"working"});
        ctl.event(data("sessions.snapshot", snapshot.clone())).await;
        assert!(ctl.fleet_dirty);
        (ctl.dirty, ctl.fleet_dirty) = (false, false);

        ctl.event(data("sessions.snapshot", snapshot)).await;
        assert!(!ctl.dirty && !ctl.fleet_dirty, "same snapshot");

        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","label":"Two"}),
        ))
        .await;
        assert!(ctl.fleet_dirty, "a changed label republishes");
        (ctl.dirty, ctl.fleet_dirty) = (false, false);

        ctl.event(data("pty.bytes.shell", json!("aGk="))).await;
        assert!(!ctl.dirty && !ctl.fleet_dirty, "terminal output");
    }

    /// Host resource samples, this hub's and a peer's, reach the Hosts view
    /// while it is watched (the topic family is `hosts.*`).
    #[tokio::test]
    async fn host_resource_samples_reach_the_hosts_view() {
        let mut ctl = controller_loop();
        ctl.hosts_watch = true;
        let sample = |at: u64| json!({"host":"box","sampledAt":at,"cpu":{"cores":8}});
        ctl.event(data(events::HOSTS_RESOURCES, sample(1))).await;
        assert!(ctl.dirty, "a local sample republishes");
        ctl.event(Event::Data {
            topic: events::HOSTS_RESOURCES.into(),
            data: sample(2),
            hub: Some("laptop".into()),
        })
        .await;
        let resources = &ctl.view.topology.hosts_live.resources;
        assert_eq!(resources.len(), 2, "{resources:?}");
        assert!(resources.contains_key("laptop"));
    }

    /// The window's wake loop holds the feed from the channel's first view,
    /// published before any controller loop exists; the loop must queue into it.
    #[tokio::test]
    async fn loop_queues_output_into_the_feed_the_window_waits_on() {
        let (controller, commands, updates) = Controller::channels();
        let waited_on = controller.views.borrow().sessions.terminal_feed.clone();
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let (sender, events) = async_channel::unbounded();
        drop(sender);
        // A closed event stream publishes once and stops.
        ControllerLoop::new(Backend::connect(config).0)
            .run(events, commands, updates)
            .await;
        assert!(Arc::ptr_eq(
            &controller.views.borrow().sessions.terminal_feed,
            &waited_on
        ));
    }

    /// Typing settles one input call per key; a delivered key, a resize and
    /// a keepalive leave the view alone, and a failed delivery still shows.
    #[tokio::test]
    async fn delivered_terminal_input_does_not_republish() {
        let mut ctl = controller_loop();
        ctl.shells.insert(
            "a".into(),
            Shell {
                id: Some("shell".into()),
                cwd: "/work".into(),
                wanted: true,
                attached: true,
                generation: 1,
                input: Vec::new(),
                input_busy: true,
                size: (100, 24),
                resize_pending: false,
                resize_busy: true,
                last_keepalive: Instant::now(),
            },
        );
        let epoch = ctl.epoch;
        for step in [
            ShellStep::Input(Ok(json!({"ok":true}))),
            ShellStep::Resized,
            ShellStep::Keepalive(Ok(json!({"ok":true}))),
        ] {
            ctl.complete(Completion::Terminal(epoch, "a".into(), 1, step))
                .await;
            assert!(!ctl.dirty && !ctl.fleet_dirty);
        }
        assert!(!ctl.shells["a"].input_busy && !ctl.shells["a"].resize_busy);

        ctl.complete(Completion::Terminal(
            epoch,
            "a".into(),
            1,
            ShellStep::Input(Err(anyhow!("closed"))),
        ))
        .await;
        assert!(ctl.dirty, "a failed delivery is shown");
        assert!(
            ctl.view.sessions.terminals["a"]
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("Input was not delivered"))
        );
        ctl.dirty = false;
        // The next delivered key clears that error, which is a change.
        ctl.complete(Completion::Terminal(
            epoch,
            "a".into(),
            1,
            ShellStep::Input(Ok(json!({"ok":true}))),
        ))
        .await;
        assert!(ctl.dirty && ctl.view.sessions.terminals["a"].error.is_none());
    }

    /// A hub's alias-version guess lasts as long as that hub's connection:
    /// leaving it or reconnecting forgets it, and a late seed from a hub
    /// already left teaches nothing.
    #[tokio::test]
    async fn a_hubs_alias_guesses_end_with_its_connection() {
        let name = || crate::launch::model_catalog::model_display_name("haiku");
        let seed =
            |epoch| Completion::ModelSeed(epoch, Ok(vec![("haiku".into(), "Haiku 7.3".into())]));
        let mut ctl = controller_loop();
        let left = ctl.epoch;
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku 7.3");
        ctl.disconnected("gone".into(), false);
        assert_eq!(name(), "Haiku");
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku", "a late seed from the hub that was left");
        ctl.event(Event::Connected).await;
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku", "a late seed after the next connect");
        ctl.complete(seed(ctl.epoch)).await;
        assert_eq!(name(), "Haiku 7.3");
        // A reconnect without a disconnect first forgets it as well.
        ctl.event(Event::Connected).await;
        assert_eq!(name(), "Haiku");
    }
}

mod access_tests {
    use super::*;

    #[test]
    fn hello_lists_methods_and_wildcards_match_whole_namespaces() {
        assert_eq!(
            hello_methods(&json!({"op":"hello","methods":["launch.*","sessions.approve",3]})),
            Some(vec!["launch.*".to_owned(), "sessions.approve".to_owned()])
        );
        assert_eq!(hello_methods(&json!({"op":"hello"})), None);
        let view = |methods: Option<Vec<&str>>| View {
            shell: crate::shell::state::ShellState {
                methods: methods.map(|m| Arc::new(m.into_iter().map(str::to_owned).collect())),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            view(None).may_call("sessions.compact"),
            "unknown tier: offered"
        );
        assert!(view(Some(vec!["*"])).may_call("launch.fork"));
        let triage = view(Some(vec!["sessions.approve", "launch.*"]));
        assert!(triage.may_call("sessions.approve"));
        assert!(triage.may_call("launch.fork"));
        assert!(!triage.may_call("launch"));
        assert!(!triage.may_call("launchx.fork"));
        assert!(!triage.may_call("sessions.compact"));
        assert!(!view(Some(vec![])).may_call("sessions.approve"));
        assert!(method_matches("git.*", "git.status"));
        assert!(!method_matches("git.*", "git."));
        assert!(!method_matches("sessions.approve*", "sessions.approveAll"));
    }
}
