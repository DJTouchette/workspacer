//! Paused sessions, from the hub's shared open set (`sessionOpen`). The hub
//! keeps that set for every client: a session stays open (and in the roster,
//! however long ago it stopped) until it is hidden, which here means
//! archived. One the hub saw end on purpose (by you or by its agent) is also
//! marked `ended` and reads Ended; one stopped by the app or host closing is
//! not, and reads Paused. This device keeps no list of its own and reads
//! nothing back by id. See docs/session-roster.md.
use super::*;
use wks_native::sessions::child_agents::Delegated;

/// Prefix of the notice a failed resume leaves on the conversation.
pub(in crate::ui) const RESUME_FAILED: &str = "Could not resume this session: ";

impl Workspace {
    /// Stopped while open and not ended on purpose (the hub's open set lists
    /// it without an `ended` mark): shown as paused and resumable from its
    /// composer. A hub without the shared open set, or one whose set has not
    /// been read yet, pauses nothing.
    pub(in crate::ui) fn paused(&self, session: &Session) -> bool {
        self.display_state(session) == DisplayState::Paused
    }

    /// What this session shows, with the hub's open set (a launchable
    /// session it lists as paused) and the archive this client keeps.
    pub(in crate::ui) fn display_state<'a>(&self, session: &'a Session) -> DisplayState<'a> {
        session.display_state(Overlays {
            paused: session.provider.resumable()
                && self.view.sessions.is_paused(session.id.as_str()),
            archived: self.archived(session.id.as_str()),
        })
    }

    /// The composer's next message resumes this stopped session: it is
    /// paused, or it was opened from History's Resume.
    pub(in crate::ui) fn resumable(&self, session: &Session) -> bool {
        self.paused(session)
            || session.stopped()
                && session.provider.resumable()
                && self.extras.resume_open.as_deref() == Some(session.id.as_str())
    }

    /// Resume from History: open the session's transcript at once, with the
    /// composer ready; the first message sent resumes the same session on
    /// its provider, model and access. Nothing starts until then.
    pub(in crate::ui) fn open_to_resume(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.requested_session.is_some() {
            return;
        }
        if !session.provider.resumable() {
            self.extras.notice = "This provider cannot be resumed by the native client yet.".into();
            cx.notify();
            return;
        }
        self.extras.resume_open = Some(session.id.to_string());
        self.show_screen(Screen::Conversation, window, cx);
        self.command(Command::Select(session.id.clone()), cx);
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The session's status label, with an open session that stopped (the
    /// app's or host's closing) reading as paused rather than ended.
    /// The session ended a turn no client of this hub has opened since, and
    /// is not busy again (a decision or a new turn outranks it).
    pub(in crate::ui) fn finished_unseen(&self, session: &Session) -> bool {
        !session.busy()
            && !session.starting()
            && self
                .view
                .sessions
                .unseen_since(session.id.as_str())
                .is_some()
    }

    pub(in crate::ui) fn status_of<'a>(&self, session: &'a Session, p: Palette) -> (&'a str, u32) {
        let delegated = self.delegated(session);
        // Agents still at work outrank Finished: the turn that ended only
        // handed the work off, and their results wake this session again. A
        // background shell can outlive every turn, so it never hides one.
        if delegated == Some(Delegated::Agents) {
            (Delegated::Agents.label(), p.busy)
        } else if self.view.shell.connected && self.finished_unseen(session) {
            ("Finished", p.success)
        } else if let Some(delegated) = delegated {
            // Never a stopped (so never a paused) session.
            (delegated.label(), p.busy)
        } else {
            state_label(self.display_state(session), p)
        }
    }

    /// What a session that is not mid-turn is still waiting on: agents it
    /// handed work to, or background tasks. Nothing while offline, when the
    /// fleet is only the last one seen.
    pub(in crate::ui) fn delegated(&self, session: &Session) -> Option<Delegated> {
        self.view
            .shell
            .connected
            .then(|| {
                wks_native::sessions::child_agents::delegated(session, &self.view.sessions.roster)
            })
            .flatten()
    }

    /// The session shows the working loader: mid-turn itself, or waiting on
    /// agents doing its work.
    pub(in crate::ui) fn shows_working(&self, session: &Session) -> bool {
        self.view.shell.connected
            && (session.working() || self.delegated(session) == Some(Delegated::Agents))
    }

    /// A refused resume gives the composer its draft back, ahead of
    /// anything typed while the launch was out. A conversation the user has
    /// left since gets it back as its saved draft.
    pub(in crate::ui) fn restore_resume_draft(
        &mut self,
        session: &str,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if draft.is_empty() {
            return;
        }
        let shown = self.view.is_selected(session);
        let typed = if shown {
            self.composer.read(cx).value().to_string()
        } else {
            self.drafts.get(session).cloned().unwrap_or_default()
        };
        let restored = if typed.trim().is_empty() {
            draft
        } else {
            format!("{draft}\n{typed}")
        };
        if shown {
            self.composer
                .update(cx, |input, cx| input.set_value(restored, window, cx));
        } else {
            self.drafts.insert(session.to_owned(), restored);
        }
    }

    /// Resume a paused session with `text` as its next message: the same
    /// session continues (same id, same conversation) on its provider, model
    /// and access. Errors come back on the spawn receipt.
    pub(in crate::ui) fn resume_with(
        &mut self,
        session: &Session,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let provider = wks_native::launch::handoff::resume_provider(session);
        let claude_modes = provider.claude_permissions();
        let permission = match session.access_mode() {
            "bypassPermissions" | "yolo" | "full" => wks_native::launch::Permission::FullAccess,
            "acceptEdits" | "accept-edits" if claude_modes => {
                wks_native::launch::Permission::AcceptEdits
            }
            "auto" if claude_modes => wks_native::launch::Permission::Auto,
            "plan" if claude_modes => wks_native::launch::Permission::Plan,
            _ => wks_native::launch::Permission::Ask,
        };
        let request = NewSession {
            provider,
            cwd: session.cwd.to_string(),
            label: session.label.clone(),
            model: session.model.clone(),
            message: text,
            context_window: None,
            permission,
            effort: session.effort.clone(),
            resume_session_id: Some(session.id.to_string()),
            acp_agent: session.acp_agent.clone(),
            worktree: false,
            profile_id: None,
            // The hub keeps a resumed session's link from its own record.
            continues_from: None,
        };
        match request
            .params()
            .and_then(|_| self.controller.command(Command::Create(request)))
        {
            Ok(()) => {
                self.resuming = Some(session.id.to_string());
                self.spawn_wait.begin();
            }
            Err(error) => self.extras.notice = format!("{RESUME_FAILED}{error}"),
        }
        cx.notify();
    }
}
