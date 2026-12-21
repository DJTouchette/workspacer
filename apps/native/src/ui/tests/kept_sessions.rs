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

/// The refusal a send to an ended session comes back with, as the hub
/// passes the engine's answer on.
const ENDED: &str = r#"message delivery rejected: daemon returned 409 Conflict: {"error":"session has ended and cannot accept chat input","expected":"input","mode":"stopped"}"#;

/// The receipt of a send of `text` to `session`, refused with `error`.
fn refused(view: &View, number: u64, session: &str, text: &str, error: &str) -> View {
    let mut view = view.clone();
    view.sessions.receipt = Some(wks_native::sessions::state::ActionReceipt {
        number,
        session: session.into(),
        action: Action::Send(text.into()),
        error: Some(error.into()),
        refusal: None,
    });
    view
}

/// Type `text` into the composer and send it.
fn send_text(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
            this.send(&SendMessage, window, cx);
        })
    });
    visual.run_until_parked();
}

/// What the window sent: messages (`Act`) and launches (`Create`).
fn sent(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> (Vec<String>, Vec<NewSession>) {
    let (mut acts, mut creates) = (Vec::new(), Vec::new());
    while let Ok(command) = commands.try_effect() {
        match command {
            Command::Act {
                action: Action::Send(text),
                ..
            } => acts.push(text),
            Command::Create(request) => creates.push(request),
            _ => {}
        }
    }
    (acts, creates)
}

/// A session ended on purpose (the hub's `sessions.signal` SIGTERM marks it
/// ended in the open set) reads Ended, and its composer's message goes to
/// the hub, as any message does: the hub routes it (a former Lookout
/// conversation's to the current one, a replaced manager's to its
/// successor) or resumes a session it stopped for idleness. Only its
/// refusal as sent to a session that has ended resumes a plain session
/// from here, with that message; until then the draft stays put.
#[gpui::test]
fn an_ended_sessions_message_goes_to_the_hub_and_its_ended_refusal_resumes_it(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("b", "stopped")], "b");
    view.sessions.set_open(Some(open_set(&["b"], &["b"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        let b = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(b, this.palette()).0, "Ended");
        assert!(!this.resumable(b), "not resumed from here first");
        assert!(this.resumes_after_refusal(b));
    });
    send_text(&workspace, &mut visual, "one more thing");
    let (acts, creates) = sent(&mut commands);
    assert_eq!(acts, ["one more thing"], "sent to the hub");
    assert!(creates.is_empty());
    show(
        &workspace,
        &mut visual,
        refused(&view, 1, "b", "one more thing", ENDED),
    );
    let (acts, creates) = sent(&mut commands);
    assert!(acts.is_empty());
    let [request] = &creates[..] else {
        panic!("the refusal resumes it: {creates:?}")
    };
    assert_eq!(request.resume_session_id.as_deref(), Some("b"));
    assert_eq!(request.message, "one more thing");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "", "now its bubble");
        assert_eq!(this.resume_draft.as_deref(), Some("one more thing"));
    });
}

/// Rows appended to the conversation shown, numbered after those already
/// there, as a read numbers them.
fn push_rows(view: &mut View, rows: &[(&str, &str)]) {
    let transcript = &mut view.conversation.transcript;
    for (role, text) in rows {
        let key = transcript.rows.back().map_or(0, |row| row.key + 1);
        transcript
            .rows
            .push_back(Arc::new(wks_native::conversation::transcript::Row {
                key,
                role: (*role).into(),
                text: (*text).into(),
                ..Default::default()
            }));
    }
    transcript.seq = Some(transcript.rows.len() as u64);
}

/// A session the app paused that the provider then finds no conversation
/// for (an idle start's: its CLI never wrote one): the resume is taken,
/// the engine marks the session Responding as it sends the message, and
/// the CLI's "No conversation found" lands under its message. It then
/// reads Ended, the notice says why, and the draft comes back. Neither
/// being at work nor rows from the session's earlier life (even under the
/// same words) say the resume took. The same when the hub's receipt itself
/// says so.
#[gpui::test]
fn a_resume_with_no_conversation_reads_ended_and_keeps_the_draft(cx: &mut TestAppContext) {
    for (refused_on_receipt, earlier_life) in [(false, false), (false, true), (true, false)] {
        let case = format!("receipt {refused_on_receipt}, earlier life {earlier_life}");
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        let mut view = fleet(vec![session("a", "stopped")], "a");
        if earlier_life {
            push_rows(&mut view, &[("You", "carry on"), ("Assistant", "Done.")]);
        }
        show(&workspace, &mut visual, view.clone());
        workspace.read_with(&visual, |this, _| {
            assert!(this.paused(&this.view.sessions.roster[0]), "{case}");
        });
        send_text(&workspace, &mut visual, "carry on");
        let (_, creates) = sent(&mut commands);
        assert_eq!(creates.len(), 1, "{case}: resumed");
        let error = "No conversation found with session ID: a";
        let mut next = view.clone();
        next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: 1,
            session: Some("a".into()),
            error: refused_on_receipt.then(|| error.to_owned()),
            unsent_message: None,
        });
        if !refused_on_receipt {
            // Taken; the engine marks the send Responding before the CLI
            // has said anything.
            show(&workspace, &mut visual, next.clone());
            workspace.read_with(&visual, |this, _| {
                assert!(
                    this.extras.resumed_draft.is_some(),
                    "{case}: rows from before the resume prove nothing"
                );
            });
            let mut responding = next.clone();
            responding.sessions.roster = Arc::new(vec![session("a", "responding")]);
            show(&workspace, &mut visual, responding.clone());
            push_rows(&mut responding, &[("You", "carry on")]);
            show(&workspace, &mut visual, responding.clone());
            workspace.read_with(&visual, |this, cx| {
                assert!(this.view.sessions.roster[0].working(), "{case}");
                assert_eq!(this.composer.read(cx).value(), "", "{case}: on its way");
                assert!(
                    this.extras.resumed_draft.is_some(),
                    "{case}: at work proves nothing yet"
                );
            });
            // Then the CLI's refusal under the message, and the stop.
            next.conversation = responding.conversation.clone();
            let refusal = format!("⚠️ Error: {error}\n");
            push_rows(&mut next, &[("Assistant", refusal.as_str())]);
        }
        show(&workspace, &mut visual, next);
        workspace.read_with(&visual, |this, cx| {
            let a = &this.view.sessions.roster[0];
            assert!(this.nothing_to_resume(a), "{case}");
            assert_eq!(this.status_of(a, this.palette()).0, "Ended", "{case}");
            assert_eq!(
                this.extras.notice,
                crate::ui::sessions::kept::NO_CONVERSATION_FOUND,
                "{case}"
            );
            assert_eq!(
                this.stopped_hint(a),
                crate::ui::sessions::kept::NO_CONVERSATION_FOUND,
                "{case}"
            );
            assert_eq!(
                this.composer.read(cx).value(),
                "carry on",
                "{case}: draft kept"
            );
            assert!(this.extras.resumed_draft.is_none(), "{case}");
        });
    }
}

/// A resume from Session details › Resume session… (the form) is watched
/// like the composer's: the provider's "No conversation found" under its
/// prompt marks the session Ended and says why, even though the engine had
/// it Responding first, and the prompt comes back to its composer.
#[gpui::test]
fn a_form_resume_with_no_conversation_reads_ended(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = fleet(vec![session("a", "stopped")], "a");
    show(&workspace, &mut visual, view.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let a = this.view.sessions.roster[0].clone();
            this.resume_session(&a, window, cx);
            this.prompt
                .update(cx, |input, cx| input.set_value("carry on", window, cx));
            this.create(window, cx);
        })
    });
    visual.run_until_parked();
    let (_, creates) = sent(&mut commands);
    let [request] = &creates[..] else {
        panic!("resumed from the form: {creates:?}")
    };
    assert_eq!(request.resume_session_id.as_deref(), Some("a"));
    let mut next = view.clone();
    next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number: 1,
        session: Some("a".into()),
        error: None,
        unsent_message: None,
    });
    next.sessions.roster = Arc::new(vec![session("a", "responding")]);
    push_rows(&mut next, &[("You", "carry on")]);
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.extras.resumed_draft.is_some(),
            "at work proves nothing"
        );
    });
    next.sessions.roster = Arc::new(vec![session("a", "stopped")]);
    push_rows(
        &mut next,
        &[(
            "Assistant",
            "⚠️ Error: No conversation found with session ID: a\n",
        )],
    );
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, cx| {
        let a = &this.view.sessions.roster[0];
        assert!(this.nothing_to_resume(a));
        assert_eq!(
            this.extras.notice,
            crate::ui::sessions::kept::NO_CONVERSATION_FOUND
        );
        let kept = if this.view.is_selected("a") && !this.new_session {
            this.composer.read(cx).value().to_string()
        } else {
            this.drafts.get("a").cloned().unwrap_or_default()
        };
        assert!(kept.contains("carry on"), "prompt kept: {kept:?}");
    });
}

/// The CLI that refuses a resume exits some 400 ms after it said so, and
/// the engine has the session at its prompt meanwhile. It goes straight to
/// Ended, from the composer and from the form alike: no Idle, no "Took …",
/// nothing to send to. A resume that took reads Idle as soon as it is.
#[gpui::test]
fn a_refused_resume_never_reads_idle_before_it_ends(cx: &mut TestAppContext) {
    for (form, refused) in [(false, true), (true, true), (false, false), (true, false)] {
        let case = format!("form {form}, refused {refused}");
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        let view = fleet(vec![session("a", "stopped")], "a");
        show(&workspace, &mut visual, view.clone());
        if form {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.demo = false;
                    let a = this.view.sessions.roster[0].clone();
                    this.resume_session(&a, window, cx);
                    this.prompt
                        .update(cx, |input, cx| input.set_value("carry on", window, cx));
                    this.create(window, cx);
                })
            });
            visual.run_until_parked();
        } else {
            send_text(&workspace, &mut visual, "carry on");
        }
        assert_eq!(sent(&mut commands).1.len(), 1, "{case}: resumed");
        let mut next = view.clone();
        next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: 1,
            session: Some("a".into()),
            error: None,
            unsent_message: None,
        });
        next.sessions.roster = Arc::new(vec![session("a", "responding")]);
        push_rows(&mut next, &[("You", "carry on")]);
        show(&workspace, &mut visual, next.clone());
        let reply = if refused {
            "⚠️ Error: No conversation found with session ID: a\n"
        } else {
            "On it."
        };
        // As the bus sends them: the row, the prompt, then the exit.
        push_rows(&mut next, &[("Assistant", reply)]);
        let check = |visual: &VisualTestContext, at: &str, expected: &str| {
            workspace.read_with(visual, |this, _| {
                let a = &this.view.sessions.roster[0];
                assert_eq!(
                    this.status_of(a, this.palette()).0,
                    expected,
                    "{case}: {at}"
                );
                let hint = this.composer_idle_label(Some("Took 335ms".into()), true);
                if refused {
                    assert_eq!(
                        hint,
                        crate::ui::sessions::kept::NO_CONVERSATION_FOUND,
                        "{case}: {at}"
                    );
                    assert!(this.nothing_to_resume(a), "{case}: {at}");
                } else {
                    assert_eq!(hint, "Took 335ms", "{case}: {at}");
                }
            });
        };
        show(&workspace, &mut visual, next.clone());
        check(&visual, "said", if refused { "Ended" } else { "Working" });
        next.sessions.roster = Arc::new(vec![session("a", "input")]);
        show(&workspace, &mut visual, next.clone());
        check(
            &visual,
            "at its prompt",
            if refused { "Ended" } else { "Idle" },
        );
        if !refused {
            continue;
        }
        show(&workspace, &mut visual, next.clone());
        check(&visual, "still exiting", "Ended");
        next.sessions.roster = Arc::new(vec![session("a", "stopped")]);
        show(&workspace, &mut visual, next.clone());
        check(&visual, "exited", "Ended");
        // Resumed after all (from another client): it is what it says.
        next.sessions.roster = Arc::new(vec![session("a", "input")]);
        show(&workspace, &mut visual, next.clone());
        workspace.read_with(&visual, |this, _| {
            let a = &this.view.sessions.roster[0];
            assert_eq!(this.status_of(a, this.palette()).0, "Idle", "{case}");
        });
    }
}

/// A resume that took is settled by its first reply under the resumed
/// message: the draft held for a refusal is let go, and nothing comes back.
#[gpui::test]
fn a_resume_that_took_lets_its_draft_go_on_its_reply(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("a", "stopped")], "a");
    push_rows(&mut view, &[("You", "hello"), ("Assistant", "Hi.")]);
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let (_, creates) = sent(&mut commands);
    assert_eq!(creates.len(), 1, "resumed");
    let mut next = view.clone();
    next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number: 1,
        session: Some("a".into()),
        error: None,
        unsent_message: None,
    });
    next.sessions.roster = Arc::new(vec![session("a", "responding")]);
    push_rows(&mut next, &[("You", "carry on")]);
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.resumed_draft.is_some(), "not yet");
    });
    push_rows(&mut next, &[("Assistant", "On it.")]);
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, cx| {
        assert!(this.extras.resumed_draft.is_none(), "it took");
        assert_eq!(this.composer.read(cx).value(), "");
        assert!(!this.nothing_to_resume(&this.view.sessions.roster[0]));
    });
}

/// An ended manager is never resumed from its composer (the hub routes its
/// messages, and refuses them once it has ended): its hint says so, and
/// so does the notice once a message is refused, naming History's Resume
/// rather than a bare "Ended".
#[gpui::test]
fn an_ended_manager_points_to_history_resume(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut manager = session("m", "stopped");
    manager.wake_target = true;
    let mut view = fleet(vec![manager], "m");
    view.sessions.set_open(Some(open_set(&["m"], &["m"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        let m = &this.view.sessions.roster[0];
        assert_eq!(
            this.stopped_hint(m),
            "Ended · use History › Resume to continue it"
        );
    });
    send_text(&workspace, &mut visual, "carry on");
    let (acts, _) = sent(&mut commands);
    assert_eq!(acts, ["carry on"], "the hub decides");
    show(
        &workspace,
        &mut visual,
        refused(&view, 1, "m", "carry on", ENDED),
    );
    let (_, creates) = sent(&mut commands);
    assert!(creates.is_empty(), "not resumed from here");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.extras.notice,
            crate::ui::sessions::kept::RESUME_FROM_HISTORY
        );
        assert_eq!(this.composer.read(cx).value(), "carry on", "draft kept");
    });
}

/// What was typed between a send and its refusal is not the sent draft:
/// the resume carries the draft that was sent, and the later edit stays in
/// the composer. An edit of the draft (it starts with it) already holds
/// that draft: a refused resume brings the edit back alone, never the
/// draft twice; once the resume takes, the sent message is gone from it,
/// and only what was added stays, so Enter never sends it again.
#[gpui::test]
fn an_edit_typed_before_the_refusal_stays_in_the_composer(cx: &mut TestAppContext) {
    for (number, resume_refused) in (1..).zip([false, true]) {
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        let mut view = fleet(vec![session("b", "stopped")], "b");
        view.sessions.set_open(Some(open_set(&["b"], &["b"])));
        read_conversation(&mut view, &["Done."]);
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "one more thing");
        let (acts, _) = sent(&mut commands);
        assert_eq!(acts, ["one more thing"]);
        // Typed while the send was out.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer.update(cx, |input, cx| {
                    input.set_value("one more thing, and the tests", window, cx)
                })
            })
        });
        let refused = refused(&view, number, "b", "one more thing", ENDED);
        show(&workspace, &mut visual, refused.clone());
        let (_, creates) = sent(&mut commands);
        let [request] = &creates[..] else {
            panic!("the refusal resumes it: {creates:?}")
        };
        assert_eq!(request.message, "one more thing", "the draft that was sent");
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(
                this.composer.read(cx).value(),
                "one more thing, and the tests",
                "the edit stays"
            );
            assert_eq!(this.resume_draft.as_deref(), Some("one more thing"));
        });
        let mut next = refused;
        next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: 1,
            session: Some("b".into()),
            error: resume_refused.then(|| "provider unavailable".to_owned()),
            unsent_message: None,
        });
        show(&workspace, &mut visual, next);
        workspace.read_with(&visual, |this, cx| {
            let expected = if resume_refused {
                "one more thing, and the tests"
            } else {
                ", and the tests"
            };
            assert_eq!(
                this.composer.read(cx).value(),
                expected,
                "resume refused: {resume_refused}"
            );
        });
    }
}

/// Text typed while a send waits for the hub lands in the composer (the
/// Send is held, not the typing), and survives the send's refusal and the
/// resume that follows: once the resume takes, only what was typed stays.
#[gpui::test]
fn text_typed_while_a_send_waits_survives_its_refusal(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("b", "stopped")], "b");
    view.sessions.set_open(Some(open_set(&["b"], &["b"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "one more thing");
    let (acts, _) = sent(&mut commands);
    assert_eq!(acts, ["one more thing"]);
    let mut waiting = view.clone();
    waiting.sessions.sending.push((1, "b".into()));
    show(&workspace, &mut visual, waiting);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.composer_held(), "the send waits");
            // Typing goes on where it left off: after the draft.
            this.composer.update(cx, |input, cx| {
                input.set_cursor_position(
                    gpui_component::input::Position::new(0, "one more thing".len() as u32),
                    window,
                    cx,
                )
            });
        })
    });
    visual.simulate_input(" KEEP");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "one more thing KEEP");
    });
    let refused = refused(&view, 1, "b", "one more thing", ENDED);
    show(&workspace, &mut visual, refused.clone());
    let (_, creates) = sent(&mut commands);
    let [request] = &creates[..] else {
        panic!("the refusal resumes it: {creates:?}")
    };
    assert_eq!(request.message, "one more thing");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "one more thing KEEP");
    });
    let mut next = refused;
    next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number: 1,
        session: Some("b".into()),
        error: None,
        unsent_message: None,
    });
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.composer.read(cx).value(),
            "KEEP",
            "only what was typed"
        );
    });
}

/// The hub types its refusal (`refusal` on the receipt), and that code, not
/// the wording, decides: a session the engine no longer holds at all
/// (`gone`: it let a week-old stopped session go, and answers "session not
/// found") resumes from here like an ended one (`ended`, whatever its
/// words, such as a driver already gone); a code for anything else never
/// does, even worded like an ended session's refusal.
#[gpui::test]
fn a_typed_refusal_decides_the_resume_not_its_words(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let cases = [
        (
            "gone",
            "message delivery rejected: daemon returned 404 Not Found: session not found",
            true,
        ),
        (
            "ended",
            "message delivery rejected: daemon returned 410 Gone: wrapper disconnected",
            true,
        ),
        ("busy", ENDED, false),
    ];
    for (number, (code, error, resumes)) in (1..).zip(cases) {
        let id = format!("s{number}");
        let mut view = fleet(vec![session(&id, "stopped")], &id);
        view.sessions.set_open(Some(open_set(&[&id], &[&id])));
        read_conversation(&mut view, &["Done."]);
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "carry on");
        let (acts, _) = sent(&mut commands);
        assert_eq!(acts, ["carry on"], "{code}: sent to the hub");
        let mut refused = refused(&view, number, &id, "carry on", error);
        refused.sessions.receipt.as_mut().unwrap().refusal = Some(code.into());
        show(&workspace, &mut visual, refused);
        let (_, creates) = sent(&mut commands);
        if resumes {
            let [request] = &creates[..] else {
                panic!("{code}: resumed from here: {creates:?}")
            };
            assert_eq!(request.resume_session_id.as_deref(), Some(id.as_str()));
            assert_eq!(request.message, "carry on");
        } else {
            assert!(creates.is_empty(), "{code}: not resumed from here");
        }
        // The next case starts clean: no resume out, an empty composer.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.resuming = None;
                this.resume_draft = None;
                this.composer
                    .update(cx, |input, cx| input.set_value("", window, cx))
            })
        });
    }
}

/// The hub routes a Lookout conversation's messages and a manager's: a
/// refusal of one is never followed by a resume from here, and neither is
/// any refusal but "ended" of a plain session. The draft stays every time.
#[gpui::test]
fn lookout_and_manager_sessions_and_other_refusals_are_never_resumed_from_here(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut lookout = session("l", "stopped");
    lookout.lookout = true;
    let mut manager = session("m", "stopped");
    manager.wake_target = true;
    let cases = [
        (lookout, ENDED),
        (manager, ENDED),
        (
            session("b", "stopped"),
            "Replacement ownership routing contains a cycle",
        ),
    ];
    for (number, (stopped, error)) in (1..).zip(cases) {
        let id = stopped.id.to_string();
        let mut view = fleet(vec![stopped], &id);
        view.sessions.set_open(Some(open_set(&[&id], &[&id])));
        read_conversation(&mut view, &["Done."]);
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "carry on");
        let (acts, _) = sent(&mut commands);
        assert_eq!(acts, ["carry on"], "{id}: sent to the hub");
        show(
            &workspace,
            &mut visual,
            refused(&view, number, &id, "carry on", error),
        );
        let (_, creates) = sent(&mut commands);
        assert!(creates.is_empty(), "{id}: not resumed from here");
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(
                this.composer.read(cx).value(),
                "carry on",
                "{id}: draft kept"
            );
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value("", window, cx))
            })
        });
    }
}

/// A stopped session's hint line says what a message does, ahead of the
/// summary of its last turn ("Took 3s" read after End); a live one's shows
/// the summary.
#[gpui::test]
fn a_stopped_sessions_hint_comes_before_its_last_turns_summary(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("b", "stopped"), session("d", "input")], "b");
    view.sessions.set_open(Some(open_set(&["b"], &["b"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.composer_idle_label(Some("Took 3s".into()), true),
            "Ready · sending resumes this session"
        );
    });
    view.sessions.selected = Some("d".into());
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.composer_idle_label(Some("Took 3s".into()), true),
            "Took 3s"
        );
    });
}

/// A session started with no message and stopped when the app closed is
/// Paused in the hub's open set, but has no conversation: Claude refuses
/// to `--resume` it. Once the engine says its transcript was never written
/// (`never_written` on its empty read), the list and the pane agree it
/// Ended, and the composer says why rather than sending. Until it is read
/// it reads Paused in both, and an empty read alone (a transcript only not
/// found) leaves it Paused and resumable. History's Resume is never
/// refused.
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
    // Read, and empty, with nothing said of why: still Paused.
    let mut read = view.clone();
    read_conversation(&mut read, &[]);
    show(&workspace, &mut visual, read.clone());
    assert!(visual.debug_bounds("state-session-paused").is_some());
    workspace.read_with(&visual, |this, _| {
        let a = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(a, this.palette()).0, "Paused");
        assert!(this.resumable(a), "an empty read alone vetoes nothing");
    });
    // The engine vouches it never wrote one.
    read.conversation.transcript.never_written = true;
    show(&workspace, &mut visual, read.clone());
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
    let (acts, creates) = sent(&mut commands);
    assert!(
        acts.is_empty() && creates.is_empty(),
        "nothing is sent or launched"
    );
    // Left for another session, the list still says Ended.
    show(&workspace, &mut visual, fleet(sessions.clone(), "z"));
    workspace.read_with(&visual, |this, _| {
        let a = &this.view.sessions.roster[0];
        assert_eq!(this.status_of(a, this.palette()).0, "Ended");
    });
    // Opened from History's Resume: the user's ask goes through.
    show(&workspace, &mut visual, read);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let a = this.view.sessions.roster[0].clone();
            this.open_to_resume(&a, window, cx);
            assert!(this.resumable(&a), "History's Resume is never vetoed");
            this.composer
                .update(cx, |input, cx| input.set_value("try anyway", window, cx));
            this.send(&SendMessage, window, cx);
        })
    });
    let (_, creates) = sent(&mut commands);
    assert!(
        creates
            .iter()
            .any(|r| r.resume_session_id.as_deref() == Some("a")),
        "{creates:?}"
    );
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
