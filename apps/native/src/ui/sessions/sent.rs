//! A draft on its way: what the composer held when a message went out as a
//! send or a resume, and what has become of it since. One record per
//! session, so nothing here ever reads back from the text alone what was
//! sent and what was typed.
use super::*;
use crate::ui::sessions::attachments::DraftAttachments;
use wks_native::workspace::{
    line_comments::LineComment,
    references::{Choice, draft_contains_ref},
};

#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct SentDraft {
    /// The chat that sent it, and hears what became of it.
    pub by: Option<gpui::EntityId>,
    /// What the composer held when it went out.
    pub draft: String,
    /// The message made of it (its quotes and attachment markers first), as
    /// its receipt names it.
    pub message: String,
    /// The composer's text while it still holds the draft with only things
    /// added after it ([`Self::edited`]); `None` once the draft was cleared,
    /// cut into or replaced.
    shown: Option<String>,
    /// The attachments, review comments, quotes and references it carried.
    pub attachments: DraftAttachments,
    pub comments: Vec<LineComment>,
    pub quotes: Vec<String>,
    pub refs: Vec<Choice>,
}

impl SentDraft {
    /// `draft` as the composer still shows it.
    pub(in crate::ui) fn new(draft: String, message: String) -> Self {
        Self {
            shown: Some(draft.clone()),
            draft,
            message,
            ..Default::default()
        }
    }

    /// It carried nothing to give back: no words, attachments, comments,
    /// quotes or references.
    pub(in crate::ui) fn is_empty(&self) -> bool {
        self.draft.is_empty()
            && self.attachments.is_empty()
            && self.comments.is_empty()
            && self.quotes.is_empty()
            && self.refs.is_empty()
    }

    /// The draft left the composer: whatever it holds now is new.
    pub(in crate::ui) fn cleared(mut self) -> Self {
        self.shown = None;
        self
    }

    /// The composer (or the saved draft put back in it) reads `text` after
    /// a change that began at `from` (UTF-16, where the caret or the
    /// selection started). Only what goes in after the draft adds to it:
    /// "go" pasted over with "google it" reads like an addition and is none.
    fn edited(&mut self, text: &str, from: usize) {
        if self.shown.as_deref() == Some(text) {
            return;
        }
        let added = self.shown.is_some()
            && text.starts_with(&self.draft)
            && from >= self.draft.encode_utf16().count();
        self.shown = added.then(|| text.to_owned());
    }

    /// What `text`, the composer's now, adds to the draft it still holds.
    /// `None` when it does not hold it, or that is not certain.
    pub(in crate::ui) fn added<'a>(&self, text: &'a str) -> Option<&'a str> {
        (self.shown.as_deref() == Some(text))
            .then(|| text.strip_prefix(self.draft.as_str()))
            .flatten()
            .map(str::trim)
    }
}

impl Workspace {
    /// `sent` is out, until its answer.
    pub(in crate::ui) fn note_sent(
        &mut self,
        session: &str,
        mut sent: SentDraft,
        cx: &Context<Self>,
    ) {
        sent.by = Some(cx.entity_id());
        self.extras.sent_here.insert(session.to_owned());
        self.unsent_mut()
            .sent_drafts
            .insert(session.to_owned(), sent);
    }

    /// What this chat sent for `session` was answered, or never went.
    pub(in crate::ui) fn take_sent(&mut self, session: &str) -> Option<SentDraft> {
        if !self.extras.sent_here.remove(session) {
            return None;
        }
        self.unsent_mut().sent_drafts.remove(session)
    }

    /// Another chat of the window waits for the answer to what it sent for
    /// `session`, before this one showed it.
    pub(in crate::ui) fn sent_elsewhere(&self, session: &str) -> bool {
        !self.extras.sent_here.contains(session) && self.unsent().sent_drafts.contains_key(session)
    }

    /// `session`'s composer draft going out as `message`, with everything
    /// attached to it.
    pub(in crate::ui) fn outgoing(
        &self,
        session: &str,
        draft: String,
        message: String,
    ) -> SentDraft {
        let carried = |map: &HashMap<String, Vec<String>>| map.get(session).cloned();
        SentDraft {
            attachments: self
                .unsent()
                .attachments
                .get(session)
                .cloned()
                .unwrap_or_default(),
            comments: self.draft_comments(session),
            quotes: carried(&self.unsent().quotes).unwrap_or_default(),
            refs: self
                .unsent()
                .picked
                .get(session)
                .cloned()
                .unwrap_or_default(),
            ..SentDraft::new(draft, message)
        }
    }

    /// The composer's text changed: note whether it still holds the draft
    /// its session sent.
    pub(in crate::ui) fn follow_sent_draft(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.view.sessions.selected.as_ref() else {
            return;
        };
        let from = self.extras.composer_from;
        if self.resting {
            return;
        }
        let text = self.composer.read(cx).value();
        if let Some(sent) = self.unsent_mut().sent_drafts.get_mut(id.as_str()) {
            sent.edited(&text, from);
        }
        let id = id.clone();
        let out = self.extras.resume_out.as_mut();
        if let Some((_, sent)) = out.filter(|out| out.0 == id.as_str()) {
            sent.edited(&text, from);
        }
    }

    /// What `session`'s composer holds, shown or saved.
    pub(in crate::ui) fn draft_of(&self, session: &str, cx: &App) -> String {
        if self.writes_to(session) {
            self.composer.read(cx).value().to_string()
        } else {
            self.unsent()
                .drafts
                .get(session)
                .cloned()
                .unwrap_or_default()
        }
    }

    pub(in crate::ui) fn set_draft_of(
        &mut self,
        session: &str,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_to(session) {
            self.composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        } else {
            let mut unsent = self.unsent_mut();
            let old = if text.is_empty() {
                unsent.drafts.remove(session)
            } else {
                unsent.drafts.insert(session.to_owned(), text.clone())
            };
            drop(unsent);
            let words = (old.unwrap_or_default(), text);
            self.unsent_changed(session, Some(words), window, cx);
        }
    }

    /// A send or resume the hub took has sent its draft: a composer still
    /// holding it keeps only what was added, so Enter sends that and never
    /// the sent message again. Anything else in it is new, and stays whole.
    /// What the draft carried goes with it.
    pub(in crate::ui) fn let_sent_draft_go(
        &mut self,
        session: &str,
        sent: &SentDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = self.draft_of(session, cx);
        if let Some(added) = sent.added(&held) {
            self.set_draft_of(session, added.to_owned(), window, cx);
        }
        if let Some(files) = self.unsent_mut().attachments.get_mut(session) {
            files.retain(|item| !sent.attachments.contains(item));
        }
        if !sent.attachments.is_empty() {
            self.keep_drafts_soon(cx);
        }
        self.comments_sent(session, &sent.comments);
        if let Some(quotes) = self.unsent_mut().quotes.get_mut(session) {
            quotes.retain(|quote| !sent.quotes.contains(quote));
        }
        if let Some(picked) = self.unsent_mut().picked.get_mut(session) {
            picked.retain(|item| !sent.refs.iter().any(|s| s.id() == item.id()));
        }
        self.unsent_changed(session, None, window, cx);
        // What the message was about stays on the session.
        for choice in &sent.refs {
            if draft_contains_ref(&sent.draft, &choice.insert)
                && let Some(attach) = crate::ui::sessions::session_refs::attach_choice(choice)
            {
                self.attach_reference(session, attach, cx);
            }
        }
    }

    /// A refused resume gives the composer its draft back, with what it
    /// carried, ahead of anything typed while the launch was out; one the
    /// composer still holds (with or without additions) is not doubled. A
    /// conversation the user has left since gets it as its saved draft.
    pub(in crate::ui) fn restore_sent_draft(
        &mut self,
        session: &str,
        sent: &SentDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        fn put_back<T: Clone>(
            map: &mut HashMap<String, Vec<T>>,
            session: &str,
            carried: &[T],
            same: impl Fn(&T, &T) -> bool,
        ) {
            if carried.is_empty() {
                return;
            }
            let list = map.entry(session.to_owned()).or_default();
            let gone = carried
                .iter()
                .filter(|item| !list.iter().any(|kept| same(kept, item)));
            let mut back: Vec<T> = gone.cloned().collect();
            back.append(list);
            *list = back;
        }
        let eq = |a: &String, b: &String| a == b;
        put_back(
            &mut self.unsent_mut().attachments,
            session,
            &sent.attachments,
            |a, b| a == b,
        );
        self.comments_back(session, &sent.comments);
        put_back(&mut self.unsent_mut().quotes, session, &sent.quotes, eq);
        put_back(
            &mut self.unsent_mut().picked,
            session,
            &sent.refs,
            |a, b| a.id() == b.id(),
        );
        self.unsent_changed(session, None, window, cx);
        let typed = self.draft_of(session, cx);
        if sent.draft.is_empty() || sent.added(&typed).is_some() || typed == sent.draft {
            return;
        }
        let restored = if typed.trim().is_empty() {
            sent.draft.clone()
        } else {
            format!("{}\n{typed}", sent.draft)
        };
        self.set_draft_of(session, restored, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_goes_in_after_the_draft_adds_to_it() {
        let edit = |steps: &[(&str, usize)]| {
            let mut sent = SentDraft::new("gö".into(), "gö".into());
            for (text, from) in steps {
                sent.edited(text, *from);
            }
            sent.added(steps.last().map_or("gö", |(text, _)| text))
                .map(str::to_owned)
        };
        assert_eq!(edit(&[]).as_deref(), Some(""));
        assert_eq!(edit(&[("gö on", 2)]).as_deref(), Some("on"));
        assert_eq!(edit(&[("gö on", 2), ("gö ", 4)]).as_deref(), Some(""));
        // Pasted over, though it reads as if added to.
        assert_eq!(edit(&[("göogle it", 0)]), None);
        // Cleared, then typed anew.
        assert_eq!(edit(&[("", 0), ("g", 0), ("gö", 1), ("göod", 2)]), None);
        // Cut into.
        assert_eq!(edit(&[("g", 1), ("gö", 1)]), None);
    }

    #[test]
    fn a_text_never_seen_change_is_not_guessed_at() {
        let sent = SentDraft::new("go".into(), "go".into());
        assert_eq!(sent.added("go on"), None);
        assert_eq!(sent.cleared().added("go"), None);
    }
}
