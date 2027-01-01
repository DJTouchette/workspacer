//! A chat is marked the same wherever the sidebar shows it: its row, its
//! split, the rail, and Juno's own row.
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
