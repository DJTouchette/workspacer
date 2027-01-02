//! Unsent text outlives the window: drafts, half-typed answers and a new
//! session's first message are read back after a restart, and gone once sent
//! or their session is deleted.
use super::*;
use wks_native::kernel::Provider;
use wks_native::requests::{ContextRequest, SessionsRequest};
use wks_native::shell::navigation::Settings;

/// The settings file of one test, in a folder of its own.
struct Home(std::path::PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wks-kept-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self, workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
        let path = self.0.join("native-settings.json");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.configure_settings(Settings::default(), Some(path), "hub".into(), window, cx);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    }

    fn file(&self) -> String {
        std::fs::read_dir(self.0.join("native-drafts"))
            .into_iter()
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn type_in(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
            this.keep_drafts_soon(cx);
        })
    });
    // As long as a crash could come after typing and lose nothing.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
}

#[gpui::test]
fn drafts_come_back_after_a_restart(cx: &mut TestAppContext) {
    let home = Home::new("restart");
    {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        home.open(&workspace, &mut visual, state("a"));
        type_in(&workspace, &mut visual, "for alpha");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(state("b")), window, cx);
                this.prompt
                    .update(cx, |input, cx| input.set_value("a new task", window, cx));
            })
        });
        type_in(&workspace, &mut visual, "for beta");
        // The window is not closed: this is a crash.
    }
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, state("b"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert_eq!(this.composer.read(cx).value().as_ref(), "for beta");
            assert_eq!(this.prompt.read(cx).value().as_ref(), "a new task");
            this.update_view(Arc::new(state("a")), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "for alpha");
        })
    });
    // Sent (the composer is empty again), it is gone from the disk too.
    type_in(&workspace, &mut visual, "");
    assert!(!home.file().contains("for alpha"), "{}", home.file());
    assert!(home.file().contains("for beta"));

    // Deleted for good, its draft goes with it.
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Sessions(SessionsRequest::ForgetSession {
            session: "b".into(),
        }),
        1,
        serde_json::json!({"ok": true}),
    );
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
    assert!(!home.file().contains("for beta"), "{}", home.file());
}

#[gpui::test]
fn a_draft_is_written_when_the_app_quits_at_once(cx: &mut TestAppContext) {
    let home = Home::new("quit");
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, state("a"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("last words", window, cx));
            this.save_kept_drafts(cx);
        })
    });
    assert!(home.file().contains("last words"));
}

#[gpui::test]
fn half_typed_answers_come_back_but_secrets_are_never_written(cx: &mut TestAppContext) {
    let home = Home::new("answers");
    let asked = || {
        let mut view = question_state();
        let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
        session.questions = Some(wks_native::wire::dto::session::question_set(
            &serde_json::json!([
                {"question":"Which?","options":[{"label":"One"},{"label":"Two"}]},
                {"question":"Why?","options":[]},
                {"question":"Token?","options":[],"secret":true}
            ]),
        ));
        view
    };
    {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        home.open(&workspace, &mut visual, asked());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.extras.selected_options[0].insert(1);
                for (ix, text) in [(1, "because it"), (2, "hunter2")] {
                    this.extras.answers[ix]
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                }
                // Another session and back keeps them as well.
                this.update_view(Arc::new(state("b")), window, cx);
                this.update_view(Arc::new(asked()), window, cx);
                assert_eq!(
                    this.extras.answers[1].read(cx).value().as_ref(),
                    "because it"
                );
                this.save_kept_drafts(cx);
            })
        });
    }
    assert!(home.file().contains("because it"));
    assert!(!home.file().contains("hunter2"), "{}", home.file());

    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, asked());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert_eq!(
                this.question_answers(cx),
                vec!["Two", "because it", ""],
                "as they were left"
            );
            // Answered: nothing of it stays.
            this.extras.answers_sent = true;
            this.save_kept_drafts(cx);
            assert!(!home.file().contains("because it"));
            // Over, and the same words asked again on this window: fresh.
            this.extras.answers_sent = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.update_view(Arc::new(asked()), window, cx);
            assert_eq!(this.question_answers(cx), vec!["", "", ""]);
        })
    });
}

/// Quotes waiting above the composer are part of the draft: they come back
/// with it, alone too, and go when they are removed.
#[gpui::test]
fn quotes_above_the_composer_come_back_after_a_restart(cx: &mut TestAppContext) {
    let home = Home::new("quotes");
    let settle = |visual: &mut VisualTestContext| {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
    };
    {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        home.open(&workspace, &mut visual, state("b"));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.add_quote("only a quote".into(), window, cx);
                this.update_view(Arc::new(state("a")), window, cx);
            })
        });
        type_in(&workspace, &mut visual, "about this");
        // Nothing else is typed after the quote, and then it crashes.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.add_quote("first passage".into(), window, cx);
                this.add_quote("second\npassage".into(), window, cx);
            })
        });
        settle(&mut visual);
    }
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, state("a"));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "about this");
        assert_eq!(this.draft_quotes(), ["first passage", "second\npassage"]);
        assert_eq!(this.unsent().quotes["b"], ["only a quote"]);
    });
    click(&mut visual, "remove-quote-0");
    settle(&mut visual);
    assert!(!home.file().contains("first passage"), "{}", home.file());
    assert!(home.file().contains("second"));

    // Another hub's quotes never show here.
    let other = home.0.join("native-settings.json");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.configure_settings(Settings::default(), Some(other), "two".into(), window, cx);
            assert!(this.draft_quotes().is_empty());
        })
    });

    // Deleted for good, a session's quotes go with it.
    home.open(&workspace, &mut visual, state("a"));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Sessions(SessionsRequest::ForgetSession {
            session: "b".into(),
        }),
        1,
        serde_json::json!({"ok": true}),
    );
    settle(&mut visual);
    assert!(!home.file().contains("only a quote"), "{}", home.file());
    assert!(home.file().contains("second"));
}

/// A resume on its way to the hub has let go of its text; its quotes are not
/// written down alone, to be sent a second time after a restart. Refused, both
/// are kept again.
#[gpui::test]
fn quotes_a_resume_carries_are_not_kept_without_its_text(cx: &mut TestAppContext) {
    use super::kept_sessions::{fleet, read_conversation, send_text, session, show, taken};
    let home = Home::new("resume");
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("a", "stopped")], "a");
    read_conversation(&mut view, &[]);
    home.open(&workspace, &mut visual, view.clone());
    workspace.update(&mut visual, |this, cx| {
        this.hold_quote("a", "a passage".into(), cx);
        this.save_kept_drafts(cx);
    });
    assert!(home.file().contains("a passage"));
    send_text(&workspace, &mut visual, "my reply");
    workspace.update(&mut visual, |this, cx| {
        assert!(this.extras.resume_out.is_some(), "on its way");
        this.save_kept_drafts(cx);
    });
    assert!(!home.file().contains("a passage"), "{}", home.file());

    view = taken(&view, 1, "a");
    view.launch.spawn_receipt.as_mut().unwrap().error = Some("no".into());
    show(&workspace, &mut visual, view);
    workspace.update(&mut visual, |this, cx| this.save_kept_drafts(cx));
    let kept = home.file();
    assert!(
        kept.contains("a passage") && kept.contains("my reply"),
        "{kept}"
    );
}

/// A provider switch takes the quotes to the new session with the draft.
#[gpui::test]
fn quotes_follow_the_draft_to_another_provider(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.launch.handoff_receipt = Some(wks_native::launch::handoff::HandoffReceipt {
        number: 1,
        source: "a".into(),
        provider: "codex".into(),
        successor: Some("b".into()),
        brief: None,
        error: None,
        switched: true,
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.hold_quote("a", "one".into(), cx);
            this.hold_quote("a", "two".into(), cx);
            this.hold_quote("b", "two".into(), cx);
            this.hold_quote("b", "three".into(), cx);
            this.update_view(Arc::new(view), window, cx);
            assert_eq!(this.unsent().quotes["b"], ["one", "two", "three"]);
            assert!(!this.unsent().quotes.contains_key("a"));
        })
    });
}

fn login() -> wks_native::workspace::references::Choice {
    let mut other = Session {
        id: "run".into(),
        label: "Login".into(),
        mode: Some("input".into()),
        ..Default::default()
    };
    other.telemetry.last_activity_ms = Some(1);
    let mut roster = state("a").sessions.roster.to_vec();
    roster.push(other);
    let title = |s: &Session| s.title().to_owned();
    let found =
        wks_native::workspace::session_mentions::offers(&roster, "a", "login", title, |_| true);
    wks_native::workspace::references::Choice::session(&found[0])
}

/// A session picked into a draft is still named after a restart, but not once
/// its name is gone from the text.
#[gpui::test]
fn a_session_named_in_a_draft_comes_back_after_a_restart(cx: &mut TestAppContext) {
    let home = Home::new("named");
    {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        home.open(&workspace, &mut visual, state("a"));
        workspace.update(&mut visual, |this, _| this.add_draft_ref(login()));
        type_in(&workspace, &mut visual, "as in session \"Login\"");
    }
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, state("a"));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.draft_refs(cx), [login()]);
        let text = this.attachment_text("a", this.composer.read(cx).value().as_ref());
        assert!(text.contains("id run)"), "{text}");
    });
    type_in(&workspace, &mut visual, "as in session");
    assert!(!home.file().contains("get_conversation"), "{}", home.file());
}

/// A provider switch takes the picks along, but names no session to an agent
/// without the hub's tools.
#[gpui::test]
fn picks_follow_the_draft_to_another_provider(cx: &mut TestAppContext) {
    for (provider, kept) in [(Provider::Codex, 1), (Provider::from("gemini"), 0)] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster)[1].provider = provider;
        view.launch.handoff_receipt = Some(wks_native::launch::handoff::HandoffReceipt {
            number: 1,
            source: "a".into(),
            provider: "codex".into(),
            successor: Some("b".into()),
            brief: None,
            error: None,
            switched: true,
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(state("a")), window, cx);
                this.add_draft_ref(login());
                this.composer.update(cx, |input, cx| {
                    input.set_value("as in session \"Login\"", window, cx)
                });
                this.update_view(Arc::new(view), window, cx);
                assert_eq!(this.refs_in("b", &this.unsent().drafts["b"]).len(), kept);
                assert!(!this.unsent().picked.contains_key("a"));
            })
        });
    }
}

#[gpui::test]
fn attached_files_come_back_after_a_restart(cx: &mut TestAppContext) {
    use wks_native::sessions::kept_drafts::KeptFile;
    let home = Home::new("files");
    let file = |name: &str, at: i64| KeptFile {
        name: name.into(),
        path: format!("/up/f-{at}-0123abcd-{name}"),
        size: Some(7),
    };
    let now = wks_native::conversation::timing::now_ms();
    let held = [file("build.log", now)];
    {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        home.open(&workspace, &mut visual, state("a"));
        workspace.update(&mut visual, |this, _| {
            this.hold_files("a", &held);
            // The hub removed this one since.
            this.hold_files("a", &[file("old.log", 1000)]);
            this.hold_files("new", &held);
        });
        type_in(&workspace, &mut visual, "");
    }
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    home.open(&workspace, &mut visual, state("a"));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.held_files("a"), held);
        assert_eq!(this.held_files("new"), held);
    });
    // Removed, nothing of it stays on the disk.
    workspace.update(&mut visual, |this, _| this.unsent_mut().attachments.clear());
    type_in(&workspace, &mut visual, "");
    assert_eq!(home.file(), "");
}
