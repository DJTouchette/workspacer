//! A chat is marked the same wherever the sidebar shows it: its row, its
//! split, the rail, and Juno's own row.
use super::lookout_row::{live, roster_with_lookout, status, summary};
use super::split::{Fixture, four};
use super::*;
use wks_native::kernel::turn::{TurnEnd, TurnOutcome};

pub(super) fn ended(outcome: TurnOutcome) -> Option<TurnEnd> {
    Some(TurnEnd {
        outcome,
        reason: None,
        reply: None,
        at: 1000,
    })
}

#[gpui::test]
fn a_split_marks_its_chats_as_their_rows_do(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    for (outcome, color) in [
        (TurnOutcome::Failed, (|p| p.error) as fn(Palette) -> u32),
        (TurnOutcome::SignIn, |p| p.error),
        (TurnOutcome::Interrupted, |p| p.warning),
        (TurnOutcome::Limit, |p| p.warning),
        (TurnOutcome::Finished, |p| p.success),
    ] {
        let mut view = four("a");
        Arc::make_mut(&mut view.sessions.roster)[1].last_turn = ended(outcome);
        view.sessions
            .set_unseen(super::finished_turns::unseen(1, &["b"]));
        let window = f.window.clone();
        f.show_view(&window, view);
        window.read_with(&f.visual, |this, _| {
            let (p, session) = (this.palette(), &this.view.sessions.roster[1]);
            let mark = this.row_mark(session).unwrap();
            assert_eq!(tone_color(mark.tone(), p), color(p), "{outcome:?}");
            let split = this.split_chat_color(Some(session), p);
            assert_eq!(split, color(p), "{outcome:?}");
        });
    }
}

/// Juno's turn that failed or was cut off is marked and named on her row,
/// unless the fleet needs the user: then the line says that.
#[gpui::test]
fn junos_row_shows_a_turn_that_went_wrong(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for (outcome, mark, word, color) in [
        (
            TurnOutcome::Failed,
            "sidebar-lookout-failed",
            "Failed",
            (|p| p.error) as fn(Palette) -> u32,
        ),
        (
            TurnOutcome::Interrupted,
            "sidebar-lookout-waiting",
            "Interrupted",
            |p| p.warning,
        ),
    ] {
        let mut view = roster_with_lookout();
        Arc::make_mut(&mut view.sessions.roster)[2].last_turn = ended(outcome);
        view.sessions
            .set_unseen(super::finished_turns::unseen(1, &["look"]));
        let mut says = |value: serde_json::Value| {
            view.sessions.set_lookout(status(value));
            live(&workspace, &mut visual, view.clone());
            summary(&workspace, &visual).unwrap()
        };
        let idle = serde_json::json!({"sessionId": "look", "state": "idle"});
        assert_eq!(says(idle.clone()), word);
        let asked = serde_json::json!({"sessionId": "look", "state": "needsYou",
            "counts": {"needsYou": 2}});
        assert_eq!(says(asked), "2 need you");
        says(idle);
        assert!(visual.debug_bounds(mark).is_some(), "{mark}");
        assert!(visual.debug_bounds("sidebar-lookout-finished").is_none());
        workspace.read_with(&visual, |this, _| {
            let status = this.view.sessions.lookout().unwrap();
            let trouble = this.lookout_trouble(status);
            assert_eq!(trouble, Some((word, color(this.palette()))));
        });
    }
}

/// The collapsed sidebar shows of Juno's own turn what her row shows.
#[gpui::test]
fn the_rail_shows_what_juno_is_at(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.sidebar_collapsed = true);
    let mut shown = |mode: &str, outcome: Option<TurnOutcome>, seen: bool| {
        let mut view = roster_with_lookout();
        let own = &mut Arc::make_mut(&mut view.sessions.roster)[2];
        own.mode = Some(mode.into());
        own.last_turn = outcome.and_then(ended);
        let unseen: &[&str] = if seen { &[] } else { &["look"] };
        view.sessions
            .set_unseen(super::finished_turns::unseen(1, unseen));
        let idle = serde_json::json!({"sessionId": "look", "state": "idle"});
        view.sessions.set_lookout(status(idle));
        live(&workspace, &mut visual, view);
        workspace.read_with(&visual, |this, _| {
            this.lookout_mark()
                .map(|mark| format!("sidebar-lookout-rail-{}", mark.id()))
        })
    };
    let marks = [
        shown("input", None, true),
        shown("responding", None, true),
        shown("input", Some(TurnOutcome::Finished), false),
        shown("input", Some(TurnOutcome::Failed), false),
    ];
    let expected = [None, Some("working"), Some("finished"), Some("failed")]
        .map(|mark| mark.map(|mark| format!("sidebar-lookout-rail-{mark}")));
    assert_eq!(marks, expected);
    for selector in [
        "sidebar-lookout-rail-working",
        "sidebar-lookout-rail-finished",
        "sidebar-lookout-rail-failed",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
}

/// After a restart Juno's session is paused until the user writes to her.
#[gpui::test]
fn junos_row_says_that_she_is_paused(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    Arc::make_mut(&mut view.sessions.roster)[2].mode = Some("stopped".into());
    view.sessions
        .set_open(Some(super::kept_sessions::open_set(&["look"], &[])));
    let mut says = |value: serde_json::Value| {
        view.sessions.set_lookout(status(value));
        live(&workspace, &mut visual, view.clone());
        summary(&workspace, &visual).unwrap()
    };
    assert_eq!(
        says(serde_json::json!({"sessionId": "look", "state": "idle"})),
        "Paused · nothing needs you"
    );
    assert_eq!(
        says(serde_json::json!({"sessionId": "look", "state": "needsYou",
            "counts": {"needsYou": 1}})),
        "1 need you"
    );
}
