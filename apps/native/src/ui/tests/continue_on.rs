//! "Continue on another machine…": who it is offered to, the dialog with the
//! hub's check, how a move gets on, and what its two sessions say afterwards.
use super::*;
use gpui::Modifiers;
use serde_json::json;
use wks_native::topology::federation::Link;
use wks_native::topology::session_move::{Act, Ask, Brief};

const THERE: &str = "hub:studio/s1";

fn moves(rows: serde_json::Value) -> serde_json::Value {
    json!({ "moves": rows })
}

/// A move of this computer's `s1` to the studio, with `over` laid on it.
fn row(over: serde_json::Value) -> serde_json::Value {
    let mut row = json!({
        "moveId": "m1", "sessionId": "s1", "title": "Here", "from": "", "to": "studio",
        "brief": "agent", "state": "checking", "reached": "checking", "sentBytes": 0,
        "totalBytes": 0, "sourceChanged": false, "notes": [], "at": 1,
        "updatedAt": wks_native::conversation::timing::now_ms(),
    });
    for (key, value) in over.as_object().unwrap() {
        row[key] = value.clone();
    }
    row
}

fn put(
    view: &mut View,
    number: u64,
    request: TopologyRequest,
    answer: Result<serde_json::Value, &str>,
) {
    view.put_request(RequestState {
        number,
        request: request.into(),
        loading: false,
        error: answer.as_ref().err().map(|why| why.to_string()),
        value: Arc::new(answer.unwrap_or_default()),
    });
}

/// This computer's `s1` and the studio's `s1`, with `selected` open, two
/// linked machines (the second asleep) and the hub's `list` of moves.
fn view(selected: &str, list: serde_json::Value) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.shell.connection = 1;
    view.sessions.selected = Some(selected.into());
    let session = |id: &str, label: &str| Session {
        id: id.into(),
        label: label.into(),
        cwd: "/home/u/repo".into(),
        mode: Some("input".into()),
        ..Default::default()
    };
    view.sessions.roster = Arc::new(vec![session("s1", "Here"), session(THERE, "There")]);
    view.topology.peers.read = true;
    for (name, connected) in [("studio", true), ("tower", false)] {
        view.topology.peers.links.insert(
            name.into(),
            Link {
                connected,
                ..Default::default()
            },
        );
    }
    put(&mut view, 1, TopologyRequest::Moves, Ok(moves(list)));
    view
}

fn checked(over: serde_json::Value) -> serde_json::Value {
    let mut answer = json!({
        "sessionId": "s1", "title": "Here", "from": "", "to": "studio",
        "sourceProject": "/home/u/repo", "sourceBranch": "fix-login",
        "project": "/studio/repo", "candidates": [], "changedFiles": 4,
        "changedBytes": 2048, "provider": "claude", "permissionMode": "default",
        "fullAccessNow": false, "fullAccess": false, "notes": [],
        "staysBehind": {
            "ignored": {"count": 2, "names": [".env", "node_modules/"], "bytes": 1024, "bytesComplete": true},
            "stashes": 1,
        },
    });
    for (key, value) in over.as_object().unwrap() {
        answer[key] = value.clone();
    }
    answer
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    redraw(visual);
}

/// Drawn again from nothing: what is gone has no bounds left.
fn redraw(visual: &mut VisualTestContext) {
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh()
    });
    visual.run_until_parked();
}

fn on_screen(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    visual.debug_bounds(selector).is_some()
}

fn open_dialog(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, id: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.start_moving(id.into(), window, cx))
    });
    redraw(visual);
}

fn offered(
    workspace: &Entity<Workspace>,
    visual: &VisualTestContext,
    id: &str,
) -> Vec<&'static str> {
    workspace.read_with(visual, |this, cx| {
        let session = this
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == id)
            .unwrap();
        this.session_menu_items(session, id, cx)
            .into_iter()
            .map(|item| item.id())
            .filter(|id| id.starts_with("continue-"))
            .collect()
    })
}

fn topology(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<TopologyRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Topology(request)) => Some(request),
            _ => None,
        })
        .collect()
}

fn started(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Option<Ask> {
    topology(commands).into_iter().find_map(|r| match r {
        TopologyRequest::MoveStart(ask) => Some(ask),
        _ => None,
    })
}

fn to_studio() -> Ask {
    Ask::new("s1".into(), Some("studio".into()))
}

#[gpui::test]
fn it_is_offered_each_way_only_to_who_can_use_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, view("s1", json!([])));
    assert_eq!(offered(&workspace, &visual, "s1"), ["continue-there"]);
    assert_eq!(offered(&workspace, &visual, THERE), ["continue-here"]);

    let none = |change: &dyn Fn(&mut View), visual: &mut VisualTestContext, why: &str| {
        let mut view = view("s1", json!([]));
        change(&mut view);
        show(&workspace, visual, view);
        assert!(offered(&workspace, visual, "s1").is_empty(), "{why}");
        assert!(offered(&workspace, visual, THERE).is_empty(), "{why}");
        // Nor by asking for it some other way.
        open_dialog(&workspace, visual, "s1");
        assert!(!on_screen(visual, "move-dialog"), "{why}");
        workspace.read_with(visual, |this, _| {
            assert!(this.move_offer_here().is_none(), "{why}")
        });
    };
    let v = &mut visual;
    none(&|view| view.topology.peers.links.clear(), v, "no machine");
    none(&|view| view.shell.connected = false, v, "no hub");
    none(
        &|view| view.shell.methods = Some(Arc::new(vec!["sessions.snapshots".into()])),
        v,
        "this client may not, or the hub has no such method",
    );
    none(
        &|view| view.topology.moves = Default::default(),
        v,
        "the hub did not list its moves",
    );
    none(
        &|view| {
            for session in Arc::make_mut(&mut view.sessions.roster) {
                session.lookout = true;
            }
        },
        v,
        "the assistant",
    );

    // Already on its way: that one only.
    let list = json!([row(json!({"state": "stopped"}))]);
    show(&workspace, &mut visual, view("s1", list));
    assert!(offered(&workspace, &visual, "s1").is_empty());
    assert_eq!(offered(&workspace, &visual, THERE), ["continue-here"]);

    // Its machine is away; and no linked machine takes work from here.
    let mut away = view("s1", json!([]));
    away.topology
        .peers
        .links
        .get_mut("studio")
        .unwrap()
        .connected = false;
    let config = json!({"peers": [
        {"name": "studio", "dispatch": false}, {"name": "tower", "dispatch": false}
    ]});
    put(&mut away, 2, TopologyRequest::PeerConfig, Ok(config));
    show(&workspace, &mut visual, away);
    assert!(offered(&workspace, &visual, "s1").is_empty());
    assert!(offered(&workspace, &visual, THERE).is_empty());
}

#[gpui::test]
fn the_dialog_shows_the_check_and_starts_what_was_chosen(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Tall enough for all of it.
    visual.simulate_resize(size(px(1120.), px(1000.)));
    let mut now = view("s1", json!([]));
    show(&workspace, &mut visual, now.clone());
    let _ = effects(&mut commands);
    open_dialog(&workspace, &mut visual, "s1");
    // One machine is awake, so it is looked at right away.
    let asked = topology(&mut commands);
    assert!(
        asked
            .iter()
            .any(|r| matches!(r, TopologyRequest::MoveCheck(ask) if *ask == to_studio())),
        "{asked:?}"
    );
    assert!(on_screen(&mut visual, "move-checking"));
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None, "nothing is known yet");

    let answer = checked(json!({"fullAccessNow": true}));
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(answer),
    );
    show(&workspace, &mut visual, now.clone());
    for part in ["move-goes", "move-stays", "move-full-access"] {
        assert!(on_screen(&mut visual, part), "{part}");
    }
    assert!(!on_screen(&mut visual, "move-projects"));
    // Another brief is another question: what goes stays on screen, and
    // nothing starts from the answer for the first.
    let _ = effects(&mut commands);
    click(&mut visual, "move-brief-1");
    let summary = Ask {
        brief: Brief::Summary,
        ..to_studio()
    };
    assert!(
        matches!(&topology(&mut commands)[..], [TopologyRequest::MoveCheck(ask)] if *ask == summary)
    );
    redraw(&mut visual);
    assert!(on_screen(&mut visual, "move-goes") && on_screen(&mut visual, "move-checking"));
    assert!(!on_screen(&mut visual, "move-notes"));
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None, "not from the other answer");
    put(
        &mut now,
        3,
        TopologyRequest::MoveCheck(summary.clone()),
        Ok(checked(
            json!({"fullAccessNow": true, "notes": ["Commands stay."]}),
        )),
    );
    show(&workspace, &mut visual, now.clone());
    assert!(!on_screen(&mut visual, "move-checking"));
    assert!(on_screen(&mut visual, "move-notes"));
    click(&mut visual, "move-start");
    let sent = started(&mut commands).expect("it starts");
    assert_eq!(sent, summary, "asking stays on");
    redraw(&mut visual);
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None, "once");

    // The hub said no: its sentence, and it can be sent again.
    let start = || TopologyRequest::MoveStart(summary.clone());
    put(
        &mut now,
        4,
        start(),
        Err("Too many moves are not finished yet."),
    );
    show(&workspace, &mut visual, now.clone());
    assert!(on_screen(&mut visual, "move-start-error"));
    click(&mut visual, "move-start");
    assert!(started(&mut commands).is_some());
    put(&mut now, 5, start(), Ok(json!({"moveId": "m1"})));
    show(&workspace, &mut visual, now.clone());
    assert!(!on_screen(&mut visual, "move-start"), "it is followed now");
    put(
        &mut now,
        6,
        TopologyRequest::Moves,
        Ok(moves(json!([row(json!({}))]))),
    );
    show(&workspace, &mut visual, now);
    assert!(on_screen(&mut visual, "move-status"));
    press(&mut visual, "escape");
    redraw(&mut visual);
    assert!(!on_screen(&mut visual, "move-dialog"));
    assert!(
        on_screen(&mut visual, "move-card"),
        "found again in the chat"
    );
}

/// The answers for the first machine, and for an earlier opening, arrive
/// after the second machine was picked.
#[gpui::test]
fn an_answer_for_an_earlier_choice_is_not_used(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut now = view("s1", json!([]));
    now.topology.peers.links.get_mut("tower").unwrap().connected = true;
    // Left by a dialog that was closed.
    put(
        &mut now,
        7,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(checked(json!({}))),
    );
    show(&workspace, &mut visual, now.clone());
    open_dialog(&workspace, &mut visual, "s1");
    assert!(
        !on_screen(&mut visual, "move-checking"),
        "no machine picked"
    );
    click(&mut visual, "move-machine-0");
    redraw(&mut visual);
    assert!(on_screen(&mut visual, "move-checking"), "the old answer");
    click(&mut visual, "move-machine-1");
    put(
        &mut now,
        8,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(checked(json!({}))),
    );
    show(&workspace, &mut visual, now.clone());
    assert!(
        on_screen(&mut visual, "move-checking"),
        "the studio's answer"
    );
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None);

    let tower = Ask::new("s1".into(), Some("tower".into()));
    let refusal = "claude is not logged in on tower. Log in there first.";
    put(
        &mut now,
        9,
        TopologyRequest::MoveCheck(tower.clone()),
        Err(refusal),
    );
    show(&workspace, &mut visual, now.clone());
    assert!(on_screen(&mut visual, "move-refused"));
    assert!(!on_screen(&mut visual, "move-goes"));
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None, "a refused move is not sent");
    let _ = effects(&mut commands);
    click(&mut visual, "move-check-again");
    assert!(
        matches!(&topology(&mut commands)[..], [TopologyRequest::MoveCheck(ask)] if *ask == tower)
    );
    // The connection it was asked on went, and came back.
    now.shell.connection = 2;
    show(&workspace, &mut visual, now);
    assert!(
        matches!(&topology(&mut commands)[..], [TopologyRequest::MoveCheck(ask)] if *ask == tower)
    );
}

#[gpui::test]
fn the_project_is_picked_when_the_hub_does_not_know_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut now = view(THERE, json!([]));
    show(&workspace, &mut visual, now.clone());
    open_dialog(&workspace, &mut visual, THERE);
    let here = Ask::new(THERE.into(), None);
    let asked = topology(&mut commands);
    assert!(
        matches!(&asked[..], [.., TopologyRequest::MoveCheck(ask)] if *ask == here),
        "{asked:?}"
    );
    let answer = checked(json!({
        "from": "studio", "to": "", "project": null,
        "candidates": [
            {"path": "/home/u/one", "name": "one", "remote": null, "why": "name"},
            {"path": "/home/u/two", "name": "two", "remote": null},
        ],
    }));
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(here.clone()),
        Ok(answer),
    );
    show(&workspace, &mut visual, now);
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None, "a project has to be picked");
    click(&mut visual, "move-project-1");
    redraw(&mut visual);
    // Below the list; a short window scrolls to it.
    click(&mut visual, "move-start");
    let ask = started(&mut commands).unwrap();
    assert_eq!(
        ask.params(),
        json!({"sessionId": "s1", "brief": "agent", "from": "studio", "project": "/home/u/two"})
    );
}

#[gpui::test]
fn a_move_is_followed_beside_the_chat_and_can_be_gone_on_with(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let sending =
        json!({"state": "sending", "reached": "sending", "sentBytes": 5, "totalBytes": 10});
    show(
        &workspace,
        &mut visual,
        view("s1", json!([row(sending.clone())])),
    );
    assert!(on_screen(&mut visual, "move-card") && on_screen(&mut visual, "move-progress"));
    assert!(!on_screen(&mut visual, "move-card-resume"));

    let mut stopped = sending;
    stopped["state"] = json!("stopped");
    stopped["why"] = json!("studio does not answer. Is it on, and is it connected?");
    show(
        &workspace,
        &mut visual,
        view("s1", json!([row(stopped.clone())])),
    );
    assert!(on_screen(&mut visual, "move-why"));
    let _ = effects(&mut commands);
    let acted = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        topology(commands).into_iter().find_map(|r| match r {
            TopologyRequest::MoveAct { id, act } => Some((id, act)),
            _ => None,
        })
    };
    click(&mut visual, "move-card-resume");
    assert_eq!(acted(&mut commands), Some(("m1".into(), Act::Resume)));
    click(&mut visual, "move-card-cancel");
    assert_eq!(acted(&mut commands), Some(("m1".into(), Act::Cancel)));
    // The other chat, on the other machine, says nothing of it.
    show(
        &workspace,
        &mut visual,
        view(THERE, json!([row(stopped.clone())])),
    );
    assert!(!on_screen(&mut visual, "move-card"));

    // A refused step is said where it was asked for.
    let mut refused = view("s1", json!([row(stopped.clone())]));
    let act = TopologyRequest::MoveAct {
        id: "m1".into(),
        act: Act::Resume,
    };
    put(&mut refused, 2, act, Err("This move is going on already."));
    show(&workspace, &mut visual, refused);
    assert!(on_screen(&mut visual, "move-act-error"));

    // While it is cancelled there is nothing to continue, also when an older
    // hub still says that it stopped.
    let mut cancelling = stopped.clone();
    cancelling["cancelling"] = json!(true);
    show(
        &workspace,
        &mut visual,
        view("s1", json!([row(cancelling)])),
    );
    assert!(on_screen(&mut visual, "move-status"));
    assert!(!on_screen(&mut visual, "move-why"));
    assert!(!on_screen(&mut visual, "move-card-resume"));
    assert!(!on_screen(&mut visual, "move-card-cancel"));

    // The new session runs: only forward.
    stopped["reached"] = json!("started");
    show(&workspace, &mut visual, view("s1", json!([row(stopped)])));
    assert!(on_screen(&mut visual, "move-card-resume"));
    assert!(!on_screen(&mut visual, "move-card-cancel"));

    // Cancelled, with something left there: told until put away.
    let over = json!([row(
        json!({"state": "cancelled", "notes": ["A folder was left there."]})
    )]);
    show(&workspace, &mut visual, view("s1", over));
    click(&mut visual, "move-dismiss");
    redraw(&mut visual);
    assert!(!on_screen(&mut visual, "move-card"));
}

fn selected(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Option<String> {
    effects(commands).into_iter().find_map(|c| match c {
        Command::Select(id) => Some(id.to_string()),
        _ => None,
    })
}

#[gpui::test]
fn a_finished_move_opens_the_session_at_its_other_end(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // To the studio, where a session of the same id as one here goes on. The
    // one here went on meanwhile, so it has no mark.
    let done = json!({"state": "done", "reached": "done", "newSessionId": "s1", "sourceChanged": true,
        "notes": ["The session on this computer went on during the move."]});
    show(
        &workspace,
        &mut visual,
        view("s1", json!([row(done.clone())])),
    );
    let _ = effects(&mut commands);
    click(&mut visual, "move-card-open");
    assert_eq!(selected(&mut commands).as_deref(), Some(THERE));

    // From the studio to here, followed in the dialog.
    let mut back = done;
    back["from"] = json!("studio");
    back["to"] = json!("");
    show(&workspace, &mut visual, view(THERE, json!([row(back)])));
    click(&mut visual, "move-details");
    redraw(&mut visual);
    assert!(on_screen(&mut visual, "move-notes"));
    let _ = effects(&mut commands);
    click(&mut visual, "move-open");
    assert_eq!(selected(&mut commands).as_deref(), Some("s1"));
    redraw(&mut visual);
    assert!(!on_screen(&mut visual, "move-dialog"));
}

#[gpui::test]
fn both_sessions_say_where_the_work_is(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let marked = |selected: &str| {
        let mut view = view(selected, json!([]));
        let mut local = json!({"continuedOn": {"hub": "studio", "sessionId": "s1", "at": 1}});
        let mut there = json!({"movedFrom": {"hub": "desk", "sessionId": "s1", "at": 1}});
        // The studio's own name for this computer.
        (local["sessionId"], there["sessionId"]) = (json!("s1"), json!(THERE));
        let roster = Arc::make_mut(&mut view.sessions.roster);
        roster[0].merge(&local);
        roster[1].merge(&there);
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "user_message".into(),
                text: "Go on".into(),
                ..Default::default()
            }],
        });
        view
    };
    show(&workspace, &mut visual, marked("s1"));
    assert!(on_screen(&mut visual, "continued-on"));
    let _ = effects(&mut commands);
    click(&mut visual, "continued-on-open");
    assert_eq!(selected(&mut commands).as_deref(), Some(THERE));
    assert!(!on_screen(&mut visual, "move-undelivered"));
    // Its notes may not have arrived: said here, not only under Details.
    let mut kept = marked("s1");
    let done = row(json!({"state": "done", "newSessionId": "s1",
        "notesFile": "/studio/notes.md", "notes": ["Read /studio/notes.md there."]}));
    put(
        &mut kept,
        2,
        TopologyRequest::Moves,
        Ok(moves(json!([done]))),
    );
    show(&workspace, &mut visual, kept);
    assert!(on_screen(&mut visual, "move-undelivered"));
    show(&workspace, &mut visual, marked(THERE));
    assert!(on_screen(&mut visual, "moved-from"));
    assert!(!on_screen(&mut visual, "continued-on"));
    // The studio calls this computer "desk"; the session here says the same
    // from its side, so it is the one.
    let _ = effects(&mut commands);
    click(&mut visual, "moved-from-open");
    assert_eq!(selected(&mut commands).as_deref(), Some("s1"));
    // Nothing here backs it: no link is made up.
    let mut alone = marked(THERE);
    Arc::make_mut(&mut alone.sessions.roster)[0].continued_on = None;
    show(&workspace, &mut visual, alone);
    assert!(on_screen(&mut visual, "moved-from"));
    assert!(!on_screen(&mut visual, "moved-from-open"));
}

/// Continue goes away once it is pressed. The second press of a double click
/// must not meet Cancel there, in the dialog or beside the chat.
#[gpui::test]
fn cancel_never_takes_the_place_of_continue(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let at = |state: &str| json!([row(json!({"state": state, "reached": "sending"}))]);
    for (dialog, resume, cancel) in [
        (false, "move-card-resume", "move-card-cancel"),
        (true, "move-resume", "move-cancel"),
    ] {
        show(&workspace, &mut visual, view("s1", at("stopped")));
        // What is there instead of Continue may have opened it already.
        if dialog && !on_screen(&mut visual, "move-dialog") {
            click(&mut visual, "move-details");
            redraw(&mut visual);
        }
        let pressed = visual.debug_bounds(resume).unwrap().center();
        let before = visual.debug_bounds(cancel).unwrap();
        show(&workspace, &mut visual, view("s1", at("sending")));
        let after = visual.debug_bounds(cancel).unwrap();
        assert_eq!(before.left(), after.left(), "{cancel}");
        assert!(!after.contains(&pressed), "{cancel}: {after:?}");
        let _ = effects(&mut commands);
        visual.simulate_click(pressed, Modifiers::none());
        assert!(
            !topology(&mut commands)
                .iter()
                .any(|r| matches!(r, TopologyRequest::MoveAct { .. })),
            "{resume}"
        );
    }
}

/// In a window of ordinary size with much to say, the new session's access is
/// on screen without scrolling, and so is a sign that there is more above it.
#[gpui::test]
fn the_new_sessions_access_is_never_out_of_sight(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1120.), px(780.)));
    let mut now = view("s1", json!([]));
    show(&workspace, &mut visual, now.clone());
    open_dialog(&workspace, &mut visual, "s1");
    let answer = checked(json!({
        "fullAccessNow": true,
        "project": null,
        "candidates": (0..12).map(|n| json!({
            "path": format!("/studio/p{n}"), "name": format!("p{n}"), "remote": null,
        })).collect::<Vec<_>>(),
        "notes": (0..4).map(|n| format!("Note {n}. {}", "It says a good deal. ".repeat(8)))
            .collect::<Vec<_>>(),
    }));
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(answer),
    );
    show(&workspace, &mut visual, now.clone());
    let bounds = |visual: &mut VisualTestContext, part| visual.debug_bounds(part).unwrap();
    let card = bounds(&mut visual, "move-dialog");
    let body = bounds(&mut visual, "move-dialog-body");
    let access = bounds(&mut visual, "move-full-access");
    let start = bounds(&mut visual, "move-start");
    assert!(card.bottom() <= px(780.), "{card:?}");
    assert!(body.size.height > px(200.), "{body:?}");
    assert!(body.bottom() <= access.top(), "{body:?} {access:?}");
    assert!(access.bottom() <= start.top(), "{access:?} {start:?}");
    assert!(start.bottom() <= card.bottom(), "{start:?} {card:?}");
    workspace.read_with(&visual, |this, _| {
        assert!(this.linked.moving.more_than_fits());
    });

    // Neither is why the one that was picked is refused.
    click(&mut visual, "move-project-0");
    topology(&mut commands);
    click(&mut visual, "move-start");
    let sent = topology(&mut commands);
    let [TopologyRequest::MoveStart(ask)] = &sent[..] else {
        panic!("{sent:?}");
    };
    let start = TopologyRequest::MoveStart(ask.clone());
    put(&mut now, 3, start, Err("no commit in common"));
    show(&workspace, &mut visual, now);
    let why = bounds(&mut visual, "move-start-error");
    let body = bounds(&mut visual, "move-dialog-body");
    let start = bounds(&mut visual, "move-start");
    assert!(body.bottom() <= why.top() && why.bottom() <= start.top());
    click(&mut visual, "move-project-1");
    redraw(&mut visual);
    assert!(visual.debug_bounds("move-start-error").is_none());
}

/// A narrow window: the dialog and the card stay inside it.
#[gpui::test]
fn nothing_runs_out_of_a_narrow_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(420.), px(560.)));
    let mut now = view("s1", json!([]));
    show(&workspace, &mut visual, now.clone());
    open_dialog(&workspace, &mut visual, "s1");
    let answer = checked(json!({
        "fullAccessNow": true,
        "project": format!("/studio/{}", "a-long-folder-name/".repeat(12)),
        "sourceBranch": "a-very-long-branch-name-".repeat(8),
    }));
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(answer),
    );
    show(&workspace, &mut visual, now);
    let card = visual.debug_bounds("move-dialog").unwrap();
    assert!(
        card.left() >= px(0.) && card.right() <= px(420.),
        "{card:?}"
    );
    assert!(
        card.top() >= px(0.) && card.bottom() <= px(560.),
        "{card:?}"
    );
    for inside in ["move-start", "move-close", "move-machine-0", "move-goes"] {
        let part = visual.debug_bounds(inside).unwrap();
        assert!(
            part.left() >= card.left() && part.right() <= card.right(),
            "{inside}: {part:?} in {card:?}"
        );
    }
}

/// A permission request waits in the chat behind the dialog.
#[gpui::test]
fn no_key_reaches_the_chat_behind_the_dialog(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    let mut now = view("s1", json!([]));
    {
        let session = &mut Arc::make_mut(&mut now.sessions.roster)[0];
        session.provider = "claude".into();
        session.approval = Some(wks_native::wire::dto::session::approval(
            &json!({"toolName": "Bash", "toolInput": {"command": "ls"}}),
        ));
        session.pending_request_id = Some("r1".into());
    }
    show(&workspace, &mut visual, now.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.vim_navigation = true;
            window.focus(&this.focus);
            cx.notify()
        })
    });
    redraw(&mut visual);
    assert!(on_screen(&mut visual, "decision-keys"), "they work now");
    std::thread::sleep(crate::ui::conversation::decisions::KEY_GUARD);

    let keys = "y x i n j k t v a g s / ctrl-enter ctrl-k ctrl-n ctrl-l g c y x i";
    let nothing = |visual: &mut VisualTestContext,
                   commands: &mut tokio::sync::mpsc::Receiver<Command>,
                   at: &str| {
        let before = workspace.read_with(visual, |this, _| (this.screen, this.settings.clone()));
        let _ = effects(commands);
        visual.simulate_keystrokes(keys);
        visual.simulate_input("typed");
        visual.simulate_keystrokes("ctrl-enter");
        redraw(visual);
        let did = effects(commands);
        assert!(did.is_empty(), "{at}: {} commands", did.len());
        assert!(on_screen(visual, "move-dialog"), "{at}");
        assert!(!on_screen(visual, "decision-keys"), "{at}");
        workspace.read_with(visual, |this, cx| {
            assert!(before.0 == this.screen && before.1 == this.settings, "{at}");
            assert!(!this.new_session, "{at}");
            assert_eq!(this.composer.read(cx).value(), "", "{at}");
        });
    };
    open_dialog(&workspace, &mut visual, "s1");
    nothing(&mut visual, &mut commands, "being checked");
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(checked(json!({}))),
    );
    show(&workspace, &mut visual, now.clone());
    nothing(&mut visual, &mut commands, "checked");
    // Something behind it takes the focus: it does not keep it.
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.focus_editor(window, cx)));
    redraw(&mut visual);
    nothing(&mut visual, &mut commands, "after a focus behind it");

    // Tab goes round the dialog's own controls, and Enter presses one.
    let inside = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let focus = workspace.read(cx).linked.moving.focus.clone().unwrap();
            assert!(focus.contains_focused(window, cx) && !focus.is_focused(window));
            window.focused(cx).unwrap()
        })
    };
    visual.simulate_keystrokes("tab");
    let first = inside(&mut visual);
    let mut stops = 1;
    loop {
        visual.simulate_keystrokes("tab");
        if inside(&mut visual) == first {
            break;
        }
        stops += 1;
        assert!(stops < 50);
    }
    assert!(stops >= 5, "machine, three briefs, two buttons: {stops}");
    visual.simulate_keystrokes("shift-tab");
    inside(&mut visual);
    let _ = effects(&mut commands);
    press(&mut visual, "enter");
    assert!(started(&mut commands).is_some(), "the last is Continue");
    redraw(&mut visual);
    // What was pressed is off now, and the keys still go nowhere else.
    nothing(&mut visual, &mut commands, "sent");
    assert!(on_screen(&mut visual, "move-dialog"));

    // The one that follows a move is the same.
    put(
        &mut now,
        3,
        TopologyRequest::Moves,
        Ok(moves(json!([row(json!({"state": "stopped"}))]))),
    );
    show(&workspace, &mut visual, now);
    assert!(on_screen(&mut visual, "move-status"));
    nothing(&mut visual, &mut commands, "followed");
    press(&mut visual, "escape");
    redraw(&mut visual);
    assert!(!on_screen(&mut visual, "move-dialog"));
    assert!(on_screen(&mut visual, "decision-keys"), "and back again");
}

/// What asks before the window closes is above the dialog: its keys are its
/// own, and the dialog has them back after.
#[gpui::test]
fn no_key_reaches_the_dialog_under_the_closing_question(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    let mut now = view("s1", json!([]));
    show(&workspace, &mut visual, now.clone());
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.settings.vim_navigation = true;
            // Answered with closing, the test's window stays.
            this.main_window = None;
        });
    });
    open_dialog(&workspace, &mut visual, "s1");
    put(
        &mut now,
        2,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(checked(json!({}))),
    );
    show(&workspace, &mut visual, now);
    // Its Continue has the focus when the question comes up.
    visual.simulate_keystrokes("shift-tab");
    let _ = effects(&mut commands);
    let ask = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.extras.closing.asking = Some(Default::default());
                cx.notify()
            })
        });
        redraw(visual);
        assert!(on_screen(visual, "closing-jobs"));
    };
    let asking = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| this.extras.closing.asking.is_some())
    };
    let quiet = |visual: &VisualTestContext, commands: &mut _| {
        assert!(effects(commands).is_empty());
        workspace.read_with(visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value(), "");
        });
    };
    ask(&mut visual);
    press(&mut visual, "enter");
    visual.simulate_keystrokes("y i n");
    visual.simulate_input("typed");
    assert!(asking(&visual), "no answer has the focus yet");
    quiet(&visual, &mut commands);

    // Tab goes round the two answers only.
    let focused = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let focus = workspace.read(cx).extras.closing.focus.clone().unwrap();
            assert!(focus.contains_focused(window, cx) && !focus.is_focused(window));
            window.focused(cx).unwrap()
        })
    };
    visual.simulate_keystrokes("tab");
    let first = focused(&mut visual);
    visual.simulate_keystrokes("tab");
    assert!(focused(&mut visual) != first);
    visual.simulate_keystrokes("tab");
    assert!(focused(&mut visual) == first);
    press(&mut visual, "enter");
    assert!(!asking(&visual), "the first is Keep open");
    redraw(&mut visual);

    ask(&mut visual);
    visual.simulate_keystrokes("shift-tab");
    focused(&mut visual);
    press(&mut visual, "enter");
    assert!(!asking(&visual), "the last is Close anyway");
    quiet(&visual, &mut commands);
    redraw(&mut visual);

    ask(&mut visual);
    press(&mut visual, "escape");
    redraw(&mut visual);
    assert!(!asking(&visual));
    assert!(on_screen(&mut visual, "move-dialog"), "one at a time");
    visual.simulate_keystrokes("shift-tab");
    let _ = effects(&mut commands);
    press(&mut visual, "enter");
    assert_eq!(started(&mut commands), Some(to_studio()), "its own again");
}

/// Over what already lies over the chat, the dialog has the keyboard, and
/// each Escape closes the one on top.
#[gpui::test]
fn one_escape_closes_one_of_the_dialogs_that_are_open(cx: &mut TestAppContext) {
    for (width, below) in [
        (900., "tasks-sheet"),
        (1200., "usage-modal"),
        (1200., "diagnosis-card"),
    ] {
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(width), px(900.)));
        let mut now = view("s1", json!([]));
        Arc::make_mut(&mut now.sessions.roster)[0].merge(&json!({
            "background_tasks": 1,
            "background_task_list": [{"id": "sh1", "taskType": "local_bash",
                "status": "running", "description": "npm run dev", "startedAt": 1}],
        }));
        put(
            &mut now,
            2,
            TopologyRequest::MoveCheck(to_studio()),
            Ok(checked(json!({}))),
        );
        show(&workspace, &mut visual, now);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| match below {
                "tasks-sheet" => this.toggle_tasks(window, cx),
                "usage-modal" => this.open_usage(cx),
                _ => this.start_diagnosis(this.notice_subject("It failed"), window, cx),
            })
        });
        redraw(&mut visual);
        assert!(on_screen(&mut visual, below));
        let holder = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                let within = |focus: Option<gpui::FocusHandle>| {
                    focus.is_some_and(|focus| focus.contains_focused(window, cx))
                };
                (
                    within(this.extras.closing.focus.clone()),
                    within(this.linked.moving.focus.clone()),
                    this.extras.cover.holds(window, cx),
                )
            })
        };
        assert_eq!(holder(&mut visual), (false, false, true), "{below}");
        open_dialog(&workspace, &mut visual, "s1");
        // Drawn again and again, the keyboard stays where it is.
        for _ in 0..4 {
            assert!(on_screen(&mut visual, "move-dialog"));
            assert_eq!(holder(&mut visual), (false, true, false), "{below}");
            visual.simulate_keystrokes("tab");
            redraw(&mut visual);
        }
        let on_it = visual.update(|window, cx| window.focused(cx));
        redraw(&mut visual);
        assert_eq!(visual.update(|window, cx| window.focused(cx)), on_it);

        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.extras.closing.asking = Some(Default::default());
                cx.notify()
            })
        });
        for _ in 0..3 {
            redraw(&mut visual);
            assert_eq!(holder(&mut visual), (true, false, false), "{below}");
        }
        let _ = effects(&mut commands);
        let mut left = Vec::new();
        for _ in 0..3 {
            press(&mut visual, "escape");
            redraw(&mut visual);
            left.push((
                ["closing-jobs", "move-dialog", below].map(|it| on_screen(&mut visual, it)),
                holder(&mut visual),
            ));
        }
        assert_eq!(
            left,
            [
                ([false, true, true], (false, true, false)),
                ([false, false, true], (false, false, true)),
                ([false, false, false], (false, false, false)),
            ],
            "{below}"
        );
        assert_eq!(started(&mut commands), None);
    }
}

/// Two starts at once: the slot holds one, and drops the other.
#[gpui::test]
fn a_second_start_waits_for_the_answer_of_the_first(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut now = view("s1", json!([]));
    let other = || TopologyRequest::MoveStart(Ask::new(THERE.into(), None));
    let out = |number| RequestState {
        number,
        request: other().into(),
        loading: true,
        error: None,
        value: Arc::default(),
    };
    now.put_request(out(5));
    show(&workspace, &mut visual, now.clone());
    open_dialog(&workspace, &mut visual, "s1");
    put(
        &mut now,
        6,
        TopologyRequest::MoveCheck(to_studio()),
        Ok(checked(json!({"fullAccessNow": true}))),
    );
    show(&workspace, &mut visual, now.clone());
    assert!(on_screen(&mut visual, "move-start-busy"));
    let _ = effects(&mut commands);
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), None);

    put(&mut now, 5, other(), Err("no"));
    show(&workspace, &mut visual, now.clone());
    assert!(!on_screen(&mut visual, "move-start-busy"));
    assert!(
        !on_screen(&mut visual, "move-start-error"),
        "not its answer"
    );
    click(&mut visual, "move-start");
    assert_eq!(started(&mut commands), Some(to_studio()));
    // What was sent is what counts from here on.
    redraw(&mut visual);
    let access = visual.debug_bounds("move-full-access").unwrap();
    let switch = gpui::point(access.right() - px(12.), access.top() + px(10.));
    visual.simulate_click(switch, Default::default());
    let on = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| this.linked.moving.full_access())
    };
    assert_eq!(on(&visual), Some(false));

    // Another start got there first, so this one was dropped.
    now.put_request(out(7));
    show(&workspace, &mut visual, now.clone());
    assert!(!on_screen(&mut visual, "move-start-error"));
    put(&mut now, 7, other(), Ok(json!({"moveId": "m9"})));
    show(&workspace, &mut visual, now);
    assert!(
        on_screen(&mut visual, "move-start"),
        "the other is not followed"
    );
    assert!(on_screen(&mut visual, "move-start-error"));
    visual.simulate_click(switch, Default::default());
    assert_eq!(on(&visual), Some(true), "live again");
}

/// A list that could not be read says nothing of any move.
#[gpui::test]
fn a_move_is_not_gone_because_the_list_was_not_read(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let stopped = json!({"state": "stopped", "why": "studio does not answer."});
    let mut now = view("s1", json!([row(stopped)]));
    now.topology.last_moves = now.topology.moves.value.clone();
    show(&workspace, &mut visual, now.clone());
    put(&mut now, 2, TopologyRequest::Moves, Err("too slow"));
    show(&workspace, &mut visual, now.clone());
    for part in [
        "move-card",
        "move-why",
        "move-card-resume",
        "move-card-cancel",
        "move-list-error",
    ] {
        assert!(on_screen(&mut visual, part), "{part}");
    }
    click(&mut visual, "move-details");
    now.topology.last_moves = None;
    show(&workspace, &mut visual, now.clone());
    assert!(on_screen(&mut visual, "move-unread"));
    assert!(!on_screen(&mut visual, "move-gone"));
    put(&mut now, 3, TopologyRequest::Moves, Ok(moves(json!([]))));
    show(&workspace, &mut visual, now);
    assert!(on_screen(&mut visual, "move-gone"));
}

#[gpui::test]
fn a_move_that_ended_by_itself_says_why(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let why = "Nobody continued this move for 7 days.";
    for state in ["cancelled", "done"] {
        let over = json!([row(json!({"state": state, "why": why}))]);
        show(&workspace, &mut visual, view("s1", over));
        assert!(on_screen(&mut visual, "move-card"), "{state}");
        assert!(on_screen(&mut visual, "move-why"), "{state}");
    }
    // One the user cancelled has nothing to tell.
    let plain = json!([row(json!({"state": "cancelled"}))]);
    show(&workspace, &mut visual, view("s1", plain));
    assert!(!on_screen(&mut visual, "move-card"));
}
