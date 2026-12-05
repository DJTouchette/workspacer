//! Starting an agent: the new-agent form, models, effort, access and resume.
use super::*;
use crate::ui::sessions::titles;

/// Open one of the composer's menus and click a row in it.
fn pick(visual: &mut gpui::VisualTestContext, menu: &'static str, option: &'static str) {
    click(visual, menu);
    click(visual, option);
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
    pick(&mut visual, "launch-harness", "harness-option-codex");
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

/// Harness, model and access are three menus side by side in the composer,
/// picked in place: no panel opens for them. Picking a harness resets the
/// model, effort and access to that harness's defaults and lists only the
/// access modes it accepts.
#[gpui::test]
fn composer_menus_pick_harness_and_access_in_place(cx: &mut TestAppContext) {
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
    let harness = visual.debug_bounds("launch-harness").unwrap();
    let model = visual.debug_bounds("launch-model-picker").unwrap();
    let access = visual.debug_bounds("launch-access-menu").unwrap();
    assert_eq!(harness.top(), model.top(), "{harness:?} {model:?}");
    assert_eq!(model.top(), access.top(), "{model:?} {access:?}");
    assert!(harness.right() < model.left() && model.right() < access.left());
    // The options chip and Start share the row.
    for selector in ["launch-customize", "launch-start"] {
        let other = visual.debug_bounds(selector).unwrap();
        let drift = (other.center().y - access.center().y).abs();
        assert!(drift <= px(4.), "{selector} {other:?} vs {access:?}");
    }
    for menu in [harness, model, access] {
        assert!(menu.left() > composer.left() && menu.right() < composer.right());
        assert!(menu.size.height <= px(control::HEIGHT_SM), "{menu:?}");
    }
    // The model menu is the wide one.
    assert!(model.size.width > harness.size.width && model.size.width > access.size.width);

    // Claude lists every mode, each with what it allows.
    click(&mut visual, "launch-access-menu");
    for mode in Permission::choices(&wks_native::kernel::Provider::Claude) {
        let selector: &'static str =
            Box::leak(format!("access-option-{}", mode.label()).into_boxed_str());
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    click(&mut visual, "access-option-Full access");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::FullAccess);
        assert!(!this.launch_details_open, "a menu pick opens no panel");
    });

    // A harness pick starts the draft over for that harness.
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
    pick(&mut visual, "launch-harness", "harness-option-codex");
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
    // Codex's menu holds Codex's modes; a mode it lacks is never offered.
    let codex: Vec<String> = workspace.read_with(&visual, |this, _| {
        launch::access_items(&this.provider)
            .iter()
            .map(|item| item.id().to_owned())
            .collect()
    });
    assert_eq!(codex, ["Ask to approve", "Full access"]);
    click(&mut visual, "launch-access-menu");
    assert!(visual.debug_bounds("access-option-Full access").is_some());
    click(&mut visual, "access-option-Full access");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::FullAccess)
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

/// The composer's menus work from the keyboard: Enter opens one on its
/// current choice, arrows move, Enter picks and Escape closes without a
/// change. A click outside closes an open menu without picking.
#[gpui::test]
fn composer_menus_are_keyboard_driven_and_close_on_escape_or_outside(cx: &mut TestAppContext) {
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
    let focus =
        |visual: &mut gpui::VisualTestContext,
         menu: fn(&Workspace) -> Entity<SelectState<SearchableVec<PickerItem>>>| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    menu(this).update(cx, |menu, cx| menu.focus(window, cx))
                })
            });
            visual.run_until_parked();
        };
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "claude");
        assert_eq!(this.permission, Permission::Ask);
    });
    // Access: Ask → (down) Accept edits.
    focus(&mut visual, |this| this.launch_menus.access.clone());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::AcceptEdits)
    });
    // Harness: Escape leaves Claude chosen and the New Agent page open.
    focus(&mut visual, |this| this.launch_menus.harness.clone());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.simulate_keystrokes("down escape");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "claude");
        assert!(this.new_session, "Escape closes the menu, not the page");
        assert_eq!(this.permission, Permission::AcceptEdits);
    });
    // Reopened (Escape gave focus back to the draft), the menu starts
    // from Claude again: down picks Codex.
    focus(&mut visual, |this| this.launch_menus.harness.clone());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.provider, "codex");
        assert_eq!(
            this.permission,
            this.settings
                .default_access(&wks_native::kernel::Provider::Codex)
        );
    });
    // A click outside an open menu closes it; the row it covered is gone.
    click(&mut visual, "launch-harness");
    let claude = visual.debug_bounds("harness-option-claude").unwrap();
    let hero = visual.debug_bounds("launch-hero").unwrap();
    visual.simulate_click(hero.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    visual.simulate_click(claude.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert_eq!(this.provider, "codex"));
}

fn draft_value(workspace: &Entity<Workspace>, visual: &mut gpui::VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| this.prompt.read(cx).value().to_string())
}

/// A pick in one of the composer's menus, or Escape out of one, gives the
/// typing back to the draft: the next keys land in the message, not on the
/// pill. "Custom model…" moves it to the exact-ID field instead.
#[gpui::test]
fn composer_menu_picks_and_escape_give_typing_back_to_the_draft(cx: &mut TestAppContext) {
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
    // A click pick.
    pick(&mut visual, "launch-harness", "harness-option-codex");
    workspace.read_with(&visual, |this, _| assert_eq!(this.provider, "codex"));
    assert!(
        draft_focused(&mut visual),
        "the pick keeps no focus on the pill"
    );
    visual.simulate_input("Fix");
    assert_eq!(draft_value(&workspace, &mut visual), "Fix");
    // A keyboard pick from the access menu.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.launch_menus
                .access
                .update(cx, |menu, cx| menu.focus(window, cx))
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    assert!(draft_focused(&mut visual));
    visual.simulate_input(" the");
    assert_eq!(draft_value(&workspace, &mut visual), "Fix the");
    // Escape out of an open menu: nothing picked, the draft types again.
    click(&mut visual, "launch-harness");
    assert!(workspace.read_with(&visual, |this, cx| {
        this.launch_menus.harness.read(cx).is_open()
    }));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(draft_focused(&mut visual));
    visual.simulate_input(" tests");
    assert_eq!(draft_value(&workspace, &mut visual), "Fix the tests");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.provider, "codex");
        assert!(this.new_session);
        assert!(!this.launch_menus.harness.read(cx).is_open());
    });
    // A model pick returns to the draft too…
    pick(&mut visual, "launch-model-picker", "model-option-");
    assert!(draft_focused(&mut visual));
    // …but "Custom model…" goes to its own field.
    pick(&mut visual, "launch-model-picker", "model-option-__custom");
    let custom_focused = visual.update(|window, cx| {
        workspace
            .read(cx)
            .model
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(custom_focused, "Custom model… focuses the exact-ID field");
    assert_eq!(draft_value(&workspace, &mut visual), "Fix the tests");
}

/// A pick the composer refuses while a launch is on its way (starting, or
/// submitted to the queue) leaves the pill naming the draft's choice: the
/// Select had already taken the row that was clicked. Becoming busy also
/// closes an open menu, so it takes no pick at all.
#[gpui::test]
fn refused_composer_picks_put_the_drafts_choice_back(cx: &mut TestAppContext) {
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
    type Menu = fn(&Workspace) -> Entity<SelectState<SearchableVec<PickerItem>>>;
    // What an already-open menu does with a click: take the row, then
    // tell the workspace.
    let confirm = |visual: &mut gpui::VisualTestContext, menu: Menu, value: &str| {
        visual.update(|window, cx| {
            let menu = menu(workspace.read(cx));
            menu.update(cx, |menu, cx| {
                menu.set_selected_value(&value.to_owned(), window, cx);
                cx.emit(SelectEvent::Confirm(Some(value.to_owned())));
            });
        });
        visual.run_until_parked();
    };
    let shown = |visual: &mut gpui::VisualTestContext, menu: Menu| {
        visual.update(|_, cx| menu(workspace.read(cx)).read(cx).selected_value().cloned())
    };
    let harness: Menu = |this| this.launch_menus.harness.clone();
    let access: Menu = |this| this.launch_menus.access.clone();
    let model: Menu = |this| this.model_picker.clone();
    for busy in ["starting", "queued"] {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                match busy {
                    "starting" => this.spawn_pending = true,
                    _ => this.extras.queue_sent = true,
                }
                cx.notify();
            })
        });
        visual.run_until_parked();
        confirm(&mut visual, harness, "codex");
        confirm(&mut visual, access, "Full access");
        confirm(&mut visual, model, "__custom");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.provider, "claude", "{busy}");
            assert_eq!(this.permission, Permission::Ask, "{busy}");
            assert_eq!(this.model_choice, "", "{busy}");
        });
        assert_eq!(
            shown(&mut visual, harness).as_deref(),
            Some("claude"),
            "{busy}"
        );
        assert_eq!(
            shown(&mut visual, access).as_deref(),
            Some(Permission::Ask.label()),
            "{busy}"
        );
        assert_eq!(shown(&mut visual, model).as_deref(), Some(""), "{busy}");
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.spawn_pending = false;
                this.extras.queue_sent = false;
                cx.notify();
            })
        });
        visual.run_until_parked();
    }
    // An empty pick shows the draft's harness again too.
    visual.update(|window, cx| {
        let menu = workspace.read(cx).launch_menus.harness.clone();
        menu.update(cx, |menu, cx| {
            menu.set_selected_value(&"codex".to_owned(), window, cx);
            cx.emit(SelectEvent::Confirm(None));
        });
    });
    visual.run_until_parked();
    assert_eq!(shown(&mut visual, harness).as_deref(), Some("claude"));
    // A menu open when the launch starts closes with it.
    click(&mut visual, "launch-access-menu");
    assert!(visual.update(|_, cx| access(workspace.read(cx)).read(cx).is_open()));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = true;
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(!visual.update(|_, cx| access(workspace.read(cx)).read(cx).is_open()));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.permission, Permission::Ask)
    });
}

/// The composer sits at the bottom of the window, so each of its menus
/// opens above its pill with a small gap: the open menu never covers the
/// pill it came from, and stays inside the window. Upstream Select opened
/// below and snapped back up over the pill.
#[gpui::test]
fn composer_menus_open_above_their_pill(cx: &mut TestAppContext) {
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
    type Menu = fn(&Workspace) -> Entity<SelectState<SearchableVec<PickerItem>>>;
    let menus: [(&'static str, &'static str, &'static str, Menu); 3] = [
        (
            "launch-harness",
            "harness-option-claude",
            "harness-option-acp-hint",
            |this| this.launch_menus.harness.clone(),
        ),
        (
            "launch-model-picker",
            "model-option-",
            // A direct local launch offers "Auto (routing)" as the last row.
            "model-option-__auto",
            |this| this.model_picker.clone(),
        ),
        (
            "launch-access-menu",
            "access-option-Ask to approve",
            "access-option-Full access",
            |this| this.launch_menus.access.clone(),
        ),
    ];
    for (pill, first, last, menu) in menus {
        let pill_bounds = visual.debug_bounds(pill).unwrap();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                menu(this).update(cx, |menu, cx| menu.focus(window, cx))
            })
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let first_row = visual
            .debug_bounds(first)
            .unwrap_or_else(|| panic!("{pill}: {first} is not on screen"));
        let last_row = visual
            .debug_bounds(last)
            .unwrap_or_else(|| panic!("{pill}: {last} is not on screen"));
        assert!(first_row.top() >= px(0.), "{pill}: menu runs off the top");
        // A gap between the menu's last row and the pill: the menu's padding
        // and border plus the Select's own spacing.
        let gap = pill_bounds.top() - last_row.bottom();
        assert!(
            gap >= px(6.) && gap <= px(24.),
            "{pill}: the menu should end just above the pill, gap {gap:?}"
        );
        assert!(
            // The row sits inside the menu's border, 4px padding and its own inset.
            first_row.left() >= pill_bounds.left()
                && first_row.left() - pill_bounds.left() <= px(20.),
            "{pill}: the menu should line up with its pill: {first_row:?} over {pill_bounds:?}"
        );
        // Closing (Escape, outside click) is covered by
        // `composer_menus_are_keyboard_driven_and_close_on_escape_or_outside`.
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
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
                "launch-harness",
                "launch-model-picker",
                "launch-access-menu",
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
    for selector in ["launch-harness", "launch-access-menu"] {
        let menu = visual.debug_bounds(selector).unwrap();
        assert!(menu.top() >= composer.top(), "{selector} {menu:?}");
    }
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

#[gpui::test]
fn model_menu_shows_catalog_when_custom_is_selected(cx: &mut TestAppContext) {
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
            this.launch_details_open = true;
            this.model_choice = "__custom".into();
            this.model_picker.update(cx, |picker, cx| {
                picker.set_selected_value(&String::from("__custom"), window, cx);
                picker.focus(window, cx);
            });
        });
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    for selector in [
        "model-option-opus",
        "model-option-sonnet",
        "model-option-haiku",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "selected Custom must not scroll {selector} out of a menu that can fit all entries"
        );
    }
    visual.simulate_input("custom");
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    workspace.read_with(&visual, |this, _| assert_eq!(this.model_choice, "__custom"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Conversation, window, cx);
            this.show_new_session(window, cx);
            this.launch_details_open = true;
            this.model_picker
                .update(cx, |picker, cx| picker.focus(window, cx));
        });
    });
    visual.simulate_keystrokes("enter down enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.model_choice, "opus",
            "a new picker must clear the previous Custom-only search"
        )
    });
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
fn open_model_dropdown_renders_arriving_catalog(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.launch_details_open = true;
            this.model_picker
                .update(cx, |picker, cx| picker.focus(window, cx));
        });
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("model-option-").is_some());
    assert!(visual.debug_bounds("model-option-opus").is_none());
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
        .debug_bounds("model-option-opus")
        .expect("catalog arrival should redraw the open dropdown");
    assert!(option.size.width > px(0.) && option.size.height > px(0.));
    assert!(
        option.top() >= px(0.) && option.bottom() <= px(700.),
        "model option outside viewport: {option:?}"
    );
    visual.simulate_click(option.center(), gpui::Modifiers::default());
    workspace.read_with(&visual, |this, _| assert_eq!(this.model_choice, "opus"));
}

/// The connect-time seed renames a catalog the menu already shows ("Opus" →
/// "Opus 5.5"): the open dropdown's rows are rebuilt, so the new name is what
/// its search matches.
#[gpui::test]
fn open_model_dropdown_takes_a_renamed_alias(cx: &mut TestAppContext) {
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
            this.launch_details_open = true;
            this.model_picker
                .update(cx, |picker, cx| picker.focus(window, cx));
        });
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("model-option-opus").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(with_label("Opus 7.25"), window, cx)
        })
    });
    visual.run_until_parked();
    // The rename alone (same ids, same windows) is a new catalog: the menu
    // took the rows `model_items` builds from it, and stayed open.
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.catalog_models[0].label, "Opus 7.25");
        let items = model_items(&this.catalog_models);
        assert_eq!(
            gpui_component::select::SelectItem::title(&items[1]).as_ref(),
            "Opus 7.25 opus"
        );
    });
    assert!(visual.debug_bounds("model-option-opus").is_some());
}

#[gpui::test]
fn model_picker_keyboard_selection_and_provider_reset(cx: &mut TestAppContext) {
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
            this.launch_details_open = true;
            this.model_picker
                .update(cx, |picker, cx| picker.focus(window, cx));
        });
    });
    visual.simulate_keystrokes("enter down enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "opus");
        assert_eq!(this.context_window, Some(200000));
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.context_window = Some(1000000);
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
            this.launch_details_open = true;
            this.select_project("/work/project", window, cx);
            let mut loaded = state("a");
            catalog(&mut loaded);
            this.update_view(Arc::new(loaded), window, cx);
        })
    });
    visual.run_until_parked();
    // The model's menu is in the composer; effort is in the agent's
    // settings above it.
    let model = visual.debug_bounds("launch-model-picker").unwrap();
    let effort = visual.debug_bounds("launch-effort-picker").unwrap();
    let composer = visual.debug_bounds("launch-task").unwrap();
    let details = visual.debug_bounds("launch-details").unwrap();
    assert!(model.top() > composer.top() && model.bottom() < composer.bottom());
    assert!(effort.top() > details.top() && effort.bottom() < details.bottom());
    let focus = |picker: fn(&Workspace) -> Entity<SelectState<SearchableVec<PickerItem>>>| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            let picker = picker(workspace.read(cx));
            picker.update(cx, |p, cx| p.focus(window, cx));
        }
    };
    // The menu lists exactly what Sol accepts.
    visual.update(focus(|this| this.effort_picker.clone()));
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("effort-option-xhigh").is_some());
    assert!(
        visual.debug_bounds("effort-option-max").is_none(),
        "Codex Sol has no max"
    );
    visual.simulate_keystrokes("down down down down enter");
    workspace.read_with(&visual, |this, _| assert_eq!(this.effort, "xhigh"));
    // A model that does not accept the level returns effort to Default.
    visual.update(focus(|this| this.model_picker.clone()));
    visual.simulate_keystrokes("enter down down enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, "mini");
        assert!(
            this.effort.is_empty(),
            "stale xhigh must not be sent to Mini"
        );
        assert_eq!(this.effort_options().0, ["minimal", "low"]);
    });
    visual.update(focus(|this| this.effort_picker.clone()));
    visual.simulate_keystrokes("enter down enter");
    workspace.read_with(&visual, |this, _| assert_eq!(this.effort, "minimal"));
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
    // Still on screen at the minimum window size.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.spawn_pending = false;
            this.show_new_session(window, cx);
        })
    });
    visual.simulate_resize(size(px(720.), px(480.)));
    visual.run_until_parked();
    let effort = visual.debug_bounds("launch-effort-picker").unwrap();
    assert!(effort.right() <= px(720.));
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
                provider: "pi".into(),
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

    pick(&mut visual, "launch-harness", "harness-option-antigravity");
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

    pick(&mut visual, "launch-access-menu", "access-option-Auto");
    visual.run_until_parked();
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

    pick(&mut visual, "launch-harness", "harness-option-claude");
    visual.run_until_parked();
    pick(&mut visual, "launch-access-menu", "access-option-Auto");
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

/// `routing.preview`'s answer for an implementer on Claude under conserve.
fn route_preview() -> serde_json::Value {
    serde_json::json!({"eligible":true,"fresh":false,"provider":"claude",
        "model":"claude-sonnet-4-5","effort":"high","capability":"balanced",
        "mode":"conserve","reason":["conserve shifts implementer from frontier to balanced"]})
}

/// New Agent on Claude in /work/project, connected, with a draft effort.
fn auto_form(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    gpui::VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1100.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
            this.effort = "high".into();
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    (workspace, visual, commands)
}

/// The route previews asked for, oldest first.
fn previews(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<LaunchRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Launch(r @ LaunchRequest::RoutingPreview { .. })) => {
                Some(r)
            }
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn auto_routing_sends_a_role_and_no_model_and_shows_the_route(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = auto_form(cx);
    workspace.read_with(&visual, |this, _| assert!(this.extras.auto_route_offered));
    pick(&mut visual, "launch-model-picker", "model-option-__auto");
    let key = workspace.read_with(&visual, |this, _| {
        assert_eq!(this.model_choice, crate::ui::launch::AUTO_MODEL);
        assert!(this.effort.is_empty(), "Auto leaves effort to the route");
        this.extras.auto_route_key.clone()
    });
    let asked = previews(&mut commands);
    let [preview] = asked.as_slice() else {
        panic!("choosing Auto asks for its route once: {asked:?}")
    };
    assert!(matches!(
        preview,
        LaunchRequest::RoutingPreview { provider, cwd, key: asked }
            if *provider == Provider::Claude && cwd == "/work/project" && *asked == key
    ));
    // Until the hub answers, the line says it is checking.
    assert!(visual.debug_bounds("launch-auto-route").is_some());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Launch(preview.clone()),
        1,
        route_preview(),
    );
    workspace.read_with(&visual, |this, _| {
        let route = this
            .view
            .launch
            .routing_preview
            .ready()
            .expect("a parsed route");
        assert!(route.eligible);
        assert_eq!(
            (
                route.provider.as_str(),
                route.model.as_str(),
                route.effort.as_str()
            ),
            ("claude", "claude-sonnet-4-5", "high")
        );
        assert_eq!(route.mode, "conserve");
        assert_eq!(route.reasons.len(), 1);
    });
    assert!(visual.debug_bounds("launch-auto-route").is_some());
    // An effort pick is refused while Auto is chosen.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let picker = this.effort_picker.clone();
            this.on_effort_pick(
                &picker,
                &gpui_component::select::SelectEvent::Confirm(Some("max".into())),
                window,
                cx,
            );
            assert!(this.effort.is_empty());
            this.create(window, cx);
        })
    });
    let sent = effects(&mut commands);
    let request = sent
        .iter()
        .find_map(|c| match c {
            Command::Create(r) => Some(r),
            _ => None,
        })
        .expect("Start creates the agent");
    assert_eq!(request.role.as_deref(), Some("implementer"));
    assert!(request.model.is_empty() && request.effort.is_empty());
    assert_eq!(request.context_window, None);
    let params = request.params().unwrap();
    assert_eq!(params["role"], "implementer");
    assert_eq!(params["provider"], "claude");
    for pinned in ["model", "modelIdentity", "contextWindow", "effort"] {
        assert!(
            params.get(pinned).is_none_or(|v| v == "" || v.is_null()),
            "Auto must not send {pinned}: {params}"
        );
    }
}

#[gpui::test]
fn auto_route_preview_refreshes_when_its_inputs_change_and_on_reopen(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = auto_form(cx);
    pick(&mut visual, "launch-model-picker", "model-option-__auto");
    assert_eq!(previews(&mut commands).len(), 1);
    // Nothing changed: the same route is not asked for again.
    visual.run_until_parked();
    assert!(previews(&mut commands).is_empty());
    // The routing mode changed (Usage modal): ask again.
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Launch(LaunchRequest::RoutingMode { set: None }),
        1,
        serde_json::json!({"configurable":true,"revision":"r1",
            "effective":{"modes":{"global":"conserve"}}}),
    );
    let asked = previews(&mut commands);
    assert!(
        matches!(asked.as_slice(), [LaunchRequest::RoutingPreview { key, .. }] if key.contains("conserve")),
        "{asked:?}"
    );
    // Readiness changed: ask again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.launch.installed.insert("codex".into(), false);
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert_eq!(previews(&mut commands).len(), 1);
    // Another provider: ask for its route.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.choose_provider(Provider::Codex, window, cx);
            this.model_choice = crate::ui::launch::AUTO_MODEL.into();
        })
    });
    visual.run_until_parked();
    let asked = previews(&mut commands);
    assert!(matches!(
        asked.as_slice(),
        [LaunchRequest::RoutingPreview { provider, .. }] if *provider == Provider::Codex
    ));
    // Reopening New Agent reads the hub's switch and, once Auto is chosen
    // again, the route, even with the same inputs.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Conversation, window, cx);
            this.show_new_session(window, cx);
            this.select_project("/work/project", window, cx);
        })
    });
    visual.run_until_parked();
    let reopened = effects(&mut commands);
    assert!(reopened.iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
            set: None
        }))
    )));
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.model_choice.is_empty(),
            "a fresh form starts on Provider default"
        )
    });
    pick(&mut visual, "launch-model-picker", "model-option-__auto");
    assert_eq!(previews(&mut commands).len(), 1);
}

/// `queue.targets` naming this machine and a peer.
fn queue_targets() -> serde_json::Value {
    serde_json::json!({"targets": [
        {"host": "local", "local": true, "connected": true, "dispatch": true,
         "resources": null, "cwds": [], "eligible": true, "reasons": []},
        {"host": "gpu-box", "connected": true, "dispatch": true, "resources": null,
         "cwds": ["/srv/api"], "eligible": true, "reasons": []}
    ], "best": "local"})
}

#[gpui::test]
fn auto_routing_is_only_offered_for_a_direct_local_routed_launch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = auto_form(cx);
    let offered = |workspace: &Entity<Workspace>, visual: &mut gpui::VisualTestContext| {
        workspace.read_with(visual, |this, _| this.extras.auto_route_offered)
    };
    assert!(offered(&workspace, &mut visual));
    pick(&mut visual, "launch-model-picker", "model-option-__auto");
    let targets = ContextRequest::Topology(TopologyRequest::QueueTargets {
        provider: None,
        cwd: None,
    });
    request_state(&workspace, &mut visual, targets.clone(), 1, queue_targets());
    assert!(
        offered(&workspace, &mut visual),
        "a direct launch still offers Auto"
    );
    // "Queue if busy" goes through the work queue, which does not route:
    // Auto is withdrawn and the choice returns to Provider default.
    click(&mut visual, "launch-queue");
    assert!(!offered(&workspace, &mut visual));
    workspace.read_with(&visual, |this, _| assert!(this.model_choice.is_empty()));
    // No row of the menu chooses Auto any more, whichever way it is walked.
    for keys in ["enter up enter", "enter down down down enter"] {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.model_picker
                    .update(cx, |picker, cx| picker.focus(window, cx))
            })
        });
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert_ne!(this.model_choice, crate::ui::launch::AUTO_MODEL, "{keys}")
        });
    }
    // Should "__auto" reach a queued launch anyway, it is sent as no model.
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.prompt
                .update(cx, |input, cx| input.set_value("Tidy up", window, cx));
            this.model_choice = crate::ui::launch::AUTO_MODEL.into();
            this.create(window, cx);
        })
    });
    let sent = effects(&mut commands);
    assert!(!sent.iter().any(|c| matches!(c, Command::Create(_))));
    let submitted = sent
        .iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Topology(TopologyRequest::QueueSubmit(p))) => {
                Some(p.clone())
            }
            _ => None,
        })
        .expect("a queued launch submits to the queue");
    assert_ne!(submitted["spawn"]["model"], "__auto", "{submitted}");
    assert!(submitted["spawn"].get("role").is_none());

    // A peer launch never offers it either.
    let (workspace, mut visual, _commands) = auto_form(cx);
    request_state(&workspace, &mut visual, targets, 1, queue_targets());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.launch_host =
                wks_native::topology::hosts::HostChoice::Peer("gpu-box".into());
            cx.notify();
            let _ = window;
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.launch_peer().is_some());
        assert!(!this.extras.auto_route_offered);
    });

    // Nor a provider the routing matrix does not place, nor a hub whose
    // routing.autoSelect is off.
    let (workspace, mut visual, _commands) = auto_form(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.choose_provider(Provider::Antigravity, window, cx)
        })
    });
    visual.run_until_parked();
    assert!(!offered(&workspace, &mut visual));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.choose_provider(Provider::Codex, window, cx)
        })
    });
    visual.run_until_parked();
    assert!(offered(&workspace, &mut visual));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Shell(ShellRequest::HubSettings { set: None }),
        1,
        wks_native::shell::hub_settings::hub_settings(
            &serde_json::json!({"routing":{"autoSelect":false}}),
        ),
    );
    assert!(!offered(&workspace, &mut visual));
}

#[gpui::test]
fn change_model_never_offers_auto_routing(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].provider = "claude".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_screen(Screen::Model, window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(!this.new_session);
        assert!(!this.auto_route_offered());
        assert!(!this.extras.auto_route_offered);
    });
}

/// Configured ACP agents follow the built-in harnesses by name; one whose
/// command is missing says so; picking one loads that agent's catalog and
/// launches it by id. With none configured, one hint row says where to add
/// them and picks nothing.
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

    click(&mut visual, "launch-harness");
    let antigravity = visual.debug_bounds("harness-option-antigravity").unwrap();
    let gemini = visual.debug_bounds("harness-option-acp/gem").unwrap();
    let gone = visual.debug_bounds("harness-option-acp/gone").unwrap();
    assert!(antigravity.bottom() <= gemini.top() && gemini.bottom() <= gone.top());
    assert!(visual.debug_bounds("harness-option-acp-hint").is_none());
    while commands.try_recv().is_ok() {}
    click(&mut visual, "harness-option-acp/gem");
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
    // None configured: the hint row is there and picks nothing.
    pick(&mut visual, "launch-harness", "harness-option-acp-hint");
    workspace.read_with(&visual, |this, _| {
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
    click(&mut visual, "launch-worktree");
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_requested());
        let remembered =
            |scope: &str, project: &str| this.settings.isolated_worktree(scope, project);
        assert!(remembered(&this.project_scope, "/work/project"));
        assert!(!remembered(&this.project_scope, "/work/plain"));
        assert!(!remembered("another-hub", "/work/project"), "per hub");
    });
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
    assert_eq!(request.params().unwrap()["worktree"], true);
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
