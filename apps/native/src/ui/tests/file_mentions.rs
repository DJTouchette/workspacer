//! Files by name: the composer's `@` menu and the palette's Files.
use super::*;
use gpui::EntityInputHandler as _;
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
    // The palette finds them there too, and opens one read-only.
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("main");
    pause(&mut visual);
    assert_eq!(
        asked(&mut commands),
        [(None, "hub:studio//there".into(), "main".into(), true)]
    );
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

fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    query: &str,
    paths: &[&str],
) {
    pause(visual);
    request_state(
        workspace,
        visual,
        search(query, false),
        number,
        files(paths),
    );
    refresh(visual);
}

fn clear(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            })
        })
    });
    visual.run_until_parked();
}

/// Enter before the answer does its ordinary job at once, and typing on is
/// never undone by the answer.
#[gpui::test]
fn enter_never_waits_for_an_answer(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@ma");
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "@ma\n", "a new line at once");
    visual.simulate_input("and more");
    answer(&workspace, &mut visual, 20, "ma", &["main.rs"]);
    assert_eq!(draft(&workspace, &visual), "@ma\nand more");

    // Rows for what was typed before are not picked either.
    clear(&workspace, &mut visual);
    visual.simulate_input("@ma");
    answer(&workspace, &mut visual, 21, "ma", &["main.rs"]);
    visual.simulate_input("i");
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-item-main.rs").is_some());
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "@mai\n");

    clear(&workspace, &mut visual);
    workspace.update(&mut visual, |this, _| this.settings.enter_sends = true);
    visual.simulate_input("@mo");
    effects(&mut commands);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(sent(&mut commands), 1, "sent at once");
    answer(&workspace, &mut visual, 22, "mo", &["mod.rs"]);
    assert_eq!(sent(&mut commands), 0, "and once");
}

/// Ctrl+Enter sends what is typed, whether or not the answer is there.
#[gpui::test]
fn ctrl_enter_sends_the_draft_as_typed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@ma");
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    assert_eq!(sent(&mut commands), 1);
    answer(&workspace, &mut visual, 20, "ma", &["main.rs"]);
    assert_eq!(draft(&workspace, &visual), "@ma");
}

/// An answer that comes after Esc, in another session or on the New Agent
/// page changes nothing there.
#[gpui::test]
fn a_late_answer_changes_nothing_elsewhere(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@ma");
    visual.simulate_keystrokes("escape");
    answer(&workspace, &mut visual, 20, "ma", &["main.rs"]);
    assert!(!open(&workspace, &visual), "Esc closed it for this draft");
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "@ma");

    clear(&workspace, &mut visual);
    visual.simulate_input("@mai");
    visual.simulate_keystrokes("enter");
    let mut other = state("b");
    Arc::make_mut(&mut other.sessions.roster)[0].cwd = "/repo".into();
    other.workspace.file_mentions =
        workspace.read_with(&visual, |this, _| this.view.workspace.file_mentions.clone());
    show(&workspace, &mut visual, other);
    answer(&workspace, &mut visual, 21, "mai", &["main.rs"]);
    assert_eq!(draft(&workspace, &visual), "");
    let kept = workspace.read_with(&visual, |this, _| this.unsent().drafts.get("a").cloned());
    assert_eq!(kept.as_deref(), Some("@mai\n"));

    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@mod");
    visual.simulate_keystrokes("enter");
    visual.simulate_keystrokes("ctrl-n");
    visual.run_until_parked();
    effects(&mut commands);
    answer(&workspace, &mut visual, 22, "mod", &["mod.rs"]);
    assert!(!open(&workspace, &visual));
    assert_eq!(sent(&mut commands), 0, "no agent is started");
}

/// While an input method composes, its keys are its own.
#[gpui::test]
fn a_composition_keeps_its_keys(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("@");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "に", None, window, cx)
            })
        })
    });
    visual.run_until_parked();
    answer(&workspace, &mut visual, 20, "に", &["に.md"]);
    for key in ["enter", "tab", "down", "escape"] {
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
        let draft = draft(&workspace, &visual);
        assert!(!draft.contains(".md"), "{key}: {draft}");
    }
    assert_eq!(sent(&mut commands), 0);
}

/// A draft on its way stays as it was sent.
#[gpui::test]
fn a_pick_never_rewrites_a_draft_on_its_way(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("see @ma");
    answer(&workspace, &mut visual, 20, "ma", &["main.rs"]);
    let sending = |visual: &mut VisualTestContext, on: bool| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.sessions.sending.clear();
                if on {
                    view.sessions.sending.push((1, "a".into()));
                }
                this.update_view(Arc::new(view), window, cx);
            })
        });
        refresh(visual);
    };
    sending(&mut visual, true);
    assert!(workspace.read_with(&visual, |this, _| this.composer_held()));
    visual.simulate_keystrokes("tab");
    click(&mut visual, "mention-item-main.rs");
    assert_eq!(draft(&workspace, &visual), "see @ma");
    sending(&mut visual, false);
    click(&mut visual, "mention-item-main.rs");
    assert_eq!(draft(&workspace, &visual), "see @main.rs ");
}

/// A path typed in full still gets the quotes it needs.
#[gpui::test]
fn enter_closes_the_quotes_of_a_path_typed_in_full(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let cases = [
        ("@\"my docs/a.txt", "my docs/a.txt", "@\"my docs/a.txt\" "),
        ("@copy(1)", "copy(1)", "@\"copy(1)\" "),
        ("@main.rs", "main.rs", "@main.rs\n"),
    ];
    for (n, (typed, path, after)) in cases.into_iter().enumerate() {
        clear(&workspace, &mut visual);
        visual.simulate_input(typed);
        answer(&workspace, &mut visual, 20 + n as u64, path, &[path]);
        visual.simulate_keystrokes("enter");
        assert_eq!(draft(&workspace, &visual), after);
    }
}

/// A name typed in front of a word leaves that word alone, with one space
/// between them; punctuation after a name stays too.
#[gpui::test]
fn a_pick_leaves_the_text_after_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    visual.simulate_input("look at this file");
    visual.simulate_keystrokes("left left left left left left left left left");
    for letter in ["@", "m", "a", "in"] {
        visual.simulate_input(letter);
    }
    answer(&workspace, &mut visual, 20, "main", &["src/main.rs"]);
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "look at @src/main.rs this file");
    clear(&workspace, &mut visual);
    // Nor after a space was typed and taken back.
    visual.simulate_input("look at this file");
    visual.simulate_keystrokes("left left left left left left left left left");
    visual.simulate_input("@mai");
    visual.simulate_input(" ");
    visual.simulate_keystrokes("backspace");
    answer(&workspace, &mut visual, 23, "mai", &["src/main.rs"]);
    // Edits less than a second apart are undone together.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "look at @src/main.rs this file");
    // Nor after the pick was undone.
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    });
    assert_eq!(draft(&workspace, &visual), "look at @maithis file");
    answer(&workspace, &mut visual, 24, "mai", &["src/mail.rs"]);
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "look at @src/mail.rs this file");
    clear(&workspace, &mut visual);
    visual.simulate_input("see  now");
    visual.simulate_keystrokes("left left left left");
    visual.simulate_input("@ma");
    answer(&workspace, &mut visual, 21, "ma", &["main.rs"]);
    visual.simulate_keystrokes("tab");
    visual.simulate_input("x");
    assert_eq!(draft(&workspace, &visual), "see @main.rs xnow");
    clear(&workspace, &mut visual);
    visual.simulate_input("(see )");
    visual.simulate_keystrokes("left");
    visual.simulate_input("@ma");
    answer(&workspace, &mut visual, 22, "ma", &["main.rs"]);
    visual.simulate_keystrokes("tab");
    refresh(&mut visual);
    assert_eq!(draft(&workspace, &visual), "(see @main.rs)");
    assert!(!open(&workspace, &visual));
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

/// Session "a" in `/repo` with the fleet around it, `mode` for each.
fn fleet(provider: Provider, others: &[(&str, &str, &str)]) -> View {
    let mut view = state("a");
    let roster = Arc::make_mut(&mut view.sessions.roster);
    roster.truncate(1);
    roster[0].cwd = "/repo".into();
    roster[0].provider = provider;
    for (at, (id, label, mode)) in others.iter().enumerate() {
        let mut session = Session {
            id: (*id).into(),
            label: (*label).into(),
            cwd: "/work/shop".into(),
            mode: Some((*mode).into()),
            ..Default::default()
        };
        session.telemetry.last_activity_ms = Some(100 - at as i64);
        roster.push(session);
    }
    view
}

fn sessions_shown(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Vec<String> {
    use crate::ui::sessions::file_mentions::Row;
    workspace.read_with(visual, |this, cx| {
        let rows = this.mention_menu(cx).map(|menu| menu.rows);
        rows.into_iter()
            .flatten()
            .filter_map(|row| match row {
                Row::Session(offer) => Some(offer.key),
                Row::File(_) => None,
            })
            .collect()
    })
}

/// The text of the one message sent.
fn message(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> String {
    effects(commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Act {
                action: Action::Send(text),
                ..
            } => Some(text),
            _ => None,
        })
        .expect("a message is sent")
}

/// A session picked from the menu reads as its title in the draft; its agent
/// also gets where that session is, and nothing of what was said there.
#[gpui::test]
fn a_session_is_named_and_its_agent_told_where_it_is(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let view = fleet(
        Provider::Claude,
        &[
            ("done", "Login tests", "stopped"),
            ("run", "Fix the login page", "input"),
            ("bill", "Billing", "input"),
        ],
    );
    show(&workspace, &mut visual, view);
    visual.simulate_input("Do as in @login");
    // There before any file, and the file group says it is looking.
    refresh(&mut visual);
    assert_eq!(sessions_shown(&workspace, &visual), ["run", "done"]);
    assert!(visual.debug_bounds("mention-menu-searching").is_some());
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "Do as in @login", "not yet");
    answer(&workspace, &mut visual, 20, "login", &[]);
    assert!(visual.debug_bounds("mention-menu-empty").is_none());
    visual.simulate_keystrokes("enter");
    refresh(&mut visual);
    assert_eq!(
        draft(&workspace, &visual),
        "Do as in session \"Fix the login page\" "
    );
    assert!(!open(&workspace, &visual));
    assert!(visual.debug_bounds("draft-ref-session-run").is_some());

    effects(&mut commands);
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    let text = message(&mut commands);
    let note = "[Session: \"Fix the login page\" (Claude, in \"/work/shop\", on this hub, id run). To read its conversation, call the get_conversation tool with sessionId \"run\".]";
    assert_eq!(
        text,
        format!("Do as in session \"Fix the login page\" \n\n{note}")
    );

    // In the conversation the line is a chip with the title.
    workspace.update_in(&mut visual, |this, window, cx| {
        let mut view = (*this.view).clone();
        let row = wks_native::conversation::transcript::Row {
            role: "You".into(),
            text: text.clone(),
            ..Default::default()
        };
        view.conversation.transcript.rows.push_back(Arc::new(row));
        this.update_view(Arc::new(view), window, cx);
    });
    refresh(&mut visual);
    assert!(visual.debug_bounds("message-sessions").is_some());

    // Taken out of the text, it is not told of either.
    workspace.update(&mut visual, |this, _| {
        assert_eq!(this.attachment_text("a", "Never mind"), "Never mind");
    });
    // The chip's button takes it out of the draft.
    click(&mut visual, "draft-ref-remove-session-run");
    assert_eq!(draft(&workspace, &visual), "Do as in");
}

/// With room for two rows, those are a file and a session, not two headings.
#[gpui::test]
fn a_short_window_shows_a_file_and_a_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let view = fleet(Provider::Claude, &[("s1", "Login one", "input")]);
    show(&workspace, &mut visual, view);
    let mut short = 0;
    for (n, height) in (260..460).step_by(20).enumerate() {
        visual.simulate_resize(size(px(720.), px(height as f32)));
        clear(&workspace, &mut visual);
        visual.simulate_input("@login");
        let files = ["login0.rs", "login1.rs"];
        answer(&workspace, &mut visual, 2 + n as u64, "login", &files);
        refresh(&mut visual);
        let Some(menu) = visual.debug_bounds("mention-menu-list") else {
            continue;
        };
        let sessions = visual.debug_bounds("mention-menu-sessions").unwrap();
        let room = menu.size.height + sessions.size.height;
        if room < px(52.) || room >= px(104.) {
            continue;
        }
        short += 1;
        for (list, row) in [
            (menu, "mention-item-login0.rs"),
            (sessions, "mention-session-s1"),
        ] {
            let row = visual.debug_bounds(row).unwrap();
            assert!(
                row.top() >= list.top() - px(1.) && row.bottom() <= list.bottom() + px(1.),
                "{height}: {row:?} in {list:?}"
            );
        }
    }
    assert!(short > 0, "no window was short");
}

/// Files come first, sessions stay in view below them, and the arrows reach
/// both.
#[gpui::test]
fn files_come_before_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let others = [("s1", "Login one", "input"), ("s2", "Login two", "input")];
    let view = fleet(Provider::Claude, &others);
    show(&workspace, &mut visual, view);
    let paths: Vec<String> = (0..20).map(|n| format!("login{n:02}.rs")).collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    visual.simulate_input("@login");
    answer(&workspace, &mut visual, 20, "login", &paths);
    let list = visual.debug_bounds("mention-menu-list").unwrap();
    let file = visual.debug_bounds("mention-item-login00.rs").unwrap();
    let sessions = visual.debug_bounds("mention-menu-sessions").unwrap();
    let last = visual.debug_bounds("mention-session-s2").unwrap();
    assert!(file.bottom() <= list.bottom() && list.bottom() <= last.top());
    assert!(last.bottom() <= sessions.bottom(), "no scrolling to it");
    // The files past the ones in view are reached with the arrows.
    for _ in 0..19 {
        visual.simulate_keystrokes("down");
    }
    refresh(&mut visual);
    let file = visual.debug_bounds("mention-item-login19.rs").unwrap();
    assert!(file.top() >= list.top() && file.bottom() <= list.bottom());
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "session \"Login one\" ");
    clear(&workspace, &mut visual);
    visual.simulate_input("@login");
    answer(&workspace, &mut visual, 19, "login", &paths);
    visual.simulate_keystrokes("up");
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "session \"Login two\" ");
    clear(&workspace, &mut visual);
    visual.simulate_input("@login");
    answer(&workspace, &mut visual, 21, "login", &paths);
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "@login00.rs ");
}

/// Enter takes a session only when its title has what was typed in one piece,
/// over a file that only has the letters.
#[gpui::test]
fn enter_takes_a_session_that_was_spelled(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let view = fleet(Provider::Claude, &[("s1", "Ask Dana again", "input")]);
    show(&workspace, &mut visual, view);
    visual.simulate_input("@dana");
    answer(&workspace, &mut visual, 20, "dana", &["src/data_name.rs"]);
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "session \"Ask Dana again\" ");

    // Words apart: shown, and left to Tab or the arrows.
    clear(&workspace, &mut visual);
    visual.simulate_input("@\"again ask");
    answer(&workspace, &mut visual, 21, "again ask", &[]);
    assert_eq!(sessions_shown(&workspace, &visual), ["s1"]);
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "@\"again ask\n");

    // Nothing typed: Enter keeps its own job. Picked with an arrow, it is
    // taken, even before the files are there.
    clear(&workspace, &mut visual);
    visual.simulate_input("@");
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "@\n");
    clear(&workspace, &mut visual);
    visual.simulate_input("@ask");
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("enter");
    assert_eq!(draft(&workspace, &visual), "session \"Ask Dana again\" ");
}

/// A file typed in full is what was meant: Enter sends and Tab keeps the
/// file, though a session's title has its name too.
#[gpui::test]
fn a_file_typed_in_full_beats_a_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    workspace.update(&mut visual, |this, _| this.settings.enter_sends = true);
    let view = fleet(Provider::Claude, &[("s1", "Update README.md", "input")]);
    show(&workspace, &mut visual, view);
    visual.simulate_input("@README.md");
    answer(&workspace, &mut visual, 20, "README.md", &["README.md"]);
    assert_eq!(sessions_shown(&workspace, &visual), ["s1"]);
    effects(&mut commands);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(message(&mut commands), "@README.md");
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(&workspace, &visual), "@README.md ");
}

/// Pick the session "Login" into the draft of "a", its agent `mode`.
fn picked(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    mode: &str,
) -> View {
    ready(workspace, visual, commands, Provider::Claude);
    let mut view = fleet(Provider::Claude, &[("run", "Login", "input")]);
    Arc::make_mut(&mut view.sessions.roster)[0].mode = Some(mode.into());
    show(workspace, visual, view.clone());
    visual.simulate_input("As in @login");
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("tab");
    assert_eq!(draft(workspace, visual), "As in session \"Login\" ");
    effects(commands);
    view
}

fn receipt(view: &View, number: u64, action: Action, error: Option<&str>) -> View {
    let mut view = view.clone();
    view.sessions.receipt = Some(ActionReceipt {
        number,
        session: "a".into(),
        action,
        error: error.map(str::to_owned),
        refusal: None,
        delivered: Default::default(),
    });
    view
}

fn update(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

/// A refused send keeps the session with its draft; the next one names it
/// again, and once taken the draft and what it carried are spent.
#[gpui::test]
fn a_refused_send_keeps_the_session_named(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = picked(&workspace, &mut visual, &mut commands, "input");
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    let text = message(&mut commands);
    assert!(text.contains("id run)"));
    let refused = receipt(&view, 1, Action::Send(text.clone()), Some("no"));
    update(&workspace, &mut visual, refused);
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    assert_eq!(message(&mut commands), text);
    let taken = receipt(&view, 2, Action::Send(text), None);
    update(&workspace, &mut visual, taken);
    assert_eq!(draft(&workspace, &visual), "");
    workspace.read_with(&visual, |this, cx| assert!(this.draft_refs(cx).is_empty()));
    assert!(
        !effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::AttachReference { .. }
            ))
        )),
        "another session is no reference of this one"
    );
}

/// Queued, the agent is told of it when its turn comes; the open entry shows
/// the words and a chip.
#[gpui::test]
fn a_queued_message_names_its_session(cx: &mut TestAppContext) {
    use wks_native::sessions::message_queue::{Entry, Op, Queue};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = picked(&workspace, &mut visual, &mut commands, "responding");
    click(&mut visual, "composer-queue");
    let text = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Act {
                action: Action::Queue(Op::Add(text)),
                ..
            } => Some(text),
            _ => None,
        })
        .expect("it is queued");
    assert!(text.contains("id run)"), "{text}");
    Arc::make_mut(&mut view.sessions.roster)[0].queue = Queue {
        entries: vec![Entry {
            id: "q1".into(),
            text: format!("One\nTwo\n{text}"),
            ..Default::default()
        }],
        ..Default::default()
    };
    let taken = receipt(&view, 1, Action::Queue(Op::Add(text)), None);
    update(&workspace, &mut visual, taken);
    assert_eq!(draft(&workspace, &visual), "");
    refresh(&mut visual);
    click(&mut visual, "queue-entry-0-expand");
    refresh(&mut visual);
    assert!(visual.debug_bounds("message-sessions").is_some());
}

/// Another session's draft has its own; back here it is still named.
#[gpui::test]
fn switching_sessions_keeps_the_session_named(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = picked(&workspace, &mut visual, &mut commands, "input");
    let mut other = view.clone();
    other.sessions.selected = Some("run".into());
    update(&workspace, &mut visual, other);
    workspace.read_with(&visual, |this, cx| assert!(this.draft_refs(cx).is_empty()));
    update(&workspace, &mut visual, view);
    assert_eq!(draft(&workspace, &visual), "As in session \"Login\" ");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.draft_refs(cx).len(), 1);
        let text = this.attachment_text("a", this.composer.read(cx).value().as_ref());
        assert!(text.contains("id run)"), "{text}");
    });
}

/// Where the agent has no hub tools there is nothing to offer; where files
/// cannot be listed, sessions still are.
#[gpui::test]
fn sessions_follow_what_the_agent_can_read(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    ready(&workspace, &mut visual, &mut commands, Provider::Claude);
    let others = [
        ("s1", "Login", "input"),
        ("hub:studio/s2", "Login there", "input"),
        ("hub:away/s3", "Login away", "input"),
    ];
    show(
        &workspace,
        &mut visual,
        fleet(Provider::Unknown("gemini".into()), &others),
    );
    visual.simulate_input("@log");
    assert!(sessions_shown(&workspace, &visual).is_empty());

    let mut view = fleet(Provider::Codex, &others);
    for (host, connected) in [("studio", true), ("away", false)] {
        let link = wks_native::topology::federation::Link {
            connected,
            ..Default::default()
        };
        view.topology.peers.links.insert(host.into(), link);
    }
    view.shell.methods = Some(Arc::new(vec!["sessions.list".into()]));
    show(&workspace, &mut visual, view.clone());
    visual.simulate_input("@log");
    refresh(&mut visual);
    assert!(visual.debug_bounds("mention-menu-unavailable").is_some());
    assert_eq!(
        sessions_shown(&workspace, &visual),
        ["s1", "hub:studio/s2"],
        "not the one on a machine that is away"
    );
    click(&mut visual, "mention-session-hub:studio/s2");
    assert_eq!(draft(&workspace, &visual), "session \"Login there\" ");
    effects(&mut commands);
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    let text = message(&mut commands);
    assert!(text.contains("on hub studio, id s2)"), "{text}");
    assert!(
        text.contains("sessionId \"s2\" and hub \"studio\"."),
        "{text}"
    );

    // Its own agent sees only what is there with it.
    view.sessions.selected = Some("hub:studio/s2".into());
    show(&workspace, &mut visual, view);
    visual.simulate_input("@");
    assert!(sessions_shown(&workspace, &visual).is_empty());
}
