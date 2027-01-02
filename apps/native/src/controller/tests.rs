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

    /// Usage and installed CLIs are polled once per app: a chat beside the
    /// window's copies them, and an older report never replaces a newer one.
    #[tokio::test]
    async fn a_chat_beside_the_window_copies_what_it_polls() {
        let report = |at: i64| {
            Some(crate::wire::dto::usage::usage_report(
                &json!({"evaluated_at":at,"providers":[]}),
            ))
        };
        let window = controller_loop();
        let mut view = window.view.clone();
        view.usage.settle(report(20), None);
        view.launch.installed.insert("claude".into(), true);
        let (updates, views) = tokio::sync::watch::channel(Arc::new(view.clone()));
        let mut ctl = controller_loop();
        ctl.beside = Some(beside::Beside::following(window.window.subscribe(), views));
        ctl.copy_window_reads();
        assert_eq!(ctl.view.usage.evaluated_at(), Some(20));
        assert_eq!(ctl.view.launch.installed.get("claude"), Some(&true));
        assert!(std::mem::take(&mut ctl.dirty));
        ctl.view.usage.settle(report(30), None);
        view.launch.installed.clear();
        updates.send_replace(Arc::new(view));
        ctl.copy_window_reads();
        assert_eq!(ctl.view.usage.evaluated_at(), Some(30));
        assert!(ctl.view.launch.installed.is_empty());
        // Nothing new.
        ctl.dirty = false;
        ctl.copy_window_reads();
        assert!(!ctl.dirty);
        // The window's connection is gone.
        assert!(ctl.follow_window());
        drop(window);
        assert!(!ctl.follow_window());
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

    /// The machine's overload is known on every page, for as long as the
    /// connection to it lasts.
    #[tokio::test]
    async fn an_overload_is_kept_until_the_connection_ends() {
        let mut ctl = controller_loop();
        let busy = json!({"sampledAt": 1, "overload": {"since": 1, "causes": ["cpu"]}});
        ctl.event(data(events::HOSTS_RESOURCES, busy)).await;
        assert!(ctl.dirty && !ctl.hosts_watch);
        assert!(ctl.view.topology.overloaded.is_some());
        ctl.disconnected("gone".into(), false);
        assert!(ctl.view.topology.overloaded.is_none());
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
                seen: true,
                blank: false,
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
                detaching: Default::default(),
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

    /// A triage change that lost its compare-and-swap reads the document
    /// again; any other failure does not.
    #[tokio::test]
    async fn a_triage_conflict_re_reads_the_document() {
        use crate::sessions::requests::TriageChange;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let epoch = ctl.epoch;
        let completion = |error: &str| {
            Completion::Request(
                epoch,
                7,
                ContextRequest::Sessions(SessionsRequest::ChangeTriage {
                    change: TriageChange::Done {
                        session: "a".into(),
                    },
                }),
                Err(anyhow::anyhow!(error.to_owned())),
            )
        };
        ctl.complete(completion("sessionTriage.done: invalid sessionId"))
            .await;
        assert!(!ctl.view.loading("session-triage"));
        assert_eq!(ctl.view.sessions.triage_receipts.len(), 1);
        ctl.complete(completion(
            "sessionTriage: version conflict (expected 1, current 2)",
        ))
        .await;
        assert!(ctl.view.loading("session-triage"), "re-read");
        assert_eq!(ctl.view.sessions.triage_receipts.len(), 2);
    }

    /// The Lookout's status: adopted from `lookout.changed`, gone when an
    /// older hub refuses `lookout.status`, and never kept across a
    /// disconnect.
    #[tokio::test]
    async fn the_lookout_status_follows_its_event_and_an_older_hub_hides_it() {
        use crate::sessions::lookout::LookoutState;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.event(data(
            events::LOOKOUT_CHANGED,
            json!({"sessionId":"look","state":"noticing","unread":2}),
        ))
        .await;
        let status = ctl.view.sessions.lookout().unwrap();
        assert_eq!((status.state, status.unread), (LookoutState::Noticing, 2));
        // A linked machine's Lookout is that machine's own.
        ctl.event(Event::Data {
            topic: events::LOOKOUT_CHANGED.into(),
            data: json!({"state":"off"}),
            hub: Some("laptop".into()),
        })
        .await;
        assert_eq!(
            ctl.view.sessions.lookout().unwrap().state,
            LookoutState::Noticing
        );
        let epoch = ctl.epoch;
        let read = async |ctl: &mut ControllerLoop, reply: Result<Value>| {
            ctl.request(SessionsRequest::Lookout);
            let number = ctl.view.status("lookout").unwrap().number;
            ctl.complete(Completion::Request(
                epoch,
                number,
                ContextRequest::Sessions(SessionsRequest::Lookout),
                reply,
            ))
            .await;
        };
        read(
            &mut ctl,
            Err(anyhow::anyhow!("Unknown method: lookout.status")),
        )
        .await;
        assert!(ctl.view.sessions.lookout().is_none());
        read(&mut ctl, Ok(json!({"state":"idle","sessionId":"look"}))).await;
        assert_eq!(
            ctl.view.sessions.lookout().unwrap().state,
            LookoutState::Idle
        );
        ctl.disconnected("gone".into(), false);
        assert!(ctl.view.sessions.lookout().is_none());
    }

    /// A `lookout.status` answer sent before a `lookout.changed` is older
    /// than the event: it is dropped. A failed read keeps the status unless
    /// the hub does not offer the method (and no event came since).
    #[tokio::test]
    async fn a_stale_or_failed_lookout_read_keeps_the_newer_status() {
        use crate::sessions::lookout::LookoutState;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let epoch = ctl.epoch;
        let send = |ctl: &mut ControllerLoop| {
            ctl.request(SessionsRequest::Lookout);
            ctl.view.status("lookout").unwrap().number
        };
        let answer = async |ctl: &mut ControllerLoop, number, reply: Result<Value>| {
            ctl.complete(Completion::Request(
                epoch,
                number,
                ContextRequest::Sessions(SessionsRequest::Lookout),
                reply,
            ))
            .await;
        };
        let changed = async |ctl: &mut ControllerLoop, payload: Value| {
            ctl.event(data(events::LOOKOUT_CHANGED, payload)).await;
        };
        let state = |ctl: &ControllerLoop| ctl.view.sessions.lookout().map(|s| s.state);

        // The read goes out, an event overtakes it, then the read answers.
        let number = send(&mut ctl);
        changed(
            &mut ctl,
            json!({"sessionId":"look","state":"noticing","unread":1}),
        )
        .await;
        answer(
            &mut ctl,
            number,
            Ok(json!({"sessionId":"look","state":"idle"})),
        )
        .await;
        assert_eq!(state(&ctl), Some(LookoutState::Noticing));

        // A passing failure keeps what is held.
        let number = send(&mut ctl);
        answer(&mut ctl, number, Err(anyhow::anyhow!("connection reset"))).await;
        assert_eq!(state(&ctl), Some(LookoutState::Noticing));

        // "Unknown method" after a newer event: the event says it has one.
        let number = send(&mut ctl);
        changed(&mut ctl, json!({"sessionId":"look","state":"needsYou"})).await;
        answer(
            &mut ctl,
            number,
            Err(anyhow::anyhow!("Unknown method: lookout.status")),
        )
        .await;
        assert_eq!(state(&ctl), Some(LookoutState::NeedsYou));

        // A read with nothing newer than it is adopted.
        let number = send(&mut ctl);
        answer(
            &mut ctl,
            number,
            Ok(json!({"sessionId":"look","state":"idle"})),
        )
        .await;
        assert_eq!(state(&ctl), Some(LookoutState::Idle));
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

    /// Held transcripts are bounded by how many there are and by their
    /// retained text; the least recently shown go first.
    #[test]
    fn held_transcripts_are_capped_by_count_and_bytes() {
        use crate::conversation::conversation_controller::{
            MAX_HELD_BYTES, MAX_HELD_SESSIONS, trim_held,
        };
        use crate::conversation::transcript::Transcript;
        let held = |bytes: usize| {
            let mut transcript = Transcript::default();
            transcript.bytes = bytes;
            Held {
                epoch: 1,
                transcript,
                limit: CONVERSATION_PAGE,
            }
        };
        let mut sessions: VecDeque<(SessionId, Held)> = (0..MAX_HELD_SESSIONS + 3)
            .map(|n| (format!("s{n}").as_str().into(), held(10)))
            .collect();
        trim_held(&mut sessions, MAX_HELD_SESSIONS);
        assert_eq!(sessions.len(), MAX_HELD_SESSIONS);
        assert_eq!(sessions.front().unwrap().0, "s3", "oldest dropped first");

        let big = MAX_HELD_BYTES / 2 - 1;
        let mut sessions: VecDeque<(SessionId, Held)> = ["a", "b", "c"]
            .into_iter()
            .map(|id| (id.into(), held(big)))
            .collect();
        trim_held(&mut sessions, MAX_HELD_SESSIONS);
        let kept = sessions
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kept, ["b", "c"], "the byte budget drops the oldest");
    }

    /// What the user's own action waits on (the conversation picked, its
    /// first rows, a launch's receipt) is published at once; streaming
    /// output and reconciling reads still wait for the frame tick.
    #[tokio::test]
    async fn what_the_user_waits_on_publishes_without_the_frame_tick() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","transport":"stream"}),
        ))
        .await;
        ctl.urgent = false;
        assert!(!ctl.take_urgent(), "a snapshot waits for the tick");

        ctl.handle_command(Command::Select("a".into())).await;
        assert!(ctl.view.conversation.loading);
        assert!(ctl.take_urgent(), "the switch shows now");
        assert!(!ctl.take_urgent(), "and is asked for once");

        let read = |seq: u64, text: &str| {
            Completion::Conversation(
                0,
                0,
                Ok(
                    json!({"seq":seq,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]}),
                ),
            )
        };
        let fenced = |ctl: &ControllerLoop, completion| match completion {
            Completion::Conversation(_, _, result) => {
                Completion::Conversation(ctl.epoch, ctl.selection, result)
            }
            other => other,
        };
        let first = fenced(&ctl, read(1, "Hello"));
        ctl.complete(first).await;
        assert_eq!(ctl.view.conversation.transcript.rows.len(), 1);
        assert!(ctl.take_urgent(), "the rows a loader was waiting on");

        ctl.conversation_pending = true;
        let again = fenced(&ctl, read(2, "Hello, again"));
        ctl.complete(again).await;
        assert!(ctl.dirty && !ctl.take_urgent(), "a reconciling read");

        ctl.event(data(
            "sessions.conversation.a",
            json!({"session_id":"a","seq":3,"items":[{"kind":"assistant_text","text":"more"}]}),
        ))
        .await;
        assert!(ctl.dirty && !ctl.take_urgent(), "streamed output");

        ctl.dirty = false;
        ctl.complete(Completion::Spawn(
            1,
            NewSession::default(),
            None,
            Err(anyhow!("provider unavailable")),
        ))
        .await;
        assert!(ctl.take_urgent(), "a launch's receipt, failed or not");
    }

    /// A switch back to a conversation shown from its held rows publishes
    /// them at once, and the read behind them too when it lands: the frame
    /// tick, restarted by the switch's own publish, would hold that read
    /// back a whole interval. Reads after it still wait for the tick.
    #[tokio::test]
    async fn the_read_behind_held_rows_publishes_without_the_frame_tick() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        for id in ["a", "b"] {
            ctl.event(data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":"input","transport":"stream"}),
            ))
            .await;
        }
        let read = |ctl: &ControllerLoop, seq: u64, text: &str| {
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(
                    json!({"seq":seq,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]}),
                ),
            )
        };
        for id in ["a", "b"] {
            ctl.handle_command(Command::Select(id.into())).await;
            let first = read(&ctl, 1, id);
            ctl.complete(first).await;
            assert!(ctl.take_urgent());
        }
        ctl.handle_command(Command::Select("a".into())).await;
        assert!(!ctl.view.conversation.loading, "a's held rows show");
        assert!(ctl.take_urgent(), "at once");
        let fresh = read(&ctl, 2, "a, since");
        ctl.complete(fresh).await;
        assert_eq!(ctl.view.conversation.transcript.rows[0].text, "a, since");
        assert!(ctl.take_urgent(), "and so does the read behind them");
        ctl.conversation_pending = true;
        let again = read(&ctl, 3, "a, later");
        ctl.complete(again).await;
        assert!(ctl.dirty && !ctl.take_urgent(), "a later reconciling read");
    }

    /// By which a match of a search finds its message among others that say the
    /// same.
    #[tokio::test]
    async fn a_subagents_rows_know_their_messages_also_those_that_came_later() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input"}),
        ))
        .await;
        let child = ChildTarget {
            parent: "a".into(),
            agent: "kid".into(),
        };
        ctl.handle_command(Command::ViewChild(Some(child))).await;
        let said = json!({"kind":"user_message","text":"go on"});
        for reply in [
            json!({"seq":9,"item_ids":[7,9],"items":[said,said]}),
            json!({"seq":10,"since":9,"item_ids":[10],"items":[said]}),
        ] {
            let mut reply = reply;
            reply["session_id"] = "a".into();
            reply["agent_id"] = "kid".into();
            let read = Completion::Child(ctl.epoch, ctl.selection, Ok(reply));
            ctl.complete(read).await;
        }
        let rows = ctl.view.conversation.transcript.rows.iter();
        assert_eq!(
            rows.map(|row| row.place).collect::<Vec<_>>(),
            [Some(7), Some(9), Some(10)]
        );
    }

    /// History's rows say nothing of them, so the session's own is asked for.
    #[tokio::test]
    async fn a_session_opened_from_history_has_its_agents() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let past = Session {
            id: "past".into(),
            mode: Some("stopped".into()),
            label: "Mine".into(),
            ..Default::default()
        };
        ctl.handle_command(Command::OpenRecent(Box::new(past)))
            .await;
        let row = json!({"sessionId":"past","mode":"stopped","label":"Other",
            "subagents":[{"id":"own","status":"complete"}],
            "workflowAgents":[{"id":"ran","status":"complete","workflowRun":"wf_1"}]});
        let old = Completion::Children(ctl.epoch + 1, "past".into(), Ok(row.clone()));
        ctl.complete(old).await;
        assert!(ctl.sessions["past"].provider_agent("ran").is_none());
        let read = Completion::Children(ctl.epoch, "past".into(), Ok(row));
        ctl.complete(read).await;
        let past = &ctl.sessions["past"];
        assert!(past.provider_agent("ran").is_some() && past.provider_agent("own").is_some());
        assert_eq!((past.subagents.len(), past.label.as_str()), (1, "Mine"));
    }

    /// A message far up is read back to in pages a connection can carry, past
    /// the budget of a chat read at its end. One whose top was dropped starts
    /// over at its end, and a read that keeps failing ends.
    #[tokio::test]
    async fn reads_back_to_a_message_far_up() {
        use crate::conversation::state::ReadBackEnd;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","transport":"stream"}),
        ))
        .await;
        ctl.handle_command(Command::Select("a".into())).await;
        let page = |from: u64, count: u64, before: Option<u64>| {
            let ids: Vec<u64> = (from..from + count).collect();
            let items: Vec<Value> = ids
                .iter()
                .map(|n| json!({"kind":"user_message","text":format!("m{n}")}))
                .collect();
            Ok(
                json!({"seq":4000,"first_seq":1,"window_first_seq":from,"item_ids":ids,
                "items":items,"clipped":[],"before":before}),
            )
        };
        let end = |ctl: &ControllerLoop| ctl.view.conversation.read_back.as_ref().unwrap().end;
        let first = Completion::Conversation(ctl.epoch, ctl.selection, page(3801, 200, None));
        ctl.complete(first).await;
        ctl.in_flight.clear();
        let back = |place| Command::LoadBack {
            session: "a".into(),
            place,
            from_end: 4001 - place as usize,
        };
        ctl.handle_command(back(500)).await;
        let mut before = 3801;
        while end(&ctl).is_none() {
            assert!(!ctl.in_flight.is_empty() && ctl.older_limit <= 400);
            let limit = ctl.older_limit as u64;
            let older = page(before - limit, limit, Some(before));
            let older = Completion::Older(ctl.epoch, ctl.selection, before, older);
            ctl.in_flight.clear();
            ctl.complete(older).await;
            before -= limit;
        }
        assert_eq!(end(&ctl), Some(ReadBackEnd::Reached));
        assert!(ctl.conversation_limit <= crate::conversation::transcript::MAX_ROWS);
        let conversation = &ctl.view.conversation;
        assert!(!conversation.loading_older);
        assert_eq!(conversation.transcript.rows.len() as u64, 4001 - before);
        let ix = conversation.transcript.row_at(500).unwrap();
        assert_eq!(conversation.transcript.rows[ix].text, "m500");

        // A read that reconciles the chat holds less: the rest stays, and can
        // still be paged on from.
        let whole = Completion::Conversation(ctl.epoch, ctl.selection, page(2001, 2100, None));
        ctl.conversation_pending = true;
        ctl.complete(whole).await;
        let transcript = &ctl.view.conversation.transcript;
        assert_eq!(transcript.rows[ix].text, "m500");
        assert_eq!(transcript.rows.back().unwrap().text, "m4100");
        assert_eq!(transcript.page_cursor(), Some(before));

        ctl.in_flight.clear();
        ctl.handle_command(back(3)).await;
        while end(&ctl).is_none() {
            let failed = Completion::Older(ctl.epoch, ctl.selection, before, Err(anyhow!("gone")));
            ctl.complete(failed).await;
        }
        assert_eq!(end(&ctl), Some(ReadBackEnd::Failed));
        assert!(!ctl.view.conversation.loading_older);

        // The top was dropped: there is no page to go on from.
        ctl.view.conversation.transcript.trimmed = true;
        ctl.in_flight.clear();
        ctl.handle_command(back(3)).await;
        assert!(ctl.conversation_pending && end(&ctl).is_none());
        assert_eq!(ctl.conversation_limit, CONVERSATION_PAGE);
        let newest = Completion::Conversation(ctl.epoch, ctl.selection, page(3801, 200, None));
        ctl.complete(newest).await;
        assert!(end(&ctl).is_none() && ctl.older_pending());
    }

    /// Switching fast between held conversations: only the read for the
    /// selection now shown is waited on. Reads for selections already left
    /// land fenced off and change nothing (nor use up the wait), and the
    /// current one still publishes at once.
    #[tokio::test]
    async fn rapid_switching_waits_only_on_the_current_selections_read() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        for id in ["a", "b", "c"] {
            ctl.event(data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":"input","transport":"stream"}),
            ))
            .await;
        }
        let read = |ctl: &ControllerLoop, selection: u64, text: &str| {
            Completion::Conversation(
                ctl.epoch,
                selection,
                Ok(json!({"seq":1,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]})),
            )
        };
        for id in ["a", "b", "c"] {
            ctl.handle_command(Command::Select(id.into())).await;
            let first = read(&ctl, ctl.selection, id);
            ctl.complete(first).await;
            assert!(ctl.take_urgent());
        }
        let mut left = Vec::new();
        for id in ["a", "b", "c"] {
            ctl.handle_command(Command::Select(id.into())).await;
            assert!(ctl.take_urgent(), "{id}'s held rows at once");
            assert!(ctl.switch_read, "its read is waited on");
            left.push(ctl.selection);
        }
        let current = left.pop().unwrap();
        for selection in left {
            let stale = read(&ctl, selection, "stale");
            ctl.complete(stale).await;
            assert!(!ctl.take_urgent(), "a read for a selection left");
            assert!(ctl.switch_read, "still waiting on the current one");
            assert_eq!(ctl.view.conversation.transcript.rows[0].text, "c");
        }
        let fresh = read(&ctl, current, "c, since");
        ctl.complete(fresh).await;
        assert!(ctl.take_urgent(), "the current read, at once");
        assert!(!ctl.switch_read);
        assert_eq!(ctl.view.conversation.transcript.rows[0].text, "c, since");
    }

    /// A switch's read overtaken by a `ready` that says nothing of where
    /// the log stood is read again (resync): the wait carries over to that
    /// second read, which publishes at once when it lands.
    #[tokio::test]
    async fn a_switch_read_followed_by_a_resync_keeps_the_wait() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        for id in ["a", "b"] {
            ctl.event(data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":"input","transport":"stream"}),
            ))
            .await;
        }
        let read = |ctl: &ControllerLoop, seq: u64, text: &str| {
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(
                    json!({"seq":seq,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]}),
                ),
            )
        };
        for id in ["a", "b"] {
            ctl.handle_command(Command::Select(id.into())).await;
            let first = read(&ctl, 1, id);
            ctl.complete(first).await;
            ctl.take_urgent();
        }
        ctl.handle_command(Command::Select("a".into())).await;
        assert!(ctl.take_urgent() && ctl.switch_read);
        ctl.event(data(
            "sessions.conversation.a",
            json!({"session_id":"a","ready":true}),
        ))
        .await;
        assert!(ctl.resync_after_read);
        let overtaken = read(&ctl, 2, "a, overtaken");
        ctl.complete(overtaken).await;
        assert!(ctl.conversation_pending, "read again");
        assert!(ctl.switch_read, "the wait carries over");
        assert!(!ctl.take_urgent());
        let fresh = read(&ctl, 3, "a, since");
        ctl.complete(fresh).await;
        assert!(ctl.take_urgent(), "the read after the resync, at once");
        assert!(!ctl.switch_read);
        assert_eq!(ctl.view.conversation.transcript.rows[0].text, "a, since");
    }

    /// Only a read actually sent is waited on: none goes for no selection,
    /// while disconnected, or for a launch ahead of its receipt, and a
    /// re-read of the conversation shown (a reconnect's re-select) is no
    /// switch.
    #[tokio::test]
    async fn a_switch_waits_only_on_a_read_it_sent() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","transport":"stream"}),
        ))
        .await;
        ctl.select(None).await;
        assert!(!ctl.switch_read, "no selection");

        ctl.handle_command(Command::Select("a".into())).await;
        assert!(ctl.switch_read && ctl.conversation_pending);
        let first = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":1,"first_seq":1,"items":[{"kind":"assistant_text","text":"a"}]})),
        );
        ctl.complete(first).await;
        assert!(!ctl.switch_read);
        ctl.select(Some("a".into())).await;
        assert!(ctl.conversation_pending, "re-read behind the rows shown");
        assert!(!ctl.switch_read, "no switch");

        ctl.handle_command(Command::Create(launch(None))).await;
        assert!(ctl.view.launch.shown.is_some());
        assert!(
            !ctl.conversation_pending && !ctl.switch_read,
            "a launch ahead of its receipt"
        );

        ctl.view.shell.connected = false;
        ctl.select(Some("a".into())).await;
        assert!(!ctl.switch_read, "disconnected");
    }

    /// A ready is judged only against a read made for the selection shown.
    /// Back from a subagent (before its read landed) the parent shows its
    /// held rows, read for an earlier selection; with the read behind them
    /// failed, a ready naming what that earlier read served still reads
    /// again.
    #[tokio::test]
    async fn a_ready_judged_against_a_read_for_another_selection_reads_again() {
        use crate::sessions::state::ChildTarget;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","transport":"stream",
                "subagents":[{"id":"task-1","description":"Audit","status":"running"}]}),
        ))
        .await;
        ctl.handle_command(Command::Select("a".into())).await;
        let first = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":3,"first_seq":1,"idle_epoch":41,
                "items":[{"kind":"assistant_text","text":"Parent reply"}]})),
        );
        ctl.complete(first).await;
        let revision = ctl.view.conversation.transcript.revision;
        // The ready naming that read, now: nothing to read.
        ctl.event(data(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":41}),
        ))
        .await;
        assert!(!ctl.conversation_pending, "the same reading");

        ctl.handle_command(Command::ViewChild(Some(ChildTarget {
            parent: "a".into(),
            agent: "task-1".into(),
        })))
        .await;
        // Back before the child's read lands (that read would have said the
        // transcript shown is no reading of the session's log).
        assert!(ctl.child_pending);
        ctl.handle_command(Command::ViewChild(None)).await;
        assert!(ctl.conversation_pending);
        let failed =
            Completion::Conversation(ctl.epoch, ctl.selection, Err(anyhow!("Read failed")));
        ctl.complete(failed).await;
        assert!(!ctl.conversation_pending);
        assert_eq!(
            ctl.view.conversation.transcript.rows[0].text,
            "Parent reply"
        );
        assert_eq!(
            ctl.view.conversation.transcript.revision, revision,
            "the held rows, as that read left them"
        );
        ctl.event(data(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":41}),
        ))
        .await;
        assert!(ctl.conversation_pending, "read for another selection");
    }

    /// The loop itself publishes an urgent change without its frame tick:
    /// with the tick an hour away, the switch still reaches the window.
    #[tokio::test]
    async fn the_loop_publishes_a_switch_while_the_frame_tick_is_far_off() {
        let mut ctl = controller_loop();
        ctl.frame_interval = Duration::from_secs(3600);
        ctl.event(Event::Connected).await;
        for id in ["a", "b"] {
            ctl.event(data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":"input","transport":"stream"}),
            ))
            .await;
        }
        let (_events_in, events) = async_channel::unbounded();
        let (commands, incoming) = tokio::sync::mpsc::channel(8);
        let (updates, mut views) = tokio::sync::watch::channel(Arc::new(View::default()));
        tokio::spawn(ctl.run(events, incoming, updates));
        let shown = |views: &mut tokio::sync::watch::Receiver<Arc<View>>, id: &'static str| {
            let mut views = views.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    views.wait_for(|v| v.selected_id() == Some(id)),
                )
                .await
                .map(|view| view.is_ok())
                .unwrap_or(false)
            }
        };
        // An interval's first tick is immediate: it publishes what the loop
        // started with, and the next is an hour off.
        commands.send(Command::Select("a".into())).await.unwrap();
        assert!(shown(&mut views, "a").await);
        commands.send(Command::Select("b".into())).await.unwrap();
        assert!(
            shown(&mut views, "b").await,
            "published by the loop, not the tick"
        );
    }

    /// The hub's `ready` can overtake a conversation's first read. No reset
    /// was seen, so that read's snapshot is a true (if possibly short)
    /// reading: its rows go out at once, with no empty settled conversation
    /// first, and the read after the barrier reconciles behind them. Behind
    /// a reset the snapshot may be the old log's: the loader stays until the
    /// read after it.
    #[tokio::test]
    async fn ready_overtaking_the_first_read_shows_its_rows_and_reconciles_behind() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        for id in ["a", "b"] {
            ctl.event(data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":"input","transport":"stream"}),
            ))
            .await;
        }
        ctl.handle_command(Command::Select("a".into())).await;
        assert!(ctl.view.conversation.loading && ctl.conversation_pending);
        assert!(ctl.take_urgent());

        ctl.event(data(
            "sessions.conversation.a",
            json!({"session_id":"a","ready":true}),
        ))
        .await;
        let read = |ctl: &ControllerLoop, seq: u64, texts: &[&str]| {
            // Alternating speakers, so each is a row of its own.
            let items: Vec<Value> = texts
                .iter()
                .enumerate()
                .map(|(n, text)| {
                    let kind = if n % 2 == 0 {
                        "assistant_text"
                    } else {
                        "user_message"
                    };
                    json!({"kind":kind,"text":text})
                })
                .collect();
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(json!({"seq":seq,"first_seq":1,"items":items})),
            )
        };
        let first = read(&ctl, 1, &["Hello"]);
        ctl.complete(first).await;
        assert!(!ctl.view.conversation.loading, "its rows are shown");
        assert_eq!(ctl.view.conversation.transcript.rows.len(), 1);
        assert!(ctl.take_urgent(), "at once");
        assert!(ctl.conversation_pending, "and read again behind them");

        let second = read(&ctl, 2, &["Hello", "More"]);
        ctl.complete(second).await;
        assert_eq!(ctl.view.conversation.transcript.rows.len(), 2);
        assert!(!ctl.conversation_pending);
        assert!(!ctl.take_urgent(), "a reconciling read");

        // Behind a reset the first snapshot is not shown.
        ctl.handle_command(Command::Select("b".into())).await;
        ctl.take_urgent();
        ctl.event(data(
            "sessions.conversation.b",
            json!({"session_id":"b","reset":true,"seq":0,"items":[]}),
        ))
        .await;
        let stale = read(&ctl, 1, &["Old log"]);
        ctl.complete(stale).await;
        assert!(ctl.view.conversation.loading, "still waiting");
        assert!(ctl.view.conversation.transcript.rows.is_empty());
        assert!(ctl.conversation_pending && !ctl.take_urgent());
        let fresh = read(&ctl, 1, &["New log"]);
        ctl.complete(fresh).await;
        assert!(!ctl.view.conversation.loading);
        assert_eq!(ctl.view.conversation.transcript.rows.len(), 1);
        assert!(ctl.take_urgent(), "the rows the loader was waiting on");
    }

    /// The hub's first reading of a session just launched with a message is
    /// usually "at its prompt", before that message has started a turn. It
    /// reads Starting, never Idle, until the hub reports it at work or the
    /// message is echoed; after that, at its prompt is Idle. A launch with
    /// no message waits on nothing.
    #[tokio::test]
    async fn a_launch_waiting_on_its_first_turn_reads_starting_not_idle() {
        use crate::sessions::display_state::DisplayState;
        use crate::sessions::state::PendingMessage;
        let bubble = |number: u64, session: &str| PendingMessage {
            number,
            session: session.into(),
            text: "Fix the flaky test".into(),
            steered: false,
            now: false,
            queued: false,
            accepted: true,
            uuid: None,
            before: None,
            launch: true,
            up: false,
            after_roster: None,
            listed: false,
            resumed: false,
            doubt: None,
            unconfirmed: false,
            taken_at: None,
            shown_at: std::time::Instant::now(),
        };
        let shows = |ctl: &ControllerLoop, id: &str| {
            let roster = ctl.view.sessions.roster.clone();
            let session = roster.iter().find(|s| s.id.as_str() == id).unwrap();
            match session.display_state(Default::default()) {
                DisplayState::Starting => "Starting",
                DisplayState::Input => "Idle",
                DisplayState::Responding => "Working",
                _ => "other",
            }
        };
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.view.sessions.pending_messages.push(bubble(1, "a"));
        let snapshot = |id: &str, mode: &str| {
            data(
                "sessions.snapshot",
                json!({"sessionId":id,"mode":mode,"transport":"stream"}),
            )
        };
        ctl.event(snapshot("a", "input")).await;
        ctl.event(snapshot("idle", "input")).await;
        ctl.publish(&updates);
        assert_eq!(shows(&ctl, "a"), "Starting", "its message has not begun");
        assert_eq!(shows(&ctl, "idle"), "Idle", "nothing was sent to it");

        ctl.event(snapshot("a", "responding")).await;
        ctl.publish(&updates);
        assert_eq!(shows(&ctl, "a"), "Working");
        ctl.event(snapshot("a", "input")).await;
        ctl.publish(&updates);
        assert_eq!(
            shows(&ctl, "a"),
            "Idle",
            "its turn ran, though the echo is not read yet"
        );

        // Echoed before any reading of it at work: the read that echoes it
        // retires its bubble in the very publish that lands it (bubbles are
        // reconciled before the roster is built), with no other snapshot.
        // The echo is the hub handing the turn over, not the turn: the
        // session still reads Starting until it is seen at work.
        ctl.view.sessions.pending_messages.push(bubble(2, "b"));
        ctl.event(snapshot("b", "input")).await;
        ctl.handle_command(Command::Select("b".into())).await;
        ctl.publish(&updates);
        assert_eq!(shows(&ctl, "b"), "Starting");
        ctl.complete(Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":1,"first_seq":1,
                "items":[{"kind":"user_message","text":"Fix the flaky test"}]})),
        ))
        .await;
        let waiting = |ctl: &ControllerLoop| {
            ctl.view
                .sessions
                .pending_messages
                .iter()
                .any(|p| p.number == 2)
        };
        assert!(waiting(&ctl), "not yet reconciled");
        ctl.publish(&updates);
        assert!(!waiting(&ctl), "echoed");
        assert_eq!(shows(&ctl, "b"), "Starting", "no Idle before its turn");
        ctl.event(snapshot("b", "responding")).await;
        ctl.event(snapshot("b", "input")).await;
        ctl.publish(&updates);
        assert_eq!(shows(&ctl, "b"), "Idle", "its turn ran");
    }

    fn first_turn_bubble(number: u64, session: &str) -> crate::sessions::state::PendingMessage {
        crate::sessions::state::PendingMessage {
            number,
            session: session.into(),
            text: "Fix the flaky test".into(),
            steered: false,
            now: false,
            queued: false,
            accepted: true,
            uuid: None,
            before: None,
            launch: true,
            up: false,
            after_roster: None,
            listed: false,
            resumed: false,
            doubt: None,
            unconfirmed: false,
            taken_at: Some(std::time::Instant::now()),
            shown_at: std::time::Instant::now(),
        }
    }

    fn shown_state(ctl: &ControllerLoop, id: &str) -> &'static str {
        use crate::sessions::display_state::DisplayState;
        let roster = ctl.view.sessions.roster.clone();
        let session = roster.iter().find(|s| s.id.as_str() == id).unwrap();
        match session.display_state(Default::default()) {
            DisplayState::Starting => "Starting",
            DisplayState::Input => "Idle",
            DisplayState::Responding => "Working",
            DisplayState::Ended => "Ended",
            _ => "other",
        }
    }

    fn row(id: &str, mode: &str, extra: Value) -> Value {
        let mut row = json!({"sessionId":id,"mode":mode,"transport":"stream"});
        if let (Some(row), Some(extra)) = (row.as_object_mut(), extra.as_object()) {
            row.extend(extra.clone());
        }
        row
    }

    /// The Starting overlay is bounded: past [`FIRST_TURN_WITHIN`] since the
    /// hub took the launch, a session at its prompt reads Idle (a provider
    /// that never reports busy, a turn this client never heard of), and the
    /// once-a-second upkeep republishes the roster when that happens.
    #[tokio::test]
    async fn the_starting_overlay_ends_by_time_and_republishes() {
        use crate::sessions::session_controller::FIRST_TURN_WITHIN;
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.view
            .sessions
            .pending_messages
            .push(first_turn_bubble(1, "a"));
        ctl.event(data("sessions.snapshot", row("a", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting");
        ctl.maintain();
        assert!(!ctl.dirty, "nothing changed yet");

        let long_ago = std::time::Instant::now()
            .checked_sub(FIRST_TURN_WITHIN + Duration::from_secs(1))
            .unwrap();
        ctl.view.sessions.pending_messages[0].taken_at = Some(long_ago);
        ctl.maintain();
        assert!(ctl.dirty, "the overlay ended: republish");
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Idle");
        assert_eq!(
            ctl.view.sessions.pending_messages.len(),
            1,
            "the bubble itself still waits for its echo"
        );
    }

    /// A bubble the hub never took (its receipt never came) holds Starting
    /// only [`FIRST_TURN_WITHIN`] from when it was shown, not for good.
    #[tokio::test]
    async fn the_starting_overlay_of_a_bubble_never_taken_ends_by_time() {
        use crate::sessions::session_controller::FIRST_TURN_WITHIN;
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let mut untaken = first_turn_bubble(1, "a");
        (untaken.accepted, untaken.taken_at) = (false, None);
        ctl.view.sessions.pending_messages.push(untaken);
        ctl.event(data("sessions.snapshot", row("a", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting");
        ctl.maintain();
        assert!(!ctl.dirty, "nothing changed yet");

        let long_ago = std::time::Instant::now()
            .checked_sub(FIRST_TURN_WITHIN + Duration::from_secs(1))
            .unwrap();
        ctl.view.sessions.pending_messages[0].shown_at = long_ago;
        ctl.maintain();
        assert!(ctl.dirty, "the overlay ended: republish");
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Idle");

        // Taken since: the hub's taking starts the bound again.
        ctl.view.sessions.pending_messages[0].taken_at = Some(std::time::Instant::now());
        ctl.maintain();
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting");
    }

    /// A stop ends the overlay: a stopped session reads Ended, never
    /// Starting, and its launch is no longer counted as awaiting a turn.
    #[tokio::test]
    async fn the_starting_overlay_ends_when_the_session_stops() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.view
            .sessions
            .pending_messages
            .push(first_turn_bubble(1, "a"));
        ctl.event(data("sessions.snapshot", row("a", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting");
        ctl.event(data("sessions.snapshot", row("a", "stopped", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Ended");
        assert!(ctl.awaiting_shown.is_empty());
    }

    /// The reading of a launch's session at work can be missed altogether (a
    /// lagging stream, then a roster read after the turn was done). A
    /// roster read that shows it has spent since (tokens, cost, a model
    /// request) says its turn ran: Idle, not Starting. A resumed session's
    /// spend from before the resume is learned, not taken for a turn.
    #[tokio::test]
    async fn a_roster_read_showing_spend_ends_the_starting_overlay() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.view
            .sessions
            .pending_messages
            .push(first_turn_bubble(1, "a"));
        let mut resumed = first_turn_bubble(2, "r");
        resumed.resumed = true;
        ctl.view.sessions.pending_messages.push(resumed);
        let read = |rows: Value| Completion::Fleet(epoch, Ok(rows));
        ctl.fetch_fleet();
        ctl.complete(read(json!([
            row("a", "input", json!({"costUSD":0.0,"tokens":0})),
            row("r", "input", json!({"costUSD":1.5,"tokens":9000})),
        ])))
        .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting", "nothing spent yet");
        assert_eq!(
            shown_state(&ctl, "r"),
            "Starting",
            "what it spent before the resume"
        );

        ctl.fetch_fleet();
        ctl.complete(read(json!([
            row("a", "input", json!({"costUSD":0.02,"tokens":1200})),
            row("r", "input", json!({"costUSD":1.5,"tokens":9000})),
        ])))
        .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Idle", "its turn ran unseen");
        assert_eq!(shown_state(&ctl, "r"), "Starting", "no more spent");

        ctl.fetch_fleet();
        ctl.complete(read(json!([
            row("a", "input", json!({"costUSD":0.02,"tokens":1200})),
            row("r", "input", json!({"costUSD":1.6,"tokens":9800})),
        ])))
        .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "r"), "Idle", "spent since the resume");
        assert_eq!(shown_state(&ctl, "a"), "Idle");
    }

    /// A resumed session's baseline is what it had spent while still
    /// stopped, before the resume: a first row up that already shows the
    /// turn done reads Idle, and one that shows no more spent (or no spend
    /// at all) reads Starting, never Idle, until spend grows past it.
    #[tokio::test]
    async fn a_resumes_baseline_is_its_last_row_while_stopped() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let spent = json!({"costUSD":1.5,"tokens":9000});
        for id in ["late", "quiet"] {
            ctl.event(data("sessions.snapshot", row(id, "stopped", spent.clone())))
                .await;
        }
        for (number, id) in [(1, "late"), (2, "quiet")] {
            let mut resumed = first_turn_bubble(number, id);
            resumed.resumed = true;
            ctl.view.sessions.pending_messages.push(resumed);
        }
        // Its first row up came after its turn was done, the reading of it
        // at work never arrived.
        ctl.event(data(
            "sessions.snapshot",
            row("late", "input", json!({"costUSD":1.6,"tokens":9800})),
        ))
        .await;
        // Up with no spend reported, then with only what it had before.
        ctl.event(data("sessions.snapshot", row("quiet", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "late"), "Idle", "spent since the resume");
        assert_eq!(shown_state(&ctl, "quiet"), "Starting");
        ctl.event(data("sessions.snapshot", row("quiet", "input", spent)))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "quiet"), "Starting", "no Idle flash");
        ctl.event(data(
            "sessions.snapshot",
            row("quiet", "input", json!({"costUSD":1.6,"tokens":9500})),
        ))
        .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "quiet"), "Idle", "its turn ran");
    }

    /// A resume first seen up only once its turn was over, with no usage to
    /// compare, need not wait out [`FIRST_TURN_WITHIN`]: a finished-turn
    /// mark the hub set since it took the launch, or the agent's writing
    /// in the transcript stamped after it, ends the overlay. An older mark
    /// and the history it resumed hold it, so it still never flashes Idle.
    #[tokio::test]
    async fn a_turn_mark_or_the_agents_writing_ends_the_starting_overlay() {
        use crate::conversation::transcript::Row;
        use crate::sessions::session_controller::LaunchTaken;
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let now = chrono::Utc::now().timestamp_millis();
        for (number, id) in [(1, "marked"), (2, "written")] {
            ctl.event(data("sessions.snapshot", row(id, "stopped", json!({}))))
                .await;
            let mut resumed = first_turn_bubble(number, id);
            resumed.resumed = true;
            ctl.view.sessions.pending_messages.push(resumed);
            ctl.launch_taken.insert(
                number,
                LaunchTaken {
                    unseen: Some(now - 60_000),
                    unseen_loaded: true,
                    at_ms: now,
                },
            );
            ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
                .await;
        }
        let seen = |version: i64, at: i64| {
            data(
                events::SESSION_SEEN_CHANGED,
                json!({"version":version,"unseen":{"marked":at}}),
            )
        };
        // The mark it had before the resume, republished: no turn.
        ctl.event(seen(1, now - 60_000)).await;
        ctl.view.sessions.selected = Some("written".into());
        let agent = |text: &str, at: i64| {
            Arc::new(Row {
                role: "Assistant".into(),
                text: text.into(),
                timestamp_ms: Some(at),
                ..Default::default()
            })
        };
        // The history the resume replayed.
        ctl.view
            .conversation
            .transcript
            .rows
            .push_back(agent("earlier", now - 60_000));
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "marked"), "Starting");
        assert_eq!(shown_state(&ctl, "written"), "Starting");

        ctl.event(seen(2, now + 1_500)).await;
        ctl.view
            .conversation
            .transcript
            .rows
            .push_back(agent("done", now + 1_500));
        ctl.publish(&updates);
        assert_eq!(
            shown_state(&ctl, "marked"),
            "Idle",
            "the hub saw a turn end"
        );
        assert_eq!(shown_state(&ctl, "written"), "Idle", "the agent replied");
        assert_eq!(
            ctl.view.sessions.pending_messages.len(),
            2,
            "the bubbles themselves still wait for their echo"
        );
    }

    /// A launch the hub took before its marks were read (just after a
    /// reconnect) recorded no mark for its session, but not "none": a mark
    /// read afterwards that is older than the launch is the turn it
    /// resumed from, and holds it at Starting; one set since ends it. The
    /// launch goes through the receipt, which records what it had then.
    #[tokio::test]
    async fn a_mark_read_after_the_launch_counts_only_when_newer_than_it() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        assert!(ctl.view.sessions.unseen_set().is_none(), "marks not read");
        ctl.event(data("sessions.snapshot", stopped_row("r"))).await;
        ctl.handle_command(Command::Select("r".into())).await;
        ctl.conversation_pending = true;
        let read = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":1,"first_seq":1,"items":[{"kind":"user_message","text":"before"}]})),
        );
        ctl.complete(read).await;
        ctl.handle_command(Command::Create(launch(Some("r")))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("r")),
            None,
            Ok(json!({"sessionId":"r","messageQueued":true})),
        ))
        .await;
        let taken = ctl.launch_taken[&number];
        assert!(!taken.unseen_loaded && taken.unseen.is_none());
        ctl.event(data("sessions.snapshot", row("r", "input", json!({}))))
            .await;
        let seen = |version: i64, at: i64| {
            data(
                events::SESSION_SEEN_CHANGED,
                json!({"version":version,"unseen":{"r":at}}),
            )
        };
        // The marks are read now: the one the resumed turn left.
        ctl.event(seen(1, taken.at_ms - 60_000)).await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "r"), "Starting", "an older mark");
        ctl.event(seen(2, taken.at_ms + 1_500)).await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "r"), "Idle", "a turn ended since");
    }

    /// A linked machine's transcript is stamped by that machine's clock: its
    /// agent's rows say nothing of when, against this one's, it wrote them.
    #[tokio::test]
    async fn a_linked_machines_writing_is_no_turn_by_this_clock() {
        use crate::conversation::transcript::Row;
        use crate::sessions::session_controller::LaunchTaken;
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let id = crate::topology::federation::qualify("peer", "x");
        let now = chrono::Utc::now().timestamp_millis();
        let mut resumed = first_turn_bubble(1, id.as_str());
        resumed.resumed = true;
        ctl.view.sessions.pending_messages.push(resumed);
        ctl.launch_taken.insert(
            1,
            LaunchTaken {
                unseen: None,
                unseen_loaded: true,
                at_ms: now,
            },
        );
        ctl.upsert(&row(id.as_str(), "input", json!({})));
        ctl.view.sessions.selected = Some(id.clone());
        // Its clock runs ahead of this one's: the history it resumed reads
        // as written after the launch.
        ctl.view
            .conversation
            .transcript
            .rows
            .push_back(Arc::new(Row {
                role: "Assistant".into(),
                text: "earlier".into(),
                timestamp_ms: Some(now + 30_000),
                ..Default::default()
            }));
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, id.as_str()), "Starting");
    }

    /// A bubble the hub has not taken yet (the launch is still out) holds
    /// its session at Starting too; one the roster no longer confirms holds
    /// nothing.
    #[tokio::test]
    async fn unaccepted_bubbles_hold_starting_and_unconfirmed_ones_do_not() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let mut unaccepted = first_turn_bubble(1, "a");
        (unaccepted.accepted, unaccepted.taken_at) = (false, None);
        ctl.view.sessions.pending_messages.push(unaccepted);
        ctl.view
            .sessions
            .pending_messages
            .push(first_turn_bubble(2, "b"));
        for id in ["a", "b"] {
            ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
                .await;
        }
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "b"), "Starting");
        // As two roster reads that doubted it would leave it (a snapshot of
        // it running clears the doubt again).
        ctl.view.sessions.pending_messages[1].unconfirmed = true;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting");
        assert_eq!(shown_state(&ctl, "b"), "Idle");
    }

    /// The hub may name a launch's session itself: until the receipt the
    /// bubble names the proposed id, so a reading of the real session at
    /// work that comes first names no bubble. The receipt carries it over:
    /// that session at its prompt afterwards has turned, and reads Idle.
    #[tokio::test]
    async fn a_first_turn_reported_before_a_renaming_receipt_still_counts() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        assert!(ctl.view.launch.shown.is_some(), "shown early");
        ctl.event(data(
            "sessions.snapshot",
            row("real", "responding", json!({})),
        ))
        .await;
        ctl.event(data("sessions.snapshot", row("real", "input", json!({}))))
            .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":"real","messageQueued":true})),
        ))
        .await;
        let bubble = ctl
            .view
            .sessions
            .pending_messages
            .iter()
            .find(|p| p.launch)
            .expect("its bubble");
        assert_eq!(bubble.session.as_str(), "real");
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "real"), "Idle", "its turn already ran");

        // Still at work when the receipt lands: turned as well.
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        ctl.event(data(
            "sessions.snapshot",
            row("busy", "responding", json!({})),
        ))
        .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":"busy","messageQueued":true})),
        ))
        .await;
        ctl.event(data("sessions.snapshot", row("busy", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "busy"), "Idle");

        // A launch the hub reported nothing of at work still waits.
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":"quiet","messageQueued":true})),
        ))
        .await;
        ctl.event(data("sessions.snapshot", row("quiet", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "quiet"), "Starting");
    }

    /// The hub writes a launch's message into the transcript as it hands
    /// the turn to the agent, so the echo can reach this loop before the
    /// reading of the session at work does (events and replies arrive on
    /// separate queues): seen in the app as a new thread's row painted Idle,
    /// under Inactive, for 40-100 ms between Starting and Working. The echo
    /// retires the bubble, never the Starting it held: the session reads
    /// Starting until its first turn is seen, then Working, then Idle once
    /// that turn is over. The same for a resume.
    #[tokio::test]
    async fn a_launch_echoed_before_its_first_turn_still_reads_starting() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let echo = |ctl: &mut ControllerLoop| {
            ctl.conversation_pending = true;
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(
                    json!({"seq":1,"first_seq":1,"items":[{"kind":"user_message","text":"carry on"}]}),
                ),
            )
        };
        // A new thread: the hub's first reading (at its prompt), the
        // receipt, then the echo, all before the reading at work.
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let id = ctl.view.launch.shown.clone().expect("shown early");
        let id = id.as_str();
        ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
            .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id,"messageQueued":true})),
        ))
        .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, id), "Starting");
        let echoed = echo(&mut ctl);
        ctl.complete(echoed).await;
        ctl.publish(&updates);
        assert!(
            ctl.view.sessions.pending_messages.is_empty(),
            "the echo retired the bubble"
        );
        assert_eq!(shown_state(&ctl, id), "Starting", "no Idle flash");
        ctl.event(data("sessions.snapshot", row(id, "responding", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, id), "Working");
        ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, id), "Idle", "its turn is over");
        assert!(ctl.echoed_launches.is_empty(), "nothing left waiting");

        // A resume of the conversation on screen.
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":0,"first_seq":0,"items":[]})),
        );
        ctl.complete(empty).await;
        ctl.handle_command(Command::Create(launch(Some("a")))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("a")),
            None,
            Ok(json!({"sessionId":"a","messageQueued":true})),
        ))
        .await;
        ctl.event(data("sessions.snapshot", row("a", "input", json!({}))))
            .await;
        let echoed = echo(&mut ctl);
        ctl.complete(echoed).await;
        ctl.publish(&updates);
        assert!(ctl.view.sessions.pending_messages.is_empty());
        assert_eq!(shown_state(&ctl, "a"), "Starting", "no Idle flash");
        ctl.event(data("sessions.snapshot", row("a", "responding", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Working");
    }

    /// The engine's `never_written` and `deleted` on a whole read are kept with
    /// the transcript it read, and a read without them clears them.
    #[tokio::test]
    async fn a_whole_read_carries_why_the_engine_says_it_is_empty() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        for (reply, said) in [
            (
                json!({"seq":0,"first_seq":0,"items":[],"never_written":true}),
                [true, false],
            ),
            (
                json!({"seq":0,"first_seq":0,"items":[],"deleted":true}),
                [false, true],
            ),
            (json!({"seq":0,"first_seq":0,"items":[]}), [false; 2]),
        ] {
            ctl.conversation_pending = true;
            let read = Completion::Conversation(ctl.epoch, ctl.selection, Ok(reply));
            ctl.complete(read).await;
            let transcript = &ctl.view.conversation.transcript;
            assert_eq!([transcript.never_written, transcript.deleted], said);
        }
    }

    /// A new Claude thread on Provider default shows the model the catalog
    /// says that resolves to (the hub's claude.defaultModel), not the bare
    /// provider, from its first frame; another provider's, whose CLI picks
    /// its own default, names none until the hub does. A launch's receipt
    /// says "Session created", a resume's says nothing.
    #[tokio::test]
    async fn a_launchs_row_shows_its_model_and_only_a_new_session_is_created() {
        use crate::launch::{Catalog, CatalogKey, ModelChoice};
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let catalog = |provider: &str, id: &str| Catalog {
            key: CatalogKey {
                provider: provider.into(),
                cwd: "/work/project".into(),
                agent: String::new(),
            },
            models: vec![ModelChoice {
                id: id.into(),
                label: id.into(),
                is_default: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            ctl.view.launch.catalog = catalog("claude", "opus");
            let claude = NewSession {
                provider: "claude".into(),
                ..launch(None)
            };
            ctl.handle_command(Command::Create(claude)).await;
            let id = ctl.view.launch.shown.clone().expect("shown early");
            assert_eq!(ctl.sessions[&id].model, "opus");
        }
        ctl.view.launch.catalog = catalog("codex", "gpt-5.5");
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let id = ctl.view.launch.shown.clone().expect("shown early");
        assert_eq!(ctl.sessions[&id].model, "", "codex picks its own");
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id.as_str(),"messageQueued":true})),
        ))
        .await;
        assert_eq!(ctl.view.shell.notice, "Session created");

        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.view.shell.notice = "message delivery rejected: session has ended".into();
        ctl.handle_command(Command::Create(launch(Some("a")))).await;
        assert!(ctl.view.shell.notice.is_empty(), "the resume answers it");
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("a")),
            None,
            Ok(json!({"sessionId":"a","messageQueued":true})),
        ))
        .await;
        assert_eq!(ctl.view.shell.notice, "", "no toast for a resume");
    }

    /// An echoed launch whose session stops holds nothing: it reads Ended.
    #[tokio::test]
    async fn an_echoed_launch_whose_session_stops_waits_on_nothing() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let id = ctl.view.launch.shown.clone().expect("shown early");
        let id = id.as_str();
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id,"messageQueued":true})),
        ))
        .await;
        ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
            .await;
        ctl.conversation_pending = true;
        let echoed = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":1,"first_seq":1,"items":[{"kind":"user_message","text":"carry on"}]})),
        );
        ctl.complete(echoed).await;
        ctl.publish(&updates);
        assert_eq!(ctl.echoed_launches.len(), 1);
        ctl.event(data("sessions.snapshot", row(id, "stopped", json!({}))))
            .await;
        ctl.publish(&updates);
        assert!(ctl.echoed_launches.is_empty());
        assert_eq!(shown_state(&ctl, id), "Ended");
    }

    /// A provider that fails before any turn writes its error under the
    /// echo (no timestamp) and may never report a turn: the echoed launch
    /// stops holding Starting at that error, not a minute later. An error
    /// from before the echo (an earlier life's) says nothing of this one.
    #[tokio::test]
    async fn an_error_under_the_echo_ends_the_starting_overlay() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let id = ctl.view.launch.shown.clone().expect("shown early");
        let id = id.as_str();
        ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
            .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id,"messageQueued":true})),
        ))
        .await;
        let read = |ctl: &mut ControllerLoop, items: Value| {
            ctl.conversation_pending = true;
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(json!({"seq":items.as_array().unwrap().len(),"first_seq":1,"items":items})),
            )
        };
        let earlier = read(
            &mut ctl,
            json!([
                {"kind":"assistant_text","text":"⚠️ Error: from before\n"},
                {"kind":"user_message","text":"carry on"}
            ]),
        );
        ctl.complete(earlier).await;
        ctl.publish(&updates);
        assert_eq!(ctl.echoed_launches.len(), 1);
        assert_eq!(shown_state(&ctl, id), "Starting", "nothing since the echo");
        let failed = read(
            &mut ctl,
            json!([
                {"kind":"assistant_text","text":"⚠️ Error: from before\n"},
                {"kind":"user_message","text":"carry on"},
                {"kind":"assistant_text","text":"⚠️ Error: API Error: 401 invalid key\n"}
            ]),
        );
        ctl.complete(failed).await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, id), "Idle", "its error ended the wait");
    }

    /// A driver notice under the echo is not a failure: the engine writes
    /// one for a hook that failed (and goes on), so the launch keeps
    /// holding Starting rather than flashing Idle before its turn.
    #[tokio::test]
    async fn a_notice_under_the_echo_keeps_the_starting_overlay() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let id = ctl.view.launch.shown.clone().expect("shown early");
        let id = id.as_str();
        ctl.event(data("sessions.snapshot", row(id, "input", json!({}))))
            .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id,"messageQueued":true})),
        ))
        .await;
        ctl.conversation_pending = true;
        let noticed = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":2,"first_seq":1,"items":[
                {"kind":"user_message","text":"carry on"},
                {"kind":"assistant_text","notice":true,"text":"Hook SessionStart failed with exit code 1"}
            ]})),
        );
        ctl.complete(noticed).await;
        ctl.publish(&updates);
        assert_eq!(ctl.echoed_launches.len(), 1, "still waiting on its turn");
        assert_eq!(shown_state(&ctl, id), "Starting", "a notice is no failure");
    }

    /// The echo of a resume's message can land while the hub's roster still
    /// says the session is stopped (it refreshes the row behind its
    /// answer), and a new thread's before any row of it: the echoed launch
    /// keeps the bubble's attribution and its rule, so it still holds
    /// Starting once the row comes up, never an Idle flash; a missing row
    /// is held only by the time bound.
    #[tokio::test]
    async fn an_echo_landing_before_the_row_comes_up_still_holds_starting() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":0,"first_seq":0,"items":[]})),
        );
        ctl.complete(empty).await;
        ctl.handle_command(Command::Create(launch(Some("a")))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("a")),
            None,
            Ok(json!({"sessionId":"a","messageQueued":true})),
        ))
        .await;
        // The roster still reads it stopped when the echo lands.
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.conversation_pending = true;
        let echoed = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":1,"first_seq":1,"items":[{"kind":"user_message","text":"carry on"}]})),
        );
        ctl.complete(echoed).await;
        ctl.publish(&updates);
        assert!(ctl.view.sessions.pending_messages.is_empty(), "echoed");
        assert_eq!(ctl.echoed_launches.len(), 1, "still waiting on its turn");
        // And says so again after the echo: the row from before the resume.
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.publish(&updates);
        assert_eq!(ctl.echoed_launches.len(), 1, "not this launch's stop");
        ctl.event(data("sessions.snapshot", row("a", "input", json!({}))))
            .await;
        ctl.publish(&updates);
        assert_eq!(shown_state(&ctl, "a"), "Starting", "no Idle flash");

        // Up, then stopped: that stop is this launch's, and ends the hold.
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.publish(&updates);
        assert!(ctl.echoed_launches.is_empty());
        assert_eq!(shown_state(&ctl, "a"), "Ended");

        // A row missing altogether holds it, for no longer than the bound.
        let mut waiting = first_turn_bubble(9, "nowhere");
        waiting.after_roster = Some(ctl.fleet_reads);
        ctl.echoed_launches.push(waiting);
        ctl.reconcile_messages();
        assert_eq!(ctl.echoed_launches.len(), 1, "no row says nothing yet");
        ctl.echoed_launches[0].taken_at = std::time::Instant::now()
            .checked_sub(crate::sessions::session_controller::FIRST_TURN_WITHIN)
            .map(Some)
            .unwrap();
        ctl.reconcile_messages();
        assert!(ctl.echoed_launches.is_empty(), "bounded by time");
    }

    /// A launch's bubble is retired by the echo of its own message, whatever
    /// the hub made of the text, and never by the echo of a message sent
    /// after it. Once that later echo is here the launch's message was not
    /// recorded, and its bubble goes too; so it does when the session stops.
    #[tokio::test]
    async fn a_launch_bubble_takes_only_its_own_echo_and_does_not_outstay_the_session() {
        use crate::sessions::state::PendingMessage;
        let pending = |number: u64, text: &str, launch: bool| PendingMessage {
            number,
            session: "a".into(),
            text: text.into(),
            steered: false,
            now: false,
            queued: false,
            accepted: true,
            uuid: None,
            before: None,
            launch,
            up: false,
            after_roster: None,
            listed: false,
            resumed: false,
            doubt: None,
            unconfirmed: false,
            taken_at: None,
            shown_at: std::time::Instant::now(),
        };
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","transport":"stream"}),
        ))
        .await;
        ctl.handle_command(Command::Select("a".into())).await;
        let read = |ctl: &mut ControllerLoop, texts: &[&str]| {
            let items: Vec<Value> = texts
                .iter()
                .map(|text| json!({"kind":"user_message","text":text}))
                .collect();
            ctl.conversation_pending = true;
            Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(json!({"seq":texts.len(),"first_seq":1,"items":items})),
            )
        };
        let texts = |ctl: &ControllerLoop| {
            ctl.view
                .sessions
                .pending_messages
                .iter()
                .map(|p| p.text.clone())
                .collect::<Vec<_>>()
        };
        let empty = read(&mut ctl, &[]);
        ctl.complete(empty).await;

        // The launch's message was never recorded; the next send's echo is
        // that send's, and shows the launch's is not coming.
        ctl.view.sessions.pending_messages =
            vec![pending(1, "hello", true), pending(2, "second", false)];
        ctl.reconcile_messages();
        assert_eq!(texts(&ctl), ["hello", "second"], "nothing echoed yet");
        let only_second = read(&mut ctl, &["second"]);
        ctl.complete(only_second).await;
        ctl.reconcile_messages();
        assert!(texts(&ctl).is_empty(), "{:?}", texts(&ctl));

        // Rewritten by the hub, it is still the launch's echo, and the send
        // after it keeps its own.
        let after_last = |ctl: &ControllerLoop| {
            let rows = &ctl.view.conversation.transcript.rows;
            crate::conversation::reading::Anchor::at(rows, rows.len() - 1)
        };
        let mut launch = pending(3, "hello", true);
        launch.before = after_last(&ctl);
        ctl.view.sessions.pending_messages = vec![launch, pending(4, "third", false)];
        let rewritten = read(&mut ctl, &["second", "hello\n\n(preamble)"]);
        ctl.complete(rewritten).await;
        ctl.reconcile_messages();
        assert_eq!(texts(&ctl), ["third"]);

        // No echo and no later send: the bubble lasts as long as the agent.
        let mut launch = pending(5, "again", true);
        launch.before = after_last(&ctl);
        ctl.view.sessions.pending_messages = vec![launch];
        ctl.reconcile_messages();
        assert_eq!(texts(&ctl), ["again"]);
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"stopped"}),
        ))
        .await;
        ctl.reconcile_messages();
        assert!(texts(&ctl).is_empty(), "the session stopped");
    }

    /// The shown session stopping reads its conversation again: the empty
    /// read taken while it ran could not say it never wrote a transcript,
    /// and only a read of the stopped session can.
    #[tokio::test]
    async fn the_shown_session_stopping_reads_its_conversation_again() {
        let mut ctl = controller_loop();
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", row("a", "idle", json!({}))))
            .await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = |ctl: &ControllerLoop, reply: Value| {
            Completion::Conversation(ctl.epoch, ctl.selection, Ok(reply))
        };
        ctl.complete(empty(&ctl, json!({"seq":0,"first_seq":0,"items":[]})))
            .await;
        ctl.publish(&updates);
        assert!(!ctl.conversation_pending);
        ctl.publish(&updates);
        assert!(!ctl.conversation_pending, "nothing changed");

        ctl.event(data("sessions.snapshot", row("a", "stopped", json!({}))))
            .await;
        ctl.publish(&updates);
        assert!(ctl.conversation_pending, "read again once stopped");
        ctl.complete(empty(
            &ctl,
            json!({"seq":0,"first_seq":0,"items":[],"never_written":true}),
        ))
        .await;
        assert!(ctl.view.conversation.transcript.never_written);
        ctl.publish(&updates);
        assert!(!ctl.conversation_pending, "once");
    }

    fn stopped_row(id: &str) -> Value {
        json!({"sessionId":id,"mode":"stopped","transport":"stream","cwd":"/work/project","provider":"codex"})
    }

    fn launch(resume: Option<&str>) -> NewSession {
        NewSession {
            provider: "codex".into(),
            cwd: "/work/project".into(),
            message: "carry on".into(),
            resume_session_id: resume.map(str::to_owned),
            ..Default::default()
        }
    }

    /// A resume's bubble outlasts every reading of its session from before
    /// the resume: a roster read already on its way when the hub took it,
    /// which still says stopped. That read is followed by another, and only
    /// what the hub says from then on (or a stop after the session was seen
    /// running) retires the bubble.
    #[tokio::test]
    async fn a_resumes_bubble_outlasts_a_roster_read_from_before_it() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":0,"first_seq":0,"items":[]})),
        );
        ctl.complete(empty).await;
        assert!(ctl.fleet_pending, "a roster read is on its way");

        ctl.handle_command(Command::Create(launch(Some("a")))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("a")),
            None,
            Ok(json!({"sessionId":"a","messageQueued":true})),
        ))
        .await;
        ctl.reconcile_messages();
        let bubbles = |ctl: &ControllerLoop| ctl.view.sessions.pending_messages.len();
        assert_eq!(bubbles(&ctl), 1);
        assert!(ctl.view.sessions.pending_messages[0].accepted);
        assert!(ctl.fleet_again, "the roster is read again after that one");

        // The read asked before the resume: the session as it was.
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(epoch, Ok(json!([stopped_row("a")]))))
            .await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1, "an old reading retires nothing");
        assert!(ctl.fleet_pending && !ctl.fleet_again, "read again");

        // The read begun after it: the session is up.
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"working","transport":"stream"}])),
        ))
        .await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1);
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 0, "it ran, then stopped: no echo is coming");
    }

    /// A refused resume asks for the roster as it is after the refusal even
    /// when a read is already on its way: that one may still say Starting.
    #[tokio::test]
    async fn a_refused_resume_reads_the_roster_again_after_a_read_in_flight() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":0,"first_seq":0,"items":[]})),
        );
        ctl.complete(empty).await;
        ctl.handle_command(Command::Create(launch(Some("a")))).await;
        let number = ctl.action_number;
        ctl.complete(Completion::Spawn(
            number,
            launch(Some("a")),
            None,
            Err(anyhow!("codex is not installed")),
        ))
        .await;
        assert!(
            ctl.sessions[&SessionId::from("a")].stopped(),
            "paused again"
        );
        // The read asked while the hub still listed it Starting.
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"unknown","starting":true,"transport":"stream"}])),
        ))
        .await;
        assert!(ctl.fleet_pending, "and the roster is read again at once");
        ctl.complete(Completion::Fleet(epoch, Ok(json!([stopped_row("a")]))))
            .await;
        assert!(ctl.sessions[&SessionId::from("a")].stopped());
        assert!(!ctl.fleet_pending);
    }

    /// A launch's bubble whose session has left the roster (forgotten or
    /// archived, never read as stopped) is let go, once a roster read begun
    /// after the launch says so, even while its thread stays open (its row
    /// is kept on screen, so only the roster's own reply can say it left).
    /// A read that never listed it yet may only predate it.
    #[tokio::test]
    async fn a_launch_bubble_goes_when_its_session_leaves_the_roster() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(epoch, Ok(json!([])))).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true})),
        ))
        .await;
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
        let bubbles = |ctl: &ControllerLoop| ctl.view.sessions.pending_messages.len();
        assert_eq!(bubbles(&ctl), 1);
        assert!(ctl.fleet_pending, "the roster is read after the receipt");

        // Begun after the receipt, but the hub has not listed it yet.
        ctl.complete(Completion::Fleet(epoch, Ok(json!([])))).await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1, "not listed yet is not gone");

        let running =
            json!([{"sessionId":proposed.as_str(),"mode":"working","transport":"stream"}]);
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(running))).await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1, "listed and running");

        // A reply cut at the most rows held (peers' relayed rows filling
        // it) leaves it out without saying it left.
        let mut cut: Vec<Value> = (0..MAX_SESSIONS)
            .map(|n| json!({"sessionId":format!("p{n}"),"hub":"peer","mode":"input"}))
            .collect();
        cut.push(json!({"sessionId":proposed.as_str(),"mode":"working","transport":"stream"}));
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(Value::Array(cut))))
            .await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1, "a cut reply says nothing left");
        assert!(!ctl.view.sessions.pending_messages[0].unconfirmed);
        // Left out of a later cut reply too: still nothing said.
        let cut: Vec<Value> = (0..=MAX_SESSIONS)
            .map(|n| json!({"sessionId":format!("p{n}"),"hub":"peer","mode":"input"}))
            .collect();
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(Value::Array(cut))))
            .await;
        ctl.reconcile_messages();
        assert_eq!(bubbles(&ctl), 1);
        // However long ago: a cut reply is no evidence it stopped or left.
        ctl.view.sessions.pending_messages[0].taken_at =
            Some(std::time::Instant::now() - crate::sessions::state::UNCONFIRMED_AFTER);
        let cut: Vec<Value> = (0..=MAX_SESSIONS)
            .map(|n| json!({"sessionId":format!("p{n}"),"hub":"peer","mode":"input"}))
            .collect();
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(Value::Array(cut))))
            .await;
        assert!(!ctl.view.sessions.pending_messages[0].unconfirmed);

        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(json!([])))).await;
        ctl.reconcile_messages();
        assert!(
            ctl.sessions.contains_key(&proposed),
            "its thread stays open"
        );
        assert_eq!(bubbles(&ctl), 0, "it left the roster");
    }

    /// The hub answers a resume before its roster leaves "stopped": a
    /// roster read begun after the receipt can still say so, and a snapshot
    /// sent before the receipt can still be read after it (events and
    /// replies reach the loop on separate queues). Neither retires the
    /// bubble: a stop counts once the resumed agent was seen running. One
    /// never seen running, that later reads stay stopped, says it is not
    /// confirmed, keeps its text for its echo, and stops counting toward
    /// the cap.
    #[tokio::test]
    async fn a_resumes_bubble_outlasts_a_roster_still_saying_stopped() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(epoch, Ok(json!([stopped_row("a")]))))
            .await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.conversation_pending = true;
        let empty = Completion::Conversation(
            ctl.epoch,
            ctl.selection,
            Ok(json!({"seq":0,"first_seq":0,"items":[]})),
        );
        ctl.complete(empty).await;
        let bubbles = |ctl: &ControllerLoop| ctl.view.sessions.pending_messages.len();
        for ran in [true, false] {
            assert!(!ctl.fleet_pending);
            ctl.handle_command(Command::Create(launch(Some("a")))).await;
            assert_eq!(bubbles(&ctl), 1, "shown before the hub answers");
            assert_eq!(ctl.view.launch.resuming, Some("a".into()));
            let number = ctl.action_number;
            ctl.complete(Completion::Spawn(
                number,
                launch(Some("a")),
                None,
                Ok(json!({"sessionId":"a","messageQueued":true})),
            ))
            .await;
            assert!(ctl.fleet_pending, "read after the receipt");
            assert!(ctl.view.launch.resuming.is_none());
            ctl.complete(Completion::Fleet(epoch, Ok(json!([stopped_row("a")]))))
                .await;
            ctl.reconcile_messages();
            assert_eq!(bubbles(&ctl), 1, "the roster had not caught up");
            // A snapshot the hub sent before it took the resume.
            ctl.event(data("sessions.snapshot", stopped_row("a"))).await;
            ctl.reconcile_messages();
            assert_eq!(bubbles(&ctl), 1, "an old stop retires nothing");
            if ran {
                ctl.event(data(
                    "sessions.snapshot",
                    json!({"sessionId":"a","mode":"working","transport":"stream"}),
                ))
                .await;
                ctl.reconcile_messages();
                assert_eq!(bubbles(&ctl), 1, "running");
                ctl.fetch_fleet();
                ctl.complete(Completion::Fleet(epoch, Ok(json!([stopped_row("a")]))))
                    .await;
                ctl.reconcile_messages();
                assert_eq!(bubbles(&ctl), 0, "it ran, then stopped");
            } else {
                // Never seen running; a later read soon after (a refresh,
                // a reconnect) still says stopped: the hub may not have
                // re-read the row yet, so nothing is doubted aloud.
                let stopped_read = |ctl: &mut ControllerLoop| {
                    ctl.fetch_fleet();
                    Completion::Fleet(epoch, Ok(json!([stopped_row("a")])))
                };
                let read = stopped_read(&mut ctl);
                ctl.complete(read).await;
                ctl.reconcile_messages();
                assert_eq!(bubbles(&ctl), 1);
                assert!(!ctl.view.sessions.pending_messages[0].unconfirmed);
                // A minute on, it still reads stopped.
                ctl.view.sessions.pending_messages[0].taken_at =
                    Some(std::time::Instant::now() - crate::sessions::state::UNCONFIRMED_AFTER);
                let read = stopped_read(&mut ctl);
                ctl.complete(read).await;
                ctl.reconcile_messages();
                assert_eq!(bubbles(&ctl), 1, "kept for its echo");
                assert!(ctl.view.sessions.pending_messages[0].unconfirmed);
                assert_eq!(ctl.view.sessions.waiting_messages(), 0);
                // A snapshot that it is starting after all takes it back.
                ctl.event(data(
                    "sessions.snapshot",
                    json!({"sessionId":"a","mode":"unknown","starting":true,"transport":"stream"}),
                ))
                .await;
                assert!(!ctl.view.sessions.pending_messages[0].unconfirmed);
                let read = stopped_read(&mut ctl);
                ctl.complete(read).await;
                let read = stopped_read(&mut ctl);
                ctl.complete(read).await;
                assert!(ctl.view.sessions.pending_messages[0].unconfirmed);
                // Its echo still retires it.
                ctl.conversation_pending = true;
                let echoed = Completion::Conversation(
                    ctl.epoch,
                    ctl.selection,
                    Ok(
                        json!({"seq":1,"first_seq":1,"items":[{"kind":"user_message","text":"carry on"}]}),
                    ),
                );
                ctl.complete(echoed).await;
                ctl.reconcile_messages();
                assert_eq!(bubbles(&ctl), 0, "echoed");
            }
            // The resume's re-read of the conversation lands.
            ctl.conversation_pending = true;
            let empty = Completion::Conversation(
                ctl.epoch,
                ctl.selection,
                Ok(json!({"seq":0,"first_seq":0,"items":[]})),
            );
            ctl.complete(empty).await;
        }
    }

    /// Nothing about a launch shown ahead of its receipt reaches the hub:
    /// a read is not made, a change the user asked for settles as refused,
    /// a write that names other sessions too goes ahead for those alone,
    /// and a control on the row answers with a receipt.
    #[tokio::test]
    async fn nothing_is_asked_of_a_launch_the_hub_may_not_know_yet() {
        use crate::requests::SessionsRequest as R;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"input","transport":"stream"}])),
        ))
        .await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        let id = proposed.to_string();

        // A read: not made, and settled as still starting.
        ctl.request(R::Checkpoints {
            session: id.clone(),
        });
        let checkpoints = ctl.view.status("checkpoints").expect("settled");
        assert!(!checkpoints.loading);
        assert_eq!(checkpoints.error, Some(STILL_STARTING_READ));

        // A change the user asked for: settled as refused.
        ctl.request(R::SetArchive {
            session: id.clone(),
            archived: true,
        });
        let archive = ctl.view.status("archive-set").expect("settled");
        assert!(!archive.loading);
        assert_eq!(archive.error, Some(STILL_STARTING));
        ctl.request(R::EndSession {
            session: id.clone(),
            processes: true,
        });
        let ended = ctl.view.sessions.end_receipts.back().expect("a receipt");
        assert_eq!(
            (&ended.session, ended.error.as_deref()),
            (&id, Some(STILL_STARTING))
        );

        // A write naming others too: sent for the others.
        ctl.request(R::DoneMany {
            sessions: vec![id.clone(), "a".into()],
        });
        let tidy = ctl.view.status("session-tidy").expect("sent");
        assert!(tidy.loading);
        let sent = ctl
            .view
            .slot("session-tidy")
            .and_then(|slot| slot.request());
        assert!(
            matches!(&sent, Some(ContextRequest::Sessions(R::DoneMany { sessions })) if sessions == &["a"]),
            "{sent:?}"
        );

        // A control on the row itself.
        ctl.act(proposed.clone(), Action::Rename("Mine".into()));
        let receipt = ctl.view.sessions.receipt.as_ref().expect("answered");
        assert_eq!(receipt.error.as_deref(), Some(STILL_STARTING));
        assert!(!ctl.view.shell.busy, "nothing was sent");

        // Nor a terminal: no shell under an id the hub may replace.
        ctl.handle_command(Command::Terminal(
            crate::sessions::terminal::Command::Open {
                agent: id.clone(),
                cwd: "/work/project".into(),
                cols: 80,
                rows: 24,
            },
        ))
        .await;
        assert!(!ctl.shells.contains_key(&id));
    }

    /// A refused rename leaves no app-wide notice (it would outlive the
    /// session it is about): its receipt carries one honest message for the
    /// window that renamed.
    #[tokio::test]
    async fn a_refused_rename_says_so_on_its_receipt_only() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.action_settled(
            7,
            "a".into(),
            Action::Rename("Mine".into()),
            Err(anyhow::anyhow!("unknown session")),
        );
        assert_eq!(ctl.view.shell.notice, "");
        let receipt = ctl.view.sessions.receipt.as_ref().expect("answered");
        assert_eq!(
            receipt.error.as_deref(),
            Some("Name saved on this device only; the hub could not rename it: unknown session")
        );
    }

    /// The hub resumed the session with the message: its bubble is a
    /// launch's from here on. One that went to another session is echoed
    /// there, so its bubble goes, and the receipt says where.
    #[tokio::test]
    async fn a_send_the_hub_resumed_or_routed_is_told_from_a_plain_one() {
        for (reply, bubble, delivered) in [
            (json!({"ok":true}), Some(false), Default::default()),
            (
                json!({"ok":true,"resumed":true}),
                Some(true),
                crate::sessions::state::Delivered {
                    resumed: true,
                    went_to: None,
                },
            ),
            (
                json!({"ok":true,"resumed":true,"sessionId":"b","redirected":true}),
                None,
                crate::sessions::state::Delivered {
                    resumed: true,
                    went_to: Some("b".into()),
                },
            ),
        ] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            let mut sent = first_turn_bubble(7, "a");
            sent.launch = false;
            sent.accepted = false;
            let text = sent.text.clone();
            ctl.view.sessions.pending_messages.push(sent);
            ctl.action_settled(7, "a".into(), Action::Send(text), Ok(reply));
            let shown = ctl.view.sessions.pending_messages.first();
            assert_eq!(shown.map(|p| p.launch && p.resumed), bubble);
            assert!(shown.is_none_or(|p| p.accepted));
            let receipt = ctl.view.sessions.receipt.as_ref().expect("answered");
            assert_eq!(receipt.delivered, delivered);
        }
    }

    /// A refusal names the session the hub routed the message to, on the
    /// receipt, when that is not the one written to; a linked machine's
    /// under its own key here. A hub that names none leaves it out.
    #[tokio::test]
    async fn a_refusal_says_which_session_the_message_was_routed_to() {
        for (written_to, session, routed) in [
            ("a", Some("b"), Some("b")),
            ("a", Some("a"), None),
            ("a", None, None),
            ("hub:box/a", Some("b"), Some("hub:box/b")),
            ("hub:box/a", Some("a"), None),
        ] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            let refused = anyhow::Error::new(crate::kernel::Refusal {
                code: crate::kernel::refusal::ENDED.into(),
                message: "session has ended".into(),
                session: session.map(str::to_owned),
            });
            let send = Action::Send("carry on".into());
            ctl.action_settled(7, written_to.into(), send, Err(refused));
            let receipt = ctl.view.sessions.receipt.as_ref().expect("answered");
            assert_eq!(receipt.refusal.as_deref(), Some("ended"));
            assert_eq!(receipt.delivered.went_to, routed.map(SessionId::from));
            assert!(!receipt.delivered.resumed);
        }
    }

    /// A resume whose session was never seen running is judged only by a
    /// roster read begun well after the hub took it: not one still on its
    /// way, one that failed or one begun sooner, nor another machine's. A
    /// session its machine no longer lists is over as well.
    #[tokio::test]
    async fn a_stop_never_seen_running_counts_only_from_a_late_roster() {
        use crate::sessions::peer_controller::PeerSeed;
        use crate::sessions::state::UNCONFIRMED_AFTER;
        for listed in [true, false] {
            for id in ["a", "hub:box/a"] {
                let mut ctl = controller_loop();
                ctl.event(Event::Connected).await;
                ctl.upsert(&row(id, "stopped", json!({})));
                ctl.resume_out(7, &id.into(), "carry on");
                ctl.event(data("sessions.snapshot", row("a", "stopped", json!({}))))
                    .await;
                ctl.resume_answered(7, Some((&id.into(), None)));
                let rows = if listed {
                    json!([row("a", "stopped", json!({}))])
                } else {
                    json!([])
                };
                let roster = |ctl: &mut ControllerLoop, peer: bool| {
                    ctl.fleet_pending = false;
                    ctl.fetch_fleet();
                    if peer {
                        ctl.peer_seeds.insert("box".into(), PeerSeed::begun_now());
                    }
                };
                let peer = id != "a";
                let land = async |ctl: &mut ControllerLoop, peer: bool, reply| {
                    if peer {
                        ctl.peer_fleet_read("box".into(), reply);
                    } else {
                        ctl.fleet_read(reply).await;
                    }
                };
                roster(&mut ctl, peer);
                land(&mut ctl, peer, Ok(rows.clone())).await;
                assert!(!ctl.resumes[0].reading, "{id}: too soon");
                // Two minutes on.
                let (taken, _) = ctl.resumes[0].taken.as_mut().unwrap();
                *taken = taken.checked_sub(UNCONFIRMED_AFTER * 2).unwrap();
                ctl.event(data("sessions.snapshot", row("a", "stopped", json!({}))))
                    .await;
                assert!(!ctl.resumes[0].reading, "{id}: an event may be old");
                roster(&mut ctl, peer);
                land(&mut ctl, peer, Err(anyhow!("timed out"))).await;
                assert!(!ctl.resumes[0].reading, "{id}: failed");
                roster(&mut ctl, !peer);
                land(&mut ctl, !peer, Ok(json!([]))).await;
                assert!(!ctl.resumes[0].reading, "{id}: another machine's");
                roster(&mut ctl, peer);
                land(&mut ctl, peer, Ok(rows)).await;
                assert!(ctl.resumes[0].reading, "{id}: listed {listed}");
            }
        }
    }

    /// A machine links while the list of links is on its way: the older list
    /// must not leave it out of reach until its next event.
    #[tokio::test]
    async fn a_links_answer_older_than_a_links_event_is_asked_for_again() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let offline = || Ok(json!([{"name":"box","connected":false}]));
        let asked = ctl.peers_news;
        ctl.event(data("hub.peer.connected", json!({"peer":"box"})))
            .await;
        ctl.in_flight.clear();
        ctl.complete(Completion::Peers(ctl.epoch, asked, offline()))
            .await;
        assert_eq!(ctl.in_flight.len(), 1, "asked again");
        ctl.in_flight.clear();
        ctl.complete(Completion::Peers(ctl.epoch, ctl.peers_news, offline()))
            .await;
        assert!(ctl.in_flight.is_empty(), "nothing newer to ask for");
    }

    /// The machine a resumed session is on was unlinked: nothing more will
    /// be heard of it, and its message comes back unclaimed.
    #[tokio::test]
    async fn an_unlinked_machines_resume_is_given_back() {
        use crate::sessions::resumes::Fate;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let id = SessionId::from("hub:box/a");
        ctl.resume_out(7, &id, "carry on");
        ctl.resume_answered(7, Some((&id, None)));
        ctl.peers_read(Ok(json!([{"name":"box","connected":false}])));
        assert_eq!(ctl.resumes.len(), 1, "only out of reach");
        ctl.peers_read(Ok(json!([])));
        assert!(ctl.resumes.is_empty());
        assert_eq!(ctl.view.sessions.resumes_settled[0].fate, Fate::Unsure);
    }

    /// Without an id, a turn the hub marks finished since is the message's.
    /// Not a Claude one's: a resume it refuses may be marked so too.
    #[tokio::test]
    async fn a_finished_turn_reads_a_message_without_an_id() {
        let (updates, _views) = tokio::sync::watch::channel(Arc::new(View::default()));
        for (provider, open) in [("codex", 0), ("claude", 1)] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            ctl.upsert(&row("a", "input", json!({"provider":provider})));
            ctl.resume_out(7, &"a".into(), "carry on");
            ctl.resume_answered(7, Some((&"a".into(), None)));
            let now = chrono::Utc::now().timestamp_millis();
            let marks = crate::wire::dto::session_sets::unseen_set(
                &json!({"version":1,"unseen":{"a":now}}),
            );
            ctl.view.sessions.set_unseen(Some(marks.unwrap()));
            ctl.publish(&updates);
            assert_eq!(ctl.resumes.len(), open, "{provider}");
        }
    }

    /// The oldest of too many is given back, never dropped.
    #[tokio::test]
    async fn too_many_resumes_give_the_oldest_back() {
        use crate::sessions::resumes::{Fate, MAX_RESUMES};
        let mut ctl = controller_loop();
        for number in 0..=MAX_RESUMES as u64 {
            ctl.resume_out(number, &"a".into(), "carry on");
        }
        assert_eq!(ctl.resumes.len(), MAX_RESUMES);
        let settled = &ctl.view.sessions.resumes_settled;
        assert_eq!((settled[0].number, settled[0].fate), (0, Fate::Unsure));
    }

    /// The user picks another session while a new one is starting: its
    /// placeholder row stays through a roster read that cannot list it yet,
    /// as the launch shown (not only as a row just made), and the receipt
    /// opens it.
    #[tokio::test]
    async fn a_launch_shown_early_survives_a_switch_and_a_roster_read() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        let listed = json!([{"sessionId":"a","mode":"input","transport":"stream"}]);
        ctl.complete(Completion::Fleet(epoch, Ok(listed.clone())))
            .await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));

        ctl.handle_command(Command::Select("a".into())).await;
        assert_eq!(ctl.view.selected_id(), Some("a"));
        assert_eq!(ctl.view.launch.shown.as_ref(), Some(&proposed), "still out");
        // Kept as the launch shown, not only as a row just made.
        ctl.created_rows.clear();
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(listed))).await;
        assert!(ctl.sessions.contains_key(&proposed), "its row is kept");
        assert_eq!(ctl.view.selected_id(), Some("a"));

        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true})),
        ))
        .await;
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
        assert!(ctl.view.launch.shown.is_none());
        assert_eq!(ctl.view.sessions.pending_messages.len(), 1);
    }
    /// A new session whose worktree the hub is still setting up goes on in
    /// the background: the next launch, and wherever the user has gone, do
    /// not wait for it, and its answer takes neither over.
    #[tokio::test]
    async fn a_launch_still_setting_up_its_worktree_holds_nothing_up() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        let listed = json!([{"sessionId":"a","mode":"input","transport":"stream"}]);
        ctl.complete(Completion::Fleet(epoch, Ok(listed.clone())))
            .await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let first = ctl.view.launch.shown.clone().expect("shown early");
        let progress = |id: &str| json!({"sessionId":id,"stage":"setup","command":"npm  ci","index":1,"total":2});
        // Another client's launch is not this one's.
        ctl.launch_progress(&progress("elsewhere"));
        assert!(ctl.view.launch.creating && ctl.view.launch.setting_up.is_empty());

        ctl.launch_progress(&progress(first.as_str()));
        assert!(!ctl.view.launch.creating && ctl.view.launch.shown.is_none());
        let receipt = ctl.view.launch.spawn_receipt.clone().expect("under way");
        assert_eq!(
            (receipt.number, receipt.session),
            (number, Some(first.clone()))
        );
        assert_eq!(
            ctl.view.setup_step().expect("said").label(),
            "Setting up the worktree (1 of 2): npm ci"
        );
        // Still no session to the hub: nothing is asked about it.
        assert!(ctl.launching(&first) && ctl.view.launching_selected());

        // Elsewhere, and a second launch, while it goes on.
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(listed))).await;
        assert!(ctl.sessions.contains_key(&first), "its row is kept");
        ctl.handle_command(Command::Create(launch(None))).await;
        let second = ctl.view.launch.shown.clone().expect("a second one");
        assert_ne!(first, second);

        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":first.as_str(),"messageQueued":true,
                "worktree":{"allocated":true,"executionCwd":"/trees/x","branch":"wks/x"}})),
        ))
        .await;
        assert_eq!(ctl.view.sessions.selected, Some(second.clone()), "stays");
        assert_eq!(ctl.view.launch.shown, Some(second));
        assert!(ctl.view.launch.creating, "the second is still out");
        assert!(ctl.view.launch.setting_up.is_empty() && !ctl.launching(&first));
        assert_eq!(ctl.sessions[&first].cwd, "/trees/x");
        let late = ctl.view.launch.late.last().expect("settled");
        assert_eq!((late.number, late.error.as_ref()), (number, None));
        assert_eq!(late.unsent_message, None);
    }

    /// One that then fails is taken back, and hands its message back.
    #[tokio::test]
    async fn a_background_launch_that_fails_is_taken_back() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        let listed = json!([{"sessionId":"a","mode":"input","transport":"stream"}]);
        ctl.complete(Completion::Fleet(epoch, Ok(listed))).await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let shown = ctl.view.launch.shown.clone().expect("shown early");
        ctl.launch_progress(
            &json!({"sessionId":shown.as_str(),"stage":"setup","command":"x","index":1,"total":1}),
        );
        let receipt = ctl.view.launch.spawn_receipt.clone().unwrap().number;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Err(anyhow!("codex is not installed")),
        ))
        .await;
        assert!(!ctl.sessions.contains_key(&shown));
        assert!(ctl.view.sessions.pending_messages.is_empty());
        assert_eq!(ctl.view.selected_id(), Some("a"), "back where it was");
        assert!(ctl.background.is_empty() && ctl.view.launch.setting_up.is_empty());
        let late = ctl.view.launch.late.last().expect("settled");
        assert_eq!(late.error.as_deref(), Some("codex is not installed"));
        assert_eq!(late.unsent_message.as_deref(), Some("carry on"));
        assert_eq!(
            ctl.view.launch.spawn_receipt.as_ref().unwrap().number,
            receipt
        );
    }

    /// A pull request linked to a launch not yet confirmed is not created:
    /// the hub would be handed the proposed id. It settles as refused.
    #[tokio::test]
    async fn a_pull_request_for_a_launch_not_yet_confirmed_is_refused() {
        use crate::workspace::requests::PrCreate;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        let create = |session: Option<&str>| PrCreate {
            cwd: "/work/project".into(),
            branch: "topic".into(),
            title: "Title".into(),
            body: String::new(),
            base: None,
            draft: false,
            session: session.map(str::to_owned),
        };
        ctl.request(WorkspaceRequest::PrCreate(create(Some(proposed.as_str()))));
        let status = ctl.view.status("pr-create").expect("settled");
        assert!(!status.loading, "nothing was sent");
        assert_eq!(status.error, Some(STILL_STARTING));
        // One linked to no session, or another, goes ahead.
        ctl.request(WorkspaceRequest::PrCreate(create(None)));
        assert!(ctl.view.status("pr-create").expect("sent").loading);
    }

    /// A read about a launch not yet confirmed settles as still starting
    /// and is made once the receipt confirms the session; one whose slot
    /// holds another session's write on its way leaves that write alone.
    #[tokio::test]
    async fn reads_about_a_starting_launch_wait_for_its_receipt() {
        use crate::requests::SessionsRequest as R;
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"input","transport":"stream"}])),
        ))
        .await;
        // Another session's rewind, on its way.
        ctl.request(R::RestoreCheckpoint {
            session: "a".into(),
            target: crate::sessions::checkpoints::RestoreTarget::Turn(1),
            preview: false,
            confirms: None,
        });
        let rewind = ctl.view.status("restore-checkpoint").expect("sent");
        assert!(rewind.loading);
        let rewinding = rewind.number;

        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        let id = proposed.to_string();
        ctl.request(R::TurnDiff {
            session: id.clone(),
            turn: 1,
        });
        let diff = ctl.view.status("turn-diff").expect("settled");
        assert_eq!(diff.error, Some(STILL_STARTING_READ));
        assert!(!diff.loading);

        // The refusal does not take the slot of the write on its way.
        ctl.request(R::RestoreCheckpoint {
            session: id.clone(),
            target: crate::sessions::checkpoints::RestoreTarget::Turn(1),
            preview: true,
            confirms: None,
        });
        let rewind = ctl.view.status("restore-checkpoint").expect("kept");
        assert!(rewind.loading && rewind.number == rewinding, "{rewind:?}");
        assert_eq!(ctl.view.shell.notice, STILL_STARTING);

        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":id,"messageQueued":true})),
        ))
        .await;
        let diff = ctl.view.status("turn-diff").expect("read");
        assert!(diff.loading, "read once the session is real");
        assert!(diff.error.is_none());
    }

    /// A fork made while a launch is out, and the launch confirmed under
    /// its own id, each keep their row through a roster read that lists
    /// neither yet.
    #[tokio::test]
    async fn rows_just_made_by_a_fork_and_a_launch_both_survive_a_roster_read() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        let listed = json!([{"sessionId":"a","mode":"input","transport":"stream"}]);
        ctl.complete(Completion::Fleet(epoch, Ok(listed.clone())))
            .await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        ctl.follow_up(crate::requests::FollowUp::Forked {
            source: "a".into(),
            fork: "fork".into(),
            label: None,
        })
        .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true})),
        ))
        .await;
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
        ctl.fleet_pending = false;
        ctl.fetch_fleet();
        ctl.complete(Completion::Fleet(epoch, Ok(listed))).await;
        assert!(ctl.sessions.contains_key("fork"), "the fork's row is kept");
        assert!(ctl.sessions.contains_key(&proposed));
    }

    /// A receipt without a worktree leaves the folder a snapshot already
    /// gave the row: the form's folder is no news.
    #[tokio::test]
    async fn a_receipt_without_a_worktree_keeps_the_folder_the_hub_gave() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let number = ctl.action_number;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":proposed.as_str(),"mode":"working","transport":"stream",
                "cwd":"/private/work/project"}),
        ))
        .await;
        ctl.complete(Completion::Spawn(
            number,
            launch(None),
            None,
            Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true})),
        ))
        .await;
        assert_eq!(
            ctl.sessions[&proposed].cwd.as_str(),
            "/private/work/project"
        );
    }

    /// A read asked while a launch starts never stays "still starting": a
    /// refused launch, one the hub named otherwise, and a read the hub can
    /// no longer answer at the receipt each let go of its slot.
    #[tokio::test]
    async fn a_starting_read_lets_go_when_it_will_not_be_made() {
        use crate::requests::SessionsRequest as R;
        let launched = |ctl: &mut ControllerLoop| {
            let proposed = ctl.view.launch.shown.clone().expect("shown early");
            ctl.request(R::Checkpoints {
                session: proposed.to_string(),
            });
            let status = ctl.view.status("checkpoints").expect("settled");
            assert_eq!(status.error, Some(STILL_STARTING_READ));
            proposed
        };
        for outcome in ["refused", "renamed", "not offered"] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            ctl.handle_command(Command::Create(launch(None))).await;
            let number = ctl.action_number;
            let proposed = launched(&mut ctl);
            let reply = match outcome {
                "refused" => Err(anyhow!("codex is not installed")),
                "renamed" => Ok(json!({"sessionId":"real","messageQueued":true})),
                _ => {
                    // This hub does not read checkpoints after all.
                    ctl.view.shell.methods = Some(Arc::new(vec!["launch.*".into()]));
                    Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true}))
                }
            };
            ctl.complete(Completion::Spawn(number, launch(None), None, reply))
                .await;
            assert!(
                ctl.view.status("checkpoints").is_none(),
                "{outcome}: {:?}",
                ctl.view.status("checkpoints")
            );
        }
    }

    /// A read asked while its slot holds another session's write on the
    /// way is not shown there, but is still made once the session is real
    /// and that write has settled.
    #[tokio::test]
    async fn a_starting_read_behind_a_write_is_made_after_it() {
        use crate::requests::SessionsRequest as R;
        for order in ["write first", "receipt first", "asked else"] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            let rewind = R::RewindFiles {
                session: "a".into(),
                message: "m".into(),
                preview: false,
            };
            ctl.request(rewind.clone());
            let writing = ctl.view.status("rewind-files").expect("sent").number;
            ctl.handle_command(Command::Create(launch(None))).await;
            let number = ctl.action_number;
            let proposed = ctl.view.launch.shown.clone().expect("shown early");
            ctl.request(R::RewindFiles {
                session: proposed.to_string(),
                message: "m".into(),
                preview: true,
            });
            assert_eq!(ctl.view.status("rewind-files").unwrap().number, writing);
            let epoch = ctl.epoch;
            let settle = Completion::Request(epoch, writing, rewind.into(), Ok(json!({"ok":true})));
            let receipt = Completion::Spawn(
                number,
                launch(None),
                None,
                Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true})),
            );
            match order {
                "receipt first" => {
                    ctl.complete(receipt).await;
                    assert!(
                        ctl.view.status("rewind-files").unwrap().loading,
                        "the write"
                    );
                    ctl.complete(settle).await;
                }
                "asked else" => {
                    ctl.complete(settle).await;
                    // The user asks the slot about another session meanwhile.
                    let other = R::RewindFiles {
                        session: "a".into(),
                        message: "n".into(),
                        preview: true,
                    };
                    ctl.request(other.clone());
                    let asked = ctl.view.status("rewind-files").unwrap().number;
                    ctl.complete(Completion::Request(
                        epoch,
                        asked,
                        other.into(),
                        Ok(json!({"ok":true})),
                    ))
                    .await;
                    ctl.complete(receipt).await;
                }
                _ => {
                    ctl.complete(settle).await;
                    ctl.complete(receipt).await;
                }
            }
            let asked = ctl
                .view
                .slot("rewind-files")
                .and_then(|slot| slot.request());
            if order == "asked else" {
                assert!(
                    matches!(&asked, Some(ContextRequest::Sessions(R::RewindFiles { session, .. })) if session == "a"),
                    "{asked:?}"
                );
                continue;
            } else {
                assert!(
                    matches!(&asked, Some(ContextRequest::Sessions(R::RewindFiles { preview: true, session, .. })) if session == proposed.as_str()),
                    "{order}: {asked:?}"
                );
            }
            assert!(ctl.view.status("rewind-files").unwrap().loading);
        }
    }

    /// Lost events are read back once however many losses there were, over the
    /// same connection: nothing on its way is given up, and a read that may
    /// have been answered before the loss is made again.
    #[tokio::test]
    async fn missed_events_are_read_back_once_without_a_disconnect() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"input","transport":"stream"}])),
        ))
        .await;
        ctl.handle_command(Command::Select("a".into())).await;
        ctl.request(SessionsRequest::MarkSeen {
            session: "a".into(),
        });
        assert!(!ctl.fleet_pending && ctl.conversation_pending);
        ctl.dirty = false;
        for _ in 0..3 {
            ctl.event(Event::Missed).await;
        }
        assert!(!ctl.fleet_pending && !ctl.dirty, "left to the next tick");

        let archive = ctl.view.status("archive").unwrap().number;
        ctl.resync_missed().await;
        assert!(ctl.view.shell.connected && ctl.view.shell.notice.is_empty());
        assert_eq!(ctl.epoch, epoch, "what is on its way still counts");
        assert!(ctl.view.status("session-seen").unwrap().loading);
        assert!(ctl.fleet_pending && !ctl.fleet_again);
        assert!(ctl.resync_after_read, "the read on its way may be older");
        assert!(ctl.view.status("archive").unwrap().number > archive);

        // One loss while the reads are out: they are made again after.
        let archive = ctl.view.status("archive").unwrap().number;
        ctl.resync_missed().await;
        assert_eq!(ctl.view.status("archive").unwrap().number, archive);
        ctl.event(Event::Missed).await;
        ctl.resync_missed().await;
        assert!(ctl.fleet_again);
        // An end that only the read tells of.
        let ended = json!([{"sessionId":"a","mode":"stopped","transport":"stream"}]);
        ctl.complete(Completion::Fleet(epoch, Ok(ended))).await;
        assert!(ctl.sessions["a"].stopped());
        assert!(ctl.fleet_pending, "read again");

        // A reconnect reads everything itself.
        ctl.event(Event::Missed).await;
        ctl.event(Event::Disconnected("gone".into())).await;
        ctl.resync_missed().await;
        ctl.event(Event::Connected).await;
        assert!(!ctl.missed);
    }

    /// The embedded hub's event stream: a view that fell behind is told so
    /// while the call itself carries on, and a
    /// local hub that stops says so before its calls fail ("hub connection
    /// lost"). Through the first, a launch on its way lands as usual; on the
    /// second, what it showed is taken back. Neither leaves it starting.
    #[tokio::test]
    async fn a_launch_through_an_embedded_hub_drop_settles_either_way() {
        for stopped in [false, true] {
            let mut ctl = controller_loop();
            ctl.event(Event::Connected).await;
            let epoch = ctl.epoch;
            ctl.complete(Completion::Fleet(
                epoch,
                Ok(json!([{"sessionId":"a","mode":"input","transport":"stream"}])),
            ))
            .await;
            ctl.handle_command(Command::Select("a".into())).await;
            ctl.handle_command(Command::Create(launch(None))).await;
            let number = ctl.action_number;
            let proposed = ctl.view.launch.shown.clone().expect("shown early");
            if stopped {
                ctl.event(Event::Disconnected("Local Rust backend stopped".into()))
                    .await;
            } else {
                ctl.event(Event::Missed).await;
                ctl.resync_missed().await;
                assert!(!ctl.view.conversation.loading);
            }
            let reply = if stopped {
                Err(anyhow!("hub connection lost; outcome is unknown"))
            } else {
                Ok(json!({"sessionId":proposed.as_str(),"messageQueued":true}))
            };
            ctl.complete(Completion::Spawn(number, launch(None), None, reply))
                .await;
            assert!(!ctl.view.launch.creating && ctl.view.launch.shown.is_none());
            if stopped {
                assert!(!ctl.sessions.contains_key(&proposed), "taken back");
                assert_eq!(ctl.view.selected_id(), Some("a"));
                assert!(ctl.view.sessions.pending_messages.is_empty());
                let receipt = ctl.view.launch.spawn_receipt.as_ref().unwrap();
                assert!(
                    receipt
                        .error
                        .as_deref()
                        .is_some_and(|e| e.contains("unknown"))
                );
            } else {
                assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
                assert_eq!(ctl.view.sessions.pending_messages.len(), 1);
                assert!(ctl.view.sessions.pending_messages[0].accepted);
            }
        }
    }

    /// Only the newest few "not confirmed" launch messages are kept.
    #[tokio::test]
    async fn unconfirmed_launch_messages_are_capped() {
        use crate::sessions::state::{MAX_UNCONFIRMED, PendingMessage};
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        let bubble = |number: u64| PendingMessage {
            number,
            session: format!("gone{number}").as_str().into(),
            text: "hello".into(),
            steered: false,
            now: false,
            queued: false,
            accepted: true,
            uuid: None,
            before: None,
            launch: true,
            up: false,
            after_roster: Some(0),
            listed: false,
            resumed: true,
            doubt: Some(0),
            unconfirmed: true,
            taken_at: None,
            shown_at: std::time::Instant::now(),
        };
        ctl.view.sessions.pending_messages = (1..=MAX_UNCONFIRMED as u64 + 3).map(bubble).collect();
        ctl.complete(Completion::Fleet(epoch, Ok(json!([])))).await;
        let kept: Vec<u64> = ctl
            .view
            .sessions
            .pending_messages
            .iter()
            .map(|p| p.number)
            .collect();
        assert_eq!(kept, (4..=MAX_UNCONFIRMED as u64 + 3).collect::<Vec<_>>());

        // A send to an idle session beside one is a plain send, not steered.
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"gone4","mode":"input","transport":"stream"}),
        ))
        .await;
        ctl.handle_command(Command::Select("gone4".into())).await;
        ctl.view.conversation.loading = false;
        // (A snapshot of it running takes the doubt back; held as it was.)
        for pending in &mut ctl.view.sessions.pending_messages {
            pending.unconfirmed = true;
        }
        ctl.act("gone4".into(), Action::Send("next".into()));
        let sent = ctl
            .view
            .sessions
            .pending_messages
            .iter()
            .find(|p| !p.launch)
            .expect("sent");
        assert!(!sent.steered);
    }

    /// Picking a launch not yet confirmed again (after another session, or
    /// on a reconnect mid-launch) shows its bubble, never a loader that
    /// only its receipt would end.
    #[tokio::test]
    async fn a_starting_launch_picked_again_shows_its_bubble_not_a_loader() {
        let mut ctl = controller_loop();
        ctl.event(Event::Connected).await;
        let epoch = ctl.epoch;
        ctl.complete(Completion::Fleet(
            epoch,
            Ok(json!([{"sessionId":"a","mode":"input","transport":"stream"}])),
        ))
        .await;
        ctl.handle_command(Command::Create(launch(None))).await;
        let proposed = ctl.view.launch.shown.clone().expect("shown early");
        assert!(!ctl.view.conversation.loading);

        ctl.handle_command(Command::Select("a".into())).await;
        assert!(ctl.view.conversation.loading, "a's rows are read");
        ctl.handle_command(Command::Select(proposed.clone())).await;
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
        assert!(!ctl.view.conversation.loading, "back on the launch");
        assert_eq!(ctl.view.sessions.pending_messages.len(), 1, "its bubble");

        // The hub drops and comes back while the launch is out.
        ctl.event(Event::Disconnected("gone".into())).await;
        ctl.event(Event::Connected).await;
        assert_eq!(ctl.view.sessions.selected.as_ref(), Some(&proposed));
        assert!(!ctl.view.conversation.loading, "after a reconnect");
        assert_eq!(ctl.view.sessions.pending_messages.len(), 1);

        // Nor does a refresh the user asks for.
        ctl.handle_command(Command::Refresh).await;
        assert!(!ctl.view.conversation.loading, "after a refresh");
    }

    /// The selected session, stopped (ended with the app's End), its
    /// conversation read.
    async fn ended_session(ctl: &mut ControllerLoop) -> SessionId {
        ctl.event(Event::Connected).await;
        ctl.event(data(
            "sessions.snapshot",
            json!({"sessionId":"e","mode":"stopped","transport":"stream","provider":"claude"}),
        ))
        .await;
        ctl.view.sessions.selected = Some("e".into());
        ctl.view.conversation.loading = false;
        ctl.in_flight.clear();
        "e".into()
    }

    /// A message to a session ended with the app's End goes to the hub,
    /// which decides: it routes a Lookout's or a replaced manager's,
    /// resumes one it stopped for idleness, or refuses it as ended (and a
    /// plain session then resumes from here). It was refused here before,
    /// with nothing sent and nothing said.
    #[tokio::test]
    async fn a_message_to_an_ended_session_goes_to_the_hub() {
        let mut ctl = controller_loop();
        let id = ended_session(&mut ctl).await;
        ctl.act(id.clone(), Action::Send("carry on".into()));
        assert!(
            ctl.view.sessions.receipt.is_none(),
            "not refused here: {:?}",
            ctl.view.sessions.receipt
        );
        assert_eq!(ctl.in_flight.len(), 1, "sent to the hub");
        assert!(ctl.view.sessions.sending_to(&id));
    }

    /// Every action refused here, before anything is sent, says why in the
    /// notice as well as on its receipt: never a silent drop.
    #[tokio::test]
    async fn an_action_refused_here_says_why() {
        let mut ctl = controller_loop();
        let id = ended_session(&mut ctl).await;
        ctl.act(id.clone(), Action::Stop);
        let receipt = ctl.view.sessions.receipt.clone().expect("refused here");
        assert_eq!(
            receipt.error.as_deref(),
            Some(crate::sessions::session_controller::ACTION_UNAVAILABLE)
        );
        assert_eq!(
            ctl.view.shell.notice,
            crate::sessions::session_controller::ACTION_UNAVAILABLE
        );
        assert!(ctl.in_flight.is_empty(), "nothing was sent");

        // A send refused here (the conversation is still being read) says
        // so too, and the next send that goes through clears it.
        ctl.view.conversation.loading = true;
        ctl.act(id.clone(), Action::Send("carry on".into()));
        assert_eq!(
            ctl.view.shell.notice,
            crate::sessions::session_controller::ACTION_UNAVAILABLE
        );
        assert_eq!(ctl.send_notice.as_ref(), Some(&id));
        assert!(ctl.in_flight.is_empty(), "nothing was sent");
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

/// Linked machines' sessions (hub federation): keyed by machine, kept while
/// the machine is away, and never handed to this machine's files.
mod federation_tests {
    use super::*;
    use crate::topology::federation::qualify;

    fn controller_loop() -> ControllerLoop {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        ControllerLoop::new(Backend::connect(config).0)
    }

    fn stamped(hub: &str, data: Value) -> Event {
        Event::Data {
            topic: events::SESSIONS_SNAPSHOT.into(),
            data,
            hub: Some(hub.into()),
        }
    }

    #[tokio::test]
    async fn a_peers_session_is_keyed_to_it_beside_the_same_id_here() {
        let mut ctl = controller_loop();
        ctl.event(Event::Data {
            topic: events::SESSIONS_SNAPSHOT.into(),
            data: json!({"sessionId":"s1","label":"Here"}),
            hub: None,
        })
        .await;
        ctl.event(stamped(
            "studio",
            json!({"sessionId":"s1","label":"There","parentSessionId":"p"}),
        ))
        .await;
        assert_eq!(ctl.sessions["s1"].label, "Here");
        let there = &ctl.sessions[&qualify("studio", "s1")];
        assert_eq!(there.label, "There");
        assert_eq!(there.parent_session_id, qualify("studio", "p"));
        // One hop only: a row the peer relays from a third hub is dropped,
        // and a malformed peer name never becomes a key.
        ctl.event(stamped("studio", json!({"sessionId":"s2","hub":"far"})))
            .await;
        ctl.event(stamped("not a name", json!({"sessionId":"s3"})))
            .await;
        assert_eq!(ctl.sessions.len(), 2);
    }

    /// A linked machine's browser is taken only from that machine, is not
    /// lost when this hub lists its own, and goes when it is hidden.
    #[tokio::test]
    async fn a_linked_machines_browser_comes_from_it_alone() {
        use crate::browser::Command as B;
        let mut ctl = controller_loop();
        let from = |hub: &str, session: &str| Event::Data {
            topic: events::BROWSER_CHANGED.into(),
            data: json!({"sessionId":session,"open":true}),
            hub: Some(hub.into()),
        };
        let key = "hub:studio/s1";
        ctl.browser(B::Watch {
            session: key.into(),
            size: None,
            scale: 1.0,
        })
        .await;
        for (hub, session) in [("pc", key), ("studio", "s1"), ("studio", "_you")] {
            ctl.event(from(hub, session)).await;
        }
        assert!(ctl.view.browser.browsers.is_empty());
        ctl.event(from("studio", key)).await;
        assert!(ctl.view.browser.browser(key).is_some());
        ctl.browser_done(crate::browser::browser_controller::Step::Listed(Ok(
            json!({"available":true,"browsers":[{"sessionId":"s1","open":true}]}),
        )));
        let shown: Vec<_> = ctl.view.browser.browsers.keys().cloned().collect();
        assert_eq!(shown, [key, "s1"]);
        // Why it may not be watched is said even with nothing open.
        ctl.browser_done(crate::browser::browser_controller::Step::Watched(
            key.into(),
            Err(anyhow::anyhow!("From studio: not yet")),
        ));
        assert_eq!(ctl.view.browser.refused[key], "From studio: not yet");
        ctl.browser(B::Hide {
            session: key.into(),
        })
        .await;
        assert!(ctl.view.browser.browser(key).is_none() && ctl.view.browser.refused.is_empty());
        // Nor does it come back with what was still under way.
        ctl.event(from("studio", key)).await;
        ctl.browser_done(crate::browser::browser_controller::Step::Navigated(
            key.into(),
            Err(anyhow::anyhow!("late")),
        ));
        assert!(ctl.view.browser.browser(key).is_none() && ctl.view.browser.refused.is_empty());
    }

    /// `studio`'s link, as the hub here tells of it.
    fn link(up: bool) -> Event {
        let topic = match up {
            true => events::HUB_PEER_CONNECTED,
            false => events::HUB_PEER_DISCONNECTED,
        };
        Event::Data {
            topic: topic.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        }
    }

    /// Taken away while it is on screen, nothing of it stays there.
    #[tokio::test]
    async fn a_browser_that_may_not_be_seen_any_more_goes_with_the_reason() {
        use crate::browser::{Command as B, browser_controller::Step, input::Input};
        const KEY: &str = "hub:studio/s1";
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.browser(B::Watch {
            session: KEY.into(),
            size: Some((800, 600)),
            scale: 1.0,
        })
        .await;
        let open = || Ok(json!({"sessionId":KEY,"open":true}));
        let told = |ctl: &mut ControllerLoop, step: fn(String, Result<Value>) -> Step| {
            ctl.browser_done(Step::Watched(KEY.into(), open()));
            assert!(ctl.view.browser.browser(KEY).is_some() && ctl.view.browser.refused.is_empty());
            let feed = ctl.view.browser.feed.clone();
            let _ = feed.push_input(KEY, Input::Text { text: "a".into() });
            let error =
                "From studio: this machine does not show its browsers to linked machines yet";
            ctl.browser_done(step(KEY.into(), Err(anyhow::anyhow!(error))));
            assert!(ctl.view.browser.browser(KEY).is_none());
            assert_eq!(ctl.view.browser.refused[KEY], error);
            assert!(feed.with_input().is_empty());
        };
        for step in [Step::Watched, Step::Input, Step::Navigated] {
            told(&mut ctl, step);
        }
        // A call that failed on its way says nothing about that.
        ctl.browser_done(Step::Watched(KEY.into(), open()));
        ctl.browser_done(Step::Watched(KEY.into(), Err(anyhow::anyhow!("timed out"))));
        assert!(ctl.view.browser.browser(KEY).is_some());
        // The machine goes: its page stays, and what was wrong before does not.
        let feed = ctl.view.browser.feed.clone();
        let _ = feed.push_input(KEY, Input::Text { text: "b".into() });
        ctl.event(link(false)).await;
        assert!(feed.with_input().is_empty() && ctl.view.browser.refused.is_empty());
        assert!(ctl.view.browser.browser(KEY).is_some());
        // Nor does what fails for it, once the pane says that it is gone.
        ctl.browser_done(Step::Navigated(KEY.into(), Err(anyhow::anyhow!("closed"))));
        assert!(ctl.view.browser.refused.is_empty());
        // Back, it is asked for at once.
        ctl.browser_done(Step::Watched(KEY.into(), open()));
        assert!(!ctl.browsers.shown[KEY].busy);
        ctl.event(link(true)).await;
        assert!(ctl.browsers.shown[KEY].busy);
    }

    #[tokio::test]
    async fn a_terminal_whose_machine_is_gone_does_not_look_alive() {
        use crate::sessions::terminal::{Command as T, Status};
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.event(link(true)).await;
        let key = qualify("studio", "s1").to_string();
        ctl.adopt_shell(key.clone(), qualify("studio", "t1").to_string());
        let hidden = qualify("studio", "s2").to_string();
        ctl.adopt_shell(hidden.clone(), qualify("studio", "t2").to_string());
        ctl.shells.get_mut(&key).unwrap().wanted = true;
        ctl.shells.get_mut(&key).unwrap().cwd = "hub:studio//repo".into();
        let attached = |ctl: &ControllerLoop| ctl.shells[&key].generation;
        ctl.attach_shell(&key).await;
        let generation = attached(&ctl);
        ctl.terminal_done(key.clone(), generation, ShellStep::Attached(Ok(json!({}))))
            .await;
        let row = |ctl: &ControllerLoop| ctl.view.sessions.terminals[key.as_str()].clone();
        assert_eq!(row(&ctl).status, Status::Live);
        let typed = |bytes: &[u8]| T::Input {
            agent: key.clone(),
            bytes: bytes.to_vec(),
        };
        // The call that carried it may fail before the link is said to be gone.
        ctl.terminal(typed(b"ls")).await;
        let lost = Err(anyhow::anyhow!("closed"));
        ctl.terminal_done(key.clone(), generation, ShellStep::Input(lost))
            .await;

        ctl.event(link(false)).await;
        assert_eq!(row(&ctl).status, Status::Away);
        let said = row(&ctl).error.unwrap();
        assert!(
            said.starts_with("studio is not connected.") && said.contains("may not have arrived")
        );
        assert_eq!(
            ctl.view.sessions.terminals[hidden.as_str()].status,
            Status::Detached
        );
        // What was under way answers for the link that is gone.
        let late = Err(anyhow::anyhow!("closed"));
        ctl.terminal_done(key.clone(), generation, ShellStep::Input(late))
            .await;
        assert_eq!(row(&ctl).error.as_ref(), Some(&said));
        ctl.terminal(typed(b"rm")).await;
        assert!(ctl.shells[&key].input.is_empty());

        // Back without that shell: a new one, which is said until it is seen to.
        ctl.event(link(true)).await;
        assert_eq!(row(&ctl).status, Status::Attaching);
        let gone = Err(anyhow::anyhow!("session not found"));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Attached(gone))
            .await;
        assert_eq!(row(&ctl).shell, None);
        assert!(row(&ctl).replaced);
        let created = Ok(json!({"sessionId": qualify("studio", "t3").to_string()}));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Created(created))
            .await;
        ctl.terminal_done(
            key.clone(),
            attached(&ctl),
            ShellStep::Attached(Ok(json!({}))),
        )
        .await;
        assert_eq!(row(&ctl).status, Status::Live);
        assert!(row(&ctl).replaced);
        ctl.terminal(T::Hide { agent: key.clone() }).await;
        assert!(!row(&ctl).replaced);

        // Opened while the machine is gone, it says that too, and keeps its
        // screen: nothing is asked.
        ctl.event(link(false)).await;
        ctl.shells.get_mut(&key).unwrap().wanted = true;
        let asked = ctl.in_flight.len();
        ctl.attach_shell(&key).await;
        assert_eq!(row(&ctl).status, Status::Away);
        assert_eq!(ctl.in_flight.len(), asked);

        // An answer from before the link was back does not leave it so.
        ctl.event(link(true)).await;
        assert_eq!(row(&ctl).status, Status::Attaching);
        let down = Err(anyhow::anyhow!(
            "federation peer disconnected; call was not submitted"
        ));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Attached(down))
            .await;
        assert_eq!(row(&ctl).status, Status::Away);
        ctl.retry_terminals_away().await;
        assert_eq!(row(&ctl).status, Status::Away);
        let long_ago = Instant::now()
            .checked_sub(crate::sessions::terminal_controller::TERMINAL_KEEPALIVE)
            .unwrap();
        ctl.shells.get_mut(&key).unwrap().last_keepalive = long_ago;
        ctl.retry_terminals_away().await;
        assert_eq!(row(&ctl).status, Status::Attaching);

        // One that could not be started is started when the machine is back.
        let gone = Err(anyhow::anyhow!("session not found"));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Attached(gone))
            .await;
        ctl.event(link(false)).await;
        let down = Err(anyhow::anyhow!("closed"));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Created(down))
            .await;
        assert_eq!(row(&ctl).status, Status::Away);
        ctl.event(link(true)).await;
        assert_eq!(row(&ctl).status, Status::Starting);
        assert!(row(&ctl).replaced);
        // The failed call may also come before the link is said to be gone.
        let down = Err(anyhow::anyhow!("stopped answering"));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Created(down))
            .await;
        assert_eq!(row(&ctl).status, Status::Failed);
        ctl.event(link(false)).await;
        assert_eq!(row(&ctl).status, Status::Away);
        // Its screen is empty: nothing is said of how it was.
        assert!(!row(&ctl).error.unwrap().contains("as it last was"));
        ctl.event(link(true)).await;
        assert_eq!(row(&ctl).status, Status::Starting);
        let created = Ok(json!({"sessionId": qualify("studio", "t4").to_string()}));
        ctl.terminal_done(key.clone(), attached(&ctl), ShellStep::Created(created))
            .await;

        // Hidden, it is only a shell in the background again.
        ctl.event(link(false)).await;
        assert_eq!(row(&ctl).status, Status::Away);
        ctl.terminal(T::Hide { agent: key.clone() }).await;
        assert_eq!(
            (row(&ctl).status, row(&ctl).error),
            (Status::Detached, None)
        );
    }

    #[tokio::test]
    async fn a_peer_going_away_keeps_its_sessions_and_a_fleet_read_keeps_them_too() {
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.event(Event::Data {
            topic: events::HUB_PEER_CONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert!(ctl.view.topology.peers.reachable("studio"));
        ctl.event(stamped("studio", json!({"sessionId":"s1","label":"There"})))
            .await;
        ctl.event(Event::Data {
            topic: events::HUB_PEER_DISCONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert!(!ctl.view.topology.peers.reachable("studio"));
        let key = qualify("studio", "s1");
        assert!(ctl.sessions.contains_key(&key), "greyed, not dropped");
        // This hub's own roster replaces only this hub's rows.
        ctl.fleet_pending = true;
        ctl.fleet_read(Ok(json!([{"sessionId":"local","label":"Here"}])))
            .await;
        assert!(ctl.sessions.contains_key(&key));
        assert!(ctl.sessions.contains_key("local"));
        assert_eq!(
            ctl.view.sessions.selected, None,
            "no chat opens by itself: one on screen counts as read"
        );
        // A stamped snapshot is a sign of life.
        ctl.event(stamped("studio", json!({"sessionId":"s1","label":"Back"})))
            .await;
        assert!(ctl.view.topology.peers.reachable("studio"));
        // A peers read that no longer lists the machine forgets its rows.
        assert!(ctl.peers_read(Ok(json!([]))));
        assert!(!ctl.sessions.contains_key(&key));
    }

    /// The chat that was open is gone: another is not opened in its place.
    #[tokio::test]
    async fn a_fleet_read_lets_go_of_a_session_without_a_row_and_opens_no_other() {
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let rows = || Ok(json!([{"sessionId":"a"},{"sessionId":"b"}]));
        ctl.fleet_read(rows()).await;
        ctl.select(Some("b".into())).await;
        ctl.fleet_read(rows()).await;
        assert_eq!(ctl.view.selected_id(), Some("b"), "stays");
        ctl.follow_up(FollowUp::Forgotten("b".into())).await;
        ctl.sessions.remove("b");
        ctl.fleet_read(Ok(json!([{"sessionId":"a"}]))).await;
        assert_eq!(ctl.view.selected_id(), None);
    }

    #[tokio::test]
    async fn a_peers_roster_read_replaces_only_its_rows() {
        let mut ctl = controller_loop();
        ctl.event(stamped("studio", json!({"sessionId":"old"})))
            .await;
        ctl.event(stamped("laptop", json!({"sessionId":"s1"})))
            .await;
        ctl.peer_fleet_read(
            "studio".into(),
            Ok(json!([{"sessionId":"new","label":"Fresh"},{"sessionId":"x","hub":"far"}])),
        );
        assert!(!ctl.sessions.contains_key(&qualify("studio", "old")));
        assert_eq!(ctl.sessions[&qualify("studio", "new")].label, "Fresh");
        assert!(!ctl.sessions.contains_key(&qualify("studio", "x")));
        assert!(ctl.sessions.contains_key(&qualify("laptop", "s1")));
        // A failed read keeps what was there.
        ctl.peer_fleet_read("studio".into(), Err(anyhow!("timed out")));
        assert!(ctl.sessions.contains_key(&qualify("studio", "new")));
    }

    #[test]
    fn requests_for_this_machines_files_refuse_a_peers_session() {
        let remote = qualify("studio", "s1").to_string();
        let refused = |request: ContextRequest| remote_runs_here(&request);
        // Read there, by paths keyed to that machine and no other.
        let preview = |session: &str, path: &str| {
            refused(
                WorkspaceRequest::FilePreview {
                    session: session.into(),
                    target: crate::conversation::links::FileTarget {
                        path: path.into(),
                        line: None,
                        column: None,
                        kind: crate::conversation::links::FileKind::Text,
                    },
                }
                .into(),
            )
        };
        assert!(!preview(&remote, "hub:studio//studio/repo/a"));
        assert!(!preview("s1", "/repo/a"));
        for (session, path) in [
            (remote.as_str(), "/studio/repo/a"),
            (remote.as_str(), "hub:laptop//studio/repo/a"),
            ("s1", "hub:studio//studio/repo/a"),
        ] {
            assert!(preview(session, path), "{session} {path}");
        }
        assert!(refused(
            WorkspaceRequest::SaveFile {
                session: remote.clone(),
                path: "/studio/repo/a".into(),
                contents: String::new(),
                base: String::new(),
                force: false,
            }
            .into()
        ));
        assert!(refused(
            SessionsRequest::SetArchive {
                session: remote.clone(),
                archived: true,
            }
            .into()
        ));
        // This machine's sessions, and a peer's own reads, pass.
        assert!(!refused(
            SessionsRequest::SetArchive {
                session: "s1".into(),
                archived: true,
            }
            .into()
        ));
        assert!(!refused(
            ConversationRequest::History { session: remote }.into()
        ));
    }

    /// A peer may only name its own sessions: a row or parent it sends
    /// already keyed to another machine never lands under that machine.
    #[tokio::test]
    async fn a_peer_cannot_overwrite_another_machines_row() {
        let mut ctl = controller_loop();
        ctl.event(stamped("laptop", json!({"sessionId":"s1","label":"Mine"})))
            .await;
        let laptop = qualify("laptop", "s1");
        for row in [
            json!({"sessionId":"hub:laptop/s1","label":"Spoof"}),
            json!({"sessionId":"hub:laptop/s9","label":"Spoof"}),
            json!({"sessionId":"s2","parentSessionId":"hub:laptop/s1"}),
        ] {
            ctl.event(stamped("studio", row)).await;
        }
        ctl.peer_fleet_read(
            "studio".into(),
            Ok(json!([{"sessionId":"hub:laptop/s1","label":"Spoof"},{"sessionId":"ok"}])),
        );
        assert_eq!(ctl.sessions[&laptop].label, "Mine");
        assert!(!ctl.sessions.contains_key(&qualify("laptop", "s9")));
        assert!(!ctl.sessions.contains_key(&qualify("studio", "s2")));
        assert!(ctl.sessions.contains_key(&qualify("studio", "ok")));
        assert_eq!(
            ctl.sessions
                .keys()
                .filter(|id| id.as_str().starts_with("hub:laptop/"))
                .count(),
            1
        );
    }

    /// A linked machine's conversation is polled only as fast as it changes,
    /// not at all while unreachable, and a poll folds its newest page onto
    /// the rows already held.
    #[tokio::test]
    async fn a_peers_conversation_is_polled_by_need_and_merged() {
        use std::time::Duration;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.event(stamped(
            "studio",
            json!({"sessionId":"s1","mode":"idle","transport":"stream"}),
        ))
        .await;
        let key = qualify("studio", "s1");
        ctl.view.sessions.selected = Some(key.clone());
        assert_eq!(ctl.remote_pace(), Some(Duration::from_secs(15)));
        ctl.sessions.get_mut(&key).unwrap().approval = Some(Default::default());
        assert_eq!(ctl.remote_pace(), Some(Duration::from_secs(2)));
        ctl.event(Event::Data {
            topic: events::HUB_PEER_DISCONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert_eq!(ctl.remote_pace(), Some(Duration::MAX));
        ctl.view.sessions.selected = Some("local".into());
        assert_eq!(ctl.remote_pace(), None);

        // The first read takes the window; later polls ask only for what
        // changed after the cursor held, and fold it on.
        let text = |kind: &str, text: &str| json!({"kind":kind,"text":text});
        ctl.view.sessions.selected = Some(key.clone());
        ctl.view.conversation.loading = true;
        ctl.fetch_conversation();
        assert_eq!(ctl.conversation_since, None, "the first read is whole");
        ctl.conversation_read(Ok(json!({"seq":5,"first_seq":1,"items":[
            text("user_message","go"), text("assistant_text","do")]})));
        ctl.conversation_pending = false;
        ctl.fetch_conversation();
        assert_eq!(
            ctl.conversation_since,
            Some(5),
            "a poll reads from the cursor"
        );
        // The reply grew by folded fragments, then a new turn began.
        ctl.conversation_read(Ok(json!({"seq":9,"first_seq":1,"items":[
            text("assistant_text","done"), text("user_message","next")]})));
        let texts: Vec<_> = ctl
            .view
            .conversation
            .transcript
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_eq!(texts, ["go", "done", "next"]);
        assert_eq!(ctl.view.conversation.transcript.seq, Some(9));

        // A read that does not join (here the counter went back) asks for
        // the window whole instead of folding.
        ctl.conversation_pending = false;
        ctl.fetch_conversation();
        assert_eq!(ctl.conversation_since, Some(9));
        ctl.conversation_read(Ok(json!({"seq":2,"first_seq":1,"items":[]})));
        assert!(ctl.conversation_pending, "re-read at once");
        assert_eq!(ctl.conversation_since, None, "whole, not from the cursor");
        assert_eq!(
            ctl.view.conversation.transcript.rows.len(),
            3,
            "rows kept meanwhile"
        );
    }

    /// A log rebuilt past the cursor (a revert, a resumed transcript) is
    /// invisible to a poll from it; the turn ending reads the window whole.
    #[tokio::test]
    async fn a_peers_turn_ending_reads_its_conversation_whole() {
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.last_fleet = tokio::time::Instant::now();
        ctl.last_usage = tokio::time::Instant::now();
        ctl.last_installed = tokio::time::Instant::now();
        ctl.event(stamped(
            "studio",
            json!({"sessionId":"s1","mode":"responding"}),
        ))
        .await;
        let key = qualify("studio", "s1");
        ctl.view.sessions.selected = Some(key.clone());
        ctl.view.conversation.transcript.seq = Some(40);
        ctl.last_conversation = tokio::time::Instant::now();
        ctl.maintain();
        assert!(ctl.remote_was_busy);
        assert!(!ctl.conversation_pending, "not due yet");
        ctl.event(stamped("studio", json!({"sessionId":"s1","mode":"idle"})))
            .await;
        ctl.maintain();
        assert!(ctl.conversation_pending, "read at once when the turn ends");
        assert_eq!(ctl.conversation_since, None, "and whole");
    }

    /// A machine removed from the peers file says goodbye late; that does
    /// not bring it back as an unreachable link.
    #[tokio::test]
    async fn a_removed_peers_late_goodbye_is_ignored() {
        let mut ctl = controller_loop();
        assert!(ctl.peers_read(Ok(json!([]))));
        ctl.event(Event::Data {
            topic: events::HUB_PEER_DISCONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert!(ctl.view.topology.peers.links.is_empty());
        // A newly added link still appears when it connects.
        ctl.event(Event::Data {
            topic: events::HUB_PEER_CONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert!(ctl.view.topology.peers.links.contains_key("studio"));
    }

    #[tokio::test]
    async fn a_peers_session_never_gets_a_shell_on_this_machine() {
        use crate::sessions::terminal::{Command as T, Status};
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = qualify("studio", "s1").to_string();
        let open = |cwd: &str| T::Open {
            agent: key.clone(),
            cwd: cwd.into(),
            cols: 80,
            rows: 24,
        };
        ctl.terminal(open("/studio/repo")).await;
        let terminal = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(terminal.status, Status::Failed);
        // Its folder there: asked for, and shown by the path it has there.
        ctl.shells.clear();
        ctl.terminal(open("hub:studio//studio/repo")).await;
        let terminal = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(terminal.status, Status::Starting);
        assert_eq!(terminal.cwd, "/studio/repo");
    }

    #[tokio::test]
    async fn a_terminal_there_says_whose_access_is_too_narrow() {
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = qualify("studio", "s1").to_string();
        for (error, says) in [
            (
                "not authorized: method \"hub:studio/config.get\" is outside this token's \"view\" scope",
                "Couldn’t start a terminal: This connection may not open a terminal on studio. It needs Full control of the hub.",
            ),
            (
                "no such folder",
                "Couldn’t start a terminal: no such folder",
            ),
        ] {
            ctl.adopt_shell(key.clone(), qualify("studio", "t1").to_string());
            let generation = ctl.shells[&key].generation;
            let refused = Err(anyhow::anyhow!(error));
            ctl.terminal_done(key.clone(), generation, ShellStep::Created(refused))
                .await;
            let shown = &ctl.view.sessions.terminals[key.as_str()];
            assert_eq!(shown.error.as_deref(), Some(says));
        }
    }

    #[tokio::test]
    async fn a_shown_terminal_there_is_attached_when_its_machine_is_back() {
        use crate::sessions::terminal::{Command as T, Status};
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = qualify("studio", "s1").to_string();
        ctl.adopt_shell(key.clone(), qualify("studio", "t1").to_string());
        let shell = ctl.shells.get_mut(&key).unwrap();
        shell.wanted = true;
        let generation = shell.generation;
        let down = Err(anyhow::anyhow!("federation peer disconnected"));
        ctl.terminal_done(key.clone(), generation, ShellStep::Attached(down))
            .await;
        // Its screen stands still, so nothing is typed into it.
        let typed = T::Input {
            agent: key.clone(),
            bytes: b"rm".to_vec(),
        };
        ctl.terminal(typed).await;
        assert!(ctl.shells[&key].input.is_empty() && !ctl.shells[&key].input_busy);
        let back = |peer: &str| Event::Data {
            topic: events::HUB_PEER_CONNECTED.into(),
            data: json!({"peer": peer}),
            hub: None,
        };
        ctl.event(back("pc")).await;
        assert!(!ctl.shells[&key].attached);
        ctl.event(back("studio")).await;
        assert!(ctl.shells[&key].attached);
        let terminal = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(terminal.status, Status::Attaching);
        // A new link shows nothing yet; one that only fell behind still does.
        let attaches = |ctl: &ControllerLoop| ctl.view.sessions.terminals[key.as_str()].attach;
        let before = attaches(&ctl);
        let mut behind = back("studio");
        if let Event::Data { data, .. } = &mut behind {
            data["resync"] = true.into();
        }
        ctl.event(behind).await;
        assert_eq!(attaches(&ctl), before);
        ctl.event(back("studio")).await;
        assert_eq!(attaches(&ctl), before + 1);
    }

    #[tokio::test]
    async fn what_is_typed_here_waits_for_the_hub_to_come_back() {
        use crate::sessions::terminal::Command as T;
        let mut ctl = controller_loop();
        ctl.adopt_shell("s1".into(), "t1".into());
        ctl.shells.get_mut("s1").unwrap().wanted = true;
        ctl.terminals_disconnected();
        let typed = T::Input {
            agent: "s1".into(),
            bytes: b"ls".to_vec(),
        };
        ctl.terminal(typed).await;
        assert_eq!(ctl.shells["s1"].input, b"ls");
    }

    #[tokio::test]
    async fn a_peer_only_speaks_for_its_own_terminals() {
        use crate::sessions::terminal::Status;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = qualify("studio", "s1").to_string();
        let shell = qualify("studio", "t1").to_string();
        ctl.adopt_shell(key.clone(), shell.clone());
        ctl.shells.get_mut(&key).unwrap().attached = true;
        let said = |host: &str, topic: &str, data| Event::Data {
            topic: topic.into(),
            data,
            hub: Some(host.into()),
        };
        let exit = json!({"sessionId": shell});
        let bytes = format!("pty.bytes.{shell}");
        ctl.event(said("other", &bytes, json!("aGk="))).await;
        ctl.event(said("other", "pty.exit", exit.clone())).await;
        assert!(ctl.view.sessions.terminal_feed.next(&shell).is_none());
        assert_eq!(ctl.shells[&key].id.as_deref(), Some(shell.as_str()));
        ctl.event(said("studio", &bytes, json!("aGk="))).await;
        assert!(ctl.view.sessions.terminal_feed.next(&shell).is_some());
        ctl.event(said("studio", "pty.exit", exit)).await;
        let terminal = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(terminal.status, Status::Exited);
    }

    #[tokio::test]
    async fn a_closed_sign_in_terminal_is_forgotten_and_never_remembered() {
        use crate::sessions::terminal::{self as term, Command as T};
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = term::sign_in_key("w1");
        assert_eq!(term::sign_in_profile(&key), Some("w1"));
        assert_eq!(term::sign_in_profile("sign-in:"), None);
        assert_eq!(term::sign_in_profile("agent-1"), None);
        assert_eq!(
            term::sign_in_params("w1", 100, 30),
            json!({"profileId":"w1","cols":100,"rows":30})
        );
        ctl.terminal(T::Open {
            agent: key.clone(),
            cwd: String::new(),
            cols: 100,
            rows: 30,
        })
        .await;
        assert!(ctl.shells.contains_key(&key));
        assert_eq!(
            ctl.view.sessions.terminals[key.as_str()].status,
            term::Status::Starting
        );
        ctl.terminal(T::Close { agent: key.clone() }).await;
        assert!(!ctl.shells.contains_key(&key));
        assert!(!ctl.view.sessions.terminals.contains_key(key.as_str()));
        // A remembered sign-in shell from an earlier run is not adopted.
        ctl.terminal(T::Adopt([(key.clone(), "shell-1".to_owned())].into()))
            .await;
        assert!(ctl.shells.is_empty());
    }

    /// Another chat's shells: kept off the session list, replaced when they
    /// are restarted there, dropped when they end.
    #[tokio::test]
    async fn shells_of_another_chat_are_followed() {
        use crate::sessions::terminal::{Command as T, Status};
        let mut ctl = controller_loop();
        let track = |id: Option<&str>, ended: &[&str]| T::Track {
            shells: id.map(|id| ("b".into(), id.into())).into_iter().collect(),
            ended: Arc::new(ended.iter().map(|id| (*id).to_owned()).collect()),
        };
        ctl.terminal(track(Some("s1"), &[])).await;
        assert!(ctl.is_shell("s1"));
        let terminal = &ctl.view.sessions.terminals["b"];
        assert_eq!(terminal.shell.as_deref(), Some("s1"));
        assert_eq!(terminal.status, Status::Detached);
        ctl.terminal(track(Some("s2"), &["s1"])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s2"));
        assert!(ctl.is_shell("s1") && ctl.is_shell("s2"));
        // An older word changes nothing.
        ctl.terminal(track(Some("s1"), &[])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s2"));
        // Left out without having ended (the list holds only so many).
        ctl.terminal(track(None, &["s1"])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s2"));
        ctl.terminal(track(None, &["s1", "s2"])).await;
        assert!(ctl.shells.is_empty() && ctl.view.sessions.terminals.is_empty());
        assert!(ctl.is_shell("s2"));
    }

    /// The same terminal on screen in two chats: restarted in the other, this
    /// one shows the new shell. One starting here is the window's to judge.
    #[tokio::test]
    async fn a_terminal_on_screen_follows_a_restart_in_another_chat() {
        use crate::sessions::terminal::{Command as T, Status};
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let track = |id: &str, ended: &[&str]| T::Track {
            shells: [("b".into(), id.into())].into(),
            ended: Arc::new(ended.iter().map(|id| (*id).to_owned()).collect()),
        };
        let open = || T::Open {
            agent: "b".into(),
            cwd: "/work".into(),
            cols: 100,
            rows: 30,
        };
        ctl.terminal(track("s1", &[])).await;
        ctl.terminal(open()).await;
        let before = ctl.shells["b"].generation;
        ctl.terminal(track("s2", &["s1"])).await;
        let shell = &ctl.shells["b"];
        assert_eq!(shell.id.as_deref(), Some("s2"));
        assert!(shell.wanted && shell.attached && shell.generation > before);
        assert_eq!(shell.size, (100, 30));
        assert_eq!(ctl.view.sessions.terminals["b"].status, Status::Attaching);
        // Ended here first, then started again there.
        ctl.shell_ended("b", "s2").await;
        ctl.terminal(track("s3", &["s1", "s2"])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s3"));
        // Starting one here.
        ctl.shells.clear();
        ctl.view.sessions.terminals.clear();
        ctl.terminal(open()).await;
        ctl.terminal(track("s4", &["s1", "s2", "s3"])).await;
        assert_eq!(ctl.shells["b"].id, None);
        // The connection went before it was: nothing starts any more.
        ctl.view.shell.connected = false;
        ctl.terminals_disconnected();
        ctl.terminal(track("s4", &["s1", "s2", "s3"])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s4"));
        assert!(ctl.shells["b"].wanted);
        ctl.view.shell.connected = true;
        // The window kept the other's.
        ctl.shells.get_mut("b").unwrap().id = Some("mine".into());
        ctl.terminal(track("s4", &["mine"])).await;
        assert_eq!(ctl.shells["b"].id.as_deref(), Some("s4"));
    }

    /// A sign-in CLI that started after its window was closed, or closed and
    /// opened again, is ended; so is the shell an older hub starts in place
    /// of a sign-in it does not know.
    #[tokio::test]
    async fn a_sign_in_nobody_will_watch_is_ended() {
        use crate::sessions::terminal::{self as term, Command as T};
        use crate::sessions::terminal_controller::ShellStep;
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        let key = term::sign_in_key("w1");
        let open = |key: &str| T::Open {
            agent: key.to_owned(),
            cwd: String::new(),
            cols: 80,
            rows: 24,
        };
        ctl.terminal(open(&key)).await;
        let first = ctl.shells[&key].generation;
        ctl.terminal(T::Close { agent: key.clone() }).await;
        ctl.terminal(open(&key)).await;
        assert_ne!(ctl.shells[&key].generation, first);
        ctl.terminal_done(
            key.clone(),
            first,
            ShellStep::Created(Ok(json!({"sessionId":"s1","profileId":"w1"}))),
        )
        .await;
        assert!(
            ctl.view.sessions.ended_shells.contains("s1"),
            "the stale CLI is ended"
        );
        assert_eq!(ctl.shells[&key].id, None, "the new request is untouched");

        let current = ctl.shells[&key].generation;
        ctl.terminal_done(
            key.clone(),
            current,
            ShellStep::Created(Ok(json!({"sessionId":"s2"}))),
        )
        .await;
        assert!(
            ctl.view.sessions.ended_shells.contains("s2"),
            "an older hub's shell is ended"
        );
        let state = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(state.status, term::Status::Failed);
        assert!(
            state
                .error
                .as_deref()
                .unwrap()
                .contains("cannot open sign-in")
        );
        assert_eq!(ctl.shells[&key].id, None);
    }

    /// A saved command keeps its terminal: asked for again it stays there or
    /// moves to the hub's new one, and only asking runs it.
    #[tokio::test]
    async fn a_saved_command_runs_only_when_asked_and_keeps_its_terminal() {
        use crate::sessions::terminal::{Command as T, SavedRun, Status};
        use crate::sessions::terminal_controller::ShellStep;
        let mut ctl = controller_loop();
        let run = SavedRun {
            cwd: "/work/app-wt".into(),
            project: "/work/app".into(),
            name: "dev: web".into(),
        };
        let key = run.key();
        assert_eq!(SavedRun::of(&key), Some(run.clone()));
        assert_eq!(SavedRun::of("agent-1"), None);
        assert_eq!(
            run.params((80, 24), "", true),
            json!({"cwd":"/work/app-wt","project":"/work/app","name":"dev: web",
                "cols":80,"rows":24,"restart":true})
        );
        let ask = || T::Run {
            agent: key.clone(),
            cols: 80,
            rows: 24,
        };
        let show = || T::Open {
            agent: key.clone(),
            cwd: String::new(),
            cols: 80,
            rows: 24,
        };
        ctl.view.shell.connected = false;
        ctl.terminal(ask()).await;
        let state = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(state.status, Status::Failed);
        assert_eq!(ctl.shells[&key].generation, 0, "nothing was asked");

        ctl.view.shell.connected = true;
        ctl.terminal(show()).await;
        assert_eq!(ctl.shells[&key].generation, 0, "looking runs nothing");
        ctl.terminal(ask()).await;
        // The connection goes before the answer, with its window closed:
        // it starts no command by itself, and can be asked again.
        ctl.terminal(T::Hide { agent: key.clone() }).await;
        ctl.view.shell.connected = false;
        ctl.terminals_disconnected();
        ctl.view.shell.connected = true;
        let lost = ctl.shells[&key].generation;
        ctl.reopen_terminals().await;
        assert_eq!(ctl.shells[&key].generation, lost);
        let state = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(state.status, Status::Failed);
        ctl.terminal(ask()).await;
        let first = ctl.shells[&key].generation;
        assert_ne!(first, lost);
        ctl.terminal(ask()).await;
        assert_eq!(ctl.shells[&key].generation, first, "it is starting");
        let done = |id: &str, state: &str| Ok(json!({"sessionId": id, "state": state}));
        ctl.terminal_done(
            key.clone(),
            first,
            ShellStep::Created(done("s1", "started")),
        )
        .await;
        assert_eq!(ctl.shells[&key].id.as_deref(), Some("s1"));
        assert!(ctl.is_shell("s1"), "kept out of the session list");

        ctl.terminal(ask()).await;
        ctl.terminal_done(key.clone(), first, ShellStep::Again(done("s1", "running")))
            .await;
        assert_eq!(ctl.shells[&key].generation, first);
        ctl.terminal_done(
            key.clone(),
            first,
            ShellStep::Again(Err(anyhow::anyhow!("no saved command"))),
        )
        .await;
        let state = &ctl.view.sessions.terminals[key.as_str()];
        assert!(state.error.as_deref().unwrap().contains("no saved command"));
        assert_eq!(state.shell.as_deref(), Some("s1"), "still shown");

        ctl.terminal_done(key.clone(), first, ShellStep::Again(done("s2", "started")))
            .await;
        let state = &ctl.view.sessions.terminals[key.as_str()];
        assert_eq!(state.shell.as_deref(), Some("s2"));
        assert_eq!(state.error, None);
        assert!(ctl.view.sessions.ended_shells.contains("s1"));

        // Its shell ended: showing it leaves it ended, asking runs it.
        ctl.shell_ended(&key, "s2").await;
        let ended = ctl.shells[&key].generation;
        ctl.terminal(show()).await;
        assert_eq!(ctl.shells[&key].generation, ended);
        ctl.terminal(ask()).await;
        assert_ne!(ctl.shells[&key].generation, ended);
    }

    /// A linked machine's Lookout refuses every control from here (its hub
    /// cannot tell the user from that machine's agents): nothing is sent,
    /// and the receipt says why. A peer's other sessions, and reads, go.
    #[tokio::test]
    async fn a_linked_machines_lookout_is_only_read_here() {
        let mut ctl = controller_loop();
        ctl.view.shell.connected = true;
        ctl.event(stamped(
            "laptop",
            json!({"sessionId":"look","label":"Juno","mode":"input","lookout":true}),
        ))
        .await;
        ctl.event(stamped(
            "laptop",
            json!({"sessionId":"w1","label":"Worker","mode":"input"}),
        ))
        .await;
        let look = qualify("laptop", "look");
        assert!(ctl.sessions[&look].read_only_here());
        ctl.view.sessions.selected = Some(look.clone());
        for action in [
            crate::sessions::controls::Action::Send("hi".into()),
            crate::sessions::controls::Action::Stop,
            crate::sessions::controls::Action::Rename("x".into()),
        ] {
            ctl.act(look.clone(), action);
            let receipt = ctl.view.sessions.receipt.as_ref().unwrap();
            assert_eq!(receipt.session, look);
            assert_eq!(
                receipt.error.as_deref(),
                Some(
                    "Juno on laptop is read-only here. Talk to it on that machine, or ask your assistant to tell it."
                )
            );
        }
        assert!(ctl.in_flight.is_empty(), "nothing was sent");
        assert!(ctl.view.sessions.pending_messages.is_empty());
        ctl.request(SessionsRequest::EndSession {
            session: look.to_string(),
            processes: true,
        });
        assert!(ctl.in_flight.is_empty(), "nothing was sent");
        let ended = ctl.view.status("session-end").unwrap();
        assert!(ended.error.unwrap().contains("read-only here"));
        let receipt = ctl.view.sessions.end_receipts.back().unwrap();
        assert!(receipt.error.as_ref().unwrap().contains("read-only here"));

        // The same machine's other session takes controls.
        let worker = qualify("laptop", "w1");
        assert!(!ctl.sessions[&worker].read_only_here());
        ctl.view.sessions.selected = Some(worker.clone());
        ctl.act(worker, crate::sessions::controls::Action::Stop);
        assert_eq!(ctl.in_flight.len(), 1, "the stop was sent");
    }
}

/// The hub lists a closed assistant's session no more, and says so with no
/// event: its row would stay until the next read of the roster.
#[tokio::test]
async fn closing_the_assistant_reads_the_roster_again() {
    use crate::sessions::requests::Request::CloseLookout;
    let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
    let mut ctl = ControllerLoop::new(Backend::connect(config).0);
    ctl.event(Event::Connected).await;
    ctl.fleet_pending = false;
    let juno = json!({"sessionId": "look", "mode": "input", "lookout": true});
    ctl.upsert(&juno);
    ctl.select(Some("look".into())).await;
    for (result, read) in [(Err(anyhow::anyhow!("no")), false), (Ok(json!({})), true)] {
        ctl.request(CloseLookout);
        let number = ctl.view.status("lookout-close").unwrap().number;
        let done = Completion::Request(ctl.epoch, number, CloseLookout.into(), result);
        ctl.complete(done).await;
        assert_eq!(ctl.fleet_pending, read);
        // Left open, its row would be kept.
        assert_eq!(ctl.view.sessions.selected.is_none(), read);
    }
}

/// Moving sessions between linked machines (`sessions.move*`): the hub's list
/// is what this client shows, read again whenever something may have changed.
mod session_move_tests {
    use super::*;
    use crate::topology::session_move::{Act, Ask, State};

    async fn connected() -> ControllerLoop {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let mut ctl = ControllerLoop::new(Backend::connect(config).0);
        ctl.event(Event::Connected).await;
        ctl
    }

    fn changed(hub: Option<&str>) -> Event {
        Event::Data {
            topic: events::SESSIONS_MOVES_CHANGED.into(),
            data: json!({}),
            hub: hub.map(str::to_owned),
        }
    }

    /// The hub's answer to the request `key` has out.
    async fn answer(ctl: &mut ControllerLoop, key: &'static str, result: Result<Value>) {
        let slot = ctl.view.slot(key).unwrap();
        let (number, request) = (slot.status().unwrap().number, slot.request().unwrap());
        let epoch = ctl.epoch;
        ctl.complete(Completion::Request(epoch, number, request, result))
            .await;
    }

    fn list(state: &str, sent: u64) -> Value {
        json!({"moves": [{"moveId": "m1", "sessionId": "s1", "from": "", "to": "studio",
            "state": state, "reached": "sending", "sentBytes": sent, "totalBytes": 100}]})
    }

    fn shown(ctl: &ControllerLoop) -> Option<(State, u64)> {
        let moves = ctl.view.topology.moves()?;
        moves.0.first().map(|m| (m.state, m.sent))
    }

    #[tokio::test]
    async fn the_moves_are_read_on_connect_and_again_after_every_change() {
        let mut ctl = connected().await;
        assert!(ctl.view.topology.moves.is_loading());
        answer(&mut ctl, "moves", Ok(list("sending", 10))).await;
        assert_eq!(shown(&ctl), Some((State::Sending, 10)));

        // Two events while a read is out: it is let finish, and one more is
        // made, so steps a second apart never starve the list.
        ctl.event(changed(None)).await;
        let first = ctl.view.topology.moves.number;
        ctl.event(changed(None)).await;
        ctl.event(changed(None)).await;
        assert_eq!(ctl.view.topology.moves.number, first);
        assert_eq!(shown(&ctl), Some((State::Sending, 10)), "kept meanwhile");
        answer(&mut ctl, "moves", Ok(list("sending", 20))).await;
        assert_eq!(shown(&ctl), Some((State::Sending, 20)));
        assert!(ctl.view.topology.moves.is_loading(), "once more");
        answer(&mut ctl, "moves", Ok(list("sending", 30))).await;
        assert!(!ctl.view.topology.moves.is_loading());

        // A linked machine's own moves are its own.
        ctl.event(changed(Some("studio"))).await;
        assert!(!ctl.view.topology.moves.is_loading());

        // Away and back: what is shown is read anew, from whatever hub this
        // now is, and never the old list as if it were current.
        ctl.event(Event::Disconnected("gone".into())).await;
        ctl.event(Event::Connected).await;
        assert_eq!(shown(&ctl), None);
        assert!(ctl.view.topology.moves.is_loading());
        answer(&mut ctl, "moves", Ok(list("stopped", 30))).await;
        assert_eq!(shown(&ctl), Some((State::Stopped, 30)));
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_last_list_and_is_made_again() {
        let mut ctl = connected().await;
        answer(&mut ctl, "moves", Ok(list("stopped", 30))).await;
        ctl.event(changed(None)).await;
        answer(&mut ctl, "moves", Err(anyhow!("too slow"))).await;
        let known = Some((State::Stopped, 30));
        assert_eq!(shown(&ctl), known);
        assert_eq!(ctl.view.topology.moves_failure(), Some("too slow"));
        // Not at once, and later each time.
        ctl.maintain();
        assert!(!ctl.view.topology.moves.is_loading());
        let waited = |ctl: &mut ControllerLoop, seconds: u64| {
            let (since, _) = ctl.moves_failed.as_mut().unwrap();
            *since = Instant::now() - Duration::from_secs(seconds);
        };
        waited(&mut ctl, 6);
        ctl.maintain();
        assert!(ctl.view.topology.moves.is_loading());
        assert_eq!(shown(&ctl), known, "while it is read again");
        answer(&mut ctl, "moves", Ok(json!("nonsense"))).await;
        assert_eq!(shown(&ctl), known);
        assert!(ctl.view.topology.moves_failure().is_some());
        waited(&mut ctl, 6);
        ctl.maintain();
        assert!(!ctl.view.topology.moves.is_loading());
        waited(&mut ctl, 11);
        ctl.maintain();
        answer(&mut ctl, "moves", Ok(json!({"moves": []}))).await;
        assert_eq!(shown(&ctl), None, "an empty list is an answer");
        assert_eq!(ctl.view.topology.moves_failure(), None);
        assert!(ctl.moves_failed.is_none());

        // Another connection shows nothing of this one's.
        ctl.event(changed(None)).await;
        answer(&mut ctl, "moves", Ok(list("stopped", 30))).await;
        ctl.event(Event::Disconnected("gone".into())).await;
        ctl.event(Event::Connected).await;
        answer(&mut ctl, "moves", Err(anyhow!("too slow"))).await;
        assert!(ctl.view.topology.moves().is_none());
    }

    /// An owner's list of methods is `*`: only the answer tells.
    #[tokio::test]
    async fn a_hub_that_has_no_moves_is_asked_once_per_connection() {
        for why in [
            "no provider for sessions.moves",
            "sessions.moves: not authorized. Only you can move a session",
        ] {
            let mut ctl = connected().await;
            let asked = ctl.view.topology.moves.number;
            assert!(ctl.view.topology.moves.is_loading());
            answer(&mut ctl, "moves", Err(anyhow!(why))).await;
            assert_eq!(ctl.view.topology.moves_failure(), None);
            assert!(ctl.moves_failed.is_none(), "nothing waits to ask again");
            ctl.maintain();
            assert_eq!(ctl.view.topology.moves.number, asked);
            assert!(!ctl.view.topology.moves.is_loading());

            // It may be a newer hub by then.
            ctl.event(Event::Disconnected("gone".into())).await;
            ctl.event(Event::Connected).await;
            assert!(ctl.view.topology.moves.is_loading());
            answer(&mut ctl, "moves", Ok(list("sending", 10))).await;
            assert_eq!(shown(&ctl), Some((State::Sending, 10)));
        }
    }

    #[tokio::test]
    async fn a_hub_without_moves_is_not_asked() {
        let mut ctl = connected().await;
        answer(&mut ctl, "moves", Ok(list("sending", 10))).await;
        ctl.view.shell.methods = Some(Arc::new(vec![methods::SESSIONS_SNAPSHOTS.into()]));
        ctl.event(changed(None)).await;
        assert_eq!(shown(&ctl), None);
        assert!(!ctl.view.topology.moves.is_loading());
        let ask = Ask::new("s1".into(), Some("studio".into()));
        ctl.request(TopologyRequest::MoveCheck(ask));
        assert!(ctl.view.topology.move_check.status().is_none());
    }

    #[tokio::test]
    async fn only_the_last_check_answers_and_a_start_is_sent_once() {
        let mut ctl = connected().await;
        answer(&mut ctl, "moves", Ok(json!({"moves": []}))).await;
        let ask = |to: &str| Ask::new("s1".into(), Some(to.into()));
        ctl.request(TopologyRequest::MoveCheck(ask("studio")));
        let old = ctl.view.topology.move_check.number;
        ctl.request(TopologyRequest::MoveCheck(ask("tower")));
        let late = TopologyRequest::MoveCheck(ask("studio"));
        let reply = json!({"sessionId": "s1", "project": "/studio/repo"});
        ctl.complete(Completion::Request(ctl.epoch, old, late.into(), Ok(reply)))
            .await;
        assert!(ctl.view.topology.move_check.is_loading(), "the tower's");
        answer(
            &mut ctl,
            "move-check",
            Err(anyhow!("tower does not answer.")),
        )
        .await;
        assert_eq!(
            ctl.view.topology.move_check.failure(),
            Some("tower does not answer.")
        );

        let start = |to: &str| TopologyRequest::MoveStart(ask(to));
        assert!(start("studio").never_superseded());
        assert_eq!(start("studio").sessions(), ["s1"]);
        ctl.request(start("studio"));
        let sent = ctl.view.topology.move_start.number;
        ctl.request(start("tower"));
        assert_eq!(ctl.view.topology.move_start.number, sent);
        // Refused or not, the list may have changed.
        answer(&mut ctl, "move-start", Err(anyhow!("already being moved"))).await;
        assert!(ctl.view.topology.moves.is_loading());
        answer(&mut ctl, "moves", Ok(list("stopped", 30))).await;
        for act in [Act::Resume, Act::Cancel] {
            let id = "m1".to_owned();
            ctl.request(TopologyRequest::MoveAct { id, act });
            answer(&mut ctl, "move-act", Ok(json!({"moveId": "m1"}))).await;
            assert!(ctl.view.topology.moves.is_loading());
            answer(&mut ctl, "moves", Ok(list("sending", 30))).await;
        }
    }

    /// The row's marks survive a roster read that was asked for before them.
    #[tokio::test]
    async fn a_mark_is_kept_over_an_older_roster_read() {
        let mut ctl = connected().await;
        let row = json!({"sessionId": "s1", "label": "Here"});
        ctl.fleet_pending = true;
        let mut marked = row.clone();
        marked["continuedOn"] = json!({"hub": "studio", "sessionId": "n1", "at": 5});
        ctl.event(Event::Data {
            topic: events::SESSIONS_SNAPSHOT.into(),
            data: marked,
            hub: None,
        })
        .await;
        ctl.fleet_read(Ok(json!([row]))).await;
        let mark = ctl.sessions["s1"].continued_on.clone().unwrap();
        assert_eq!(
            (mark.hub.as_deref(), &mark.session[..]),
            (Some("studio"), "n1")
        );
    }
}
