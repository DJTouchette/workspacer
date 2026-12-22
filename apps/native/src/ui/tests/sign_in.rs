//! Launch profiles: a new profile shares the default's assets unless told
//! not to, and signs in through a terminal window of its own that ends with
//! that window.
use super::*;
use wks_native::sessions::terminal::Command as Term;
use wks_native::shell::launch_profiles::{Profile, ProfileChange, Profiles, ShareOutcome};

fn profiles(ids: &[&str]) -> Option<Arc<Profiles>> {
    Some(Arc::new(Profiles(
        ids.iter()
            .map(|id| Profile {
                id: (*id).into(),
                name: if *id == "default" { "Default" } else { "Work" }.into(),
                is_default: *id == "default",
                ..Default::default()
            })
            .collect(),
        ShareOutcome::default(),
    )))
}

#[gpui::test]
fn a_new_profile_shares_by_default_and_opens_its_sign_in_terminal(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
            this.extras.profiles.profiles = profiles(&["default"]);
            this.toggle_new_profile(window, cx);
            assert!(this.extras.profiles.adding);
            assert!(this.extras.profiles.share, "sharing is the default answer");
            let name = this.extras.profiles.new_name.clone();
            name.update(cx, |input, cx| input.set_value("Work", window, cx));
        });
    });
    visual.run_until_parked();
    while commands.try_effect().is_ok() {}
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.create_profile(cx)));
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_effect() {
        sent.push(command);
    }
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Shell(ShellRequest::ClaudeProfiles {
                change: Some(ProfileChange::Add { name, config_dir, share_assets: true })
            })) if name == "Work" && config_dir == "~/.claude-work"
        )),
        "expected command not sent ({} sent)",
        sent.len()
    );

    // The hub lists it: its sign-in terminal opens in a window of its own.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // As a Windows hub without Developer Mode answers.
            let mut listed = (*profiles(&["default", "w1"]).unwrap()).clone();
            listed.1.copied = vec!["CLAUDE.md".into(), "settings.json".into()];
            this.adopt_profiles(Some(Arc::new(listed)), window, cx)
        })
    });
    visual.run_until_parked();
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_effect() {
        sent.push(command);
    }
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Terminal(Term::Open { agent, cwd, .. }) if agent == "sign-in:w1" && cwd.is_empty()
        )),
        "expected command not sent ({} sent)",
        sent.len()
    );
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            assert!(
                this.terminal_popout().is_some(),
                "the sign-in window opened"
            );
            assert_eq!(this.extras.profiles.selected, "w1");
            assert!(
                this.extras
                    .profiles
                    .share_note
                    .starts_with("CLAUDE.md and settings.json were copied, not linked"),
                "the copied files are named"
            );
        })
    });

    // Closing the window ends the sign-in instead of leaving it running.
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.close_terminal_popout(cx)));
    visual.run_until_parked();
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_effect() {
        sent.push(command);
    }
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Terminal(Term::Close { agent }) if agent == "sign-in:w1"
        )),
        "expected command not sent ({} sent)",
        sent.len()
    );
}

/// A sign-in waits only for the profile this window asked for: a failed add
/// clears it, and another client's new profile never opens one here.
#[gpui::test]
fn only_the_requested_profile_opens_a_sign_in(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let opened = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        let mut any = false;
        while let Ok(command) = commands.try_effect() {
            any |= matches!(command, Command::Terminal(Term::Open { .. }));
        }
        any
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
            this.extras.profiles.profiles = profiles(&["default"]);
            this.toggle_new_profile(window, cx);
            let name = this.extras.profiles.new_name.clone();
            name.update(cx, |input, cx| input.set_value("Work", window, cx));
            this.create_profile(cx);
            // The hub refused it.
            this.profiles_change_failed();
            // Later another client adds a "Work" of its own.
            this.adopt_profiles(profiles(&["default", "w1"]), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(!opened(&mut commands), "a failed add opens nothing later");

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.profiles.profiles = profiles(&["default"]);
            this.toggle_new_profile(window, cx);
            let name = this.extras.profiles.new_name.clone();
            name.update(cx, |input, cx| input.set_value("Laptop", window, cx));
            this.create_profile(cx);
            // Pending "Laptop", but the new row that appears is "Work".
            this.adopt_profiles(profiles(&["default", "w2"]), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        !opened(&mut commands),
        "another profile's add opens nothing"
    );
}

/// Settings → Providers → Claude with a profile loaded draws the empty
/// "arguments" field, whose placeholder has two lines. Each line was shaped
/// with the whole placeholder's text run, which aborted the app on Windows;
/// the test text system asserts that a run never outlasts its line.
#[gpui::test]
fn the_claude_tab_draws_a_profile_with_a_two_line_placeholder(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(3600.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
            this.adopt_profiles(profiles(&["default"]), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.settings_section = settings::SettingsSection::Providers;
        })
    });
    visual.run_until_parked();
    click(&mut visual, "agents-tab-claude");
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-profile-raw").is_some());
}
