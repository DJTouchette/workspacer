//! Paused sessions, from the hub's shared open set (`sessionOpen`). The hub
//! keeps that set for every client: a session stays open (and in the roster,
//! however long ago it stopped) until it is hidden, which here means
//! archived. One the hub saw end on purpose (by you or by its agent) is also
//! marked `ended` and reads Ended; one stopped by the app or host closing is
//! not, and reads Paused. This device keeps no list of its own and reads
//! nothing back by id. See docs/session-roster.md.
use super::*;
use crate::ui::sessions::sent::SentDraft;
use std::collections::VecDeque;
use wks_native::conversation::transcript::Row;
use wks_native::kernel::{Transport, methods};
use wks_native::sessions::child_agents::Delegated;
pub(in crate::ui) use wks_native::sessions::resumes::says_no_conversation;
use wks_native::sessions::resumes::{Fate, is_genuine, is_refusal};

/// Prefix of the notice a failed resume leaves on the conversation.
pub(in crate::ui) const RESUME_FAILED: &str = "Could not resume this session: ";

/// What a session with nothing to resume says of a message.
pub(in crate::ui) const NOTHING_TO_RESUME: &str =
    "Ended before its first message: nothing to resume. Start a new session instead.";

/// What a session deleted from History says of a message.
pub(in crate::ui) const DELETED: &str =
    "This session was deleted from History. Start a new session instead.";

/// What a session the provider found no conversation for says: it reads
/// Ended, its draft kept.
pub(in crate::ui) const NO_CONVERSATION_FOUND: &str =
    "Nothing to resume: Claude has no conversation for this session. Start a new session instead.";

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

/// What a refused message says when the hub routed it to another session,
/// the one that took this one's place (`None` when it is not listed), and
/// that one has ended.
pub(in crate::ui) fn routed_to_ended(session: Option<&Session>) -> String {
    match session {
        Some(session) => format!(
            "{} took this one's place and has ended. Open it to resume it; your message is still here.",
            session.title()
        ),
        None => "The session that took this one's place has ended. Use History › Resume to continue that one; your message is still here.".into(),
    }
}

/// Bound on the sessions remembered as having nothing to resume.
const MAX_NO_CONVERSATION: usize = 4096;

/// A resumed session stopped before the provider was seen to read the
/// message.
pub(in crate::ui) const RESUME_STOPPED: &str =
    "The session stopped before it read your message. It is back in the composer.";

/// The same, when nothing the hub said settles whether it was read: its
/// words do not claim that it was not.
pub(in crate::ui) const RESUME_UNSURE: &str = "The session has stopped, and nothing shows whether it read your message. The message is back in the composer: check the conversation before you send it again.";

/// What a session whose CLI exited before anything was written says, `why`
/// being the CLI's own last words.
fn couldnt_start(session: &Session, why: &str) -> String {
    let why = why.trim_end_matches('.');
    format!("{} couldn’t start: {why}", session.provider.label())
}

/// The same as a notice, once the message it was sent is back.
fn not_started(session: &Session) -> String {
    let why = session.status.start_failed.as_deref();
    let what = couldnt_start(session, why.unwrap_or("it exited"));
    format!("{what}. Your message is back in the composer: send it to try again.")
}

/// The conversation shown has the agent at work after its last refusal: a
/// later resume (from here or anywhere) found it.
fn found_since_refused(rows: &VecDeque<Arc<Row>>) -> bool {
    rows.iter()
        .rposition(|row| is_refusal(row))
        .is_some_and(|refused| rows.iter().skip(refused + 1).any(|row| is_genuine(row)))
}

/// The hub decides where a message to `session` goes: a manager may have
/// been replaced and a Lookout conversation reset, and only the hub knows.
/// Not a linked machine's: its hub takes ours for a Peer, whose messages
/// wake nothing there, so that one is resumed by name as any session is.
fn hub_routes(session: &Session) -> bool {
    (session.wake_target || session.lookout)
        && wks_native::topology::federation::host_of(session.id.as_str()).is_none()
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
    /// whatever the open set says. One the hub is being asked to resume with
    /// a message reads Starting from the send on.
    pub(in crate::ui) fn display_state<'a>(&self, session: &'a Session) -> DisplayState<'a> {
        let paused = self.left_paused(session);
        if paused && self.sent_to_resume(session) {
            return DisplayState::Starting;
        }
        session.display_state(Overlays {
            paused,
            archived: self.archived(session.id.as_str()),
        })
    }

    fn left_paused(&self, session: &Session) -> bool {
        session.stopped()
            && session.provider.resumable()
            && if wks_native::topology::federation::host_of(session.id.as_str()).is_some() {
                session.status.paused
            } else {
                self.view.sessions.is_paused(session.id.as_str())
            }
            && !self.nothing_to_resume(session)
    }

    /// A message to this one is with the hub, which resumes it (a former
    /// Lookout conversation is not the one that starts).
    fn sent_to_resume(&self, session: &Session) -> bool {
        hub_routes(session)
            && self.view.sessions.sending_to(&session.id)
            && (!session.lookout || self.current_lookout(session))
    }

    fn current_lookout(&self, session: &Session) -> bool {
        let lookout = self.view.sessions.lookout();
        lookout.is_some_and(|l| l.session_id.as_ref() == Some(&session.id))
    }

    /// The composer's next message resumes this stopped session from here:
    /// it is paused, or it was opened from History's Resume (the user's
    /// explicit ask, which nothing here vetoes: a CLI that finds nothing to
    /// resume says so on the receipt). Any other stopped session's message
    /// goes to the hub, which decides ([`Self::resumes_after_refusal`]), and
    /// so does a paused manager's or Lookout conversation's
    /// ([`Self::hub_routes`]). One whose start failed is started again from
    /// here ([`Self::start_failed`]).
    pub(in crate::ui) fn resumable(&self, session: &Session) -> bool {
        session.stopped()
            && session.provider.resumable()
            && (self.paused(session) && !hub_routes(session)
                || self.start_failed(session).is_some()
                || self.extras.resume_open.as_deref() == Some(session.id.as_str()))
    }

    /// A paused manager or Lookout conversation the user has not asked to
    /// resume by name: the hub resumes it with the message, or the one that
    /// took its place.
    pub(in crate::ui) fn hub_resumes(&self, session: &Session) -> bool {
        self.left_paused(session) && hub_routes(session) && !self.resumable(session)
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

    /// Why this stopped session never started, as the engine says: its CLI
    /// exited before anything was written. There is nothing to resume and
    /// nothing to lose: its next message starts it anew, as the same session
    /// (its name, folder, ticket and links stay). Not a Lookout
    /// conversation's, whose messages the hub routes.
    pub(in crate::ui) fn start_failed<'a>(&self, session: &'a Session) -> Option<&'a str> {
        let why = session.status.start_failed.as_deref()?;
        (session.stopped() && !session.lookout).then_some(why)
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
    /// says so (`neverWritten` on its row, or `never_written` on its empty
    /// read), never an empty read alone: a transcript that is only not found
    /// (another config dir, a crash, a linked machine) reads empty too, and
    /// that session may well resume. An older engine says it only when the
    /// conversation is read; one never opened is not known yet then. Never
    /// one that shows a conversation, or was opened from History's Resume.
    pub(in crate::ui) fn nothing_to_resume(&self, session: &Session) -> bool {
        self.deleted(session)
            || session.provider == Provider::Claude
                && session.stopped()
                && self.start_failed(session).is_none()
                && self.extras.resume_open.as_deref() != Some(session.id.as_str())
                && (self.refused(session)
                    || self.shown_read(session).map_or_else(
                        || {
                            session.status.never_written
                                || self.extras.no_conversation.contains(session.id.as_str())
                        },
                        |(has, never_written)| {
                            !has && (never_written || session.status.never_written)
                        },
                    ))
    }

    /// The session shown was opened from a list read before it was deleted
    /// from History.
    pub(in crate::ui) fn deleted(&self, session: &Session) -> bool {
        session.stopped()
            && self.view.conversation.transcript.deleted
            && self.shown_read(session).is_some_and(|(has, _)| !has)
    }

    /// What the pane says of a stopped session whose chat was read and holds
    /// nothing, where that may be for its age ([`Provider::empty_chat`]).
    pub(in crate::ui) fn empty_chat(&self, session: &Session) -> Option<&'static str> {
        let (has, _) = self.shown_read(session)?;
        session.provider.empty_chat().filter(|_| !has)
    }

    /// What a message to a session with [nothing to
    /// resume](Self::nothing_to_resume) says.
    pub(in crate::ui) fn why_nothing_to_resume(&self, session: &Session) -> &'static str {
        if self.deleted(session) {
            DELETED
        } else {
            NOTHING_TO_RESUME
        }
    }

    /// The provider refused the session's last resume as having no
    /// conversation: this window saw it, or the engine says so.
    fn refused(&self, session: &Session) -> bool {
        self.extras.no_resume.contains(session.id.as_str()) || session.status.resume_refused
    }

    /// The provider refused to resume `session` as having no conversation:
    /// it reads Ended from here on, the notice says why, and the draft the
    /// resume carried comes back to the composer.
    pub(in crate::ui) fn no_conversation_found(
        &mut self,
        session: &str,
        sent: &SentDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mark_no_conversation(session);
        self.restore_sent_draft(session, sent, window, cx);
        cx.notify();
    }

    /// The provider found no conversation to resume `session`: it reads
    /// Ended from here on, and the notice says why (its composer's hint does
    /// when another session is shown).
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
        if self.view.is_selected(session) {
            self.extras.notice = NO_CONVERSATION_FOUND.into();
        }
    }

    /// The CLI that refused a resume takes a moment to exit, and the engine
    /// has the session at its prompt until it does. That is not a session
    /// anyone can use: `view` shows it stopped from the refusal on, so it
    /// goes straight to Ended. Its real stop ends this, and so does a turn
    /// that starts after it rested (another agent runs it). A conversation
    /// that shows the agent at work since takes the refusal back whole.
    pub(in crate::ui) fn end_refused(&mut self, view: &mut Arc<View>) {
        if let Some(id) = view.sessions.selected.as_ref()
            && self.extras.no_resume.contains(id.as_str())
            && view.sessions.child.is_none()
            && !view.conversation.loading
            && found_since_refused(&view.conversation.transcript.rows)
        {
            self.forget_refusal(id.as_str());
        }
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

    /// The provider has this session's conversation after all.
    fn forget_refusal(&mut self, session: &str) {
        self.extras.no_resume.remove(session);
        self.extras.refused_live.remove(session);
    }

    /// The hub delivered `sent`. One that resumed a session keeps its draft
    /// like a resume from here ([`Self::settle_resumes`]): its provider may
    /// yet find no conversation, and then it comes back. One that went to
    /// another session (the one that took this one's place) is followed
    /// there.
    pub(in crate::ui) fn hub_delivered(
        &mut self,
        receipt: &wks_native::sessions::state::ActionReceipt,
        sent: SentDraft,
        cx: &mut Context<Self>,
    ) {
        let from = receipt.session.as_str();
        let went_to = receipt.delivered.went_to.as_ref();
        if receipt.delivered.resumed {
            self.extras.resumed.insert(receipt.number, sent.cleared());
        }
        let Some(target) = went_to else {
            return;
        };
        let roster = &self.view.sessions.roster;
        if let Some(session) = roster.iter().find(|s| s.id == *target) {
            self.extras.notice =
                format!("Sent to {}, which took this one's place.", session.title());
            if self.writes_to(from) && self.view.sessions.child.is_none() {
                self.command(Command::Select(target.clone()), cx);
            }
        }
        cx.notify();
    }

    /// What became of the resumes this window sent, as the controller knows
    /// it: one that was read lets its draft go; any other gives it back to
    /// its session's composer, and says why.
    pub(in crate::ui) fn settle_resumes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extras.resumed.is_empty() {
            return;
        }
        let view = self.view.clone();
        // The newest first: each goes ahead of what is there.
        for settled in view.sessions.resumes_settled.iter().rev() {
            let Some(sent) = self.extras.resumed.remove(&settled.number) else {
                continue;
            };
            let session = settled.session.as_str();
            let words = match settled.fate {
                Fate::Read => {
                    self.forget_refusal(session);
                    continue;
                }
                Fate::NoConversation => {
                    self.no_conversation_found(session, &sent, window, cx);
                    continue;
                }
                Fate::Unread => RESUME_STOPPED.to_owned(),
                Fate::Unsure => RESUME_UNSURE.to_owned(),
                Fate::NotStarted => {
                    let mut roster = view.sessions.roster.iter();
                    let session = roster.find(|s| s.id == settled.session);
                    session.map_or_else(|| RESUME_STOPPED.into(), not_started)
                }
            };
            if sent.is_empty() {
                continue;
            }
            self.extras.notice = if self.view.is_selected(session) {
                words
            } else {
                // Its composer is not the one on screen.
                let mut roster = view.sessions.roster.iter();
                let title = roster.find(|s| s.id == settled.session).map(|s| s.title());
                format!("{}: {words}", title.unwrap_or("Another session"))
            };
            self.restore_sent_draft(session, &sent, window, cx);
            cx.notify();
        }
    }

    /// The linked machine of `session`, if this hub may not send work there:
    /// then nothing from here resumes it.
    pub(in crate::ui) fn no_work_there<'a>(&self, session: &'a Session) -> Option<&'a str> {
        let host = wks_native::topology::federation::host_of(session.id.as_str())?;
        let link = self.view.topology.peers.links.get(host)?;
        link.no_work.then_some(host)
    }

    /// What the composer of this stopped session says a message does, on
    /// its hint line; a refused send says the first of these too.
    pub(in crate::ui) fn stopped_hint(&self, session: &Session) -> String {
        if self.lost_folder(session).is_some() {
            return "Ended · its folder is gone".into();
        }
        if let Some(host) = self.no_work_there(session)
            && (self.resumable(session) || self.resumes_after_refusal(session))
            && !self.nothing_to_resume(session)
        {
            return format!("Stopped · resume it on {host}: this hub may not send work there");
        }
        if let Some(why) = self.start_failed(session) {
            return format!("{} · sending tries again", couldnt_start(session, why));
        }
        let resumes = self.resumable(session) || self.resumes_after_refusal(session);
        if let Some(why) = session.status.exit_reason.as_deref()
            && resumes
            && !self.nothing_to_resume(session)
        {
            let provider = session.provider.label();
            return format!("{provider} stopped: {why} · sending resumes this session");
        }
        if self.refused(session) && self.nothing_to_resume(session) {
            NO_CONVERSATION_FOUND
        } else if self.nothing_to_resume(session) {
            self.why_nothing_to_resume(session)
        } else if resumes {
            "Ready · sending resumes this session"
        } else if self.hub_resumes(session) && !session.lookout {
            "Ready · sending resumes this manager, or reaches the one that replaced it"
        } else if self.hub_resumes(session) && self.current_lookout(session) {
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
        .into()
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
        if self.send_to_window(session.id.as_str(), cx, |chat, window, cx| {
            chat.open_to_resume(session, window, cx)
        }) {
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

    /// The way to the session the notice `text` is about, resumed from there
    /// ([`Self::open_to_resume`]).
    pub(in crate::ui) fn notice_opens(
        &self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (_, id) = self
            .extras
            .notice_session
            .as_ref()
            .filter(|n| n.0 == text)?;
        let roster = &self.view.sessions.roster;
        let session = roster.iter().find(|s| s.id == *id)?.clone();
        Some(
            self.quiet_button("notice-open-session", "Open", IconName::ArrowRight, true)
                .debug_selector(|| "notice-open-session".into())
                .py_1()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.extras.notice.clear();
                    this.extras.notice_session = None;
                    this.open_to_resume(&session, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// When the session ended a turn no client of this hub has opened since, and
    /// is not busy again (a decision or a new turn outranks it). A turn this
    /// window already asked the hub to mark seen (it is being looked at) is
    /// seen here at once, not after the hub's round trip: the row does not
    /// flash Finished in Needs you meanwhile.
    pub(in crate::ui) fn finished_unseen(&self, session: &Session) -> Option<i64> {
        let at = self.view.sessions.unseen_since(session.id.as_str())?;
        let marked = self
            .seen_sent
            .as_ref()
            .is_none_or(|(id, sent)| id != session.id.as_str() || *sent != at);
        wks_native::kernel::sidebar::status::finished_unseen(
            session.life(),
            marked,
            self.refused(session),
            self.start_failed(session).is_some(),
        )
        .then_some(at)
    }

    /// The session's status label, with an open session that stopped (the
    /// app's or host's closing) reading as paused rather than ended.
    pub(in crate::ui) fn status_of<'a>(&self, session: &'a Session, p: Palette) -> (&'a str, u32) {
        let word = wks_native::kernel::sidebar::status::status(
            session.life(),
            wks_native::kernel::sidebar::status::Facts {
                start_failed: self.start_failed(session).is_some(),
                finished_unseen: self.view.shell.connected
                    && self.finished_unseen(session).is_some(),
                turn: session.last_turn.as_ref().map(|turn| turn.outcome),
                delegated: self.delegated(session),
                paused: self.left_paused(session),
                archived: self.archived(session.id.as_str()),
            },
        );
        // A paused session the hub is being asked to resume reads Starting
        // from the send on, before the hub says so.
        if word.label == "Paused" && self.sent_to_resume(session) {
            return state_label(DisplayState::Starting, p);
        }
        (word.label, tone_color(word.tone, p))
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
            && wks_native::kernel::sidebar::status::shows_working(
                session.life(),
                self.delegated(session),
            )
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
        // Refused by another session, the one the hub routed it to: that is
        // the one to resume, by name, and this one never is.
        if let Some(target) = receipt.delivered.went_to.as_ref() {
            if next.is_selected(receipt.session.as_str()) {
                let roster = &next.sessions.roster;
                let session = roster.iter().find(|s| s.id == *target);
                self.extras.notice = routed_to_ended(session);
                self.extras.notice_session =
                    session.map(|s| (self.extras.notice.clone(), s.id.clone()));
            }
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
        let sent = self.take_sent(id);
        let mut sent = sent.unwrap_or_else(|| SentDraft::new(text.clone(), text.clone()));
        let unchanged = sent.added(&self.draft_of(id, cx)) == Some("");
        if unchanged {
            sent = sent.cleared();
        }
        self.resume_with(&session, sent, cx);
        if self.resuming.as_deref() != Some(id) {
            return false;
        }
        if unchanged {
            self.set_draft_of(id, String::new(), window, cx);
        }
        // A resting chat's text is another's to keep.
        if self.writes_to(id) {
            self.unsent_mut().drafts.remove(id);
            // What was added to it is still in the composer, to be put away
            // anew.
            self.extras.put_away = None;
        }
        true
    }

    /// Resume a paused session with `sent` as its next message: the same
    /// session continues (same id, same conversation) on its provider, model
    /// and access. Errors come back on the spawn receipt.
    pub(in crate::ui) fn resume_with(
        &mut self,
        session: &Session,
        sent: SentDraft,
        cx: &mut Context<Self>,
    ) {
        let request = resume_request(session, sent.message.clone());
        match request
            .params()
            .and_then(|_| self.controller.command(Command::Create(request)))
        {
            Ok(()) => {
                self.resuming = Some(session.id.to_string());
                self.extras.resume_out = Some((session.id.to_string(), sent));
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
                    && self.start_failed(s).is_none()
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
    let sandboxed = wks_native::launch::handoff::sandboxed(session);
    let permission = match session.access_mode() {
        // A sandboxed Codex session comes back as it ran, never wider.
        _ if sandboxed.is_some() => sandboxed.map(Into::into).unwrap_or_default(),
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
        worktree_base: None,
        profile_id: None,
        // The hub keeps a resumed session's link from its own record.
        continues_from: None,
        account_from: None,
        references: Vec::new(),
        // The hub knows a review by its folder.
        review: None,
    }
}
