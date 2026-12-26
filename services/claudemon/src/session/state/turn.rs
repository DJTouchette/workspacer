//! What the engine knows of how the running turn will end.

pub use workspacer_kernel::turn::{TurnEnd, TurnOutcome};

/// Longest reason kept on a row.
const REASON_MAX_CHARS: usize = 300;

/// Gathered while a turn runs, made into its [`TurnEnd`] when it is over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnFacts {
    /// Somebody asked for it to stop.
    pub stopped: bool,
    /// Workspacer took its process down for reasons of its own.
    pub cut: bool,
    /// The last error, unless output followed it.
    pub fault: Option<String>,
    /// What kind of error `fault` is, when the provider says so itself.
    pub kind: Option<TurnOutcome>,
}

impl TurnFacts {
    /// Its process ended under it, `how`. An error it reported before that
    /// says more.
    pub fn exited(&mut self, how: &str) {
        self.fault.get_or_insert_with(|| how.to_owned());
    }

    /// How the turn that ends at `at` ended.
    pub fn end(self, at: i64) -> TurnEnd {
        let (outcome, reason) = if self.stopped {
            (TurnOutcome::Stopped, None)
        } else if self.cut {
            (TurnOutcome::Interrupted, None)
        } else if let Some(fault) = self.fault {
            let outcome = match TurnOutcome::of_error(&fault) {
                TurnOutcome::Failed => self.kind.unwrap_or(TurnOutcome::Failed),
                known => known,
            };
            (outcome, reason(&fault))
        } else {
            (TurnOutcome::Finished, None)
        };
        TurnEnd {
            outcome,
            reason,
            at,
        }
    }
}

/// An error's text as a row carries it: its first line, bounded.
fn reason(fault: &str) -> Option<String> {
    let line = workspacer_kernel::turn::strip_error_marker(fault)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(REASON_MAX_CHARS).collect())
}
