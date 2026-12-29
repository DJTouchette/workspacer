//! Text search in the editor's explorer (Ctrl+Shift+F): asking once typing
//! pauses, whose answer counts, walking the results and opening one at its
//! line.
use super::*;
use crate::ui::workspace::project_search::SEARCH_AFTER;
use serde_json::{Value, json};
use wks_native::workspace::search::Query;

fn on(cwd: &str) -> View {
    let mut view = state("a");
    let roster = Arc::make_mut(&mut view.sessions.roster);
    roster[0].cwd = cwd.into();
    roster[1].cwd = "/other".into();
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

/// Typing pauses: the searches that sends.
fn pause(
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> Vec<Query> {
    visual
        .executor()
        .advance_clock(SEARCH_AFTER + std::time::Duration::from_millis(10));
    visual.run_until_parked();
    searches(commands)
}

fn searches(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Query> {
    effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::SearchProject(q))) => {
                Some(q)
            }
            _ => None,
        })
        .collect()
}

fn opened(
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> Option<wks_native::conversation::links::FileTarget> {
    effects(commands)
        .into_iter()
        .find_map(|command| match command {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::FilePreview {
                target,
                ..
            })) => Some(target),
            _ => None,
        })
}

fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    query: &Query,
    number: u64,
    reply: Value,
) {
    let request = WorkspaceRequest::SearchProject(query.clone()).into();
    request_state(workspace, visual, request, number, reply);
}

fn found(path: &str, lines: &[u32]) -> Value {
    let matches: Vec<Value> = lines
        .iter()
        .map(|line| {
            json!({"line":line,"column":5,"character":5,"text":"let needle = 1;",
                "preview":"let needle = 1;","start":4,"end":10})
        })
        .collect();
    json!({"file":format!("/work/proj/{path}"),"path":path,"matches":matches})
}

/// Whether the next frame has it: bounds outlive what they were of.
fn shown(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
    visual.debug_bounds(selector).is_some()
}

fn status(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Vec<String> {
    pane_of(workspace, visual).read_with(visual, |pane, _| pane.search_status_for_test())
}

#[gpui::test]
fn ctrl_shift_f_searches_the_project_and_opens_matches_at_their_line(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    show(&workspace, &mut visual, on("/work/proj"));
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    settle(&mut visual);
    assert!(shown(&mut visual, "project-search"));

    // One question once typing pauses, not one per letter.
    visual.simulate_input("need");
    visual.simulate_input("le");
    assert!(searches(&mut commands).is_empty());
    let asked = pause(&mut visual, &mut commands);
    assert_eq!(asked.len(), 1);
    let query = asked[0].clone();
    assert_eq!(
        (query.cwd.as_str(), query.text.as_str()),
        ("/work/proj", "needle")
    );
    assert_eq!(status(&workspace, &visual), ["Searching…"]);
    assert!(!shown(&mut visual, "file-viewer-tree-row-lib.rs"));
    answer(
        &workspace,
        &mut visual,
        &query,
        1,
        json!({"results":[found("src/a.rs", &[3, 40]), found("src/b.rs", &[7])],"truncated":false}),
    );
    assert_eq!(status(&workspace, &visual)[0], "3 matches in 2 files");
    assert!(shown(&mut visual, "project-search-row-4"));

    // The arrows go from line to line, past file names; Enter opens there.
    let pane = pane_of(&workspace, &visual);
    let cursor = |visual: &VisualTestContext| {
        pane.read_with(visual, |pane, _| pane.search_cursor_for_test())
    };
    assert_eq!(cursor(&visual), 1);
    visual.simulate_keystrokes("up");
    assert_eq!(cursor(&visual), 1);
    visual.simulate_keystrokes("down down");
    assert_eq!(cursor(&visual), 4);
    visual.simulate_keystrokes("down up enter");
    visual.run_until_parked();
    let target = opened(&mut commands).expect("Enter opens the match");
    assert_eq!(
        (target.path.as_str(), target.line, target.column),
        ("/work/proj/src/a.rs", Some(40), Some(5))
    );
    let text = "let needle = 1;\n".repeat(50);
    let loaded = json!({"contents": text, "size": text.len()});
    preview_state(&workspace, &mut visual, "a", target, 2, false, None, loaded);
    visual.run_until_parked();
    let line = |visual: &VisualTestContext| {
        pane.read_with(visual, |pane, cx| {
            let position = pane.editor().unwrap().read(cx).cursor_position();
            (position.line, position.character)
        })
    };
    let in_field = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| pane.read(cx).search_focused_for_test(window, cx))
    };
    assert_eq!(line(&visual), (39, 4));
    assert!(in_field(&mut visual), "the next match is an arrow away");

    // Another line of the open file is gone to, not read again.
    visual.simulate_keystrokes("up enter");
    visual.run_until_parked();
    assert!(opened(&mut commands).is_none());
    assert_eq!(line(&visual), (2, 4));
    assert!(in_field(&mut visual));
    // Enter on it once more goes on to its text.
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!in_field(&mut visual));

    // A click opens too, and Escape in the field only leaves the search.
    click(&mut visual, "project-search-row-4");
    assert_eq!(opened(&mut commands).unwrap().line, Some(7));
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    assert!(
        in_field(&mut visual),
        "the shortcut works in the editor too"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!shown(&mut visual, "project-search-status"));
    assert!(workspace.read_with(&visual, |this, _| this.file_viewer().is_some()));
}

#[gpui::test]
fn only_the_answer_to_the_words_in_the_field_is_shown(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    show(&workspace, &mut visual, on("/work/proj"));
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    settle(&mut visual);
    visual.simulate_input("one");
    let first = pause(&mut visual, &mut commands).remove(0);
    visual.simulate_input("s");
    let second = pause(&mut visual, &mut commands).remove(0);
    assert_eq!(second.text, "ones");
    let one = json!({"results":[found("old.rs", &[1])],"truncated":false});
    answer(&workspace, &mut visual, &first, 1, one);
    assert_eq!(
        status(&workspace, &visual),
        ["Searching…"],
        "an older answer"
    );
    let many = json!({"results":[found("a.rs", &[1])],"truncated":true});
    answer(&workspace, &mut visual, &second, 2, many);
    assert!(
        status(&workspace, &visual)[0].starts_with("Showing 1 match in 1 file. There are more")
    );

    // An option asks again at once, and says when a pattern is wrong.
    click(&mut visual, "project-search-regex");
    let third = searches(&mut commands).remove(0);
    assert!(third.options.regex && !third.options.match_case);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                request: WorkspaceRequest::SearchProject(third.clone()).into(),
                number: 3,
                loading: false,
                error: Some("Not a valid regular expression: unclosed group".into()),
                value: Arc::new(Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert_eq!(
        status(&workspace, &visual),
        ["Not a valid regular expression: unclosed group"]
    );
    assert!(!shown(&mut visual, "project-search-row-0"));

    // Listing ignored files searches them too.
    click(&mut visual, "file-viewer-files-ignored");
    let fourth = pause(&mut visual, &mut commands).remove(0);
    assert!(fourth.include_ignored);
    let none = json!({"results":[],"truncated":false});
    answer(&workspace, &mut visual, &fourth, 4, none);
    assert_eq!(status(&workspace, &visual), ["No matches."]);
    assert!(opened(&mut commands).is_none());
    visual.simulate_keystrokes("enter down enter");
    assert!(opened(&mut commands).is_none(), "nothing to open");

    // Another folder in the same editor is searched itself: what was found
    // in the first one leaves with it.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_editor("a", "/work/else", window, cx)
        })
    });
    assert_eq!(status(&workspace, &visual), ["Searching…"]);
    let fifth = pause(&mut visual, &mut commands).remove(0);
    assert_eq!(
        (fifth.cwd.as_str(), fifth.text.as_str()),
        ("/work/else", "ones")
    );

    // Another session closes the editor, search and all.
    let mut other = workspace.read_with(&visual, |this, _| (*this.view).clone());
    other.sessions.selected = Some("b".into());
    show(&workspace, &mut visual, other);
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    assert!(pause(&mut visual, &mut commands).is_empty());
    assert!(status(&workspace, &visual).is_empty());
}

#[gpui::test]
fn a_search_moves_with_the_editor_into_its_own_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    show(&workspace, &mut visual, on("/work/proj"));
    let target = file_target("/work/proj/src/a.rs");
    let loaded = json!({"contents": "needle\n", "size": 7});
    preview_state(&workspace, &mut visual, "a", target, 1, false, None, loaded);
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    settle(&mut visual);
    visual.simulate_input("needle");
    let query = pause(&mut visual, &mut commands).remove(0);
    let reply = json!({"results":[found("src/a.rs", &[1])],"truncated":false});
    answer(&workspace, &mut visual, &query, 1, reply);
    click(&mut visual, "file-viewer-popout");
    visual.run_until_parked();
    let (handle, _) = workspace.read_with(&visual, |this, _| this.viewer_popout().unwrap());
    let mut window = VisualTestContext::from_window(handle.into(), cx);
    window.run_until_parked();
    assert!(shown(&mut window, "project-search-row-1"));
    assert!(
        pause(&mut window, &mut commands).is_empty(),
        "already answered"
    );
    window.simulate_keystrokes("ctrl-shift-f");
    window.simulate_input("s");
    let query = pause(&mut window, &mut commands).remove(0);
    let reply = json!({"results":[found("src/a.rs", &[1, 2, 3])],"truncated":false});
    answer(&workspace, &mut visual, &query, 2, reply);
    window.run_until_parked();
    assert!(shown(&mut window, "project-search-row-3"));
    // Docking back brings it along again.
    click(&mut window, "file-viewer-dock");
    visual.run_until_parked();
    settle(&mut visual);
    assert!(shown(&mut visual, "project-search-row-3"));
}

#[gpui::test]
fn search_is_offered_only_where_the_hub_has_it_and_the_files_are_here(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = on("/work/proj");
    view.shell.methods = Some(Arc::new(vec!["fs.listEntries".into()]));
    show(&workspace, &mut visual, view);
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    settle(&mut visual);
    assert!(shown(&mut visual, "file-viewer-explorer"));
    assert!(!shown(&mut visual, "project-search"));
    workspace.read_with(&visual, |this, _| {
        assert!(!this.project_search_reachable());
        assert_eq!(
            this.extras.notice,
            "This hub doesn’t offer search in files."
        );
    });
    let mut view = on("/work/proj");
    view.sessions.selected = Some("hub:studio/a".into());
    Arc::make_mut(&mut view.sessions.roster)[0].id = "hub:studio/a".into();
    show(&workspace, &mut visual, view);
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.project_search_reachable());
            this.open_project_search(window, cx);
            assert_eq!(
                this.extras.notice,
                wks_native::topology::federation::REMOTE_ONLY_THERE
            );
        })
    });
    assert!(effects(&mut commands).is_empty());
    // The palette has it where it works.
    show(&workspace, &mut visual, on("/work/proj"));
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    visual.simulate_input("search in project");
    visual.run_until_parked();
    click(&mut visual, "omni-item-action-search-project");
    settle(&mut visual);
    assert!(shown(&mut visual, "project-search"));
}

#[gpui::test]
fn a_match_in_a_file_opened_through_a_link_moves_there_and_keeps_its_edits(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    // The session works in a link to /work/proj, where the hub says files are.
    show(&workspace, &mut visual, on("/link"));
    let target = file_target("/link/src/a.rs");
    let text = "let needle = 1;\n".repeat(50);
    let loaded = json!({"contents": text, "size": text.len()});
    preview_state(&workspace, &mut visual, "a", target, 1, false, None, loaded);
    settle(&mut visual);
    let pane = pane_of(&workspace, &visual);
    visual.update(|window, cx| {
        let editor = pane.read(cx).editor().unwrap().clone();
        editor.update(cx, |editor, cx| editor.insert("// mine ", window, cx));
    });
    visual.run_until_parked();
    assert!(pane.read_with(&visual, |pane, _| pane.dirty()));
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    settle(&mut visual);
    visual.simulate_input("needle");
    let query = pause(&mut visual, &mut commands).remove(0);
    let reply = json!({"results":[found("src/a.rs", &[30]), found("src/b.rs", &[2])],
        "truncated":false,"skipped":1});
    answer(&workspace, &mut visual, &query, 1, reply);
    assert!(
        status(&workspace, &visual).contains(&"Some files could not be searched in full.".into())
    );
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(opened(&mut commands).is_none(), "it is open already");
    pane.read_with(&visual, |pane, cx| {
        let editor = pane.editor().unwrap().read(cx);
        assert_eq!(editor.cursor_position().line, 29);
        assert!(editor.value().contains("// mine "));
        assert!(pane.dirty());
    });
    assert!(!shown(&mut visual, "file-viewer-prompt-discard"));
    // Another file still asks about the edits first.
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    assert!(opened(&mut commands).is_none());
    assert!(shown(&mut visual, "file-viewer-prompt-discard"));
}

#[gpui::test]
fn the_shortcut_in_the_editor_says_when_the_hub_has_no_search(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    let mut view = on("/work/proj");
    view.shell.methods = Some(Arc::new(vec!["fs.listEntries".into()]));
    show(&workspace, &mut visual, view);
    let loaded = json!({"contents": "needle\n", "size": 7});
    let target = file_target("/work/proj/a.rs");
    preview_state(&workspace, &mut visual, "a", target, 1, false, None, loaded);
    settle(&mut visual);
    let pane = pane_of(&workspace, &visual);
    visual.update(|window, cx| pane.read(cx).focus_content(window, cx));
    visual.simulate_keystrokes("ctrl-shift-f");
    visual.run_until_parked();
    let still = visual.update(|window, cx| {
        let pane = pane.read(cx);
        pane.has_focus(window, cx) && !pane.search_focused_for_test(window, cx)
    });
    assert!(still, "the keyboard stays with the file");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "This hub doesn’t offer search in files."
        );
    });
}
