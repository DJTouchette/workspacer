//! Find in the chat: the bar, going to a match wherever it is, and opening a
//! palette hit at its message.
use super::long_chat::switched;
use super::*;
use serde_json::json;
use wks_native::conversation::state::{ReadBack, ReadBackEnd};
use wks_native::requests::ConversationRequest;
use wks_native::sessions::search::SearchHit;

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

/// A question and its answer, `count` times.
fn turns(count: usize) -> Vec<Item> {
    let said = |kind: &str, text: String| Item {
        kind: kind.into(),
        text,
        ..Default::default()
    };
    let turn = |n| {
        [
            said("user_message", format!("Question {n}")),
            said("assistant_text", format!("Answer {n}\n\nAnd more of it.")),
        ]
    };
    (0..count).flat_map(turn).collect()
}

/// Items named by place, the first at `from`.
fn placed(items: &mut [Item], from: u64) {
    for (n, item) in items.iter_mut().enumerate() {
        item.place = Some(from + n as u64);
    }
}

/// A conversation of `items`, the first at place `from`; what is before it is
/// not loaded.
fn conversation(mut items: Vec<Item>, from: u64) -> View {
    placed(&mut items, from);
    let mut view = state("a");
    view.conversation.transcript.snapshot_page(
        ConversationSnapshot {
            seq: from + items.len() as u64 - 1,
            first_seq: 1,
            items,
        },
        Some(from),
        false,
    );
    view
}

fn find(query: &str) -> ContextRequest {
    ConversationRequest::Find {
        session: "a".into(),
        parts: Vec::new(),
        item: None,
        query: query.into(),
    }
    .into()
}

/// `(place, from_end, snippet)` of each match, as the hub answers.
fn answer(session: &str, matches: &[(u64, u64, &str)]) -> serde_json::Value {
    let list: Vec<_> = matches
        .iter()
        .map(|(place, from_end, snippet)| {
            json!({"item":place,"row":place,"from_end":from_end,"kind":"assistant",
                "snippet":snippet})
        })
        .collect();
    json!({"found":[{"session_id":session,"total":list.len(),"matches":list}]})
}

fn type_words(visual: &mut VisualTestContext, words: &str) {
    visual.simulate_input(words);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(250));
    visual.run_until_parked();
}

fn redraw(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    for _ in 0..4 {
        visual.update(|window, _| window.clear_debug_bounds());
        visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
        visual.run_until_parked();
    }
}

/// Where the found row is drawn: between the title and the dock.
fn found_in_view(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    redraw(workspace, visual);
    let row = visual.debug_bounds("found-row").expect("the row is drawn");
    let (top, bottom) = workspace.read_with(visual, |this, _| {
        let list = this.list.viewport_bounds();
        (list.top() + this.chat_top(), list.bottom())
    });
    assert!(
        row.bottom() > top && row.top() < bottom,
        "{row:?} is out of {top}..{bottom}"
    );
}

#[gpui::test]
fn goes_through_the_matches_newest_first(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let mut items = turns(30);
    items[2].text = "Retry the webhook".into();
    items[55].text = "The webhook will retry".into();
    show(&workspace, &mut visual, conversation(items, 1));
    effects(&mut commands);

    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "webhook retry");
    assert!(effects(&mut commands).iter().any(|c| matches!(c,
        Command::Request(ContextRequest::Conversation(ConversationRequest::Find { query, .. }))
            if query == "webhook retry")));
    let reply = answer("a", &[(3, 58, "Retry the webhook"), (56, 5, "will retry")]);
    request_state(&workspace, &mut visual, find("webhook retry"), 9, reply);
    let found = |this: &Workspace| {
        let rows = &this.view.conversation.transcript.rows;
        rows.iter().position(|row| this.found_row(row))
    };
    workspace.read_with(&visual, |this, _| assert_eq!(found(this), Some(55)));
    found_in_view(&workspace, &mut visual);

    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(found(this), Some(2));
        assert!(!this.follow, "reading on from there");
    });
    found_in_view(&workspace, &mut visual);
    visual.simulate_keystrokes("shift-enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert_eq!(found(this), Some(55)));

    visual.simulate_keystrokes("escape");
    redraw(&workspace, &mut visual);
    assert!(visual.debug_bounds("find-bar").is_none());
    visual.update(|window, cx| {
        assert!(!cx.has_global::<gpui_component::text::TextMarks>());
        let composer = workspace.read(cx).composer.clone();
        assert!(composer.read(cx).focus_handle(cx).is_focused(window));
    });
}

/// A message that is not loaded is read back to, then shown.
#[gpui::test]
fn reads_back_to_what_is_not_loaded(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    show(&workspace, &mut visual, conversation(turns(20), 501));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "needle");
    effects(&mut commands);
    let reply = answer("a", &[(12, 529, "a needle")]);
    request_state(&workspace, &mut visual, find("needle"), 9, reply.clone());
    assert!(effects(&mut commands).iter().any(|c| matches!(c,
        Command::LoadBack { place: 12, from_end: 529, session } if session.as_str() == "a")));

    let answered = |mut view: View, number, end| {
        view.put_request(wks_native::requests::RequestState {
            request: find("needle"),
            number: 9,
            loading: false,
            error: None,
            value: Arc::new(reply.clone()),
        });
        let mut back = ReadBack::new(number, 12, 529);
        back.end = Some(end);
        view.conversation.read_back = Some(back);
        view
    };
    // It came to an end without the message.
    let short = answered(conversation(turns(20), 501), 1, ReadBackEnd::Failed);
    show(&workspace, &mut visual, short);
    redraw(&workspace, &mut visual);
    assert!(visual.debug_bounds("find-note").is_some());

    // Asked for once more, it is tried again.
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadBack { place: 12, .. }))
    );
    let mut items = turns(260);
    items[11].text = "Here is a needle".into();
    let whole = answered(conversation(items, 1), 2, ReadBackEnd::Reached);
    show(&workspace, &mut visual, whole);
    workspace.read_with(&visual, |this, _| {
        assert!(this.found_row(&this.view.conversation.transcript.rows[11]));
    });
    found_in_view(&workspace, &mut visual);
}

/// A match in the output of a call opens the card and the step it is in.
#[gpui::test]
fn opens_the_work_a_match_is_folded_into(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let mut items = turns(2);
    for n in 0..12 {
        items.push(Item {
            kind: "tool_use".into(),
            id: format!("t{n}"),
            name: "Bash".into(),
            input: json!({"command": format!("step {n}")}),
            ..Default::default()
        });
        items.push(Item {
            kind: "tool_result".into(),
            tool_use_id: format!("t{n}"),
            content: if n == 1 { "a needle" } else { "ok" }.into(),
            ..Default::default()
        });
    }
    items.push(Item {
        kind: "assistant_text".into(),
        text: "Done.".into(),
        ..Default::default()
    });
    let place = 4 + 3;
    show(&workspace, &mut visual, conversation(items, 1));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "needle");
    let reply = answer("a", &[(place, 24, "a needle")]);
    request_state(&workspace, &mut visual, find("needle"), 9, reply);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.tool_expansion.get("call:t1"), Some(&true));
    });
    found_in_view(&workspace, &mut visual);
}

/// Words far down a long output, past where its preview is cut, are scrolled
/// to inside the step.
#[gpui::test]
fn goes_to_words_far_down_an_output(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    for at in [100, 700] {
        let mut lines: Vec<String> = (0..800).map(|n| format!("line {n} of the log")).collect();
        lines[at] = "here is a needle".into();
        let mut items = turns(2);
        items.push(Item {
            kind: "tool_use".into(),
            id: format!("log{at}"),
            name: "Bash".into(),
            input: json!({"command": "make"}),
            ..Default::default()
        });
        items.push(Item {
            kind: "tool_result".into(),
            tool_use_id: format!("log{at}"),
            content: lines.join("\n"),
            ..Default::default()
        });
        show(&workspace, &mut visual, state("b"));
        show(&workspace, &mut visual, conversation(items, 1));
        visual.simulate_keystrokes("ctrl-f");
        visual.run_until_parked();
        type_words(&mut visual, "needle");
        let mut reply = answer("a", &[(5, 2, "here is a needle")]);
        reply["found"][0]["matches"][0]["kind"] = json!("result");
        request_state(
            &workspace,
            &mut visual,
            find("needle"),
            9 + at as u64,
            reply,
        );
        redraw(&workspace, &mut visual);
        let details = visual.debug_bounds("tool-details").unwrap();
        let mark = std::rc::Rc::new(std::cell::RefCell::new(Some(Vec::new())));
        visual.update(|_, cx| {
            let marks = cx.global::<gpui_component::text::TextMarks>().clone();
            cx.set_global(gpui_component::text::TextMarks {
                painted: mark.clone(),
                ..marks
            });
        });
        redraw(&workspace, &mut visual);
        let mark = mark.borrow_mut().take().unwrap();
        let shown = |y: &gpui::Pixels| *y >= details.top() && *y < details.bottom();
        assert!(
            !mark.is_empty() && mark.iter().all(shown),
            "{at}: {mark:?} {details:?}"
        );
        assert!(visual.debug_bounds("find-note").is_none());
        visual.simulate_keystrokes("escape");
    }
}

/// The same words said again and again are gone through one by one, though
/// the list is read anew at each step.
#[gpui::test]
fn steps_through_matches_that_read_the_same(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut items = turns(10);
    for ix in [0, 2, 4] {
        items[ix].text = "continue".into();
    }
    show(&workspace, &mut visual, conversation(items, 1));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "continue");
    let reply = answer(
        "a",
        &[
            (1, 20, "continue"),
            (3, 18, "continue"),
            (5, 16, "continue"),
        ],
    );
    let found = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            let rows = &this.view.conversation.transcript.rows;
            rows.iter().position(|row| this.found_row(row))
        })
    };
    for (step, row) in [(9, 4), (10, 2), (11, 0)] {
        request_state(
            &workspace,
            &mut visual,
            find("continue"),
            step,
            reply.clone(),
        );
        if step > 9 {
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
        }
        request_state(
            &workspace,
            &mut visual,
            find("continue"),
            step + 10,
            reply.clone(),
        );
        assert_eq!(found(&mut visual), Some(row));
    }
}

/// A session that started again numbers its items anew: a step waits for the
/// matches' new places instead of going to the old ones.
#[gpui::test]
fn asks_again_when_the_places_change(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut items = turns(10);
    items[2].text = "An old needle".into();
    items[6].text = "A new needle".into();
    show(&workspace, &mut visual, conversation(items.clone(), 5_001));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "needle");
    let old = answer("a", &[(5_003, 18, "old"), (5_007, 14, "new")]);
    request_state(&workspace, &mut visual, find("needle"), 9, old.clone());
    effects(&mut commands);

    placed(&mut items, 1);
    for (n, item) in items.iter_mut().enumerate() {
        item.origin = Some((7, n as u64 + 1));
    }
    let mut view = conversation(items.clone(), 1);
    view.conversation.find =
        workspace.read_with(&visual, |this, _| this.view.conversation.find.clone());
    show(&workspace, &mut visual, view);
    let asked = effects(&mut commands).into_iter().any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Conversation(
                ConversationRequest::Find { .. }
            ))
        )
    });
    assert!(asked);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let new = answer("a", &[(3, 18, "old"), (7, 14, "new")]);
    request_state(&workspace, &mut visual, find("needle"), 10, new);
    workspace.read_with(&visual, |this, _| {
        assert!(this.found_row(&this.view.conversation.transcript.rows[2]));
    });
}

/// The same while a match is being read back to: its old place names another
/// message now, which must not be shown for it.
#[gpui::test]
fn a_read_back_starts_over_when_the_places_change(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, conversation(turns(10), 5_101));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "needle");
    let old = answer("a", &[(3_000, 2_121, "a needle")]);
    request_state(&workspace, &mut visual, find("needle"), 9, old);

    let mut items = turns(10);
    items[2].text = "a needle".into();
    for (n, item) in items.iter_mut().enumerate() {
        item.origin = Some((7, n as u64 + 1));
    }
    let mut view = conversation(items, 1);
    view.conversation.find =
        workspace.read_with(&visual, |this, _| this.view.conversation.find.clone());
    show(&workspace, &mut visual, view);
    let found = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            let rows = &this.view.conversation.transcript.rows;
            rows.iter().position(|row| this.found_row(row))
        })
    };
    assert_eq!(found(&visual), None);
    let new = answer("a", &[(3, 18, "a needle")]);
    request_state(&workspace, &mut visual, find("needle"), 10, new);
    assert_eq!(found(&visual), Some(2));
}

/// A match in the part from before a provider switch.
#[gpui::test]
fn goes_to_an_earlier_part(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let mut items = turns(40);
    items[21].text = "An old needle".into();
    placed(&mut items, 1);
    let view = switched(items);
    let parts = &view.conversation.earlier.value.as_ref().unwrap().parts;
    let part = parts[0].session.clone();
    let session = view.sessions.selected.clone().unwrap();
    show(&workspace, &mut visual, view);
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "needle");
    let request = ConversationRequest::Find {
        session,
        parts: vec![part.as_str().into()],
        item: None,
        query: "needle".into(),
    };
    let reply = answer(&part, &[(22, 59, "An old needle")]);
    request_state(&workspace, &mut visual, request.into(), 9, reply);
    workspace.read_with(&visual, |this, _| assert!(this.found_earlier(21)));
    found_in_view(&workspace, &mut visual);
}

/// A hub that cannot look through the whole conversation: what is loaded is,
/// and the bar says so.
#[gpui::test]
fn an_older_hub_finds_in_what_is_loaded(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut items = turns(10);
    items[4].text = "Needle in a haystack".into();
    show(&workspace, &mut visual, conversation(items, 901));
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    type_words(&mut visual, "haystack needle");
    let mut view = workspace.read_with(&visual, |this, _| (*this.view).clone());
    view.put_request(wks_native::requests::RequestState {
        request: find("haystack needle"),
        number: 9,
        loading: false,
        error: Some("no provider for sessions.find".into()),
        value: Arc::default(),
    });
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert!(this.found_row(&this.view.conversation.transcript.rows[4]));
    });
    redraw(&workspace, &mut visual);
    assert!(visual.debug_bounds("find-note").is_some());
}

/// A subagent's chat is only looked through as far as it is read here, and its
/// parent's is on screen on the way to it.
#[gpui::test]
fn a_palette_hit_in_a_subagents_chat_opens_that_at_the_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    show(&workspace, &mut visual, state("b"));
    let mut items = turns(30);
    items[9].text = "The first needle".into();
    items[9].timestamp = Some("2026-06-01T10:00:00Z".into());
    items[41].text = "A later needle".into();
    let hit = SearchHit {
        session_id: "a".into(),
        agent: "kid".into(),
        kind: "assistant".into(),
        snippet: "The first needle".into(),
        timestamp: items[9].timestamp.clone(),
        item: Some(10),
        ..Default::default()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_search_hit(hit, "needle", window, cx)
        })
    });
    visual.run_until_parked();
    let child = effects(&mut commands).into_iter().find_map(|c| match c {
        Command::ViewChild(child) => child,
        _ => None,
    });
    assert!(
        child
            .as_ref()
            .is_some_and(|c| c.parent == "a" && c.agent == "kid")
    );
    show(&workspace, &mut visual, state("a"));
    let mut view = conversation(items, 1);
    view.sessions.child = child;
    show(&workspace, &mut visual, view);
    redraw(&workspace, &mut visual);
    workspace.read_with(&visual, |this, _| {
        assert!(this.found_row(&this.view.conversation.transcript.rows[9]));
    });
    found_in_view(&workspace, &mut visual);
}

/// A Messages hit opens its session with the bar at that message, not at the
/// newest that says the words.
#[gpui::test]
fn a_palette_hit_opens_at_the_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    show(&workspace, &mut visual, state("b"));
    let hit = SearchHit {
        session_id: "a".into(),
        kind: "assistant".into(),
        snippet: "first needle".into(),
        ..Default::default()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_search_hit(hit, "needle", window, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "a"))
    );
    let mut items = turns(30);
    items[9].text = "The first needle".into();
    items[41].text = "A later needle".into();
    show(&workspace, &mut visual, conversation(items, 1));
    let reply = answer("a", &[(10, 51, "first needle"), (42, 19, "later needle")]);
    request_state(&workspace, &mut visual, find("needle"), 9, reply);
    workspace.read_with(&visual, |this, _| {
        assert!(this.found_row(&this.view.conversation.transcript.rows[9]));
    });
    found_in_view(&workspace, &mut visual);

    // Going to another chat leaves the bar behind.
    show(&workspace, &mut visual, state("b"));
    redraw(&workspace, &mut visual);
    assert!(visual.debug_bounds("find-bar").is_none());
}
