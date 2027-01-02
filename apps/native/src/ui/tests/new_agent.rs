//! Starting an agent: the new-agent form, models, effort, access and resume.
use super::*;
use crate::ui::sessions::titles;

/// Open the composer's model menu, click `tab` on its rail (if any) and then
/// `option`, and close the menu.
fn pick(visual: &mut gpui::VisualTestContext, tab: Option<&'static str>, option: &'static str) {
    click(visual, "launch-model-menu");
    if let Some(tab) = tab {
        click(visual, tab);
    }
    click(visual, option);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
}

/// Pick `row` (`<slot>/<model>`) from its harness's tab.
fn pick_model(visual: &mut gpui::VisualTestContext, tab: &'static str, row: &'static str) {
    pick(visual, Some(tab), row);
}

/// Pick an access mode from the model menu's footer.
fn pick_access(visual: &mut gpui::VisualTestContext, mode: &'static str) {
    pick(visual, None, mode);
}

/// Put `models` in the view's background catalogs under `slot`, as a
/// prefetch would.
fn with_known(view: &mut View, slot: &str, models: &[(&str, &str)]) {
    view.launch.known.insert(
        slot.to_owned(),
        models
            .iter()
            .map(|(id, label)| ModelChoice {
                id: (*id).into(),
                label: (*label).into(),
                ..Default::default()
            })
            .collect(),
    );
}

/// Starting a session shows its first message as the user's bubble at
/// once, where the conversation will show it, instead of in a locked
/// composer. A refused launch is back on the form with the message intact.
#[gpui::test]
fn a_launch_shows_its_first_message_at_once_and_a_refusal_restores_the_form(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut initial = state("a");
            Arc::make_mut(&mut initial.sessions.roster)[0].cwd = "/work/project".into();
            this.update_view(Arc::new(initial), window, cx);
            this.show_new_session(window, cx);
            this.prompt.update(cx, |input, cx| {
                input.set_value("Fix the flaky test", window, cx)
            });
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-prompt").is_some());
    assert!(visual.debug_bounds("pending-message").is_none());
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.create(window, cx)));
    visual.run_until_parked();
    let request = std::iter::from_fn(|| commands.try_effect().ok())
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("the launch is sent");
    assert_eq!(request.message, "Fix the flaky test");
    workspace.read_with(&visual, |this, cx| {
        assert!(this.spawn_pending && this.new_session);
        assert_eq!(
            this.launching_message(cx).as_deref(),
            Some("Fix the flaky test")
        );
    });
    let bubble = visual
        .debug_bounds("pending-message")
        .expect("the first message shows as the user's bubble");
    assert!(
        visual.debug_bounds("launch-prompt").is_none(),
        "and not in the composer as well"
    );
    let composer = visual.debug_bounds("launch-task").unwrap();
    assert!(bubble.bottom() <= composer.top(), "above the composer");

    // Refused: the form is back, the message still in its field.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut failed = state("a");
            failed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: None,
                error: Some("provider executable not found".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(failed), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.new_session && !this.spawn_pending);
        assert!(this.launching_message(cx).is_none());
        assert_eq!(this.prompt.read(cx).value(), "Fix the flaky test");
        assert!(this.spawn_error.contains("not found"));
    });
    assert!(visual.debug_bounds("pending-message").is_none());
    assert!(visual.debug_bounds("launch-prompt").is_some());
}

#[gpui::test]
fn new_session_click_leaves_a_pinned_view_and_creates_the_selected_session(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.open_session(Some("a".into()));
            let mut initial = state("a");
            Arc::make_mut(&mut initial.sessions.roster)[0].cwd = "/work/project".into();
            this.update_view(Arc::new(initial), window, cx);
        })
    });
    visual.run_until_parked();
    let button = visual.debug_bounds("new-session-button").unwrap();
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.new_session);
        assert!(this.requested_session.is_none());
        assert_eq!(this.projects.cwd.as_str(), "/work/project");
    });
    while let Ok(command) = commands.try_effect() {
        assert!(
            matches!(command, Command::Refresh) || project_read(&command),
            "opening the form must not launch anything"
        );
    }
    visual.simulate_keystrokes("ctrl-enter");
    let Command::Create(request) = commands
        .try_effect()
        .expect("create from the pinned window")
    else {
        panic!("expected create")
    };
    assert_eq!(request.cwd, "/work/project");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut created = state("b");
            created.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("b".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(created), window, cx);
            assert_eq!(this.view.selected_id(), Some("b"));
            assert!(!this.new_session);
            assert!(this.requested_session.is_none());
        })
    });
    // The acknowledged launch marks its project recently used on the hub,
    // exactly once, and does nothing else.
    let Ok(Command::Request(ContextRequest::Workspace(
        wks_native::requests::WorkspaceRequest::TouchProject { path, at },
    ))) = commands.try_effect()
    else {
        panic!("an acknowledged launch records its project")
    };
    assert_eq!(path, "/work/project");
    assert!(at > 0);
    assert!(commands.try_effect().is_err());
    // A failed launch keeps nothing: a later receipt for a launch this
    // window did not start (another window's) records no project.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = true;
            this.launched_cwd = "/work/failed".into();
            let mut failed = state("b");
            failed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 2,
                session: None,
                error: Some("provider executable not found".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(failed), window, cx);
            let mut other = state("c");
            other.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 3,
                session: Some("c".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(other), window, cx);
        })
    });
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).all(|c| !matches!(
            c,
            Command::Request(ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::TouchProject { .. }
            ))
        )),
        "another window's launch never records this window's failed folder"
    );
}

#[gpui::test]
fn guided_launch_keeps_options_and_start_action_accessible(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1100.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            Arc::make_mut(&mut view.sessions.roster)[1].cwd = "/work/beta".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
            this.prompt
                .update(cx, |input, cx| input.set_value("Fix the tests", window, cx));
        });
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-details").is_none());
    let customize = visual.debug_bounds("launch-customize").unwrap();
    visual.simulate_click(customize.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-details").is_some());
    visual.update(|_, cx| workspace.update(cx, |this, _| this.permission = Permission::Plan));
    visual.run_until_parked();
    // The harness is the composer's menu, not a choice inside the options.
    pick_model(
        &mut visual,
        "model-menu-tab-codex",
        "model-menu-row-codex/default",
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.label
                .update(cx, |input, cx| input.set_value("Test repair", window, cx));
        });
    });
    visual.simulate_click(customize.center(), gpui::Modifiers::default());
    // The open conversation's folder is preselected; Change swaps it.
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.projects.cwd, "/work/alpha")
    });
    visual.run_until_parked();
    let change = visual.debug_bounds("launch-project-change").unwrap();
    visual.simulate_click(change.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let project = visual.debug_bounds("launch-project-row-1").unwrap();
    visual.simulate_click(project.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, cx| {
        assert!(!this.launch_details_open);
        assert_eq!(this.permission, Permission::Ask);
        assert_eq!(this.provider, "codex");
        assert_eq!(this.projects.cwd.as_str(), "/work/beta");
        assert_eq!(this.label.read(cx).value().as_str(), "Test repair");
        assert_eq!(this.prompt.read(cx).value().as_str(), "Fix the tests");
    });
    assert!(next_effect(&mut commands).is_none());
    visual.simulate_resize(size(px(720.), px(480.)));
    visual.run_until_parked();
    let start = visual.debug_bounds("launch-start").unwrap();
    assert!(start.bottom() <= px(480.) && start.right() <= px(720.));
    assert!(start.top() >= px(0.));
    visual.simulate_click(start.center(), gpui::Modifiers::default());
    let Command::Create(request) = commands.try_effect().unwrap() else {
        panic!("expected launch")
    };
    assert_eq!(request.provider, "codex");
    assert_eq!(request.cwd, "/work/beta");
    assert_eq!(request.label, "Test repair");
    assert_eq!(request.message, "Fix the tests");
    assert!(commands.try_effect().is_err());
}

/// Harness, model, thinking level and access are one pill in the composer
/// and one menu above it: no panel opens for them. A row on another harness
/// starts the draft over for that harness, and the footer lists only the
/// access modes it accepts.
#[gpui::test]
fn model_menu_picks_harness_model_and_access_in_place(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    let composer = visual.debug_bounds("launch-task").unwrap();
    let pill = visual.debug_bounds("launch-model-menu").unwrap();
    assert!(pill.left() > composer.left() && pill.right() < composer.right());
    assert!(pill.size.height <= px(control::HEIGHT_SM), "{pill:?}");
    // The options chip and Start share the row.
    for selector in ["launch-customize", "launch-start"] {
        let other = visual.debug_bounds(selector).unwrap();
        let drift = (other.center().y - pill.center().y).abs();
        assert!(drift <= px(4.), "{selector} {other:?} vs {pill:?}");
    }
    while commands.try_effect().is_ok() {}

    // Opening it asks for every harness's list in the background.
    click(&mut visual, "launch-model-menu");
    let prefetched: Vec<String> = std::iter::from_fn(|| commands.try_effect().ok())
        .filter_map(|c| match c {
            Command::PrefetchModels(keys) => Some(keys),
            _ => None,
        })
        .flatten()
        .map(|key| key.provider.as_str().to_owned())
        .collect();
    assert_eq!(prefetched, ["claude", "codex", "antigravity"]);
    // Claude's footer lists every mode.
    for mode in Permission::choices(&wks_native::kernel::Provider::Claude) {
        let selector: &'static str =
            Box::leak(format!("model-menu-access-{}", mode.label()).into_boxed_str());
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    click(&mut visual, "model-menu-access-Full access");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::FullAccess);
        assert!(!this.launch_details_open, "a menu pick opens no panel");
        assert!(this.model_menu.open.is_some(), "the menu stays open");
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Another harness's row starts the draft over for that harness.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.model_choice = "opus".into();
            this.effort = "max".into();
            this.context_window = Some(1_000_000);
            cx.notify();
        })
    });
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}
    click(&mut visual, "launch-model-menu");
    click(&mut visual, "model-menu-tab-codex");
    click(&mut visual, "model-menu-row-codex/default");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "codex");
        assert!(this.model_choice.is_empty());
        assert!(this.effort.is_empty());
        assert_eq!(this.context_window, None);
        assert_eq!(
            this.permission,
            this.settings
                .default_access(&wks_native::kernel::Provider::Codex)
        );
        assert!(!this.launch_details_open);
    });
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::LoadModels { key, .. } if key.provider == "codex"
        )),
        "picking Codex loads its catalog"
    );
    // A hub that lists no Codex access levels is offered the older two.
    assert!(
        visual
            .debug_bounds("model-menu-access-Full access")
            .is_some()
    );
    for newer in [
        "model-menu-access-Read only",
        "model-menu-access-Own folder only",
    ] {
        assert!(visual.debug_bounds(newer).is_none(), "{newer}");
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.launch.codex_access = codex_levels();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    // Codex's footer holds Codex's modes (it lists `Permission::choices`
    // for the draft's provider, now Codex's).
    for mode in Permission::choices(&wks_native::kernel::Provider::Codex) {
        let selector: &'static str =
            Box::leak(format!("model-menu-access-{}", mode.label()).into_boxed_str());
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(
        !Permission::choices(&wks_native::kernel::Provider::Codex)
            .contains(&Permission::AcceptEdits),
        "Codex has fewer modes than Claude"
    );
    click(&mut visual, "model-menu-access-Full access");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::FullAccess);
        assert!(this.model_menu.open.is_none());
    });

    // The same values reach the launch.
    click(&mut visual, "launch-start");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.provider, "codex");
    assert_eq!(request.permission, Permission::FullAccess);
    assert_eq!(request.cwd, "/work/api");
}

/// Escape and a click outside close the menu without a pick, and give the
/// typing back to the draft. Enter in its search picks the first match and
/// closes it.
#[gpui::test]
fn model_menu_closes_on_escape_or_outside_and_enter_picks_the_first_match(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            with_known(&mut view, "claude", &[("opus", "Opus 5.5")]);
            with_known(&mut view, "codex", &[("gpt-6.2", "GPT 6.2")]);
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    let draft_focused = |visual: &mut gpui::VisualTestContext| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .prompt
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    };
    let open = |visual: &mut gpui::VisualTestContext| {
        workspace.read_with(visual, |this, _| this.model_menu.open.is_some())
    };
    // Escape: nothing picked, the draft types again.
    click(&mut visual, "launch-model-menu");
    assert!(open(&mut visual));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!open(&mut visual));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "claude");
        assert!(this.new_session, "Escape closes the menu, not the page");
    });
    assert!(draft_focused(&mut visual));
    visual.simulate_input("Fix");
    assert_eq!(draft_value(&workspace, &mut visual), "Fix");
    // A click outside closes it; the row it covered is not picked.
    click(&mut visual, "launch-model-menu");
    click(&mut visual, "model-menu-tab-codex");
    let row = visual.debug_bounds("model-menu-row-codex/gpt-6.2").unwrap();
    let hero = visual.debug_bounds("launch-hero").unwrap();
    visual.simulate_click(hero.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(!open(&mut visual));
    visual.simulate_click(row.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert_eq!(this.provider, "claude"));
    // The search covers every harness; Enter takes the first match.
    click(&mut visual, "launch-model-menu");
    visual.simulate_input("gpt");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("model-menu-row-codex/gpt-6.2")
            .is_some()
    );
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!open(&mut visual));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "codex");
        assert_eq!(this.model_choice, "gpt-6.2");
    });
    assert!(draft_focused(&mut visual));
    assert_eq!(draft_value(&workspace, &mut visual), "Fix");
}

fn draft_value(workspace: &Entity<Workspace>, visual: &mut gpui::VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| this.prompt.read(cx).value().to_string())
}

/// Starred models: the star on a row adds it to Favorites (saved with the
/// settings), Favorites lists them in star order across harnesses with
/// their shortcut, and Ctrl/Cmd+N picks the Nth, switching harness when it
/// is on another.
#[gpui::test]
fn favorites_are_starred_listed_in_order_and_picked_by_number(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            with_known(
                &mut view,
                "claude",
                &[("opus", "Opus 5.5"), ("fable", "Fable 5.2")],
            );
            with_known(&mut view, "codex", &[("gpt-6.2", "GPT 6.2")]);
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    // No favorites yet: the menu opens on the draft's harness.
    click(&mut visual, "launch-model-menu");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.model_menu.tab,
            launch::model_menu::Tab::Harness("claude".into())
        )
    });
    click(&mut visual, "model-menu-tab-codex");
    click(&mut visual, "model-menu-star-codex/gpt-6.2");
    click(&mut visual, "model-menu-tab-claude");
    click(&mut visual, "model-menu-star-claude/fable");
    workspace.read_with(&visual, |this, _| {
        let starred: Vec<_> = this
            .settings
            .favorite_models
            .iter()
            .map(|f| (f.harness.as_str(), f.model.as_str()))
            .collect();
        assert_eq!(starred, [("codex", "gpt-6.2"), ("claude", "fable")]);
        // Starring picks nothing.
        assert_eq!(this.provider, "claude");
        assert!(this.model_choice.is_empty());
    });
    // The provider default has no star.
    assert!(
        visual
            .debug_bounds("model-menu-star-claude/default")
            .is_none()
    );
    click(&mut visual, "model-menu-tab-favorites");
    let first = visual.debug_bounds("model-menu-row-codex/gpt-6.2").unwrap();
    let second = visual.debug_bounds("model-menu-row-claude/fable").unwrap();
    assert!(first.bottom() <= second.top());
    // (State, not bounds: the test window keeps the bounds of rows drawn
    // on an earlier tab.)
    let listed: Vec<String> = workspace.read_with(&visual, |this, cx| {
        this.menu_rows(cx)
            .iter()
            .map(|r| format!("{}/{}", r.harness.slot, r.model))
            .collect()
    });
    assert_eq!(listed, ["codex/gpt-6.2", "claude/fable"]);
    // Ctrl/Cmd+1 picks the first, on Codex, and closes the menu.
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-1"
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.model_menu.open.is_none());
        assert_eq!(this.provider, "codex");
        assert_eq!(this.model_choice, "gpt-6.2");
    });
    // Reopened with favorites, it opens on them; unstarring removes one.
    click(&mut visual, "launch-model-menu");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_menu.tab, launch::model_menu::Tab::Favorites)
    });
    click(&mut visual, "model-menu-star-codex/gpt-6.2");
    workspace.read_with(&visual, |this, _| {
        assert!(!this.settings.is_favorite("codex", "gpt-6.2"));
        assert!(this.settings.is_favorite("claude", "fable"));
    });
}

/// "Custom ID…" in the menu's footer moves the typing to the exact-ID
/// field, in the agent's settings, and closes the menu.
#[gpui::test]
fn custom_id_in_the_menu_focuses_the_exact_id_field(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    click(&mut visual, "launch-model-menu");
    click(&mut visual, "model-menu-custom");
    let custom_focused = visual.update(|window, cx| {
        workspace
            .read(cx)
            .model
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(custom_focused, "Custom ID… focuses the exact-ID field");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "__custom");
        assert!(this.launch_details_open);
        assert!(this.model_menu.open.is_none());
    });
    assert!(visual.debug_bounds("launch-custom-model").is_some());
}

/// While a launch is on its way (starting, or submitted to the queue) the
/// pill does not open, and a menu already open closes with it: no pick can
/// change the draft that is being sent.
#[gpui::test]
fn the_model_menu_takes_no_picks_while_a_launch_is_on_its_way(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    let set_busy = |visual: &mut gpui::VisualTestContext, busy: &str, on: bool| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                match busy {
                    "starting" => this.spawn_pending = on,
                    _ => this.extras.queue_sent = on,
                }
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    for busy in ["starting", "queued"] {
        set_busy(&mut visual, busy, true);
        click(&mut visual, "launch-model-menu");
        workspace.read_with(&visual, |this, _| {
            assert!(this.model_menu.open.is_none(), "{busy}")
        });
        set_busy(&mut visual, busy, false);
    }
    // A menu open when the launch starts closes with it.
    click(&mut visual, "launch-model-menu");
    workspace.read_with(&visual, |this, _| assert!(this.model_menu.open.is_some()));
    set_busy(&mut visual, "starting", true);
    workspace.read_with(&visual, |this, _| {
        assert!(this.model_menu.open.is_none());
        assert_eq!(this.permission, Permission::Ask);
        assert_eq!(this.provider, "claude");
    });
}

/// The composer sits at the bottom of the window, so the menu opens above
/// its pill with a small gap, lined up with it and inside the window.
#[gpui::test]
fn the_model_menu_opens_above_its_pill(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    let pill = visual.debug_bounds("launch-model-menu").unwrap();
    click(&mut visual, "launch-model-menu");
    let menu = visual.debug_bounds("model-menu").unwrap();
    assert!(menu.top() >= px(0.), "the menu runs off the top: {menu:?}");
    let gap = pill.top() - menu.bottom();
    assert!(
        gap >= px(2.) && gap <= px(12.),
        "the menu should end just above the pill, gap {gap:?}"
    );
    // Within the pill's 2px focus-ring border.
    assert!(
        (menu.left() - pill.left()).abs() <= px(3.),
        "the menu lines up with its pill: {menu:?} over {pill:?}"
    );
    for part in [
        "model-menu-tab-favorites",
        "model-menu-tab-claude",
        "model-menu-search",
        "model-menu-access",
    ] {
        let b = visual.debug_bounds(part).unwrap();
        assert!(
            b.top() >= menu.top() && b.bottom() <= menu.bottom(),
            "{part} {b:?} outside {menu:?}"
        );
    }
}

/// The hub's outcome-unknown launch failure at the smallest supported
/// window: the recovery step is a whole, unclipped line above a visible
/// Start action, and every word of the hub's text can be scrolled to.
#[gpui::test]
fn uncertain_launch_error_keeps_recovery_and_full_text_reachable(cx: &mut TestAppContext) {
    const ERROR: &str = "launch admission may have executed for session 480e8332-3423-44e7-9c18-2b7e274ea3f9: daemon returned 503 Service Unavailable: execution engine unavailable: provider executable not found or not executable; execution outcome is unknown; inspect its outcome before retrying; cleanup: daemon returned 404 Not Found: no wrapper attached";
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(720.), px(480.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.projects.cwd = "/work/api".into();
            let mut failed = state("a");
            failed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: None,
                error: Some(ERROR.into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(failed), window, cx);
        });
    });
    visual.run_until_parked();
    let window = gpui::Bounds::new(gpui::point(px(0.), px(0.)), size(px(720.), px(480.)));
    let inside = |b: gpui::Bounds<gpui::Pixels>| {
        b.top() >= window.top()
            && b.bottom() <= window.bottom()
            && b.left() >= window.left()
            && b.right() <= window.right()
    };
    let card = visual.debug_bounds("launch-error").unwrap();
    let headline = visual.debug_bounds("launch-error-headline").unwrap();
    let guidance = visual.debug_bounds("launch-error-guidance").unwrap();
    let start = visual.debug_bounds("launch-start").unwrap();
    for (name, b) in [
        ("card", card),
        ("headline", headline),
        ("guidance", guidance),
        ("start", start),
    ] {
        assert!(inside(b), "{name} {b:?} leaves the window");
    }
    // The guidance may wrap; its own box holds every line, and the card
    // encloses it rather than clipping it.
    assert!(guidance.bottom() <= card.bottom() && card.bottom() <= start.top());
    // The hub's wording is longer than its region; scrolling reaches the end.
    let region = visual.debug_bounds("launch-error-details").unwrap();
    let text = visual.debug_bounds("launch-error-text").unwrap();
    assert!(inside(region), "{region:?}");
    // Every wrapped line of the whole string is laid out: the box is as
    // tall as GPUI's own unclamped wrap of it at that width.
    let (lines, line_height) = visual.update(|window, _| {
        let mut style = window.text_style();
        style.font_size = px(12.).into();
        let shaped = window
            .text_system()
            .shape_text(
                ERROR.into(),
                px(12.),
                &[style.to_run(ERROR.len())],
                Some(text.size.width),
                None,
            )
            .unwrap();
        let lines: usize = shaped.iter().map(|l| l.wrap_boundaries().len() + 1).sum();
        (lines, style.line_height_in_pixels(window.rem_size()))
    });
    assert!(
        lines > 3,
        "a long error wraps past any small clamp: {lines}"
    );
    assert!(
        text.size.height >= line_height * (lines as f32 - 0.5),
        "{text:?} shows fewer than {lines} lines of {line_height:?}"
    );
    assert!(
        text.size.height > region.size.height,
        "{text:?} in {region:?}"
    );
    assert!(
        text.bottom() > region.bottom(),
        "the end starts out of view"
    );
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: region.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-400.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let scrolled = visual.debug_bounds("launch-error-text").unwrap();
    assert!(
        scrolled.bottom() <= region.bottom() + px(1.) && scrolled.bottom() > region.top(),
        "end of {scrolled:?} reachable in {region:?}"
    );
    assert_eq!(visual.debug_bounds("launch-start").unwrap(), start);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.spawn_error, ERROR, "nothing is truncated in state");
        assert!(wks_native::launch::uncertain_outcome(&this.spawn_error));
    });
    // Still allowed after checking: one click is one launch.
    visual.simulate_click(start.center(), gpui::Modifiers::default());
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.cwd, "/work/api");
    assert!(commands.try_effect().is_err());
}

/// New Agent is a conversation that has not started: the title capsule on
/// top, where the agent will work in the middle, and the composer (task,
/// the agent chip, Start) docked at the bottom, in every theme and at the
/// smallest window.
#[gpui::test]
fn new_agent_is_laid_out_like_a_conversation(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    for (width, height) in [(720., 480.), (1000., 700.), (1400., 900.)] {
        visual.simulate_resize(size(px(width), px(height)));
        for appearance in Appearance::ALL {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.set_appearance(appearance, window, cx))
            });
            visual.run_until_parked();
            let at = format!("{} {width}x{height}", appearance.label());
            let title = visual.debug_bounds("launch-title").unwrap();
            let hero = visual.debug_bounds("launch-hero").unwrap();
            let composer = visual.debug_bounds("launch-task").unwrap();
            assert!(
                title.bottom() <= hero.top() && hero.bottom() <= composer.top(),
                "{at}: {title:?} / {hero:?} / {composer:?}"
            );
            // Docked: the composer rests near the window's bottom edge.
            assert!(
                composer.bottom() <= px(height) && composer.bottom() >= px(height - 48.),
                "{at}: {composer:?}"
            );
            let project = visual.debug_bounds("launch-project-change").unwrap();
            assert!(
                project.left() >= title.left() && project.right() <= title.right(),
                "{at}: the project sits in the title capsule"
            );
            let prompt = visual.debug_bounds("launch-prompt").unwrap();
            for selector in [
                "launch-prompt",
                "launch-model-menu",
                "launch-customize",
                "launch-start",
            ] {
                let inner = visual.debug_bounds(selector).unwrap();
                assert!(
                    inner.left() > composer.left()
                        && inner.right() < composer.right()
                        && inner.top() > composer.top()
                        && inner.bottom() < composer.bottom(),
                    "{at}: {selector} {inner:?} outside {composer:?}"
                );
                assert!(
                    selector == "launch-prompt" || inner.top() >= prompt.bottom(),
                    "{at}: {selector} overlaps the task"
                );
            }
            // Ready to start: no settings on the page, nothing to report.
            for absent in ["launch-details", "launch-effort-picker", "launch-status"] {
                assert!(visual.debug_bounds(absent).is_none(), "{at}: {absent}");
            }
        }
    }
    let start = visual.debug_bounds("launch-start").unwrap();
    visual.simulate_click(start.center(), gpui::Modifiers::default());
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.cwd, "/work/api");
    assert!(commands.try_effect().is_err());
}

/// The middle of the page answers one question at a time: which project
/// (when none is chosen, or on request), or the agent's other settings (from
/// the composer's options chip); otherwise it shows where the agent will work.
#[gpui::test]
fn the_page_shows_one_chooser_at_a_time(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            for session in Arc::make_mut(&mut view.sessions.roster).iter_mut() {
                session.cwd = Default::default();
            }
            this.update_view(Arc::new(view), window, cx);
            this.projects.cwd.clear();
            this.show_new_session(window, cx);
        });
    });
    visual.run_until_parked();
    let composer = visual.debug_bounds("launch-task").unwrap();
    // No project: the chooser is the page, and the hint line says why
    // Start will not do anything yet.
    let picker = visual.debug_bounds("launch-project-picker").unwrap();
    assert!(picker.bottom() <= composer.top());
    assert!(visual.debug_bounds("launch-hero").is_none());
    assert!(visual.debug_bounds("launch-status").unwrap().top() >= composer.bottom());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.select_project("/work/api", window, cx));
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-project-picker").is_none());
    assert!(visual.debug_bounds("launch-status").is_none());
    assert!(visual.debug_bounds("launch-hero").is_some());
    assert!(visual.debug_bounds("launch-project-status").is_some());
    // The agent chip swaps the page for the agent's settings and back.
    let chip = visual.debug_bounds("launch-customize").unwrap();
    visual.simulate_click(chip.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let details = visual.debug_bounds("launch-details").unwrap();
    assert!(details.bottom() <= composer.top());
    let effort = visual.debug_bounds("launch-effort-picker").unwrap();
    assert!(effort.top() >= details.top() && effort.bottom() <= details.bottom());
    // Harness and access stay the composer's menus, not the panel's.
    let menu = visual.debug_bounds("launch-model-menu").unwrap();
    assert!(menu.top() >= composer.top(), "{menu:?}");
    // Asking for the project closes the settings, and the chip closes the
    // chooser: never both. (State, not bounds: the test window keeps the
    // last bounds of an element that is no longer drawn.)
    let open = |visual: &mut gpui::VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            (this.launch_details_open, this.projects.picker_open)
        })
    };
    assert_eq!(open(&mut visual), (true, false));
    let project = visual.debug_bounds("launch-project-change").unwrap();
    visual.simulate_click(project.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(open(&mut visual), (false, true));
    assert!(visual.debug_bounds("launch-project-picker").is_some());
    let chip = visual.debug_bounds("launch-customize").unwrap();
    visual.simulate_click(chip.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(open(&mut visual), (true, false));
}

#[gpui::test]
fn new_session_form_creates_once_and_keeps_failed_input(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.simulate_keystrokes("ctrl-n");
    visual.simulate_input("/work/project");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.new_session);
            this.provider = wks_native::kernel::Provider::Codex;
            this.prompt
                .update(cx, |input, cx| input.set_value("Hello", window, cx));
        })
    });
    visual.simulate_keystrokes("ctrl-enter");
    visual.simulate_keystrokes("ctrl-enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.cwd, "/work/project");
    assert_eq!(request.provider, "codex");
    assert_eq!(request.message, "Hello");
    assert!(commands.try_effect().is_err());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut failed = state("a");
            failed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: None,
                error: Some("Launch failed".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(failed), window, cx);
            assert!(this.new_session);
            assert!(!this.spawn_pending);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Hello");
            assert_eq!(this.projects.cwd.as_str(), "/work/project");
            assert_eq!(this.spawn_error, "Launch failed");
            let mut success = state("b");
            success.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 2,
                session: Some("b".into()),
                error: None,
                unsent_message: Some("Hello".into()),
            });
            this.update_view(Arc::new(success), window, cx);
            assert!(!this.new_session);
            assert_eq!(this.composer.read(cx).value().as_ref(), "Hello");
        })
    });
}

/// The window that launched opens the new session's conversation as soon
/// as the controller shows it (under the id it proposed), not at the
/// receipt; nothing is sent to it until the receipt; a session confirmed
/// under that id is then read like one just switched to; and a refusal is
/// back on the form with what was typed.
#[gpui::test]
fn a_launch_opens_its_conversation_before_the_receipt_and_returns_to_the_form_if_refused(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let shown = |creating: bool| {
        let mut view = state("a");
        let roster = Arc::make_mut(&mut view.sessions.roster);
        roster.push(Session {
            id: "proposed".into(),
            label: "New".into(),
            mode: Some("unknown".into()),
            starting_flag: true,
            ..Default::default()
        });
        view.sessions.selected = Some("proposed".into());
        view.launch.creating = creating;
        view.launch.shown = creating.then(|| "proposed".into());
        view.launch.shown_number = 1;
        view
    };
    let submit = |visual: &mut gpui::VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(state("a")), window, cx);
            })
        });
        visual.simulate_keystrokes("ctrl-n");
        visual.simulate_input("/work/project");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.provider = wks_native::kernel::Provider::Codex;
                this.prompt
                    .update(cx, |input, cx| input.set_value("Hello", window, cx));
            })
        });
        visual.simulate_keystrokes("ctrl-enter");
    };
    submit(&mut visual);
    assert!(matches!(
        next_effect(&mut commands),
        Some(Command::Create(_))
    ));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.new_session && this.spawn_pending);
            this.update_view(Arc::new(shown(true)), window, cx);
            assert!(!this.new_session, "the conversation, not the form");
            assert_eq!(this.screen, Screen::Conversation);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Hello");
            // No agent yet: a message typed now is not sent.
            this.composer
                .update(cx, |input, cx| input.set_value("too early", window, cx));
            this.send(&SendMessage, window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "too early");
        })
    });
    while let Ok(command) = commands.try_recv() {
        assert!(
            !matches!(command, Command::Act { .. } | Command::Create(_)),
            "nothing is sent to a session that may not exist"
        );
    }
    // Confirmed under the same id: read as a session just switched to.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut confirmed = shown(false);
            confirmed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("proposed".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(confirmed), window, cx);
            assert!(!this.new_session && !this.spawn_pending);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "");
            // What was typed while it started is still there to send.
            assert_eq!(this.composer.read(cx).value().as_ref(), "too early");
            this.composer
                .update(cx, |input, cx| input.set_value("", window, cx));
        })
    });
    // (Read raw: the helpers skip checkpoint reads.)
    let all: Vec<Command> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    let asked = all.into_iter().any(|command| {
        matches!(
            command,
            Command::Request(wks_native::requests::ContextRequest::Sessions(
                wks_native::requests::SessionsRequest::Checkpoints { session }
            )) if session == "proposed"
        )
    });
    assert!(asked, "its checkpoints are read once it is real");

    // Again, refused: back on the form, the first message still there.
    submit(&mut visual);
    while next_effect(&mut commands).is_some() {}
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut second = shown(true);
            second.launch.shown_number = 2;
            this.update_view(Arc::new(second), window, cx);
            assert!(!this.new_session);
            let mut refused = state("a");
            refused.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 2,
                session: None,
                error: Some("Launch failed".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(refused), window, cx);
            assert!(this.new_session, "the form it was sent from");
            assert!(!this.spawn_pending);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Hello");
            assert_eq!(this.spawn_error, "Launch failed");
        })
    });
}

/// A launch the hub confirmed under an id of its own choosing: what was
/// typed in the conversation it opened early moves to the real session,
/// behind a first message the hub did not take, and nothing is left under
/// the id that was proposed.
#[gpui::test]
fn text_typed_while_a_launch_starts_moves_to_the_id_the_hub_chose(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.simulate_keystrokes("ctrl-n");
    visual.simulate_input("/work/project");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.provider = wks_native::kernel::Provider::Codex;
            this.prompt
                .update(cx, |input, cx| input.set_value("Hello", window, cx));
        })
    });
    visual.simulate_keystrokes("ctrl-enter");
    assert!(matches!(
        next_effect(&mut commands),
        Some(Command::Create(_))
    ));
    let placed = |id: &str, shown: bool| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster).push(Session {
            id: id.into(),
            label: "New".into(),
            mode: Some("unknown".into()),
            starting_flag: true,
            ..Default::default()
        });
        view.sessions.selected = Some(id.into());
        view.launch.creating = shown;
        view.launch.shown = shown.then(|| id.into());
        view.launch.shown_number = 1;
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(placed("proposed", true)), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("and then", window, cx));
            let mut confirmed = placed("real", false);
            confirmed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("real".into()),
                error: None,
                unsent_message: Some("Hello".into()),
            });
            this.update_view(Arc::new(confirmed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "Hello\nand then");
            assert!(
                !this.unsent().drafts.contains_key("proposed"),
                "no draft for a session that never was"
            );
        })
    });
}

/// A launch on its way holds back only its own conversation: a session
/// picked meanwhile takes messages as it always did.
#[gpui::test]
fn a_launch_on_its_way_holds_back_only_its_own_conversation(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.simulate_keystrokes("ctrl-n");
    visual.simulate_input("/work/project");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.provider = wks_native::kernel::Provider::Codex;
            this.prompt
                .update(cx, |input, cx| input.set_value("Hello", window, cx));
        })
    });
    visual.simulate_keystrokes("ctrl-enter");
    assert!(matches!(
        next_effect(&mut commands),
        Some(Command::Create(_))
    ));
    let launching = |selected: &str| {
        let mut view = state(selected);
        Arc::make_mut(&mut view.sessions.roster).push(Session {
            id: "proposed".into(),
            label: "New".into(),
            mode: Some("unknown".into()),
            starting_flag: true,
            ..Default::default()
        });
        view.launch.creating = true;
        view.launch.shown = Some("proposed".into());
        view.launch.shown_number = 1;
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(launching("proposed")), window, cx);
            assert_eq!(this.screen, Screen::Conversation);
            // The user picks another session while the launch is out.
            this.update_view(Arc::new(launching("b")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("to beta", window, cx));
            this.send(&SendMessage, window, cx);
        })
    });
    let sent = std::iter::from_fn(|| commands.try_recv().ok()).any(|command| {
        matches!(
            command,
            Command::Act { session, action: Action::Send(text) }
                if session == "b" && text == "to beta"
        )
    });
    assert!(sent, "the other session takes its message");
}

/// Submit a launch from the New Agent form and take its `Create`.
fn submit_launch(
    workspace: &Entity<Workspace>,
    visual: &mut gpui::VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.simulate_keystrokes("ctrl-n");
    visual.simulate_input("/work/project");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.provider = wks_native::kernel::Provider::Codex;
            this.prompt
                .update(cx, |input, cx| input.set_value("Hello", window, cx));
        })
    });
    visual.simulate_keystrokes("ctrl-enter");
    assert!(matches!(next_effect(commands), Some(Command::Create(_))));
}

/// The roster with a launched session's row: shown ahead of its receipt
/// (`shown`), or as the receipt left it.
fn launched(id: &str, cwd: &str, shown: bool) -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: id.into(),
        label: "New".into(),
        cwd: cwd.into(),
        mode: Some("unknown".into()),
        starting_flag: true,
        ..Default::default()
    });
    view.sessions.selected = Some(id.into());
    view.launch.creating = shown;
    view.launch.shown = shown.then(|| id.into());
    view.launch.shown_number = 1;
    view
}

/// A terminal asked for while a launch is only shown starts no shell: the
/// hub may not know that id, and the agent may run elsewhere (a worktree).
/// It opens on the receipt, under the session's real id and folder.
#[gpui::test]
fn a_terminal_asked_for_while_a_launch_starts_opens_on_its_receipt(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::Command as T;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(launched("proposed", "/work/project", true)),
                window,
                cx,
            );
            this.show_terminal(window, cx);
            assert!(this.terminal.open);
        })
    });
    let early: Vec<Command> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(
        !early
            .iter()
            .any(|c| matches!(c, Command::Terminal(T::Open { .. } | T::Restart { .. }))),
        "no shell for a session that may not exist"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut confirmed = launched("real", "/trees/project/fix", false);
            confirmed.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 1,
                session: Some("real".into()),
                error: None,
                unsent_message: None,
            });
            this.update_view(Arc::new(confirmed), window, cx);
        })
    });
    let opened = std::iter::from_fn(|| commands.try_recv().ok()).any(|c| {
        matches!(
            c,
            Command::Terminal(T::Open { agent, cwd, .. })
                if agent == "real" && cwd == "/trees/project/fix"
        )
    });
    assert!(
        opened,
        "it opens where the agent runs once the session is real"
    );

    // A refused launch has no session to open a terminal for.
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.hide_terminal(window, cx)));
    while commands.try_recv().is_ok() {}
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut second = launched("proposed", "/work/project", true);
            second.launch.shown_number = 2;
            this.update_view(Arc::new(second), window, cx);
            this.show_terminal(window, cx);
            let mut refused = state("a");
            refused.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
                number: 2,
                session: None,
                error: Some("Launch failed".into()),
                unsent_message: None,
            });
            this.update_view(Arc::new(refused), window, cx);
            assert!(this.terminal.deferred.is_none());
        })
    });
    let stray = std::iter::from_fn(|| commands.try_recv().ok())
        .any(|c| matches!(c, Command::Terminal(T::Open { agent, .. }) if agent == "proposed"));
    assert!(!stray);
}

/// A receipt for the launch, as the controller publishes it.
fn receipt(view: &mut View, number: u64, session: Option<&str>, error: Option<&str>) {
    view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number,
        session: session.map(Into::into),
        error: error.map(Into::into),
        unsent_message: None,
    });
}

/// The user types in a starting thread, asks for its terminal, then picks
/// another session before the hub answers with an id of its own: the text
/// and the terminal follow the launch to that id all the same.
#[gpui::test]
fn what_was_typed_and_a_terminal_follow_a_launch_the_user_left(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::Command as T;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(launched("proposed", "/work/project", true)),
                window,
                cx,
            );
            this.show_terminal(window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("and then", window, cx));
            let mut elsewhere = launched("proposed", "/work/project", true);
            elsewhere.sessions.selected = Some("a".into());
            this.update_view(Arc::new(elsewhere), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "");
        })
    });
    while commands.try_recv().is_ok() {}
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut confirmed = launched("real", "/trees/project/fix", false);
            receipt(&mut confirmed, 1, Some("real"), None);
            this.update_view(Arc::new(confirmed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "and then");
            assert!(
                !this.unsent().drafts.contains_key("proposed"),
                "{:?}",
                this.unsent().drafts
            );
        })
    });
    let opened = std::iter::from_fn(|| commands.try_recv().ok()).any(|c| {
        matches!(
            c,
            Command::Terminal(T::Open { agent, cwd, .. })
                if agent == "real" && cwd == "/trees/project/fix"
        )
    });
    assert!(opened, "the terminal asked for opens on the real session");
}

/// The id shown is refused as already in use and another proposed, then
/// the launch goes out with no id at all: what was typed follows each id
/// and lands on the session the hub names.
#[gpui::test]
fn what_was_typed_follows_a_launch_proposed_again_or_sent_with_no_id(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(launched("one", "/work/project", true)), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("typed", window, cx));
            this.update_view(Arc::new(launched("two", "/work/project", true)), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "typed");
            assert!(!this.unsent().drafts.contains_key("one"));
            // Sent again with no id: what was open before is open again.
            let mut out = state("a");
            out.launch.creating = true;
            this.update_view(Arc::new(out), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "");
            let mut confirmed = launched("real", "/work/project", false);
            receipt(&mut confirmed, 1, Some("real"), None);
            this.update_view(Arc::new(confirmed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "typed");
            assert!(
                !this.unsent().drafts.contains_key("two"),
                "{:?}",
                this.unsent().drafts
            );
        })
    });
}

/// One view can carry a launch's receipt and the next launch shown: what
/// was typed for the first lands on its session, not on the second.
#[gpui::test]
fn a_receipt_coalesced_with_the_next_launch_keeps_each_ones_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(launched("one", "/work/project", true)), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("first", window, cx));
            // Launch 1's receipt and launch 2, shown, in one view.
            let mut next = launched("two", "/work/project", true);
            next.launch.shown_number = 2;
            Arc::make_mut(&mut next.sessions.roster).push(Session {
                id: "real".into(),
                label: "New".into(),
                ..Default::default()
            });
            receipt(&mut next, 1, Some("real"), None);
            this.update_view(Arc::new(next.clone()), window, cx);
            assert_eq!(
                this.unsent().drafts.get("real").map(String::as_str),
                Some("first")
            );
            assert!(!this.unsent().drafts.contains_key("one"));
            assert_eq!(this.composer.read(cx).value().as_ref(), "", "two's own");
            this.composer
                .update(cx, |input, cx| input.set_value("second", window, cx));
            let mut confirmed = launched("real2", "/work/project", false);
            receipt(&mut confirmed, 2, Some("real2"), None);
            this.update_view(Arc::new(confirmed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "second");
            assert_eq!(
                this.unsent().drafts.get("real").map(String::as_str),
                Some("first")
            );
        })
    });
}

/// A terminal asked for on a launch whose receipt came with the next
/// launch already open waits for its session to be picked, and opens then.
#[gpui::test]
fn a_terminal_for_a_launch_overtaken_by_the_next_opens_when_picked(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::Command as T;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    let real = Session {
        id: "real".into(),
        label: "New".into(),
        cwd: "/trees/real".into(),
        ..Default::default()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(launched("one", "/work/project", true)), window, cx);
            this.show_terminal(window, cx);
            let mut next = launched("two", "/work/project", true);
            next.launch.shown_number = 2;
            Arc::make_mut(&mut next.sessions.roster).push(real.clone());
            receipt(&mut next, 1, Some("real"), None);
            this.update_view(Arc::new(next.clone()), window, cx);
            assert_eq!(this.terminal.deferred, Some("real".into()), "kept");
            next.sessions.selected = Some("real".into());
            this.update_view(Arc::new(next), window, cx);
        })
    });
    let opened = std::iter::from_fn(|| commands.try_recv().ok()).any(|c| {
        matches!(
            c,
            Command::Terminal(T::Open { agent, cwd, .. }) if agent == "real" && cwd == "/trees/real"
        )
    });
    assert!(opened, "it opens once its session is picked");
}

/// A launch whose receipt this window never saw (overwritten by another)
/// and whose session the hub named otherwise: once no launch is out, the
/// held launch is let go and what was typed goes back to the form.
#[gpui::test]
fn a_launch_settled_unseen_lets_go_of_what_it_held(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(launched("one", "/work/project", true)), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("typed", window, cx));
            // Nothing out, no receipt for it, its id not listed.
            this.update_view(Arc::new(state("a")), window, cx);
            assert!(this.launch_held.is_none());
            assert!(!this.unsent().drafts.contains_key("one"));
            assert!(
                this.prompt.read(cx).value().ends_with("typed"),
                "{}",
                this.prompt.read(cx).value()
            );
        })
    });
}

/// A refused launch goes back to its form: what was typed in the thread it
/// opened early comes back there too, after the first message.
#[gpui::test]
fn what_was_typed_in_a_refused_launch_returns_to_the_form(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(launched("proposed", "/work/project", true)),
                window,
                cx,
            );
            this.composer
                .update(cx, |input, cx| input.set_value("and then", window, cx));
            let mut refused = state("a");
            receipt(&mut refused, 1, None, Some("Launch failed"));
            this.update_view(Arc::new(refused), window, cx);
            assert!(this.new_session, "back on the form");
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Hello\nand then");
            assert!(!this.unsent().drafts.contains_key("proposed"));
        })
    });
}

/// A launch confirmed under the id it was shown with leaves the composer
/// as it was: the text and the caret in it.
#[gpui::test]
fn a_launch_confirmed_as_shown_leaves_the_caret_where_it_was(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new(launched("proposed", "/work/project", true)),
                window,
                cx,
            );
            this.composer.update(cx, |input, cx| {
                input.set_value("and then", window, cx);
                input.set_cursor_position(gpui_component::input::Position::new(0, 4), window, cx);
            });
            assert_eq!(this.composer.read(cx).cursor(), 4);
            let mut confirmed = launched("proposed", "/work/project", false);
            receipt(&mut confirmed, 1, Some("proposed"), None);
            this.update_view(Arc::new(confirmed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "and then");
            assert_eq!(this.composer.read(cx).cursor(), 4, "the caret stays");
        })
    });
}

/// A message that would resume a paused session while another launch is
/// on its way is not sent, and the user is told why; the draft stays.
#[gpui::test]
fn a_resume_while_another_launch_is_out_says_why_and_keeps_the_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut out = launched("proposed", "/work/project", true);
            Arc::make_mut(&mut out.sessions.roster).push(Session {
                id: "paused".into(),
                label: "Paused".into(),
                cwd: "/work/project".into(),
                mode: Some("stopped".into()),
                transport: wks_native::kernel::Transport::Stream,
                provider: wks_native::kernel::Provider::Codex,
                ..Default::default()
            });
            // The launch opened its thread; the user picks the paused one.
            this.update_view(Arc::new(out.clone()), window, cx);
            out.sessions.selected = Some("paused".into());
            this.update_view(Arc::new(out), window, cx);
            assert_eq!(this.screen, Screen::Conversation);
            // Opened from History to be resumed.
            this.extras.resume_open = Some("paused".into());
            let paused = this.selected_session().cloned().expect("paused");
            assert!(this.resumable(&paused), "a paused session takes a resume");
            this.composer
                .update(cx, |input, cx| input.set_value("wake up", window, cx));
        })
    });
    while commands.try_recv().is_ok() {}
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.send(&SendMessage, window, cx);
            assert_eq!(this.extras.notice, LAUNCH_BUSY);
            assert_eq!(this.composer.read(cx).value().as_ref(), "wake up");
        })
    });
    let sent = std::iter::from_fn(|| commands.try_recv().ok())
        .any(|c| matches!(c, Command::Create(_) | Command::Act { .. }));
    assert!(!sent, "nothing went out");

    // The launch on its way resumes this very session (another window's).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = (*this.view).clone();
            next.launch.shown = None;
            next.launch.resuming = Some("paused".into());
            this.update_view(Arc::new(next), window, cx);
            this.send(&SendMessage, window, cx);
            assert_eq!(this.extras.notice, RESUME_BUSY);
            assert_eq!(this.composer.read(cx).value().as_ref(), "wake up");
        })
    });
}

/// Going back to the New Agent form while a launch is on its way stays on
/// the form: the conversation the launch opened is not forced back.
#[gpui::test]
fn the_form_reopened_while_a_launch_is_out_stays_open(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    submit_launch(&workspace, &mut visual, &mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let shown = launched("proposed", "/work/project", true);
            this.update_view(Arc::new(shown.clone()), window, cx);
            assert!(!this.new_session, "opened once");
            this.show_new_session(window, cx);
            assert!(this.new_session);
            this.update_view(Arc::new(shown), window, cx);
            assert!(this.new_session, "and not pulled back");
        })
    });
}

/// The first message is typed in a composer: it grows with the draft, and
/// Settings → Keyboard → Send messages with Enter starts the agent with
/// Enter (Shift+Enter adds a line, Ctrl/Cmd+Enter still starts).
#[gpui::test]
fn first_message_grows_and_follows_send_with_enter(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let focus_prompt = |visual: &mut gpui::VisualTestContext, text: &str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.prompt.update(cx, |input, cx| {
                    input.set_value(text.to_owned(), window, cx);
                    input.focus(window, cx)
                })
            })
        });
        visual.run_until_parked();
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
        })
    });
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.run_until_parked();
    // Default: Enter is a new line, and the box grows to hold it.
    focus_prompt(&mut visual, "");
    let rest = visual.debug_bounds("launch-prompt").unwrap().size.height;
    visual.simulate_input("one");
    for line in ["two", "three", "four", "five"] {
        visual.simulate_keystrokes("enter");
        visual.simulate_input(line);
    }
    visual.run_until_parked();
    assert!(next_effect(&mut commands).is_none(), "Enter is a new line");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.prompt.read(cx).value().as_ref(),
            "one\ntwo\nthree\nfour\nfive"
        )
    });
    let grown = visual.debug_bounds("launch-prompt").unwrap();
    let composer = visual.debug_bounds("launch-task").unwrap();
    let start = visual.debug_bounds("launch-start").unwrap();
    assert!(grown.size.height > rest, "{rest:?} -> {grown:?}");
    assert!(
        start.top() >= grown.bottom() && start.bottom() < composer.bottom(),
        "the grown draft keeps Start inside the composer"
    );
    // Send with Enter: Shift+Enter adds the line, Enter starts the agent.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.enter_sends = true;
            cx.notify();
        })
    });
    focus_prompt(&mut visual, "");
    visual.simulate_input("Fix");
    visual.simulate_keystrokes("shift-enter");
    visual.simulate_input("the tests");
    visual.simulate_keystrokes("enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("Enter starts the agent")
    };
    assert_eq!(request.message, "Fix\nthe tests");
    assert!(commands.try_effect().is_err());
    // Ctrl/Cmd+Enter (send now in a chat) starts it in either mode.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    focus_prompt(&mut visual, "Again");
    visual.simulate_keystrokes("ctrl-enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("Ctrl+Enter starts the agent")
    };
    assert_eq!(request.message, "Again");
}

#[gpui::test]
fn default_access_applies_on_new_launch_and_provider_switch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings.default_claude_access = Permission::FullAccess;
            this.settings.default_codex_access = Permission::Ask;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            assert_eq!(this.permission, Permission::FullAccess);
            this.choose_provider(wks_native::kernel::Provider::Codex, window, cx);
            assert_eq!(this.permission, Permission::Ask);
            this.permission = Permission::FullAccess;
            this.new_session = false;
            this.settings.default_provider = Provider::Codex;
            this.show_new_session(window, cx);
            assert_eq!(
                this.permission,
                Permission::Ask,
                "a new launch reapplies the saved default even for the same provider"
            );
            this.choose_provider(wks_native::kernel::Provider::Claude, window, cx);
            assert_eq!(this.permission, Permission::FullAccess);
            this.select_project("/work/project", window, cx);
            this.create(window, cx);
        });
    });
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected create")
    };
    assert_eq!(request.permission, Permission::FullAccess);
    assert_eq!(
        request.params().unwrap()["permissionMode"],
        "bypassPermissions"
    );
}

fn codex_levels() -> Vec<String> {
    ["read-only", "workspace", "ask", "yolo"]
        .map(String::from)
        .into()
}

/// A sandboxed default reaches the launch where the hub knows it. An older
/// hub would drop it, so the form says the session asks.
#[gpui::test]
fn a_sandboxed_codex_default_starts_only_where_the_hub_lists_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings.default_provider = Provider::Codex;
            this.settings
                .set_default_access(&Provider::Codex, Permission::Workspace);
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            assert_eq!(
                this.launch_access(),
                Permission::Workspace,
                "the hub has not said yet"
            );
            let mut older = state("a");
            older.launch.installed.insert("codex".into(), true);
            this.update_view(Arc::new(older.clone()), window, cx);
            assert_eq!(this.launch_access(), Permission::Ask);
            assert_eq!(
                this.access_choices(),
                [Permission::Ask, Permission::FullAccess]
            );
            this.select_project("/work/api", window, cx);
            let (_, _, said) = this.launch_status(false, false).unwrap();
            assert!(said.contains("too old for Own folder only"), "{said}");
            older.launch.codex_access = codex_levels();
            this.update_view(Arc::new(older), window, cx);
            assert_eq!(this.launch_access(), Permission::Workspace);
            assert_eq!(this.access_choices().len(), 4);
            assert!(this.launch_status(false, false).is_none());
            this.choose_provider(Provider::Claude, window, cx);
            assert_eq!(this.launch_access(), Permission::Ask);
        });
    });
}

/// The form that resumes a sandboxed Codex session keeps its level and
/// offers nothing wider.
#[gpui::test]
fn resuming_a_sandboxed_codex_session_never_widens_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            view.launch.codex_access = codex_levels();
            this.update_view(Arc::new(view), window, cx);
            let mut old = Session {
                id: "old".into(),
                provider: "codex".into(),
                cwd: "/project".into(),
                permission_mode: "workspace".into(),
                ..Default::default()
            };
            this.resume_session(&old, window, cx);
            assert_eq!(this.launch_access(), Permission::Workspace);
            assert_eq!(
                this.access_choices(),
                [Permission::ReadOnly, Permission::Workspace]
            );
            this.permission = Permission::FullAccess;
            assert_eq!(this.launch_access(), Permission::Workspace);
            // One that asked is resumed as before.
            old.permission_mode = "yolo".into();
            this.resume_session(&old, window, cx);
            assert_eq!(this.launch_access(), Permission::Ask);
            assert_eq!(this.access_choices().len(), 4);
        });
    });
}

/// With a custom ID chosen, the menu still lists the harness's catalog, and
/// a catalog row replaces the custom ID.
#[gpui::test]
fn model_menu_shows_catalog_when_custom_is_selected(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut loaded = state("a");
            loaded.launch.catalog = wks_native::launch::Catalog {
                key: CatalogKey {
                    provider: "claude".into(),
                    cwd: String::new(),
                    agent: String::new(),
                },
                models: ["opus", "sonnet", "haiku"]
                    .into_iter()
                    .map(|id| ModelChoice {
                        id: id.into(),
                        label: id.into(),
                        windows: vec![],
                        is_default: false,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            this.update_view(Arc::new(loaded), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
            this.model_choice = "__custom".into();
            this.model
                .update(cx, |input, cx| input.set_value("my-model", window, cx));
        });
    });
    visual.run_until_parked();
    click(&mut visual, "launch-model-menu");
    for selector in [
        "model-menu-row-claude/opus",
        "model-menu-row-claude/sonnet",
        "model-menu-row-claude/haiku",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    click(&mut visual, "model-menu-row-claude/sonnet");
    workspace.read_with(&visual, |this, _| assert_eq!(this.model_choice, "sonnet"));
}

#[gpui::test]
fn fresh_agent_does_not_inherit_custom_model_from_session_controls(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Model, window, cx);
            assert_eq!(this.model_choice, "__custom");
            this.show_new_session(window, cx);
            assert!(this.model_choice.is_empty(), "new agent should start with Provider default, rather than the inspected session's Custom entry");
            assert_eq!(this.model_picker.read(cx).selected_value().map(String::as_str), Some(""));
        });
    });
}

#[gpui::test]
fn opening_new_agent_uses_an_already_loaded_catalog(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut loaded = state("a");
            loaded.launch.catalog = wks_native::launch::Catalog {
                key: CatalogKey {
                    provider: "claude".into(),
                    cwd: String::new(),
                    agent: String::new(),
                },
                models: vec![ModelChoice {
                    id: "opus".into(),
                    label: "Opus".into(),
                    windows: vec![200000],
                    is_default: false,
                    ..Default::default()
                }],
                ..Default::default()
            };
            this.update_view(Arc::new(loaded), window, cx);
            this.show_new_session(window, cx);
            assert_eq!(
                this.catalog_models.len(),
                1,
                "a cached catalog must populate without waiting for another update"
            );
        });
    });
}

#[gpui::test]
fn open_model_menu_renders_arriving_catalog(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    click(&mut visual, "launch-model-menu");
    assert!(
        visual
            .debug_bounds("model-menu-row-claude/default")
            .is_some()
    );
    assert!(visual.debug_bounds("model-menu-row-claude/opus").is_none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut loaded = state("a");
            loaded.launch.catalog = wks_native::launch::Catalog {
                key: CatalogKey {
                    provider: "claude".into(),
                    cwd: String::new(),
                    agent: String::new(),
                },
                models: vec![ModelChoice {
                    id: "opus".into(),
                    label: "Opus".into(),
                    windows: vec![200000],
                    is_default: false,
                    ..Default::default()
                }],
                ..Default::default()
            };
            this.update_view(Arc::new(loaded), window, cx);
        });
    });
    visual.run_until_parked();
    let option = visual
        .debug_bounds("model-menu-row-claude/opus")
        .expect("catalog arrival should redraw the open menu");
    assert!(option.size.width > px(0.) && option.size.height > px(0.));
    assert!(
        option.top() >= px(0.) && option.bottom() <= px(700.),
        "model row outside viewport: {option:?}"
    );
    visual.simulate_click(option.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "opus");
        assert_eq!(this.context_window, Some(200000));
    });
}

/// The connect-time seed renames a catalog the menu already shows ("Opus" →
/// "Opus 5.5"): the open menu's rows take the new name, so it is what the
/// search matches.
#[gpui::test]
fn open_model_menu_takes_a_renamed_alias(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let with_label = |label: &str| {
        let mut loaded = state("a");
        loaded.launch.catalog = wks_native::launch::Catalog {
            key: CatalogKey {
                provider: "claude".into(),
                cwd: String::new(),
                agent: String::new(),
            },
            models: vec![ModelChoice {
                id: "opus".into(),
                label: label.into(),
                windows: vec![200000],
                ..Default::default()
            }],
            ..Default::default()
        };
        Arc::new(loaded)
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(with_label("Opus"), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    click(&mut visual, "launch-model-menu");
    assert!(visual.debug_bounds("model-menu-row-claude/opus").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(with_label("Opus 7.25"), window, cx)
        })
    });
    visual.run_until_parked();
    visual.simulate_input("7.25");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.model_menu.open.is_some(), "the menu stayed open");
        let rows = this.menu_rows(cx);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].label, "Opus 7.25");
    });
    assert!(visual.debug_bounds("model-menu-row-claude/opus").is_some());
}

#[gpui::test]
fn model_menu_selection_and_provider_reset(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
            let mut loaded = state("a");
            loaded.launch.catalog = wks_native::launch::Catalog {
                key: CatalogKey {
                    provider: "claude".into(),
                    cwd: String::new(),
                    agent: String::new(),
                },
                models: vec![ModelChoice {
                    id: "opus".into(),
                    label: "Opus".into(),
                    windows: vec![200000, 1000000],
                    is_default: false,
                    ..Default::default()
                }],
                ..Default::default()
            };
            this.update_view(Arc::new(loaded), window, cx);
        });
    });
    visual.run_until_parked();
    // Picked from the menu's search: the model's first window comes with it,
    // and its other windows are offered beside the thinking levels.
    click(&mut visual, "launch-model-menu");
    visual.simulate_input("opus");
    visual.run_until_parked();
    let row = visual.debug_bounds("model-menu-row-claude/opus").unwrap();
    visual.simulate_click(row.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "opus");
        assert_eq!(this.context_window, Some(200000));
    });
    click(&mut visual, "model-menu-window-1000000");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.context_window, Some(1000000))
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.permission = Permission::Plan;
            this.create(window, cx);
            this.spawn_pending = false;
            this.choose_provider(wks_native::kernel::Provider::Codex, window, cx);
            assert!(this.model_choice.is_empty());
            assert_eq!(this.context_window, None);
            assert_eq!(this.permission, Permission::Ask);
            assert!(this.catalog_models.is_empty());
            this.model_choice = "__custom".into();
            this.create(window, cx);
            assert!(this.spawn_error.contains("Enter a custom model"));
        });
    });
    let requests: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok())
        .filter_map(|command| match command {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 1);
    let params = requests[0].params().unwrap();
    assert_eq!(params["model"], "opus");
    assert_eq!(params["contextWindow"], 1000000);
    assert_eq!(params["permissionMode"], "plan");
    assert_eq!(params["skipPermissions"], false);
}

#[gpui::test]
fn effort_follows_what_the_composers_model_accepts(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let catalog = |view: &mut View| {
        view.launch.catalog = wks_native::launch::Catalog {
            key: CatalogKey {
                provider: "codex".into(),
                cwd: "/work/project".into(),
                agent: String::new(),
            },
            models: wks_native::launch::parse_models(
                &wks_native::kernel::Provider::Codex,
                serde_json::json!([
                    {"id":"sol","label":"Sol","default":true,
                     "effortLevels":["low","medium","high","xhigh"],"defaultEffort":"medium"},
                    {"id":"mini","label":"Mini","effortLevels":["minimal","low"],"defaultEffort":"low"}
                ]),
            )
            .unwrap(),
            ..Default::default()
        };
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings.default_provider = Provider::Codex;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
            let mut loaded = state("a");
            catalog(&mut loaded);
            this.update_view(Arc::new(loaded), window, cx);
        })
    });
    visual.run_until_parked();
    // The thinking levels sit beside the models, listing exactly what the
    // chosen model accepts.
    click(&mut visual, "launch-model-menu");
    click(&mut visual, "model-menu-row-codex/sol");
    assert!(visual.debug_bounds("model-menu-effort-xhigh").is_some());
    assert!(
        visual.debug_bounds("model-menu-effort-max").is_none(),
        "Codex Sol has no max"
    );
    click(&mut visual, "model-menu-effort-xhigh");
    workspace.read_with(&visual, |this, _| assert_eq!(this.effort, "xhigh"));
    // A model that does not accept the level returns effort to Default.
    click(&mut visual, "model-menu-row-codex/mini");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "mini");
        assert!(
            this.effort.is_empty(),
            "stale xhigh must not be sent to Mini"
        );
        assert_eq!(this.effort_options().0, ["minimal", "low"]);
    });
    click(&mut visual, "model-menu-effort-minimal");
    workspace.read_with(&visual, |this, _| assert_eq!(this.effort, "minimal"));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected launch")
    };
    let params = request.params().unwrap();
    assert_eq!(
        (params["model"].as_str(), params["effort"].as_str()),
        (Some("mini"), Some("minimal"))
    );
    // Claude has its own ladder; nothing chosen for Codex carries over.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            this.choose_provider(wks_native::kernel::Provider::Claude, window, cx);
            assert!(this.effort.is_empty());
            assert_eq!(
                this.effort_options().0,
                wks_native::launch::CLAUDE_EFFORTS.map(String::from)
            );
            this.create(window, cx);
        })
    });
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected launch")
    };
    assert!(
        request.params().unwrap().get("effort").is_none(),
        "Default sends no effort"
    );
    // The pill names the level once one is chosen.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            this.show_new_session(window, cx);
            this.effort = "high".into();
            cx.notify();
        })
    });
    visual.run_until_parked();
    visual.simulate_resize(size(px(720.), px(480.)));
    visual.run_until_parked();
    let pill = visual.debug_bounds("launch-model-menu").unwrap();
    assert!(pill.right() <= px(720.));
    click(&mut visual, "launch-model-menu");
    let menu = visual.debug_bounds("model-menu").unwrap();
    assert!(menu.right() <= px(720.) && menu.top() >= px(0.), "{menu:?}");
}

/// A hub registry reply, as the controller would publish it.
fn with_registry(view: &mut View, number: u64, mut registry: serde_json::Value) {
    registry["revision"] = serde_json::json!(number);
    view.put_request(wks_native::requests::RequestState {
        number,
        request: wks_native::requests::WorkspaceRequest::Projects.into(),
        loading: false,
        value: Arc::new(registry),
        error: None,
    });
}

#[gpui::test]
fn project_chooser_is_keyboard_first_and_never_launches_without_a_folder(cx: &mut TestAppContext) {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::WorkspaceRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            with_registry(
                &mut view,
                1,
                serde_json::json!({"projects":{
                    "/work/api":{"label":"API Server","lastOpened":20},
                    "/work/web":{"favourite":true},
                    "/work/old":{"lastOpened":10}
                },"favourites":[],"recent":[],"configured":[]}),
            );
            this.update_view(Arc::new(view), window, cx);
        })
    });
    // No folder yet: the form opens on the chooser with the search focused.
    visual.simulate_keystrokes("ctrl-n");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert!(this.projects.picker_open && this.projects.cwd.is_empty());
        let rows: Vec<_> = this
            .pick_rows(cx)
            .iter()
            .map(|r| match r {
                projects::PickRow::Project(p) => p.path.clone(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            rows,
            ["/work/web", "/work/api", "/work/old"],
            "pinned, then recent"
        );
    });
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::Projects))
        )),
        "opening the form reads the hub's registry"
    );
    // Launching without a folder explains itself and does not create.
    visual.simulate_keystrokes("ctrl-enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.spawn_error, "Choose a project folder first.");
        assert!(this.projects.picker_open);
    });
    assert!(next_effect(&mut commands).is_none());
    // Search by label, move, choose with Enter.
    visual.simulate_input("server");
    visual.simulate_keystrokes("enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.projects.cwd, "/work/api");
        assert!(!this.projects.picker_open);
        assert!(this.spawn_error.is_empty());
    });
    let inspected = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::InspectProject { path })) => {
            Some(path)
        }
        _ => None,
    });
    assert_eq!(
        inspected.as_deref(),
        Some("/work/api"),
        "the hub checks the chosen folder"
    );
    // Change, arrow down, Esc keeps the original choice.
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.open_project_picker(window, cx)));
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("escape");
    workspace.read_with(&visual, |this, _| {
        assert!(!this.projects.picker_open);
        assert_eq!(this.projects.cwd, "/work/api");
    });
    // A pasted path that is not a project: offered first, kept visible
    // as the current folder when the list reopens, and launched into.
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.open_project_picker(window, cx)));
    visual.simulate_input("/srv/fresh/");
    workspace.read_with(&visual, |this, cx| {
        assert!(matches!(&this.pick_rows(cx)[0], projects::PickRow::Typed(p) if p == "/srv/fresh"));
    });
    visual.simulate_keystrokes("ctrl-enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("ctrl-enter launches into the pasted folder")
    };
    assert_eq!(request.cwd, "/srv/fresh");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            this.open_project_picker(window, cx);
            assert!(
                matches!(&this.pick_rows(cx)[0], projects::PickRow::Current(p) if p == "/srv/fresh")
            );
        })
    });
}

/// `+` beside an agent in a worktree starts in its repository, never in that
/// agent's checkout; with the repository unknown, the user chooses.
#[gpui::test]
fn a_new_session_never_defaults_to_another_agents_worktree(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let open = |visual: &mut VisualTestContext, tree: &str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.show_screen(Screen::Conversation, window, cx);
                this.projects.cwd = tree.into();
                let mut view = state("a");
                with_registry(
                    &mut view,
                    1,
                    serde_json::json!({"projects":{"/work/api":{"lastOpened":20}},
                        "favourites":[],"recent":[],"configured":[]}),
                );
                Arc::make_mut(&mut view.sessions.roster)[0].cwd = tree.into();
                this.update_view(Arc::new(view), window, cx);
                this.show_new_session(window, cx);
                (this.projects.cwd.clone(), this.projects.picker_open)
            })
        })
    };
    assert_eq!(
        open(&mut visual, "/home/u/.workspacer/worktrees/api/agent"),
        ("/work/api".into(), false)
    );
    assert_eq!(
        open(&mut visual, "/home/u/.workspacer/worktrees/other/agent"),
        (String::new(), true)
    );
}

#[gpui::test]
fn fresh_forms_drop_resumed_context_and_stale_folder_checks(cx: &mut TestAppContext) {
    use wks_native::requests::WorkspaceRequest;

    use wks_native::requests::RequestState;
    use wks_native::workspace::projects::Inspection;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            Arc::make_mut(&mut view.sessions.roster)[1].cwd = "/work/beta".into();
            this.update_view(Arc::new(view), window, cx);
            let old = Session {
                id: "past".into(),
                label: "Old work".into(),
                provider: "claude".into(),
                cwd: "/work/beta".into(),
                mode: Some("stopped".into()),
                ..Default::default()
            };
            this.resume_session(&old, window, cx);
            assert_eq!(this.projects.cwd, "/work/beta");
            assert_eq!(this.label.read(cx).value().as_ref(), "Old work");
            this.prompt
                .update(cx, |i, cx| i.set_value("continue please", window, cx));
            this.effort = "high".into();
            this.show_screen(Screen::Conversation, window, cx);
            // A fresh New Agent is not the resumed conversation.
            this.show_new_session(window, cx);
            assert!(this.extras.resume.is_none());
            assert!(this.label.read(cx).value().is_empty());
            assert!(this.prompt.read(cx).value().is_empty());
            assert!(this.effort.is_empty());
            assert_eq!(
                this.projects.cwd, "/work/alpha",
                "starts where the user is looking"
            );
            // A plain draft survives leaving and reopening the form.
            this.prompt
                .update(cx, |i, cx| i.set_value("my draft", window, cx));
            this.show_screen(Screen::Conversation, window, cx);
            this.show_new_session(window, cx);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "my draft");
            // A check for a folder that is no longer chosen is not shown.
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                number: 50,
                request: WorkspaceRequest::InspectProject {
                    path: "/work/beta".into(),
                }
                .into(),
                loading: false,
                value: Arc::new(serde_json::json!({"exists":false,"error":"gone"})),
                error: None,
            });
            this.update_view(Arc::new(view), window, cx);
            assert!(this.inspection().is_none());
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                number: 51,
                request: WorkspaceRequest::InspectProject {
                    path: "/work/alpha".into(),
                }
                .into(),
                loading: false,
                value: Arc::new(serde_json::json!({"exists":false,"error":"gone"})),
                error: None,
            });
            this.update_view(Arc::new(view), window, cx);
            assert_eq!(
                this.inspection(),
                Some(Ok(Inspection::Missing("gone".into())))
            );
            // Re-checking the same folder keeps the last answer up rather
            // than blanking it to "Checking folder…" on every open.
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                number: 52,
                request: WorkspaceRequest::InspectProject {
                    path: "/work/alpha".into(),
                }
                .into(),
                loading: true,
                value: Arc::new(serde_json::json!({"exists":false,"error":"gone"})),
                error: None,
            });
            this.update_view(Arc::new(view), window, cx);
            assert!(!this.inspecting());
            assert_eq!(
                this.inspection(),
                Some(Ok(Inspection::Missing("gone".into())))
            );
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-project-status").is_some());
}

#[gpui::test]
fn setup_round_trip_preserves_resume_and_model_picker_tracks_actual_choice(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            let old = Session {
                id: "past".into(),
                provider: "codex".into(),
                cwd: "/project".into(),
                mode: Some("stopped".into()),
                ..Default::default()
            };
            this.resume_session(&old, window, cx);
            this.open_feature(Screen::Setup, window, cx);
            this.back_from_feature(window, cx);
            assert!(this.new_session);
            assert_eq!(this.extras.resume.as_deref(), Some("past"));
            this.create(window, cx);
            this.spawn_pending = false;
            this.new_session = false;
            this.open_feature(Screen::Model, window, cx);
            assert_eq!(
                this.model_picker
                    .read(cx)
                    .selected_value()
                    .map(String::as_str),
                Some("__custom")
            );
        })
    });
    let mut resumed = false;
    while let Ok(command) = commands.try_effect() {
        if let Command::Create(request) = command {
            assert_eq!(request.resume_session_id.as_deref(), Some("past"));
            resumed = true;
        }
    }
    assert!(resumed);
}

#[gpui::test]
fn unsupported_provider_is_never_silently_resumed_as_claude(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let old = Session {
                id: "other".into(),
                provider: "gemini".into(),
                mode: Some("stopped".into()),
                ..Default::default()
            };
            this.resume_session(&old, window, cx);
            assert!(!this.new_session);
            assert!(this.extras.notice.contains("cannot be resumed"));
        })
    });
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn model_and_resume_keep_the_requested_context_pair(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| workspace.update(cx, |this, cx| {
        this.demo = false;
        let mut next = state("a");
        let session = &mut Arc::make_mut(&mut next.sessions.roster)[0];
        session.merge(&serde_json::json!({"provider":"claude","requestedSelection":{"model":"opus","contextWindow":1000000}}));
        let session = session.clone();
        this.update_view(Arc::new(next), window, cx);
        this.open_feature(Screen::Model, window, cx);
        assert_eq!(this.context_window, Some(1000000));
        assert_eq!(this.model.read(cx).value().as_ref(), "opus");
        this.resume_session(&session, window, cx);
        assert_eq!(this.context_window, Some(1000000));
        assert_eq!(this.model.read(cx).value().as_ref(), "opus");
        this.resume_session(&Session { provider:"claude".into(), id:"old".into(), cwd:"/project".into(), ..Default::default() }, window, cx);
        assert!(this.model_choice.is_empty());
        assert_eq!(this.context_window, None);
    }));
}

#[gpui::test]
fn context_window_choices_are_one_even_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut next = state("a");
            let sessions = Arc::make_mut(&mut next.sessions.roster);
            sessions[0].provider = "codex".into();
            sessions[0].model = "gpt-6.1-sol".into();
            sessions[0].context_window = Some(1_000_000);
            this.update_view(Arc::new(next), window, cx);
            this.open_feature(Screen::Model, window, cx);
            assert_eq!(this.model_choice, "__custom");
        })
    });
    visual.run_until_parked();
    let default = visual.debug_bounds("context-window-0").unwrap();
    let million = visual.debug_bounds("context-window-1").unwrap();
    assert_eq!(default.size.height, million.size.height);
    assert_eq!(default.top(), million.top());
    assert!(default.size.height <= px(32.), "{:?}", default.size);
    visual.simulate_click(default.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, _| assert_eq!(this.context_window, None));
    visual.simulate_click(million.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.context_window, Some(1_000_000))
    });
}

#[gpui::test]
fn model_page_switches_a_running_sessions_access_live(cx: &mut TestAppContext) {
    use wks_native::controller::Action;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].provider = "claude".into();
            Arc::make_mut(&mut view.sessions.roster)[0].permission_mode = "default".into();
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Model, window, cx);
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    // The current mode is shown chosen and is not sent again.
    click(&mut visual, "live-access-Ask to approve");
    assert!(effects(&mut commands).is_empty());
    click(&mut visual, "live-access-Plan mode");
    match effects(&mut commands).as_slice() {
        [
            Command::Act {
                session,
                action: Action::SetPermission { mode, label },
            },
        ] => {
            assert_eq!(session, "a");
            assert_eq!(mode, "plan");
            assert_eq!(label, "Plan mode");
        }
        other => panic!("expected one access switch, got {} commands", other.len()),
    }
    click(&mut visual, "live-access-Auto");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::SetPermission { mode, label }, .. }]
        if mode == "auto" && label == "Auto"));
    // Codex offers its own two modes, on its own wire ids.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            Arc::make_mut(&mut view.sessions.roster)[0].provider = "codex".into();
            Arc::make_mut(&mut view.sessions.roster)[0].permission_mode = "ask".into();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "live-access-Full access");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::SetPermission { mode, .. }, .. }] if mode == "yolo"));
    // All four, whatever the hub lists: the engine refuses what it lacks.
    click(&mut visual, "live-access-Own folder only");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::SetPermission { mode, label }, .. }]
        if mode == "workspace" && label == "Own folder only"));
    // A level from a newer release shows as Read only.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            Arc::make_mut(&mut view.sessions.roster)[0].permission_mode = "network".into();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "live-access-Read only");
    assert!(effects(&mut commands).is_empty(), "already chosen");
    // Antigravity offers all five modes, including Auto.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            Arc::make_mut(&mut view.sessions.roster)[0].provider = "antigravity".into();
            Arc::make_mut(&mut view.sessions.roster)[0].permission_mode = "default".into();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "live-access-Auto");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::SetPermission { mode, label }, .. }]
        if mode == "auto" && label == "Auto"));
}

#[gpui::test]
fn antigravity_launch_selects_provider_model_effort_and_auto_mode(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
            this.launch_details_open = true;
            cx.notify();
        });
    });
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}

    pick_model(
        &mut visual,
        "model-menu-tab-antigravity",
        "model-menu-row-antigravity/default",
    );
    visual.run_until_parked();
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::LoadModels { key, .. } if key.provider == "antigravity"
        )),
        "choosing Antigravity should request its model catalog"
    );

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.launch.catalog = wks_native::launch::Catalog {
                key: wks_native::launch::CatalogKey {
                    provider: "antigravity".into(),
                    cwd: "/work/api".into(),
                    agent: String::new(),
                },
                loading: false,
                models: wks_native::launch::parse_models(
                    &wks_native::kernel::Provider::Antigravity,
                    serde_json::json!([
                        {
                            "id": "gemini-4-neon",
                            "label": "Gemini 4 Neon",
                            "default": true,
                            "effortLevels": ["low", "medium", "high", "xhigh"],
                            "defaultEffort": "high"
                        },
                        {
                            "id": "gemini-3.8-flash",
                            "label": "Gemini 3.8 Flash",
                            "effortLevels": ["low", "medium", "high"]
                        }
                    ]),
                )
                .unwrap(),
                error: None,
            };
            this.update_view(Arc::new(view), window, cx);
            this.model_choice = "gemini-3.8-flash".into();
            this.effort = "medium".into();
            cx.notify();
        });
    });
    visual.run_until_parked();

    pick_access(&mut visual, "model-menu-access-Auto");
    click(&mut visual, "launch-start");
    visual.run_until_parked();

    let created = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Create(req) => Some(req),
        _ => None,
    });
    let req = created.expect("expected Antigravity create command");
    assert_eq!(req.provider, "antigravity");
    assert_eq!(req.model, "gemini-3.8-flash");
    assert_eq!(req.effort, "medium");
    assert_eq!(req.permission, Permission::Auto);
    let params = req.params().unwrap();
    assert_eq!(params["provider"], "antigravity");
    assert_eq!(params["permissionMode"], "auto");
    assert_eq!(params["skipPermissions"], false);
}

#[gpui::test]
fn claude_launch_selects_auto_mode(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
            this.launch_details_open = true;
            cx.notify();
        });
    });
    visual.run_until_parked();

    pick_model(
        &mut visual,
        "model-menu-tab-claude",
        "model-menu-row-claude/default",
    );
    pick_access(&mut visual, "model-menu-access-Auto");
    visual.run_until_parked();
    click(&mut visual, "launch-start");
    visual.run_until_parked();

    let created = std::iter::from_fn(|| commands.try_effect().ok()).find_map(|c| match c {
        Command::Create(req) => Some(req),
        _ => None,
    });
    let req = created.expect("expected Claude create command");
    assert_eq!(req.provider, "claude");
    assert_eq!(req.permission, Permission::Auto);
    let params = req.params().unwrap();
    assert_eq!(params["provider"], "claude");
    assert_eq!(params["permissionMode"], "auto");
    assert_eq!(params["skipPermissions"], false);
}

/// Model rows read as product names with the raw ID muted beside them: a
/// provider label that says more than the ID is kept, an ID that is its own
/// label is named by `model_display_name`, and search finds either.
#[test]
fn model_rows_name_the_model_and_keep_the_raw_id() {
    use gpui_component::select::SelectItem;
    let models = [
        ModelChoice {
            id: "opus".into(),
            label: "Opus 4.6".into(),
            is_default: true,
            ..Default::default()
        },
        ModelChoice {
            id: "claude-sonnet-4-6".into(),
            label: "claude-sonnet-4-6".into(),
            ..Default::default()
        },
        ModelChoice {
            id: "account-special".into(),
            label: String::new(),
            ..Default::default()
        },
    ];
    let items = model_items(&models);
    let row = |id: &str| items.iter().find(|item| item.id() == id).unwrap();
    assert_eq!(items[0].id(), "");
    // Provider default does not name the model it resolves to, and the
    // catalog's default row is not marked (the user asked for neither).
    assert_eq!(items[0].title().as_ref(), "Provider default");
    // The title is what search matches: the name, then the muted detail.
    assert_eq!(row("opus").title().as_ref(), "Opus 4.6 opus");
    let sonnet = wks_native::launch::model_catalog::model_display_name("claude-sonnet-4-6");
    assert_eq!(launch::model_name(&models[1]), sonnet);
    // Its own pretty name: the ID is not repeated beside it, and search by
    // the raw ID still finds it.
    assert_eq!(row("claude-sonnet-4-6").title().as_ref(), sonnet);
    assert!(row("claude-sonnet-4-6").matches("sonnet-4-6"));
    assert!(row("opus").matches("OPUS"));
    // No better name than the ID: shown once, not repeated as the detail.
    let special = launch::model_name(&models[2]);
    assert_eq!(
        special,
        wks_native::launch::model_catalog::model_display_name("account-special")
    );
    if special.eq_ignore_ascii_case("account-special") {
        assert_eq!(row("account-special").title().as_ref(), special);
    }
    assert_eq!(items.last().unwrap().id(), "__custom");
}

/// Neither the launch menu nor the title-model menu says which model is the
/// default, for every harness: the first row is just "Provider default"
/// ("Default" for Claude titles, which default to Haiku, not the CLI's
/// default), and no catalog row carries a default mark.
#[test]
fn model_menus_do_not_show_which_model_is_the_default() {
    use gpui_component::select::SelectItem;
    for harness in launch::HARNESSES {
        let models = [
            ModelChoice {
                id: format!("{harness}-main"),
                label: "Main Model".into(),
                is_default: true,
                ..Default::default()
            },
            ModelChoice {
                id: format!("{harness}-other"),
                label: "Other Model".into(),
                ..Default::default()
            },
        ];
        let launch_items = model_items(&models);
        assert_eq!(launch_items[0].title().as_ref(), "Provider default");
        let title_rows = titles::title_model_items(harness.as_str(), &models, "");
        let first = if harness.is_claude() {
            "Default"
        } else {
            "Provider default"
        };
        assert_eq!(title_rows[0].title().as_ref(), first, "{harness}");
        for item in launch_items.iter().chain(&title_rows) {
            let title = item.title().to_lowercase();
            assert!(
                !title.contains("(default)") && !title.contains("· default"),
                "{harness}: {title}"
            );
        }
    }
}

#[gpui::test]
fn acp_agents_are_listed_after_the_builtins_and_launch_by_id(cx: &mut TestAppContext) {
    use wks_native::launch::AcpAgentChoice;
    let (workspace, mut visual, mut commands, _) = fixture(cx);
    visual.simulate_resize(size(px(1100.), px(900.)));
    let agents = vec![
        AcpAgentChoice {
            id: "gem".into(),
            name: "Gemini".into(),
            found: true,
            problem: None,
        },
        AcpAgentChoice {
            id: "gone".into(),
            name: "Gone Agent".into(),
            found: false,
            problem: None,
        },
    ];
    let shown = agents.clone();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            view.launch.acp_agents = shown;
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/api", window, cx);
        });
    });
    visual.run_until_parked();
    assert_eq!(
        launch::acp_agent_detail(&agents[1]),
        "Command not found on the hub"
    );
    assert_eq!(launch::acp_agent_detail(&agents[0]), "ACP agent");

    // Each agent is a tab on the rail after the built-ins.
    click(&mut visual, "launch-model-menu");
    let antigravity = visual.debug_bounds("model-menu-tab-antigravity").unwrap();
    let gemini = visual.debug_bounds("model-menu-tab-acp-gem").unwrap();
    let gone = visual.debug_bounds("model-menu-tab-acp-gone").unwrap();
    assert!(antigravity.bottom() <= gemini.top() && gemini.bottom() <= gone.top());
    while commands.try_recv().is_ok() {}
    click(&mut visual, "model-menu-tab-acp-gem");
    assert!(
        visual
            .debug_bounds("model-menu-row-acp/gem/default")
            .is_some()
    );
    click(&mut visual, "model-menu-row-acp/gem/default");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, wks_native::kernel::Provider::Acp);
        assert_eq!(this.acp_agent, "gem");
        assert_eq!(this.harness_name(), "Gemini");
    });
    assert!(
        std::iter::from_fn(|| commands.try_recv().ok()).any(|c| matches!(
            c,
            Command::LoadModels { key, .. }
                if key.provider == wks_native::kernel::Provider::Acp && key.agent == "gem"
        )),
        "picking an agent loads its own catalog"
    );
    click(&mut visual, "launch-start");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.provider, wks_native::kernel::Provider::Acp);
    assert_eq!(request.acp_agent, "gem");
    let params = request.params().unwrap();
    assert_eq!(params["provider"], "acp");
    assert_eq!(params["acpAgent"], "gem");

    // Back to a built-in: the agent id goes with it.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            let mut view = state("a");
            view.launch.acp_agents = Vec::new();
            this.update_view(Arc::new(view), window, cx);
            this.choose_provider(wks_native::kernel::Provider::Codex, window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(this.acp_agent.is_empty()));
    // None configured: the rail offers only the built-ins.
    click(&mut visual, "launch-model-menu");
    assert!(visual.debug_bounds("model-menu-tab-antigravity").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.menu_harnesses().len(), launch::HARNESSES.len());
        assert_eq!(this.provider, wks_native::kernel::Provider::Codex);
        assert!(this.acp_agent.is_empty());
    });
}

/// The isolated-worktree switch: offered only for a direct local launch
/// into a git repository, remembered per project and hub, and sent on
/// launch.
#[gpui::test]
fn the_worktree_switch_is_offered_for_repositories_and_sent_on_launch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let inspected =
        |visual: &mut VisualTestContext, number: u64, path: &str, value: serde_json::Value| {
            let path = path.to_owned();
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let mut view = (*this.view).clone();
                    view.put_request(RequestState {
                        number,
                        request: WorkspaceRequest::InspectProject { path }.into(),
                        loading: false,
                        value: Arc::new(value),
                        error: None,
                    });
                    this.update_view(Arc::new(view), window, cx);
                })
            });
            visual.run_until_parked();
        };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/plain", window, cx);
        })
    });
    visual.run_until_parked();
    // Not checked yet, then not a repository: no switch.
    workspace.read_with(&visual, |this, _| assert!(!this.worktree_offered()));
    inspected(
        &mut visual,
        10,
        "/work/plain",
        serde_json::json!({"path": "/work/plain", "exists": true,
            "gitError": "fatal: not inside a git work tree"}),
    );
    workspace.read_with(&visual, |this, _| assert!(!this.worktree_offered()));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_project("/work/project", window, cx);
        })
    });
    inspected(
        &mut visual,
        11,
        "/work/project",
        serde_json::json!({"path": "/work/project", "exists": true,
            "git": {"branch": "main", "changes": 0}}),
    );
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_offered());
        assert!(!this.worktree_requested(), "off until chosen");
    });
    // No commit yet: said, and nothing to switch on.
    inspected(
        &mut visual,
        12,
        "/work/project",
        serde_json::json!({"path": "/work/project", "exists": true,
            "git": {"branch": null, "changes": 1, "unborn": true}}),
    );
    click(&mut visual, "launch-worktree");
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_offered());
        assert!(!this.worktree_requested(), "it needs a first commit");
    });
    inspected(
        &mut visual,
        13,
        "/work/project",
        serde_json::json!({"path": "/work/project", "exists": true,
            "git": {"branch": "main", "changes": 0, "unborn": false}}),
    );
    click(&mut visual, "launch-worktree");
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_requested());
        let remembered =
            |scope: &str, project: &str| this.settings.isolated_worktree(scope, project);
        assert!(remembered(&this.project_scope, "/work/project"));
        assert!(!remembered(&this.project_scope, "/work/plain"));
        assert!(!remembered("another-hub", "/work/project"), "per hub");
    });
    // The hub is asked where it would start, and again with a base chosen.
    let asked = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        effects(commands).into_iter().find_map(|c| match c {
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                WorkspaceRequest::WorktreeBases { cwd, base },
            )) => Some((cwd, base)),
            _ => None,
        })
    };
    assert_eq!(
        asked(&mut commands),
        Some(("/work/project".to_owned(), None))
    );
    let redrawn = |visual: &mut VisualTestContext| {
        visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        visual.run_until_parked();
    };
    let answered = |visual: &mut VisualTestContext, number, base: Option<&str>, start| {
        request_state(
            &workspace,
            visual,
            WorkspaceRequest::WorktreeBases {
                cwd: "/work/project".into(),
                base: base.map(str::to_owned),
            }
            .into(),
            number,
            serde_json::json!({"start": start, "problem": null, "branch": "main",
                "branches": ["main", "release/2"]}),
        );
        redrawn(visual);
    };
    answered(
        &mut visual,
        12,
        None,
        serde_json::json!({"name": "main", "commit": "abc1234def",
            "note": "origin could not be asked (offline)"}),
    );
    assert!(visual.debug_bounds("launch-worktree-note").is_some());
    click(&mut visual, "launch-worktree-base");
    assert!(visual.debug_bounds("launch-base-input").is_some());
    effects(&mut commands);
    // Automatic, as it is here, main, release/2.
    click(&mut visual, "launch-base-3");
    redrawn(&mut visual);
    assert!(visual.debug_bounds("launch-base-input").is_none());
    assert_eq!(
        asked(&mut commands),
        Some(("/work/project".to_owned(), Some("release/2".to_owned())))
    );
    answered(
        &mut visual,
        13,
        Some("release/2"),
        serde_json::json!({"name": "origin/release/2", "commit": "5d6e7f8a", "note": null}),
    );
    assert!(visual.debug_bounds("launch-worktree-note").is_none());
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.prompt
                .update(cx, |input, cx| input.set_value("Fix the bug", window, cx));
        })
    });
    visual.simulate_keystrokes("ctrl-enter");
    let Some(Command::Create(request)) = next_effect(&mut commands) else {
        panic!("expected one create command")
    };
    assert_eq!(request.cwd, "/work/project");
    assert!(request.worktree);
    let params = request.params().unwrap();
    assert_eq!(params["worktree"], true);
    assert_eq!(params["worktreeBase"], "release/2");
    // A resume continues where the session already runs: no switch.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let old = Session {
                id: "past".into(),
                label: "Old work".into(),
                provider: "claude".into(),
                cwd: "/work/project".into(),
                mode: Some("stopped".into()),
                ..Default::default()
            };
            this.resume_session(&old, window, cx);
            assert!(!this.worktree_offered());
            assert!(!this.worktree_requested());
        })
    });
}

/// A thread just started with its first message shows that message and a
/// neutral starting state: not the empty thread's invitation to write a
/// first message above it, nor "Session unavailable" under the composer.
/// Shown ahead of the receipt, and after it until the message is echoed.
#[gpui::test]
fn a_starting_thread_shows_its_message_not_the_empty_thread_invitation(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = |receipt: bool| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster).push(Session {
            id: "proposed".into(),
            label: "New".into(),
            mode: Some("unknown".into()),
            starting_flag: true,
            ..Default::default()
        });
        view.sessions.selected = Some("proposed".into());
        if !receipt {
            view.launch.creating = true;
            view.launch.shown = Some("proposed".into());
            view.launch.shown_number = 1;
        }
        view.sessions
            .pending_messages
            .push(wks_native::sessions::state::PendingMessage {
                number: 1,
                session: "proposed".into(),
                text: "Fix the flaky test".into(),
                steered: false,
                now: false,
                queued: false,
                accepted: receipt,
                uuid: None,
                before: None,
                launch: true,
                up: false,
                after_roster: None,
                listed: false,
                resumed: false,
                doubt: None,
                unconfirmed: false,
                taken_at: None,
                shown_at: std::time::Instant::now(),
            });
        view
    };
    for receipt in [false, true] {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.show_screen(Screen::Conversation, window, cx);
                this.update_view(Arc::new(view(receipt)), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("pending-message").is_some(),
            "{receipt}"
        );
        assert!(visual.debug_bounds("state-thread-starting").is_some());
        assert!(visual.debug_bounds("state-new-conversation").is_none());
        assert!(visual.debug_bounds("focus-first-message").is_none());
        // The composer's one activity label: in the notch while live, so
        // not "Session unavailable" on the hint line.
        assert!(
            visual
                .debug_bounds("composer-notch-says-Starting…")
                .is_some(),
            "the composer says it is starting ({receipt})"
        );
    }
}

/// A launch whose worktree is still being set up lets the window go: other
/// screens open, the form is free, the conversation says what is running;
/// and one that then fails brings its task back to the form.
#[gpui::test]
fn a_launch_setting_up_its_worktree_frees_the_window(cx: &mut TestAppContext) {
    use wks_native::launch::state::{LateLaunch, SetupStep};
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let setting_up = || {
        let mut view = state("a");
        let mut row = view.sessions.roster[0].clone();
        row.id = "proposed".into();
        Arc::make_mut(&mut view.sessions.roster).push(row);
        view.sessions.selected = Some("proposed".into());
        let step = SetupStep {
            command: "npm ci".into(),
            index: 1,
            total: 1,
        };
        view.launch.setting_up.insert("proposed".into(), step);
        view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: 1,
            session: Some("proposed".into()),
            error: None,
            unsent_message: None,
        });
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
            this.prompt
                .update(cx, |input, cx| input.set_value("Fix it", window, cx));
            this.spawn_pending = true;
            this.launched_cwd = "/work/project".into();
            this.update_view(Arc::new(setting_up()), window, cx);
            assert!(!this.new_session && !this.spawn_pending);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "");
            assert_eq!(
                this.view.setup_step().unwrap().label(),
                "Setting up the worktree: npm ci"
            );
            this.composer
                .update(cx, |input, cx| input.set_value("and test it", window, cx));
            this.show_screen(Screen::Settings, window, cx);
            assert_eq!(this.screen, Screen::Settings, "other screens open");
            this.show_screen(Screen::Conversation, window, cx);
            let mut failed = state("a");
            failed.launch.spawn_receipt = setting_up().launch.spawn_receipt;
            failed.launch.late.push(LateLaunch {
                number: 1,
                session: "proposed".into(),
                error: Some("claude is not installed".into()),
                unsent_message: Some("Fix it".into()),
                cwd: "/work/project".into(),
                label: "Login".into(),
            });
            this.update_view(Arc::new(failed.clone()), window, cx);
            assert!(this.new_session, "back on its form");
            assert_eq!(this.projects.cwd, "/work/project");
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Fix it\nand test it");
            assert_eq!(this.label.read(cx).value().as_ref(), "Login");
            assert_eq!(this.spawn_error, "claude is not installed");
            // Once: the same view again adds nothing.
            this.update_view(Arc::new(failed), window, cx);
            assert_eq!(this.prompt.read(cx).value().as_ref(), "Fix it\nand test it");
        })
    });
}

/// With two Claude accounts the form offers the choice, for this launch
/// only, and lists the models of the one chosen.
#[gpui::test]
fn the_form_picks_the_account_for_one_launch(cx: &mut TestAppContext) {
    use wks_native::shell::launch_profiles::{Profile, Profiles, ShareOutcome};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(900.)));
    let profile = |id: &str, name: &str, is_default| Profile {
        id: id.into(),
        name: name.into(),
        is_default,
        ..Default::default()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
            this.choose_provider("claude".into(), window, cx);
            let one = Profiles(vec![profile("home", "Home", true)], ShareOutcome::default());
            this.extras.profiles.profiles = Some(Arc::new(one));
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-account").is_none(), "no choice");
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let two = vec![
                profile("home", "Home", true),
                profile("work", "Work", false),
            ];
            this.extras.profiles.profiles = Some(Arc::new(Profiles(two, ShareOutcome::default())));
            assert_eq!(this.launch_profile_id().as_deref(), Some("home"));
            assert_eq!(this.catalog_key(cx).agent, "", "the default's list");
            cx.notify();
        })
    });
    visual.run_until_parked();
    while commands.try_recv().is_ok() {}
    click(&mut visual, "launch-account-1");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.launch_profile_id().as_deref(), Some("work"));
    });
    let asked: Vec<Command> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(asked.iter().any(|command| matches!(
        command,
        Command::LoadModels { key, .. } if key.provider == "claude" && key.agent == "work"
    )));
    // The next form starts on the default again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.new_session = false;
            this.show_new_session(window, cx);
            assert_eq!(this.launch_profile_id().as_deref(), Some("home"));
        })
    });
}
