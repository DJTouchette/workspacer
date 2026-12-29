//! Which shell belongs to which session. Every connection of this window
//! knows only the shells it started, so the window keeps the one list, on
//! disk too: what one chat starts, restarts or sees end is told to the
//! others, which show that same shell and never list it as a session.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use wks_native::sessions::terminal as term;

/// What a connection says that the list does not have, or a copy of it all.
#[derive(Clone, Default, PartialEq)]
pub(in crate::ui) struct Known {
    /// Session → its shell.
    shells: BTreeMap<String, String>,
    /// Shells that ended or were replaced. An id is never used again, so a
    /// late word of one of these is never news.
    ended: Arc<BTreeSet<String>>,
}

impl Known {
    /// Whether anything changed.
    fn take(&mut self, news: &Known) -> bool {
        let before = self.clone();
        let mut ended: BTreeSet<_> = news.ended.difference(&self.ended).cloned().collect();
        for (session, shell) in &news.shells {
            if self.ended.contains(shell) || ended.contains(shell) {
                continue;
            }
            if let Some(old) = self.shells.insert(session.clone(), shell.clone())
                && old != *shell
            {
                ended.insert(old);
            }
        }
        if !ended.is_empty() {
            Arc::make_mut(&mut self.ended).extend(ended);
            self.shells.retain(|_, shell| !self.ended.contains(shell));
        }
        while self.shells.len() > term::MAX_REMEMBERED {
            self.shells.pop_first();
        }
        *self != before
    }
}

#[derive(Default)]
pub(in crate::ui) struct Shells {
    /// The window's is mirrored to disk; a side chat has a copy.
    known: Known,
    loaded: bool,
    adopted: bool,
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
                self.shells.known.shells =
                    term::load_remembered(&term::remembered_path(path, &self.project_scope));
            }
        }
        if self.view.shell.connected && !self.shells.adopted {
            self.shells.adopted = true;
            if !self.shells.known.shells.is_empty() {
                let known = self.shells.known.shells.clone();
                self.command(Command::Terminal(term::Command::Adopt(known)), cx);
            }
        }
    }

    /// Keep what this connection says of its shells.
    pub(in crate::ui) fn sync_shells(&mut self, cx: &mut Context<Self>) {
        let sessions = &self.view.sessions;
        let news = Known {
            shells: sessions
                .terminals
                .iter()
                // A sign-in terminal lives only as long as its window.
                .filter(|(session, _)| !term::one_off(session.as_str()))
                .filter_map(|(session, state)| Some((session.to_string(), state.shell.clone()?)))
                .collect(),
            ended: sessions.ended_shells.clone(),
        };
        if !self.keep_shells(&news) {
            return;
        }
        if let side_chat::Role::SideChat { owner, .. } = &self.role {
            let owner = owner.clone();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |owner, cx| {
                    if owner.keep_shells(&news) {
                        owner.tell_connection(cx);
                        // The other side chats follow what the window has.
                        cx.notify();
                    }
                });
            });
        }
    }

    /// Whether anything changed.
    fn keep_shells(&mut self, news: &Known) -> bool {
        let before = self.shells.known.shells.clone();
        if !self.shells.known.take(news) {
            return false;
        }
        if self.owns_window()
            && self.shells.known.shells != before
            && let Some(path) = &self.settings_path
            && let Err(error) = term::save_remembered(
                &term::remembered_path(path, &self.project_scope),
                &self.shells.known.shells,
            )
        {
            eprintln!("Could not save native terminal sessions: {error}");
        }
        true
    }

    pub(in crate::ui) fn known_shells(&self) -> &Known {
        &self.shells.known
    }

    /// A side chat takes the window's list.
    pub(in crate::ui) fn follow_shells(&mut self, known: Known, cx: &mut Context<Self>) {
        if self.shells.known != known {
            self.shells.known = known;
            self.tell_connection(cx);
        }
    }

    fn tell_connection(&mut self, cx: &mut Context<Self>) {
        // One that has not adopted them yet gets them all then.
        if self.shells.adopted {
            let Known { shells, ended } = self.shells.known.clone();
            self.command(
                Command::Terminal(term::Command::Track { shells, ended }),
                cx,
            );
        }
    }
}
