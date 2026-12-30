//! What a row's mark says at a glance. The Triage view is one list without
//! state headings, so the mark, and the counts above the list, are how you see
//! what needs you, what is working and what is finished.
use super::list::left_over;
use super::status::Tone;
use super::Row;
use crate::turn::TurnOutcome;

/// A row's mark. A row without one asks nothing of anybody.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mark {
    /// An approval, a question or a held page is open, or its turn was cut
    /// off, refused what it had to do, or ran into a limit unseen.
    Waiting,
    /// Its last turn failed, and nobody went on with it.
    Failed,
    /// It finished a turn no client has opened since.
    Finished,
    /// Mid-turn, or its agents are.
    Working,
}

impl Mark {
    /// Every mark, in the order the counts are shown.
    pub const ALL: [Self; 4] = [Self::Waiting, Self::Failed, Self::Finished, Self::Working];

    /// `session`'s mark. `unseen`: [`super::list::unseen_since`] says so;
    /// `working`: [`super::status::shows_working`] does. What needs somebody
    /// outranks work still running beside it.
    pub fn of(session: &impl Row, unseen: bool, working: bool) -> Option<Self> {
        let life = session.life();
        let outcome = session.last_turn().map(|turn| turn.outcome);
        if !life.stopped() && life.pending() {
            return Some(Self::Waiting);
        }
        if unseen && left_over(session).is_some() {
            return Some(match outcome {
                Some(outcome) if outcome.errored() => Self::Failed,
                _ => Self::Waiting,
            });
        }
        if working {
            return Some(Self::Working);
        }
        unseen.then_some(match outcome {
            // It lifts by itself, but the work is not done.
            Some(TurnOutcome::Limit) => Self::Waiting,
            _ => Self::Finished,
        })
    }

    /// Its id on the wire.
    pub fn id(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Failed => "failed",
            Self::Finished => "finished",
            Self::Working => "working",
        }
    }

    /// What the count above the list says: "2 waiting".
    pub fn count(self, n: usize) -> String {
        format!("{n} {}", self.id())
    }

    /// Its colour.
    pub fn tone(self) -> Tone {
        match self {
            Self::Waiting => Tone::Warning,
            Self::Failed => Tone::Error,
            Self::Finished => Tone::Success,
            Self::Working => Tone::Accent,
        }
    }
}
