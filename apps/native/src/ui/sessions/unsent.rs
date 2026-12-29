//! What is typed and not sent, by session, for every chat of the window. A
//! session's words are the same whichever chat shows it, and the window
//! alone writes them to disk ([`super::kept_drafts`]).
//!
//! With one chat, the shown session's text is in its composer, and what is
//! here for it is from before it was shown. With several, each keeps its own
//! here as it changes ([`Workspace::mirror_unsent`]). A session is shown in
//! one chat at a time.
use super::*;
use crate::ui::conversation::chat_window;
use crate::ui::sessions::attachments::DraftAttachments;
use crate::ui::sessions::sent::SentDraft;
use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;
use wks_native::sessions::kept_drafts::Drafts;
use wks_native::workspace::references::Choice;

#[derive(Default)]
pub(in crate::ui) struct Unsent {
    pub drafts: HashMap<String, String>,
    /// Passages quoted above each draft.
    pub quotes: HashMap<String, Vec<String>>,
    /// The review comments that go with each session's next message, by id.
    pub comments: HashMap<String, Vec<String>>,
    /// Uploaded attachments waiting to be sent, by session.
    pub attachments: HashMap<String, DraftAttachments>,
    /// Uploaded size by hub path, from each `files.upload` result: decides
    /// whether an image is small enough to send as real image input.
    pub attachment_sizes: HashMap<String, u64>,
    /// The name each uploaded file had, by hub path.
    pub attachment_names: HashMap<String, String>,
    /// Why files could not be attached to a session's draft, said beside it.
    pub attach_refusals: HashMap<String, Vec<String>>,
    /// References picked into each session's draft (shown as icon chips above
    /// the composer).
    pub picked: HashMap<String, Vec<Choice>>,
    /// Answers of cards that are not on screen now, given back when they are.
    pub answers: Drafts,
    /// Each session's draft out as a send, until its receipt. Here, so that
    /// a chat which shows the session meanwhile does not send it again.
    pub sent_drafts: HashMap<String, SentDraft>,
    /// What each chat's resume is taking to the hub, with its session: it is
    /// not written down without its text.
    pub leaving: HashMap<gpui::EntityId, (String, Leaving)>,
}

/// The quotes and the files (by hub path) that go with a message.
pub(in crate::ui) struct Leaving {
    pub quotes: Vec<String>,
    pub files: Vec<String>,
}

impl Leaving {
    pub fn of(sent: &SentDraft) -> Self {
        let files = sent.attachments.iter();
        Self {
            quotes: sent.quotes.clone(),
            files: files.map(|(_, path)| path.clone()).collect(),
        }
    }
}

pub(in crate::ui) type Store = Rc<RefCell<Unsent>>;

impl Unsent {
    /// All that was held for `from` goes to `to`, its quotes first; the text
    /// and the comments themselves are the caller's.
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
        if let Some(ids) = self.comments.remove(from) {
            self.comments.entry(to.to_owned()).or_default().extend(ids);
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

    /// Whether other chats are open in this window: then the store follows
    /// every composer as it changes, so no chat has to ask another, and the
    /// order in which they close does not matter.
    pub(in crate::ui) fn beside_others(&self) -> bool {
        !self.owns_window() || !self.side_chats.is_empty()
    }

    /// `session` is shown in this chat, on the screen: its text is in this
    /// composer. A resting chat's is not; another may show the session.
    pub(in crate::ui) fn writes_to(&self, session: &str) -> bool {
        !self.resting && self.view.is_selected(session)
    }

    /// Put the composer's text away under its session, unless it is there
    /// since this chat last did: another chat may have written on.
    pub(in crate::ui) fn put_draft_away(&mut self, cx: &App) {
        let Some(id) = self.view.sessions.selected.as_ref() else {
            return;
        };
        if self.resting {
            return;
        }
        let now = (id.to_string(), self.composer.read(cx).value().to_string());
        if self.extras.put_away.as_ref() != Some(&now) {
            let (id, text) = now.clone();
            self.unsent_mut().drafts.insert(id, text);
            self.extras.put_away = Some(now);
        }
    }

    /// This chat leaves its session: what is typed for it stays for whoever
    /// shows it next. The answers on its cards are let go of too when that
    /// can be another chat, which would else find them overwritten by the
    /// ones still held here.
    pub(in crate::ui) fn leave_unsent(&mut self, cx: &App) {
        self.put_draft_away(cx);
        self.extras.put_away = None;
        if self.beside_others() {
            self.stash_answers(cx);
            self.drop_async_drafts(None);
        }
    }

    /// Everything here goes in the store, now and as it changes.
    pub(in crate::ui) fn mirror_unsent(&mut self, cx: &mut Context<Self>) {
        self.stash_answers(cx);
        self.put_draft_away(cx);
        let out = self.extras.resume_out.as_ref();
        let out = out.map(|(id, sent)| (id.clone(), Leaving::of(sent)));
        let mut unsent = self.unsent_mut();
        match out {
            Some(out) => unsent.leaving.insert(cx.entity_id(), out),
            None => unsent.leaving.remove(&cx.entity_id()),
        };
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

    /// What is held for `session` changed here, where it is not shown: a
    /// chat that shows it draws it again. `words` is its text before and
    /// after, when that changed: a composer that still holds the old follows.
    pub(in crate::ui) fn unsent_changed(
        &mut self,
        session: &str,
        words: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (subject, told) = (session.to_owned(), words.clone());
        if self.tell_window(window, cx, move |this, window, cx| {
            this.follow_unsent(&subject, told.as_ref(), window, cx);
            this.unsent_changed(&subject, told, window, cx);
        }) {
            return;
        }
        for chat in self.side_chats.iter().filter_map(|chat| chat.upgrade()) {
            let (session, words) = (session.to_owned(), words.clone());
            chat_window::in_its_window(&chat.clone(), window, cx, move |window, cx| {
                chat.update(cx, |chat, cx| {
                    chat.follow_unsent(&session, words.as_ref(), window, cx)
                })
            });
        }
    }

    fn follow_unsent(
        &mut self,
        session: &str,
        words: Option<&(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.writes_to(session) {
            return;
        }
        // Its review comments are each chat's own copy of one file.
        self.sync_review_comments();
        if let Some((old, new)) = words
            && self.composer.read(cx).value().as_ref() == old
        {
            let text = new.clone();
            self.composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        cx.notify();
    }
}
