//! Projects: the shared registry, navigation and bookmarks.
use super::*;
use wks_native::requests::Policy;

/// `state("a")` with both sessions working in `cwd`.
fn state_at(cwd: &str) -> View {
    let mut view = state("a");
    for session in Arc::make_mut(&mut view.sessions.roster) {
        session.cwd = cwd.into();
    }
    view
}

#[gpui::test]
fn project_navigation_filters_and_seeds_new_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            let rows = Arc::make_mut(&mut view.sessions.roster);
            rows[0].cwd = "/one/app".into();
            rows[1].cwd = "/two/app".into();
            this.demo = false;
            this.settings.default_provider = Provider::Codex;
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.simulate_keystrokes("g p j enter");
    assert!(matches!(next_effect(&mut commands).unwrap(), Command::Select(id) if id == "b"));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.project_filter.as_deref(), Some("/two/app"));
        assert_eq!(this.visible_sessions(cx), vec![1]);
    });
    visual.simulate_keystrokes("n");
    workspace.read_with(&visual, |this, _| {
        assert!(this.new_session);
        assert_eq!(this.provider, "codex");
        assert_eq!(this.projects.cwd.as_str(), "/two/app");
    });
    visual.simulate_input("jkgn");
    workspace.read_with(&visual, |this, cx| {
        assert!(this.prompt.read(cx).value().ends_with("jkgn"))
    });
    assert!(
        next_effect(&mut commands).is_none(),
        "typing in form must not launch or select agents"
    );
}

/// A project with agents already running still offers New agent (row
/// button, `n` on the highlighted row, the sidebar filter's +), which only
/// opens the form on that folder; opening the project still reaches its
/// existing sessions.
#[gpui::test]
fn projects_with_running_agents_can_start_another(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            let rows = Arc::make_mut(&mut view.sessions.roster);
            rows[0].cwd = "/one/app".into();
            rows[0].mode = Some("responding".into());
            rows[1].cwd = "/one/app".into();
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.simulate_keystrokes("g p");
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}
    let button = visual
        .debug_bounds("new-agent-in-project-0")
        .expect("New agent on a project that already has agents");
    visual.simulate_click(button.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.new_session, "the New Agent form opens");
        assert_eq!(this.projects.cwd.as_str(), "/one/app");
        assert_eq!(this.project_filter.as_deref(), Some("/one/app"));
        assert_eq!(
            this.visible_sessions(cx),
            vec![0, 1],
            "both sessions listed"
        );
    });
    assert!(
        next_effect(&mut commands).is_none(),
        "nothing launches or switches until the form is confirmed"
    );
    // The existing sessions stay navigable from the filtered sidebar.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.new_session = false;
            this.show_screen(Screen::Projects, window, cx);
        })
    });
    visual.simulate_keystrokes("enter");
    assert!(matches!(
        next_effect(&mut commands),
        Some(Command::Select(_))
    ));
    let plus = visual
        .debug_bounds("new-agent-in-filter")
        .expect("the project filter offers New agent");
    visual.simulate_click(plus.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.new_session);
        assert_eq!(this.projects.cwd.as_str(), "/one/app");
    });
    assert!(next_effect(&mut commands).is_none());
    // `n` on Projects uses the highlighted row, not the open chat's folder.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.new_session = false;
            this.project_filter = None;
            this.projects.cwd = "/elsewhere".into();
            this.show_screen(Screen::Projects, window, cx);
            window.focus(&this.focus);
        })
    });
    visual.simulate_keystrokes("n");
    workspace.read_with(&visual, |this, _| {
        assert!(this.new_session);
        assert_eq!(this.projects.cwd.as_str(), "/one/app");
    });
}

/// Projects → Edit name and icon writes the shared registry's identity
/// (a new icon URL leaves iconFile for the hub to fill), closes on the
/// verified save, and the downloaded icon then draws as the mark while
/// the name follows the session into the title bar.
#[gpui::test]
fn project_identity_edits_the_shared_registry_and_shows_everywhere(cx: &mut TestAppContext) {
    use base64::Engine;
    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    use wks_native::requests::WorkspaceRequest;
    use wks_native::workspace::projects::{Identity, Patch};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1200.)));
    let registry = |projects: serde_json::Value, revision: u64| RequestState {
        number: revision,
        request: WorkspaceRequest::Projects.into(),
        loading: false,
        value: Arc::new(serde_json::json!({"projects":projects,"favourites":[],
            "recent":[],"configured":[],"revision":revision})),
        error: None,
    };
    let with = |state: RequestState, extra: Option<(&'static str, RequestState)>| {
        let mut view = state_at("/work/app");
        view.put_request(state);
        if let Some((key, extra)) = extra {
            assert_eq!(key, extra.request.key());
            view.put_request(extra);
        }
        Arc::new(view)
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(
                with(
                    registry(serde_json::json!({"/work/app":{"favourite":true}}), 1),
                    None,
                ),
                window,
                cx,
            );
            this.show_screen(Screen::Projects, window, cx);
        })
    });
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}
    let edit = visual
        .debug_bounds("edit-project-0")
        .expect("edit identity");
    visual.simulate_click(edit.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-identity-editor").is_some());
    visual.simulate_input("My App");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.projects.editor.as_ref().unwrap();
            editor
                .icon
                .update(cx, |i, cx| i.set_value("🦀", window, cx));
            editor.favicon.update(cx, |i, cx| {
                i.set_value("https://example.com/i.png", window, cx)
            });
        })
    });
    let save = visual.debug_bounds("project-identity-save").unwrap();
    visual.simulate_click(save.center(), gpui::Modifiers::none());
    let sent = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
            path,
            change,
        })) => Some((path, change)),
        _ => None,
    });
    let identity = Identity {
        label: "My App".into(),
        icon: "🦀".into(),
        favicon: "https://example.com/i.png".into(),
        icon_file: String::new(),
    };
    assert_eq!(
        sent,
        Some(("/work/app".to_owned(), Patch::Identity(identity.clone())))
    );
    let file = "0123456789abcdef0123456789abcdef.png";
    let stored = serde_json::json!({"/work/app":{"favourite":true,"label":"My App",
        "icon":"🦀","favicon":"https://example.com/i.png","iconFile":file}});
    let saved = RequestState {
        number: 1,
        request: WorkspaceRequest::SaveProject {
            path: "/work/app".into(),
            change: Patch::Identity(identity),
        }
        .into(),
        loading: false,
        value: registry(stored.clone(), 2).value,
        error: None,
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                with(registry(stored.clone(), 1), Some(("project-save", saved))),
                window,
                cx,
            );
            assert!(this.projects.editor.is_none(), "closes once verified");
            assert_eq!(this.projects.notice, "Name and icon saved.");
            assert_eq!(this.project_name("/work/app/"), "My App");
        })
    });
    let wanted = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::ProjectIcons { files })) => {
            Some(files)
        }
        _ => None,
    });
    assert_eq!(wanted, Some(vec![file.to_owned()]));
    assert!(visual.debug_bounds("project-icon-image").is_none());
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let icons = RequestState {
        number: 1,
        request: WorkspaceRequest::ProjectIcons {
            files: vec![file.into()],
        }
        .into(),
        loading: false,
        value: Arc::new(serde_json::json!({file:{"png":
            base64::engine::general_purpose::STANDARD.encode(png.into_inner())}})),
        error: None,
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                with(registry(stored.clone(), 2), Some(("project-icons", icons))),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("project-icon-image").is_some(),
        "the downloaded icon draws as the project mark"
    );
    // Unchanged form: nothing is sent; an unchanged URL keeps its file.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_identity_editor("/work/app".into(), window, cx);
            while commands.try_effect().is_ok() {}
            this.save_identity(false, cx);
            assert_eq!(this.projects.notice, "No changes to save.");
            let editor = this.projects.editor.as_ref().unwrap();
            editor
                .name
                .update(cx, |i, cx| i.set_value("App", window, cx));
            this.save_identity(false, cx);
        })
    });
    let kept = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
            change: Patch::Identity(identity),
            ..
        })) => Some(identity),
        _ => None,
    });
    assert_eq!(
        kept.map(|i| (i.label, i.icon_file)),
        Some(("App".into(), file.into()))
    );
}

#[gpui::test]
fn project_bookmark_can_be_saved_without_launching_an_agent(cx: &mut TestAppContext) {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    use wks_native::requests::WorkspaceRequest;
    use wks_native::workspace::projects::Patch;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    // Pinning by path is folded away behind Add folder until asked for.
    visual.simulate_keystrokes("g p");
    visual.run_until_parked();
    assert!(visual.debug_bounds("add-folder").is_some());
    assert!(visual.debug_bounds("pin-folder-form").is_none());
    visual.simulate_keystrokes("i");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("pin-folder-form").is_some(),
        "i opens it"
    );
    visual.simulate_input("/work/jk-project/");
    visual.simulate_keystrokes("ctrl-enter");
    workspace.read_with(&visual, |this, cx| {
        assert!(this.project_path.read(cx).value().is_empty());
        assert!(
            this.settings.bookmarks("test").is_empty(),
            "the hub is asked first"
        );
    });
    let Some(Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
        path,
        change,
    }))) = next_effect(&mut commands)
    else {
        panic!("pinning asks the hub's registry")
    };
    assert_eq!(
        (path.as_str(), &change),
        ("/work/jk-project", &Patch::Pin(true))
    );
    assert!(next_effect(&mut commands).is_none(), "nothing launches");
    let receipt = |number: u64, error: Option<&str>, value: serde_json::Value| {
        let (path, change, error) = (path.clone(), change.clone(), error.map(str::to_owned));
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.put_request(RequestState {
                    number,
                    request: WorkspaceRequest::SaveProject { path, change }.into(),
                    loading: false,
                    value: Arc::new(value),
                    error,
                });
                this.update_view(Arc::new(view), window, cx);
            })
        }
    };
    // A refused write is never shown as saved; the device keeps it on request.
    visual.update(receipt(
        7,
        Some("operator scope required"),
        serde_json::Value::Null,
    ));
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.projects.notice.contains("operator scope required"));
        assert_eq!(this.projects.fallback.as_deref(), Some("/work/jk-project"));
        assert!(
            !this
                .known_projects()
                .iter()
                .any(|p| p.path == "/work/jk-project")
        );
    });
    let keep = visual.debug_bounds("keep-on-device-projects").unwrap();
    visual.simulate_click(keep.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings.bookmarks("test"), ["/work/jk-project"]);
        assert!(
            this.known_projects()
                .iter()
                .any(|p| p.path == "/work/jk-project")
        );
    });
    // A verified hub save becomes the registry the list is drawn from.
    visual.update(receipt(
        8,
        None,
        serde_json::json!({"revision":1,"projects":{"/work/hub-only":{"favourite":true}},"favourites":[],"recent":[],"configured":[]}),
    ));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.projects.notice, "Pinned.");
        let first = &this.known_projects()[0];
        assert_eq!(
            (first.path.as_str(), first.favourite),
            ("/work/hub-only", true)
        );
    });
}

#[gpui::test]
fn project_snapshot_revisions_beat_request_order_in_every_window(cx: &mut TestAppContext) {
    use wks_native::{
        requests::ContextRequest, requests::RequestState, requests::WorkspaceRequest,
        workspace::projects::Patch,
    };
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let (other, mut second, _commands2, _updates2) = fixture(cx);
    let snapshot = |revision, pinned| {
        Arc::new(serde_json::json!({
            "revision":revision,"projects":{"/work/web":{"favourite":pinned,"lastOpened":10}},
            "favourites":[],"recent":[],"configured":[]
        }))
    };
    let read = |value| RequestState {
        number: 9,
        request: WorkspaceRequest::Projects.into(),
        loading: false,
        value,
        error: None,
    };
    let save = |number, change, value| RequestState {
        number,
        request: WorkspaceRequest::SaveProject {
            path: "/work/web".into(),
            change,
        }
        .into(),
        loading: false,
        value,
        error: None,
    };
    let mut next = state("a");
    // Newer request 9 returned pre-save state; acknowledged save 6 is
    // authoritative. This is the review's Pinned + empty-star regression.
    next.put_request(read(snapshot(1, false)));
    next.put_request(save(6, Patch::Pin(true), snapshot(2, true)));
    for (entity, visual) in [(&workspace, &mut visual), (&other, &mut second)] {
        visual.update(|window, cx| {
            entity.update(cx, |this, cx| {
                this.demo = false;
                this.show_new_session(window, cx);
                this.select_project("/work/web", window, cx);
                this.update_view(Arc::new(next.clone()), window, cx);
                assert!(this.known_project("/work/web").unwrap().favourite);
                assert_eq!(this.projects.notice, "Pinned.");
            })
        });
    }
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}
    let pin = visual.debug_bounds("launch-project-pin").unwrap();
    visual.simulate_click(pin.center(), gpui::Modifiers::default());
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|command| matches!(
            command,
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
                change: Patch::Pin(false),
                ..
            }))
        )),
        "the selected summary offers Unpin after the acknowledged pin"
    );
    // A late old read cannot replace that acknowledged pin either.
    next.workspace.project_save = Default::default();
    next.put_request(RequestState {
        number: 12,
        ..read(snapshot(1, false))
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx);
            assert!(this.known_project("/work/web").unwrap().favourite);
        })
    });
    // A later touch includes the unpin and must outlive an older save.
    let touched = snapshot(4, false);
    next.workspace
        .adopt_registry(wks_native::wire::dto::workspace::registry(&touched));
    next.put_request(save(10, Patch::Pin(false), snapshot(3, false)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx);
            assert!(!this.known_project("/work/web").unwrap().favourite);
            assert_eq!(this.projects.notice, "Unpinned.");
            assert_eq!(this.projects.registry_revision, 4);
        })
    });
    next.put_request(save(
        11,
        Patch::Remove,
        Arc::new(serde_json::json!({"revision":5,"projects":{}})),
    ));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx);
            assert!(this.known_project("/work/web").is_none());
            assert_eq!(this.projects.notice, "Removed from projects.");
        })
    });
    next.put_request(RequestState {
        error: Some("refused".into()),
        ..save(13, Patch::Pin(true), Arc::new(serde_json::Value::Null))
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx);
            assert!(this.projects.notice.contains("refused"));
            assert_eq!(this.projects.fallback.as_deref(), Some("/work/web"));
            assert!(this.known_project("/work/web").is_none());
        })
    });
}

/// A folder's settings hold the commands its new worktrees are set up with:
/// only what changed is sent, and a command of several lines is left alone.
#[gpui::test]
fn worktree_setup_commands_are_edited_in_the_folders_settings(cx: &mut TestAppContext) {
    use wks_native::requests::{ContextRequest, RequestState, WorkspaceRequest};
    use wks_native::workspace::projects::{Identity, Patch};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1600.)));
    let show = |setup: serde_json::Value, revision: u64, visual: &mut VisualTestContext| {
        let mut view = state_at("/work/app");
        view.put_request(RequestState {
            number: revision,
            request: WorkspaceRequest::Projects.into(),
            loading: false,
            value: Arc::new(serde_json::json!({
                "projects": {"/work/app": {"label": "App", "worktreeSetup": setup},
                    "/work/other": {"worktreeSetup": ["make"]}},
                "favourites": [], "recent": [], "configured": [], "revision": revision})),
            error: None,
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view), window, cx);
                this.show_screen(Screen::Projects, window, cx);
                this.open_identity_editor("/work/app".into(), window, cx);
            })
        });
        visual.run_until_parked();
    };
    show(serde_json::json!(["npm ci"]), 1, &mut visual);
    let mut save = |text: &str, name: &str, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.projects.editor.as_ref().unwrap();
                let setup = editor.setup.clone().unwrap();
                setup.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
                let field = editor.name.clone();
                field.update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
            })
        });
        visual.run_until_parked();
        effects(&mut commands);
        click(visual, "project-identity-save");
        effects(&mut commands).into_iter().find_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
                path,
                change,
            })) => Some((path, change)),
            _ => None,
        })
    };
    assert_eq!(save(" npm ci \n\n", "App", &mut visual), None, "unchanged");
    let setup = Patch::Setup {
        was: vec!["npm ci".into()],
        commands: vec!["npm ci".into(), "script:build".into()],
    };
    assert_eq!(
        save("npm ci\nscript:build\n", "App", &mut visual),
        Some(("/work/app".into(), setup.clone()))
    );
    let named = Patch::Identity(Identity {
        label: "Shop".into(),
        ..Default::default()
    });
    assert_eq!(
        save("npm ci\nscript:build", "Shop", &mut visual),
        Some(("/work/app".into(), Patch::Settings(vec![named, setup])))
    );
    visual.update(|window, _| window.clear_debug_bounds());
    show(
        serde_json::json!(["if true\nthen make\nfi"]),
        2,
        &mut visual,
    );
    workspace.read_with(&visual, |this, _| {
        assert!(this.projects.editor.as_ref().unwrap().setup.is_none())
    });
    assert!(visual.debug_bounds("project-setup").is_some());
    assert!(visual.debug_bounds("project-setup-input").is_none());
}

/// A folder's settings hold its saved commands: they are added, changed and
/// removed there, and a saved one runs in a window of its own terminal.
#[gpui::test]
fn project_commands_are_edited_and_run_from_the_folders_settings(cx: &mut TestAppContext) {
    use wks_native::requests::{ContextRequest, RequestState, WorkspaceRequest};
    use wks_native::sessions::terminal::{Command as T, SavedRun};
    use wks_native::workspace::{project_commands::ProjectCommand, projects::Patch};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1600.)));
    let show = |saved: serde_json::Value, revision: u64, visual: &mut VisualTestContext| {
        let mut view = state_at("/work/app");
        view.shell.connected = true;
        view.put_request(RequestState {
            number: revision,
            request: WorkspaceRequest::Projects.into(),
            loading: false,
            value: Arc::new(serde_json::json!({
                "projects": {"/work/app": {"label": "App"}},
                "commands": {"/work/app": saved, "/work/other": [{"name": "x", "command": "y"}]},
                "favourites": [], "recent": [], "configured": [], "revision": revision})),
            error: None,
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view), window, cx);
                this.show_screen(Screen::Projects, window, cx);
                this.open_identity_editor("/work/app".into(), window, cx);
            })
        });
        visual.run_until_parked();
    };
    let dev = ProjectCommand::new("dev", "npm run dev");
    let test = ProjectCommand::new("test", "npm test");
    show(
        serde_json::json!([{"name": "dev", "command": "npm run dev"}, {"name": "test", "command": "npm test"}]),
        1,
        &mut visual,
    );
    let set = |ix: usize, name: &str, command: &str, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.projects.editor.as_ref().unwrap();
                let row = &editor.commands.as_ref().unwrap()[ix];
                let (label, text) = (row.name.clone(), row.command.clone());
                label.update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
                text.update(cx, |i, cx| i.set_value(command.to_owned(), window, cx));
            })
        });
        visual.run_until_parked();
    };
    let sent = |commands: Vec<Command>| {
        commands.into_iter().find_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::SaveProject {
                path,
                change,
            })) => Some((path, change)),
            _ => None,
        })
    };

    // Run the first: the hub is asked by name, and its terminal has a window.
    effects(&mut commands);
    click(&mut visual, "project-command-run-0");
    let run = SavedRun {
        cwd: "/work/app".into(),
        project: "/work/app".into(),
        name: "dev".into(),
    };
    let asked = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Terminal(T::Run { agent, .. }) => SavedRun::of(&agent),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(asked, [run]);
    workspace.read_with(&visual, |this, _| assert!(this.terminal_popout().is_some()));

    // One that differs from what the hub holds waits for Save.
    set(0, "dev", "npm run dev -- --host", &mut visual);
    click(&mut visual, "project-command-run-0");
    assert!(
        !effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Terminal(T::Run { .. })))
    );

    // Two of one name are refused before anything is sent.
    set(1, "dev", "npm test", &mut visual);
    click(&mut visual, "project-identity-save");
    assert_eq!(sent(effects(&mut commands)), None);

    // Change the first, remove the second, add a third and leave one blank.
    click(&mut visual, "project-command-remove-1");
    click(&mut visual, "project-command-add");
    set(1, " lint ", " npm run lint ", &mut visual);
    click(&mut visual, "project-command-add");
    click(&mut visual, "project-identity-save");
    assert_eq!(
        sent(effects(&mut commands)),
        Some((
            "/work/app".into(),
            Patch::Commands {
                was: vec![dev, test],
                commands: vec![
                    ProjectCommand::new("dev", "npm run dev -- --host"),
                    ProjectCommand::new("lint", "npm run lint"),
                ],
            }
        ))
    );

    // Two old ones of one name: they are kept, and block no other change.
    show(
        serde_json::json!([{"name": "x", "command": "a"}, {"name": "x", "command": "b"}]),
        2,
        &mut visual,
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let field = this.projects.editor.as_ref().unwrap().name.clone();
            field.update(cx, |i, cx| i.set_value("Shop", window, cx));
        })
    });
    click(&mut visual, "project-identity-save");
    let (_, change) = sent(effects(&mut commands)).expect("the name is saved");
    assert!(matches!(change, Patch::Identity(_)), "{change:?}");

    // A command of several lines is left to the config file.
    visual.update(|window, _| window.clear_debug_bounds());
    show(
        serde_json::json!([{"name": "all", "command": "make\nmake test"}]),
        3,
        &mut visual,
    );
    assert!(visual.debug_bounds("project-commands").is_some());
    assert!(visual.debug_bounds("project-command-add").is_none());
}
