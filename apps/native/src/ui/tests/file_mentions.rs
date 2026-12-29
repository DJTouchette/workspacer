//! Files by name: the composer's `@` menu and the palette's Files.
use super::*;
use serde_json::json;
use wks_native::kernel::Provider;

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn pause(visual: &mut VisualTestContext) {
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(400));
    visual.run_until_parked();
}

/// Session "a" of `provider` in `/repo`, its composer empty and focused.
fn ready(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    provider: Provider,
) {
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.cwd = "/repo".into();
    session.provider = provider;
    show(workspace, visual, view);
    effects(commands);
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            this.composer.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            })
        })
    });
    visual.run_until_parked();
}

fn asked(
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> Vec<(Option<String>, String, String, bool)> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::FileSearch {
                host,
                cwd,
                query,
                palette,
            })) => Some((host, cwd, query, palette)),
            _ => None,
        })
        .collect()
}

fn search(query: &str, palette: bool) -> ContextRequest {
    ContextRequest::Workspace(WorkspaceRequest::FileSearch {
        host: None,
        cwd: "/repo".into(),
        query: query.into(),
        palette,
    })
}

fn files(paths: &[&str]) -> serde_json::Value {
    let files: Vec<_> = paths.iter().map(|path| json!({"path": path})).collect();
    json!({"root": "/repo", "files": files, "more": false, "truncated": false})
}

fn draft(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

fn open(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> bool {
    workspace.read_with(visual, |this, cx| this.mention_menu(cx).is_some())
}

#[gpui::test]
fn at_lists_files_and_writes_the_pick_as_a_mention(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("Read @pal");
    visual.run_until_parked();
    assert!(asked(&mut commands).is_empty(), "once typing pauses");
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-menu-searching").is_some());
    pause(&mut visual);
    assert_eq!(
        asked(&mut commands),
        [(None, "/repo".into(), "pal".into(), false)],
        "asked once"
    );
    // Tab waits, and does not leave the composer.
    // An answer for something else typed before is not this one's.
    request_state(
        &workspace,
        &mut visual,
        search("pa", false),
        20,
        files(&["pa.rs"]),
    );
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "Read @pal");
    request_state(
        &workspace,
        &mut visual,
        search("pal", false),
        21,
        files(&["src/ui/palette.rs", "docs/my palette.md"]),
    );
    refresh(&mut visual);
    assert!(
        visual
            .debug_bounds("mention-item-src/ui/palette.rs")
            .is_some()
    );
    // Enter takes the first row, Down the one after; a space needs quotes.
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "Read @src/ui/palette.rs ");
    assert!(!open(&workspace, &visual));
    visual.simulate_input("@pal");
    refresh(&mut visual);
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(
        draft(&workspace, &visual),
        "Read @src/ui/palette.rs @\"docs/my palette.md\" "
    );
}

#[gpui::test]
fn an_address_opens_nothing_and_esc_closes_for_this_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Codex);
    visual.simulate_input("mail dana@acme.com");
    pause(&mut visual);
    assert!(!open(&workspace, &visual));
    assert!(asked(&mut commands).is_empty());
    visual.simulate_input(" @");
    pause(&mut visual);
    assert!(open(&workspace, &visual));
    request_state(
        &workspace,
        &mut visual,
        search("", false),
        20,
        files(&["a.rs", "b.rs"]),
    );
    refresh(&mut visual);
    // Nothing typed after `@`: Enter keeps its ordinary job, a new line here.
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "mail dana@acme.com @\n");
    visual.simulate_keystrokes("backspace");
    pause(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        search("", false),
        22,
        files(&["a.rs", "b.rs"]),
    );
    refresh(&mut visual);
    assert!(open(&workspace, &visual));
    visual.simulate_keystrokes("escape");
    refresh(&mut visual);
    assert!(!open(&workspace, &visual));
    assert!(visual.debug_bounds("mention-menu").is_none());
    // Typing on opens it again. Codex gets the bare path.
    visual.simulate_input("b");
    pause(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        search("b", false),
        23,
        files(&["b.rs"]),
    );
    refresh(&mut visual);
    click(&mut visual, "mention-item-b.rs");
    assert_eq!(draft(&workspace, &visual), "mail dana@acme.com b.rs ");
}

/// Nothing found, a failure and a folder cut short each say so, and Enter
/// stays the composer's.
#[gpui::test]
fn the_menu_says_why_it_is_empty(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@zzz");
    pause(&mut visual);
    let mut none = files(&[]);
    none["truncated"] = json!(true);
    request_state(&workspace, &mut visual, search("zzz", false), 20, none);
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-menu-empty").is_some());
    assert!(visual.debug_bounds("mention-menu-truncated").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: search("zzz", false),
                number: 21,
                loading: false,
                error: Some("no such folder".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-menu-failure").is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "@zzz\n");
}

/// A linked machine's session asks that machine; a hub without the method is
/// not asked, and the menu says so.
#[gpui::test]
fn files_are_found_where_the_session_runs(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let mut view = state("a");
    {
        let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
        session.id = "hub:studio/s1".into();
        session.cwd = "/there".into();
    }
    view.sessions.selected = Some("hub:studio/s1".into());
    show(&workspace, &mut visual, view);
    effects(&mut commands);
    visual.simulate_input("@m");
    pause(&mut visual);
    assert_eq!(
        asked(&mut commands),
        [(Some("studio".into()), "/there".into(), "m".into(), false)]
    );
    // The palette offers none: they could not be opened here.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("main");
    pause(&mut visual);
    assert!(asked(&mut commands).is_empty());
    visual.simulate_keystrokes("escape");

    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/repo".into();
    view.shell.methods = Some(Arc::new(vec!["sessions.list".into()]));
    show(&workspace, &mut visual, view);
    effects(&mut commands);
    visual.simulate_input("@m");
    pause(&mut visual);
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-menu-unavailable").is_some());
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn ctrl_k_opens_a_project_file_by_name(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("ui shot");
    pause(&mut visual);
    assert_eq!(
        asked(&mut commands),
        [(None, "/repo".into(), "ui shot".into(), true)]
    );
    request_state(
        &workspace,
        &mut visual,
        search("ui shot", true),
        20,
        files(&["ui/shot.png", "ui/shots.rs"]),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("omni-item-file-ui/shots.rs").is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let opened = effects(&mut commands).into_iter().find_map(|c| match c {
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::FilePreview {
            session,
            target,
        })) => Some((session, target)),
        _ => None,
    });
    let (session, target) = opened.expect("the file is asked for");
    assert_eq!(session, "a");
    assert_eq!(target.path, "/repo/ui/shot.png");
    assert_eq!(
        target.kind,
        wks_native::conversation::links::FileKind::Image
    );
    assert!(!workspace.read_with(&visual, |this, _| this.omni.open));

    // `#12` is a pull request, not a file.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    effects(&mut commands);
    visual.simulate_input("#12");
    pause(&mut visual);
    assert!(asked(&mut commands).is_empty());
    // Without its `#` it may be in a file's name.
    visual.simulate_keystrokes("home delete");
    pause(&mut visual);
    assert_eq!(
        asked(&mut commands),
        [(None, "/repo".into(), "12".into(), true)]
    );
}

/// The commands files travel in are not messages.
fn sent(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> usize {
    effects(commands)
        .into_iter()
        .filter(|c| !matches!(c, Command::Request(_)))
        .count()
}

/// Enter rewrites only what was spelled: a name that is part of no path is a
/// word, and the message goes as typed. Tab may take the row all the same.
#[gpui::test]
fn enter_sends_a_word_and_leaves_loose_matches_to_tab(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    workspace.update(&mut visual, |this, _| this.settings.enter_sends = true);
    let loose = files(&["src/data_name.rs"]);
    let mut number = 20;
    for text in ["ask @dana", "look in @src/"] {
        visual.simulate_input(text);
        pause(&mut visual);
        let query = text.split('@').nth(1).unwrap();
        request_state(
            &workspace,
            &mut visual,
            search(query, false),
            number,
            loose.clone(),
        );
        number += 1;
        refresh(&mut visual);
        assert!(open(&workspace, &visual));
        effects(&mut commands);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert_eq!(draft(&workspace, &visual), text, "not rewritten");
        assert_eq!(sent(&mut commands), 1, "{text} is sent");
        show(&workspace, &mut visual, {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/repo".into();
            view
        });
    }
    visual.simulate_input("ask @dana");
    pause(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        search("dana", false),
        number,
        loose,
    );
    refresh(&mut visual);
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "ask @src/data_name.rs ");
}

/// Enter before the answer waits for it, with older rows on screen or none.
#[gpui::test]
fn enter_waits_for_the_name_just_typed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    workspace.update(&mut visual, |this, _| this.settings.enter_sends = true);
    for (n, text) in ["@ma", "@mai"].into_iter().enumerate() {
        visual.simulate_input(text);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert_eq!(draft(&workspace, &visual), text);
        assert_eq!(asked(&mut commands).len(), 1, "asked at once");
        let number = 20 + n as u64;
        request_state(
            &workspace,
            &mut visual,
            search(&text[1..], false),
            number,
            files(&["main.rs"]),
        );
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(30));
        visual.run_until_parked();
        assert_eq!(draft(&workspace, &visual), "@main.rs ");
        assert_eq!(sent(&mut commands), 0);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value("", window, cx))
            })
        });
    }
}

/// No answer in time: Enter does its ordinary job, once.
#[gpui::test]
fn enter_goes_ahead_when_the_answer_is_late(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@ma");
    visual.simulate_keystrokes("enter");
    pause(&mut visual);
    assert_eq!(draft(&workspace, &visual), "@ma\n", "a new line by default");
    workspace.update(&mut visual, |this, _| this.settings.enter_sends = true);
    visual.simulate_input("@mo");
    effects(&mut commands);
    visual.simulate_keystrokes("enter enter");
    visual.run_until_parked();
    assert_eq!(sent(&mut commands), 0, "not before");
    pause(&mut visual);
    assert_eq!(sent(&mut commands), 1);
}

/// A pick with the cursor inside a name takes the rest of it along.
#[gpui::test]
fn a_pick_inside_a_name_replaces_all_of_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("see @src/main.rs");
    visual.simulate_keystrokes("left left left left left");
    pause(&mut visual);
    refresh(&mut visual);
    pause(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        search("src/ma", false),
        20,
        files(&["src/map.rs"]),
    );
    refresh(&mut visual);
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(draft(&workspace, &visual), "see @src/map.rs ");
}

/// Files come after the commands, however late: Enter still opens the page.
#[gpui::test]
fn files_never_take_a_commands_place(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("jobs");
    pause(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        search("jobs", true),
        20,
        files(&["src/jobs.rs"]),
    );
    refresh(&mut visual);
    assert!(visual.debug_bounds("omni-item-file-src/jobs.rs").is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let page = workspace.read_with(&visual, |this, _| this.screen);
    assert!(page == Screen::Jobs, "the Jobs page opens");
}
