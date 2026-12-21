//! Paused sessions, from the hub's shared open set (`sessionOpen`). The hub
//! keeps that set for every client: a session stays open (and in the roster,
//! however long ago it stopped) until it is hidden, which here means
//! archived. One the hub saw end on purpose (by you or by its agent) is also
//! marked `ended` and reads Ended; one stopped by the app or host closing is
//! not, and reads Paused. This device keeps no list of its own and reads
//! nothing back by id. See docs/session-roster.md.
use super::*;
use wks_native::kernel::{Transport, methods};
use wks_native::sessions::child_agents::Delegated;

/// Prefix of the notice a failed resume leaves on the conversation.
pub(in crate::ui) const RESUME_FAILED: &str = "Could not resume this session: ";

/// What a session with nothing to resume says of a message.
pub(in crate::ui) const NOTHING_TO_RESUME: &str =
    "Ended before its first message: nothing to resume. Start a new session instead.";

/// What a session the provider found no conversation for says: it reads
/// Ended, its draft kept.
pub(in crate::ui) const NO_CONVERSATION_FOUND: &str =
    "Nothing to resume: Claude has no conversation for this session. Start a new session instead.";

/// The Claude CLI's words when a resume names a conversation it does not
/// have (its session never wrote one, or it was deleted).
const NO_CONVERSATION: &str = "No conversation found";

/// Whether `text` (a resume's refusal, a transcript row) is the provider
/// saying it has no conversation to resume.
pub(in crate::ui) fn says_no_conversation(text: &str) -> bool {
    text.contains(NO_CONVERSATION)
}

/// Bound on the sessions remembered as refused a resume.
const MAX_NO_RESUME: usize = 1024;

/// The engine's own words for a message refused because its session has
/// ended (claudemon's `/message` conflict), read only from a hub that types
/// no refusals ([`resumable_refusal`]).
const ENDED_REFUSAL: &str = "has ended and cannot accept chat input";

/// Whether a send's receipt says its session has ended (`ended`) or is no
/// longer held at all (`gone`: the engine let a long-stopped session go), as
/// the hub types its refusal: only these are followed by a resume from
/// here. A hub that types none (older than the codes) is read by the
/// engine's words for the first.
pub(in crate::ui) fn resumable_refusal(
    receipt: &wks_native::sessions::state::ActionReceipt,
) -> bool {
    use wks_native::kernel::refusal::{ENDED, GONE};
    match receipt.refusal.as_deref() {
        Some(code) => code == ENDED || code == GONE,
        None => receipt
            .error
            .as_deref()
            .is_some_and(|error| error.contains(ENDED_REFUSAL)),
    }
}

/// What a session the hub routes messages for (a manager, a Lookout
/// conversation) says once it has ended: the composer never resumes one
/// (the hub routes its messages, and refuses them once it has ended);
/// History's Resume does.
pub(in crate::ui) const RESUME_FROM_HISTORY: &str =
    "This session has ended. Use History › Resume to continue it.";

/// Bound on the sessions remembered as having nothing to resume.
const MAX_NO_CONVERSATION: usize = 4096;

/// Whether a transcript row's text is an error the CLI reported (claudemon
/// writes it as an Assistant row), not a reply.
fn says_error(text: &str) -> bool {
    text.trim_start().starts_with("⚠️ Error") || says_no_conversation(text)
}

/// A resume and what it carried, from the moment it goes out until its
/// conversation says whether it took ([`Workspace::watch_resumed`]).
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct ResumedDraft {
    pub session: String,
    /// What the composer held: given back if the resume did not take.
    pub draft: String,
    /// The message the resume carried, as its echo shows it.
    pub text: String,
    /// The conversation's last row when the resume went out (its key, role
    /// and text): the echo is a later row. `None` when nothing was shown.
    pub floor: Option<(u64, String, String)>,
    /// The session has been seen out of stopped since.
    pub live: bool,
}

impl ResumedDraft {
    /// The resume of `text` going out on `session`, with `rows` shown.
    pub(in crate::ui) fn sent(
        session: &str,
        text: String,
        rows: Option<&std::collections::VecDeque<Arc<wks_native::conversation::transcript::Row>>>,
    ) -> Self {
        Self {
            session: session.to_owned(),
            text,
            floor: rows
                .and_then(|rows| rows.back())
                .map(|row| (row.key, row.role.clone(), row.text.clone())),
            ..Default::default()
        }
    }

    fn echoes(&self, row: &wks_native::conversation::transcript::Row) -> bool {
        let draft = self.draft.trim();
        row.role == "You"
            && (row.text.trim() == self.text.trim()
                || (!draft.is_empty() && row.text.contains(draft)))
    }

    /// The rows after the resumed message's echo, once it shows. Rows
    /// keep their keys while the conversation stays read (new ones get
    /// higher keys), so the echo is the first after the floor; a re-read
    /// from scratch numbers them anew, and then it is the last that matches.
    fn after_echo<'a>(
        &self,
        rows: &'a std::collections::VecDeque<Arc<wks_native::conversation::transcript::Row>>,
    ) -> Option<Vec<&'a Arc<wks_native::conversation::transcript::Row>>> {
        let floor = self.floor.as_ref().filter(|(key, role, text)| {
            rows.iter().any(|row| {
                row.key == *key && row.role == *role && row.text.starts_with(text.as_str())
            })
        });
        let echo = match floor {
            Some((key, ..)) => rows
                .iter()
                .position(|row| row.key > *key && self.echoes(row))?,
            None => rows.iter().rposition(|row| self.echoes(row))?,
        };
        Some(rows.iter().skip(echo + 1).collect())
    }
}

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
    /// A session with nothing to resume is never paused: it reads Ended,
    /// whatever the open set says.
    pub(in crate::ui) fn display_state<'a>(&self, session: &'a Session) -> DisplayState<'a> {
        session.display_state(Overlays {
            paused: session.provider.resumable()
                && self.view.sessions.is_paused(session.id.as_str())
                && !self.nothing_to_resume(session),
            archived: self.archived(session.id.as_str()),
        })
    }

    /// The composer's next message resumes this stopped session from here:
    /// it is paused, or it was opened from History's Resume (the user's
    /// explicit ask, which nothing here vetoes: a CLI that finds nothing to
    /// resume says so on the receipt). Any other stopped session's message
    /// goes to the hub, which decides ([`Self::resumes_after_refusal`]).
    pub(in crate::ui) fn resumable(&self, session: &Session) -> bool {
        session.stopped()
            && session.provider.resumable()
            && (self.paused(session)
                || self.extras.resume_open.as_deref() == Some(session.id.as_str()))
    }

    /// A stopped session whose message goes to the hub (`sessions.sendMessage`)
    /// rather than resuming it here: the hub routes a former Lookout
    /// conversation's to the current one, a replaced manager's to its
    /// successor, and resumes one stopped for idleness itself. Only when it
    /// refuses the message as sent to a session that has ended is a plain
    /// resumable session resumed from here, with that message; never a
    /// Lookout conversation or a manager, whose messages the hub routes.
    pub(in crate::ui) fn resumes_after_refusal(&self, session: &Session) -> bool {
        session.stopped()
            && session.provider.resumable()
            && !session.lookout
            && !session.wake_target
            && !self.nothing_to_resume(session)
    }

    /// What the conversation shown says of `session`, once read: whether it
    /// holds anything, and whether the engine vouched that the session never
    /// wrote a transcript. `None` while it is not the one shown (or a
    /// child's is), or is still being read.
    fn shown_read(&self, session: &Session) -> Option<(bool, bool)> {
        let conversation = &self.view.conversation;
        (self.view.sessions.selected.as_ref() == Some(&session.id)
            && self.view.sessions.child.is_none()
            && !conversation.loading
            && conversation.transcript.seq.is_some())
        .then_some((
            !conversation.transcript.rows.is_empty(),
            conversation.transcript.never_written,
        ))
    }

    /// A stopped Claude session that never wrote a transcript: it stopped
    /// before its first message (started with none, then the app closed),
    /// so the CLI has no conversation to `--resume` and refuses one. It
    /// reads Ended in the list and the pane alike. Only the engine's word
    /// (`never_written` on its empty read) says so, never an empty read
    /// alone: a transcript that is only not found (another config dir, a
    /// crash, a linked machine) reads empty too, and that session may well
    /// resume. Learned when its conversation is read; one never opened is
    /// not known yet. Never one opened from History's Resume.
    pub(in crate::ui) fn nothing_to_resume(&self, session: &Session) -> bool {
        session.provider == Provider::Claude
            && session.stopped()
            && self.extras.resume_open.as_deref() != Some(session.id.as_str())
            && (self.extras.no_resume.contains(session.id.as_str())
                || self.shown_read(session).map_or_else(
                    || self.extras.no_conversation.contains(session.id.as_str()),
                    |(has, never_written)| !has && never_written,
                ))
    }

    /// The provider refused to resume `session` as having no conversation:
    /// it reads Ended from here on, the notice says why, and the draft the
    /// resume carried comes back to the composer.
    pub(in crate::ui) fn no_conversation_found(
        &mut self,
        session: &str,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mark_no_conversation(session);
        self.restore_resume_draft(session, draft, window, cx);
        cx.notify();
    }

    /// The provider found no conversation to resume `session`: it reads
    /// Ended from here on, and the notice says why.
    pub(in crate::ui) fn mark_no_conversation(&mut self, session: &str) {
        if self.extras.no_resume.len() < MAX_NO_RESUME {
            self.extras.no_resume.insert(session.to_owned());
            // Its agent is still exiting: over from here on all the same.
            self.extras.refused_live.insert(session.to_owned(), false);
            let mut view = self.view.clone();
            self.end_refused(&mut view);
            self.view = view;
        }
        if self.extras.resume_open.as_deref() == Some(session) {
            self.extras.resume_open = None;
        }
        self.extras.notice = NO_CONVERSATION_FOUND.into();
    }

    /// The CLI that refused a resume takes a moment to exit, and the engine
    /// has the session at its prompt until it does. That is not a session
    /// anyone can use: `view` shows it stopped from the refusal on, so it
    /// goes straight to Ended. Its real stop ends this, and so does a turn
    /// that starts after it rested (another agent runs it).
    pub(in crate::ui) fn end_refused(&mut self, view: &mut Arc<View>) {
        if self.extras.refused_live.is_empty() {
            return;
        }
        let roster = &view.sessions.roster;
        self.extras.refused_live.retain(|id, rested| {
            let Some(session) = roster.iter().find(|s| s.id.as_str() == id) else {
                return false;
            };
            *rested |= !session.working();
            !session.stopped() && !(*rested && session.working())
        });
        if self.extras.refused_live.is_empty() {
            return;
        }
        for session in Arc::make_mut(&mut Arc::make_mut(view).sessions.roster) {
            if self.extras.refused_live.contains_key(session.id.as_str()) {
                session.mode = Some(wks_native::kernel::SessionMode::Stopped);
            }
        }
    }

    /// A resume the hub took ([`Self::resume_with`]) is settled by what its
    /// conversation shows after the resumed message's echo: the provider's
    /// "No conversation found" (it had nothing to resume:
    /// [`Self::no_conversation_found`]), or a reply or tool call that is not
    /// an error (it took; the draft is let go). Being at work proves
    /// nothing: the engine marks every send Responding before the CLI has
    /// read a line, and its refusal comes after. Neither do rows from the
    /// session's earlier life, before the echo. A session that stops again
    /// with its echo shown and no refusal under it took too.
    pub(in crate::ui) fn watch_resumed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resumed) = self.extras.resumed_draft.as_mut() else {
            return;
        };
        let Some(session) = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id.as_str() == resumed.session)
        else {
            return;
        };
        let stopped = session.stopped();
        resumed.live |= !stopped;
        if !self.view.is_selected(&resumed.session)
            || self.view.sessions.child.is_some()
            || self.view.conversation.loading
        {
            return;
        }
        let Some(after) = resumed.after_echo(&self.view.conversation.transcript.rows) else {
            return;
        };
        let refused = after.iter().any(|row| says_no_conversation(&row.text));
        let took = !refused
            && (after.iter().any(|row| {
                (row.role == "Assistant" || row.role == "Tool") && !says_error(&row.text)
            }) || (resumed.live && stopped));
        if refused {
            let resumed = self.extras.resumed_draft.take().unwrap_or_default();
            self.no_conversation_found(&resumed.session, resumed.draft, window, cx);
        } else if took {
            self.extras.resumed_draft = None;
        }
    }

    /// What the composer of this stopped session says a message does, on
    /// its hint line; a refused send says the first of these too.
    pub(in crate::ui) fn stopped_hint(&self, session: &Session) -> &'static str {
        if self.extras.no_resume.contains(session.id.as_str()) && self.nothing_to_resume(session) {
            NO_CONVERSATION_FOUND
        } else if self.nothing_to_resume(session) {
            NOTHING_TO_RESUME
        } else if self.resumable(session) || self.resumes_after_refusal(session) {
            "Ready · sending resumes this session"
        } else if session.lookout {
            "Ended · sending goes to the Lookout's current conversation"
        } else if session.wake_target && session.provider.resumable() {
            "Ended · use History › Resume to continue it"
        } else if !session.provider.resumable() {
            "Ended. This provider can't be resumed from here."
        } else {
            "Ended"
        }
    }

    /// Remember what the shown conversation said of a stopped session
    /// (see [`Self::nothing_to_resume`]), for the list once it is left.
    pub(in crate::ui) fn note_conversation_read(&mut self) {
        let Some(session) = self.selected_session() else {
            return;
        };
        let id = session.id.to_string();
        match self.shown_read(session) {
            Some((false, true)) if session.stopped() => {
                if self.extras.no_conversation.len() < MAX_NO_CONVERSATION {
                    self.extras.no_conversation.insert(id);
                }
            }
            Some(_) => {
                self.extras.no_conversation.remove(&id);
            }
            None if !session.stopped() => {
                self.extras.no_conversation.remove(&id);
            }
            None => {}
        }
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
        self.extras.prewarm_asked = Some(session.id.to_string());
        self.sync_prewarm();
        cx.notify();
    }

    /// The session's status label, with an open session that stopped (the
    /// app's or host's closing) reading as paused rather than ended.
    /// The session ended a turn no client of this hub has opened since, and
    /// is not busy again (a decision or a new turn outranks it). A turn this
    /// window already asked the hub to mark seen (it is being looked at) is
    /// seen here at once, not after the hub's round trip: the row does not
    /// flash Finished in Needs you meanwhile.
    pub(in crate::ui) fn finished_unseen(&self, session: &Session) -> bool {
        let Some(at) = self.view.sessions.unseen_since(session.id.as_str()) else {
            return false;
        };
        !session.busy()
            && !session.starting()
            && self
                .seen_sent
                .as_ref()
                .is_none_or(|(id, sent)| id != session.id.as_str() || *sent != at)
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
    /// anything typed while the launch was out. What was typed by editing
    /// the draft still shown (it starts with the draft) already holds it,
    /// and comes back alone. A conversation the user has left since gets it
    /// back as its saved draft.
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
        } else if typed.trim_start().starts_with(draft.trim()) {
            typed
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

    /// A send or resume the hub took has sent its draft: the composer
    /// still holding it (unchanged, or with text typed onto it while the
    /// send was out) keeps only what was added, so Enter sends that and
    /// never the sent message again. Anything else typed is left as it is.
    pub(in crate::ui) fn drop_sent_draft(
        &mut self,
        session: &str,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = draft.trim();
        if draft.is_empty() {
            return;
        }
        let shown = self.view.is_selected(session);
        let typed = if shown {
            self.composer.read(cx).value().to_string()
        } else {
            self.drafts.get(session).cloned().unwrap_or_default()
        };
        let Some(added) = typed.trim_start().strip_prefix(draft) else {
            return;
        };
        let added = added.trim().to_owned();
        if shown {
            self.composer
                .update(cx, |input, cx| input.set_value(added, window, cx));
        } else if added.is_empty() {
            self.drafts.remove(session);
        } else {
            self.drafts.insert(session.to_owned(), added);
        }
    }

    /// A message the hub refused because its session has ended: a plain
    /// resumable session still on screen resumes from here with that
    /// message (see [`Self::resumes_after_refusal`]), and the draft moves
    /// to its bubble, coming back if the resume is refused in turn. Any
    /// other refusal leaves the draft in the composer, where a refused send
    /// always leaves it. Says whether it resumed.
    pub(in crate::ui) fn resume_after_refusal(
        &mut self,
        next: &View,
        receipt: &wks_native::sessions::state::ActionReceipt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !resumable_refusal(receipt) {
            return false;
        }
        // Text alone: a message with images was not resumable from here
        // before either (a resume carries path markers, not uploads).
        let (Action::Send(text) | Action::SendNow(text)) = &receipt.action else {
            return false;
        };
        let id = receipt.session.as_str();
        if !next.is_selected(id)
            || next.sessions.child.is_some()
            || self.resuming.is_some()
            || next.launch.creating
        {
            return false;
        }
        let Some(session) = next.sessions.roster.iter().find(|s| s.id.as_str() == id) else {
            return false;
        };
        if !self.resumes_after_refusal(session) {
            // One whose messages the hub routes (a manager, a Lookout
            // conversation), refused as ended: History's Resume continues
            // it, never this composer.
            if session.stopped() && (session.wake_target || session.lookout) {
                self.extras.notice = RESUME_FROM_HISTORY.into();
            }
            return false;
        }
        let session = session.clone();
        // The draft that was sent moves to the bubble. Whatever was typed
        // since it went (an edit, a next message) is not that draft: it
        // stays in the composer, and only an unchanged draft is cleared.
        let typed = self.composer.read(cx).value().to_string();
        let sent = self.extras.sent_drafts.get(id).cloned();
        let unchanged = sent.as_ref().is_none_or(|sent| *sent == typed);
        let draft = sent.unwrap_or(typed);
        self.resume_with(&session, text.clone(), cx);
        if self.resuming.as_deref() != Some(id) {
            return false;
        }
        self.drafts.remove(id);
        self.resume_draft = Some(draft);
        if unchanged {
            self.composer
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        true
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
        let shown = (self.view.is_selected(session.id.as_str())
            && self.view.sessions.child.is_none()
            && !self.view.conversation.loading)
            .then_some(&self.view.conversation.transcript.rows);
        let echo = ResumedDraft::sent(session.id.as_str(), text.clone(), shown);
        let request = resume_request(session, text);
        match request
            .params()
            .and_then(|_| self.controller.command(Command::Create(request)))
        {
            Ok(()) => {
                self.resuming = Some(session.id.to_string());
                self.extras.resume_echo = Some(echo);
                self.spawn_wait.begin();
                // That launch adopts the session's pre-warm, if any.
                self.extras.prewarm_asked = None;
                self.extras.prewarm_sent = None;
            }
            Err(error) => self.extras.notice = format!("{RESUME_FAILED}{error}"),
        }
        cx.notify();
    }

    /// The paused session this window wants pre-warmed: the one asked for
    /// (opened to resume, or its composer focused) while it is still the
    /// conversation shown and still a paused Claude stream session on this
    /// hub, and the hub's setting is not known to be off.
    pub(in crate::ui) fn prewarm_wanted(&self) -> Option<Session> {
        let asked = self.extras.prewarm_asked.as_deref()?;
        if self.screen != Screen::Conversation
            || self.view.sessions.child.is_some()
            || self.resuming.is_some()
            || self.view.launch.creating
            || !self.view.shell.connected
            || !self.view.may_call(methods::LAUNCH_PREWARM)
            || self.hub_value().is_some_and(|s| !s.prewarm_resume)
        {
            return None;
        }
        self.selected_session()
            .filter(|s| s.id.as_str() == asked)
            .filter(|s| {
                s.provider == Provider::Claude
                    && s.transport == Transport::Stream
                    && !s.lookout
                    && wks_native::topology::federation::host_of(s.id.as_str()).is_none()
                    && self.resumable(s)
            })
            .cloned()
    }

    /// The composer's text changed. A composer focused while its session
    /// ran and still focused once it paused (idle shutdown) never takes
    /// focus again, so focus alone would never ask for this session: the
    /// first text typed into it while it is paused does, when nothing has
    /// been asked or sent yet. Only text the user types counts: the
    /// composer must hold focus and text (a draft put back by a switch, or
    /// the composer cleared after a send, while unfocused is no ask), and
    /// the pause itself still asks nothing.
    pub(in crate::ui) fn prewarm_on_typing(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.extras.prewarm_asked.is_some() || self.extras.prewarm_sent.is_some() {
            return;
        }
        let composer = self.composer.read(cx);
        if composer.value().is_empty() || !composer.focus_handle(cx).is_focused(window) {
            return;
        }
        // Only a session this composer resumes itself: a message to one the
        // user ended goes to the hub, which may route it elsewhere.
        let Some(session) = self.selected_session().filter(|s| self.resumable(s)) else {
            return;
        };
        self.extras.prewarm_asked = Some(session.id.to_string());
        self.sync_prewarm();
    }

    /// Tell the controller which session to keep warm when that changed: a
    /// switch elsewhere, another screen, or the session no longer paused
    /// discards the pre-warm (the hub's idle deadline is the backstop).
    pub(in crate::ui) fn sync_prewarm(&mut self) {
        // Asked while it was running (its composer focused mid-turn, say):
        // nobody asked to warm a paused session. Idle shutdown pausing it
        // later must not read as that ask and start it straight back up.
        if self.selected_session().is_some_and(|s| {
            Some(s.id.as_str()) == self.extras.prewarm_asked.as_deref() && !s.stopped()
        }) {
            self.extras.prewarm_asked = None;
        }
        let wanted = self.prewarm_wanted();
        if wanted.is_none()
            && self.extras.prewarm_asked.is_some()
            && self.selected_session().map(|s| s.id.as_str())
                != self.extras.prewarm_asked.as_deref()
        {
            // Asked for a session no longer open: coming back asks again.
            self.extras.prewarm_asked = None;
        }
        let id = wanted.as_ref().map(|s| s.id.to_string());
        if id == self.extras.prewarm_sent {
            return;
        }
        let request = wanted.map(|session| resume_request(&session, String::new()));
        if self.controller.command(Command::Prewarm(request)).is_ok() {
            self.extras.prewarm_sent = id;
        }
    }
}

/// The launch that resumes `session` with `text`: on its provider, model and
/// access. A pre-warm asks for the same launch with no text, so the resume
/// that follows adopts it.
pub(in crate::ui) fn resume_request(session: &Session, text: String) -> NewSession {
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
    NewSession {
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
    }
}
