//! Finished turns nobody opened: the hub's `sessionSeen` marks put a session
//! in Needs you as Finished, and looking at it on a focused window clears the
//! mark once.
use super::*;
use wks_native::{requests::SessionsRequest, shell::navigation::SessionSection};

pub(super) fn unseen(version: i64, ids: &[&str]) -> Option<wks_native::sessions::sets::UnseenSet> {
    let unseen: serde_json::Map<_, _> = ids
        .iter()
        .map(|id| (id.to_string(), serde_json::json!(1000)))
        .collect();
    Some(
        wks_native::wire::dto::session_sets::unseen_set(
            &serde_json::json!({"version":version,"unseen":unseen}),
        )
        .unwrap(),
    )
}

fn marks(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    archive_effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(wks_native::requests::ContextRequest::Sessions(
                SessionsRequest::MarkSeen { session },
            )) => Some(session),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_finished_turn_needs_you_until_it_is_looked_at_on_a_focused_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |view: View, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    let mut view = state("a");
    view.sessions.set_unseen(unseen(1, &["a", "b"]));
    show(view.clone(), &mut visual);
    workspace.read_with(&visual, |this, cx| {
        let sections = this.session_sections(cx);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].0, SessionSection::NeedsYou);
        let p = this.palette();
        assert_eq!(
            this.status_of(&this.view.sessions.roster[1], p).0,
            "Finished"
        );
    });
    // A background window is not looking at anything.
    assert!(marks(&mut commands).is_empty());
    visual.update(|window, _| window.activate_window());
    show(view.clone(), &mut visual);
    assert_eq!(marks(&mut commands), ["a"], "only the open session, once");
    show(view.clone(), &mut visual);
    assert!(
        marks(&mut commands).is_empty(),
        "not again for the same turn"
    );

    // The hub clears it: a, seen, is Idle and Inactive; b still needs you.
    view.sessions.set_unseen(unseen(2, &["b"]));
    show(view.clone(), &mut visual);
    workspace.read_with(&visual, |this, cx| {
        let p = this.palette();
        assert_eq!(this.status_of(&this.view.sessions.roster[0], p).0, "Idle");
        let sections = this.session_sections(cx);
        assert_eq!(sections[0], (SessionSection::NeedsYou, vec![(1, 0)]));
        assert_eq!(sections[1], (SessionSection::Inactive, vec![(0, 0)]));
    });
    // A session that is working again is Working, whatever its old mark.
    let mut working = view.clone();
    Arc::make_mut(&mut working.sessions.roster)[1].mode = Some("responding".into());
    show(working, &mut visual);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.session_sections(cx)[0].0, SessionSection::Working);
    });
    assert!(marks(&mut commands).is_empty());
}

/// The session being looked at on a focused window never reads Finished
/// while the hub clears its mark: once this window has asked for that turn
/// to be marked seen, it is seen here too, so the row does not flash into
/// Needs you for the round trip.
#[gpui::test]
fn the_watched_session_does_not_flash_finished(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |view: View, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    visual.update(|window, _| window.activate_window());
    let mut view = state("a");
    show(view.clone(), &mut visual);
    // a's turn ends while it is open: the hub has not cleared it yet.
    view.sessions.set_unseen(unseen(1, &["a", "b"]));
    show(view.clone(), &mut visual);
    assert_eq!(marks(&mut commands), ["a"]);
    workspace.read_with(&visual, |this, cx| {
        let p = this.palette();
        let s = &this.view.sessions.roster;
        assert_eq!(this.status_of(&s[0], p).0, "Idle", "being looked at");
        assert_eq!(this.status_of(&s[1], p).0, "Finished");
        let sections = this.session_sections(cx);
        assert_eq!(sections[0], (SessionSection::NeedsYou, vec![(1, 0)]));
    });
    // A later turn of the same session, finished while the window is away,
    // is Finished again.
    visual.deactivate_window();
    view.sessions.set_unseen(unseen(2, &["b"]));
    show(view.clone(), &mut visual);
    view.sessions.set_unseen(Some(
        wks_native::wire::dto::session_sets::unseen_set(
            &serde_json::json!({"version":3,"unseen":{"a":2000,"b":1000}}),
        )
        .unwrap(),
    ));
    show(view, &mut visual);
    workspace.read_with(&visual, |this, _| {
        let p = this.palette();
        assert_eq!(
            this.status_of(&this.view.sessions.roster[0], p).0,
            "Finished"
        );
    });
}

/// A finished-turn mark the hub refused, or sent on a connection that went
/// down, is not taken as made: the turn is marked again (a refusal only a
/// few times, so a hub that keeps refusing is not asked on every update),
/// and after a reconnect whatever is looked at is marked afresh.
#[gpui::test]
fn a_refused_or_lost_seen_mark_is_sent_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |view: View, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    visual.update(|window, _| window.activate_window());
    let mut view = state("a");
    view.sessions.set_unseen(unseen(1, &["a"]));
    show(view.clone(), &mut visual);
    assert_eq!(marks(&mut commands), ["a"]);
    // Each refusal of it is followed by one more mark, a bounded number
    // of times.
    for number in 1..=5 {
        view.sessions.mark_seen = wks_native::requests::Slot {
            answered: 0,
            number,
            request: Some(SessionsRequest::MarkSeen {
                session: "a".into(),
            }),
            loading: false,
            value: None,
            error: Some("sessionSeen.mark: store unavailable".into()),
        };
        show(view.clone(), &mut visual);
        show(view.clone(), &mut visual);
        let expected: &[&str] = if number <= 3 { &["a"] } else { &[] };
        assert_eq!(marks(&mut commands), expected, "refusal {number}");
    }
    // A reconnect: the mark may never have reached the hub.
    view.shell.connected = false;
    show(view.clone(), &mut visual);
    view.shell.connected = true;
    show(view.clone(), &mut visual);
    assert_eq!(
        marks(&mut commands),
        ["a"],
        "marked again after a reconnect"
    );
}

/// A session whose own turn ended while agents still do its work reads as
/// working, not Finished or Idle; a background shell is named without
/// hiding a finished turn.
#[gpui::test]
fn a_session_waiting_on_delegated_work_says_so(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions.set_unseen(unseen(1, &["a", "b"]));
    {
        let sessions = Arc::make_mut(&mut view.sessions.roster);
        // b spawned a Workspacer session that is mid-turn.
        sessions.push(Session {
            id: "worker".into(),
            parent_session_id: "b".into(),
            mode: Some("responding".into()),
            ..Default::default()
        });
        // a only runs a background shell.
        sessions[0].background_tasks = 1;
    }
    let show = |view: View, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    show(view.clone(), &mut visual);
    workspace.read_with(&visual, |this, cx| {
        let p = this.palette();
        let s = &this.view.sessions.roster;
        // Neither unopened turn is in Needs you while its work goes on.
        let sections = this.session_sections(cx);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].0, SessionSection::Working);
        assert_eq!(this.status_of(&s[1], p), ("Agents working", p.busy));
        assert!(this.shows_working(&s[1]));
        assert_eq!(this.status_of(&s[0], p).0, "Finished");
        assert!(!this.shows_working(&s[0]));
    });
    // Seen, the shell's session names its task; the worker done, b is Finished.
    view.sessions.set_unseen(unseen(2, &["b"]));
    Arc::make_mut(&mut view.sessions.roster)[2].mode = Some("input".into());
    show(view.clone(), &mut visual);
    workspace.read_with(&visual, |this, cx| {
        let p = this.palette();
        let s = &this.view.sessions.roster;
        assert_eq!(this.status_of(&s[0], p), ("Background task", p.busy));
        assert_eq!(this.status_of(&s[1], p).0, "Finished");
        assert!(!this.shows_working(&s[1]));
        assert_eq!(this.session_sections(cx)[0].0, SessionSection::NeedsYou);
    });
    // Offline, the last fleet seen proves nothing.
    view.shell.connected = false;
    Arc::make_mut(&mut view.sessions.roster)[2].mode = Some("responding".into());
    show(view, &mut visual);
    workspace.read_with(&visual, |this, _| {
        assert!(!this.shows_working(&this.view.sessions.roster[1]));
    });
}
