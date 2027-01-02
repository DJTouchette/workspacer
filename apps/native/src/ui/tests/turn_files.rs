//! The list of files at the end of a turn the engine did not record: what it
//! told of in the chat, or answers about a turn from before it did.
use super::*;
use serde_json::json;

/// Session "a" with these items, each at its place in the chat.
fn chat(items: serde_json::Value) -> View {
    let mut items: Vec<Item> = serde_json::from_value(items).unwrap();
    for (ix, item) in items.iter_mut().enumerate() {
        item.place = Some(ix as u64 + 1);
    }
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    refresh(visual);
}

fn refresh(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn asked(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<SessionsRequest> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Sessions(
                request @ SessionsRequest::ChangedFiles { .. },
            )) => Some(request),
            _ => None,
        })
        .collect()
}

fn edit(id: &str, error: bool) -> [serde_json::Value; 2] {
    [
        json!({"kind": "tool_use", "id": id, "name": "Edit",
            "input": {"file_path": "src/a.rs", "old_string": "one", "new_string": "two"}}),
        json!({"kind": "tool_result", "tool_use_id": id, "content": "ok", "is_error": error}),
    ]
}

fn file(path: &str, change: &str, via: &str) -> serde_json::Value {
    json!({"kind": "file", "id": path, "path": path, "change": change, "via": via,
        "link": {"open": "file", "target": path}})
}

#[gpui::test]
fn a_turn_lists_what_the_engine_told_of_and_opens_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let [call, result] = edit("e1", false);
    let view = chat(json!([
        {"kind": "user_message", "text": "Write it"},
        call, result,
        file("/w/src/a.rs", "modified", "tool"),
        file("/w/old.rs", "deleted", "tool"),
        {"kind": "assistant_text", "text": "Done."},
        {"kind": "user_message", "text": "Thanks"},
        {"kind": "assistant_text", "text": "Sure."}
    ]));
    show(&workspace, &mut visual, view);
    assert!(visual.debug_bounds("turn-files-2").is_some());
    assert!(
        visual.debug_bounds("turn-files-4").is_none(),
        "the next turn changed nothing"
    );
    assert!(asked(&mut commands).is_empty(), "the chat says it all");
    click(&mut visual, "turn-files-2");
    refresh(&mut visual);
    assert!(visual.debug_bounds("turn-file-0").is_some());
    assert!(
        visual.debug_bounds("file-during-turn").is_none(),
        "a tool call names both"
    );
    let opened = |commands: &mut tokio::sync::mpsc::Receiver<Command>| -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::Request(ContextRequest::Workspace(WorkspaceRequest::FilePreview {
                    target,
                    ..
                })) => Some(target.path),
                _ => None,
            })
            .collect()
    };
    click(&mut visual, "turn-file-1");
    assert!(opened(&mut commands).is_empty(), "a deleted file is gone");
    click(&mut visual, "turn-file-0");
    assert_eq!(opened(&mut commands), ["/w/src/a.rs"]);
}

#[gpui::test]
fn a_file_only_the_folder_shows_says_so(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let view = chat(json!([
        {"kind": "user_message", "text": "Build it"},
        {"kind": "assistant_text", "text": "Built."},
        file("/w/Cargo.lock", "modified", "folder")
    ]));
    show(&workspace, &mut visual, view);
    click(&mut visual, "turn-files-1");
    refresh(&mut visual);
    let note = visual.debug_bounds("file-during-turn").expect("marked");
    let row = visual.debug_bounds("turn-file-0").unwrap();
    assert!(note.top() >= row.top() && note.bottom() <= row.bottom());
}

#[gpui::test]
fn an_older_turn_is_asked_about_once_and_then_listed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let [call, result] = edit("e1", false);
    let [second, failed] = edit("e2", true);
    let view = chat(json!([
        {"kind": "user_message", "text": "Write it"},
        call, result,
        {"kind": "assistant_text", "text": "Done."},
        {"kind": "user_message", "text": "Again"},
        second, failed,
        {"kind": "assistant_text", "text": "I could not."}
    ]));
    show(&workspace, &mut visual, view);
    let requests = asked(&mut commands);
    let [request] = &requests[..] else {
        panic!("one turn to ask about, not {requests:?}");
    };
    assert!(
        matches!(request, SessionsRequest::ChangedFiles { session, since: 1, before: Some(5) }
            if session == "a"),
        "{request:?}"
    );
    assert!(visual.debug_bounds("turn-files-2").is_none());
    request_state(
        &workspace,
        &mut visual,
        request.clone().into(),
        1,
        json!({"session_id": "a", "files": [
            {"path": "/w/src/a.rs", "change": "unknown", "via": "tool", "item": 3}], "more": 0}),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("turn-files-2").is_some());
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn a_turn_that_could_not_be_read_is_asked_about_when_the_chat_is_opened_again(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let [call, result] = edit("e1", false);
    let older = chat(json!([{"kind": "user_message", "text": "Write it"}, call, result]));
    show(&workspace, &mut visual, older.clone());
    let request = asked(&mut commands).remove(0);
    let mut failed = older.clone();
    failed.put_request(RequestState {
        request: request.into(),
        number: 1,
        loading: false,
        error: Some("federation peer disconnected".into()),
        value: Arc::default(),
    });
    show(&workspace, &mut visual, failed.clone());
    refresh(&mut visual);
    assert!(asked(&mut commands).is_empty(), "not over and over");
    show(&workspace, &mut visual, state("b"));
    show(&workspace, &mut visual, failed);
    assert_eq!(asked(&mut commands).len(), 1);
}

#[gpui::test]
fn a_narrow_chat_keeps_the_name_of_a_file(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(420.), px(900.)));
    let mut shared = file("/w/src/a_name_of_some_length.rs", "modified", "folder");
    shared["shared"] = json!(true);
    let view = chat(json!([
        {"kind": "user_message", "text": "Build it"},
        {"kind": "assistant_text", "text": "Built."},
        shared
    ]));
    show(&workspace, &mut visual, view);
    click(&mut visual, "turn-files-1");
    refresh(&mut visual);
    let row = visual.debug_bounds("turn-file-0").unwrap();
    let name = visual.debug_bounds("file-name").unwrap();
    let note = visual.debug_bounds("file-during-turn").unwrap();
    assert!(name.size.width > px(140.), "{name:?}");
    assert!(name.right() <= note.left() && note.right() <= row.right());
}

#[gpui::test]
fn opening_the_last_list_keeps_the_end_of_the_chat_in_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let mut items = vec![];
    for n in 0..20 {
        items.push(json!({"kind": "user_message", "text": format!("Question {n}")}));
        items.push(json!({"kind": "assistant_text", "text": "An answer."}));
    }
    items.push(file("/w/a.rs", "modified", "tool"));
    items.push(file("/w/b.rs", "modified", "tool"));
    show(&workspace, &mut visual, chat(json!(items)));
    workspace.read_with(&visual, |this, _| assert!(this.follow));
    click(&mut visual, "turn-files-39");
    refresh(&mut visual);
    let last = visual.debug_bounds("turn-file-1").expect("drawn");
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow);
        let end = this.list.viewport_bounds().bottom() - this.dock_height();
        assert!(
            last.bottom() <= end,
            "{last:?} is behind the composer, from {end:?}"
        );
    });
}
