//! A project's saved commands from the chat: the live rail, the palette and
//! the terminal docked under the conversation.
use super::*;
use wks_native::requests::{RequestState, WorkspaceRequest};
use wks_native::sessions::terminal::{Command as T, SavedRun, Status, Terminal};

/// Sessions `a` and `b`, the open one `selected`, in the folders given; the
/// project /work/app has two commands.
fn view(selected: &str, folders: [&str; 2], runs: &[&SavedRun]) -> View {
    let mut view = state(selected);
    view.shell.connected = true;
    for session in Arc::make_mut(&mut view.sessions.roster) {
        let at = usize::from(session.id != "a");
        session.cwd = folders[at].into();
        session.project_cwd = if folders[at].starts_with("/trees/app") {
            "/work/app".into()
        } else {
            String::new()
        };
    }
    for run in runs {
        view.sessions.terminals.insert(
            run.key().as_str().into(),
            Terminal {
                replaced: false,
                agent: run.key(),
                cwd: run.cwd.clone(),
                shell: Some("s1".into()),
                status: Status::Live,
                error: None,
                attach: 1,
            },
        );
    }
    view.put_request(RequestState {
        number: 1,
        request: WorkspaceRequest::Projects.into(),
        loading: false,
        value: Arc::new(serde_json::json!({
            "projects": {"/work/app": {"label": "App"}},
            "commands": {"/work/app": [
                {"name": "dev", "command": "npm run dev"}, {"name": "test", "command": "make check"}]},
            "favourites": [], "recent": [], "configured": [], "revision": 1})),
        error: None,
    });
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            cx.notify();
        })
    });
    visual.run_until_parked();
    settle_title(workspace, visual);
}

fn dev(cwd: &str) -> SavedRun {
    SavedRun {
        cwd: cwd.into(),
        project: "/work/app".into(),
        name: "dev".into(),
    }
}

fn terminal(commands: Vec<Command>) -> Vec<T> {
    let mut sent = Vec::new();
    for command in commands {
        if let Command::Terminal(command) = command {
            sent.push(command);
        }
    }
    sent
}

/// The rail lists the commands of the session's project; one runs in the
/// session's own folder (here a worktree) and its terminal docks.
#[gpui::test]
fn the_live_rail_runs_a_command_in_the_sessions_worktree(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    let folders = ["/trees/app/fix", "/trees/app/fix"];
    let run = dev(folders[0]);
    show(&workspace, &mut visual, view("a", folders, &[]));
    assert!(visual.debug_bounds("rail-commands").is_none());
    click(&mut visual, "rail-live-commands");
    assert!(visual.debug_bounds("rail-commands").is_some());
    // Its button closes it again, as a press elsewhere does.
    click(&mut visual, "rail-live-commands");
    workspace.read_with(&visual, |this, _| assert!(this.terminal.menu.is_none()));
    click(&mut visual, "rail-live-commands");
    visual.simulate_keystrokes("escape");
    workspace.read_with(&visual, |this, _| assert!(this.terminal.menu.is_none()));
    click(&mut visual, "rail-live-commands");
    effects(&mut commands);
    click(&mut visual, "rail-command-0");
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Run { agent, .. }] if *agent == run.key()),
        "{sent:?}"
    );
    let shown = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            let agent = this.terminal.agent.as_ref().map(ToString::to_string);
            (this.terminal.open, agent.unwrap_or_default())
        })
    };
    assert_eq!(shown(&visual), (true, run.key()));
    workspace.read_with(&visual, |this, _| assert!(this.terminal.menu.is_none()));

    // Another session in the same folder keeps it on screen.
    show(&workspace, &mut visual, view("b", folders, &[&run]));
    assert_eq!(shown(&visual), (true, run.key()));
    assert_eq!(terminal(effects(&mut commands)).len(), 0);
    for tab in ["terminal-tab-shell", "terminal-tab-run-0"] {
        assert!(visual.debug_bounds(tab).is_some(), "{tab}");
    }

    // The tabs go to the session's own shell and back, running nothing.
    click(&mut visual, "terminal-tab-shell");
    assert_eq!(shown(&visual), (true, "b".into()));
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Hide { agent }, T::Open { agent: shell, .. }]
            if *agent == run.key() && shell == "b"),
        "{sent:?}"
    );
    click(&mut visual, "terminal-tab-run-0");
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Open { agent, .. }, T::Hide { .. }] if *agent == run.key()),
        "{sent:?}"
    );

    // Restart stops the command itself and runs it again.
    click(&mut visual, "terminal-restart");
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Restart { agent, .. }] if *agent == run.key()),
        "{sent:?}"
    );

    // A session elsewhere has its own terminal, and none of these.
    show(
        &workspace,
        &mut visual,
        view("a", ["/work/other", folders[1]], &[&run]),
    );
    assert_eq!(shown(&visual), (true, "a".into()));
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Hide { agent }] if *agent == run.key()),
        "{sent:?}"
    );
    assert!(visual.debug_bounds("rail-live-commands").is_none());
    assert!(visual.debug_bounds("terminal-tab-run-0").is_none());
}

/// A command whose terminal ended says so, and runs only when asked.
#[gpui::test]
fn an_ended_command_offers_to_run_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    let folders = ["/work/app", "/work/app"];
    let run = dev(folders[0]);
    show(&workspace, &mut visual, view("a", folders, &[&run]));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.show_run(&run, window, cx));
    });
    let mut ended = view("a", folders, &[&run]);
    let terminals = &mut ended.sessions.terminals;
    terminals.get_mut(run.key().as_str()).unwrap().status = Status::Exited;
    effects(&mut commands);
    show(&workspace, &mut visual, ended);
    assert_eq!(terminal(effects(&mut commands)).len(), 0);
    click(&mut visual, "terminal-start");
    let sent = terminal(effects(&mut commands));
    assert!(
        matches!(&sent[..], [T::Run { agent, .. }] if *agent == run.key()),
        "{sent:?}"
    );
}

#[gpui::test]
fn the_palette_runs_and_edits_the_projects_commands(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(
        &workspace,
        &mut visual,
        view("a", ["/work/app", "/work/app"], &[]),
    );
    let mut search = |query: &str, visual: &mut VisualTestContext| {
        visual.simulate_keystrokes("ctrl-k");
        visual.simulate_input(query);
        visual.run_until_parked();
        effects(&mut commands);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        terminal(effects(&mut commands))
    };
    // By what it runs as well as by its name.
    let sent = search("make check", &mut visual);
    assert!(
        matches!(&sent[..], [T::Run { agent, .. }]
            if SavedRun::of(agent).is_some_and(|run| run.name == "test" && run.cwd == "/work/app")),
        "{sent:?}"
    );
    // Its terminal has the keyboard now, Ctrl+K included.
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.hide_terminal(window, cx)));
    assert_eq!(search("edit project commands", &mut visual).len(), 0);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Projects);
        let editor = this
            .projects
            .editor
            .as_ref()
            .expect("the folder's settings");
        assert_eq!(editor.path, "/work/app");
    });
}

/// Nothing is offered where it could not run.
#[gpui::test]
fn commands_are_offered_only_where_they_run(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    let folders = ["/work/app", "/work/other"];
    show(&workspace, &mut visual, view("a", folders, &[]));
    let offered = |visual: &VisualTestContext, id: &str| {
        workspace.read_with(visual, |this, _| {
            { this.session_commands(id) }.map(|commands| commands.list.len())
        })
    };
    assert_eq!(offered(&visual, "a"), Some(2));
    assert_eq!(offered(&visual, "b"), Some(0));
    assert_eq!(offered(&visual, "gone"), None);
    let mut starting = view("a", folders, &[]);
    starting.launch.shown = Some("a".into());
    show(&workspace, &mut visual, starting);
    assert_eq!(offered(&visual, "a"), None);
    let mut lost = view("a", folders, &[]);
    lost.shell.connected = false;
    show(&workspace, &mut visual, lost);
    assert_eq!(offered(&visual, "a"), None);
}

/// Enter opens the chat that was typed, not a command that shares its words.
#[gpui::test]
fn the_palette_puts_a_session_before_a_command(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut both = view("a", ["/work/app", "/work/app"], &[]);
    Arc::make_mut(&mut both.sessions.roster)[1].label = "Fix failing tests".into();
    show(&workspace, &mut visual, both);
    effects(&mut commands);
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_input("test");
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let sent = effects(&mut commands);
    assert!({ sent.iter() }.any(|c| matches!(c, Command::Select(id) if id == "b")));
    assert_eq!(terminal(sent).len(), 0);
}

/// Run from over the New session form, the command is seen: the form had
/// covered the chat its terminal docks under.
#[gpui::test]
fn a_command_run_from_the_new_session_form_is_shown(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(
        &workspace,
        &mut visual,
        view("a", ["/work/app", "/work/app"], &[]),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_new_session(window, cx);
            assert!(this.new_session);
            this.spawn_pending = true;
            this.run_in_chat(&dev("/work/app"), window, cx);
            assert!(this.new_session && !this.terminal.open);
            this.spawn_pending = false;
            this.run_in_chat(&dev("/work/app"), window, cx);
            assert!(!this.new_session && this.terminal.open);
        })
    });
}

/// One terminal draws in one place: its window takes it from the panel.
#[gpui::test]
fn a_command_opened_in_a_window_leaves_the_panel(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let run = dev("/work/app");
    show(
        &workspace,
        &mut visual,
        view("a", ["/work/app", "/work/app"], &[&run]),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_run(&run, window, cx);
            assert!(this.terminal.open);
            this.run_project_command(run.clone(), window, cx);
            assert!(!this.terminal.open);
        })
    });
}

/// Commands saved by another window or client are offered here too.
#[gpui::test]
fn a_config_change_reads_the_projects_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let folders = ["/work/app", "/work/app"];
    show(&workspace, &mut visual, view("a", folders, &[]));
    let reads = |commands: Vec<Command>| {
        let read = |c: &&Command| {
            matches!(
                c,
                Command::Request(ContextRequest::Workspace(WorkspaceRequest::Projects))
            )
        };
        commands.iter().filter(read).count()
    };
    effects(&mut commands);
    for expected in [1, 0] {
        let mut changed = view("a", folders, &[]);
        changed.shell.config_changes = 1;
        show(&workspace, &mut visual, changed);
        assert_eq!(reads(effects(&mut commands)), expected);
    }
}

/// Another session in the same folder keeps the command on screen; one on a
/// linked machine, whose folder only has the same path, does not.
#[gpui::test]
fn a_docked_command_is_not_shown_under_a_linked_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1800.), px(1000.)));
    let run = dev("/work/app");
    let folders = ["/work/app"; 2];
    show(&workspace, &mut visual, view("a", folders, &[&run]));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.run_in_chat(&run, window, cx));
    });
    let docked = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            this.terminal.agent.as_ref().map(ToString::to_string)
        })
    };
    show(&workspace, &mut visual, view("b", folders, &[&run]));
    assert_eq!(docked(&visual), Some(run.key()));
    let linked = "hub:studio/b";
    let mut there = view(linked, folders, &[&run]);
    Arc::make_mut(&mut there.sessions.roster)[1].id = linked.into();
    show(&workspace, &mut visual, there);
    assert_eq!(docked(&visual).as_deref(), Some(linked));
}
