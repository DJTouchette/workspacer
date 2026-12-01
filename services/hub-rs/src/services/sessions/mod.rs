//! Sessions: the live roster and everything a client does to a running
//! session.
//!
//! Owns the **Session** read side (**Snapshots**, the roster), **live
//! controls** (interrupt, permission mode, model), **Pending-request**
//! decisions, the **Message queue**, terminals, live conversation streams,
//! uploads and image previews, discovery of resumable sessions, the
//! external-daemon bridge, and the shared **open / seen / archive / kept**
//! sets. `service` is the session service itself (the `sessions.*` and
//! provider-agnostic `claude.*` calls against the engine).
//!
//! Bus namespaces: `sessions.*`, `sessionOpen.*`, `sessionSeen.*`,
//! `sessionArchive.*`, `terminals.*`, `files.*` (uploads); target: absorb
//! `agents.*` controls and provider-agnostic `claude.*`.
pub mod agent_ops;
pub mod discovery;
pub mod external_claudemon;
pub mod image_preview;
pub mod kept_sessions;
pub mod live_controls;
pub mod live_streams;
pub mod message_queue;
pub mod roster;
pub mod service;
pub mod session_archive;
pub mod session_open;
pub mod session_seen;
pub mod snapshots;
pub mod terminals;
pub mod uploads;

/// Minutes a quiet Claude or Codex session keeps its process when hub config
/// does not set `sessions.idleShutdownMinutes`.
pub(crate) const DEFAULT_IDLE_SHUTDOWN_MINUTES: u64 = 30;

/// `sessions.idleShutdownMinutes` as the engine's idle threshold: absent or
/// unreadable means the default, `0` turns idle shutdown off. An idle-stopped
/// session reads Paused and resumes, same conversation, on its next message.
pub(crate) fn idle_shutdown_after(config: &serde_json::Value) -> Option<std::time::Duration> {
    let minutes = match &config["sessions"]["idleShutdownMinutes"] {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|m| *m >= 0.0).map(|m| m.round() as u64))
            .unwrap_or(DEFAULT_IDLE_SHUTDOWN_MINUTES),
        _ => DEFAULT_IDLE_SHUTDOWN_MINUTES,
    };
    (minutes > 0).then(|| std::time::Duration::from_secs(minutes.saturating_mul(60)))
}

#[cfg(test)]
mod idle_shutdown_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn idle_shutdown_config_defaults_on_and_zero_turns_it_off() {
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        assert_eq!(
            idle_shutdown_after(&json!({})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES)
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":5}})),
            minutes(5)
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":0}})),
            None
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":"soon"}})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES),
            "an unreadable value keeps the default rather than leaking processes"
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":-3}})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES)
        );
    }
}
