//! Unsent text, kept on disk (see [`wks_native::sessions::kept_drafts`]):
//! read when the window opens, written shortly after a change and on the way
//! out.
use super::*;
use crate::ui::sessions::questions::{question_list, secret};
use crate::ui::sessions::unsent::Leaving;
use std::path::PathBuf;
use std::time::Duration;
use wks_native::sessions::kept_drafts::{self as disk, Drafts, Kept};
use wks_native::sessions::question_card::QuestionSet;

/// How long after a change it is written: a crash loses no more than this.
const SETTLE: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(in crate::ui) struct KeptDrafts {
    /// This hub's file; `None` keeps nothing (a demo, no settings folder).
    path: Option<PathBuf>,
    /// As last read or written.
    saved: Drafts,
    /// The shown question card, and which of its answers are secret.
    card: Option<(String, Vec<bool>)>,
    /// A write is on its way.
    waiting: bool,
}

/// A question card by its words: a card asked again after a restart has
/// another id, and the same half-typed answer is still wanted.
fn question_key(session: &str, set: &QuestionSet) -> String {
    use sha2::{Digest, Sha256};
    let mut words = Sha256::new();
    for question in question_list(set) {
        words.update(question.text());
        words.update([0]);
        for option in &question.options {
            words.update(option.label.as_deref().unwrap_or_default());
            words.update([1]);
        }
    }
    disk::answers_key(session, &format!("card:{:x}", words.finalize()))
}

impl Workspace {
    /// Read this hub's kept drafts, once its settings are known.
    pub(in crate::ui) fn load_kept_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .settings_path
            .as_deref()
            .filter(|_| !self.demo)
            .map(|settings| disk::path(settings, &self.project_scope));
        if path == self.extras.kept.path {
            return;
        }
        // Another hub's: they are written before they leave the window.
        if self.extras.kept.path.is_some() {
            self.save_kept_drafts(cx);
            *self.unsent_mut() = Default::default();
        }
        let saved = path.as_deref().map(disk::load).unwrap_or_default();
        let now = timing::now_ms();
        for (key, kept) in &saved {
            let session = disk::draft_session(key).unwrap_or(key);
            if !disk::is_answers(key) && !self.unsent().attachments.contains_key(session) {
                let files = kept.files.iter().filter(|file| !file.expired(now));
                self.hold_files(session, &files.cloned().collect::<Vec<_>>());
            }
            if let Some(session) = disk::draft_session(key) {
                let mut unsent = self.unsent_mut();
                let draft = unsent.drafts.entry(session.to_owned());
                draft.or_insert_with(|| kept.text.clone());
                if !kept.quotes.is_empty() {
                    let quotes = unsent.quotes.entry(session.to_owned());
                    quotes.or_insert_with(|| kept.quotes.clone());
                }
                if !kept.refs.is_empty() {
                    let picked = unsent.picked.entry(session.to_owned());
                    picked.or_insert_with(|| kept.refs.clone());
                }
            } else if key == disk::NEW_SESSION && self.prompt.read(cx).value().is_empty() {
                let text = kept.text.clone();
                self.prompt
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        let answers = saved.iter().filter(|(key, _)| disk::is_answers(key));
        self.unsent_mut().answers = answers.map(|(k, v)| (k.clone(), v.clone())).collect();
        self.extras.kept = KeptDrafts {
            path,
            saved,
            ..Default::default()
        };
        // Already on a session: its draft goes in the composer.
        self.take_draft(window, cx);
    }

    /// Something typed changed, or was sent: write it shortly.
    pub(in crate::ui) fn keep_drafts_soon(&mut self, cx: &mut Context<Self>) {
        if let side_chat::Role::SideChat { owner, .. } = &self.role {
            let owner = owner.clone();
            self.mirror_unsent(cx);
            cx.defer(move |cx| {
                let _ = owner.update(cx, |owner, cx| owner.keep_drafts_soon(cx));
            });
            return;
        }
        if self.beside_others() {
            self.mirror_unsent(cx);
        }
        if self.extras.kept.path.is_none() || self.extras.kept.waiting {
            return;
        }
        self.extras.kept.waiting = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |this, cx| {
                this.extras.kept.waiting = false;
                this.save_kept_drafts(cx);
            });
        })
        .detach();
    }

    /// Write what changed since the last write, now.
    pub(in crate::ui) fn save_kept_drafts(&mut self, cx: &App) {
        let Some(path) = self.extras.kept.path.clone() else {
            return;
        };
        let now = self.all_unsent(cx);
        if now == self.extras.kept.saved {
            return;
        }
        match disk::save(&path, &self.extras.kept.saved, &now, timing::now_ms()) {
            Ok(()) => self.extras.kept.saved = now,
            Err(error) => eprintln!("Could not save unsent drafts: {error}"),
        }
    }

    /// Everything typed and not sent.
    fn all_unsent(&mut self, cx: &App) -> Drafts {
        self.stash_answers(cx);
        let unsent = self.unsent();
        let mut now = unsent.answers.clone();
        let drafts = unsent.drafts.iter();
        now.extend(drafts.map(|(id, text)| (disk::draft_key(id), Kept::text(text))));
        let quotes = unsent.quotes.iter();
        for (id, quotes) in quotes {
            now.entry(disk::draft_key(id)).or_default().quotes = quotes.clone();
        }
        if let Some(id) = self
            .view
            .sessions
            .selected
            .as_ref()
            .filter(|_| !self.resting)
        {
            let text = self.composer.read(cx).value().to_string();
            now.entry(disk::draft_key(id.as_str())).or_default().text = text;
        }
        // Those a resume is taking to the hub go with its text, which the
        // composer let go of too.
        let out = self.extras.resume_out.as_ref();
        for id in unsent.picked.keys() {
            if let Some(kept) = now.get_mut(&disk::draft_key(id)) {
                kept.refs = self.refs_in(id, &kept.text);
            }
        }
        for id in unsent.attachments.keys() {
            let key = match id.as_str() {
                disk::NEW_SESSION => id.clone(),
                id => disk::draft_key(id),
            };
            now.entry(key).or_default().files = self.held_files(id);
        }
        let out = out.map(|(id, sent)| (id.clone(), Leaving::of(sent)));
        for (id, gone) in out.iter().chain(unsent.leaving.values()) {
            if let Some(kept) = now.get_mut(&disk::draft_key(id)) {
                kept.quotes.retain(|quote| !gone.quotes.contains(quote));
                kept.files.retain(|file| !gone.files.contains(&file.path));
            }
        }
        drop(unsent);
        let prompt = Kept::text(self.prompt.read(cx).value().as_ref());
        now.entry(disk::NEW_SESSION.to_owned()).or_default().text = prompt.text;
        now.retain(|_, kept| !kept.is_empty());
        now
    }

    /// Put away the answers being written on the cards on screen; an answered
    /// card's go.
    pub(in crate::ui) fn stash_answers(&mut self, cx: &App) {
        if self.resting {
            return;
        }
        for (key, kept) in self.async_unsent(cx) {
            self.unsent_mut().put(key, kept);
        }
        let Some((key, secrets)) = self.extras.kept.card.clone() else {
            return;
        };
        let mut kept = Kept::default();
        if !self.extras.answers_sent {
            for (ix, input) in self.extras.answers.iter().enumerate() {
                // A secret is never written down.
                let hidden = secrets.get(ix).copied().unwrap_or(true);
                let typed = (!hidden).then(|| input.read(cx).value().to_string());
                kept.typed.push(typed.unwrap_or_default());
            }
            let picks = self.extras.selected_options.iter();
            kept.picks = picks.map(|p| p.iter().copied().collect()).collect();
        }
        self.unsent_mut().put(key, kept);
    }

    pub(in crate::ui) fn forget_kept_card(&mut self) {
        self.extras.kept.card = None;
    }

    /// The question card on screen is about to be replaced by `set` of
    /// `session`: put its answers away, unless it is over. What was typed
    /// for the new one before.
    pub(in crate::ui) fn switch_question_card(
        &mut self,
        next: &View,
        session: Option<&str>,
        set: Option<&QuestionSet>,
        cx: &App,
    ) -> Kept {
        self.stash_answers(cx);
        let same_session = self.view.sessions.selected == next.sessions.selected;
        let over = same_session && next.shell.connected;
        if let Some((key, _)) = self.extras.kept.card.take()
            && over
        {
            self.unsent_mut().answers.remove(&key);
        }
        let Some((session, set)) = session.zip(set) else {
            return Kept::default();
        };
        let key = question_key(session, set);
        let kept = self.unsent().answers.get(&key).cloned();
        let secrets = question_list(set).iter().map(secret).collect();
        self.extras.kept.card = Some((key, secrets));
        kept.unwrap_or_default()
    }

    /// A question that arrived in the transcript, as it was left.
    pub(in crate::ui) fn kept_async(&self, card_key: &str) -> Option<Kept> {
        let (session, item) = card_key.split_once('\0')?;
        let key = disk::answers_key(session, item);
        self.unsent().answers.get(&key).cloned()
    }

    /// `session` was deleted for good: nothing typed for it is kept.
    pub(in crate::ui) fn forget_kept_drafts(&mut self, session: &str) {
        let mut unsent = self.unsent_mut();
        unsent.drafts.remove(session);
        unsent.quotes.remove(session);
        unsent.picked.remove(session);
        unsent.attachments.remove(session);
        unsent
            .answers
            .retain(|key, _| !disk::of_session(key, session));
    }
}

impl super::unsent::Unsent {
    fn put(&mut self, key: String, kept: Kept) {
        if kept.is_empty() {
            self.answers.remove(&key);
        } else {
            self.answers.insert(key, kept);
        }
    }
}
