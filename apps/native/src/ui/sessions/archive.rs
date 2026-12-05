//! Archiving: hides a session (shared through the hub's archive where it has
//! one, kept on this device where it does not) and ends its live agent.
use super::*;
use wks_native::requests::ContextRequest;
use wks_native::requests::SessionsRequest;

impl Workspace {
    /// Hidden from the normal list. The hub's shared archive (so web and
    /// every other client agree) plus any device-only archive not yet moved
    /// there; an unconfirmed change shows as already made.
    pub(in crate::ui) fn archived(&self, id: &str) -> bool {
        if let Some(&pending) = self.extras.archive_pending.get(id) {
            return pending;
        }
        self.locally_archived(id) || self.view.sessions.is_archived(id)
    }

    fn locally_archived(&self, id: &str) -> bool {
        self.settings
            .archived
            .get(&self.project_scope)
            .is_some_and(|ids| ids.iter().any(|s| s == id))
    }

    /// The connected hub keeps a shared archive (older hubs do not).
    fn hub_archive(&self) -> bool {
        self.view.shell.connected && !self.demo && self.view.sessions.archive().is_some()
    }

    pub(in crate::ui) fn archive_loading(&self) -> bool {
        !self.demo
            && self.view.shell.connected
            && self.view.sessions.archive().is_none()
            && self.view.loading("archive")
    }

    fn send_archive(&mut self, id: &str, archived: bool) {
        self.extras.archive_pending.insert(id.into(), archived);
        if self.extras.archive_inflight.contains_key(id) {
            return;
        }
        match self
            .controller
            .command(Command::Request(ContextRequest::Sessions(
                SessionsRequest::SetArchive {
                    session: id.into(),
                    archived,
                },
            ))) {
            Ok(()) => {
                self.extras.archive_inflight.insert(id.into(), archived);
            }
            Err(error) => {
                self.extras.archive_pending.remove(id);
                self.extras.notice = error.to_string();
            }
        }
    }

    /// Settle sent archive changes and move device-only archives to the hub,
    /// so a session archived here before archives were shared hides on the
    /// web too. A device copy is dropped only once the hub holds it.
    pub(in crate::ui) fn sync_archive(&mut self, next: &View, cx: &mut Context<Self>) {
        if !next.shell.connected {
            // The backend fences old-connection receipts. Keep no optimistic
            // choice stranded forever waiting for one; reconnect reads truth.
            self.extras.archive_pending.clear();
            self.extras.archive_inflight.clear();
            self.extras.archive_migrating.clear();
        }
        let mut followups = Vec::new();
        for receipt in next
            .sessions
            .archive_receipts
            .iter()
            .filter(|r| r.number > self.extras.archive_receipt)
        {
            if self.extras.archive_inflight.get(&receipt.session) != Some(&receipt.archived) {
                continue;
            }
            self.extras.archive_inflight.remove(&receipt.session);
            if let Some(error) = &receipt.error {
                self.extras.archive_pending.remove(&receipt.session);
                let verb = if receipt.archived {
                    "archive"
                } else {
                    "restore"
                };
                self.extras.notice = format!("Could not {verb} the session: {error}");
            } else if let Some(&desired) = self.extras.archive_pending.get(&receipt.session) {
                if desired != receipt.archived {
                    followups.push((receipt.session.clone(), desired));
                } else {
                    self.extras.archive_pending.remove(&receipt.session);
                }
            }
        }
        for (id, archived) in followups {
            self.send_archive(&id, archived);
        }
        if let Some(last) = next.sessions.archive_receipts.back() {
            self.extras.archive_receipt = self.extras.archive_receipt.max(last.number);
        }
        let Some(doc) = next.sessions.archive().cloned() else {
            return;
        };
        if !next.shell.connected || self.demo {
            return;
        }
        let local = self
            .settings
            .archived
            .get(&self.project_scope)
            .cloned()
            .unwrap_or_default();
        let mut moved = false;
        for id in local {
            if doc.contains(&id) {
                if let Some(ids) = self.settings.archived.get_mut(&self.project_scope) {
                    ids.retain(|s| s != &id);
                }
                moved = true;
            } else if !self.extras.archive_pending.contains_key(&id)
                && self.extras.archive_migrating.insert(id.clone())
            {
                self.send_archive(&id, true);
            }
        }
        if moved {
            self.settings.archived.retain(|_, ids| !ids.is_empty());
            self.save_settings(cx);
        }
    }

    /// Archive or restore. Archiving a live session also ends its agent
    /// process (as "End session" does), so an archived session holds no
    /// running agent and resuming it starts a fresh one. Restoring never
    /// starts anything. Neither changes the selection or forgets the session.
    /// Shared through the hub when it supports it; otherwise kept on this
    /// device for this connection, as before.
    pub(in crate::ui) fn toggle_archive(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.view.shell.connected && self.view.sessions.archive().is_some() {
            self.extras.notice = "Reconnect to archive or restore this session.".into();
            cx.notify();
            return;
        }
        let archive = !self.archived(id);
        if archive {
            self.end_for_archive(id);
        }
        if !archive && self.locally_archived(id) {
            if let Some(ids) = self.settings.archived.get_mut(&self.project_scope) {
                ids.retain(|s| s != id);
            }
            self.settings.archived.retain(|_, ids| !ids.is_empty());
            self.save_settings(cx);
        }
        let shared = !archive && self.view.sessions.is_archived(id);
        if self.hub_archive() && (archive || shared || self.extras.archive_pending.contains_key(id))
        {
            self.extras.notice.clear();
            self.send_archive(id, archive);
        } else if archive {
            self.settings
                .archived
                .entry(self.project_scope.clone())
                .or_default()
                .push(id.into());
            self.save_settings(cx);
        }
        cx.notify();
    }

    /// Archive or restore from a click. Archiving the open session never
    /// leaves its transcript on screen: the next visible session (else the
    /// previous one) opens, or the New Agent screen when none is left.
    pub(in crate::ui) fn archive_from_ui(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // This hub's archive cannot hold another machine's session.
        if wks_native::topology::federation::host_of(id).is_some() {
            self.extras.notice = crate::ui::topology::federation::REMOTE_ARCHIVE.into();
            cx.notify();
            return;
        }
        let open = self
            .navigation_selected
            .as_ref()
            .map(|id| id.as_str())
            .or(self.view.selected_id())
            == Some(id);
        let archiving = !self.archived(id);
        let before: Vec<String> = self
            .visible_sessions(cx)
            .into_iter()
            .map(|ix| self.view.sessions.roster[ix].id.to_string())
            .collect();
        self.toggle_archive(id, cx);
        if !open || !archiving || !self.archived(id) {
            return;
        }
        let after: Vec<String> = self
            .visible_sessions(cx)
            .into_iter()
            .map(|ix| self.view.sessions.roster[ix].id.to_string())
            .collect();
        let next = wks_native::shell::navigation::next_after_removal(&before, &after, id);
        let on_chat = matches!(self.screen, Screen::Conversation | Screen::Session);
        match next {
            Some(next) => {
                if on_chat && self.screen != Screen::Conversation {
                    self.show_screen(Screen::Conversation, window, cx);
                }
                self.command(Command::Select(next.into()), cx);
            }
            None if on_chat => self.show_new_session(window, cx),
            None => {}
        }
        cx.notify();
    }

    /// Archiving ends a live session's agent first. A stopped session, or one
    /// this connection cannot signal, is only hidden.
    fn end_for_archive(&mut self, id: &str) {
        let live = self
            .view
            .sessions
            .roster
            .iter()
            .any(|s| s.id == id && !s.stopped());
        if !live || !self.view.shell.connected {
            return;
        }
        if let Err(error) = self
            .controller
            .command(Command::Request(ContextRequest::Sessions(
                SessionsRequest::EndSession { session: id.into() },
            )))
        {
            self.extras.notice = format!("Could not end the session's agent: {error}");
        }
    }
}
