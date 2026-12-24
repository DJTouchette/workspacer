//! Reactions in the assistant's chat: its thumbs up in place of a reply, and
//! yours on what it says.
use super::*;

/// The assistant's chat: a question and its answer, then a thanks it only
/// reacted to.
fn chat(lookout: bool, mine: Option<&str>) -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].lookout = lookout;
    let mut reactions = vec![serde_json::json!({"message_id":"u2","by":"agent","emoji":"👍"})];
    reactions
        .extend(mine.map(|emoji| serde_json::json!({"message_id":"m1","by":"user","emoji":emoji})));
    let reactions = serde_json::json!({"reactions":{"version":"v","items":reactions}});
    let transcript = &mut view.conversation.transcript;
    transcript.set_reactions(wks_native::conversation::reactions::ReactionList::of(
        &reactions,
    ));
    transcript.snapshot(ConversationSnapshot {
        seq: 5,
        first_seq: 1,
        items: serde_json::from_value(serde_json::json!([
            {"kind":"user_message","text":"Is it on?","message_id":"u1","timestamp":"2026-01-01T10:00:00Z"},
            {"kind":"assistant_text","text":"Yes.","message_id":"m1","timestamp":"2026-01-01T10:00:20Z"},
            {"kind":"user_message","text":"Thanks!","message_id":"u2","timestamp":"2026-01-01T10:01:00Z"},
            {"kind":"tool_use","id":"t1","name":"mcp__workspacer__react","input":{},"timestamp":"2026-01-01T10:01:02Z"},
            {"kind":"tool_result","tool_use_id":"t1","content":"{}","timestamp":"2026-01-01T10:01:03Z"}
        ]))
        .unwrap(),
    });
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View, simple: bool) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.simplified_chat = simple;
            this.update_view(Arc::new(view), window, cx);
            this.remeasure_chat();
        })
    });
    repaint(visual);
}

fn repaint(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    let at = visual.debug_bounds(selector).expect(selector).center();
    visual.simulate_click(at, gpui::Modifiers::default());
    repaint(visual);
}

#[gpui::test]
fn a_thumbs_up_stands_for_the_whole_turn(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    show(&workspace, &mut visual, chat(true, None), true);
    let thumb = visual.debug_bounds("agent-reaction").unwrap();
    // The first turn's line is the only one, and no call shows.
    let line = visual.debug_bounds("work-line").unwrap();
    assert!(line.top() < thumb.top());
    assert!(visual.debug_bounds("work-line:Worked for 20 sec").is_some());
    assert!(visual.debug_bounds("tool-activity-group").is_none());
    let last = visual.debug_bounds("last-transcript-row").unwrap();
    assert!(last.size.height < px(24.), "nothing below it: {last:?}");
    // The normal view keeps every call.
    show(&workspace, &mut visual, chat(true, None), false);
    assert!(visual.debug_bounds("tool-activity-group").is_some());
}

#[gpui::test]
fn a_reaction_is_left_changed_and_taken_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    let mut sent = |visual: &mut VisualTestContext| -> Vec<(String, Option<String>)> {
        visual.run_until_parked();
        std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|command| match command {
                Command::Act {
                    action: Action::React { message, emoji },
                    ..
                } => Some((message, emoji)),
                _ => None,
            })
            .collect()
    };
    show(&workspace, &mut visual, chat(true, None), true);
    let reply = visual.debug_bounds("last-transcript-row").unwrap().top();
    tap(&mut visual, "react");
    assert!(visual.debug_bounds("reaction-picker").is_some());
    let after = visual.debug_bounds("last-transcript-row").unwrap().top();
    assert_eq!(reply, after, "the picker moves nothing");
    assert!(sent(&mut visual).is_empty());
    tap(&mut visual, "react-1");
    assert!(visual.debug_bounds("reaction-picker").is_none());
    assert_eq!(sent(&mut visual), [("m1".into(), Some("❤️".into()))]);
    // Saved: another changes it, the same takes it back.
    show(&workspace, &mut visual, chat(true, Some("❤️")), true);
    assert!(visual.debug_bounds("react").is_none());
    tap(&mut visual, "your-reaction");
    tap(&mut visual, "react-3");
    tap(&mut visual, "your-reaction");
    tap(&mut visual, "react-1");
    assert_eq!(
        sent(&mut visual),
        [("m1".into(), Some("🎉".into())), ("m1".into(), None)]
    );
}

#[gpui::test]
fn only_a_finished_message_of_the_assistants_takes_one(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    show(&workspace, &mut visual, chat(false, None), true);
    assert!(visual.debug_bounds("react").is_none(), "another agent");
    // Its last words, while they are being written.
    let mut view = chat(true, None);
    let transcript = &mut view.conversation.transcript;
    transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items: serde_json::from_value(serde_json::json!([
            {"kind":"user_message","text":"Is it on?","message_id":"u1"},
            {"kind":"assistant_text","text":"Ye","message_id":"m1"}
        ]))
        .unwrap(),
    });
    let mut working = view.clone();
    Arc::make_mut(&mut working.sessions.roster)[0].mode =
        Some(wks_native::kernel::SessionMode::Responding);
    show(&workspace, &mut visual, working, true);
    assert!(
        visual.debug_bounds("react").is_none(),
        "still being written"
    );
    show(&workspace, &mut visual, view, true);
    assert!(visual.debug_bounds("react").is_some());
}
