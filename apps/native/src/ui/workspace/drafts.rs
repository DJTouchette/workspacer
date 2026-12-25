//! What the user typed in one box that serves many subjects (a folder's
//! commit message, a pull request's comment): each subject keeps its own text
//! while another is on screen, and until it was really sent.
use gpui::{App, Entity, Window};
use gpui_component::input::InputState;
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::ui) struct Drafts {
    /// The subject whose text is in the box.
    bound: String,
    kept: HashMap<String, String>,
}

impl Drafts {
    /// Show `subject`'s text in `input`, putting away what is there for
    /// another.
    pub fn bind(
        &mut self,
        subject: &str,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.bound == subject {
            return;
        }
        let typed = input.read(cx).value().to_string();
        let was = std::mem::replace(&mut self.bound, subject.to_owned());
        // Typed before any subject was known: it was meant for this one.
        if was.is_empty() && !typed.is_empty() {
            return;
        }
        if !typed.is_empty() {
            self.kept.insert(was, typed);
        }
        let text = self.kept.remove(subject).unwrap_or_default();
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// `body` was sent for `subject`: forget it, unless the user has since
    /// written something else there. Whether it was forgotten.
    pub fn sent(
        &mut self,
        subject: &str,
        body: &str,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.bound == subject {
            let same = input.read(cx).value().trim() == body.trim();
            if same {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            return same;
        }
        let same = self
            .kept
            .get(subject)
            .is_some_and(|text| text.trim() == body.trim());
        if same {
            self.kept.remove(subject);
        }
        same
    }
}
