//! The word and colour a sidebar row shows.
use super::state::{DisplayState, Life, Overlays};
use crate::turn::{TurnEnd, TurnOutcome};

use super::{provider_active, provider_running, provider_terminal, provider_waiting, Delegated};

/// The colour role a status word takes; each client maps it to its palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Nothing is asked and nothing happens.
    Muted,
    /// The machine it runs on cannot be reached.
    Disabled,
    /// At work.
    Busy,
    /// Waits on the user.
    Warning,
    /// Finished.
    Success,
    /// Failed.
    Error,
    /// At work, as a [`super::mark::Mark`].
    Accent,
}

impl Tone {
    /// Every role.
    pub const ALL: [Self; 7] = [
        Self::Muted,
        Self::Disabled,
        Self::Busy,
        Self::Warning,
        Self::Success,
        Self::Error,
        Self::Accent,
    ];

    /// The role's name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Muted => "muted",
            Self::Disabled => "disabled",
            Self::Busy => "busy",
            Self::Warning => "warning",
            Self::Success => "success",
            Self::Error => "error",
            Self::Accent => "accent",
        }
    }
}

/// A status as a row shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Word<'a> {
    /// The text.
    pub label: &'a str,
    /// Its colour.
    pub tone: Tone,
}

const fn word(label: &str, tone: Tone) -> Word<'_> {
    Word { label, tone }
}

/// The client cannot reach its hub.
pub const OFFLINE: Word<'static> = word("Offline", Tone::Muted);
/// The linked machine a session runs on cannot be reached.
pub const UNREACHABLE: Word<'static> = word("Unreachable", Tone::Disabled);

/// What a row's status depends on besides the session's own life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// It never started ([`Self::finished_unseen`] is then false).
    pub start_failed: bool,
    /// It ended a turn no client has opened since ([`finished_unseen`]).
    pub finished_unseen: bool,
    /// How its last turn ended.
    pub turn: Option<TurnOutcome>,
    /// What it still waits on.
    pub delegated: Option<Delegated>,
    /// The open set lists it as stopped without ending on purpose, and it can
    /// be resumed.
    pub paused: bool,
    /// Hidden from every client's list.
    pub archived: bool,
}

/// Whether an unseen finish counts: the session is not busy again (a decision
/// or a new turn outranks it), and it did run a turn (a refused resume or a
/// failed start did not).
pub fn finished_unseen(life: Life, marked: bool, refused: bool, start_failed: bool) -> bool {
    marked && !life.busy() && !life.starting() && !(life.stopped() && refused) && !start_failed
}

/// How the last turn ended, while that is what the session is at: not once it
/// is busy again or launching.
pub fn left(life: Life, turn: Option<TurnOutcome>) -> Option<TurnOutcome> {
    turn.filter(|_| !life.busy() && !life.starting())
}

/// The word a turn that did not finish reads as, until the next one begins.
/// One somebody stopped is worth a word only at its prompt: a session that is
/// over reads Ended or Paused.
fn unfinished(life: Life, turn: Option<TurnOutcome>) -> Option<Word<'static>> {
    match left(life, turn)? {
        TurnOutcome::Failed | TurnOutcome::SignIn => Some(word("Failed", Tone::Error)),
        TurnOutcome::Limit => Some(word("Limit", Tone::Muted)),
        TurnOutcome::Interrupted => Some(word("Interrupted", Tone::Warning)),
        TurnOutcome::Blocked => Some(word("Blocked", Tone::Warning)),
        TurnOutcome::Stopped | TurnOutcome::Finished => None,
    }
}

/// The word a reachable session shows. Agents still at work outrank how the
/// turn ended: it only handed the work off, and their results wake this
/// session again. A background shell can outlive every turn, so it never hides
/// one.
pub fn status<'a>(life: Life<'a>, facts: Facts) -> Word<'a> {
    if let Some(word) = unfinished(life, facts.turn)
        .filter(|_| !facts.start_failed && facts.delegated != Some(Delegated::Agents))
    {
        return word;
    }
    match facts.delegated {
        _ if facts.start_failed => word("Couldn’t start", Tone::Error),
        Some(Delegated::Agents) => word(Delegated::Agents.label(), Tone::Busy),
        _ if facts.finished_unseen => word("Finished", Tone::Success),
        Some(tasks) => word(tasks.label(), Tone::Busy),
        None if life.at_rest() && facts.turn == Some(TurnOutcome::Stopped) => {
            word("Stopped", Tone::Muted)
        }
        None => display(life.display_state(Overlays {
            paused: facts.paused,
            archived: facts.archived,
        })),
    }
}

/// The word a Display state reads as. Archived is a list filter, not a word:
/// an archived session reads Ended.
pub fn display(state: DisplayState<'_>) -> Word<'_> {
    match state {
        // Every idle session is, after a restart: no more than Idle asks.
        DisplayState::Paused => word("Paused", Tone::Muted),
        DisplayState::Archived | DisplayState::Ended => word("Ended", Tone::Muted),
        DisplayState::Approval => word("Needs approval", Tone::Warning),
        DisplayState::Question => word("Needs your input", Tone::Warning),
        DisplayState::Site => word("Allow a site?", Tone::Warning),
        DisplayState::Starting => word("Starting", Tone::Muted),
        DisplayState::Responding => word("Working", Tone::Busy),
        DisplayState::Background => word("Background", Tone::Muted),
        // Seen and waiting for the next message; a turn nobody has opened
        // reads as Finished.
        DisplayState::Input => word("Idle", Tone::Muted),
        DisplayState::Unreported => word("Session", Tone::Muted),
        DisplayState::Other(mode) => word(mode, Tone::Muted),
    }
}

/// What a row says under its title, while it needs somebody: what it `asks`,
/// else how its last turn ended, in the agent's or the provider's own words.
/// `needs`: [`super::list::unseen_since`] says so.
pub fn line<'a>(
    life: Life,
    needs: bool,
    turn: Option<&'a TurnEnd>,
    asks: Option<&'a str>,
) -> Option<&'a str> {
    let text = if !life.stopped() && life.pending() {
        asks
    } else {
        let turn = turn.filter(|_| needs)?;
        match left(life, Some(turn.outcome))? {
            TurnOutcome::Finished => turn.reply.as_deref(),
            // The one that goes without a reason, and has one all the same.
            TurnOutcome::Interrupted => Some(turn.why()),
            _ => turn.reason.as_deref(),
        }
    };
    text.map(str::trim).filter(|text| !text.is_empty())
}

/// `text` on one line, short enough for a row or an alert.
pub fn one_line(text: &str) -> String {
    /// Notification centers cut long text; so does this, at a sane length.
    const LONGEST: usize = 180;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// What an approval asks for: the tool, and the first line of its command or
/// the file it touches.
pub fn asks_tool(tool: &str, about: &str) -> String {
    match about {
        "" => one_line(tool),
        about => one_line(&format!("{tool}: {about}")),
    }
}

/// What a plan put up for approval asks for.
pub const ASKS_PLAN: &str = "A plan is ready to review";

/// What a question card asks: its first question, and how many follow.
pub fn asks_answer(first: &str, more: usize) -> String {
    match more {
        0 => one_line(first),
        more => one_line(&format!("{first} (+{more} more)")),
    }
}

/// What a page held until the user allows its site asks for.
pub fn asks_site(site: &str) -> String {
    one_line(&format!("Open {site} in its browser?"))
}

/// What a working session reads once it has been silent since `since` (epoch
/// ms), by the reader's clock.
pub fn quiet(since: i64, now: i64) -> String {
    match now.saturating_sub(since).max(0) / 60_000 {
        0 => "No activity".into(),
        minutes @ 1..=119 => format!("No activity for {minutes} min"),
        minutes => format!("No activity for {} h", minutes / 60),
    }
}

/// The session shows the working loader: mid-turn itself, or waiting on agents
/// doing its work.
pub fn shows_working(life: Life, delegated: Option<Delegated>) -> bool {
    life.working() || delegated == Some(Delegated::Agents)
}

/// The word a provider subagent's reported status reads as.
pub fn subagent(status: &str) -> Word<'static> {
    let label = match status {
        "running" | "working" | "thinking" | "responding" | "streaming" => "Working",
        "complete" | "completed" | "done" => "Completed",
        "stopped" | "ended" => "Ended",
        "failed" | "error" => "Failed",
        "lost" => "Unavailable",
        "approval" | "waiting_approval" => "Needs approval",
        "question" | "waiting_input" => "Needs input",
        "input" | "idle" => "Idle",
        "starting" | "initializing" => "Starting",
        "background" => "Background",
        _ => "Status unavailable",
    };
    let tone = if matches!(status, "failed" | "error" | "lost") {
        Tone::Error
    } else if provider_terminal(status) {
        Tone::Success
    } else if provider_running(status) {
        Tone::Busy
    } else if provider_waiting(status) || provider_active(status) {
        Tone::Warning
    } else {
        Tone::Muted
    };
    word(label, tone)
}
