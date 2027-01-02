//! Archiving: hides a session (shared through the hub's archive where it has
//! one, kept on this device where it does not) and ends its live agent. Every
//! archive can be undone for a few seconds, after a slip of the mouse. One at
//! work is ended only after them, so that it loses no work; any other is ended
//! at once, and undone it is back without its agent until the next message.
use super::*;
use wks_native::kernel::sidebar::triage::Triage;
use wks_native::requests::ContextRequest;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::requests::TriageChange;

/// How long an archive can be undone.
const UNDO: std::time::Duration = std::time::Duration::from_secs(6);
/// How many offers show at once, the newest; older ones lapse unseen.
const OFFERED: usize = 3;

/// A session that was archived a moment ago, and can be undone.
pub(in crate::ui) struct Leaving {
    pub id: String,
    /// At work: so far only hidden here, its agent not ended.
    waits: bool,
    /// Its pin, Later or Done, which the hub drops as it archives it.
    place: Option<Triage>,
    /// What the offer says.
    text: String,
    _expiry: gpui::Task<()>,
}

/// What was done and its `undo`, for the few seconds that it is offered.
pub(super) fn undo_offer(text: String, undo: Stateful<Div>, p: Palette) -> Div {
    chrome::card(p)
        .flex_shrink_0()
        .mx_3()
        .my_1()
        .px_3()
        .py_2()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(chrome::notice_line(text, chrome::Tone::Info, p)),
        )
        .child(undo)
}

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
            self.extras.archive_places.clear();
            // Not ended yet, and can no longer be.
            self.extras.archive_leaving.clear();
            self.extras.archive_migrating.clear();
        }
        let mut followups = Vec::new();
        let mut back = Vec::new();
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
                    if !desired {
                        back.extend(self.extras.archive_places.remove_entry(&receipt.session));
                    }
                    self.extras.archive_pending.remove(&receipt.session);
                }
            }
        }
        for (id, archived) in followups {
            self.send_archive(&id, archived);
        }
        for (session, place) in back {
            let change = match place {
                Triage::Pinned(_) => TriageChange::Pin { session },
                Triage::Done(_) => TriageChange::Done { session },
                Triage::Later(later) => TriageChange::Later {
                    session,
                    until: later.until,
                },
            };
            self.change_triage(change, cx);
        }
        // Back in the list already (restored elsewhere, or refused).
        let mut leaving = std::mem::take(&mut self.extras.archive_leaving);
        leaving.retain(|leaving| {
            let pending = self.extras.archive_pending.get(&leaving.id).copied();
            pending.unwrap_or_else(|| {
                self.locally_archived(&leaving.id) || next.sessions.is_archived(&leaving.id)
            })
        });
        self.extras.archive_leaving = leaving;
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
    pub(in crate::ui) fn set_archived(&mut self, id: &str, archive: bool, cx: &mut Context<Self>) {
        if !self.view.shell.connected && self.view.sessions.archive().is_some() {
            self.extras.notice = "Reconnect to archive or restore this session.".into();
            cx.notify();
            return;
        }
        if archive {
            self.end_for_archive(id);
        }
        if self.archived(id) == archive {
            return;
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
        let asked = id.to_owned();
        if self.tell_window(window, cx, move |this, window, cx| {
            this.archive_from_ui(&asked, window, cx)
        }) {
            return;
        }
        // This hub's archive cannot hold another machine's session.
        if wks_native::topology::federation::host_of(id).is_some() {
            self.extras.notice = crate::ui::topology::federation::REMOTE_ARCHIVE.into();
            cx.notify();
            return;
        }
        let in_split = self.in_open_split(id);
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
        if !archiving {
            self.restore(id, cx);
        } else if self.at_work(id) {
            self.extras.archive_pending.insert(id.into(), true);
            self.offer_restore(id, true, cx);
        } else {
            self.set_archived(id, true, cx);
            if self.archived(id) {
                self.offer_restore(id, false, cx);
            }
        }
        self.settle_archived(true, window, cx);
        // The other chats of a split stay on screen.
        if in_split || !open || !archiving || !self.archived(id) {
            return;
        }
        let after: Vec<String> = self
            .visible_sessions(cx)
            .into_iter()
            .map(|ix| self.view.sessions.roster[ix].id.to_string())
            .filter(|id| self.chat_in_window(id).is_none())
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

    fn listed_session(&self, id: &str) -> Option<&Session> {
        self.view.sessions.roster.iter().find(|s| s.id == id)
    }

    /// A turn is under way or held by a card, or its agents work for it.
    fn at_work(&self, id: &str) -> bool {
        self.view.shell.connected
            && self
                .listed_session(id)
                .is_some_and(|session| session.busy() || self.shows_working(session))
    }

    /// Offer to undo an archive for a few seconds. One that `waits` is made
    /// once they are over.
    fn offer_restore(&mut self, id: &str, waits: bool, cx: &mut Context<Self>) {
        let title = self
            .listed_session(id)
            .map(|session| self.session_title(session))
            .unwrap_or_default();
        let text = match waits {
            true => format!("Archiving {title}. Its agent stops."),
            false => format!("Archived {title}."),
        };
        self.take_leaving(id);
        self.extras.archive_places.remove(id);
        let expiry = cx.spawn({
            let id = id.to_owned();
            async move |this, cx| {
                cx.background_executor().timer(UNDO).await;
                let _ = this.update(cx, |this, cx| this.lapse(&id, cx));
            }
        });
        self.extras.archive_leaving.push(Leaving {
            id: id.into(),
            waits,
            place: self.triage_state(id),
            text,
            _expiry: expiry,
        });
        cx.notify();
    }

    /// The offer is over: end the agent of one that waited for it, and
    /// archive it for every client.
    fn lapse(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.take_leaving(id).is_some_and(|leaving| leaving.waits) {
            self.extras.archive_pending.remove(id);
            self.set_archived(id, true, cx);
        }
        cx.notify();
    }

    /// Every archive still on offer, as the app closes.
    pub(in crate::ui) fn commit_archives(&mut self, cx: &mut Context<Self>) {
        while let Some(leaving) = self.extras.archive_leaving.first() {
            let id = leaving.id.clone();
            self.lapse(&id, cx);
        }
    }

    fn undo_archive(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(id, cx);
        self.settle_archived(true, window, cx);
        cx.notify();
    }

    /// Back in the list. One that waited was never touched; for any other
    /// the hub hears it, after the archive when that is still on its way, and
    /// then where the chat was.
    fn restore(&mut self, id: &str, cx: &mut Context<Self>) {
        let leaving = self.take_leaving(id);
        if leaving.as_ref().is_some_and(|leaving| leaving.waits) {
            self.extras.archive_pending.remove(id);
            if self.extras.archive_inflight.contains_key(id) {
                self.extras.archive_pending.insert(id.into(), false);
            }
        } else if let Some(place) = leaving.and_then(|leaving| leaving.place)
            && self.hub_archive()
        {
            self.extras.archive_places.insert(id.into(), place);
        }
        self.set_archived(id, false, cx);
    }

    fn take_leaving(&mut self, id: &str) -> Option<Leaving> {
        let leaving = &mut self.extras.archive_leaving;
        let at = leaving.iter().position(|leaving| leaving.id == id)?;
        Some(leaving.remove(at))
    }

    /// The Undo in the collapsed rail: for the newest archive.
    pub(in crate::ui) fn render_archive_undo_rail(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let leaving = self.extras.archive_leaving.last()?;
        let id = leaving.id.clone();
        Some(
            self.icon_button("archive-undo-rail", "Undo archive", IconName::Undo, true)
                .debug_selector(|| "archive-undo-rail".into())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.undo_archive(&id, window, cx)),
                ),
        )
    }

    /// The Undo for sessions archived a moment ago, below the list.
    pub(in crate::ui) fn render_archive_undo(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let p = self.palette();
        let leaving = &self.extras.archive_leaving;
        leaving[leaving.len().saturating_sub(OFFERED)..]
            .iter()
            .enumerate()
            .map(|(ix, leaving)| {
                let id = leaving.id.clone();
                let undo = self
                    .quiet_button(
                        SharedString::from(format!("archive-undo-{id}")),
                        "Undo",
                        IconName::Undo,
                        true,
                    )
                    .debug_selector(move || format!("archive-undo-button-{ix}"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.undo_archive(&id, window, cx)),
                    );
                undo_offer(leaving.text.clone(), undo, p)
                    .debug_selector(move || format!("archive-undo-{ix}"))
            })
            .collect()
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
                SessionsRequest::EndSession {
                    session: id.into(),
                    processes: false,
                },
            )))
        {
            self.extras.notice = format!("Could not end the session's agent: {error}");
        }
    }
}
