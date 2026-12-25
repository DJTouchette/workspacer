//! Claude's suggested next prompt: faint text in the empty composer that Tab
//! takes and typing dismisses, offered only while the hub's setting is on.
use super::super::sessions::suggestions::COMPOSER_PLACEHOLDER;
use super::*;
use wks_native::sessions::provider_status::PromptSuggestion;
use wks_native::shell::hub_settings::HubSettings;

/// Session "a" at rest, with Claude's suggestion `id` when there is one.
fn suggesting(id: Option<&str>) -> View {
    let mut next = state("a");
    Arc::make_mut(&mut next.sessions.roster)[0]
        .status
        .prompt_suggestion = id.map(|id| PromptSuggestion {
        id: id.into(),
        text: format!("Run the tests ({id})"),
    });
    next
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, next: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(next), window, cx))
    });
    visual.run_until_parked();
}

fn turned(on: bool, workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = None;
            this.extras.hub_settings = Some(Arc::new(HubSettings {
                prompt_suggestions: on,
                ..Default::default()
            }));
            cx.notify();
        })
    });
    visual.run_until_parked();
}

/// The composer's faint text, its draft, and the (used, ignored) counts.
fn composer(
    workspace: &Entity<Workspace>,
    visual: &VisualTestContext,
) -> (String, String, (u64, u64)) {
    workspace.read_with(visual, |this, cx| {
        let input = this.composer.read(cx);
        (
            this.extras
                .suggestions
                .placeholder
                .clone()
                .unwrap_or_else(|| COMPOSER_PLACEHOLDER.into()),
            input.value().to_string(),
            (
                this.settings.suggestions_used,
                this.settings.suggestions_ignored,
            ),
        )
    })
}

fn sends(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> usize {
    effects(commands)
        .into_iter()
        .filter(|command| matches!(command, Command::Act { .. }))
        .count()
}

#[gpui::test]
fn tab_puts_the_suggestion_in_the_composer_without_sending_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    turned(true, &workspace, &mut visual);
    show(&workspace, &mut visual, suggesting(Some("s1")));
    assert_eq!(
        composer(&workspace, &visual),
        ("Run the tests (s1)".into(), String::new(), (0, 0))
    );
    // Tab takes it only in the composer, and only then does the hint say so.
    assert!(visual.debug_bounds("composer-suggestion-hint").is_none());
    visual.simulate_keystrokes("ctrl-l");
    visual.run_until_parked();
    assert!(visual.debug_bounds("composer-suggestion-hint").is_some());
    // Earlier frames' bounds are kept otherwise.
    visual.update(|window, _| window.clear_debug_bounds());
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let (_, draft, counts) = composer(&workspace, &visual);
    assert_eq!((draft.as_str(), counts), ("Run the tests (s1)", (1, 0)));
    assert!(visual.debug_bounds("chat-composer").is_some(), "redrawn");
    assert!(visual.debug_bounds("composer-suggestion-hint").is_none());
    // The cursor is after it, ready to add to.
    visual.simulate_input(" now");
    assert_eq!(composer(&workspace, &visual).1, "Run the tests (s1) now");
    assert_eq!(sends(&mut commands), 0, "nothing is sent by itself");

    // Used once: clearing the draft does not offer or count it again.
    visual.simulate_keystrokes("secondary-a backspace");
    visual.run_until_parked();
    assert_eq!(
        composer(&workspace, &visual),
        (COMPOSER_PLACEHOLDER.into(), String::new(), (1, 0))
    );
}

#[gpui::test]
fn typing_or_the_next_turn_passes_a_suggestion_over(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    turned(true, &workspace, &mut visual);
    show(&workspace, &mut visual, suggesting(Some("s1")));
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("x");
    visual.simulate_keystrokes("backspace");
    visual.run_until_parked();
    assert_eq!(
        composer(&workspace, &visual),
        (COMPOSER_PLACEHOLDER.into(), String::new(), (0, 1))
    );

    // The next one is offered; the turn that starts without it takes it back.
    show(&workspace, &mut visual, suggesting(Some("s2")));
    assert_eq!(composer(&workspace, &visual).0, "Run the tests (s2)");
    show(&workspace, &mut visual, suggesting(None));
    assert_eq!(
        composer(&workspace, &visual),
        (COMPOSER_PLACEHOLDER.into(), String::new(), (0, 2))
    );
}

#[gpui::test]
fn nothing_is_offered_over_a_draft_or_while_switched_off(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    turned(false, &workspace, &mut visual);
    show(&workspace, &mut visual, suggesting(Some("s1")));
    assert_eq!(
        composer(&workspace, &visual),
        (COMPOSER_PLACEHOLDER.into(), String::new(), (0, 0))
    );
    assert!(visual.debug_bounds("composer-suggestion-hint").is_none());

    // A draft already there is untouched, and Tab does not replace it.
    show(&workspace, &mut visual, suggesting(None));
    turned(true, &workspace, &mut visual);
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("mine");
    show(&workspace, &mut visual, suggesting(Some("s2")));
    assert!(visual.debug_bounds("composer-suggestion-hint").is_none());
    visual.simulate_keystrokes("tab");
    let (_, draft, counts) = composer(&workspace, &visual);
    assert!(draft.trim() == "mine", "{draft:?}");
    assert_eq!(counts, (0, 0), "one never shown is not counted");

    // Another session's composer shows its own, not this one's.
    let mut other = suggesting(Some("s2"));
    other.sessions.selected = Some("b".into());
    show(&workspace, &mut visual, other);
    assert_eq!(composer(&workspace, &visual).0, COMPOSER_PLACEHOLDER);
}

#[gpui::test]
fn the_settings_switch_turns_suggestions_on_for_the_hub(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    turned(false, &workspace, &mut visual);
    let view = state("a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Chat, cx);
        })
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);
    click(&mut visual, "prompt-suggestions-switch");
    let sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                set: Some(change),
            })) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pointer, "/sessions/promptSuggestions");
    assert_eq!(sent[0].value, true);
}
