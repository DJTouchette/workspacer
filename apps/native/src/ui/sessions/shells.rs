//! Which shell belongs to which session. Every connection of this window
//! knows only the shells it started, so the window keeps the one list, on
//! disk too: what one chat starts, restarts or sees end is told to the
//! others, which show that same shell and never list it as a session.
use super::*;
use std::collections::BTreeMap;
use wks_native::sessions::terminal::{self as term, Status};

/// Session → its shell. `None`: it has none any more.
type Changes = BTreeMap<String, Option<String>>;

#[derive(Default)]
pub(in crate::ui) struct Shells {
    /// Session → shell for this hub; the window's is mirrored to disk.
    remembered: BTreeMap<String, String>,
    loaded: bool,
    adopted: bool,
    /// What this connection last said of each session.
    said: Changes,
    /// What another chat's connection said, which this one was told: not
    /// news when it says so too.
    told: Changes,
}

impl Shells {
    /// What `terminals` says that nobody knows yet.
    fn news<'a>(
        &mut self,
        terminals: impl Iterator<Item = (&'a str, &'a term::Terminal)>,
    ) -> Changes {
        let mut news = Changes::new();
        for (session, state) in terminals {
            // A sign-in terminal lives only as long as its window.
            if term::one_off(session) {
                continue;
            }
            let now = match (&state.shell, state.status) {
                (Some(shell), _) => Some(shell.clone()),
                (None, Status::Exited | Status::Failed) => None,
                _ => continue,
            };
            if self.said.get(session) == Some(&now) {
                continue;
            }
            self.said.insert(session.to_owned(), now.clone());
            if self.told.remove(session).as_ref() != Some(&now) {
                news.insert(session.to_owned(), now);
            }
        }
        news
    }

    /// Take `changes` into the list. Whether it is any different.
    fn take(&mut self, changes: &Changes) -> bool {
        let before = self.remembered.clone();
        for (session, shell) in changes {
            match shell {
                Some(shell) => self.remembered.insert(session.clone(), shell.clone()),
                None => self.remembered.remove(session),
            };
        }
        while self.remembered.len() > term::MAX_REMEMBERED {
            self.remembered.pop_first();
        }
        self.remembered != before
    }

    /// What turns this list into `other`.
    fn until(&self, other: &BTreeMap<String, String>) -> Changes {
        let gone = self
            .remembered
            .keys()
            .filter(|session| !other.contains_key(*session))
            .map(|session| (session.clone(), None));
        let new = other
            .iter()
            .filter(|(session, shell)| self.remembered.get(*session) != Some(shell))
            .map(|(session, shell)| (session.clone(), Some(shell.clone())));
        gone.chain(new).collect()
    }
}

impl Workspace {
    /// Before the terminals of a new view are read: give a fresh connection
    /// the shells known here.
    pub(in crate::ui) fn adopt_shells(&mut self, cx: &mut Context<Self>) {
        if !self.shells.loaded {
            self.shells.loaded = true;
            // A side chat starts with the window's.
            if self.owns_window()
                && let Some(path) = &self.settings_path
            {
                self.shells.remembered =
                    term::load_remembered(&term::remembered_path(path, &self.project_scope));
            }
        }
        if self.view.shell.connected && !self.shells.adopted {
            self.shells.adopted = true;
            if !self.shells.remembered.is_empty() {
                let known = self.shells.remembered.clone();
                self.command(Command::Terminal(term::Command::Adopt(known)), cx);
            }
        }
    }

    /// Keep what this connection says of its shells.
    pub(in crate::ui) fn sync_shells(&mut self, cx: &mut Context<Self>) {
        let terminals = self.view.sessions.terminals.iter();
        let news = self.shells.news(terminals.map(|(id, t)| (id.as_str(), t)));
        if news.is_empty() {
            return;
        }
        let side_chat::Role::SideChat { owner, .. } = &self.role else {
            self.keep_shells(&news);
            return;
        };
        let owner = owner.clone();
        // Known here from now on: the window's list is no news then.
        self.shells.take(&news);
        cx.defer(move |cx| {
            let _ = owner.update(cx, |owner, cx| owner.shells_beside(news, cx));
        });
    }

    /// A side chat's connection has news of its shells.
    fn shells_beside(&mut self, news: Changes, cx: &mut Context<Self>) {
        if self.keep_shells(&news) {
            self.tell_connection(news, cx);
            // The other side chats follow what the window has.
            cx.notify();
        }
    }

    /// Whether anything changed.
    fn keep_shells(&mut self, news: &Changes) -> bool {
        if !self.shells.take(news) {
            return false;
        }
        if let Some(path) = &self.settings_path
            && let Err(error) = term::save_remembered(
                &term::remembered_path(path, &self.project_scope),
                &self.shells.remembered,
            )
        {
            eprintln!("Could not save native terminal sessions: {error}");
        }
        true
    }

    pub(in crate::ui) fn known_shells(&self) -> &BTreeMap<String, String> {
        &self.shells.remembered
    }

    /// A side chat takes the window's list.
    pub(in crate::ui) fn follow_shells(
        &mut self,
        shells: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let changes = self.shells.until(&shells);
        self.shells.remembered = shells;
        // A connection that has not adopted them yet gets them all then.
        if !changes.is_empty() && self.shells.adopted {
            self.tell_connection(changes, cx);
        }
    }

    fn tell_connection(&mut self, changes: Changes, cx: &mut Context<Self>) {
        self.shells.told.extend(changes.clone());
        self.command(Command::Terminal(term::Command::Track(changes)), cx);
    }
}
