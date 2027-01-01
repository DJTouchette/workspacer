//! The Lookout: the hub's always-present companion Session, as the Triage
//! view's top row shows it (`lookout.status`, kept current by
//! `lookout.changed`). The hub computes the state from the roster and its
//! event log, so reading it costs no tokens.
//! [`crate::wire::dto::lookout`] parses the wire shapes.
use crate::kernel::SessionId;

/// The assistant's display name when the hub sends none (an older hub, or
/// none configured). "Lookout" is the role's internal name; users read this.
pub const DEFAULT_ASSISTANT_NAME: &str = "Juno";
/// Longest name shown; the hub refuses longer ones, this only guards the UI.
pub const MAX_ASSISTANT_NAME: usize = 24;

/// A name as the UI shows it: trimmed, spaces collapsed, at most
/// [`MAX_ASSISTANT_NAME`] characters; empty reads as
/// [`DEFAULT_ASSISTANT_NAME`].
pub fn assistant_name(raw: Option<&str>) -> String {
    let name: String = raw
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_ASSISTANT_NAME)
        .collect();
    let name = name.trim_end();
    if name.is_empty() {
        DEFAULT_ASSISTANT_NAME.to_owned()
    } else {
        name.to_owned()
    }
}

/// What the Lookout's dot says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookoutState {
    /// No Lookout is recorded; opening it starts one.
    #[default]
    Off,
    /// Recorded, and nothing in the fleet waits on the user.
    Idle,
    /// Unread fleet events wait for it: an older hub's word, shown as Idle
    /// (they clear only when the Lookout takes a turn).
    Noticing,
    /// A Pending request waits somewhere in the fleet.
    NeedsYou,
}

impl LookoutState {
    /// The wire's word; anything this build does not know reads as Off.
    pub fn parse(word: &str) -> Self {
        match word {
            "idle" => Self::Idle,
            "noticing" => Self::Noticing,
            "needsYou" => Self::NeedsYou,
            _ => Self::Off,
        }
    }
}

/// The fleet counts the status carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LookoutCounts {
    pub needs_you: u64,
    pub working: u64,
}

/// `lookout.status` (and each `lookout.changed`): the whole status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookoutStatus {
    /// The assistant's display name (`agents.lookout.name`), never empty.
    pub name: String,
    /// The recorded Lookout Session, if any.
    pub session_id: Option<SessionId>,
    pub state: LookoutState,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// When its last turn ended (ms).
    pub last_turn_at: Option<i64>,
    /// Fleet events since it last read them.
    pub unread: u64,
    pub counts: LookoutCounts,
}

impl Default for LookoutStatus {
    fn default() -> Self {
        Self {
            name: DEFAULT_ASSISTANT_NAME.to_owned(),
            session_id: None,
            state: LookoutState::default(),
            provider: None,
            model: None,
            last_turn_at: None,
            unread: 0,
            counts: LookoutCounts::default(),
        }
    }
}

impl LookoutStatus {
    /// The Session a click opens: the recorded one, unless the hub says
    /// the Lookout is off (then a click starts or resumes it instead).
    pub fn open_session(&self) -> Option<&SessionId> {
        self.session_id
            .as_ref()
            .filter(|_| self.state != LookoutState::Off)
    }

    /// A Lookout is recorded, and nothing in the fleet waits on the user.
    pub fn at_ease(&self) -> bool {
        matches!(self.state, LookoutState::Idle | LookoutState::Noticing)
    }

    /// The row's second line.
    pub fn summary(&self) -> String {
        match self.state {
            LookoutState::Off => "Off — click to start".into(),
            LookoutState::Idle | LookoutState::Noticing => "Nothing needs you".into(),
            LookoutState::NeedsYou => format!("{} need you", self.counts.needs_you),
        }
    }
}

/// `lookout.open`'s answer: the Session to open, and whether it was just
/// spawned (rather than resumed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookoutOpened {
    pub session_id: SessionId,
    pub started: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_has_its_own_second_line() {
        let status = |state, unread, needs_you| LookoutStatus {
            state,
            unread,
            counts: LookoutCounts {
                needs_you,
                working: 0,
            },
            ..Default::default()
        };
        assert_eq!(
            status(LookoutState::Off, 0, 0).summary(),
            "Off — click to start"
        );
        // Unread events are never counted, on an older hub either.
        for state in [LookoutState::Idle, LookoutState::Noticing] {
            assert_eq!(status(state, 3, 0).summary(), "Nothing needs you");
        }
        assert_eq!(status(LookoutState::NeedsYou, 3, 2).summary(), "2 need you");
    }

    #[test]
    fn a_missing_or_blank_name_reads_as_juno() {
        assert_eq!(LookoutStatus::default().name, "Juno");
        assert_eq!(assistant_name(None), "Juno");
        assert_eq!(assistant_name(Some("   ")), "Juno");
        assert_eq!(assistant_name(Some("  Iris   Two ")), "Iris Two");
        assert_eq!(assistant_name(Some(&"x".repeat(40))), "x".repeat(24));
    }

    #[test]
    fn an_off_lookout_opens_no_session_even_when_one_is_named() {
        let mut status = LookoutStatus {
            session_id: Some("look".into()),
            state: LookoutState::Off,
            ..Default::default()
        };
        assert_eq!(status.open_session(), None);
        status.state = LookoutState::Idle;
        assert_eq!(status.open_session().map(SessionId::as_str), Some("look"));
    }
}
