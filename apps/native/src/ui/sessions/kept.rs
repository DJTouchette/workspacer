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
use wks_native::conversation::{reading::Anchor, transcript::Row};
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

/// Bound on the resumes watched at once.
const MAX_RESUMES: usize = 64;

/// The CLI's own error (claudemon writes it as an Assistant row starting
/// with these words), not a reply.
fn is_error(row: &Row) -> bool {
    row.role == "Assistant" && row.text.trim_start().starts_with("⚠️ Error")
}

/// The CLI refusing a resume as having no conversation. Only its own error
/// row says so: a thought, a tool's output, a reply or a message of yours
/// may well quote the words.
fn is_refusal(row: &Row) -> bool {
    is_error(row) && says_no_conversation(&row.text)
}

/// The agent at work: a reply, a tool call or a question. Only a session
/// whose conversation the CLI found writes one.
fn is_genuine(row: &Row) -> bool {
    match row.role.as_str() {
        "Assistant" => !is_error(row),
        "Tool" | "Questions" => true,
        _ => false,
    }
}

/// Something only a turn writes, where [`is_genuine`] is strict: a thought,
/// a command's output, a compaction, or the turn's own error (a rate limit,
/// an interrupt). Under a message, it says that message was read. Not a
/// notice of the driver's, which may come before the provider reads a line.
fn is_answer(row: &Row) -> bool {
    match row.role.as_str() {
        "Assistant" => !is_refusal(row),
        "Tool" | "Tool result" | "Tool error" | "Questions" | "Plan" | "Thinking"
        | "Compaction" | "Command output" | "Command error" => true,
        _ => false,
    }
}

/// The conversation shown has the agent at work after its last refusal: a
/// later resume (from here or anywhere) found it.
fn found_since_refused(rows: &VecDeque<Arc<Row>>) -> bool {
    rows.iter()
        .rposition(|row| is_refusal(row))
        .is_some_and(|refused| rows.iter().skip(refused + 1).any(|row| is_genuine(row)))
}

/// Where a session's conversation ended when its resume went out.
#[derive(Clone, Debug, Default)]
enum Floor {
    /// It was not on screen, or still being read: not known.
    #[default]
    Unread,
    /// It was empty: every row is the resume's.
    Empty,
    /// After this row.
    After { key: u64, anchor: Anchor },
}

/// A resume and what it carried, one per session, from the moment it goes
/// out until its conversation says whether it took
/// ([`Workspace::watch_resumes`]).
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct Resume {
    pub session: String,
    /// The draft it took: given back if the resume did not take. Its
    /// `message` is what the resume carried, as its echo shows it; empty
    /// when the session was resumed with nothing to say.
    pub sent: SentDraft,
    /// When the hub took it; until then its receipt is awaited.
    pub taken: Option<std::time::Instant>,
    /// The hub reported the session running since it took it: what the
    /// roster says from then on is of the life it started. (A row that says
    /// stopped before that may be the one from before the resume, and one
    /// that says Starting is this client's own.)
    up: bool,
    /// Never seen up, but a roster read begun
    /// [`wks_native::sessions::state::UNCONFIRMED_AFTER`] after the hub took
    /// it has landed: the row is of that life by then too, one too short to
    /// be seen running.
    late: bool,
    /// The row named the last resume refused, before this one: until the
    /// hub reports the session up without it, that is not this one's.
    refused_before: bool,
    floor: Floor,
    /// The session's last activity before the resume, by its own host's
    /// clock, as the times in its transcript are: a row dated later is the
    /// resume's. Never held to this machine's clock, which may differ.
    before: Option<i64>,
}

/// Where a resume's message is in the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Right above this row, and whether it is certain that what follows is
    /// this resume's and not an earlier life's.
    Above(usize, bool),
    /// It is not there.
    Missing,
    /// The same words are there, from this resume or from before it.
    Unplaced,
}

/// What a resume's conversation says of it so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// The provider found no conversation to resume.
    Refused,
    /// The agent went to work.
    Took,
    /// The message is there and nothing under it yet; whether the provider
    /// has it, not just the engine that was to hand it over.
    Echoed { delivered: bool },
    /// Nothing of the resume is there.
    Absent,
    /// Rows that may be the resume's or older.
    Unknown,
}

impl Resume {
    /// The resume going out on `session`, `row` in the roster, with `rows`
    /// shown (`None` when its conversation is not on screen or not read yet).
    pub(in crate::ui) fn new(
        session: &str,
        row: Option<&Session>,
        sent: SentDraft,
        rows: Option<&VecDeque<Arc<Row>>>,
    ) -> Self {
        let floor = match rows {
            None => Floor::Unread,
            Some(rows) => rows.back().map_or(Floor::Empty, |row| Floor::After {
                key: row.key,
                anchor: Anchor::at(rows, rows.len() - 1).unwrap_or_default(),
            }),
        };
        Self {
            session: session.to_owned(),
            sent,
            floor,
            refused_before: row.is_some_and(|row| row.status.resume_refused),
            before: row
                .filter(|row| row.stopped())
                .and_then(|row| row.telemetry.last_activity_ms),
            ..Default::default()
        }
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(in crate::ui) fn seen_live(&mut self) {
        self.up = true;
    }

    /// The hub's row for its session, `late` when it is certainly not from
    /// before the resume. Says whether that row names this resume refused.
    fn hear(&mut self, session: &Session, late: bool) -> bool {
        let refused = session.status.resume_refused;
        if session.reported_up() {
            self.up = true;
            self.refused_before &= refused;
        } else if !self.up {
            self.refused_before |= refused;
        }
        self.late |= late;
        // The engine clears the word as a stream life starts, so one still
        // there by then is this life's.
        let current = self.late && session.stopped() && session.transport.is_stream();
        refused && ((self.up && !self.refused_before) || current)
    }

    /// The session it started has stopped.
    fn over(&self, session: &Session) -> bool {
        (self.up || self.late) && session.stopped()
    }

    fn echoes(&self, row: &Row) -> bool {
        let draft = self.sent.draft.trim();
        // A slash command is echoed as one.
        matches!(row.role.as_str(), "You" | "Command")
            && (row.text.trim() == self.sent.message.trim()
                || (!draft.is_empty() && row.text.contains(draft)))
    }

    /// The first row after what was shown when the resume went out, when
    /// that is still to be found.
    fn floor(&self, rows: &VecDeque<Arc<Row>>) -> Option<usize> {
        match &self.floor {
            Floor::Empty => Some(0),
            // Rows keep their keys while the conversation stays read; one
            // read from scratch numbers them anew.
            Floor::After { key, anchor } => rows
                .iter()
                .position(|row| {
                    row.key == *key
                        && row.role == anchor.role
                        && row.text.starts_with(&anchor.prefix)
                })
                .or_else(|| anchor.locate(rows))
                .map(|ix| ix + 1),
            Floor::Unread => None,
        }
    }

    /// Where the resumed message is among `rows`.
    fn place(&self, rows: &VecDeque<Arc<Row>>) -> Place {
        let silent = self.sent.message.trim().is_empty();
        if let Some(floor) = self.floor(rows) {
            if silent {
                return Place::Above(floor, true);
            }
            let echo = rows.iter().skip(floor).position(|row| self.echoes(row));
            return echo.map_or(Place::Missing, |echo| Place::Above(floor + echo + 1, true));
        }
        // No telling where it began. The last row that matches may be the
        // same words from before ("continue"), so its own time, or that of
        // a row under it, has to place it.
        let from = if silent {
            // A refusal at the very end holds now as well.
            rows.iter().rposition(|row| is_refusal(row))
        } else {
            rows.iter().rposition(|row| self.echoes(row))
        };
        let Some(from) = from else {
            return Place::Missing;
        };
        let mut times = rows
            .iter()
            .skip(from)
            .filter_map(|row| row.timestamp_ms)
            .peekable();
        let timed = times.peek().is_some();
        match self.before {
            Some(before) if times.any(|at| at <= before) => return Place::Missing,
            // Its host's clock, and nothing of that host's to hold it to.
            None if timed => return Place::Unplaced,
            _ => {}
        }
        Place::Above(from + usize::from(!silent), timed)
    }

    fn verdict(&self, rows: &VecDeque<Arc<Row>>, session: &Session) -> Verdict {
        let (from, certain) = match self.place(rows) {
            Place::Above(from, certain) => (from, certain),
            Place::Unplaced => return Verdict::Unknown,
            Place::Missing => return self.verdict_without_echo(rows),
        };
        match rows
            .iter()
            .skip(from)
            .find(|row| is_refusal(row) || is_genuine(row))
        {
            Some(row) if is_refusal(row) => Verdict::Refused,
            _ if !certain => Verdict::Unknown,
            Some(_) => Verdict::Took,
            None if self.sent.message.trim().is_empty() => Verdict::Absent,
            // The engine shows a message as it writes it, with no time. One
            // with a time was read back from the provider's own transcript,
            // one with a receipt was read by its CLI, and one with anything
            // of the agent's under it had its turn.
            None => Verdict::Echoed {
                delivered: rows.iter().skip(from).any(|row| is_answer(row))
                    || rows.get(from - 1).is_some_and(|row| {
                        row.timestamp_ms.is_some()
                            || session.status.receipt(row.receipt_uuid()).is_some()
                    }),
            },
        }
    }

    /// The message is not among `rows`: it may have scrolled out of a long
    /// conversation's tail, and then work since says it was read.
    fn verdict_without_echo(&self, rows: &VecDeque<Arc<Row>>) -> Verdict {
        let floor = self.floor(rows);
        let earlier = |row: &Arc<Row>| {
            row.timestamp_ms
                .zip(self.before)
                .is_some_and(|(at, before)| at <= before)
        };
        let from =
            floor.unwrap_or_else(|| rows.iter().rposition(earlier).map_or(0, |last| last + 1));
        // Certain to be the resume's: under what was shown before it, or
        // dated by its host after the life before.
        let since = |row: &&Arc<Row>| {
            floor.is_some() || (self.before.is_some() && row.timestamp_ms.is_some())
        };
        let rows = || rows.iter().skip(from);
        match rows()
            .filter(since)
            .find(|row| is_refusal(row) || is_genuine(row))
        {
            Some(row) if is_refusal(row) => Verdict::Refused,
            Some(_) => Verdict::Took,
            None if rows().filter(since).any(|row| is_answer(row)) => {
                Verdict::Echoed { delivered: true }
            }
            None if rows().any(|row| is_answer(row)) => Verdict::Unknown,
            None => Verdict::Absent,
        }
    }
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
            && self.view.sessions.is_paused(session.id.as_str())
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
    /// ([`Self::hub_routes`]).
    pub(in crate::ui) fn resumable(&self, session: &Session) -> bool {
        session.stopped()
            && session.provider.resumable()
            && (self.paused(session) && !hub_routes(session)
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
        session.provider == Provider::Claude
            && session.stopped()
            && self.extras.resume_open.as_deref() != Some(session.id.as_str())
            && (self.refused(session)
                || self.shown_read(session).map_or_else(
                    || {
                        session.status.never_written
                            || self.extras.no_conversation.contains(session.id.as_str())
                    },
                    |(has, never_written)| !has && (never_written || session.status.never_written),
                ))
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

    /// `session`'s message goes to the hub, which may resume a session with
    /// it: remember where its conversation ends.
    pub(in crate::ui) fn hub_resume_out(&mut self, session: &Session) {
        let resume = Resume::new(
            session.id.as_str(),
            Some(session),
            Default::default(),
            self.rows_of(session),
        );
        self.extras
            .hub_resumes
            .insert(session.id.to_string(), resume);
    }

    /// The hub delivered `sent`. One that resumed a session is watched like
    /// a resume from here: its provider may yet find no conversation, and
    /// then the draft comes back. One that went to another session (the one
    /// that took this one's place) is followed there.
    pub(in crate::ui) fn hub_delivered(
        &mut self,
        receipt: &wks_native::sessions::state::ActionReceipt,
        sent: SentDraft,
        cx: &mut Context<Self>,
    ) {
        let from = receipt.session.as_str();
        let out = self.extras.hub_resumes.remove(from);
        let went_to = receipt.delivered.went_to.as_ref();
        if receipt.delivered.resumed {
            let resume = out.filter(|_| went_to.is_none()).unwrap_or_else(|| {
                // Its conversation is not the one shown.
                let id = went_to.unwrap_or(&receipt.session);
                let roster = &self.view.sessions.roster;
                Resume::new(
                    id.as_str(),
                    roster.iter().find(|s| s.id == *id),
                    Default::default(),
                    None,
                )
            });
            self.watch_resume(Resume { sent, ..resume });
        }
        let Some(target) = went_to else {
            return;
        };
        let roster = &self.view.sessions.roster;
        if let Some(session) = roster.iter().find(|s| s.id == *target) {
            self.extras.notice =
                format!("Sent to {}, which took this one's place.", session.title());
            if self.view.is_selected(from) && self.view.sessions.child.is_none() {
                self.command(Command::Select(target.clone()), cx);
            }
        }
        cx.notify();
    }

    /// The rows of `session`'s conversation, when it is the one shown.
    fn rows_of(&self, session: &Session) -> Option<&VecDeque<Arc<Row>>> {
        (self.view.is_selected(session.id.as_str())
            && self.view.sessions.child.is_none()
            && !self.view.conversation.loading)
            .then_some(&self.view.conversation.transcript.rows)
    }

    /// The hub took a resume: watched from here on. One per session, the
    /// newest.
    pub(in crate::ui) fn watch_resume(&mut self, mut resume: Resume) {
        let resumes = &mut self.extras.resumes;
        resumes.retain(|r| r.session != resume.session);
        if resumes.len() >= MAX_RESUMES {
            resumes.remove(0);
        }
        resume.taken = Some(std::time::Instant::now());
        // The draft left the composer with its receipt.
        resume.sent = resume.sent.cleared();
        resumes.push(resume);
    }

    /// The resume whose receipt just came (one launch is out at a time).
    pub(in crate::ui) fn resume_answered(&mut self) -> Option<Resume> {
        let ix = self.extras.resumes.iter().position(|r| r.taken.is_none())?;
        Some(self.extras.resumes.remove(ix))
    }

    /// The resume a launch just carried out, until its receipt.
    pub(in crate::ui) fn resume_out(&mut self, resume: Resume) {
        let resumes = &mut self.extras.resumes;
        resumes.retain(|r| r.taken.is_some() && r.session != resume.session);
        resumes.push(resume);
    }

    /// The resumes the hub took ([`Self::resume_with`], the Resume session
    /// form) are each settled by what the conversation shows under the
    /// resumed message, once it is on screen: the provider's "No
    /// conversation found" before anything else (it had nothing to resume:
    /// [`Self::no_conversation_found`]), or the agent at work (it took; the
    /// draft is let go). Being at work proves nothing: the engine marks
    /// every send Responding before the CLI has read a line, and its
    /// refusal comes after. Neither do rows from the session's earlier
    /// life, nor a roster row that may be from before the resume: only one
    /// the hub gave since counts ([`Resume::hear`]), and nothing is judged
    /// while the hub, or the session's own machine, is out of reach. The
    /// engine's own word for the refusal settles one that is not
    /// on screen too. A session that stops with nothing to say the provider
    /// read the message (its CLI died, or an engine too old to give that
    /// word dropped the refusal with its log) gives the draft back as well,
    /// and says the message was not read only when that is certain.
    pub(in crate::ui) fn watch_resumes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extras.resumes.is_empty() {
            return;
        }
        let view = self.view.clone();
        let heard = |session: &str| {
            view.shell.connected
                && wks_native::topology::federation::host_of(session).is_none_or(|host| {
                    let links = &view.topology.peers.links;
                    links.get(host).is_some_and(|link| link.connected)
                })
        };
        let mut refused = Vec::new();
        for (ix, resume) in self.extras.resumes.iter_mut().enumerate() {
            let roster = &view.sessions.roster;
            let Some(taken) = resume.taken else { continue };
            let Some(session) = roster.iter().find(|s| s.id.as_str() == resume.session) else {
                continue;
            };
            if !heard(&resume.session) {
                continue;
            }
            let settled = taken + wks_native::sessions::state::UNCONFIRMED_AFTER;
            let late = view.sessions.read_since(&resume.session, settled);
            if resume.hear(session, late) {
                refused.push(ix);
            }
        }
        for ix in refused.into_iter().rev() {
            let resume = self.extras.resumes.remove(ix);
            self.no_conversation_found(&resume.session, &resume.sent, window, cx);
        }
        if self.view.sessions.child.is_some() || self.view.conversation.loading {
            return;
        }
        let Some(ix) = self.extras.resumes.iter().position(|r| {
            r.taken.is_some() && self.view.is_selected(&r.session) && heard(&r.session)
        }) else {
            return;
        };
        let Some(session) = self.selected_session().cloned() else {
            return;
        };
        let resume = &self.extras.resumes[ix];
        let over = resume.over(&session);
        // `None` until it is read: an empty view says nothing before.
        let read = self.shown_read(&session);
        let verdict = resume.verdict(&self.view.conversation.transcript.rows, &session);
        match verdict {
            Verdict::Refused => {
                let resume = self.extras.resumes.remove(ix);
                self.no_conversation_found(&resume.session, &resume.sent, window, cx);
            }
            Verdict::Took => {
                let resume = self.extras.resumes.remove(ix);
                self.forget_refusal(&resume.session);
            }
            Verdict::Echoed { delivered: true } if over => {
                self.extras.resumes.remove(ix);
            }
            Verdict::Echoed { .. } | Verdict::Absent | Verdict::Unknown
                if over && read.is_some() =>
            {
                let resume = self.extras.resumes.remove(ix);
                if session.provider == Provider::Claude && read == Some((false, true)) {
                    // It never wrote a transcript: there was none to resume.
                    self.no_conversation_found(&resume.session, &resume.sent, window, cx);
                } else if !resume.sent.is_empty() {
                    let unread = resume.up && verdict != Verdict::Unknown;
                    self.extras.notice = if unread {
                        RESUME_STOPPED
                    } else {
                        RESUME_UNSURE
                    }
                    .into();
                    self.restore_sent_draft(&resume.session, &resume.sent, window, cx);
                    cx.notify();
                }
            }
            Verdict::Echoed { .. } | Verdict::Absent | Verdict::Unknown => {}
        }
    }

    /// What the composer of this stopped session says a message does, on
    /// its hint line; a refused send says the first of these too.
    pub(in crate::ui) fn stopped_hint(&self, session: &Session) -> &'static str {
        if self.refused(session) && self.nothing_to_resume(session) {
            NO_CONVERSATION_FOUND
        } else if self.nothing_to_resume(session) {
            NOTHING_TO_RESUME
        } else if self.resumable(session) || self.resumes_after_refusal(session) {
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
            // A refused resume ran no turn (an older hub marks it all the same).
            && !(session.stopped() && self.refused(session))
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
        let sent = self.extras.sent_drafts.remove(id);
        let mut sent = sent.unwrap_or_else(|| SentDraft::new(text.clone(), text.clone()));
        let unchanged = sent.added(self.composer.read(cx).value().as_ref()) == Some("");
        if unchanged {
            sent = sent.cleared();
        }
        self.resume_with(&session, sent, cx);
        if self.resuming.as_deref() != Some(id) {
            return false;
        }
        self.drafts.remove(id);
        if unchanged {
            self.composer
                .update(cx, |input, cx| input.set_value("", window, cx));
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
        let resume = Resume::new(
            session.id.as_str(),
            Some(session),
            sent,
            self.rows_of(session),
        );
        match request
            .params()
            .and_then(|_| self.controller.command(Command::Create(request)))
        {
            Ok(()) => {
                self.resuming = Some(session.id.to_string());
                self.resume_out(resume);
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
