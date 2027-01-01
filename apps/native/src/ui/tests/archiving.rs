//! Archiving: shared through the hub; archiving a live session ends its agent.
use super::*;

/// Long enough that an archive can no longer be undone.
fn lapse(visual: &mut VisualTestContext) {
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(7));
    visual.run_until_parked();
}

fn toggle(this: &mut Workspace, id: &str, cx: &mut Context<Workspace>) {
    this.set_archived(id, !this.archived(id), cx);
}

#[gpui::test]
fn sidebar_archive_hides_session_and_ends_its_agent_without_selecting_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let path = std::env::temp_dir().join(format!("native-archive-{}.json", std::process::id()));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = Some(path.clone());
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("keep draft", window, cx));
        });
    });
    visual.run_until_parked();
    let archive = visual.debug_bounds("sidebar-archive-1").unwrap();
    visual.simulate_click(archive.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx), vec![0]);
        assert_eq!(this.view.selected_id(), Some("a"));
        assert_eq!(this.composer.read(cx).value().as_ref(), "keep draft");
    });
    // The live agent is ended (the hub's `sessions.signal`), nothing else:
    // no select, no act on the selected session.
    let sent = archive_effects(&mut commands);
    assert!(
        matches!(&sent[..], [Command::Request(ContextRequest::Sessions(wks_native::requests::SessionsRequest::EndSession { session, .. }))] if session == "b"),
        "unexpected effects: {}",
        sent.len()
    );
    assert_eq!(Settings::load(&path).unwrap().archived["test"], vec!["b"]);
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            toggle(this, "b", cx);
            assert_eq!(this.visible_sessions(cx), vec![0, 1]);
        })
    });
    // Later saves (teardown included) would write it back.
    visual.update(|_, cx| workspace.update(cx, |this, _| this.settings_path = None));
    let _ = std::fs::remove_file(path);
}

#[gpui::test]
fn archiving_the_open_session_opens_the_next_then_the_new_agent_screen(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // A real workspace: the demo never offers the New Agent screen.
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("b")), window, cx);
        });
    });
    visual.run_until_parked();
    let archive = visual.debug_bounds("sidebar-archive-1").unwrap();
    visual.simulate_click(archive.center(), gpui::Modifiers::default());
    let sent = archive_effects(&mut commands);
    assert!(
        sent.iter()
            .any(|c| matches!(c, Command::Select(id) if id == "a")),
        "the remaining session should open"
    );
    // With nothing left to open, the New Agent screen replaces the transcript.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.archive_from_ui("a", window, cx);
            assert!(this.new_session, "the New Agent screen should open");
        })
    });
}

pub(super) fn archive_doc(
    version: i64,
    ids: &[&str],
) -> Option<wks_native::sessions::sets::ArchiveSet> {
    let archived: serde_json::Map<_, _> = ids
        .iter()
        .map(|id| (id.to_string(), serde_json::json!(1)))
        .collect();
    Some(
        wks_native::wire::dto::session_sets::archive_set(
            &serde_json::json!({"version":version,"archived":archived}),
        )
        .unwrap(),
    )
}

#[gpui::test]
fn sidebar_archive_is_shared_through_the_hub_and_ends_the_agent(cx: &mut TestAppContext) {
    use wks_native::{
        controller::ArchiveReceipt, requests::ContextRequest, requests::SessionsRequest,
    };
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let path =
        std::env::temp_dir().join(format!("native-shared-archive-{}.json", std::process::id()));
    let with = |version, ids: &[&str], receipts: Vec<ArchiveReceipt>| {
        let mut view = state("a");
        view.sessions.set_archive(archive_doc(version, ids));
        view.sessions.archive_receipts = receipts.into();
        Arc::new(view)
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = Some(path.clone());
            this.update_view(with(1, &[], vec![]), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("keep draft", window, cx));
        });
    });
    visual.run_until_parked();
    let _ = archive_effects(&mut commands);
    let archive = visual.debug_bounds("sidebar-archive-1").unwrap();
    visual.simulate_click(archive.center(), gpui::Modifiers::default());
    // Hidden at once, selection and draft untouched. The effects are the
    // agent's end, then the hub archive request: no select or local copy.
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx), vec![0]);
        assert_eq!(this.view.selected_id(), Some("a"));
        assert_eq!(this.composer.read(cx).value().as_ref(), "keep draft");
        assert!(this.settings.archived.get("test").is_none_or(Vec::is_empty));
    });
    let sent = archive_effects(&mut commands);
    assert!(
        matches!(&sent[..], [
            Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { session: ended, .. })),
            Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive { session, archived: true })),
        ] if ended == "b" && session == "b"),
        "unexpected effects: {}",
        sent.len()
    );
    let ok = |number, archived| ArchiveReceipt {
        number,
        session: "b".into(),
        archived,
        error: None,
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // The hub confirms; then the web restores it.
            this.update_view(with(2, &["b"], vec![ok(1, true)]), window, cx);
            assert_eq!(this.visible_sessions(cx), vec![0]);
            assert!(this.extras.archive_pending.is_empty());
            this.update_view(with(3, &[], vec![ok(1, true)]), window, cx);
            assert_eq!(this.visible_sessions(cx), vec![0, 1]);
            // A refused archive comes back into the list and says why.
            toggle(this, "b", cx);
            assert_eq!(this.visible_sessions(cx), vec![0]);
            let mut failed = ok(2, true);
            failed.error = Some("denied".into());
            this.update_view(with(3, &[], vec![ok(1, true), failed]), window, cx);
            assert_eq!(this.visible_sessions(cx), vec![0, 1]);
            assert!(this.extras.notice.contains("denied"));
        })
    });
    // Restoring never starts or stops anything; re-archiving ends it again.
    assert!(archive_effects(&mut commands).iter().all(|c| matches!(
        c,
        Command::Request(
            ContextRequest::Sessions(SessionsRequest::SetArchive { .. })
                | ContextRequest::Sessions(SessionsRequest::EndSession { .. })
        )
    )));
    // Later saves (teardown included) would write it back.
    visual.update(|_, cx| workspace.update(cx, |this, _| this.settings_path = None));
    let _ = std::fs::remove_file(path);
}

#[gpui::test]
fn device_archives_move_to_the_hub_once_and_stay_hidden(cx: &mut TestAppContext) {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::SessionsRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let path = std::env::temp_dir().join(format!(
        "native-archive-migrate-{}.json",
        std::process::id()
    ));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = Some(path.clone());
            this.settings
                .archived
                .insert("test".into(), vec!["a".into()]);
            let mut view = state("b");
            view.sessions.set_archive(archive_doc(1, &[]));
            this.update_view(Arc::new(view.clone()), window, cx);
            assert_eq!(this.visible_sessions(cx), vec![1]);
            // A second update before the hub answers does not resend.
            this.update_view(Arc::new(view), window, cx);
        })
    });
    let sent = archive_effects(&mut commands);
    assert!(
        matches!(&sent[..], [Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive { session, archived: true }))] if session == "a"),
        "unexpected effects: {}",
        sent.len()
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("b");
            view.sessions.set_archive(archive_doc(2, &["a"]));
            this.update_view(Arc::new(view), window, cx);
            // Now the hub holds it: the device copy is gone, still hidden.
            assert!(!this.settings.archived.contains_key("test"));
            assert_eq!(this.visible_sessions(cx), vec![1]);
        })
    });
    assert!(Settings::load(&path).unwrap().archived.is_empty());
    // Later saves (teardown included) would write it back.
    visual.update(|_, cx| workspace.update(cx, |this, _| this.settings_path = None));
    let _ = std::fs::remove_file(path);
}

#[gpui::test]
fn archive_restore_during_migration_serializes_writes_and_preserves_the_latest_click(
    cx: &mut TestAppContext,
) {
    use wks_native::controller::ArchiveReceipt;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.settings
                .archived
                .insert("test".into(), vec!["a".into()]);
            let mut next = state("a");
            next.sessions.set_archive(archive_doc(1, &[]));
            this.update_view(Arc::new(next), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("retain draft", window, cx));
            toggle(this, "a", cx); // restore while migration write is in flight
            assert!(!this.archived("a"));
        })
    });
    let first = archive_effects(&mut commands);
    assert!(
        matches!(&first[..], [Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive { session, archived: true }))] if session == "a")
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.sessions.set_archive(archive_doc(2, &["a"]));
            next.sessions.archive_receipts.push_back(ArchiveReceipt {
                number: 1,
                session: "a".into(),
                archived: true,
                error: None,
            });
            this.update_view(Arc::new(next), window, cx);
            assert!(!this.archived("a"));
            toggle(this, "a", cx); // archive then restore while restore is in flight
            toggle(this, "a", cx);
            assert!(!this.archived("a"));
        })
    });
    // The archive click ended the live agent (a restore never revives it);
    // the hub sees only the latest choice.
    let second = archive_effects(&mut commands);
    let (ends, writes): (Vec<_>, Vec<_>) = second.iter().partition(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { .. }))
        )
    });
    assert!(
        matches!(&ends[..], [Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { session, .. }))] if session == "a")
    );
    assert!(
        matches!(&writes[..], [Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive { session, archived: false }))] if session == "a")
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.sessions.set_archive(archive_doc(3, &[]));
            next.sessions.archive_receipts.push_back(ArchiveReceipt {
                number: 2,
                session: "a".into(),
                archived: false,
                error: None,
            });
            this.update_view(Arc::new(next), window, cx);
            assert!(!this.archived("a"));
            assert!(this.extras.archive_pending.is_empty());
            assert_eq!(this.composer.read(cx).value().as_str(), "retain draft");
            assert_eq!(this.view.selected_id(), Some("a"));
        })
    });
    assert!(archive_effects(&mut commands).is_empty());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            toggle(this, "a", cx);
            let mut offline = state("a");
            offline.shell.connected = false;
            offline.sessions.set_archive(archive_doc(3, &[]));
            this.update_view(Arc::new(offline), window, cx);
            assert!(this.extras.archive_pending.is_empty());
            assert!(this.extras.archive_migrating.is_empty());
        })
    });
    let sent = archive_effects(&mut commands);
    assert!(matches!(
        &sent[..],
        [
            Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { .. })),
            Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive {
                archived: true,
                ..
            }))
        ]
    ));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            toggle(this, "a", cx);
            assert!(this.extras.notice.contains("Reconnect"));
            assert_eq!(this.composer.read(cx).value().as_str(), "retain draft");
        })
    });
    assert!(archive_effects(&mut commands).is_empty());
}

#[gpui::test]
fn archive_first_read_hides_rows_until_visibility_is_known(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut next = state("a");
            next.put_request(wks_native::requests::RequestState {
                number: 1,
                request: SessionsRequest::Archive.into(),
                loading: true,
                value: Arc::new(serde_json::Value::Null),
                error: None,
            });
            this.update_view(Arc::new(next.clone()), window, cx);
            assert!(this.visible_sessions(cx).is_empty());
            next.sessions.set_archive(archive_doc(1, &["a"]));
            this.update_view(Arc::new(next), window, cx);
            assert_eq!(this.visible_sessions(cx), vec![1]);
        })
    });
}

#[gpui::test]
fn archived_sessions_are_filtered_per_connection(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.settings
                .archived
                .insert("test".into(), vec!["a".into()]);
            assert_eq!(this.visible_sessions(cx), vec![1]);
            this.project_scope = "another-hub".into();
            assert_eq!(this.visible_sessions(cx), vec![0, 1]);
        })
    });
}

#[gpui::test]
fn archiving_a_stopped_session_or_restoring_one_never_signals(cx: &mut TestAppContext) {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::SessionsRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[1].mode = Some("stopped".into());
            view.sessions.set_archive(archive_doc(1, &[]));
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    let _ = archive_effects(&mut commands);
    visual.update(|_, cx| workspace.update(cx, |this, cx| toggle(this, "b", cx)));
    let sent = archive_effects(&mut commands);
    assert!(
        matches!(&sent[..], [Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive { session, archived: true }))] if session == "b"),
        "a stopped session is only hidden: {}",
        sent.len()
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            view.sessions.set_archive(archive_doc(2, &["b"]));
            Arc::make_mut(&mut view.sessions.roster)[1].mode = Some("stopped".into());
            view.sessions.archive_receipts = vec![wks_native::controller::ArchiveReceipt {
                number: 1,
                session: "b".into(),
                archived: true,
                error: None,
            }]
            .into();
            this.update_view(Arc::new(view), window, cx);
            toggle(this, "b", cx);
        })
    });
    assert!(
        archive_effects(&mut commands).iter().all(|c| !matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { .. }))
        )),
        "restoring never signals"
    );
}

/// An agent at work is hidden at once and only ended when the offer to undo
/// has lapsed; undone, it was never touched. The offer moves no row, and the
/// collapsed rail has it too.
#[gpui::test]
fn an_archive_can_be_undone(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    for session in Arc::make_mut(&mut view.sessions.roster) {
        session.mode = Some("responding".into());
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    let _ = archive_effects(&mut commands);
    let listed = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| this.visible_sessions(cx))
    };
    let first = visual.debug_bounds("sidebar-session-0");
    click(&mut visual, "sidebar-archive-1");
    assert_eq!(listed(&visual), [0]);
    assert_eq!(visual.debug_bounds("sidebar-session-0"), first);
    assert!(archive_effects(&mut commands).is_empty(), "not ended yet");
    click(&mut visual, "archive-undo-button-0");
    assert_eq!(listed(&visual), [0, 1]);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(30));
    visual.run_until_parked();
    assert!(archive_effects(&mut commands).is_empty(), "never ended");

    click(&mut visual, "sidebar-archive-1");
    click(&mut visual, "sidebar-toggle");
    click(&mut visual, "archive-undo-rail");
    click(&mut visual, "sidebar-toggle");
    assert_eq!(listed(&visual), [0, 1]);

    click(&mut visual, "sidebar-archive-1");
    lapse(&mut visual);
    let sent = archive_effects(&mut commands);
    assert!(
        sent.iter().any(
            |c| matches!(c, Command::Request(wks_native::requests::ContextRequest::Sessions(
            wks_native::requests::SessionsRequest::EndSession { session, .. })) if session == "b")
        ),
        "ended once the offer lapsed"
    );
    assert_eq!(listed(&visual), [0]);
}

/// The hub's archive holds `ids` after `receipts` (`(number, archived)`, of b).
fn hub_view(working: bool, ids: &[&str], receipts: &[(u64, bool)]) -> Arc<View> {
    let mut view = state("a");
    if working {
        Arc::make_mut(&mut view.sessions.roster)[1].mode = Some("responding".into());
    }
    view.sessions
        .set_archive(archive_doc(receipts.len() as i64 + 1, ids));
    let receipt = |&(number, archived): &(u64, bool)| wks_native::controller::ArchiveReceipt {
        number,
        session: "b".into(),
        archived,
        error: None,
    };
    view.sessions.archive_receipts = receipts.iter().map(receipt).collect();
    Arc::new(view)
}

/// What was asked of the hub about archiving b: `end`, or the value to set.
fn asked(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    use wks_native::requests::SessionsRequest;
    let name = |command| match command {
        Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession { .. })) => {
            "end".into()
        }
        Command::Request(ContextRequest::Sessions(SessionsRequest::SetArchive {
            archived,
            ..
        })) => archived.to_string(),
        _ => "other".into(),
    };
    archive_effects(commands).into_iter().map(name).collect()
}

/// One at rest is archived at once; undone before the hub has answered, or
/// after, it is restored there too. Restored elsewhere, the offer goes.
#[gpui::test]
fn the_archive_of_a_session_at_rest_is_restored(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, view: Arc<View>| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings_path = None;
                this.update_view(view, window, cx)
            })
        });
        visual.run_until_parked();
    };
    let state_of = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            (this.archived("b"), this.extras.archive_leaving.len())
        })
    };
    show(&mut visual, hub_view(false, &[], &[]));
    let _ = archive_effects(&mut commands);

    click(&mut visual, "sidebar-archive-1");
    assert_eq!(asked(&mut commands), ["end", "true"]);
    click(&mut visual, "archive-undo-button-0");
    assert_eq!(state_of(&visual), (false, 0));
    assert!(asked(&mut commands).is_empty(), "after the answer");
    show(&mut visual, hub_view(false, &["b"], &[(1, true)]));
    assert_eq!(state_of(&visual), (false, 0));
    assert_eq!(asked(&mut commands), ["false"]);
    show(&mut visual, hub_view(false, &[], &[(1, true), (2, false)]));

    click(&mut visual, "sidebar-archive-1");
    let receipts = [(1, true), (2, false), (3, true)];
    show(&mut visual, hub_view(false, &["b"], &receipts));
    assert_eq!(state_of(&visual), (true, 1));
    assert_eq!(asked(&mut commands), ["end", "true"]);
    click(&mut visual, "archive-undo-button-0");
    assert_eq!(asked(&mut commands), ["false"]);
    let receipts = [(1, true), (2, false), (3, true), (4, false)];
    show(&mut visual, hub_view(false, &[], &receipts));

    click(&mut visual, "sidebar-archive-1");
    let receipts = [(1, true), (2, false), (3, true), (4, false), (5, true)];
    show(&mut visual, hub_view(false, &["b"], &receipts));
    assert_eq!(state_of(&visual), (true, 1));
    show(&mut visual, hub_view(false, &[], &receipts));
    assert_eq!(state_of(&visual), (false, 0));
    lapse(&mut visual);
    assert_eq!(state_of(&visual), (false, 0));
}

/// Archived by another client while its offer stood, one at work stays so.
#[gpui::test]
fn a_lapsed_offer_never_restores(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, ids: &[&str]| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings_path = None;
                this.update_view(hub_view(true, ids, &[]), window, cx)
            })
        });
        visual.run_until_parked();
    };
    show(&mut visual, &[]);
    let _ = archive_effects(&mut commands);
    click(&mut visual, "sidebar-archive-1");
    show(&mut visual, &["b"]);
    assert!(asked(&mut commands).is_empty());
    lapse(&mut visual);
    assert_eq!(asked(&mut commands), ["end"]);
    workspace.read_with(&visual, |this, _| assert!(this.archived("b")));
}

/// The hub drops a chat's pin, Later or Done as it archives it: undone, the
/// chat goes back where it was, once the hub has it in the list again.
#[gpui::test]
fn an_undone_archive_keeps_the_chats_pin(cx: &mut TestAppContext) {
    use wks_native::requests::SessionsRequest;
    use wks_native::sessions::requests::TriageChange;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, view: Arc<View>, pinned: bool| {
        let mut view = Arc::unwrap_or_clone(view);
        let marks = match pinned {
            true => serde_json::json!({"version": 1, "pinned": {"b": {"order": 0, "at": 1}}}),
            false => serde_json::json!({"version": 2}),
        };
        view.sessions.set_triage(super::triage_view::triage(marks));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings_path = None;
                this.update_view(Arc::new(view), window, cx)
            })
        });
        visual.run_until_parked();
    };
    let pins = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        let pin = |command: &Command| {
            matches!(command, Command::Request(ContextRequest::Sessions(
                SessionsRequest::ChangeTriage { change: TriageChange::Pin { session } },
            )) if session == "b")
        };
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(pin)
            .count()
    };
    show(&mut visual, hub_view(false, &[], &[]), true);
    let row = workspace.read_with(&visual, |this, cx| {
        let listed = this.visible_sessions(cx);
        listed
            .iter()
            .position(|&ix| this.view.sessions.roster[ix].id == "b")
    });
    let row = ["sidebar-archive-0", "sidebar-archive-1"][row.unwrap()];
    click(&mut visual, row);
    show(&mut visual, hub_view(false, &["b"], &[(1, true)]), false);
    click(&mut visual, "archive-undo-button-0");
    assert_eq!(pins(&mut commands), 0, "not before the hub has it back");
    let receipts = [(1, true), (2, false)];
    show(&mut visual, hub_view(false, &[], &receipts), false);
    assert_eq!(pins(&mut commands), 1);
    show(&mut visual, hub_view(false, &[], &receipts), false);
    assert_eq!(pins(&mut commands), 0, "only once");
}
