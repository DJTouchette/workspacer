//! The **Display state** (glossary): what a client shows for a Session.
//!
//! It is composed, never received. The engine reports the Session mode, the
//! hub stamps the Session status (`status`) and the roster's `starting` mark,
//! a Pending request arrives as its own document, and the shared open and
//! archive sets say whether a stopped session is paused or archived. None of
//! those is a mode or a status value, so [`crate::sessions::session::Session`]
//! keeps each as the source said it, and [`Session::display_state`] is the
//! one place they are laid over each other.
//!
//! [`Session::display_state`]: crate::sessions::session::Session::display_state
use crate::kernel::SessionMode;

/// What a client shows for a Session, in the order the overlays win:
///
/// 1. stopped (its mode is `stopped` or its status is `ended`):
///    [`Paused`](Self::Paused), else [`Archived`](Self::Archived), else
///    [`Ended`](Self::Ended);
/// 2. a pending Approval or Question card: [`Approval`](Self::Approval) /
///    [`Question`](Self::Question);
/// 3. launching or resuming (the `starting` mark, or a mode of `unknown`):
///    [`Starting`](Self::Starting);
/// 4. otherwise the mode itself, with the hub's `ambientState` spellings
///    read as the mode they overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayState<'a> {
    /// Stopped while open, not ended on purpose (the shared open set lists
    /// it without an `ended` mark), and resumable from its composer.
    Paused,
    /// Stopped and hidden from every client's list (the shared archive).
    Archived,
    /// Over: its mode is `stopped` or the hub stamped it `ended`.
    Ended,
    /// Waiting on a tool-permission decision: a pending Approval card, or a
    /// mode of `approval` (`waiting_approval`).
    Approval,
    /// Waiting on an answer: a pending Question card, or a mode of
    /// `question` (`waiting_input`).
    Question,
    /// Launching or resuming, before its first runtime event.
    Starting,
    /// Producing a turn (`responding`; the hub's `streaming`, `working`...).
    Responding,
    /// At its prompt with background work still running (`background`).
    Background,
    /// At its prompt, ready for a message (`input`, `idle`).
    Input,
    /// No row has reported a mode yet.
    Unreported,
    /// A mode this build does not name, shown as sent.
    Other(&'a str),
}

impl DisplayState<'_> {
    /// Stopped: [`Paused`](Self::Paused), [`Archived`](Self::Archived) or
    /// [`Ended`](Self::Ended).
    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Paused | Self::Archived | Self::Ended)
    }

    /// Blocked on a person: an Approval or a Question.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Approval | Self::Question)
    }
}

/// The facts behind the stopped overlays that the session row does not
/// carry: the shared open set (paused) and the archive (archived). Both
/// apply only to a stopped session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overlays {
    /// The open set lists it as stopped without ending on purpose, and this
    /// client can resume it.
    pub paused: bool,
    /// Hidden from the list (the shared archive, or this device's).
    pub archived: bool,
}

impl Overlays {
    /// Neither overlay: a stopped session reads [`DisplayState::Ended`].
    pub const NONE: Self = Self {
        paused: false,
        archived: false,
    };
}

/// The Session mode as this client reads it: the engine's [`SessionMode`],
/// with the hub's `ambientState` overlay spellings (sent where a row has no
/// `mode`) and older spellings read as the mode they stand for. Only the
/// session model reads it; views ask [`DisplayState`] or the session's
/// predicates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModeReading<'a> {
    Unreported,
    /// `unknown` (no hook yet), `starting`, `initializing`.
    Starting,
    /// `input`, `idle`, `done`.
    Input,
    /// `background`: at the prompt, background tasks running.
    Background,
    /// `responding`, `streaming`, `working`, `thinking`, `running`, `tool`,
    /// `executing`.
    Responding,
    /// `approval`, `waiting_approval`.
    Approval,
    /// `question`, `waiting_input`.
    Question,
    /// `stopped`, or the hub's `ended` overlay.
    Stopped,
    Other(&'a str),
}

impl<'a> ModeReading<'a> {
    pub(crate) fn of(mode: Option<&'a SessionMode>) -> Self {
        let Some(mode) = mode else {
            return Self::Unreported;
        };
        match mode {
            SessionMode::Unknown => Self::Starting,
            SessionMode::Input => Self::Input,
            SessionMode::Responding => Self::Responding,
            SessionMode::Approval => Self::Approval,
            SessionMode::Question => Self::Question,
            SessionMode::Stopped => Self::Stopped,
            SessionMode::Other(other) => match other.as_str() {
                "" => Self::Unreported,
                "starting" | "initializing" => Self::Starting,
                "idle" | "done" => Self::Input,
                "background" => Self::Background,
                "streaming" | "working" | "thinking" | "running" | "tool" | "executing" => {
                    Self::Responding
                }
                "waiting_approval" => Self::Approval,
                "waiting_input" => Self::Question,
                "ended" => Self::Stopped,
                other => Self::Other(other),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::SessionStatus;
    use crate::sessions::question_card::QuestionSet;
    use crate::sessions::session::Session;

    /// Every mode the engine names, the hub's overlay spellings, a mode this
    /// build does not know and none at all, with the state each shows on a
    /// live, settled row (no card, no `starting` mark).
    fn modes() -> Vec<(Option<SessionMode>, DisplayState<'static>)> {
        use DisplayState as D;
        let mode = |m: &str| Some(SessionMode::from(m));
        vec![
            (None, D::Unreported),
            (Some(SessionMode::Unknown), D::Starting),
            (Some(SessionMode::Input), D::Input),
            (Some(SessionMode::Responding), D::Responding),
            (Some(SessionMode::Approval), D::Approval),
            (Some(SessionMode::Question), D::Question),
            (Some(SessionMode::Stopped), D::Ended),
            (mode("idle"), D::Input),
            (mode("background"), D::Background),
            (mode("streaming"), D::Responding),
            (mode("working"), D::Responding),
            (mode("waiting_approval"), D::Approval),
            (mode("waiting_input"), D::Question),
            (mode("starting"), D::Starting),
            (mode("ended"), D::Ended),
            (mode("compacting"), D::Other("compacting")),
        ]
    }

    /// The composition table: every mode × status (none, `active`, `ended`)
    /// × paused × archived × the `starting` mark. Stopped (mode `stopped` or
    /// status `ended`) wins and takes the paused, else archived, overlay;
    /// a live row with the `starting` mark reads Starting; otherwise the mode
    /// shows. Paused and archived never touch a live row.
    #[test]
    fn composition_table() {
        use DisplayState as D;
        let statuses = [
            None,
            Some(SessionStatus::Active),
            Some(SessionStatus::Ended),
        ];
        for (mode, settled) in modes() {
            for status in &statuses {
                for paused in [false, true] {
                    for archived in [false, true] {
                        for starting in [false, true] {
                            let session = Session {
                                mode: mode.clone(),
                                session_status: status.clone(),
                                starting_flag: starting,
                                ..Default::default()
                            };
                            let ended = status.as_ref().is_some_and(SessionStatus::is_ended);
                            let stopped = ended || settled == D::Ended;
                            let expected = if stopped {
                                if paused {
                                    D::Paused
                                } else if archived {
                                    D::Archived
                                } else {
                                    D::Ended
                                }
                            } else if starting {
                                D::Starting
                            } else {
                                settled
                            };
                            let state = session.display_state(Overlays { paused, archived });
                            assert_eq!(
                                state, expected,
                                "mode {mode:?}, status {status:?}, paused {paused}, \
                                 archived {archived}, starting {starting}"
                            );
                            // The predicates agree with the table.
                            assert_eq!(session.stopped(), stopped);
                            assert_eq!(state.is_stopped(), stopped);
                            assert_eq!(
                                session.starting(),
                                !stopped && (starting || settled == D::Starting)
                            );
                            assert_eq!(session.working(), !stopped && settled == D::Responding);
                        }
                    }
                }
            }
        }
    }

    /// A pending card outranks the `starting` mark and the mode on a live
    /// row, and never shows on a stopped one.
    #[test]
    fn pending_cards_overlay_live_rows_only() {
        use DisplayState as D;
        for (mode, settled) in modes() {
            for starting in [false, true] {
                let base = Session {
                    mode: mode.clone(),
                    starting_flag: starting,
                    ..Default::default()
                };
                let approval = Session {
                    approval: Some(serde_json::json!({})),
                    ..base.clone()
                };
                let question = Session {
                    questions: Some(QuestionSet::default()),
                    ..base.clone()
                };
                let stopped = settled == D::Ended;
                let (a, q) = if stopped {
                    (D::Ended, D::Ended)
                } else {
                    (D::Approval, D::Question)
                };
                assert_eq!(approval.display_state(Overlays::NONE), a, "{mode:?}");
                assert_eq!(question.display_state(Overlays::NONE), q, "{mode:?}");
                assert!(!approval.working() && !question.working());
                assert_eq!(approval.busy(), !stopped);
            }
        }
    }

    /// The session's own status stays the hub's: an `ended` stamp no longer
    /// rewrites the mode, and a later row that names a mode without a status
    /// supersedes it (the engine is running the session again).
    #[test]
    fn an_ended_status_stops_without_rewriting_the_mode() {
        let mut s = Session::default();
        s.merge(&serde_json::json!({"sessionId":"a","mode":"input","status":"ended"}));
        assert_eq!(s.mode, Some(SessionMode::Input));
        assert_eq!(s.session_status, Some(SessionStatus::Ended));
        assert!(s.stopped());
        assert_eq!(s.display_state(Overlays::NONE), DisplayState::Ended);
        s.merge(&serde_json::json!({"sessionId":"a","mode":"responding"}));
        assert!(!s.stopped());
        assert_eq!(s.display_state(Overlays::NONE), DisplayState::Responding);
        // A status-only row keeps the mode it had.
        s.merge(&serde_json::json!({"sessionId":"a","status":"ended"}));
        assert_eq!(s.mode, Some(SessionMode::Responding));
        assert!(s.stopped());
        s.merge(&serde_json::json!({"sessionId":"a","status":"active","mode":"input"}));
        assert_eq!(s.display_state(Overlays::NONE), DisplayState::Input);
    }
}
