//! [`SessionMode`]: the engine's view of what a Session is doing.

wire_enum! {
    /// What a Session is doing, as the Session Engine reports it. Mirrors
    /// claudemon's `session::state::SessionMode` (`rename_all =
    /// "snake_case"`, default `Unknown`) value for value.
    ///
    /// This is the engine's mode, not the client-facing Session status: the
    /// Hub overlays (`Paused`, `Archived`) and `Starting` are not modes. Note
    /// the two "unknown"s: [`SessionMode::Unknown`] is the engine's real
    /// `"unknown"` (no hook has fired yet), while [`SessionMode::Other`] holds
    /// a mode string this build does not recognise.
    pub enum SessionMode {
        /// No hook has fired yet: CLI startup, login or first-run setup. The
        /// default, and what an absent `mode` means.
        Unknown => "unknown",
        /// The prompt is up; the session is ready for a message.
        Input => "input",
        /// The agent is producing a turn.
        Responding => "responding",
        /// Waiting on a tool-permission decision (an Approval).
        Approval => "approval",
        /// Waiting on an answer to a Question.
        Question => "question",
        /// The session has ended.
        Stopped => "stopped",
        ;
        /// A mode this build does not know, kept verbatim.
        Other(String),
    }
}

impl Default for SessionMode {
    /// [`SessionMode::Unknown`], matching the engine's `#[default]`.
    fn default() -> Self {
        SessionMode::Unknown
    }
}

impl SessionMode {
    /// Blocked on a person by a Pending request: an Approval or a Question.
    pub fn is_blocked(&self) -> bool {
        matches!(self, SessionMode::Approval | SessionMode::Question)
    }

    /// Waiting on a person in any way: blocked, or at the prompt.
    pub fn awaits_user(&self) -> bool {
        self.is_blocked() || matches!(self, SessionMode::Input)
    }

    /// The agent is producing a turn.
    pub fn is_responding(&self) -> bool {
        matches!(self, SessionMode::Responding)
    }

    /// The session has ended.
    pub fn is_stopped(&self) -> bool {
        matches!(self, SessionMode::Stopped)
    }

    /// Not stopped. An unrecognised mode counts as live: a newer engine only
    /// adds modes for sessions that are still running.
    pub fn is_live(&self) -> bool {
        !self.is_stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_values_round_trip() {
        let expected = [
            (SessionMode::Unknown, "unknown"),
            (SessionMode::Input, "input"),
            (SessionMode::Responding, "responding"),
            (SessionMode::Approval, "approval"),
            (SessionMode::Question, "question"),
            (SessionMode::Stopped, "stopped"),
        ];
        assert_eq!(SessionMode::ALL.len(), expected.len());
        for (mode, wire) in expected {
            let json = serde_json::to_value(&mode).unwrap();
            assert_eq!(json, serde_json::json!(wire));
            assert_eq!(serde_json::from_value::<SessionMode>(json).unwrap(), mode);
        }
    }

    #[test]
    fn unrecognised_modes_round_trip_as_other() {
        for wire in ["compacting", "", "Input"] {
            let mode: SessionMode = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(mode, SessionMode::Other(wire.to_owned()));
            assert_eq!(
                serde_json::to_value(&mode).unwrap(),
                serde_json::json!(wire)
            );
            assert!(mode.is_live());
            assert!(!mode.is_blocked() && !mode.awaits_user());
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(SessionMode::default(), SessionMode::Unknown);
        assert!(SessionMode::Approval.is_blocked());
        assert!(SessionMode::Question.is_blocked());
        assert!(!SessionMode::Input.is_blocked());
        assert!(SessionMode::Input.awaits_user());
        assert!(SessionMode::Responding.is_responding());
        assert!(SessionMode::Stopped.is_stopped());
        assert!(!SessionMode::Stopped.is_live());
        assert!(SessionMode::Unknown.is_live());
    }
}
