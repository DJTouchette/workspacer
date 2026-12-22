//! Paused and Starting come from the hub. A stopped session the hub's shared
//! open set (`sessionOpen`) lists, without an `ended` mark, is paused and
//! picks back up from its composer. A row the hub marks `starting` (or still
//! in `unknown`) reads Starting. This device keeps no list of its own.
use super::*;

pub(super) fn fleet(sessions: Vec<Session>, selected: &str) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    view.sessions.roster = Arc::new(sessions);
    view.sessions.set_open(Some(open_set(&["a"], &[])));
    view
}

pub(super) fn open_set(open: &[&str], ended: &[&str]) -> wks_native::sessions::sets::OpenSet {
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

pub(super) fn session(id: &str, state: &str) -> Session {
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

pub(super) fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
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
        assert_eq!(resume_out(this, "a").as_deref(), Some("carry on"));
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
        assert!(this.resuming.is_none() && resume_out(this, "a").is_none());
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
pub(super) fn read_conversation(view: &mut View, texts: &[&str]) {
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
pub(super) const ENDED: &str = r#"message delivery rejected: daemon returned 409 Conflict: {"error":"session has ended and cannot accept chat input","expected":"input","mode":"stopped"}"#;

/// The receipt of a send of `text` to `session`, refused with `error`.
pub(super) fn refused(view: &View, number: u64, session: &str, text: &str, error: &str) -> View {
    let mut view = view.clone();
    view.sessions.receipt = Some(wks_native::sessions::state::ActionReceipt {
        number,
        session: session.into(),
        action: Action::Send(text.into()),
        error: Some(error.into()),
        refusal: None,
        delivered: Default::default(),
    });
    view
}

/// The draft of the resume of `session` that waits for its receipt.
fn resume_out(this: &Workspace, session: &str) -> Option<String> {
    let mut resumes = this.extras.resumes.iter();
    let resume = resumes.find(|r| r.taken.is_none() && r.session == session)?;
    Some(resume.sent.draft.clone())
}

/// The hub took a resume of `session`, and nothing says yet whether the
/// provider did.
pub(super) fn watched(this: &Workspace, session: &str) -> bool {
    let mut resumes = this.extras.resumes.iter();
    resumes.any(|r| r.taken.is_some() && r.session == session)
}

/// Type `text` after what the composer holds.
pub(super) fn type_on(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let held = this.composer.read(cx).value().to_string();
            let line = held.matches('\n').count() as u32;
            let column = held.rsplit('\n').next().unwrap_or_default().chars().count();
            this.composer.update(cx, |input, cx| {
                let end = gpui_component::input::Position::new(line, column as u32);
                input.set_cursor_position(end, window, cx)
            });
        })
    });
    visual.run_until_parked();
    visual.simulate_input(text);
    visual.run_until_parked();
}

/// Type `text` into the composer and send it.
pub(super) fn send_text(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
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
pub(super) fn sent(
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> (Vec<String>, Vec<NewSession>) {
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
        assert_eq!(resume_out(this, "b").as_deref(), Some("one more thing"));
    });
}

/// Rows appended to the conversation shown, numbered after those already
/// there, as a read numbers them.
pub(super) fn push_rows(view: &mut View, rows: &[(&str, &str)]) {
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
                    watched(this, "a"),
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
                assert!(watched(this, "a"), "{case}: at work proves nothing yet");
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
            assert!(!watched(this, "a"), "{case}");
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
        assert!(watched(this, "a"), "at work proves nothing");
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
        assert!(watched(this, "a"), "not yet");
    });
    push_rows(&mut next, &[("Assistant", "On it.")]);
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, cx| {
        assert!(!watched(this, "a"), "it took");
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
        type_on(&workspace, &mut visual, ", and the tests");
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
            assert_eq!(resume_out(this, "b").as_deref(), Some("one more thing"));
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
                this.extras.resumes.clear();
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

/// The engine says on the row itself that a session was never used: the list
/// reads Ended without it ever being opened, and so does the pane while its
/// conversation loads. A row that shows a conversation is not one of them,
/// and a new life takes it back.
#[gpui::test]
fn a_session_the_engine_calls_unused_reads_ended_without_being_opened(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut unused = session("a", "stopped");
    unused.merge(&serde_json::json!({"sessionId":"a","mode":"stopped","compacting":false,"neverWritten":true}));
    let status = |this: &Workspace| {
        let a = &this.view.sessions.roster[0];
        let label = this.status_of(a, this.palette()).0.to_string();
        (label, this.resumable(a))
    };
    let roster = vec![unused.clone(), session("z", "input")];
    show(&workspace, &mut visual, fleet(roster.clone(), "z"));
    workspace.read_with(&visual, |this, _| assert_eq!(status(this).0, "Ended"));
    let mut view = fleet(roster, "a");

    show(&workspace, &mut visual, view.clone());
    assert!(visual.debug_bounds("state-session-ended").is_some());

    read_conversation(&mut view, &["hello"]);
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(status(this), ("Paused".to_owned(), true))
    });
    // It lives again, then stops: nothing is claimed until said anew.
    unused.merge(&serde_json::json!({"sessionId":"a","mode":"input","compacting":false}));
    unused.merge(&serde_json::json!({"sessionId":"a","mode":"stopped","compacting":false}));
    show(
        &workspace,
        &mut visual,
        fleet(vec![unused, session("z", "input")], "z"),
    );
    workspace.read_with(&visual, |this, _| assert_eq!(status(this).0, "Paused"));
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

pub(super) const NO_CONVERSATION_ROW: &str = "⚠️ Error: No conversation found with session ID: a\n";

/// The hub's answer to a resume of `session`: taken.
pub(super) fn taken(view: &View, number: u64, session: &str) -> View {
    let mut view = view.clone();
    view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number,
        session: Some(session.into()),
        error: None,
        unsent_message: None,
    });
    view
}

pub(super) fn no_conversation_said(this: &Workspace) -> bool {
    this.extras.notice == crate::ui::sessions::kept::NO_CONVERSATION_FOUND
}

/// Only the CLI's own error, before the agent did anything, is a refusal.
/// The words in a thought, a tool's output, a reply or a later message of
/// yours leave a live session live, its composer open.
#[gpui::test]
fn the_refusals_words_in_a_live_conversation_refuse_nothing(cx: &mut TestAppContext) {
    let quote = "it printed: No conversation found with session ID: x";
    for (case, rows) in [
        (
            "thinking",
            &[("Thinking", quote), ("Assistant", "On it.")][..],
        ),
        ("reply", &[("Assistant", quote)]),
        ("tool output", &[("Tool", "grep"), ("Tool result", quote)]),
        ("your words", &[("You", quote), ("Assistant", "Sure.")]),
        (
            "an error after a reply",
            &[("Assistant", "On it."), ("Assistant", NO_CONVERSATION_ROW)],
        ),
    ] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let view = fleet(vec![session("a", "stopped")], "a");
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "carry on");
        let mut next = taken(&view, 1, "a");
        next.sessions.roster = Arc::new(vec![session("a", "responding")]);
        push_rows(&mut next, &[("You", "carry on")]);
        for row in rows {
            push_rows(&mut next, &[*row]);
            show(&workspace, &mut visual, next.clone());
        }
        workspace.read_with(&visual, |this, cx| {
            let a = &this.view.sessions.roster[0];
            assert!(!a.stopped(), "{case}: live");
            assert!(this.extras.no_resume.is_empty(), "{case}");
            assert!(!no_conversation_said(this), "{case}");
            assert_eq!(this.composer.read(cx).value(), "", "{case}");
            assert!(!watched(this, "a"), "{case}: it took");
        });
    }
}

/// The agent replied, then ran a tool that printed the words, all while
/// another session was on screen: what comes first under the message
/// decides, not what was seen first.
#[gpui::test]
fn a_session_read_later_is_judged_by_what_came_first(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let roster = |mode: &str| vec![session("a", mode), session("b", "input")];
    show(&workspace, &mut visual, fleet(roster("stopped"), "a"));
    send_text(&workspace, &mut visual, "carry on");
    let away = taken(&fleet(roster("responding"), "b"), 1, "a");
    show(&workspace, &mut visual, away.clone());
    workspace.read_with(&visual, |this, _| assert!(watched(this, "a")));
    let mut back = taken(&fleet(roster("responding"), "a"), 1, "a");
    push_rows(
        &mut back,
        &[
            ("You", "carry on"),
            ("Assistant", "Looking."),
            ("Tool", "grep"),
            ("Tool result", NO_CONVERSATION_ROW),
            ("Assistant", NO_CONVERSATION_ROW),
        ],
    );
    show(&workspace, &mut visual, back);
    workspace.read_with(&visual, |this, _| {
        assert!(!this.view.sessions.roster[0].stopped());
        assert!(this.extras.no_resume.is_empty() && !no_conversation_said(this));
        assert!(!watched(this, "a"));
    });
}

/// A session once refused is not refused for good: its conversation showing
/// the agent at work since (another client resumed it) takes it back, and
/// it is live, then resumable, again.
#[gpui::test]
fn a_reply_after_a_refusal_takes_the_refusal_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = fleet(vec![session("a", "stopped")], "a");
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let mut next = taken(&view, 1, "a");
    next.sessions.roster = Arc::new(vec![session("a", "responding")]);
    push_rows(
        &mut next,
        &[("You", "carry on"), ("Assistant", NO_CONVERSATION_ROW)],
    );
    show(&workspace, &mut visual, next.clone());
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(this.view.sessions.roster[0].stopped(), "refused");
        assert!(this.extras.no_resume.contains("a"));
    });
    push_rows(&mut next, &[("You", "again"), ("Assistant", "On it.")]);
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(!this.view.sessions.roster[0].stopped(), "live at once");
        assert!(this.extras.no_resume.is_empty());
    });
    next.sessions.roster = Arc::new(vec![session("a", "stopped")]);
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, _| {
        let a = &this.view.sessions.roster[0];
        assert!(!this.nothing_to_resume(a) && this.paused(a));
    });
}

/// Every resume is watched on its own: resuming another session meanwhile
/// does not forget the first, which is settled when it is next shown.
#[gpui::test]
fn two_resumes_are_each_settled_when_shown(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let roster = |a: &str, b: &str, shown: &str| {
        let mut view = fleet(vec![session("a", a), session("b", b)], shown);
        view.sessions.set_open(Some(open_set(&["a", "b"], &[])));
        view
    };
    show(&workspace, &mut visual, roster("stopped", "stopped", "a"));
    send_text(&workspace, &mut visual, "first");
    let on_b = roster("responding", "stopped", "b");
    show(&workspace, &mut visual, taken(&on_b, 1, "a"));
    send_text(&workspace, &mut visual, "second");
    let mut both = taken(&roster("input", "responding", "b"), 2, "b");
    show(&workspace, &mut visual, both.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(watched(this, "a"), "{:?}", this.extras.resumes);
        assert!(watched(this, "b"), "{:?}", this.extras.resumes);
    });
    push_rows(&mut both, &[("You", "second"), ("Assistant", "On it.")]);
    show(&workspace, &mut visual, both);
    workspace.read_with(&visual, |this, _| {
        assert!(watched(this, "a") && !watched(this, "b"));
    });
    // A's refusal landed while B was open.
    let mut back = taken(&roster("stopped", "responding", "a"), 2, "b");
    push_rows(
        &mut back,
        &[("You", "first"), ("Assistant", NO_CONVERSATION_ROW)],
    );
    show(&workspace, &mut visual, back);
    workspace.read_with(&visual, |this, cx| {
        assert!(this.nothing_to_resume(&this.view.sessions.roster[0]));
        assert!(no_conversation_said(this));
        assert_eq!(this.composer.read(cx).value(), "first", "draft back");
        assert!(!watched(this, "a"));
    });
}

/// Resumed before its conversation was read, with words it holds from
/// before: that older message and its reply are not this resume's, so its
/// refusal is still heard.
#[gpui::test]
fn the_same_words_from_before_an_unread_resume_settle_nothing(cx: &mut TestAppContext) {
    for timed in [true, false] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let mut view = fleet(vec![session("a", "stopped")], "a");
        view.conversation.loading = true;
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "continue");
        let mut next = taken(&view, 1, "a");
        next.conversation.loading = false;
        next.sessions.roster = Arc::new(vec![session("a", "responding")]);
        push_rows(&mut next, &[("You", "continue"), ("Assistant", "Done.")]);
        if timed {
            for row in next.conversation.transcript.rows.iter_mut() {
                Arc::make_mut(row).timestamp_ms = Some(1_000);
            }
        }
        show(&workspace, &mut visual, next.clone());
        workspace.read_with(&visual, |this, _| {
            assert!(watched(this, "a"), "timed {timed}: not this resume's reply");
        });
        push_rows(
            &mut next,
            &[("You", "continue"), ("Assistant", NO_CONVERSATION_ROW)],
        );
        show(&workspace, &mut visual, next);
        workspace.read_with(&visual, |this, cx| {
            assert!(no_conversation_said(this), "timed {timed}");
            assert_eq!(this.composer.read(cx).value(), "continue");
        });
    }
}

/// What a resume's message carried goes with it once the hub takes it, and
/// comes back with the draft when the provider refuses.
#[gpui::test]
fn a_resumes_attachments_go_with_it_and_come_back_refused(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = fleet(vec![session("a", "stopped")], "a");
    show(&workspace, &mut visual, view.clone());
    let file = |name: &str| (name.to_owned(), format!("/remote/{name}"));
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            let files = vec![file("plan.pdf")];
            this.extras.attachments.insert("a".into(), files);
            let quotes = vec!["a passage".to_owned()];
            this.extras.quotes.insert("a".into(), quotes);
        })
    });
    send_text(&workspace, &mut visual, "read this");
    let (_, creates) = sent(&mut commands);
    assert!(creates[0].message.contains("/remote/plan.pdf"));
    // Attached for the next message while the resume is out.
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            let files = this.extras.attachments.get_mut("a").unwrap();
            files.push(file("next.pdf"));
        })
    });
    let mut next = taken(&view, 1, "a");
    next.sessions.roster = Arc::new(vec![session("a", "responding")]);
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.attachments["a"], [file("next.pdf")]);
        assert!(this.extras.quotes["a"].is_empty());
    });
    let message = creates[0].message.clone();
    push_rows(
        &mut next,
        &[
            ("You", message.as_str()),
            ("Assistant", NO_CONVERSATION_ROW),
        ],
    );
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "read this");
        assert_eq!(
            this.extras.attachments["a"],
            [file("plan.pdf"), file("next.pdf")]
        );
        assert_eq!(this.extras.quotes["a"], ["a passage"]);
    });
}

/// A resume from the form with nothing to say is watched too: the CLI may
/// find no conversation just the same.
#[gpui::test]
fn a_form_resume_without_a_message_is_watched(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("a", "stopped")], "a");
    push_rows(&mut view, &[("You", "hello"), ("Assistant", "Hi.")]);
    show(&workspace, &mut visual, view.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let a = this.view.sessions.roster[0].clone();
            this.resume_session(&a, window, cx);
            this.create(window, cx);
        })
    });
    visual.run_until_parked();
    let (_, creates) = sent(&mut commands);
    assert_eq!(creates.len(), 1);
    assert!(creates[0].message.is_empty());
    let mut next = taken(&view, 1, "a");
    next.sessions.roster = Arc::new(vec![session("a", "input")]);
    show(&workspace, &mut visual, next.clone());
    workspace.read_with(&visual, |this, _| {
        assert!(watched(this, "a"), "its earlier life says nothing");
    });
    push_rows(&mut next, &[("Assistant", NO_CONVERSATION_ROW)]);
    show(&workspace, &mut visual, next);
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.no_resume.contains("a") && no_conversation_said(this));
        assert!(!watched(this, "a"));
    });
}

/// "a" resumed from its composer with "carry on", then left for "b" before
/// anything came of it: `at(mode, refused, shown)` is a later view, "a" in
/// `mode` and named refused by the engine or not, `shown` on screen.
fn left_after_resuming(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
) -> impl Fn(&str, bool, &str) -> View + use<> {
    let at = |mode: &str, refused: bool, shown: &str| {
        let mut a = session("a", mode);
        a.status.resume_refused = refused;
        let mut view = fleet(vec![a, session("b", "input")], shown);
        view.sessions.set_open(Some(open_set(&["a", "b"], &[])));
        // A hub older than the engine's word marks the refused turn.
        if mode != "responding" {
            view.sessions
                .set_unseen(super::finished_turns::unseen(1, &["a"]));
        }
        taken(&view, 1, "a")
    };
    let mut before = at("stopped", false, "a");
    before.launch.spawn_receipt = None;
    before.sessions.set_unseen(None);
    show(workspace, visual, before);
    send_text(workspace, visual, "carry on");
    // The hub took it; the row still tells of the life before, refused too.
    let mut answered = at("stopped", true, "a");
    answered.sessions.set_unseen(None);
    show(workspace, visual, answered);
    workspace.read_with(visual, |this, cx| {
        assert!(
            watched(this, "a"),
            "the last life's refusal is not this one's"
        );
        assert_eq!(this.composer.read(cx).value(), "");
    });
    show(workspace, visual, at("responding", false, "b"));
    at
}

/// Left before the provider refused it: the engine's word settles the
/// resume where it is. The row reads Ended, not Finished, the shown
/// session's composer and notice are not touched, and the message waits in
/// its own composer, though its conversation is empty by then.
#[gpui::test]
fn a_resume_refused_while_another_session_is_shown_keeps_its_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let at = left_after_resuming(&workspace, &mut visual);
    type_on(&workspace, &mut visual, "for b");
    for mode in ["input", "stopped"] {
        show(&workspace, &mut visual, at(mode, true, "b"));
        workspace.read_with(&visual, |this, cx| {
            let a = &this.view.sessions.roster[0];
            assert_eq!(this.status_of(a, this.palette()).0, "Ended", "{mode}");
            assert!(!watched(this, "a"), "{mode}");
            assert!(!no_conversation_said(this), "{mode}: not b's");
            assert_eq!(this.composer.read(cx).value(), "for b", "{mode}");
        });
    }
    let mut back = at("stopped", true, "a");
    read_conversation(&mut back, &[]);
    back.conversation.transcript.never_written = true;
    show(&workspace, &mut visual, back);
    workspace.read_with(&visual, |this, cx| {
        let a = &this.view.sessions.roster[0];
        assert_eq!(this.composer.read(cx).value(), "carry on");
        assert_eq!(
            this.stopped_hint(a),
            crate::ui::sessions::kept::NO_CONVERSATION_FOUND
        );
        assert_eq!(this.status_of(a, this.palette()).0, "Ended");
        assert_eq!(this.drafts.get("b").map(String::as_str), Some("for b"));
    });
}

/// The same with no word from the engine (an older one, or a CLI that
/// died): once the session is read again, and holds nothing of the message,
/// the message comes back, not before.
#[gpui::test]
fn a_resume_that_left_no_trace_gives_its_message_back(cx: &mut TestAppContext) {
    for never_written in [true, false] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let at = left_after_resuming(&workspace, &mut visual);
        show(&workspace, &mut visual, at("stopped", false, "b"));
        let mut back = at("stopped", false, "a");
        // Selected, then asked for: neither says it is empty.
        for loading in [false, true] {
            back.conversation.loading = loading;
            show(&workspace, &mut visual, back.clone());
            workspace.read_with(&visual, |this, cx| {
                assert!(watched(this, "a"), "{never_written}: not read yet");
                assert_eq!(this.composer.read(cx).value(), "", "{never_written}");
            });
        }
        back.conversation.loading = false;
        read_conversation(&mut back, &[]);
        back.conversation.transcript.never_written = never_written;
        show(&workspace, &mut visual, back);
        workspace.read_with(&visual, |this, cx| {
            let a = &this.view.sessions.roster[0];
            assert!(!watched(this, "a"), "{never_written}");
            assert_eq!(this.composer.read(cx).value(), "carry on");
            assert_eq!(this.nothing_to_resume(a), never_written);
            assert_eq!(
                this.extras.notice,
                if never_written {
                    crate::ui::sessions::kept::NO_CONVERSATION_FOUND
                } else {
                    crate::ui::sessions::kept::RESUME_STOPPED
                }
            );
        });
    }
}

/// A message the provider did read is not put back when its session has
/// stopped by the time it is shown again: its transcript has it, or its CLI
/// gave a receipt, or a long conversation shows only the work since. The
/// engine's own echo of a message proves nothing.
#[gpui::test]
fn a_message_the_provider_read_is_not_put_back(cx: &mut TestAppContext) {
    let now = wks_native::conversation::timing::now_ms();
    for (case, role, text, timed, receipt, put_back) in [
        ("in its transcript", "You", "carry on", true, false, false),
        ("receipt", "You", "carry on", false, true, false),
        ("work since", "Assistant", "Done.", true, false, false),
        ("only echoed", "You", "carry on", false, false, true),
    ] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let at = left_after_resuming(&workspace, &mut visual);
        let mut back = at("stopped", false, "a");
        push_rows(&mut back, &[(role, text)]);
        let row = Arc::make_mut(&mut back.conversation.transcript.rows[0]);
        row.uuid = "m1".into();
        row.timestamp_ms = timed.then_some(now + 1_000);
        if receipt {
            let sessions = Arc::make_mut(&mut back.sessions.roster);
            sessions[0].status.merge(
                &serde_json::json!({"messageReceipts":[{"uuid":"m1","state":"started"}]}),
                false,
            );
        }
        show(&workspace, &mut visual, back);
        workspace.read_with(&visual, |this, cx| {
            assert!(!watched(this, "a"), "{case}");
            let expected = if put_back { "carry on" } else { "" };
            assert_eq!(this.composer.read(cx).value(), expected, "{case}");
        });
    }
}

/// A send of "carry on" from `session`'s composer, answered: `row` is how
/// its row reads then, `delivered` what the hub did with the message.
pub(super) fn delivered(
    view: &View,
    number: u64,
    session: &str,
    delivered: wks_native::sessions::state::Delivered,
) -> View {
    let mut view = refused(view, number, session, "carry on", "");
    let receipt = view.sessions.receipt.as_mut().unwrap();
    receipt.error = None;
    receipt.delivered = delivered;
    view
}

/// A manager "m" and a Lookout conversation "l", the current one, both
/// paused by the closing app, beside the Lookout's former one "f" and the
/// manager "n" that runs, with `shown` open.
pub(super) fn paused_by_closing(shown: &str) -> View {
    let mark = |id: &str, mode: &str| {
        let mut session = session(id, mode);
        session.lookout = matches!(id, "l" | "f");
        session.wake_target = !session.lookout;
        session
    };
    let rows = [
        mark("m", "stopped"),
        mark("l", "stopped"),
        mark("f", "stopped"),
        mark("n", "input"),
    ];
    let mut view = fleet(rows.to_vec(), shown);
    view.sessions
        .set_open(Some(open_set(&["m", "l", "f", "n"], &[])));
    view.sessions.set_lookout(super::lookout_row::status(
        serde_json::json!({"state":"idle","sessionId":"l"}),
    ));
    read_conversation(&mut view, &["Done."]);
    view
}

/// Only the hub knows whether a paused manager was replaced or a Lookout
/// conversation reset, so their messages go there, never straight into a
/// resume that could bring an old one back beside the current one. The row
/// reads Starting while the hub is at it, and a refusal leaves the draft.
#[gpui::test]
fn a_paused_managers_or_lookouts_message_goes_to_the_hub(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let cases = [
        (
            "m",
            "Ready · sending resumes this manager, or reaches the one that replaced it",
            "Starting",
        ),
        ("l", "Ready · sending resumes this session", "Starting"),
        (
            "f",
            "Ended · sending goes to the Lookout's current conversation",
            "Paused",
        ),
    ];
    for (number, (id, hint, state)) in (1..).zip(cases) {
        let view = paused_by_closing(id);
        show(&workspace, &mut visual, view.clone());
        workspace.read_with(&visual, |this, _| {
            let row = this.selected_session().unwrap();
            assert_eq!(this.stopped_hint(row), hint);
            assert_eq!(this.status_of(row, this.palette()).0, "Paused", "{id}");
        });
        send_text(&workspace, &mut visual, "carry on");
        let (acts, creates) = sent(&mut commands);
        assert_eq!(acts, ["carry on"], "{id}");
        assert!(creates.is_empty(), "{id}: not resumed from here");
        let mut sending = view.clone();
        sending.sessions.sending.push((number, id.into()));
        show(&workspace, &mut visual, sending);
        workspace.read_with(&visual, |this, _| {
            let row = this.selected_session().unwrap();
            assert_eq!(this.status_of(row, this.palette()).0, state, "{id}");
        });
        show(
            &workspace,
            &mut visual,
            refused(&view, number, id, "carry on", ENDED),
        );
        let (_, creates) = sent(&mut commands);
        assert!(creates.is_empty(), "{id}: nor once refused");
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value(), "carry on", "{id}");
        });
    }
}

/// Queueing waits for a running turn: a paused one has none, and is not
/// woken by it.
#[gpui::test]
fn queueing_to_a_paused_manager_sends_nothing(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused_by_closing("m"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("later", window, cx));
            this.submit(Submit::Queue, window, cx);
        })
    });
    while let Ok(command) = commands.try_effect() {
        assert!(!matches!(command, Command::Act { .. } | Command::Create(_)));
    }
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "later");
    });
}

/// The user's explicit ask, and a linked machine's manager (whose hub takes
/// ours for a Peer), are resumed by name.
#[gpui::test]
fn history_resume_and_a_linked_machines_manager_resume_by_name(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, paused_by_closing("m"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let m = this.selected_session().unwrap().clone();
            this.open_to_resume(&m, window, cx);
        })
    });
    send_text(&workspace, &mut visual, "carry on");
    let (acts, creates) = sent(&mut commands);
    assert!(acts.is_empty());
    assert_eq!(creates[0].resume_session_id.as_deref(), Some("m"));

    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut linked = session("hub:box/m", "stopped");
    linked.wake_target = true;
    let mut view = fleet(vec![linked], "hub:box/m");
    view.sessions.set_open(Some(open_set(&["hub:box/m"], &[])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view);
    send_text(&workspace, &mut visual, "carry on");
    let (acts, creates) = sent(&mut commands);
    assert!(acts.is_empty());
    assert_eq!(creates.len(), 1);
}

/// The hub resumed it with the message, but the provider then found no
/// conversation: the message comes back, as from a resume of this client's.
#[gpui::test]
fn a_message_the_hub_resumed_with_comes_back_refused(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = paused_by_closing("m");
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let resumed = wks_native::sessions::state::Delivered {
        resumed: true,
        went_to: None,
    };
    let mut up = delivered(&view, 1, "m", resumed);
    let row = |view: &mut View, mode: &str, refused: bool| {
        let row = &mut Arc::make_mut(&mut view.sessions.roster)[0];
        *row = session("m", mode);
        row.wake_target = true;
        row.status.resume_refused = refused;
    };
    row(&mut up, "responding", false);
    show(&workspace, &mut visual, up.clone());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "", "delivered");
        assert!(watched(this, "m"));
    });
    row(&mut up, "stopped", true);
    show(&workspace, &mut visual, up);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value(), "carry on");
        assert!(no_conversation_said(this) && !watched(this, "m"));
    });
}

/// It went to the manager that replaced this one: the window follows it
/// there and says so. Should that one's provider refuse, the message waits
/// in the composer of the session it went to.
#[gpui::test]
fn a_replaced_managers_message_is_followed_to_its_successor(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = paused_by_closing("m");
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    sent(&mut commands);
    let routed = wks_native::sessions::state::Delivered {
        resumed: true,
        went_to: Some("n".into()),
    };
    show(&workspace, &mut visual, delivered(&view, 1, "m", routed));
    let followed = std::iter::from_fn(|| commands.try_effect().ok())
        .any(|c| matches!(c, Command::Select(id) if id == "n"));
    assert!(followed);
    workspace.read_with(&visual, |this, cx| {
        assert!(
            this.extras.notice.starts_with("Sent to "),
            "{}",
            this.extras.notice
        );
        assert_eq!(this.composer.read(cx).value(), "");
        assert!(watched(this, "n") && !watched(this, "m"));
    });
    let mut gone = paused_by_closing("m");
    let row = &mut Arc::make_mut(&mut gone.sessions.roster)[3];
    row.mode = Some(wks_native::kernel::SessionMode::Stopped);
    row.status.resume_refused = true;
    workspace.update(&mut visual, |this, _| {
        for resume in &mut this.extras.resumes {
            resume.seen_live();
        }
    });
    show(&workspace, &mut visual, gone);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.drafts.get("n").map(String::as_str), Some("carry on"));
        assert!(!this.drafts.contains_key("m"));
    });
}
