//! The **Display state** (glossary): what a client shows for a Session. The
//! rules live in the shared kernel, where the hub runs the same ones for the
//! phone; [`Session::life`] says which facts of a session they read.
//!
//! [`Session::life`]: crate::sessions::session::Session::life
pub use crate::kernel::sidebar::state::{DisplayState, Life, Overlays};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{SessionMode, SessionStatus};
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
                    approval: Some(Default::default()),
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
