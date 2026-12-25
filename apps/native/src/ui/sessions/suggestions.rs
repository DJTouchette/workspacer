//! The next prompt Claude suggests, as faint text in the empty composer
//! (`sessions.promptSuggestions`, off unless switched on). Tab puts it in the
//! composer; typing dismisses it for good; it is never sent by itself, and the
//! hub's row drops it when the next turn begins. What became of each one is
//! counted on this device, without its words.
use super::*;
use wks_native::sessions::provider_status::PromptSuggestion;

/// The composer's text while there is nothing to suggest.
pub(in crate::ui) const COMPOSER_PLACEHOLDER: &str = "Ask anything, or describe a task…";

/// The suggestions this window has shown and settled, by session.
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct Suggestions {
    /// Shown, and neither used nor dismissed yet: session → suggestion id.
    shown: std::collections::BTreeMap<String, String>,
    /// The last one of each session that was used or dismissed: it is not
    /// offered again.
    settled: std::collections::BTreeMap<String, String>,
    /// What the composer's placeholder says now, when it is a suggestion.
    pub(in crate::ui) placeholder: Option<String>,
}

impl Workspace {
    /// The suggestion the empty composer shows, if any.
    pub(in crate::ui) fn offered_suggestion(&self, cx: &App) -> Option<&PromptSuggestion> {
        if self.new_session
            || self.composer_held()
            || self.composer_busy()
            || !self.view.shell.connected
            || !self.hub_value().is_some_and(|hub| hub.prompt_suggestions)
            || !self.composer.read(cx).value().is_empty()
        {
            return None;
        }
        let session = self.selected_session()?;
        if session.stopped() || session.read_only_notice().is_some() {
            return None;
        }
        let offered = session.status.prompt_suggestion.as_ref()?;
        let settled = self.extras.suggestions.settled.get(session.id.as_str());
        (settled != Some(&offered.id)).then_some(offered)
    }

    /// Keep the composer's faint text on what is offered now, and count the
    /// shown ones that went away unused. Runs before each draw.
    pub(in crate::ui) fn sync_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offered = self.offered_suggestion(cx).cloned();
        // The next turn began, or another suggestion took its place.
        let gone: Vec<String> = self
            .extras
            .suggestions
            .shown
            .iter()
            .filter(|(session, id)| {
                self.view.sessions.roster.iter().any(|row| {
                    row.id.as_str() == session.as_str()
                        && row.status.prompt_suggestion.as_ref().map(|s| &s.id) != Some(*id)
                })
            })
            .map(|(session, _)| session.clone())
            .collect();
        for session in gone {
            self.settle_suggestion(&session, false, cx);
        }
        if let Some(offered) = &offered
            && self.screen == Screen::Conversation
            && let Some(session) = self.view.sessions.selected.as_ref()
        {
            self.extras
                .suggestions
                .shown
                .insert(session.to_string(), offered.id.clone());
        }
        let text = offered.map(|s| s.text);
        // While something is typed the placeholder is out of sight anyway.
        if self.extras.suggestions.placeholder != text {
            let shown = text
                .clone()
                .unwrap_or_else(|| COMPOSER_PLACEHOLDER.to_owned());
            self.composer
                .update(cx, |input, cx| input.set_placeholder(shown, window, cx));
            self.extras.suggestions.placeholder = text;
        }
    }

    /// A shown suggestion was used or passed over: counted once, and not
    /// offered again.
    fn settle_suggestion(&mut self, session: &str, used: bool, cx: &mut Context<Self>) {
        let suggestions = &mut self.extras.suggestions;
        let Some(id) = suggestions.shown.remove(session) else {
            return;
        };
        suggestions.settled.insert(session.to_owned(), id);
        if used {
            self.settings.suggestions_used += 1;
        } else {
            self.settings.suggestions_ignored += 1;
        }
        self.save_settings(cx);
        cx.notify();
    }

    /// Something was put in the composer: the suggestion it covers is over.
    pub(in crate::ui) fn dismiss_suggestion_on_typing(&mut self, cx: &mut Context<Self>) {
        if self.composer.read(cx).value().is_empty() {
            return;
        }
        if let Some(session) = self.view.sessions.selected.as_ref().map(|s| s.to_string()) {
            self.settle_suggestion(&session, false, cx);
        }
    }

    /// Tab in the empty composer: the suggestion becomes the draft, to edit
    /// or send. Says whether there was one.
    pub(in crate::ui) fn accept_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(offered) = self.offered_suggestion(cx).cloned() else {
            return false;
        };
        let Some(session) = self.view.sessions.selected.as_ref().map(|s| s.to_string()) else {
            return false;
        };
        self.extras
            .suggestions
            .shown
            .insert(session.clone(), offered.id);
        self.settle_suggestion(&session, true, cx);
        // Inserted, so the cursor ends after it (`set_value` leaves it at
        // the start).
        self.composer
            .update(cx, |input, cx| input.insert(offered.text, window, cx));
        true
    }

    /// Settings: how the suggestions shown on this device fared.
    pub(in crate::ui) fn suggestion_tally(&self) -> Option<String> {
        let (used, ignored) = (
            self.settings.suggestions_used,
            self.settings.suggestions_ignored,
        );
        let shown = used + ignored;
        (shown > 0).then(|| {
            format!(
                "Used {used} of {shown} on this device ({}%).",
                used * 100 / shown
            )
        })
    }
}
