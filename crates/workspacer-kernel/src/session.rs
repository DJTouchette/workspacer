//! [`SessionMode`] and [`SessionStatus`]: what a Session is doing, as the
//! engine reports it, and the coarse lifecycle stamp the Hub puts beside it.

wire_enum! {
    /// What a Session is doing, as the Session Engine reports it. Mirrors
    /// claudemon's `session::state::SessionMode` (`rename_all =
    /// "snake_case"`, default `Unknown`) value for value.
    ///
    /// This is the engine's mode, not the Hub's lifecycle stamp
    /// ([`SessionStatus`], derived from it by [`SessionStatus::for_mode`]).
    /// The Hub overlays (`Paused`, `Archived`, `Starting`) are neither: they
    /// are separate row facts. Note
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

wire_enum! {
    /// The Session's lifecycle as the Hub stamps it on every published row
    /// (the camelCase `status` key beside the engine's `mode`). Coarse on
    /// purpose: it says whether the session is over, not what it is doing.
    ///
    /// The engine never emits it. Where each value comes from today:
    ///
    /// - `active` / `ended`: hub-rs `sessions::snapshots::compat` derives them
    ///   from the engine's mode ([`SessionStatus::for_mode`]); hub tombstones
    ///   (closed or retired rows) are written `ended` directly;
    /// - `starting` / `running`: hub-rs `topology::remote_dispatch::paired`
    ///   stamps them on the local stand-in for a Session dispatched to a
    ///   paired hub, until (and unless) the remote row's own `status` replaces
    ///   them. `running` means the same as `active`.
    ///
    /// **Relationship to [`SessionMode`]:** the mode is the fine state
    /// (`input`, `responding`, `approval`, ...) and is what clients render;
    /// the status only adds "ended" for rows whose mode is missing or not yet
    /// `stopped` (a sparse remote row, a tombstone). Clients treat a row as
    /// stopped when its mode is `stopped` *or* its status is `ended`.
    ///
    /// **Not here:** the glossary's display states `Paused` (stopped and in the
    /// shared open set), `Archived` (`archived: true`) and the roster's
    /// `Starting` mark (`starting: true`) are separate row facts, composed at
    /// the call site; none of them is ever a `status` value.
    pub enum SessionStatus {
        /// Not ended: the engine's mode is anything but `stopped`.
        Active => "active",
        /// Over: the engine's mode is `stopped`, or the Hub closed the row.
        Ended => "ended",
        /// A paired-hub dispatch before the remote row's first snapshot.
        Starting => "starting",
        /// A paired-hub dispatch whose remote row carried no `status`. Same
        /// meaning as [`SessionStatus::Active`].
        Running => "running",
        ;
        /// A status this build does not know, kept verbatim.
        Other(String),
    }
}

impl SessionStatus {
    /// The status the Hub derives from the engine's mode: `stopped` is
    /// [`SessionStatus::Ended`], anything else (including an unrecognised
    /// mode) is [`SessionStatus::Active`].
    pub fn for_mode(mode: &SessionMode) -> Self {
        if mode.is_stopped() {
            SessionStatus::Ended
        } else {
            SessionStatus::Active
        }
    }

    /// The row is over ([`SessionStatus::Ended`]). An unrecognised status is
    /// not ended: a newer Hub only adds states for sessions it still lists.
    pub fn is_ended(&self) -> bool {
        matches!(self, SessionStatus::Ended)
    }
}

/// How every handoff's takeover message begins. Clients recognize a provider
/// switch's message by it, and the daemon leaves that message out of the
/// conversation it hands to the next agent.
pub const TAKEOVER_LEAD: &str =
    "You are taking over an in-progress session from another AI coding agent.";

/// The `disposition` of a model or effort change to a session whose process
/// has ended (a paused one): kept, and used when the session next starts.
pub const MODEL_NEXT_START: &str = "next-start";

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

    #[test]
    fn status_wire_values_round_trip() {
        let expected = [
            (SessionStatus::Active, "active"),
            (SessionStatus::Ended, "ended"),
            (SessionStatus::Starting, "starting"),
            (SessionStatus::Running, "running"),
        ];
        assert_eq!(SessionStatus::ALL.len(), expected.len());
        for (status, wire) in expected {
            let json = serde_json::to_value(&status).unwrap();
            assert_eq!(json, serde_json::json!(wire));
            assert_eq!(
                serde_json::from_value::<SessionStatus>(json).unwrap(),
                status
            );
            assert_eq!(status.is_ended(), wire == "ended");
        }
    }

    #[test]
    fn unrecognised_statuses_round_trip_as_other() {
        for wire in ["paused", "", "Ended", "stopped"] {
            let status: SessionStatus = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(status, SessionStatus::Other(wire.to_owned()));
            assert_eq!(
                serde_json::to_value(&status).unwrap(),
                serde_json::json!(wire)
            );
            assert!(!status.is_ended());
        }
    }

    #[test]
    fn status_for_mode_matches_the_hub_compat_rule() {
        for mode in SessionMode::ALL {
            let expected = if *mode == SessionMode::Stopped {
                SessionStatus::Ended
            } else {
                SessionStatus::Active
            };
            assert_eq!(SessionStatus::for_mode(mode), expected, "{mode}");
        }
        assert_eq!(
            SessionStatus::for_mode(&SessionMode::from("compacting")),
            SessionStatus::Active
        );
    }
}
