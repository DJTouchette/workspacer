//! Pre-warm: a paused Claude stream session opened to resume, or whose
//! composer takes focus, asks the controller to start its CLI with no
//! message; switching away lets it go; the message that resumes it adopts it.
use super::*;
use wks_native::kernel::Transport;

fn paused(id: &str) -> Session {
    Session {
        id: id.into(),
        label: id.to_uppercase(),
        mode: Some("stopped".into()),
        provider: "claude".into(),
        transport: Transport::Stream,
        cwd: "/work/project".into(),
        model: "sonnet".into(),
        permission_mode: "acceptEdits".into(),
        ..Default::default()
    }
}

fn fleet(sessions: Vec<Session>, selected: &str) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    let ids = sessions
        .iter()
        .map(|s| (s.id.to_string(), serde_json::json!(1)))
        .collect::<serde_json::Map<_, _>>();
    view.sessions.roster = Arc::new(sessions);
    view.sessions.set_open(Some(
        wks_native::wire::dto::session_sets::open_set(
            &serde_json::json!({"version":1,"open":ids,"ended":{}}),
        )
        .unwrap(),
    ));
    view
}

/// What the window asked the controller to keep warm, in order (`None`:
/// nothing), and any launch it sent.
fn prewarms(
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> (Vec<Option<NewSession>>, Vec<NewSession>) {
    let (mut warm, mut created) = (Vec::new(), Vec::new());
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::Prewarm(request) => warm.push(request),
            Command::Create(request) => created.push(request),
            _ => {}
        }
    }
    (warm, created)
}

fn ids(warm: &[Option<NewSession>]) -> Vec<Option<String>> {
    warm.iter()
        .map(|r| r.as_ref().and_then(|r| r.resume_session_id.clone()))
        .collect()
}

#[gpui::test]
fn opening_a_paused_session_prewarms_it_until_switching_away_and_its_message_adopts_it(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = fleet(vec![paused("a"), paused("b")], "a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx);
            let a = this.view.sessions.roster[0].clone();
            this.open_to_resume(&a, window, cx);
        })
    });
    visual.run_until_parked();
    let (warm, created) = prewarms(&mut commands);
    assert_eq!(ids(&warm), vec![Some("a".into())], "opening pre-warms it");
    let request = warm[0].as_ref().unwrap();
    assert!(request.message.is_empty(), "no message is sent");
    assert_eq!(request.provider, Provider::Claude);
    assert!(created.is_empty());

    // Another session selected: the pre-warm goes, once.
    let mut elsewhere = view.clone();
    elsewhere.sessions.selected = Some("b".into());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(elsewhere.clone()), window, cx);
            this.update_view(Arc::new(elsewhere), window, cx);
        })
    });
    visual.run_until_parked();
    assert_eq!(
        ids(&prewarms(&mut commands).0),
        vec![None],
        "switching away discards"
    );

    // Back, and its composer focused: pre-warmed again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx);
            window.focus(&this.focus);
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // What the input emits once focus lands (on the next frame).
            this.composer.update(cx, |input, cx| {
                input.focus(window, cx);
                cx.emit(gpui_component::input::InputEvent::Focus);
            });
        })
    });
    visual.run_until_parked();
    assert_eq!(
        ids(&prewarms(&mut commands).0),
        vec![Some("a".into())],
        "switching back pre-warms again"
    );

    // The message resumes the same session with the same launch: no
    // discard first, and no second pre-warm after.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("pick up", window, cx));
            this.send(&SendMessage, window, cx);
            this.update_view(Arc::new(view.clone()), window, cx);
        })
    });
    visual.run_until_parked();
    let (warm, created) = prewarms(&mut commands);
    assert!(
        warm.is_empty(),
        "the launch adopts the pre-warm: {:?}",
        ids(&warm)
    );
    let mut resume = created.into_iter().next().expect("send resumes");
    assert_eq!(resume.message, "pick up");
    resume.message.clear();
    assert_eq!(
        resume.params().unwrap(),
        request.params().unwrap(),
        "the resume asks for the launch that was pre-warmed"
    );
}

#[gpui::test]
fn only_a_paused_claude_stream_session_on_this_hub_is_prewarmed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut pty = paused("pty");
    pty.transport = Transport::Pty;
    let mut codex = paused("codex");
    codex.provider = Provider::Codex;
    let peer = paused("hub:laptop/remote");
    let mut lookout = paused("lookout");
    lookout.lookout = true;
    let sessions = vec![pty, codex, peer, lookout, paused("off")];
    for (id, off) in [
        ("pty", false),
        ("codex", false),
        ("hub:laptop/remote", false),
        ("lookout", false),
        ("off", true),
    ] {
        let view = fleet(sessions.clone(), id);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                if off {
                    this.extras.hub_settings = Some(Arc::new(Default::default()));
                }
                this.update_view(Arc::new(view), window, cx);
                let session = this.selected_session().unwrap().clone();
                this.open_to_resume(&session, window, cx);
            })
        });
        visual.run_until_parked();
        let (warm, _) = prewarms(&mut commands);
        assert!(warm.iter().all(Option::is_none), "{id}: {:?}", ids(&warm));
    }
}

/// Idle shutdown pausing the session on screen is no ask to warm it: its
/// composer was focused while it ran, and nothing is pre-warmed when it
/// pauses. Focusing the composer again, once it is paused, is.
#[gpui::test]
fn idle_shutdown_pausing_the_open_session_does_not_prewarm_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut running = paused("a");
    running.mode = Some("input".into());
    let live = fleet(vec![running], "a");
    let focus_composer = |visual: &mut gpui::VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer.update(cx, |input, cx| {
                    input.focus(window, cx);
                    cx.emit(gpui_component::input::InputEvent::Focus);
                });
            })
        });
        visual.run_until_parked();
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(live.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    focus_composer(&mut visual);
    let (warm, _) = prewarms(&mut commands);
    assert!(warm.iter().all(Option::is_none), "{:?}", ids(&warm));

    // The engine's idle shutdown stops it; the hub lists it paused.
    let stopped = fleet(vec![paused("a")], "a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(stopped.clone()), window, cx);
            this.update_view(Arc::new(stopped), window, cx);
        })
    });
    visual.run_until_parked();
    let (warm, created) = prewarms(&mut commands);
    assert!(
        warm.iter().all(Option::is_none) && created.is_empty(),
        "pausing is no ask: {:?}",
        ids(&warm)
    );

    focus_composer(&mut visual);
    assert_eq!(
        ids(&prewarms(&mut commands).0),
        vec![Some("a".into())],
        "focusing the paused session's composer is"
    );
}

/// A composer focused while its session ran and still focused once idle
/// shutdown paused it never takes focus again: the first text typed into
/// it, now that it is paused, asks for the pre-warm instead (once). The
/// pause itself, and the composer cleared or refilled without focus, ask
/// nothing.
#[gpui::test]
fn typing_into_a_paused_sessions_still_focused_composer_prewarms_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut running = paused("a");
    running.mode = Some("input".into());
    let live = fleet(vec![running], "a");
    let type_text = |visual: &mut gpui::VisualTestContext, text: &'static str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            })
        });
        visual.run_until_parked();
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(live.clone()), window, cx);
            this.composer.update(cx, |input, cx| {
                input.focus(window, cx);
                cx.emit(gpui_component::input::InputEvent::Focus);
            });
        })
    });
    visual.run_until_parked();
    type_text(&mut visual, "while it runs");
    type_text(&mut visual, "");
    let (warm, _) = prewarms(&mut commands);
    assert!(warm.iter().all(Option::is_none), "{:?}", ids(&warm));

    // Idle shutdown pauses it; the composer keeps focus throughout.
    let stopped = fleet(vec![paused("a")], "a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(stopped.clone()), window, cx);
            this.update_view(Arc::new(stopped.clone()), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        visual.update(|window, cx| workspace
            .read(cx)
            .composer
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)),
        "still focused"
    );
    let (warm, created) = prewarms(&mut commands);
    assert!(
        warm.iter().all(Option::is_none) && created.is_empty(),
        "pausing is no ask: {:?}",
        ids(&warm)
    );

    type_text(&mut visual, "p");
    assert_eq!(
        ids(&prewarms(&mut commands).0),
        vec![Some("a".into())],
        "typing into it, paused, is"
    );
    type_text(&mut visual, "pi");
    type_text(&mut visual, "pick");
    assert!(prewarms(&mut commands).0.is_empty(), "asked once");

    // Without focus, text put into the composer asks nothing.
    let mut elsewhere = fleet(vec![paused("a"), paused("b")], "b");
    elsewhere.sessions.selected = Some("b".into());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(elsewhere.clone()), window, cx);
            this.update_view(Arc::new(elsewhere), window, cx);
            window.focus(&this.focus);
        })
    });
    visual.run_until_parked();
    assert_eq!(ids(&prewarms(&mut commands).0), vec![None], "switched away");
    type_text(&mut visual, "a draft put back");
    assert!(
        prewarms(&mut commands).0.is_empty(),
        "unfocused text is no ask"
    );
}

/// A session the user ended reads Ended, and its message goes to the hub,
/// which may route it elsewhere: typing into its composer warms nothing.
/// Only a paused one, or one opened from History's Resume, is warmed.
#[gpui::test]
fn typing_into_an_ended_sessions_composer_prewarms_nothing(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut ended = fleet(vec![paused("a")], "a");
    ended.sessions.set_open(Some(
        wks_native::wire::dto::session_sets::open_set(
            &serde_json::json!({"version":2,"open":{"a":1},"ended":{"a":1}}),
        )
        .unwrap(),
    ));
    // Its conversation is on screen.
    ended.conversation.transcript.seq = Some(1);
    ended.conversation.transcript.rows.push_back(Arc::new(
        wks_native::conversation::transcript::Row {
            role: "Assistant".into(),
            text: "Done.".into(),
            ..Default::default()
        },
    ));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(ended.clone()), window, cx);
            this.composer.update(cx, |input, cx| {
                input.focus(window, cx);
                input.set_value("one more thing", window, cx);
            });
        })
    });
    visual.run_until_parked();
    let (warm, created) = prewarms(&mut commands);
    assert!(
        warm.iter().all(Option::is_none) && created.is_empty(),
        "{:?}",
        ids(&warm)
    );
}
