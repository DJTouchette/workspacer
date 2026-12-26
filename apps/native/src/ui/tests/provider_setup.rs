//! Provider setup installs and signs in on a click, a failed start leads
//! there, and a default nobody chose follows what is installed.
use super::*;
use wks_native::kernel::Provider;
use wks_native::requests::{ContextRequest, LaunchRequest};
use wks_native::sessions::terminal::{self as term, Command as Term};

fn setup(check: bool) -> ContextRequest {
    ContextRequest::Launch(LaunchRequest::Setup {
        provider: Provider::Codex,
        check,
    })
}

fn asks(command: &Command, checked: bool) -> bool {
    matches!(command, Command::Request(ContextRequest::Launch(LaunchRequest::Setup { check, .. }))
        if *check == checked)
}

fn answer(codex: bool, readiness: &str) -> serde_json::Value {
    serde_json::json!({
        "installed": [
            {"provider": "claude", "found": true,
             "install": {"command": "install claude", "url": "https://example.com/claude"}},
            {"provider": "codex", "found": codex,
             "install": {"command": "install codex", "url": "https://example.com/codex"}},
        ],
        "readiness": {"state": readiness},
    })
}

fn opened(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Terminal(Term::Open { agent, .. }) => Some(agent),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_missing_cli_is_installed_only_on_a_click_and_looked_for_again_after(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1000.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Setup, window, cx);
        })
    });
    visual.run_until_parked();
    request_state(
        &workspace,
        &mut visual,
        setup(false),
        1,
        answer(false, "unchecked"),
    );
    assert!(visual.debug_bounds("setup-command-codex").is_some());
    assert!(
        visual.debug_bounds("setup-command-claude").is_none(),
        "nothing to install"
    );
    assert!(opened(&mut commands).is_empty(), "nothing runs by itself");

    click(&mut visual, "setup-copy-codex");
    assert_eq!(
        visual.read_from_clipboard().and_then(|c| c.text()),
        Some("install codex".into())
    );
    assert!(opened(&mut commands).is_empty());

    click(&mut visual, "setup-run-codex");
    assert_eq!(opened(&mut commands), ["setup:install:codex"]);
    workspace.read_with(&visual, |this, _| {
        assert!(this.terminal_popout().is_some(), "it has its own window")
    });

    // The installer ended: what is installed is read again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.sessions.terminals.insert(
                "setup:install:codex".into(),
                term::Terminal {
                    status: term::Status::Exited,
                    ..Default::default()
                },
            );
            this.update_view(Arc::new(view), window, cx);
        })
    });
    let rechecks = effects(&mut commands)
        .into_iter()
        .filter(|c| asks(c, false))
        .count();
    assert_eq!(rechecks, 1);
}

#[gpui::test]
fn sign_in_is_offered_when_the_check_says_so_for_codex_too(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1000.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Setup, window, cx);
        })
    });
    visual.run_until_parked();
    request_state(
        &workspace,
        &mut visual,
        setup(true),
        1,
        answer(true, "signed-in"),
    );
    assert!(visual.debug_bounds("setup-sign-in-codex").is_none());
    request_state(
        &workspace,
        &mut visual,
        setup(true),
        2,
        answer(true, "unauthenticated"),
    );
    effects(&mut commands);
    click(&mut visual, "setup-sign-in-codex");
    assert_eq!(opened(&mut commands), ["setup:sign-in:codex"]);
    // Its window closed: the check runs again to see whether it took.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.close_terminal_popout(cx);
            let view = this.view.clone();
            this.update_view(view, window, cx);
        })
    });
    assert!(effects(&mut commands).iter().any(|c| asks(c, true)));
}

#[gpui::test]
fn a_start_that_finds_no_cli_leads_to_provider_setup(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let failed = |visual: &mut VisualTestContext, error: &str| {
        let error = error.to_owned();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.show_new_session(window, cx);
                this.spawn_error = error;
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    failed(&mut visual, "Choose another folder");
    assert!(visual.debug_bounds("launch-error-setup").is_none());
    failed(
        &mut visual,
        "Codex isn't installed where Workspacer can find it: no `codex` on its PATH.",
    );
    click(&mut visual, "launch-error-setup");
    workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Setup));
}

#[gpui::test]
fn with_only_codex_installed_new_sessions_start_with_codex(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let with = |claude: bool| {
        let mut view = state("a");
        view.launch.installed = [("claude".into(), claude), ("codex".into(), true)].into();
        Arc::new(view)
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            // The form was opened before the hub said what is installed.
            this.show_new_session(window, cx);
            assert_eq!(this.provider, Provider::Claude, "nothing known yet");
            this.update_view(with(false), window, cx);
            assert_eq!(this.provider, Provider::Codex);
            // Picked on the form, Claude stays there.
            this.choose_provider(Provider::Claude, window, cx);
            this.update_view(with(false), window, cx);
            assert_eq!(this.provider, Provider::Claude);
            // Chosen in Settings, it stays for every new session.
            this.settings.choose_default_provider(Provider::Claude);
            this.new_session = false;
            this.show_new_session(window, cx);
            assert_eq!(this.provider, Provider::Claude);
        })
    });
}
