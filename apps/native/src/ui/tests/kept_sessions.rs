//! Paused and Starting come from the hub. A stopped session the hub's shared
//! open set (`sessionOpen`) lists, without an `ended` mark, is paused and
//! picks back up from its composer. A row the hub marks `starting` (or still
//! in `unknown`) reads Starting. This device keeps no list of its own.
use super::*;

fn fleet(sessions: Vec<Session>, selected: &str) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    view.sessions.roster = Arc::new(sessions);
    view.sessions.set_open(Some(open_set(&["a"], &[])));
    view
}

fn open_set(open: &[&str], ended: &[&str]) -> wks_native::sessions::sets::OpenSet {
    let ids = |ids: &[&str]| {
        ids.iter()
            .map(|id| (id.to_string(), serde_json::json!(1)))
            .collect::<serde_json::Map<_, _>>()
    };
    wks_native::wire::dto::session_sets::open_set(
        &serde_json::json!({"version":1,"open":ids(open),"ended":ids(ended)}),
    )
    .unwrap()
}

fn session(id: &str, state: &str) -> Session {
    Session {
        id: id.into(),
        label: id.to_uppercase(),
        mode: Some(state.into()),
        provider: "claude".into(),
        cwd: "/work/project".into(),
        model: "sonnet".into(),
        permission_mode: "acceptEdits".into(),
        ..Default::default()
    }
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

#[gpui::test]
fn paused_and_ended_follow_the_hub_open_set(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let sessions = vec![
        session("a", "stopped"),
        session("b", "stopped"),
        session("c", "stopped"),
        session("d", "input"),
    ];
    // `a` stopped while open (the app closed): Paused. `b` is open but the
    // hub saw it end on purpose: Ended, still listed. `c` is not open.
    let mut view = fleet(sessions.clone(), "a");
    view.sessions
        .set_open(Some(open_set(&["a", "b", "d"], &["b"])));
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        let p = this.palette();
        let [a, b, c, d] = &this.view.sessions.roster[..] else {
            panic!("four sessions")
        };
        assert!(this.paused(a));
        assert_eq!(this.status_of(a, p).0, "Paused");
        assert!(!this.paused(b));
        assert_eq!(this.status_of(b, p).0, "Ended");
        assert!(!this.paused(c));
        assert_eq!(this.status_of(c, p).0, "Ended");
        assert!(!this.paused(d), "a live session is never paused");
        assert_eq!(this.status_of(d, p).0, "Idle");
    });

    // A hub without the shared open set (or before its first read) pauses
    // nothing; there is no local fallback list.
    let mut view = fleet(sessions, "a");
    view.sessions.set_open(None);
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert!(this.view.sessions.roster.iter().all(|s| !this.paused(s)));
    });
}

#[gpui::test]
fn starting_rows_read_starting(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let unknown = session("a", "unknown");
    let mut marked = session("b", "");
    marked.merge(&serde_json::json!({"sessionId":"b","mode":"unknown","starting":true}));
    let mut ready = session("c", "");
    ready.merge(&serde_json::json!({"sessionId":"c","mode":"unknown","starting":true}));
    ready.merge(&serde_json::json!({"sessionId":"c","mode":"input"}));
    show(
        &workspace,
        &mut visual,
        fleet(vec![unknown, marked, ready], "a"),
    );
    workspace.read_with(&visual, |this, _| {
        let p = this.palette();
        let [a, b, c] = &this.view.sessions.roster[..] else {
            panic!("three sessions")
        };
        assert!(a.starting() && !a.stopped());
        assert_eq!(this.status_of(a, p).0, "Starting");
        assert!(b.starting());
        assert_eq!(this.status_of(b, p).0, "Starting");
        assert!(!c.starting(), "a state without the mark leaves starting");
        assert_eq!(this.status_of(c, p).0, "Idle");
    });
}

#[gpui::test]
fn sending_from_a_paused_session_resumes_it_with_the_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(fleet(vec![session("a", "stopped")], "a")),
                window,
                cx,
            );
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
        })
    });
    visual.run_until_parked();
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx)));
    visual.run_until_parked();
    let request = std::iter::from_fn(|| commands.try_effect().ok())
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            Command::Act { .. } => panic!("a paused session must not be sent to as ended"),
            _ => None,
        })
        .expect("send resumes the session");
    assert_eq!(request.resume_session_id.as_deref(), Some("a"));
    assert_eq!(request.message, "carry on");
    assert_eq!(request.provider, "claude");
    assert_eq!(request.cwd, "/work/project");
    assert_eq!(request.model, "sonnet");
    assert_eq!(
        request.permission,
        wks_native::launch::Permission::AcceptEdits
    );
    // The message leaves the composer at once: it is on its way, and the
    // controller shows it as the user's bubble under the transcript.
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.resuming.as_deref(), Some("a"));
        assert_eq!(this.composer.read(cx).value(), "");
        assert_eq!(this.resume_draft.as_deref(), Some("carry on"));
        assert!(this.spawn_wait.pending(), "timed until its receipt");
    });
    // What the controller publishes before the hub answers: the row reads
    // Starting and the message waits as a bubble.
    let starting = || {
        let mut row = session("a", "unknown");
        row.starting_flag = true;
        let mut view = fleet(vec![row], "a");
        view.launch.creating = true;
        view.sessions
            .pending_messages
            .push(wks_native::controller::PendingMessage {
                number: 1,
                session: "a".into(),
                text: "carry on".into(),
                steered: false,
                now: false,
                queued: false,
                accepted: false,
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
            });
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(starting()), window, cx);
            assert_eq!(
                this.status_of(&this.view.sessions.roster[0], this.palette())
                    .0,
                "Starting"
            );
            // The next message waits for the agent: it is neither a second
            // resume nor a send to a session that is not up yet.
            this.composer
                .update(cx, |input, cx| input.set_value("and then", window, cx));
            this.send(&SendMessage, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("pending-message").is_some(),
        "the resumed message shows as the user's bubble"
    );
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok())
            .all(|c| !matches!(c, Command::Create(_) | Command::Act { .. })),
        "nothing is sent while the resume is out"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = fleet(vec![session("a", "responding")], "a");
            view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("a".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.resuming.is_none() && this.resume_draft.is_none());
        assert!(!this.spawn_wait.pending());
        assert_eq!(
            this.composer.read(cx).value(),
            "and then",
            "what was typed since stays"
        );
        assert!(!this.paused(&this.view.sessions.roster[0]));
    });
}

/// A refused resume gives the draft back ahead of anything typed since,
/// and to the right conversation when the user has moved on.
#[gpui::test]
fn a_refused_resume_restores_the_draft_where_it_was_written(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let refused = |selected: &str| {
        let mut view = fleet(
            vec![session("a", "stopped"), session("b", "input")],
            selected,
        );
        view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: 1,
            session: None,
            error: Some("provider unavailable".into()),
            unsent_message: None,
        });
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let paused = fleet(vec![session("a", "stopped"), session("b", "input")], "a");
            this.update_view(Arc::new(paused), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
            this.send(&SendMessage, window, cx);
            assert_eq!(this.composer.read(cx).value(), "");
            this.composer.update(cx, |input, cx| {
                input.set_value("one more thing", window, cx)
            });
            this.update_view(Arc::new(refused("a")), window, cx);
            assert_eq!(this.composer.read(cx).value(), "carry on\none more thing");
            assert!(this.extras.notice.contains("provider unavailable"));
        })
    });
    // Again, but the user opens another conversation before the refusal.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.last_spawn_receipt = 0;
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
            this.send(&SendMessage, window, cx);
            let other = fleet(vec![session("a", "stopped"), session("b", "input")], "b");
            this.update_view(Arc::new(other), window, cx);
            this.update_view(Arc::new(refused("b")), window, cx);
            assert_eq!(this.composer.read(cx).value(), "", "not the open one's");
            assert_eq!(this.drafts.get("a").map(String::as_str), Some("carry on"));
        })
    });
}

/// A resume the hub took without queueing its message returns the draft
/// like a refusal does: ahead of what was typed since, never over it.
#[gpui::test]
fn an_accepted_resume_whose_message_was_not_queued_keeps_what_was_typed_since(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(fleet(vec![session("a", "stopped")], "a")),
                window,
                cx,
            );
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
            this.send(&SendMessage, window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("and then", window, cx));
            let mut view = fleet(vec![session("a", "input")], "a");
            view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("a".into()),
                error: None,
                unsent_message: Some("carry on".into()),
            });
            this.update_view(Arc::new(view), window, cx);
            assert_eq!(this.composer.read(cx).value(), "carry on\nand then");
        })
    });
}

#[gpui::test]
fn history_resume_opens_the_transcript_and_the_next_message_resumes(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // "b" ended on purpose: not paused, so only History's Resume reopens it.
    let mut view = fleet(vec![session("a", "stopped"), session("b", "stopped")], "a");
    view.sessions.set_open(Some(open_set(&["a", "b"], &["b"])));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx);
            let old = this.view.sessions.roster[1].clone();
            assert!(!this.resumable(&old));
            this.open_to_resume(&old, window, cx);
            assert!(!this.new_session, "no New Agent form");
            assert_eq!(this.screen, Screen::Conversation);
        })
    });
    let selected = std::iter::from_fn(|| commands.try_effect().ok())
        .any(|c| matches!(c, Command::Select(id) if id == "b"));
    assert!(selected, "the transcript is requested at once");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            view.sessions.selected = Some("b".into());
            this.update_view(Arc::new(view), window, cx);
            assert!(this.resumable(&this.view.sessions.roster[1]));
            this.composer
                .update(cx, |input, cx| input.set_value("pick up", window, cx));
            this.send(&SendMessage, window, cx);
        })
    });
    let request = std::iter::from_fn(|| commands.try_effect().ok())
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("send resumes the session");
    assert_eq!(request.resume_session_id.as_deref(), Some("b"));
    assert_eq!(request.message, "pick up");
}

#[gpui::test]
fn a_failed_resume_keeps_the_draft_and_says_why(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(fleet(vec![session("a", "stopped")], "a")),
                window,
                cx,
            );
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
            this.send(&SendMessage, window, cx);
            let mut view = fleet(vec![session("a", "stopped")], "a");
            view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: None,
                error: Some("provider unavailable".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.extras.notice.contains("provider unavailable"));
        assert_eq!(this.composer.read(cx).value(), "carry on");
        assert!(
            this.paused(&this.view.sessions.roster[0]),
            "still paused, still resumable"
        );
    });
}

#[gpui::test]
fn resuming_a_paused_claude_auto_session_keeps_auto_mode(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut paused = session("a", "stopped");
            paused.permission_mode = "auto".into();
            this.update_view(Arc::new(fleet(vec![paused], "a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
        })
    });
    visual.run_until_parked();
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx)));
    visual.run_until_parked();
    let request = std::iter::from_fn(|| commands.try_effect().ok())
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("send resumes the session");
    assert_eq!(request.provider, "claude");
    assert_eq!(request.permission, wks_native::launch::Permission::Auto);
    assert_eq!(request.params().unwrap()["permissionMode"], "auto");
}

/// The conversation of the selected session, read: `texts` as agent rows.
fn read_conversation(view: &mut View, texts: &[&str]) {
    let transcript = &mut view.conversation.transcript;
    transcript.seq = Some(texts.len() as u64);
    for text in texts {
        transcript
            .rows
            .push_back(Arc::new(wks_native::conversation::transcript::Row {
                role: "Assistant".into(),
                text: (*text).into(),
                ..Default::default()
            }));
    }
}

/// A session ended on purpose (the hub's `sessions.signal` SIGTERM marks
/// it ended in the open set) still reads Ended, but with its conversation
/// on screen the composer's message resumes it, as History's Resume would:
/// Ctrl+Enter no longer does nothing.
#[gpui::test]
fn an_ended_session_with_a_conversation_resumes_from_its_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("b", "stopped")], "b");
    view.sessions.set_open(Some(open_set(&["b"], &["b"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        let b = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(b, this.palette()).0, "Ended");
        assert!(this.resumable(b));
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value("one more thing", window, cx)
            });
            this.send(&SendMessage, window, cx);
        })
    });
    let request = std::iter::from_fn(|| commands.try_effect().ok())
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            Command::Act { .. } => panic!("an ended session is resumed, not sent to"),
            _ => None,
        })
        .expect("send resumes the session");
    assert_eq!(request.resume_session_id.as_deref(), Some("b"));
    assert_eq!(request.message, "one more thing");
}

/// A session started with no message and stopped when the app closed is
/// Paused in the hub's open set, but has no conversation: Claude refuses
/// to `--resume` it. Once its empty conversation is read the list and the
/// pane agree it Ended, and the composer says why rather than sending.
/// Until it is read it reads Paused in both.
#[gpui::test]
fn a_session_with_no_conversation_reads_ended_in_the_list_and_the_pane(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let sessions = vec![session("a", "stopped"), session("z", "input")];
    // Not read yet: Paused, and the pane says so.
    let mut view = fleet(sessions.clone(), "a");
    view.conversation.loading = true;
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        let a = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(a, this.palette()).0, "Paused");
    });
    let view = fleet(sessions.clone(), "a");
    show(&workspace, &mut visual, view.clone());
    assert!(visual.debug_bounds("state-session-paused").is_some());
    // Read, and empty.
    let mut read = view;
    read_conversation(&mut read, &[]);
    show(&workspace, &mut visual, read);
    assert!(visual.debug_bounds("state-session-ended").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let a = this.view.sessions.roster[0].clone();
            assert_eq!(this.status_of(&a, this.palette()).0, "Ended");
            assert!(!this.paused(&a) && !this.resumable(&a));
            this.composer
                .update(cx, |input, cx| input.set_value("hello", window, cx));
            this.send(&SendMessage, window, cx);
            assert!(this.extras.notice.contains("nothing to resume"));
            assert_eq!(this.composer.read(cx).value(), "hello", "the draft stays");
        })
    });
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok())
            .all(|c| !matches!(c, Command::Create(_) | Command::Act { .. })),
        "nothing is sent or launched"
    );
    // Left for another session, the list still says Ended.
    show(&workspace, &mut visual, fleet(sessions, "z"));
    workspace.read_with(&visual, |this, _| {
        let a = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(a, this.palette()).0, "Ended");
    });
}

/// A paused session whose conversation is not on screen yet: the pane says
/// Paused like the list, not "has ended".
#[gpui::test]
fn a_paused_sessions_pane_says_paused(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(
        &workspace,
        &mut visual,
        fleet(vec![session("a", "stopped")], "a"),
    );
    assert!(visual.debug_bounds("state-session-paused").is_some());
    assert!(visual.debug_bounds("state-session-ended").is_none());
}
