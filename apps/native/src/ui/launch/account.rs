//! The New session form's account choice: which of the hub's Claude launch
//! profiles this one session signs in with. Offered when there are two or
//! more, starting on the default one, and for this launch only: the default
//! itself is changed in Settings. A resume has none, since a conversation
//! lives in the account it ran on.
use super::*;

impl Workspace {
    /// The launch profile a fresh Claude launch from the form names.
    pub(in crate::ui) fn launch_profile_id(&self) -> Option<String> {
        self.extras.profiles.launch_profile_id()
    }

    /// The account whose models the page lists (`CatalogKey::agent`): the
    /// form's, or on a session's own pages (change model, handoff) its.
    pub(in crate::ui) fn launch_account(&self) -> String {
        let profile = if self.new_session {
            self.launch_profile_id()
        } else {
            self.selected_session().map(|s| s.profile_id.clone())
        };
        self.extras
            .profiles
            .catalog_account(&profile.unwrap_or_default())
    }

    fn pick_launch_account(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.launch_busy() || self.launch_profile_id().as_ref() == Some(&id) {
            return;
        }
        self.extras.profiles.launch = Some(id);
        // The other account's models, with the choice kept if it has it.
        self.load_models(false, cx);
        self.sync_models(window, cx);
        cx.notify();
    }

    pub(super) fn render_launch_account(&self, busy: bool, cx: &mut Context<Self>) -> Option<Div> {
        if self.provider != Provider::Claude
            || self.extras.resume.is_some()
            || self.queued_launch().is_some()
        {
            return None;
        }
        let profiles = self.extras.profiles.profiles.clone()?;
        if profiles.0.len() < 2 {
            return None;
        }
        let p = self.palette();
        let options = profiles
            .0
            .iter()
            .map(|profile| (profile.id.clone(), profile.name.clone()))
            .collect();
        Some(
            div()
                .debug_selector(|| "launch-account".into())
                .w_full()
                .max_w(px(PANEL_WIDTH))
                .px_3()
                .py_2()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_size(px(chrome::scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if busy { p.disabled } else { p.text }))
                        .child("Account"),
                )
                .child(self.segmented_enabled(
                    "launch-account",
                    options,
                    self.launch_profile_id().unwrap_or_default(),
                    !busy,
                    Self::pick_launch_account,
                    cx,
                )),
        )
    }
}
