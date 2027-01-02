//! Settings pages, hub settings, remote sharing, updates and alerts.
use super::*;

/// Settings → Providers shows the hub's child-agent access setting as read
/// (never assumed), and the switch asks the hub to change it.
#[gpui::test]
fn child_agent_full_access_is_a_hub_setting_toggled_from_agents(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let read = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Shell(ShellRequest::ChildAccess {
                set: None
            }))
        )
    });
    assert!(read, "opening Settings reads the hub's setting");
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-child-access").is_some());
    // The Agents card is taller than the default test window.
    visual.simulate_resize(size(px(1000.), px(1600.)));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.child_access, None)
    });
    let mut next = state("a");
    next.shell.child_access = (RequestState {
        number: 1,
        request: ShellRequest::ChildAccess { set: None }.into(),
        loading: false,
        value: Arc::new(serde_json::json!({"childFullAccess":false,"fleetFullAccess":true})),
        error: None,
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(next), window, cx))
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.child_access, Some((false, true)))
    });
    let switch = visual.debug_bounds("child-access-switch").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    let set = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Shell(ShellRequest::ChildAccess { set })) => Some(set),
        _ => None,
    });
    assert_eq!(set, Some(Some(true)));
    // A refused save leaves the last confirmed value in place.
    let mut refused = state("a");
    refused.shell.child_access = (RequestState {
        number: 2,
        request: ShellRequest::ChildAccess { set: Some(true) }.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("operator scope required".into()),
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(refused), window, cx);
            assert_eq!(this.extras.child_access, Some((false, true)));
        })
    });
}

/// Settings → Providers shows the hub's job access setting as read and the
/// switch asks the hub to change it; a refused save keeps the last value.
#[gpui::test]
fn job_full_access_is_a_hub_setting_toggled_from_agents(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let read = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Shell(ShellRequest::JobAccess { set: None }))
        )
    });
    assert!(read, "opening Settings reads the hub's setting");
    visual.simulate_resize(size(px(1000.), px(2000.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-job-access").is_some());
    let mut next = state("a");
    next.shell.job_access = (RequestState {
        number: 1,
        request: ShellRequest::JobAccess { set: None }.into(),
        loading: false,
        value: Arc::new(serde_json::json!({"jobFullAccess":false})),
        error: None,
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(next), window, cx))
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.job_access, Some(false))
    });
    let switch = visual.debug_bounds("job-access-switch").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    let set = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Shell(ShellRequest::JobAccess { set })) => Some(set),
        _ => None,
    });
    assert_eq!(set, Some(Some(true)));
    let mut refused = state("a");
    refused.shell.job_access = (RequestState {
        number: 2,
        request: ShellRequest::JobAccess { set: Some(true) }.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("operator scope required".into()),
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(refused), window, cx);
            assert_eq!(this.extras.job_access, Some(false));
        })
    });
}

/// Settings → Providers: skipping external MCP servers is the hub's shared
/// `agents.ignoreExternalMcp`, read on open and kept on a refused save.
#[gpui::test]
fn external_mcp_skip_is_a_hub_setting_toggled_from_agents(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let read = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Shell(ShellRequest::ExternalMcp {
                set: None
            }))
        )
    });
    assert!(read, "opening Settings reads the hub's setting");
    visual.simulate_resize(size(px(1000.), px(2000.)));
    visual.run_until_parked();
    // Skip external MCP servers is Claude-only, so it lives on the Claude tab.
    assert!(visual.debug_bounds("setting-external-mcp").is_none());
    let claude_tab = visual.debug_bounds("agents-tab-claude").unwrap();
    visual.simulate_click(claude_tab.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-external-mcp").is_some());
    let mut next = state("a");
    next.shell.external_mcp = (RequestState {
        number: 1,
        request: ShellRequest::ExternalMcp { set: None }.into(),
        loading: false,
        value: Arc::new(serde_json::json!({"ignoreExternalMcp":false})),
        error: None,
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(next), window, cx))
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.external_mcp, Some(false))
    });
    let switch = visual.debug_bounds("external-mcp-switch").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    let set = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Shell(ShellRequest::ExternalMcp { set })) => Some(set),
        _ => None,
    });
    assert_eq!(set, Some(Some(true)));
    let mut refused = state("a");
    refused.shell.external_mcp = (RequestState {
        number: 2,
        request: ShellRequest::ExternalMcp { set: Some(true) }.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("operator scope required".into()),
    })
    .into();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(refused), window, cx);
            assert_eq!(this.extras.external_mcp, Some(false));
        })
    });
}

/// Settings → Providers → "Shared memory": the hub's `agents.sharedMemory`,
/// off until switched on, and the notes agents saved, each deleted on a second
/// click that answers with the refreshed list.
#[gpui::test]
fn project_memory_is_switched_on_read_and_deleted_from_settings(cx: &mut TestAppContext) {
    use wks_native::requests::{ContextRequest, RequestState, ShellRequest, WorkspaceRequest};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(3000.)));
    let show = |visual: &mut VisualTestContext, view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let at = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("no {id}"))
            .center();
        visual.simulate_click(at, gpui::Modifiers::none());
        visual.run_until_parked();
    };
    let mut sent = || {
        std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|c| match c {
                Command::Request(request) => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    assert!(
        sent().iter().any(|request| matches!(
            request,
            ContextRequest::Workspace(WorkspaceRequest::ProjectMemory)
        )),
        "opening Settings reads the notes"
    );
    let answer = |view: &mut View, number, request: ContextRequest, value| {
        view.put_request(RequestState {
            number,
            request,
            loading: false,
            value: Arc::new(value),
            error: None,
        })
    };
    let notes = |ids: &[&str]| {
        let notes: Vec<_> = ids
            .iter()
            .map(|id| serde_json::json!({"id":id,"key":"tests","text":"Run make.","at":0,"provider":"codex"}))
            .collect();
        serde_json::json!({
            "user":[{"id":"u1","key":"style","text":"Short answers.","at":0,"provider":"claude"}],
            "projects":[{"project":"/srv/one","notes":notes}],
            "problem": if ids.len() == 1 { "project-memory.json is damaged" } else { "" },
        })
    };
    let mut view = state("a");
    answer(
        &mut view,
        1,
        ShellRequest::HubSettings { set: None }.into(),
        wks_native::shell::hub_settings::hub_settings(&serde_json::json!({})),
    );
    answer(
        &mut view,
        2,
        WorkspaceRequest::ProjectMemory.into(),
        notes(&["n1", "n2"]),
    );
    show(&mut visual, view.clone());
    // Off by default; switching it on writes the hub's setting.
    let switch = visual.debug_bounds("shared-memory-switch").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    assert!(sent().iter().any(|request| matches!(
        request,
        ContextRequest::Shell(ShellRequest::HubSettings { set: Some(change) })
            if change.pointer == "/agents/sharedMemory" && change.value == true
    )));
    // The notes about the user and each project's open on a click, one at a
    // time.
    assert!(visual.debug_bounds("note-row-0").is_none());
    click(&mut visual, "notes-user");
    assert!(visual.debug_bounds("note-row-0").is_some());
    assert!(visual.debug_bounds("note-row-1").is_none());
    click(&mut visual, "notes-project-0");
    assert!(visual.debug_bounds("note-row-1").is_some());
    let forgets = |requests: Vec<ContextRequest>| {
        requests
            .into_iter()
            .filter_map(|request| match request {
                ContextRequest::Workspace(WorkspaceRequest::ForgetNote { id }) => Some(id),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    click(&mut visual, "note-forget-1");
    assert!(forgets(sent()).is_empty(), "the first click only arms it");
    click(&mut visual, "note-forget-1");
    assert_eq!(forgets(sent()), ["n2"]);
    let forgot = WorkspaceRequest::ForgetNote { id: "n2".into() };
    assert!(visual.debug_bounds("notes-problem").is_none());
    answer(&mut view, 3, forgot.into(), notes(&["n1"]));
    // Positions outlive their frame, so only a new one can bring row 0 back.
    visual.update(|window, _| window.clear_debug_bounds());
    show(&mut visual, view);
    assert!(visual.debug_bounds("note-row-0").is_some());
    assert!(
        visual.debug_bounds("note-row-1").is_none(),
        "the refreshed list is on screen"
    );
}

/// Settings → General offers the hub host's shells for new terminals,
/// marks the hub's configured one, saves a pick to the hub, and keeps the
/// last confirmed choice when the hub refuses.
#[gpui::test]
fn default_terminal_shell_is_a_hub_setting_picked_from_its_hosts_shells(cx: &mut TestAppContext) {
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::General;
        })
    });
    let read = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::TerminalShell {
                set: None
            }))
        )
    });
    assert!(read, "opening Settings reads the hub's shells");
    visual.simulate_resize(size(px(1000.), px(1600.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-terminal-shell").is_some());
    let shells = |number, request, value: serde_json::Value, error: Option<&str>| {
        let mut next = state("a");
        next.put_request(RequestState {
            number,
            request,
            loading: false,
            value: Arc::new(value),
            error: error.map(str::to_owned),
        });
        Arc::new(next)
    };
    let listed = serde_json::json!({"shell":"wsl.exe","default":"powershell.exe","listError":null,"shells":[
        {"name":"default","path":"","label":"System default"},
        {"name":"powershell","path":"powershell.exe","label":"PowerShell"},
        {"name":"wsl","path":"wsl.exe","label":"WSL"},
        {"name":"gitbash","path":"C:\\Program Files\\Git\\bin\\bash.exe","label":"Git Bash"},
    ]});
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                shells(
                    1,
                    ContextRequest::Sessions(SessionsRequest::TerminalShell { set: None }),
                    listed.clone(),
                    None,
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.terminal_shell.as_deref(),
            <wks_native::sessions::terminal::ShellSettings as wks_native::requests::Reply>::parse(
                &listed
            )
            .as_ref()
        )
    });
    // Picking the configured shell again sends nothing.
    let wsl = visual.debug_bounds("terminal-shell-2").unwrap();
    visual.simulate_click(wsl.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert!(
        !std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::TerminalShell {
                set: Some(_)
            }))
        ))
    );
    let git = visual.debug_bounds("terminal-shell-3").unwrap();
    visual.simulate_click(git.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    let set = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Sessions(SessionsRequest::TerminalShell {
            set: Some(path),
        })) => Some(path),
        _ => None,
    });
    assert_eq!(set.as_deref(), Some(r"C:\Program Files\Git\bin\bash.exe"));
    // A save the hub dropped (not the hub's owner) keeps the confirmed choice and
    // says why.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                shells(
                    2,
                    ContextRequest::Sessions(SessionsRequest::TerminalShell {
                        set: Some(r"C:\Program Files\Git\bin\bash.exe".into()),
                    }),
                    serde_json::Value::Null,
                    Some("The hub did not save the setting (its config may be busy); try again"),
                ),
                window,
                cx,
            );
            assert_eq!(
            this.extras.terminal_shell.as_deref(),
            <wks_native::sessions::terminal::ShellSettings as wks_native::requests::Reply>::parse(&listed).as_ref()
        );
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("terminal-shell-status").is_some());
}

/// Settings → Providers shows the hub's automatic-title settings as read,
/// changes one field per action, offers the edited harness's live
/// catalog (plus a configured ID it does not list, never substituted), and
/// keeps the last confirmed state when the hub refuses a change.
#[gpui::test]
fn automatic_titles_are_hub_settings_with_provider_and_catalog_model(cx: &mut TestAppContext) {
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    use wks_native::sessions::titles::TitleChange;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings.default_provider = wks_native::kernel::Provider::Codex;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let opened: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok()).collect();
    assert!(opened.iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Sessions(SessionsRequest::Titles {
            set: None
        }))
    )));
    // The default agent's harness is edited first, with its own catalog.
    assert!(opened.iter().any(|c| matches!(c, Command::LoadModels { key, .. } if key.provider == "codex" && key.cwd.is_empty())));
    visual.simulate_resize(size(px(1000.), px(1900.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-auto-title").is_some());
    assert!(visual.debug_bounds("setting-title-model").is_some());
    let titles = |number, value: serde_json::Value, error: Option<&str>| {
        let mut next = state("a");
        next.launch.catalog = wks_native::launch::Catalog {
            key: CatalogKey {
                provider: "codex".into(),
                cwd: String::new(),
                agent: String::new(),
            },
            models: vec![ModelChoice {
                id: "gpt-5.4-mini".into(),
                label: "GPT-5.4 Mini".into(),
                is_default: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        next.put_request(RequestState {
            number,
            request: SessionsRequest::Titles { set: None }.into(),
            loading: false,
            value: Arc::new(value),
            error: error.map(str::to_owned),
        });
        Arc::new(next)
    };
    let read = serde_json::json!({"enabled":true,"provider":"","models":{"codex":"gpt-legacy-pinned"},"legacyModel":"haiku"});
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(titles(1, read.clone(), None), window, cx)
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.extras.titles.as_deref(),
            <wks_native::sessions::titles::TitleSettings as wks_native::requests::Reply>::parse(
                &read
            )
            .as_ref()
        );
        assert_eq!(this.title_harness(), "codex");
        let picker = this.extras.title_picker.read(cx);
        // The configured ID is shown as chosen even though the catalog
        // does not list it — never silently swapped for the default.
        assert_eq!(
            picker.selected_value().map(String::as_str),
            Some("gpt-legacy-pinned")
        );
    });
    // Pin titles to Codex: one field, verified by the hub.
    let pin = visual.debug_bounds("title-provider-2").unwrap();
    visual.simulate_click(pin.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    let sent: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok()).collect();
    assert!(sent.iter().any(|c| matches!(c, Command::Request(ContextRequest::Sessions(SessionsRequest::Titles { set: Some(TitleChange::Provider(p)) })) if p == "codex")));
    // Switch to the Codex tab to pick Codex's title model from its live catalog.
    let codex_tab = visual.debug_bounds("agents-tab-codex").unwrap();
    visual.simulate_click(codex_tab.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-codex-title-model").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .title_picker
                .update(cx, |picker, cx| picker.focus(window, cx));
        })
    });
    // The menu opens on the configured row (listed last); one row up is
    // the catalog model.
    visual.simulate_keystrokes("enter up enter");
    visual.run_until_parked();
    let picked = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Sessions(SessionsRequest::Titles {
            set: Some(change),
        })) => Some(change),
        _ => None,
    });
    assert_eq!(
        picked,
        Some(TitleChange::Model {
            provider: "codex".into(),
            model: "gpt-5.4-mini".into()
        })
    );
    // Return to General for the shared on/off switch.
    let general_tab = visual.debug_bounds("agents-tab-general").unwrap();
    visual.simulate_click(general_tab.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    // The switch turns titles off on the hub.
    let switch = visual.debug_bounds("auto-title-switch").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    let off = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Sessions(SessionsRequest::Titles {
            set: Some(change),
        })) => Some(change),
        _ => None,
    });
    assert_eq!(off, Some(TitleChange::Enabled(false)));
    // A refused change keeps the last confirmed settings and says why.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                titles(2, serde_json::Value::Null, Some("config busy")),
                window,
                cx,
            );
            assert_eq!(
            this.extras.titles.as_deref(),
            <wks_native::sessions::titles::TitleSettings as wks_native::requests::Reply>::parse(&read).as_ref()
        );
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("title-status").is_some());
}

#[gpui::test]
fn settings_categories_and_search_filter_preferences(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    visual.simulate_keystrokes("g s");
    visual.run_until_parked();
    // One category at a time; General first.
    assert!(visual.debug_bounds("setting-notifications").is_some());
    assert!(visual.debug_bounds("setting-vim").is_none());
    // j / k step through categories in Normal mode: Appearance, then
    // Custom themes.
    visual.simulate_keystrokes("j");
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-theme").is_some());
    visual.simulate_keystrokes("j");
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-custom-themes").is_some());
    // Debug bounds can linger a frame after a category with few rows, so
    // pin the category itself rather than a selector's absence.
    assert_eq!(
        workspace.read_with(&visual, |this, _| this.settings_section),
        settings::SettingsSection::Themes
    );
    let keyboard = visual.debug_bounds("settings-nav-Keyboard").unwrap();
    visual.simulate_click(keyboard.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-vim").is_some());
    // `/` searches every category at once.
    visual.simulate_keystrokes("/");
    visual.simulate_input("clock");
    visual.run_until_parked();
    // Results span categories (debug bounds outlive removed rows, so
    // filtering itself is pinned by `settings_match`'s unit test).
    assert!(visual.debug_bounds("setting-clock").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_search
                .update(cx, |input, cx| input.set_value("font mono", window, cx));
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-code-font").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_search
                .update(cx, |input, cx| input.set_value("zzzz", window, cx));
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-no-results").is_some());
    // Picking a category clears the search.
    let chat = visual.debug_bounds("settings-nav-Chat").unwrap();
    visual.simulate_click(chat.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-simple-chat").is_some());
    workspace.read_with(&visual, |this, cx| {
        assert!(this.settings_search.read(cx).value().is_empty())
    });
}

/// A preference no group lists still shows, but in a leftover "Other" card:
/// every one shipped has a place of its own.
#[gpui::test]
fn every_setting_belongs_to_a_group_of_its_category(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let ungrouped = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // A theme in use adds the editor's rows.
            this.create_custom_theme(window, cx);
            this.ungrouped_settings(cx)
        })
    });
    assert!(ungrouped.is_empty(), "{ungrouped:?}");
}

/// The rail and the search box stay in place while a long category scrolls,
/// and the next category opens at its top.
#[gpui::test]
fn settings_rail_stays_put_and_each_category_opens_at_its_top(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(700.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::Appearance, cx);
        })
    });
    visual.run_until_parked();
    let nav = visual.debug_bounds("settings-nav-About").unwrap();
    let search = visual.debug_bounds("settings-search").unwrap();
    let theme = visual.debug_bounds("setting-theme").unwrap();
    let page = visual.debug_bounds("settings-page").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: page.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-200.))),
        ..Default::default()
    });
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("setting-theme").unwrap().top(),
        theme.top() - px(200.),
        "the cards scroll"
    );
    assert_eq!(visual.debug_bounds("settings-nav-About").unwrap(), nav);
    assert_eq!(visual.debug_bounds("settings-search").unwrap(), search);
    visual.simulate_keystrokes("k j");
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("setting-theme").unwrap().top(),
        theme.top(),
        "a category opens at its top"
    );
}

#[gpui::test]
fn settings_shortcuts_update_defaults_without_touching_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_keystrokes("g s a v");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings.default_provider, Provider::Codex);
        assert!(!this.settings.vim_navigation);
    });
    assert!(commands.try_effect().is_err());
    visual.simulate_keystrokes("escape g p");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation)
    });
    visual.simulate_keystrokes("ctrl-p");
    workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Projects));
}

#[gpui::test]
fn narrow_settings_rail_keeps_every_category_reachable(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.settings.sidebar_width = 304.;
            this.show_screen(Screen::Settings, window, cx);
        })
    });
    visual.simulate_resize(size(px(760.), px(600.)));
    visual.run_until_parked();
    let rail = visual.debug_bounds("settings-rail").unwrap();
    assert_eq!(rail.size.width, px(40.), "icon rail beside a wide sidebar");
    let keyboard = visual.debug_bounds("settings-nav-Keyboard").unwrap();
    assert!(keyboard.size.width > px(0.) && rail.contains(&keyboard.center()));
    visual.simulate_click(keyboard.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings_section, settings::SettingsSection::Keyboard)
    });
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("settings-rail").unwrap().size.width,
        px(200.),
        "labelled rail when there is room"
    );
}

// A background session that finishes its turn raises one OS alert. The
// test build records alerts instead of posting them (see
// `post_attention_alerts`): real WinRT toasts from successive test
// threads crashed the serial Windows suite.
#[gpui::test]
fn background_turn_end_alerts_once_without_posting_a_real_toast(cx: &mut TestAppContext) {
    features::POSTED_ALERTS.take();
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, session_state: &str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = state("b");
                Arc::make_mut(&mut next.sessions.roster)[0].mode = Some(session_state.into());
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        features::POSTED_ALERTS.take()
    };
    assert!(
        show(&mut visual, "input").is_empty(),
        "the first view is no transition"
    );
    assert!(
        show(&mut visual, "responding").is_empty(),
        "starting work is quiet"
    );
    assert_eq!(
        show(&mut visual, "input"),
        [("Work completed".to_owned(), "Alpha".to_owned())],
        "the finished turn alerts, named for its session"
    );
    assert!(
        show(&mut visual, "input").is_empty(),
        "one alert per transition"
    );
    visual.update(|window, cx| {
        assert!(
            !window.is_window_active(),
            "alerts are for a background window"
        );
        workspace.update(cx, |this, _| this.settings.notifications = false)
    });
    show(&mut visual, "responding");
    assert!(
        show(&mut visual, "input").is_empty(),
        "notifications off: no alert"
    );
}

// A muted session, or a kind of alert that is off, raises none; the session's
// details mute it, and Settings lists it.
#[gpui::test]
fn alerts_leave_out_muted_sessions_and_kinds_switched_off(cx: &mut TestAppContext) {
    use wks_native::sessions::session::AlertKind;
    features::POSTED_ALERTS.take();
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1600.)));
    let turn_ends = |visual: &mut VisualTestContext| {
        for mode in ["responding", "input"] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let mut next = state("a");
                    Arc::make_mut(&mut next.sessions.roster)[0].mode = Some(mode.into());
                    this.update_view(Arc::new(next), window, cx);
                })
            });
            visual.run_until_parked();
        }
        features::POSTED_ALERTS.take().len()
    };
    let show = |visual: &mut VisualTestContext, screen| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.show_screen(screen, window, cx));
            window.clear_debug_bounds();
        });
        visual.run_until_parked();
    };
    turn_ends(&mut visual);
    assert_eq!(turn_ends(&mut visual), 1);
    show(&mut visual, Screen::Session);
    click(&mut visual, "mute-session");
    assert_eq!(turn_ends(&mut visual), 0, "muted");
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.enter_settings_section(settings::SettingsSection::General, cx)
        })
    });
    show(&mut visual, Screen::Settings);
    click(&mut visual, "unmute-a");
    assert_eq!(turn_ends(&mut visual), 1, "unmuted");
    for (kind, alerts) in [(AlertKind::Requests, 1), (AlertKind::Finished, 0)] {
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| this.settings.alerts_off = [kind].into())
        });
        assert_eq!(turn_ends(&mut visual), alerts, "{kind:?} off");
    }
}

// Clicking an alert opens its session, even from another screen; a window
// pinned to a different session is only brought forward.
#[gpui::test]
fn clicked_alert_opens_its_session_unless_the_window_is_pinned(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    let click_alert = |visual: &mut VisualTestContext, id: &str| {
        let id = id.to_owned();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.open_alerted_session(id, window, cx))
        });
        visual.run_until_parked();
    };
    click_alert(&mut visual, "b");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Select(id)] if id == "b"));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation)
    });
    // An alert for a session this hub no longer lists does nothing.
    click_alert(&mut visual, "gone");
    assert!(effects(&mut commands).is_empty());
    visual
        .update(|_, cx| workspace.update(cx, |this, _| this.requested_session = Some("a".into())));
    click_alert(&mut visual, "b");
    assert!(
        effects(&mut commands).is_empty(),
        "a pinned window stays put"
    );
}

#[gpui::test]
fn available_update_shows_a_pill_and_installs_from_about(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let asset = serde_json::json!({"name":"Workspacer-Setup-0.170.0-nightly.1-x64.exe",
        "version":"0.170.0-nightly.1","size":10,"url":"https://github.com/DJTouchette/workspacer/releases/download/nightly/x.exe"});
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.put_request(wks_native::requests::RequestState {
                number: 1,
                request: wks_native::requests::ShellRequest::Updates.into(),
                loading: false,
                value: Arc::new(serde_json::json!({
                    "channel":"nightly","installed":"0.169.0-nightly.1",
                    "latest":"0.170.0-nightly.1","update_available":true,
                    "installable":true,"asset":asset.clone()
                })),
                error: None,
            });
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    let pill = visual.debug_bounds("update-pill").unwrap();
    visual.simulate_click(pill.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Settings);
        assert_eq!(this.settings_section, settings::SettingsSection::About);
    });
    let install = visual.debug_bounds("install-update").unwrap();
    visual.simulate_click(install.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let requested = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Shell(
            wks_native::requests::ShellRequest::DownloadUpdate { asset },
        )) => Some(asset),
        _ => None,
    });
    assert_eq!(requested, Some(asset));
}

#[gpui::test]
fn verified_update_hands_off_only_without_unsaved_edits(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::WorkspaceRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let started: Arc<std::sync::Mutex<Vec<wks_native::shell::updates::InstallerHelper>>> =
        Default::default();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let helper_alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
    workspace.update(&mut visual, |this, _| {
        let helper_alive = helper_alive.clone();
        let (started, fail) = (started.clone(), fail.clone());
        this.extras.update_starter = Arc::new(move |handoff| {
            started.lock().unwrap().push(handoff.clone());
            if fail.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("helper exited before it was ready")
            }
            let alive = helper_alive.clone();
            Ok(wks_native::shell::updates::ReadyHelper::for_test(
                move || Ok(alive.load(std::sync::atomic::Ordering::SeqCst)),
            ))
        });
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    let lib = file_target("/repo/src/lib.rs");
    preview_state(
        &workspace,
        &mut visual,
        "a",
        lib,
        1,
        false,
        None,
        serde_json::json!({"contents": "one\n", "size": 4}),
    );
    settle(&mut visual);
    let pane = pane_of(&workspace, &visual);
    visual.simulate_input("X");
    visual.run_until_parked();
    assert!(pane.read_with(&visual, |p, _| p.dirty()));
    let notice = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| this.extras.update_notice.clone())
    };

    // A verified download never closes over unsaved edits.
    let installer = "/tmp/update/Workspacer-Setup-0.170.0-x64.exe";
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Shell(ShellRequest::DownloadUpdate {
            asset: serde_json::json!({"version": "0.170.0"}),
        }),
        2,
        serde_json::json!({"installer": installer, "version": "0.170.0"}),
    );
    assert!(
        started.lock().unwrap().is_empty(),
        "no helper over unsaved edits"
    );
    assert!(notice(&mut visual).starts_with("Save or discard your unsaved edits"));
    assert!(pane.read_with(&visual, |p, _| p.dirty()), "edits untouched");

    // Once saved, Install hands off the same verified file; a helper that
    // never becomes ready keeps the app open and says why.
    visual.simulate_keystrokes("ctrl-s");
    visual.run_until_parked();
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::SaveFile {
            session: "a".into(),
            path: "/repo/src/lib.rs".into(),
            contents: "Xone\n".into(),
            base: "one\n".into(),
            force: false,
        }),
        5,
        serde_json::json!({"saved": true, "contents": "Xone\n"}),
    );
    assert!(!pane.read_with(&visual, |p, _| p.dirty()));
    let _ = effects(&mut commands);
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    {
        let started = started.lock().unwrap();
        assert_eq!(started.len(), 1);
        let handoff = &started[0];
        assert_eq!(handoff.installer, std::path::PathBuf::from(installer));
        assert_eq!(handoff.expected_version, "0.170.0");
        assert_eq!(handoff.pid, std::process::id());
        assert_eq!(
            handoff.args,
            std::env::args().skip(1).collect::<Vec<_>>(),
            "relaunch keeps the original arguments"
        );
    }
    assert_eq!(
        notice(&mut visual),
        "Update could not start: helper exited before it was ready"
    );
    workspace.read_with(&visual, |this, _| assert!(!this.extras.update_handing_off));

    // Retrying reuses the download and closes once the helper is ready.
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    assert_eq!(started.lock().unwrap().len(), 2);
    assert_eq!(notice(&mut visual), "Closing to install 0.170.0…");
    assert!(
        !effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Shell(ShellRequest::DownloadUpdate { .. }))
        )),
        "never downloaded again"
    );

    // While that helper waits, Install only closes again: new unsaved
    // edits get the editor's question, and no second helper starts.
    visual.simulate_input("Q");
    visual.run_until_parked();
    assert!(pane.read_with(&visual, |p, _| p.dirty()));
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    assert_eq!(started.lock().unwrap().len(), 2, "one helper at a time");
    assert!(
        visual.debug_bounds("file-viewer-unsaved").is_some(),
        "asked first"
    );
    assert!(notice(&mut visual).starts_with("Save or discard your unsaved edits to finish"));
    assert!(pane.read_with(&visual, |p, _| p.dirty()), "edits untouched");
    helper_alive.store(false, std::sync::atomic::Ordering::SeqCst);
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    assert_eq!(
        started.lock().unwrap().len(),
        2,
        "no second helper after an ambiguous/stale receipt"
    );
    assert!(notice(&mut visual).contains("no longer confirms readiness"));
    click(&mut visual, "file-viewer-prompt-discard");
    visual.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        1,
        "a stale helper must not turn Discard into a blind quit"
    );
    assert!(notice(&mut visual).contains("no longer confirms readiness"));
    // A deleted temporary installer clears only the download cache so a
    // subsequent Install can fetch it again instead of retrying forever.
    workspace.update(&mut visual, |this, _| {
        this.extras.update_helper_ready = None;
        this.extras.update_starter =
            Arc::new(|_| Err(wks_native::shell::updates::MissingInstaller.into()));
    });
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.update_installer.is_none())
    });
    assert!(notice(&mut visual).contains("download it again"));
}

/// Settings → About on macOS and Linux: a blocked rollback is explained
/// without a button, the kept version is otherwise offered as a rollback
/// through the same handoff as an update (and withdrawn by Keep editing), a
/// package manager's copy says how to update it, and a skipped version says
/// why it is not offered.
///
/// gpui keeps a selector's bounds once any frame painted it, so every
/// "not shown" check here is on something no earlier step drew.
#[gpui::test]
fn about_offers_rollback_explains_blocks_and_hints_package_managers(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use wks_native::requests::ShellRequest;
    use wks_native::shell::updates::{InstallerHelper, ReadyHelper, RollbackOffer};
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1400.)));
    let started: Arc<std::sync::Mutex<Vec<InstallerHelper>>> = Default::default();
    let cancelled = Arc::new(AtomicBool::new(false));
    let previous = "/home/u/.local/lib/.workspacer-native.previous";
    let offer = |blocked: Option<&str>| RollbackOffer {
        version: "0.170.0".into(),
        previous: previous.into(),
        blocked: blocked.map(str::to_owned),
    };
    workspace.update(&mut visual, |this, _| {
        let (started, cancelled) = (started.clone(), cancelled.clone());
        this.extras.update_starter = Arc::new(move |handoff| {
            started.lock().unwrap().push(handoff.clone());
            let cancelled = cancelled.clone();
            Ok(ReadyHelper::with_cancel(
                || Ok(true),
                move || cancelled.store(true, Ordering::SeqCst),
            ))
        });
        // A database the kept version cannot read.
        this.extras.update_rollback = Some(offer(Some(
            "0.171.0 upgraded the session database to format 9.",
        )));
    });
    let checked = |number: u64, value: serde_json::Value| {
        let mut next = state("a");
        next.put_request(wks_native::requests::RequestState {
            number,
            request: ShellRequest::Updates.into(),
            loading: false,
            value: Arc::new(value),
            error: None,
        });
        Arc::new(next)
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::About, cx);
            this.update_view(
                checked(
                    1,
                    serde_json::json!({"installed":"0.171.0","latest":"0.171.0",
                        "update_available":false,"installable":false,"install":"archive"}),
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    // Blocked: explained, no button, and asking anyway starts nothing.
    assert!(visual.debug_bounds("rollback-blocked").is_some());
    assert!(visual.debug_bounds("rollback-update").is_none());
    assert!(visual.debug_bounds("rollback-caption").is_none());
    assert!(visual.debug_bounds("update-package-hint").is_none());
    assert!(visual.debug_bounds("update-skipped").is_none());
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.roll_back_update(window, cx)));
    visual.run_until_parked();
    assert!(
        started.lock().unwrap().is_empty(),
        "a blocked rollback never starts"
    );

    // Not blocked: offered, and it hands off as a rollback.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.update_rollback = Some(offer(None));
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("rollback-update").is_some());
    assert!(visual.debug_bounds("rollback-caption").is_some());
    // The kept version knows no `workspacer service`, which has its data open.
    workspace.update(&mut visual, |this, _| this.extras.hub_service = true);
    click(&mut visual, "rollback-update");
    visual.run_until_parked();
    assert!(started.lock().unwrap().is_empty());
    workspace.update(&mut visual, |this, _| {
        assert!(this.extras.update_notice.contains("service remove"));
        this.extras.hub_service = false;
    });
    click(&mut visual, "rollback-update");
    visual.run_until_parked();
    {
        let started = started.lock().unwrap();
        assert_eq!(started.len(), 1);
        assert!(started[0].rollback, "a rollback, not an install");
        assert_eq!(started[0].expected_version, "0.170.0");
        assert_eq!(started[0].installer, std::path::PathBuf::from(previous));
    }
    let notice = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| this.extras.update_notice.clone())
    };
    assert_eq!(notice(&mut visual), "Closing to roll back to 0.170.0…");
    // Keep editing withdraws it: nothing is armed for a later quit.
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.cancel_update(cx)));
    assert!(cancelled.load(Ordering::SeqCst));
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.update_helper_ready.is_none());
        assert!(!this.extras.update_rolling_back);
    });
    assert_eq!(notice(&mut visual), "Roll back cancelled.");

    // The arm lapses while the editor asks about unsaved edits: Save asks
    // to install again, the probe no longer confirms, and the app stays
    // open with the arm withdrawn instead of quitting.
    let lapsed = Arc::new(AtomicBool::new(false));
    workspace.update(&mut visual, |this, _| {
        let lapsed = lapsed.clone();
        this.extras.update_starter = Arc::new(move |_| {
            let probes = std::sync::atomic::AtomicUsize::new(0);
            let lapsed = lapsed.clone();
            Ok(ReadyHelper::with_cancel(
                move || Ok(probes.fetch_add(1, Ordering::SeqCst) == 0),
                move || lapsed.store(true, Ordering::SeqCst),
            ))
        });
    });
    click(&mut visual, "rollback-update");
    visual.run_until_parked();
    assert_eq!(notice(&mut visual), "Closing to roll back to 0.170.0…");
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.install_update(window, cx)));
    visual.run_until_parked();
    assert!(lapsed.load(Ordering::SeqCst), "the lapsed arm is withdrawn");
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.update_helper_ready.is_none());
        assert!(!this.extras.update_rolling_back);
    });
    let said = notice(&mut visual);
    assert!(said.contains("stays open"), "{said}");
    assert!(said.contains("Choose Roll back again"), "{said}");

    // A package manager's copy: its own command, no Install button.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.update_rollback = None;
            this.update_view(
                checked(
                    2,
                    serde_json::json!({"installed":"0.171.0","latest":"0.172.0",
                        "update_available":true,"installable":false,"install":"package-manager",
                        "package_hint":"yay -Syu workspacer-bin"}),
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("update-package-hint").is_some());
    assert!(visual.debug_bounds("install-update").is_none());

    // A version rolled back here is not offered, and About says why.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                checked(
                    3,
                    serde_json::json!({"installed":"0.171.0","latest":"0.172.0",
                        "update_available":false,"installable":true,"install":"archive",
                        "skipped":"0.172.0"}),
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("update-skipped").is_some());
    assert!(visual.debug_bounds("install-update").is_none());
}

#[gpui::test]
fn remote_settings_pair_and_revoke_through_owner_requests(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Tall enough that the pairing list is on screen without scrolling.
    visual.simulate_resize(size(px(1000.), px(1400.)));
    let slot = |number: u64,
                request: wks_native::requests::TopologyRequest,
                value: serde_json::Value| wks_native::requests::RequestState {
        number,
        request: request.into(),
        loading: false,
        value: Arc::new(value),
        error: None,
    };
    let base = serde_json::json!({
        "tailscale":{"available":true,"magicName":"node.tailnet.ts.net",
            "serveActive":true,"canServe":true},
        "pairing":{"scope":"operator","canManageTokens":true},
        "tokens":[{"id":"id-view","token":"t-view","scope":"view",
            "label":"Remote Control: view","created":"2026-10-02T10:00:00Z"}]
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::Remote, cx);
            let mut next = state("a");
            next.topology.remote = (slot(
                1,
                wks_native::requests::TopologyRequest::Remote,
                base.clone(),
            ))
            .into();
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    let sent = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|c| match c {
                Command::Request(request) => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(
        sent(&mut commands).iter().any(|r| matches!(
            r,
            ContextRequest::Topology(wks_native::requests::TopologyRequest::Remote)
        )),
        "opening Remote reads live Tailscale state"
    );
    // The switch a phone depends on, where closing the window ends the hub.
    assert!(visual.debug_bounds("remote-keep-running").is_none());
    let kept = std::rc::Rc::new(std::cell::Cell::new(false));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.configure_local(true, kept.clone());
            cx.notify();
        })
    });
    visual.run_until_parked();
    let keep = visual.debug_bounds("remote-keep-running").unwrap();
    let switch = gpui::point(keep.left() + px(8.), keep.center().y);
    visual.simulate_click(switch, gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(kept.get(), "what the close button reads");
    // Triage is the default share; a link exists only once a code is minted.
    workspace.read_with(&visual, |this, _| assert_eq!(this.remote.scope, "triage"));
    assert!(visual.debug_bounds("pairing-qr").is_none());
    let create = visual.debug_bounds("pairing-create").unwrap();
    visual.simulate_click(create.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(sent(&mut commands).iter().any(|r| matches!(r,
        ContextRequest::Topology(wks_native::requests::TopologyRequest::RemoteAction(wks_native::topology::remote::Action::Pair { scope, drives_full_access: false })) if scope == "triage")));

    // The hub answers with a single-use code: the QR carries it in the
    // fragment and a later refresh does not take it off the screen.
    let expires = (chrono::Utc::now() + chrono::Duration::minutes(10))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut minted = base.clone();
    minted["code"] =
        serde_json::json!({"code":"ABCDEFGHIJKLMNOPQRSTUVWX","scope":"triage","expires":expires});
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.topology.remote_action = (slot(
                2,
                wks_native::requests::TopologyRequest::RemoteAction(
                    wks_native::topology::remote::Action::Pair {
                        scope: "triage".into(),
                        drives_full_access: false,
                    },
                ),
                minted,
            ))
            .into();
            next.topology.remote = (slot(
                3,
                wks_native::requests::TopologyRequest::Remote,
                base.clone(),
            ))
            .into();
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("pairing-qr").is_some());
    assert!(visual.debug_bounds("pairing-new").is_some());

    // The owner can let the next phone message agents that run without
    // asking: off until chosen, and the code on screen, minted without it,
    // gives way to a new one.
    let switch = visual.debug_bounds("pairing-full-access").unwrap();
    visual.simulate_click(
        gpui::point(switch.left() + px(12.), switch.center().y),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.remote.drives_full_access);
        assert!(this.remote_code("triage").is_none());
    });
    let create = visual.debug_bounds("pairing-create").unwrap();
    visual.simulate_click(create.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(sent(&mut commands).iter().any(|r| matches!(r,
        ContextRequest::Topology(wks_native::requests::TopologyRequest::RemoteAction(wks_native::topology::remote::Action::Pair { scope, drives_full_access: true })) if scope == "triage")));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.remote.drives_full_access = false;
            cx.notify();
        })
    });
    visual.run_until_parked();

    // Full control is never one click: the first asks, with a warning.
    let operator = visual.debug_bounds("pairing-scope-2").unwrap();
    visual.simulate_click(operator.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert_eq!(this.remote.scope, "operator"));
    // (debug bounds outlive the frame that drew them, so ask the view.)
    workspace.read_with(&visual, |this, _| {
        assert!(this.remote_code("triage").is_some());
        assert!(
            this.remote_code("operator").is_none(),
            "the triage code is not shown as operator"
        );
    });
    let create = visual.debug_bounds("pairing-create").unwrap();
    visual.simulate_click(create.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        sent(&mut commands).is_empty(),
        "choosing full control only warns"
    );
    workspace.read_with(&visual, |this, _| assert!(this.remote.confirm_operator));
    let confirm = visual.debug_bounds("pairing-create-operator").unwrap();
    visual.simulate_click(confirm.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(sent(&mut commands).iter().any(|r| matches!(r,
        ContextRequest::Topology(wks_native::requests::TopologyRequest::RemoteAction(wks_native::topology::remote::Action::Pair { scope, drives_full_access: false })) if scope == "operator")));

    // Revoking names the pairing's id, never a credential.
    let revoke = visual.debug_bounds("pairing-revoke-0").unwrap();
    visual.simulate_click(revoke.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.remote.confirm_revoke.as_deref(), Some("id-view"))
    });
    assert!(
        sent(&mut commands).is_empty(),
        "the first click only asks for confirmation"
    );
    let revoke = visual.debug_bounds("pairing-revoke-0").unwrap();
    visual.simulate_click(revoke.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(sent(&mut commands).iter().any(|r| matches!(r,
        ContextRequest::Topology(wks_native::requests::TopologyRequest::RemoteAction(wks_native::topology::remote::Action::Revoke(id))) if id == "id-view")));
}

/// Only a device the hub says could hold them is offered the rights to decide
/// ticket changes and sites, each its own and off until the owner turns it on for that one.
#[gpui::test]
fn the_owner_lets_one_paired_device_decide_tickets_and_sites(cx: &mut TestAppContext) {
    use wks_native::requests::TopologyRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1400.)));
    let device = |id: &str, scope: &str, may: bool| {
        serde_json::json!({"id": id, "scope": scope, "label": format!("Remote Control: {scope} device"),
            "created": "2026-12-03T10:00:00Z", "expires": "2027-03-03T10:00:00Z",
            "deviceName": "iPhone (paired 3 Dec 2026)", "mayApproveTickets": may, "approvesTickets": false,
            "mayDecideSites": may, "decidesSites": false})
    };
    let value = serde_json::json!({
        "tailscale":{"available":true,"magicName":"node.tailnet.ts.net","serveActive":true,"canServe":true},
        "pairing":{"scope":"operator","canManageTokens":true},
        "tokens":[device("tablet", "triage", false), device("phone", "operator", true)]
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::Remote, cx);
            let mut next = state("a");
            next.topology.remote = (wks_native::requests::RequestState {
                number: 1,
                request: TopologyRequest::Remote.into(),
                loading: false,
                value: Arc::new(value),
                error: None,
            })
            .into();
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    use wks_native::topology::remote::Action;
    type Right = fn(&Action) -> bool;
    let wanted: [(&str, &str, Right); 2] = [
        (
            "pairing-tickets-0",
            "pairing-tickets-1",
            |a| matches!(a, Action::TicketApprovals { id, enabled: true } if id == "phone"),
        ),
        (
            "pairing-sites-0",
            "pairing-sites-1",
            |a| matches!(a, Action::SiteApprovals { id, enabled: true } if id == "phone"),
        ),
    ];
    for (tablet, phone, right) in wanted {
        assert!(visual.debug_bounds(tablet).is_none());
        let row = visual.debug_bounds(phone).unwrap();
        while commands.try_effect().is_ok() {}
        visual.simulate_click(
            gpui::point(row.left() + px(12.), row.center().y),
            gpui::Modifiers::default(),
        );
        visual.run_until_parked();
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|command| match command {
                Command::Request(ContextRequest::Topology(TopologyRequest::RemoteAction(
                    action,
                ))) => Some(action),
                _ => None,
            })
            .collect();
        assert!(sent.len() == 1 && right(&sent[0]), "{phone}: {sent:?}");
    }
}

/// Settings → Custom themes: a new theme forks the one in use, a typed hex
/// value repaints at once, reset restores the base, Corners reshape, and
/// choosing a built-in leaves the custom theme. The gallery then opens.
#[gpui::test]
fn custom_theme_editor_repaints_live_and_falls_back_to_built_ins(cx: &mut TestAppContext) {
    use wks_native::shell::appearance::Corners;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.set_appearance(Appearance::Nord, window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Themes;
        })
    });
    visual.run_until_parked();
    let new = visual.debug_bounds("new-custom-theme").unwrap();
    visual.simulate_click(new.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        let theme = this.custom_themes.active().expect("a new theme is active");
        assert_eq!(
            (theme.name.as_str(), theme.base),
            ("My theme", Appearance::Nord)
        );
        assert_eq!(this.palette().chat, Appearance::Nord.palette().chat);
        // Tests never write the user's config.
        assert!(this.custom_themes_path.is_none());
    });
    assert!(visual.debug_bounds("theme-token-accent").is_some());
    assert!(visual.debug_bounds("theme-contrast").is_some());

    // Typing a full hex value applies it; a partial one waits.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.theme_editor.as_ref().unwrap();
            let accent = editor.field("accent").unwrap();
            accent.update(cx, |input, cx| input.set_value("#ff88", window, cx));
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.palette().accent, Appearance::Nord.palette().accent)
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let accent = this.theme_editor.as_ref().unwrap().field("accent").unwrap();
            accent.update(cx, |input, cx| input.set_value("#ff8800", window, cx));
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.palette().accent, 0xff8800);
        let theme = this.custom_themes.active().unwrap();
        assert_eq!(
            theme.colors.get("accent").map(String::as_str),
            Some("#ff8800")
        );
        // The component library follows too (focus rings, links).
        assert_eq!(
            gpui_component::Theme::global(cx).colors.ring,
            gpui::Hsla::from(rgb(0xff8800))
        );
    });

    // Reset restores the base color and its field. A large landscape
    // window keeps the accent row on screen.
    visual.simulate_resize(gpui::size(px(2400.), px(2000.)));
    visual.run_until_parked();
    let reset = visual.debug_bounds("reset-token-accent").unwrap();
    visual.simulate_click(reset.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        let nord = Appearance::Nord.palette().accent;
        assert_eq!(this.palette().accent, nord);
        let field = this.theme_editor.as_ref().unwrap().field("accent").unwrap();
        assert_eq!(field.read(cx).value().as_ref(), format!("#{nord:06x}"));
    });

    // Corners reshape every surface together.
    let crisp = visual.debug_bounds("theme-corners-0").unwrap();
    visual.simulate_click(crisp.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.custom_themes.active().unwrap().corners, Corners::Crisp);
        let p = this.palette();
        let (control, panel, composer) = Corners::Crisp.radii();
        assert_eq!(
            (p.control_radius, p.panel_radius, p.composer_radius),
            (control, panel, composer)
        );
    });

    // A built-in tile leaves the custom theme but keeps it for later.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.enter_settings_section(settings::SettingsSection::Appearance, cx);
            window.refresh();
        })
    });
    visual.run_until_parked();
    let light = visual.debug_bounds("theme-Light").unwrap();
    visual.simulate_click(light.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.custom_themes.active.is_none());
        assert_eq!(this.custom_themes.themes.len(), 1);
        assert_eq!(this.palette().chat, Appearance::Light.palette().chat);
    });

    // The design-system gallery draws every palette role.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::DesignSystem, window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("design-system").is_some());
}

#[gpui::test]
fn match_system_keeps_a_theme_for_light_and_one_for_dark(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let dark = Workspace::system_is_dark(window);
            this.settings.match_system = true;
            this.settings.system_light = Appearance::CatppuccinLatte;
            this.settings.system_dark = Appearance::Nord;
            this.follow_system(window, cx);
            let (worn, other) = if dark {
                (Appearance::Nord, Appearance::CatppuccinLatte)
            } else {
                (Appearance::CatppuccinLatte, Appearance::Nord)
            };
            assert_eq!(this.appearance, worn, "the system's setting picks");

            // A pick is the theme for the setting the system has now.
            this.choose_theme(Appearance::Gruvbox, window, cx);
            let (now, kept) = if dark {
                (this.settings.system_dark, this.settings.system_light)
            } else {
                (this.settings.system_light, this.settings.system_dark)
            };
            assert_eq!((now, kept), (Appearance::Gruvbox, other));
            this.follow_system(window, cx);
            assert_eq!(this.appearance, Appearance::Gruvbox);

            // Off: the system no longer changes what is worn, or the pair.
            this.settings.match_system = false;
            this.choose_theme(Appearance::Dark, window, cx);
            this.follow_system(window, cx);
            assert_eq!(this.appearance, Appearance::Dark);
            assert_eq!(
                if dark {
                    this.settings.system_dark
                } else {
                    this.settings.system_light
                },
                Appearance::Gruvbox
            );
        })
    });
}

#[test]
fn settings_written_before_match_system_load_with_it_off() {
    let old: wks_native::shell::navigation::Settings =
        serde_json::from_str(r#"{"text_size":16,"reduce_motion":true}"#).unwrap();
    assert!(!old.match_system);
    assert_eq!(old.system_light, Appearance::Light);
    assert_eq!(old.system_dark, Appearance::Dark);
    let saved = serde_json::to_value(wks_native::shell::navigation::Settings {
        match_system: true,
        system_dark: Appearance::TokyoNight,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(saved["system_dark"], "tokyo-night");
    assert_eq!(saved["system_light"], "light");
}

/// Settings → Providers splits general/hub policy from per-harness tabs (Claude,
/// Codex, Antigravity), syncs each harness tab's title catalog even when
/// titles are pinned elsewhere, lets a harness be set as default from its tab,
/// and keeps Settings search finding entries from every tab.
#[gpui::test]
fn agents_settings_tabs_group_per_harness_options_and_keep_search_working(cx: &mut TestAppContext) {
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1200.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut next = state("a");
            next.put_request(RequestState {
                number: 1,
                request: SessionsRequest::Titles { set: None }.into(),
                loading: false,
                value: Arc::new(serde_json::json!({
                    "enabled": true,
                    "provider": "claude",
                    "models": {
                        "claude": "claude-haiku-4-5",
                        "codex": "gpt-5.4-mini",
                        "antigravity": "gemini-flash"
                    }
                })),
                error: None,
            });
            this.update_view(Arc::new(next), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);

    // Starts on General with the tab bar and shared hub settings.
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings_agents_tab, settings::AgentsTab::General);
    });
    assert!(visual.debug_bounds("agents-tabs").is_some());
    assert!(visual.debug_bounds("setting-default-agent").is_some());
    assert!(visual.debug_bounds("setting-child-access").is_some());
    assert!(visual.debug_bounds("setting-diagnose").is_some());

    // Claude tab holds Claude access, Claude title model, external MCP and Claude diagnose model.
    click(&mut visual, "agents-tab-claude");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings_agents_tab, settings::AgentsTab::Claude);
        assert_eq!(this.title_harness(), "claude");
    });
    assert!(
        visual
            .debug_bounds("agents-harness-header-claude")
            .is_some()
    );
    assert!(visual.debug_bounds("agents-default-badge-claude").is_some());
    assert!(visual.debug_bounds("setting-claude-access").is_some());
    assert!(visual.debug_bounds("setting-claude-title-model").is_some());
    assert!(visual.debug_bounds("setting-external-mcp").is_some());
    assert!(
        visual
            .debug_bounds("setting-diagnose-claude-model")
            .is_some()
    );

    // Codex tab loads Codex's catalog and lets Codex be promoted to default.
    let _ = effects(&mut commands);
    click(&mut visual, "agents-tab-codex");
    visual.run_until_parked();
    let codex_loaded = effects(&mut commands)
        .iter()
        .any(|c| matches!(c, Command::LoadModels { key, .. } if key.provider == "codex"));
    assert!(codex_loaded, "switching to Codex tab loads Codex's catalog");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.settings_agents_tab, settings::AgentsTab::Codex);
        assert_eq!(this.title_harness(), "codex");
        assert_eq!(
            this.extras
                .title_picker
                .read(cx)
                .selected_value()
                .map(String::as_str),
            Some("gpt-5.4-mini")
        );
    });
    assert!(visual.debug_bounds("agents-harness-header-codex").is_some());
    assert!(visual.debug_bounds("setting-codex-access").is_some());
    assert!(visual.debug_bounds("setting-codex-title-model").is_some());
    click(&mut visual, "set-default-codex");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings.default_provider, Provider::Codex);
    });
    assert!(visual.debug_bounds("agents-default-badge-codex").is_some());

    // Antigravity tab edits Antigravity's model even while titles are pinned to Claude.
    let _ = effects(&mut commands);
    click(&mut visual, "agents-tab-antigravity");
    visual.run_until_parked();
    let agy_loaded = effects(&mut commands)
        .iter()
        .any(|c| matches!(c, Command::LoadModels { key, .. } if key.provider == "antigravity"));
    assert!(agy_loaded, "switching to Antigravity tab loads its catalog");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.settings_agents_tab, settings::AgentsTab::Antigravity);
        assert_eq!(this.title_harness(), "antigravity");
        assert_eq!(
            this.extras
                .title_picker
                .read(cx)
                .selected_value()
                .map(String::as_str),
            Some("gemini-flash")
        );
    });
    assert!(visual.debug_bounds("setting-antigravity-access").is_some());
    assert!(
        visual
            .debug_bounds("setting-antigravity-title-model")
            .is_some()
    );

    // Settings search still finds Claude-only entries even while on the Antigravity tab.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_search
                .update(cx, |input, cx| input.set_value("mcp", window, cx));
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-external-mcp").is_some());
}

/// Each harness tab has a Binary path (the hub's `agents.binaries`, read and
/// saved through its own request, cleared back to auto-detection) and an
/// Update that only a click starts.
#[gpui::test]
fn harness_binary_path_and_update_live_in_each_harness_tab(cx: &mut TestAppContext) {
    use wks_native::requests::LaunchRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let read = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Launch(LaunchRequest::ProviderClis {
                set: None
            }))
        )
    });
    assert!(read, "opening Settings reads the provider CLIs");
    let reply = |number, request, value: serde_json::Value, error: Option<&str>| {
        let mut next = state("a");
        next.put_request(RequestState {
            number,
            request,
            loading: false,
            value: Arc::new(value),
            error: error.map(str::to_owned),
        });
        Arc::new(next)
    };
    let rows = serde_json::json!([
        {"provider":"claude","customBin":"","local":true,"autoPath":"/usr/bin/claude",
         "resolvedPath":"/usr/bin/claude","source":"detected","error":null,"version":"2.1.3",
         "versionError":null,"update":{"runnable":true,"display":"/usr/bin/claude update","command":true,"method":"native installer"}},
        {"provider":"codex","customBin":"/opt/codex/bin/codex","local":true,"autoPath":null,
         "resolvedPath":"/opt/codex/bin/codex","source":"override","error":null,"version":"0.46.0",
         "versionError":null,"update":{"runnable":false,"display":"npm install -g @openai/codex@latest","command":true,"method":"an unrecognised method"}},
        {"provider":"antigravity","customBin":"","local":true,"autoPath":null,"resolvedPath":null,
         "source":"missing","error":null,"version":null,"versionError":null,
         "update":{"runnable":false,"display":"Install the latest Antigravity CLI from https://antigravity.google","command":false,"method":"an unrecognised method"}}
    ]);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                reply(
                    1,
                    ContextRequest::Launch(LaunchRequest::ProviderClis { set: None }),
                    rows.clone(),
                    None,
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);

    // Codex: the saved override fills the field; Auto-detect clears it.
    click(&mut visual, "agents-tab-codex");
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-codex-binary-path").is_some());
    assert!(visual.debug_bounds("setting-codex-update").is_some());
    assert!(visual.debug_bounds("harness-update-copy-codex").is_some());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.extras.binary_inputs[1].read(cx).value(),
            "/opt/codex/bin/codex"
        );
    });
    let _ = effects(&mut commands);
    click(&mut visual, "binary-path-clear-codex");
    visual.run_until_parked();
    let set = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Launch(LaunchRequest::ProviderClis {
            set: Some(set),
        })) => Some(set),
        _ => None,
    });
    assert_eq!(set, Some(("codex".to_owned(), String::new())));
    // Codex's install is unrecognised: Update stays off, nothing is sent.
    click(&mut visual, "harness-update-codex");
    visual.run_until_parked();
    assert!(
        !std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(ContextRequest::Launch(
                LaunchRequest::ProviderCliUpdate { .. }
            ))
        ))
    );

    // Claude: a path that doesn't exist is refused here, before any save.
    // Absolute on every OS (a bare `/…` has no drive on Windows, which is
    // a different refusal).
    let missing = std::env::temp_dir()
        .join("wks-definitely-not-here")
        .join("claude")
        .to_string_lossy()
        .into_owned();
    click(&mut visual, "agents-tab-claude");
    visual.run_until_parked();
    let _ = effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.binary_inputs[0]
                .update(cx, |input, cx| input.set_value(missing.clone(), window, cx));
        })
    });
    click(&mut visual, "binary-path-save-claude");
    visual.run_until_parked();
    assert!(
        !std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(ContextRequest::Launch(LaunchRequest::ProviderClis {
                set: Some(_)
            }))
        ))
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.binary_error,
            Some(("claude".into(), "Nothing exists at that path.".into()))
        );
    });
    // Update runs only on the click, for that harness.
    click(&mut visual, "harness-update-claude");
    visual.run_until_parked();
    let update = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Launch(LaunchRequest::ProviderCliUpdate { provider })) => {
            Some(provider)
        }
        _ => None,
    });
    assert_eq!(update.as_deref(), Some("claude"));

    // A refused save keeps the confirmed rows and shows the reason inline.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                reply(
                    2,
                    ContextRequest::Launch(LaunchRequest::ProviderClis {
                        set: Some(("claude".into(), "/opt/claude".into())),
                    }),
                    serde_json::Value::Null,
                    Some("The hub did not save the setting (its config may be busy); try again"),
                ),
                window,
                cx,
            );
            assert_eq!(
                this.extras.provider_clis.as_deref(),
                <wks_native::launch::state::CliReport as wks_native::requests::Reply>::parse(&rows)
                    .as_ref()
            );
            assert_eq!(
                this.extras.binary_error.as_ref().map(|(p, _)| p.as_str()),
                Some("claude")
            );
        })
    });
}

/// The Binary path field takes the row's width, with Save and Auto-detect
/// right beside it; in a narrow window it keeps a usable width and the
/// buttons wrap below it instead of squeezing it.
#[gpui::test]
fn binary_path_field_fills_its_row_and_wraps_when_narrow(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    visual.run_until_parked();
    click(&mut visual, "agents-tab-claude");
    let row = visual.debug_bounds("setting-claude-binary-path").unwrap();
    let field = visual.debug_bounds("binary-path-input-claude").unwrap();
    let save = visual.debug_bounds("binary-path-save-claude").unwrap();
    let clear = visual.debug_bounds("binary-path-clear-claude").unwrap();
    assert!(
        field.size.width > row.size.width * 0.6,
        "the field should fill the row: {field:?} in {row:?}"
    );
    assert!(save.left() >= field.right() && save.left() - field.right() <= px(12.));
    assert!((save.center().y - field.center().y).abs() <= px(2.));
    assert!(clear.left() > save.right() && clear.right() <= row.right());
    // The input itself, not just its wrapper, reaches the buttons: a press
    // at the field's right end focuses it.
    visual.simulate_click(
        gpui::point(field.right() - px(6.), field.center().y),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.update(|window, cx| {
        workspace.read(cx).extras.binary_inputs[0]
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }));

    // Narrow: the field keeps its minimum and nothing leaves the row.
    visual.simulate_resize(size(px(720.), px(1800.)));
    visual.run_until_parked();
    let row = visual.debug_bounds("setting-claude-binary-path").unwrap();
    let field = visual.debug_bounds("binary-path-input-claude").unwrap();
    let save = visual.debug_bounds("binary-path-save-claude").unwrap();
    let clear = visual.debug_bounds("binary-path-clear-claude").unwrap();
    assert!(field.size.width >= px(220.), "{field:?}");
    assert!(field.right() <= row.right() && clear.right() <= row.right());
    assert!(
        save.left() >= field.right() || save.top() >= field.bottom(),
        "Save sits beside the field or wraps below it"
    );
}

/// Every option of every segmented control on Settings → Providers, and every
/// provider tab, stays inside its own row at any window width: "Antigravity"
/// and the options after it ran out of the card in a narrow window.
#[gpui::test]
fn provider_settings_options_stay_inside_their_rows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings.sidebar_width = 304.;
            // The tall test window must not collapse the sidebar to its rail.
            this.settings.window_layout = wks_native::shell::navigation::WindowLayout::Landscape;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    let mut outside = Vec::new();
    for width in [720., 860., 1000., 1130., 1400.] {
        visual.simulate_resize(size(px(width), px(2400.)));
        visual.run_until_parked();
        let mut check =
            |visual: &mut VisualTestContext, row: &'static str, options: &[&'static str]| {
                let bounds = visual.debug_bounds(row).unwrap();
                for option in options {
                    let drawn = visual.debug_bounds(option).unwrap();
                    if drawn.left() < bounds.left() || drawn.right() > bounds.right() {
                        outside.push(format!(
                            "{width}: {option} {drawn:?} outside {row} {bounds:?}"
                        ));
                    }
                }
            };
        click(&mut visual, "agents-tab-general");
        visual.run_until_parked();
        for (row, options) in [
            (
                "agents-tabs",
                &[
                    "agents-tab-claude",
                    "agents-tab-codex",
                    "agents-tab-antigravity",
                ][..],
            ),
            (
                "setting-default-agent",
                &["default-agent-0", "default-agent-1", "default-agent-2"],
            ),
            (
                "setting-title-model",
                &["title-provider-0", "title-provider-2", "title-provider-3"],
            ),
            (
                "setting-manager-provider",
                &[
                    "manager-provider-0",
                    "manager-provider-2",
                    "manager-provider-3",
                ],
            ),
        ] {
            check(&mut visual, row, options);
        }
        click(&mut visual, "agents-tab-claude");
        visual.run_until_parked();
        check(
            &mut visual,
            "setting-claude-access",
            &["claude-access-0", "claude-access-3", "claude-access-4"],
        );
        click(&mut visual, "agents-tab-antigravity");
        visual.run_until_parked();
        check(
            &mut visual,
            "setting-antigravity-access",
            &["antigravity-access-0", "antigravity-access-1"],
        );
    }
    assert!(outside.is_empty(), "{}", outside.join("\n"));
}
