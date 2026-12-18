//! The Lookout: the hub's always-present companion Session, as the Triage
//! view's top row shows it (`lookout.status`, kept current by
//! `lookout.changed`). The hub computes the state from the roster and its
//! event log, so reading it costs no tokens.
//! [`crate::wire::dto::lookout`] parses the wire shapes.
use crate::kernel::SessionId;

/// What the Lookout's dot says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookoutState {
    /// No Lookout is recorded; opening it starts one.
    #[default]
    Off,
    /// Recorded, nothing new since it was last read.
    Idle,
    /// Unread fleet events wait for it.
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookoutStatus {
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

impl LookoutStatus {
    /// The Session a click opens: the recorded one, unless the hub says
    /// the Lookout is off (then a click starts or resumes it instead).
    pub fn open_session(&self) -> Option<&SessionId> {
        self.session_id
            .as_ref()
            .filter(|_| self.state != LookoutState::Off)
    }

    /// The row's second line.
    pub fn summary(&self) -> String {
        match self.state {
            LookoutState::Off => "Off — click to start".into(),
            LookoutState::Idle => "Nothing new".into(),
            LookoutState::Noticing => format!("{} new", self.unread),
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
        assert_eq!(status(LookoutState::Idle, 0, 0).summary(), "Nothing new");
        assert_eq!(status(LookoutState::Noticing, 3, 1).summary(), "3 new");
        assert_eq!(status(LookoutState::NeedsYou, 3, 2).summary(), "2 need you");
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
