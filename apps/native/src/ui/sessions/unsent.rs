//! What is typed and not sent, by session, for every chat of the window. A
//! session's words are the same whichever chat shows it, and the window
//! alone writes them to disk ([`super::kept_drafts`]).
//!
//! The session a chat shows has its text in that chat's composer; what is
//! here for it is from before it was shown.
use super::*;
use crate::ui::sessions::attachments::DraftAttachments;
use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;
use wks_native::sessions::kept_drafts::Drafts;
use wks_native::workspace::references::Choice;

#[derive(Default)]
pub(in crate::ui) struct Unsent {
    pub drafts: HashMap<String, String>,
    /// Passages quoted above each draft.
    pub quotes: HashMap<String, Vec<String>>,
    /// Uploaded attachments waiting to be sent, by session.
    pub attachments: HashMap<String, DraftAttachments>,
    /// Uploaded size by hub path, from each `files.upload` result: decides
    /// whether an image is small enough to send as real image input.
    pub attachment_sizes: HashMap<String, u64>,
    /// References picked into each session's draft (shown as icon chips above
    /// the composer).
    pub picked: HashMap<String, Vec<Choice>>,
    /// Answers of cards that are not on screen now, given back when they are.
    pub answers: Drafts,
}

pub(in crate::ui) type Store = Rc<RefCell<Unsent>>;

impl Unsent {
    /// All that was held for `from` goes to `to`, its quotes first; the text
    /// is the caller's.
    pub fn carry(&mut self, from: &str, to: &str) {
        if let Some(files) = self.attachments.remove(from) {
            let kept = self.attachments.entry(to.to_owned()).or_default();
            kept.extend(files);
        }
        if let Some(mut quotes) = self.quotes.remove(from) {
            let kept = self.quotes.entry(to.to_owned()).or_default();
            kept.retain(|quote| !quotes.contains(quote));
            quotes.append(kept);
            *kept = quotes;
        }
    }
}

impl Workspace {
    /// Held for one statement at a time: other chats read it too, and so do
    /// most methods here.
    pub(in crate::ui) fn unsent(&self) -> Ref<'_, Unsent> {
        self.unsent.borrow()
    }

    pub(in crate::ui) fn unsent_mut(&self) -> RefMut<'_, Unsent> {
        self.unsent.borrow_mut()
    }

    /// Put a side chat's text away, for whoever shows its session next.
    pub(in crate::ui) fn put_draft_away(&self, cx: &App) {
        if let Some(id) = &self.view.sessions.selected {
            let text = self.composer.read(cx).value().to_string();
            self.unsent_mut().drafts.insert(id.to_string(), text);
        }
    }

    /// Show what was typed for the session a new chat opens on.
    pub(in crate::ui) fn take_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.view.sessions.selected.as_ref();
        let text = selected.and_then(|id| self.unsent().drafts.get(id.as_str()).cloned());
        if let Some(text) = text.filter(|_| self.composer.read(cx).value().is_empty()) {
            self.composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// `session`'s draft, not shown here, went from `old` to `new` (a send
    /// this chat made was answered): a chat that shows it now and still
    /// holds `old` follows.
    pub(in crate::ui) fn draft_changed(
        &mut self,
        session: &str,
        old: String,
        new: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subject = session.to_owned();
        let (before, after) = (old.clone(), new.clone());
        if self.ask_window(window, cx, move |this, window, cx| {
            this.follow_draft(&subject, &before, &after, window, cx);
            this.draft_changed(&subject, before, after, window, cx);
        }) {
            return;
        }
        for chat in self.side_chats.iter().filter_map(|chat| chat.upgrade()) {
            let (session, old, new) = (session.to_owned(), old.clone(), new.clone());
            window.defer(cx, move |window, cx| {
                chat.update(cx, |chat, cx| {
                    chat.follow_draft(&session, &old, &new, window, cx)
                })
            });
        }
    }

    fn follow_draft(
        &mut self,
        session: &str,
        old: &str,
        new: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view.is_selected(session) && self.composer.read(cx).value().as_ref() == old {
            let text = new.to_owned();
            self.composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }
}
