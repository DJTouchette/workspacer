//! The rules on their own. Whole fleets are held to
//! `contracts/sidebar-cases.json` by the hub's and the native app's tests.
use super::list::{
    lineage_filter, listable, needs_you, stale_idle_roots, triage_sections, unseen_since,
    SessionSection, FIRST_TIDY_IDLE_MS,
};
use super::mark::Mark;
use super::menu::{items, Facts, Item};
use super::state::Life;
use super::triage::TriageSet;
use super::*;
use crate::turn::{TurnEnd, TurnOutcome};
use crate::SessionMode;
use std::collections::BTreeSet;

struct Fake {
    id: &'static str,
    parent: &'static str,
    provider: Provider,
    continues: &'static str,
    mode: SessionMode,
    approval: bool,
    site: bool,
    made: i64,
    active: i64,
    tools: u64,
    turn: Option<TurnEnd>,
    surfaced: Option<i64>,
}

fn row(id: &'static str, parent: &'static str, mode: SessionMode, made: i64) -> Fake {
    Fake {
        id,
        parent,
        provider: Provider::Claude,
        continues: "",
        mode,
        approval: false,
        site: false,
        made,
        active: made,
        tools: 1,
        turn: None,
        surfaced: None,
    }
}

impl Row for Fake {
    fn id(&self) -> &str {
        self.id
    }
    fn parent(&self) -> &str {
        self.parent
    }
    fn provider(&self) -> Provider {
        self.provider.clone()
    }
    fn continues_from(&self) -> &str {
        self.continues
    }
    fn life(&self) -> Life<'_> {
        Life {
            mode: Some(&self.mode),
            ended: false,
            starting: false,
            approval: self.approval,
            question: false,
            site: self.site,
        }
    }
    fn work(&self) -> Work {
        Work {
            subagents_ended: true,
            ..Work::default()
        }
    }
    fn surfaced(&self) -> Option<i64> {
        self.surfaced
    }
    fn last_turn(&self) -> Option<&TurnEnd> {
        self.turn.as_ref()
    }
    fn tool_calls(&self) -> Option<u64> {
        Some(self.tools)
    }
    fn created(&self) -> Option<i64> {
        Some(self.made)
    }
    fn last_activity(&self) -> Option<i64> {
        Some(self.active)
    }
    fn completed(&self) -> Option<i64> {
        None
    }
}

#[test]
fn a_lineage_stays_together_with_its_newest_made_child_first() {
    let mut fleet = vec![
        row("lead", "", SessionMode::Stopped, 1),
        row("first", "lead", SessionMode::Input, 3),
        row("asks", "lead", SessionMode::Responding, 4),
        row("busy", "", SessionMode::Responding, 5),
    ];
    fleet[2].approval = true;
    let all: Vec<usize> = (0..fleet.len()).collect();
    let sections = triage_sections(&fleet, &all, |_| false, &TriageSet::default(), 10);
    let rows: Vec<_> = sections
        .iter()
        .flat_map(|(section, lineages)| lineages.iter().map(|l| (section.id(), &l.rows[..])))
        .collect();
    assert_eq!(
        rows,
        [
            ("open", &[(3, 0)][..]),
            ("open", &[(0, 0), (2, 1), (1, 1)][..])
        ]
    );
}

#[test]
fn a_switched_thread_and_a_cleared_child_leave_the_list() {
    let mut fleet = vec![
        row("claude", "", SessionMode::Stopped, 1),
        row("codex", "", SessionMode::Input, 2),
        row("done", "codex", SessionMode::Input, 3),
        row("grandchild", "done", SessionMode::Input, 4),
    ];
    fleet[1].continues = "claude";
    let listed = |fleet: &[Fake], archived: usize| {
        listable(fleet, |ix| ix == archived, |ix| fleet[ix].id == "done")
    };
    // Cleared, but it still leads to a listed one.
    assert_eq!(listed(&fleet, 9), [1, 2, 3]);
    assert_eq!(listed(&fleet, 3), [1]);
    // Unlisted sessions hide nothing they came from but the thread's earlier part.
    fleet[1].continues = "codex";
    assert_eq!(listed(&fleet, 9), [0, 1, 2, 3]);
}

#[test]
fn a_filter_never_parts_a_worker_from_its_manager() {
    let fleet = [
        row("mgr", "", SessionMode::Input, 1),
        row("w1", "mgr", SessionMode::Input, 2),
        row("w2", "mgr", SessionMode::Input, 3),
        row("a", "b", SessionMode::Input, 4),
        row("b", "a", SessionMode::Input, 5),
    ];
    let find = |id: &str| lineage_filter(&fleet, |_| true, |ix| fleet[ix].id == id);
    assert_eq!(find("w1"), [0, 1], "its manager, not its sibling");
    assert_eq!(find("mgr"), [0, 1, 2]);
    assert_eq!(find("a"), [3, 4], "a cycle ends");
}

#[test]
fn a_clear_lasts_until_the_child_works_again() {
    let mut child = row("child", "lead", SessionMode::Input, 1);
    let mark = ClearMark::of_session(&child, 10);
    assert!(list::session_cleared(&child, Some(&mark)));
    assert!(!clear_lifted(&child, false, &mark));
    child.active = 99;
    assert!(list::session_cleared(&child, Some(&mark)), "touched only");
    child.tools = 2;
    assert!(!list::session_cleared(&child, Some(&mark)));
    assert!(clear_lifted(&child, false, &mark));

    let mut marks = BTreeMap::new();
    for n in 0..=MAX_CLEARED as i64 {
        let mark = ClearMark::of_subagent(None, None, n);
        remember_clear(&mut marks, format!("{n}"), mark);
    }
    assert_eq!(marks.len(), MAX_CLEARED);
    assert!(!marks.contains_key("0"), "the oldest goes first");
}

#[test]
fn a_count_that_only_now_began_brings_no_cleared_child_back() {
    for (provider, cleared_with, comes_back) in [
        (Provider::Codex, 0, false),
        (Provider::Codex, 3, true),
        (Provider::Claude, 0, true),
    ] {
        let mut child = row("child", "lead", SessionMode::Input, 1);
        (child.provider, child.tools) = (provider, cleared_with);
        let mark = ClearMark::of_session(&child, 10);
        child.tools = 7;
        assert_eq!(list::session_cleared(&child, Some(&mark)), !comes_back);
        assert_eq!(clear_lifted(&child, false, &mark), comes_back);
    }
    // At work it comes back whatever was counted.
    let mut child = row("child", "lead", SessionMode::Input, 1);
    (child.provider, child.tools) = (Provider::Codex, 0);
    let mark = ClearMark::of_session(&child, 10);
    child.mode = SessionMode::Responding;
    assert!(clear_lifted(&child, false, &mark));
}

#[test]
fn agents_at_work_show_on_whoever_waits_for_them() {
    let fleet = [
        row("top", "", SessionMode::Input, 1),
        row("mid", "top", SessionMode::Input, 2),
        row("low", "mid", SessionMode::Responding, 3),
    ];
    assert_eq!(delegated(&fleet[0], &fleet), Some(Delegated::Agents));
    assert_eq!(delegated(&fleet[2], &fleet), None, "it works itself");
    // Its finished turn only handed the work on, so it is not waiting on you.
    assert_eq!(
        unseen_since(&fleet[0], Some(5), delegated(&fleet[0], &fleet)),
        None
    );
    let word = status::status(
        fleet[0].life(),
        status::Facts {
            finished_unseen: true,
            delegated: Some(Delegated::Agents),
            ..status::Facts::default()
        },
    );
    assert_eq!((word.label, word.tone.as_str()), ("Agents working", "busy"));
}

#[test]
fn a_row_that_needs_somebody_says_what_for() {
    use TurnOutcome::*;
    let ended = |outcome| TurnEnd {
        outcome,
        reason: (outcome != Finished).then(|| " out of memory ".into()),
        reply: (outcome == Finished).then(|| "Both tests pass now.".into()),
        at: 9,
    };
    let idle = row("a", "", SessionMode::Input, 1);
    let line = |needs, turn: &TurnEnd| {
        status::line(idle.life(), needs, Some(turn), Some("stale")).map(str::to_owned)
    };
    let said = |text: &str| Some(text.to_owned());
    assert_eq!(line(true, &ended(Finished)), said("Both tests pass now."));
    assert_eq!(line(true, &ended(Failed)), said("out of memory"));
    assert_eq!(line(false, &ended(Finished)), None, "read already");
    let asking = Fake {
        approval: true,
        ..row("a", "", SessionMode::Responding, 1)
    };
    let failed = ended(Failed);
    let asked = status::line(asking.life(), true, Some(&failed), Some("Bash: npm test"));
    assert_eq!(asked, Some("Bash: npm test"), "the question comes first");
}

#[test]
fn a_held_page_waits_on_the_user() {
    let session = Fake {
        site: true,
        ..row("a", "", SessionMode::Responding, 1)
    };
    let life = session.life();
    assert!(life.pending() && life.blocked() && !life.working());
    let word = status::status(life, status::Facts::default());
    assert_eq!(
        (word.label, word.tone.as_str()),
        ("Allow a site?", "warning")
    );
    assert!(needs_you(&session, false));
}

#[test]
fn silence_is_told_by_the_minute() {
    let minutes = |n: i64| status::quiet(1_000, 1_000 + n * 60_000);
    assert_eq!(minutes(6), "No activity for 6 min");
    assert_eq!(minutes(150), "No activity for 2 h");
    assert_eq!(minutes(-1), "No activity", "a clock that runs behind");
}

#[test]
fn a_turn_that_did_not_finish_says_so_until_the_next_one() {
    use TurnOutcome::*;
    let ended = |outcome, mode| Fake {
        turn: Some(TurnEnd {
            outcome,
            reason: None,
            reply: None,
            at: 9,
        }),
        ..row("a", "", mode, 1)
    };
    let word = |session: &Fake, facts: status::Facts| {
        let word = status::status(
            session.life(),
            status::Facts {
                turn: session.turn.as_ref().map(|turn| turn.outcome),
                ..facts
            },
        );
        (word.label.to_owned(), word.tone.as_str())
    };
    let plain = status::Facts::default();
    for (outcome, label, tone, needs) in [
        (Finished, "Idle", "muted", false),
        (Failed, "Failed", "error", true),
        (SignIn, "Failed", "error", true),
        (Limit, "Limit", "muted", false),
        (Stopped, "Stopped", "muted", false),
        (Interrupted, "Interrupted", "warning", true),
    ] {
        let idle = ended(outcome, SessionMode::Input);
        assert_eq!(word(&idle, plain), (label.into(), tone), "{outcome:?}");
        // Whoever looked at it, a failure needs you until the next turn.
        let since = unseen_since(&idle, None, None);
        assert_eq!(since, needs.then_some(9), "{outcome:?}");
        assert_eq!(needs_you(&idle, since.is_some()), needs, "{outcome:?}");
        let again = ended(outcome, SessionMode::Responding);
        assert_eq!(word(&again, plain).0, "Working");
        assert_eq!(unseen_since(&again, None, None), None);
        // Agents it handed work to come first.
        let handed = status::Facts {
            delegated: Some(Delegated::Agents),
            ..plain
        };
        assert_eq!(word(&idle, handed).0, "Agents working");
        assert_eq!(unseen_since(&idle, None, Some(Delegated::Agents)), None);
    }
    let paused = status::Facts {
        paused: true,
        ..plain
    };
    for (outcome, open, over) in [
        (Stopped, "Paused", "Ended"),
        (Interrupted, "Interrupted", "Interrupted"),
        (Failed, "Failed", "Failed"),
    ] {
        let gone = ended(outcome, SessionMode::Stopped);
        assert_eq!(word(&gone, paused).0, open);
        assert_eq!(word(&gone, plain).0, over);
    }
}

#[test]
fn a_row_carries_its_unfinished_subagents_first() {
    let done = Reported {
        status: "completed",
        was_live: false,
    };
    let mut reported = vec![done; 40];
    reported[0] = Reported {
        status: "running",
        was_live: false,
    };
    let kept = kept_subagents(&reported);
    assert_eq!(kept.len(), MAX_PROVIDER_CHILDREN);
    assert_eq!(kept[..2], [0, 9], "the one at work, then the newest");
}

#[test]
fn the_menu_offers_what_the_session_can_take() {
    let live = Facts {
        connected: true,
        has_folder: true,
        ..Facts::default()
    };
    let ids = |f| items(f).into_iter().map(Item::id).collect::<Vec<_>>();
    let base = ["open", "rename", "new-here", "filter-project"];
    assert_eq!(ids(live)[..4], base);
    assert_eq!(ids(live).last(), Some(&"archive"));
    let finished_child = Facts {
        finished_child: true,
        ..live
    };
    assert_eq!(ids(finished_child).last(), Some(&"clear"));
    let remote = Facts {
        remote: true,
        ..live
    };
    assert!(!ids(remote).contains(&"archive") && !ids(remote).contains(&"new-here"));
    let offline = Facts {
        connected: false,
        ..live
    };
    let copies = ["open", "filter-project", "copy-folder", "copy-id"];
    assert_eq!(ids(offline), copies);
    // Moving is offered as the client says it can, while the hub is there.
    let there = Facts {
        continue_there: true,
        ..live
    };
    assert!(ids(there).contains(&"continue-there") && !ids(there).contains(&"continue-here"));
    let cut_off = Facts {
        connected: false,
        ..there
    };
    assert_eq!(ids(cut_off), copies);
}

#[test]
fn ids_on_the_wire_are_unique() {
    let ids: BTreeSet<_> = Item::ALL.into_iter().map(Item::id).collect();
    assert_eq!(ids.len(), Item::ALL.len());
    let sections = [
        SessionSection::Pinned,
        SessionSection::Open,
        SessionSection::Later,
        SessionSection::Done,
    ];
    let ids: BTreeSet<_> = sections.map(SessionSection::id).into_iter().collect();
    assert_eq!(ids.len(), sections.len());
}

fn end(outcome: TurnOutcome, at: i64) -> Option<TurnEnd> {
    Some(TurnEnd {
        outcome,
        reason: None,
        reply: None,
        at,
    })
}

/// One list, whatever each session is doing, and what they put out in
/// between moves none of them.
#[test]
fn the_open_list_is_ordered_by_events() {
    let mut fleet = vec![
        row("asked", "", SessionMode::Approval, 1),
        row("busy", "", SessionMode::Responding, 2),
        row("rested", "", SessionMode::Input, 3),
        row("root", "", SessionMode::Input, 4),
        row("child", "root", SessionMode::Input, 5),
        // From an engine that does not say when.
        row("older", "", SessionMode::Responding, 6),
        row("older-end", "", SessionMode::Input, 7),
    ];
    for (ix, at) in [(0, 100), (1, 400), (2, 300), (3, 50), (4, 350)] {
        fleet[ix].surfaced = Some(at);
    }
    fleet[6].turn = end(TurnOutcome::Finished, 200);
    let order = |fleet: &[Fake], unseen: &dyn Fn(usize) -> bool| {
        let all: Vec<_> = (0..fleet.len()).collect();
        let sections = triage_sections(fleet, &all, unseen, &TriageSet::default(), 1000);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].0, SessionSection::Open);
        sections[0]
            .1
            .iter()
            .flat_map(|lineage| lineage.rows.iter().map(|&(ix, _)| fleet[ix].id))
            .collect::<Vec<_>>()
    };
    let expected = [
        "busy",
        "root",
        "child",
        "rested",
        "older-end",
        "asked",
        "older",
    ];
    assert_eq!(order(&fleet, &|_| false), expected);
    assert_eq!(order(&fleet, &|_| true), expected, "seen or not");
    for row in &mut fleet {
        row.active = 900 - row.active;
    }
    assert_eq!(order(&fleet, &|_| false), expected, "output");
}

#[test]
fn a_mark_says_what_a_row_is_at() {
    let mut it = row("a", "", SessionMode::Input, 1);
    assert_eq!(Mark::of(&it, false, false), None);
    assert_eq!(Mark::of(&it, true, false), Some(Mark::Finished));
    for (outcome, mark) in [
        (TurnOutcome::Failed, Mark::Failed),
        (TurnOutcome::SignIn, Mark::Failed),
        (TurnOutcome::Interrupted, Mark::Waiting),
        (TurnOutcome::Blocked, Mark::Waiting),
        (TurnOutcome::Limit, Mark::Waiting),
        (TurnOutcome::Finished, Mark::Finished),
    ] {
        it.turn = end(outcome, 1);
        assert_eq!(Mark::of(&it, true, false), Some(mark), "{outcome:?}");
    }
    // Its agents still work: a finish is not one yet, a failure is.
    assert_eq!(Mark::of(&it, true, true), Some(Mark::Working));
    it.turn = end(TurnOutcome::Failed, 1);
    assert_eq!(Mark::of(&it, true, true), Some(Mark::Failed));
    let mut busy = row("b", "", SessionMode::Responding, 1);
    assert_eq!(Mark::of(&busy, false, true), Some(Mark::Working));
    busy.approval = true;
    assert_eq!(Mark::of(&busy, false, true), Some(Mark::Waiting));
}

/// A restart pauses every idle session: those rows go on stepping back, as
/// idle ones do, and do not look at work.
#[test]
fn a_paused_row_is_as_quiet_as_an_idle_one() {
    use super::state::DisplayState;
    use super::status::{display, Tone};
    assert_eq!(display(DisplayState::Paused).label, "Paused");
    for state in [DisplayState::Paused, DisplayState::Input] {
        assert_eq!(display(state).tone, Tone::Muted, "{state:?}");
    }
}

/// The first tidy never offers what is working or needs somebody, however
/// long ago that began.
#[test]
fn only_quiet_lineages_are_stale() {
    let mut fleet = vec![
        row("idle", "", SessionMode::Input, 1),
        row("busy", "", SessionMode::Responding, 1),
        row("asked", "", SessionMode::Question, 1),
        row("unseen", "", SessionMode::Input, 1),
        row("fresh", "", SessionMode::Input, 1),
    ];
    let now = FIRST_TIDY_IDLE_MS + 100;
    fleet[2].approval = true;
    fleet[4].surfaced = Some(now - 5);
    let sections = triage_sections(
        &fleet,
        &[0, 1, 2, 3, 4],
        |ix| ix == 3,
        &TriageSet::default(),
        now,
    );
    assert_eq!(stale_idle_roots(&sections, now), [0]);
}
