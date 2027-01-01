//! Provider CLI releases: a newer release shows in the sidebar and on the
//! provider's Settings tab, and leads to its Update.
use super::*;
use wks_native::launch::state::CliRelease;
use wks_native::requests::{ContextRequest, LaunchRequest, RequestState};

fn with_reply(number: u64, request: LaunchRequest, value: serde_json::Value) -> Arc<View> {
    let mut next = state("a");
    next.put_request(RequestState {
        number,
        request: ContextRequest::Launch(request),
        loading: false,
        value: Arc::new(value),
        error: None,
    });
    Arc::new(next)
}

#[gpui::test]
fn a_newer_cli_release_shows_in_the_sidebar_and_leads_to_its_update(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("cli-update-pill").is_none(),
        "nothing known, nothing said"
    );

    // Codex is current; Claude is behind on its own (stable) channel.
    let rows = serde_json::json!([
        {"provider":"claude","installed":"2.1.340","latest":"2.1.345","channel":"stable","error":null},
        {"provider":"codex","installed":"0.178.0","latest":"0.178.0","channel":"latest","error":null}
    ]);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(with_reply(1, LaunchRequest::CliReleases, rows), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("cli-update-pill").is_some());
    workspace.read_with(&visual, |this, _| {
        let (provider, label, tip) = this.cli_release_pill().unwrap();
        assert_eq!((provider.as_str(), label), ("claude", "Claude CLI"));
        assert!(tip.contains("2.1.345") && tip.contains("2.1.340"), "{tip}");
    });
    while commands.try_effect().is_ok() {}
    // It takes the keyboard, as every control does, and Enter opens it.
    let pill = visual.debug_bounds("cli-update-pill").unwrap().center();
    let none = gpui::Modifiers::default();
    visual.simulate_mouse_down(pill, gpui::MouseButton::Left, none);
    visual.simulate_mouse_up(
        gpui::point(px(900.), px(300.)),
        gpui::MouseButton::Left,
        none,
    );
    press(&mut visual, "enter");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Settings);
        assert_eq!(this.settings_section, settings::SettingsSection::Providers);
        assert_eq!(this.settings_agents_tab, settings::AgentsTab::Claude);
    });
    assert!(
        visual.debug_bounds("harness-update-claude").is_some(),
        "Update is in view"
    );

    // Settings says so beside the version; a CLI that has since updated
    // itself past the check is not called behind.
    let release = |latest: &str| CliRelease {
        provider: "claude".into(),
        installed: Some("2.1.340".into()),
        latest: Some(latest.into()),
        channel: "stable".into(),
        error: None,
    };
    let (line, _) =
        Workspace::version_line("2.1.340", "native installer", Some(&release("2.1.345")));
    assert_eq!(
        line,
        "Version 2.1.340 · installed via native installer. 2.1.345 is available on the stable channel; sessions already running keep 2.1.340 until they restart."
    );
    let (line, _) =
        Workspace::version_line("2.1.346", "native installer", Some(&release("2.1.345")));
    assert!(line.ends_with("Up to date."), "{line}");
    let (line, _) = Workspace::version_line("2.1.340", "npm global", None);
    assert_eq!(line, "Version 2.1.340 · installed via npm global.");

    // A finished update asks again, so the pill goes once it is current.
    while commands.try_effect().is_ok() {}
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                with_reply(
                    2,
                    LaunchRequest::ProviderCliUpdate {
                        provider: "claude".into(),
                    },
                    serde_json::json!({"before":"2.1.340","after":"2.1.345"}),
                ),
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    let asked = std::iter::from_fn(|| commands.try_effect().ok()).any(|c| {
        matches!(
            c,
            Command::Request(ContextRequest::Launch(LaunchRequest::CliReleases))
        )
    });
    assert!(asked, "a finished update checks the release again");
}

#[gpui::test]
fn no_pill_without_a_newer_release_or_with_a_failed_check(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let rows = serde_json::json!([
        {"provider":"claude","installed":"2.1.351","latest":"2.1.351","channel":"latest","error":null},
        {"provider":"codex","installed":"0.170.0","latest":null,"channel":"latest","error":"offline"}
    ]);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(with_reply(1, LaunchRequest::CliReleases, rows), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("cli-update-pill").is_none());
    workspace.read_with(&visual, |this, _| {
        assert!(this.cli_release_pill().is_none())
    });
}
