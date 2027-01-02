//! What became of the message a resume or a launch carried: one record per
//! message, from the moment it goes out until it is known whether its
//! provider read it.
//!
//! Success is quick and quiet: a delivery receipt for the message, or the
//! agent at work under it in the conversation shown. Anything else waits for
//! the hub to say the session it started is over; then the conversation is
//! read once, and that read, begun after the end, says whether the message
//! is in it. Only the provider's own transcript lacking the message's id
//! says it was not read; whatever cannot be told says so. A start the engine
//! says failed (`startFailed`) wrote nothing, so its message was not read.
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::Arc,
    time::Instant,
};

use crate::controller::*;
use crate::conversation::reading::Anchor;
use crate::conversation::transcript::{ConversationSnapshot, Row, Transcript};
use crate::kernel::{Provider, SessionId};
use crate::sessions::session_controller::LaunchTaken;
use crate::sessions::state::UNCONFIRMED_AFTER;
use crate::topology::federation;

/// Most messages followed at once; past it the oldest is given back as one
/// nothing shows the fate of.
pub const MAX_RESUMES: usize = 64;

/// The Claude CLI's words when a resume names a conversation it does not
/// have (its session never wrote one, or it was deleted).
const NO_CONVERSATION: &str = "No conversation found";

/// Whether `text` (a resume's refusal, a transcript row) is the provider
/// saying it has no conversation to resume.
pub fn says_no_conversation(text: &str) -> bool {
    text.contains(NO_CONVERSATION)
}

/// The CLI's own error (claudemon writes it as an Assistant row starting
/// with these words), not a reply.
fn is_error(row: &Row) -> bool {
    row.role == "Assistant" && row.text.trim_start().starts_with("⚠️ Error")
}

/// The CLI refusing a resume as having no conversation. Only its own error
/// row says so: a thought, a tool's output, a reply or a message of yours
/// may well quote the words.
pub fn is_refusal(row: &Row) -> bool {
    is_error(row) && says_no_conversation(&row.text)
}

/// The agent at work: a reply, a tool call or a question. Only a session
/// whose conversation the CLI found writes one.
pub fn is_genuine(row: &Row) -> bool {
    match row.role.as_str() {
        "Assistant" => !is_error(row),
        "Tool" | "Questions" => true,
        _ => false,
    }
}

/// What became of a resume and its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The provider read it.
    Read,
    /// The session ended and its provider's transcript does not hold it.
    Unread,
    /// The session ended, and nothing shows whether it was read.
    Unsure,
    /// The provider has no conversation to resume.
    NoConversation,
    /// The provider's CLI failed to start, and wrote nothing.
    NotStarted,
}

/// The message of the resume or launch that went out as action or launch `number`,
/// settled. Its session is the one resumed, which may be the one that took
/// the place of the one written to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub number: u64,
    pub session: SessionId,
    pub fate: Fate,
}

/// Where a conversation shown ended when a message went out.
#[derive(Clone, Debug, Default)]
pub(crate) enum Since {
    /// It was not on screen: the same words in it may be from any time.
    #[default]
    Unknown,
    Start,
    After(Anchor),
}

impl Since {
    /// The first of `rows` that came since.
    fn start(&self, rows: &VecDeque<Arc<Row>>) -> Option<usize> {
        match self {
            Self::Unknown => None,
            Self::Start => Some(0),
            Self::After(anchor) => anchor.locate(rows).map(|ix| ix + 1),
        }
    }
}

/// A resume, or a launch, from the moment it goes out until its [`Fate`] is
/// known.
#[derive(Clone, Debug)]
pub(crate) struct Resume {
    pub number: u64,
    pub session: SessionId,
    /// The session's first life: whatever is said of it is about this.
    pub launch: bool,
    /// Empty when the session was resumed with nothing to say.
    pub message: String,
    pub since: Since,
    /// The id the hub says the message carries (none from a hub, an engine
    /// or a provider without them).
    pub id: Option<String>,
    /// When the hub took it, and its finished-turn mark then. Until it has,
    /// this is only on its way.
    pub taken: Option<(Instant, LaunchTaken)>,
    /// The hub has said since that the session runs: a stop from then on is
    /// this resume's.
    pub up: bool,
    /// The read that settles it is on its way.
    pub reading: bool,
    /// One read failed (the connection may be going): the next settles it.
    pub failed: bool,
}

impl Resume {
    fn out(number: u64, session: &SessionId, message: &str) -> Self {
        Self {
            number,
            session: session.clone(),
            launch: false,
            message: message.to_owned(),
            since: Since::Unknown,
            id: None,
            taken: None,
            up: false,
            reading: false,
            failed: false,
        }
    }

    /// The hub took it a while ago: by then the roster describes the life it
    /// started, even one too short to have been seen running.
    fn late(&self, read_begun: Instant) -> bool {
        self.taken
            .is_some_and(|(at, _)| read_begun >= at + UNCONFIRMED_AFTER)
    }

    fn says(&self, row: &Row) -> bool {
        // A slash command is echoed as one.
        matches!(row.role.as_str(), "You" | "Command") && row.text.trim() == self.message.trim()
    }

    fn named(&self, row: &Row) -> bool {
        self.id
            .as_deref()
            .is_some_and(|id| row.uuid == id || row.receipt_uuid() == id)
    }

    /// The first row under this message: by its id, else by its words, when
    /// they came after it went out, carry no other id and no other resume
    /// waits on the same (`alone`).
    fn under(&self, rows: &VecDeque<Arc<Row>>, alone: bool) -> Option<usize> {
        if let Some(ix) = rows.iter().position(|row| self.named(row)) {
            return Some(ix + 1);
        }
        let start = self.since.start(rows)?;
        if self.message.trim().is_empty() {
            return Some(start);
        }
        let mine =
            |row: &Arc<Row>| self.says(row) && (self.id.is_none() || row.receipt_uuid().is_empty());
        let echo = rows.iter().skip(start).position(mine).filter(|_| alone)?;
        Some(start + echo + 1)
    }

    /// What `rows` say under the message, up to the next one (what follows
    /// that answers it): only ever that it was read, or that there was no
    /// conversation to resume.
    fn shown(&self, rows: &VecDeque<Arc<Row>>, alone: bool) -> Option<Fate> {
        rows.iter()
            .skip(self.under(rows, alone)?)
            .take_while(|row| !matches!(row.role.as_str(), "You" | "Command"))
            .find_map(|row| match row {
                row if is_refusal(row) => Some(Fate::NoConversation),
                row if is_genuine(row) => Some(Fate::Read),
                _ => None,
            })
    }

    /// What a read of the conversation begun after its session ended says.
    fn judge(&self, reply: Result<Value>, claude: bool, alone: bool) -> Fate {
        let Ok(reply) = reply else {
            return Fate::Unsure;
        };
        // A provider's transcript holds, or lacks, the id asked about.
        let recorded = reply["message_recorded"]
            .as_bool()
            .filter(|_| self.id.is_some());
        let never_written = reply["never_written"] == true;
        let mut read = Transcript::default();
        if let Ok(snapshot) = serde_json::from_value::<ConversationSnapshot>(reply) {
            read.snapshot_for_transport(snapshot, false);
        }
        let rows = &read.rows;
        if let Some(fate) = self.shown(rows, alone) {
            return fate;
        }
        let from = self.since.start(rows).unwrap_or(0);
        // Taken in under another id, or an earlier message with the same
        // words: cannot be told apart.
        let elsewhere = rows
            .iter()
            .skip(from)
            .any(|row| self.says(row) && row.uuid != self.id.as_deref().unwrap_or_default());
        match recorded {
            Some(true) => Fate::Read,
            // It never got as far as its first message.
            _ if never_written && claude && self.launch => Fate::Unread,
            _ if never_written && claude => Fate::NoConversation,
            // Refused, wherever its message is.
            _ if rows
                .iter()
                .rfind(|row| row.made.is_none())
                .is_some_and(|row| is_refusal(row)) =>
            {
                Fate::NoConversation
            }
            // Commands are recorded in the CLI's own words, under its own id.
            Some(false) if !elsewhere && !self.message.trim_start().starts_with('/') => {
                Fate::Unread
            }
            _ => Fate::Unsure,
        }
    }
}

impl ControllerLoop {
    /// A new session's launch goes out, with its first message.
    pub(crate) fn launch_out(&mut self, number: u64, session: &SessionId, message: &str) {
        self.follow(Resume {
            launch: true,
            since: Since::Start,
            ..Resume::out(number, session, message)
        });
    }

    /// A resume of `session` (or a send the hub may resume it with) goes out.
    pub(crate) fn resume_out(&mut self, number: u64, session: &SessionId, message: &str) {
        let shown = self.view.sessions.selected.as_ref() == Some(session)
            && self.view.sessions.child.is_none()
            && !self.view.conversation.loading;
        let rows = &self.view.conversation.transcript.rows;
        // Words come after the last that were said; with none, whatever the
        // conversation ends with is from before.
        let last = if message.trim().is_empty() {
            rows.len().checked_sub(1)
        } else {
            rows.iter()
                .rposition(|row| matches!(row.role.as_str(), "You" | "Command"))
        };
        let since = match last.map(|ix| Anchor::at(rows, ix)) {
            _ if !shown => Since::Unknown,
            None => Since::Start,
            Some(anchor) => anchor.map_or(Since::Unknown, Since::After),
        };
        self.follow(Resume {
            since,
            ..Resume::out(number, session, message)
        });
    }

    fn follow(&mut self, resume: Resume) {
        self.resumes.push(resume);
        if self.resumes.len() > MAX_RESUMES {
            self.settle_resume(0, Fate::Unsure);
        }
    }

    /// The hub answered the resume `number`: it resumed `session` with the
    /// message, which carries `id`; or (`None`) it did not, and there is
    /// nothing to follow.
    pub(crate) fn resume_answered(
        &mut self,
        number: u64,
        took: Option<(&SessionId, Option<String>)>,
    ) {
        let Some(ix) = self.resumes.iter().position(|r| r.number == number) else {
            return;
        };
        let Some((session, id)) = took else {
            self.resumes.remove(ix);
            return;
        };
        let resume = &mut self.resumes[ix];
        if resume.session != *session {
            resume.session = session.clone();
            // A launch the hub named itself: all of it is this message's.
            if !resume.launch {
                resume.since = Since::Unknown;
            }
        }
        resume.id = id;
        let unseen = self.view.sessions.unseen_set();
        resume.taken = Some((Instant::now(), LaunchTaken::now(unseen, session.as_str())));
        if let Some(row) = self.sessions.get_mut(session) {
            resume.up = row.reported_up();
            // Said of the life before, where the row is still that one's.
            if !resume.up && !resume.launch {
                row.status.resume_refused = false;
                row.status.start_failed = None;
            }
        }
    }

    /// Settle what can be without a read: the message was read, or the
    /// engine says its provider found no conversation. What is shown may be
    /// older than any stop, so nothing else is concluded from it.
    pub(crate) fn settle_shown_resumes(&mut self) {
        for ix in (0..self.resumes.len()).rev() {
            let resume = &self.resumes[ix];
            let Some((_, taken)) = &resume.taken else {
                continue;
            };
            let session = &resume.session;
            let row = self.sessions.get(session);
            let received = resume.id.as_deref().is_some_and(|id| {
                row.and_then(|row| row.status.receipt(id))
                    .is_some_and(|receipt| receipt.read())
            });
            // With no id to go by, a turn that finished since is the one the
            // message began. (A Claude that refuses to resume may be marked
            // as finished too.)
            let finished = resume.id.is_none()
                && row.is_some_and(|row| !row.provider.is_claude())
                && self
                    .view
                    .sessions
                    .unseen_since(session.as_str())
                    .is_some_and(|at| taken.marks_a_turn(at));
            let refused = resume.up && row.is_some_and(|row| row.status.resume_refused);
            let not_started = (resume.up || resume.launch)
                && row.is_some_and(|row| row.stopped() && row.status.start_failed.is_some());
            let on_screen = self.view.sessions.selected.as_ref() == Some(session)
                && self.view.sessions.child.is_none()
                && !self.view.conversation.loading;
            let fate = if received || finished {
                Some(Fate::Read)
            } else if refused {
                Some(Fate::NoConversation)
            } else if not_started {
                Some(Fate::NotStarted)
            } else if on_screen {
                resume.shown(&self.view.conversation.transcript.rows, self.alone(ix))
            } else {
                None
            };
            if let Some(fate) = fate {
                self.settle_resume(ix, fate);
            }
        }
    }

    /// No other message waits in the same session with the same words.
    fn alone(&self, ix: usize) -> bool {
        let resume = &self.resumes[ix];
        self.resumes.iter().enumerate().all(|(other, r)| {
            other == ix || r.session != resume.session || r.message.trim() != resume.message.trim()
        })
    }

    /// The hub just described `session`.
    pub(crate) fn resumed_session_described(&mut self, session: &SessionId) {
        let ended = self.sessions.get(session).is_some_and(|row| row.stopped());
        self.resumed_session_heard(session, ended, None);
    }

    /// A whole roster, `host`'s (`None`: the connected hub's own), begun at
    /// `begun`, landed; `gone` says which sessions it leaves out.
    pub(crate) fn resumed_sessions_listed(
        &mut self,
        host: Option<&str>,
        begun: Instant,
        gone: impl Fn(&SessionId) -> bool,
    ) {
        let sessions: BTreeSet<SessionId> = self
            .resumes
            .iter()
            .filter(|r| federation::host_of(r.session.as_str()) == host)
            .map(|r| r.session.clone())
            .collect();
        for session in sessions {
            let ended =
                gone(&session) || self.sessions.get(&session).is_none_or(|row| row.stopped());
            self.resumed_session_heard(&session, ended, Some(begun));
        }
    }

    /// The hub's word on a session, as of a read begun at `begun` when it is
    /// from one: once the life a resume started is over, read what it left.
    fn resumed_session_heard(&mut self, session: &SessionId, ended: bool, begun: Option<Instant>) {
        let row = self.sessions.get(session);
        let up = row.is_some_and(|r| r.reported_up());
        let stopped = row.is_some_and(|r| r.stopped());
        let mut reads = Vec::new();
        for resume in &mut self.resumes {
            if resume.session != *session || resume.taken.is_none() {
                continue;
            }
            if !ended {
                resume.up |= up;
            } else if !resume.reading
                && (resume.up
                    || resume.launch && stopped
                    || begun.is_some_and(|begun| resume.late(begun)))
            {
                resume.reading = true;
                reads.push((resume.number, resume.id.clone()));
            }
        }
        for (number, id) in reads {
            let (backend, epoch, session) = (self.backend.clone(), self.epoch, session.clone());
            self.push_in_flight(Box::pin(async move {
                let reply = backend
                    .message_read(session.as_str(), CONVERSATION_PAGE, id.as_deref())
                    .await;
                Completion::ResumeRead(epoch, number, reply)
            }));
        }
    }

    /// The machines still linked: one that is not says no more of its
    /// sessions.
    pub(crate) fn resumes_unlinked(&mut self, linked: impl Fn(&str) -> bool) {
        for ix in (0..self.resumes.len()).rev() {
            let resume = &self.resumes[ix];
            let host = federation::host_of(resume.session.as_str());
            if resume.taken.is_some() && host.is_some_and(|host| !linked(host)) {
                self.settle_resume(ix, Fate::Unsure);
            }
        }
    }

    /// The connection went: reads on their way are lost, and the roster of
    /// the next one asks for them again.
    pub(crate) fn resume_reads_lost(&mut self) {
        for resume in &mut self.resumes {
            resume.reading = false;
        }
    }

    pub(crate) fn resume_read(&mut self, number: u64, reply: Result<Value>) -> bool {
        let Some(ix) = self.resumes.iter().position(|r| r.number == number) else {
            return false;
        };
        let resume = &mut self.resumes[ix];
        if reply.is_err() && !std::mem::replace(&mut resume.failed, true) {
            resume.reading = false;
            return false;
        }
        let resume = &self.resumes[ix];
        let row = self.sessions.get(&resume.session);
        let claude = row.is_none_or(|row| row.provider == Provider::Claude);
        let mut fate = resume.judge(reply, claude, self.alone(ix));
        // The engine's own word, which it clears as a life starts.
        if fate != Fate::Read && row.is_some_and(|row| row.status.resume_refused) {
            fate = Fate::NoConversation;
        }
        if fate != Fate::Read && row.is_some_and(|row| row.status.start_failed.is_some()) {
            fate = Fate::NotStarted;
        }
        self.settle_resume(ix, fate);
        true
    }

    fn settle_resume(&mut self, ix: usize, fate: Fate) {
        let Resume {
            number, session, ..
        } = self.resumes.remove(ix);
        if fate != Fate::Read {
            // Its words go back to the composer.
            let pending = &mut self.view.sessions.pending_messages;
            pending.retain(|p| p.number != number);
        }
        if fate == Fate::NotStarted && self.view.sessions.selected.as_ref() == Some(&session) {
            // The engine echoed the message, then dropped it with the start.
            self.reread_conversation();
        }
        let settled = &mut self.view.sessions.resumes_settled;
        if settled.len() >= MAX_RESUMES {
            settled.pop_front();
        }
        settled.push_back(Settled {
            number,
            session,
            fate,
        });
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0a1b2c3d-0000-4000-8000-000000000001";
    const REFUSAL: &str = "⚠️ Error: No conversation found with session ID: a\n";

    fn resume(message: &str, id: Option<&str>) -> Resume {
        Resume {
            number: 1,
            session: "a".into(),
            launch: false,
            message: message.into(),
            since: Since::Start,
            id: id.map(str::to_owned),
            taken: None,
            up: true,
            reading: false,
            failed: false,
        }
    }

    fn rows(rows: &[(&str, &str, &str)]) -> VecDeque<Arc<Row>> {
        let row = |(role, text, uuid): &(&str, &str, &str)| {
            Arc::new(Row {
                role: (*role).into(),
                text: (*text).into(),
                uuid: (*uuid).into(),
                ..Default::default()
            })
        };
        rows.iter().map(row).collect()
    }

    /// The agent at work under the message read it; only the CLI's own
    /// error, before that, refuses it. The refusal's words in a thought, a
    /// tool's output, a reply or a message of yours say nothing, nor does
    /// anything under a later message.
    #[test]
    fn what_comes_first_under_the_message_decides() {
        let quote = "it printed: No conversation found with session ID: x";
        for (case, under, fate) in [
            ("nothing yet", &[][..], None),
            ("a thought", &[("Thinking", quote, "")], None),
            ("a notice", &[("Notice", "A setting", "")], None),
            ("another error", &[("Assistant", "⚠️ Error: 500", "")], None),
            (
                "refused",
                &[("Assistant", REFUSAL, "")],
                Some(Fate::NoConversation),
            ),
            ("a reply", &[("Assistant", quote, "")], Some(Fate::Read)),
            (
                "a question",
                &[("Questions", "Which?", "")],
                Some(Fate::Read),
            ),
            (
                "a tool that printed it, then its words",
                &[
                    ("Tool", "grep", ""),
                    ("Tool result", REFUSAL, ""),
                    ("Assistant", REFUSAL, ""),
                ],
                Some(Fate::Read),
            ),
            (
                "a reply to a later message",
                &[("You", "and the tests", "x"), ("Assistant", "On it.", "")],
                None,
            ),
        ] {
            for id in [None, Some(ID)] {
                let mut all = vec![("You", "carry on", id.unwrap_or_default())];
                all.extend(under);
                let shown = resume("carry on", id).shown(&rows(&all), true);
                assert_eq!(shown, fate, "{case}, id {id:?}");
            }
        }
    }

    /// Words are matched only after the point the conversation ended at,
    /// and never between two messages that say the same.
    #[test]
    fn the_same_words_from_before_settle_nothing() {
        let before = [("You", "go", ""), ("Assistant", "Done.", "")];
        let after = [before, before].concat();
        let mut placed = resume("go", None);
        placed.since = Since::After(Anchor::at(&rows(&before), 0).unwrap());
        assert_eq!(placed.shown(&rows(&before), true), None);
        assert_eq!(placed.shown(&rows(&after), true), Some(Fate::Read));
        assert_eq!(placed.shown(&rows(&after), false), None, "which of two");
        placed.since = Since::Unknown;
        assert_eq!(placed.shown(&rows(&after), true), None, "never placed");
        // One with an id is not the echo of another.
        let other = [("You", "go", "another"), ("Assistant", "Done.", "")];
        assert_eq!(resume("go", Some(ID)).shown(&rows(&other), true), None);
        // A resume with nothing to say: whatever came since.
        let mut silent = resume("", None);
        silent.since = Since::After(Anchor::at(&rows(&before), 1).unwrap());
        assert_eq!(silent.shown(&rows(&before), true), None);
        let refused = [&before[..], &[("Assistant", REFUSAL, "")]].concat();
        assert_eq!(
            silent.shown(&rows(&refused), true),
            Some(Fate::NoConversation)
        );
    }

    /// Only a transcript that lacks the id proves a message was not read.
    #[test]
    fn only_a_transcript_without_the_id_says_unread() {
        let you = |text: &str, uuid: &str| json!({"kind":"user_message","text":text,"uuid":uuid});
        let says = |text: &str| json!({"kind":"assistant_text","text":text});
        let talk = |items: Vec<Value>, more: Value| {
            let mut reply = json!({"seq":items.len(),"first_seq":1,"items":items});
            for (key, value) in more.as_object().unwrap() {
                reply[key.as_str()] = value.clone();
            }
            reply
        };
        let (yes, no) = (
            json!({"message_recorded":true}),
            json!({"message_recorded":false}),
        );
        let echo = || you("go", ID);
        for (case, message, id, reply, fate) in [
            ("held", "go", Some(ID), talk(vec![], yes), Fate::Read),
            (
                "lacking",
                "go",
                Some(ID),
                talk(vec![echo()], no.clone()),
                Fate::Unread,
            ),
            (
                "answered",
                "go",
                Some(ID),
                talk(vec![echo(), says("On it.")], no.clone()),
                Fate::Read,
            ),
            (
                "an older hub",
                "go",
                Some(ID),
                talk(vec![echo()], json!({})),
                Fate::Unsure,
            ),
            ("no id", "go", None, talk(vec![], no.clone()), Fate::Unsure),
            (
                "under another",
                "go",
                Some(ID),
                talk(vec![you("go", "x")], no.clone()),
                Fate::Unsure,
            ),
            (
                "a command",
                "/compact",
                Some(ID),
                talk(vec![], no.clone()),
                Fate::Unsure,
            ),
            (
                "never written",
                "go",
                Some(ID),
                talk(vec![], json!({"never_written":true})),
                Fate::NoConversation,
            ),
            (
                "refused last",
                "go",
                None,
                talk(vec![says(REFUSAL)], json!({})),
                Fate::NoConversation,
            ),
            (
                "not a conversation",
                "go",
                Some(ID),
                json!("?"),
                Fate::Unsure,
            ),
        ] {
            let judged = resume(message, id).judge(Ok(reply), true, true);
            assert_eq!(judged, fate, "{case}");
        }
        let failed = Err(anyhow::anyhow!("timed out"));
        assert_eq!(
            resume("go", Some(ID)).judge(failed, true, true),
            Fate::Unsure
        );
        // Only Claude is known to have nothing to resume without one.
        let never = talk(vec![], json!({"never_written":true}));
        assert_eq!(
            resume("go", None).judge(Ok(never), false, true),
            Fate::Unsure
        );
    }
}
