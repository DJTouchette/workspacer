//! The **Display state** (glossary): what a client shows for a Session.
//!
//! It is composed, never received. The engine reports the Session mode, the
//! hub stamps the Session status (`status`) and the roster's `starting` mark,
//! a Pending request arrives as its own document, and the shared open and
//! archive sets say whether a stopped session is paused or archived. None of
//! those is a mode or a status value: [`Life`] keeps each as the source said
//! it, and [`Life::display_state`] is the one place they are laid over each
//! other.
use crate::SessionMode;

/// What a client shows for a Session, in the order the overlays win:
///
/// 1. stopped (its mode is `stopped` or its status is `ended`):
///    [`Paused`](Self::Paused), else [`Archived`](Self::Archived), else
///    [`Ended`](Self::Ended);
/// 2. a pending Approval or Question card: [`Approval`](Self::Approval) /
///    [`Question`](Self::Question), a held page [`Site`](Self::Site);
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
    /// Its browser asks whether it may open a site.
    Site,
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

    /// Blocked on a person: an Approval, a Question or a site to allow.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Approval | Self::Question | Self::Site)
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
pub enum ModeReading<'a> {
    /// No mode reported yet.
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
    /// A mode this build does not name.
    Other(&'a str),
}

impl<'a> ModeReading<'a> {
    /// Read `mode`.
    pub fn of(mode: Option<&'a SessionMode>) -> Self {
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

/// The facts about one session's life that the rules read, each as its source
/// said it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Life<'a> {
    /// The engine's mode (or the hub's `ambientState` overlay).
    pub mode: Option<&'a SessionMode>,
    /// The hub stamped the row `ended`.
    pub ended: bool,
    /// The hub's `starting` mark.
    pub starting: bool,
    /// An Approval card is pending.
    pub approval: bool,
    /// A Question card is pending.
    pub question: bool,
    /// Its browser holds a page until the user allows the site.
    pub site: bool,
}

impl<'a> Life<'a> {
    fn reading(self) -> ModeReading<'a> {
        ModeReading::of(self.mode)
    }

    /// A card waits on a person (whether or not the session still runs).
    pub fn pending(self) -> bool {
        self.approval || self.question || self.site
    }

    /// What a client shows: its mode, status, `starting` mark and pending
    /// cards, with the shared sets' `overlays` (see [`DisplayState`] for the
    /// order they win in).
    pub fn display_state(self, overlays: Overlays) -> DisplayState<'a> {
        if self.stopped() {
            return if overlays.paused {
                DisplayState::Paused
            } else if overlays.archived {
                DisplayState::Archived
            } else {
                DisplayState::Ended
            };
        }
        if self.approval {
            return DisplayState::Approval;
        }
        if self.question {
            return DisplayState::Question;
        }
        if self.site {
            return DisplayState::Site;
        }
        if self.starting() {
            return DisplayState::Starting;
        }
        match self.reading() {
            ModeReading::Unreported => DisplayState::Unreported,
            ModeReading::Starting => DisplayState::Starting,
            ModeReading::Input => DisplayState::Input,
            ModeReading::Background => DisplayState::Background,
            ModeReading::Responding => DisplayState::Responding,
            ModeReading::Approval => DisplayState::Approval,
            ModeReading::Question => DisplayState::Question,
            ModeReading::Stopped => DisplayState::Ended,
            ModeReading::Other(mode) => DisplayState::Other(mode),
        }
    }

    /// Over: the engine's mode is `stopped` (or the hub's `ended` overlay),
    /// or the hub stamped the row `ended`.
    pub fn stopped(self) -> bool {
        self.ended || self.reading() == ModeReading::Stopped
    }

    /// Launching or resuming, before its first runtime event: the hub's
    /// `starting` mark, or a row still in `unknown` (the hub lists those only
    /// while they start). Never stopped.
    pub fn starting(self) -> bool {
        !self.stopped() && (self.starting || self.reading() == ModeReading::Starting)
    }

    /// The mode says a turn is under way (a pending card may be holding it).
    pub fn mid_turn(self) -> bool {
        !self.stopped() && self.reading() == ModeReading::Responding
    }

    /// Mid-turn with nothing pending: the mode says it is producing a turn
    /// and no card waits on a person.
    pub fn working(self) -> bool {
        self.mid_turn() && !self.pending()
    }

    /// Mid-turn, or waiting on the user's decision.
    pub fn busy(self) -> bool {
        !self.stopped()
            && (self.pending()
                || !matches!(
                    self.reading(),
                    ModeReading::Unreported | ModeReading::Input | ModeReading::Background
                ))
    }

    /// Waiting on a person's decision or answer: a pending card, or the mode
    /// says so. Never stopped.
    pub fn blocked(self) -> bool {
        !self.stopped()
            && (self.pending()
                || matches!(
                    self.reading(),
                    ModeReading::Approval | ModeReading::Question
                ))
    }

    /// Back at its prompt, ready for the next message (`input`, `idle`).
    pub fn at_prompt(self) -> bool {
        !self.stopped() && self.reading() == ModeReading::Input
    }

    /// The turn is over and the session is not stopped: at its prompt, or at
    /// its prompt with background work running (`background`).
    pub fn at_rest(self) -> bool {
        !self.stopped() && matches!(self.reading(), ModeReading::Input | ModeReading::Background)
    }

    /// A row reports it running, in a mode the engine gives only a live
    /// session (starting is not one).
    pub fn reported_up(self) -> bool {
        !self.stopped()
            && !matches!(
                self.reading(),
                ModeReading::Unreported | ModeReading::Starting
            )
    }
}
