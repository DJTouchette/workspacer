//! [`SessionRow`]: a typed read view over one row of the session projection.
//!
//! The projection (`Services::session_snapshots`, and the paired-worker
//! proxies) still stores each row as a `serde_json::Value`: the engine's
//! `SessionSnapshot` (snake_case, `claudemon::session::snapshot`) after
//! `snapshots::compat`, plus the camelCase fields the Hub adds on top
//! (`sessionId`, `status`, `parentSessionId`, `isWakeTarget`, `hub`, …).
//! Readers ask a `SessionRow` instead of indexing `row["…"]`, so each field's
//! spelling and default is written once, here, with kernel types.
//!
//! Every accessor reads exactly what the old indexing read: absent and
//! wrongly typed values are absent, and empty strings are absent where a
//! reader treated them so (`parent`, `hub`, `job_id`).
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};
use workspacer_kernel::{Provider, SessionId, SessionMode, SessionStatus, Transport};

/// Session rows by id: the hub projection, or the paired-worker proxies.
pub type SessionRows = BTreeMap<SessionId, Value>;
/// The shared, lockable [`SessionRows`].
pub type Rows = Arc<RwLock<SessionRows>>;

/// A typed read view over one session row.
#[derive(Clone, Copy, Debug)]
pub struct SessionRow<'a>(&'a Value);

impl<'a> SessionRow<'a> {
    /// View `row`.
    pub fn new(row: &'a Value) -> Self {
        Self(row)
    }

    /// The row itself.
    pub fn value(&self) -> &'a Value {
        self.0
    }

    fn text(&self, key: &str) -> Option<&'a str> {
        self.0.get(key).and_then(Value::as_str)
    }

    fn non_empty(&self, key: &str) -> Option<&'a str> {
        self.text(key).filter(|text| !text.is_empty())
    }

    /// The session's id: the engine's `session_id`, else the Hub's
    /// `sessionId` (`snapshots::compat` sets both); empty when the row has
    /// neither.
    pub fn id_str(&self) -> &'a str {
        self.id_wire().unwrap_or("")
    }

    /// The session's id as the row carries it: the engine's `session_id`,
    /// else the Hub's `sessionId`; `None` when the row has neither as text.
    /// `snapshots::compat` stamps both with the same value on every projected
    /// row, so readers that once indexed either spelling read this.
    pub fn id_wire(&self) -> Option<&'a str> {
        self.text("session_id").or_else(|| self.text("sessionId"))
    }

    /// [`SessionRow::id_str`] as a [`SessionId`].
    pub fn id(&self) -> SessionId {
        SessionId::new(self.id_str())
    }

    /// The provider as sent (`None` when absent): for readers that tell an
    /// absent provider from an explicit `"claude"`.
    pub fn provider_wire(&self) -> Option<&'a str> {
        self.text("provider")
    }

    /// The provider; an absent provider is Claude, as the engine defaults it.
    pub fn provider(&self) -> Provider {
        self.provider_wire()
            .map(Provider::from_wire)
            .unwrap_or_default()
    }

    /// The mode as sent (`None` when absent or not text).
    pub fn mode_wire(&self) -> Option<&'a str> {
        self.text("mode")
    }

    /// The engine's mode; absent is [`SessionMode::Unknown`].
    pub fn mode(&self) -> SessionMode {
        self.text("mode")
            .map(SessionMode::from_wire)
            .unwrap_or_default()
    }

    /// How the engine drives the session; absent is the default (PTY).
    pub fn transport(&self) -> Transport {
        self.text("transport")
            .map(Transport::from_wire)
            .unwrap_or_default()
    }

    /// True for a stream-transport session (`transport == "stream"`).
    pub fn is_stream(&self) -> bool {
        self.text("transport") == Some("stream")
    }

    /// The Session status the Hub stamps (`active`, `ended`, …); `None`
    /// when absent or not text.
    pub fn status(&self) -> Option<SessionStatus> {
        self.text("status").map(SessionStatus::from_wire)
    }

    /// The status says the row is over (`status: ended`), whatever the mode.
    pub fn status_ended(&self) -> bool {
        self.status().is_some_and(|status| status.is_ended())
    }

    /// Ended: status `ended`, or the engine's mode is `stopped`.
    pub fn ended(&self) -> bool {
        self.status_ended() || self.mode().is_stopped()
    }

    /// Ended for good. A session the engine paused for idleness is stopped
    /// too, but any message resumes it, so it can still be told things.
    pub fn over(&self) -> bool {
        self.ended() && !crate::services::sessions::session_open::idle_stopped(self.0)
    }

    /// How the session's process ended, when it ended by itself rather than
    /// being stopped; for one that never got going, why its start failed.
    pub fn exit_reason(&self) -> Option<&'a str> {
        self.non_empty("exitReason")
            .or_else(|| self.non_empty("exit_reason"))
            .or_else(|| self.non_empty("startFailed"))
            .or_else(|| self.non_empty("start_failed"))
    }

    /// The managing session (`parentSessionId`), when one is named.
    pub fn parent(&self) -> Option<&'a str> {
        self.non_empty("parentSessionId")
    }

    /// The working directory, when the row names one.
    pub fn cwd(&self) -> Option<&'a str> {
        self.text("cwd")
    }

    /// The scheduled job that launched the session (`jobId`).
    pub fn job_id(&self) -> Option<&'a str> {
        self.non_empty("jobId")
    }

    /// A manager that receives wakes (`isWakeTarget: true`).
    pub fn is_wake_target(&self) -> bool {
        self.0.get("isWakeTarget") == Some(&Value::Bool(true))
    }

    /// The peer hub that owns this session (`hub`), for a remote row.
    pub fn hub(&self) -> Option<&'a str> {
        self.non_empty("hub")
    }

    /// Owned by another hub: the row names a non-empty `hub`.
    pub fn is_remote(&self) -> bool {
        self.hub().is_some()
    }
}

impl<'a> From<&'a Value> for SessionRow<'a> {
    fn from(row: &'a Value) -> Self {
        Self(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hub_fields_read_like_the_old_indexing() {
        let row = json!({
            "sessionId":"s1","session_id":"s1","provider":"codex","mode":"approval",
            "transport":"stream","status":"active","parentSessionId":"m",
            "cwd":"/w","jobId":"j","isWakeTarget":true,"hub":"peer"
        });
        let row = SessionRow::new(&row);
        assert_eq!(row.id(), SessionId::new("s1"));
        assert_eq!(row.provider(), Provider::Codex);
        assert_eq!(row.mode(), SessionMode::Approval);
        assert_eq!(row.transport(), Transport::Stream);
        assert_eq!(row.status(), Some(SessionStatus::Active));
        assert!(row.is_stream() && !row.ended() && row.is_wake_target() && row.is_remote());
        assert_eq!(
            (row.parent(), row.cwd(), row.job_id(), row.hub()),
            (Some("m"), Some("/w"), Some("j"), Some("peer"))
        );

        let bare = json!({"session_id":"e","sessionId":"hub","parentSessionId":"","hub":"","isWakeTarget":"true"});
        let bare = SessionRow::new(&bare);
        assert_eq!(bare.id_str(), "e");
        assert_eq!(bare.provider(), Provider::Claude);
        assert_eq!(bare.provider_wire(), None);
        assert_eq!(bare.mode(), SessionMode::Unknown);
        assert_eq!(bare.transport(), Transport::Pty);
        assert!(!bare.is_wake_target() && !bare.is_remote() && !bare.ended());
        assert_eq!((bare.parent(), bare.hub(), bare.cwd()), (None, None, None));
        assert!(SessionRow::new(&json!({"mode":"stopped"})).ended());
        assert!(SessionRow::new(&json!({"status":"ended"})).ended());
        assert_eq!(SessionRow::new(&Value::Null).id_str(), "");
    }

    /// The engine's golden snapshots (`contracts/schemas/session-snapshot-cases.json`,
    /// one per case in claudemon's `session/snapshot_cases.rs`), projected the
    /// way the Hub stores them, must read correctly through `SessionRow`: an
    /// engine snapshot change the Hub cannot read fails here too.
    #[test]
    fn every_engine_snapshot_case_reads_through_session_row() {
        #[derive(serde::Deserialize)]
        struct Expected {
            session_id: SessionId,
            provider: Provider,
            transport: Transport,
            mode: SessionMode,
            cwd: Option<String>,
        }
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/schemas/session-snapshot-cases.json"
        ))
        .unwrap();
        let cases = golden["cases"].as_array().unwrap();
        assert!(cases.len() >= 20, "golden cases went missing");
        let mut seen_unknown = false;
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let published = &case["published"];
            // An update carries the row as its `state`.
            let raw = if case["surface"] == "update" {
                assert_eq!(
                    published["session_id"], published["state"]["session_id"],
                    "{name}"
                );
                &published["state"]
            } else {
                published
            };
            let expected: Expected = serde_json::from_value(raw.clone()).unwrap_or_else(|error| {
                panic!("{name}: the Hub cannot read this snapshot: {error}")
            });
            let stored = crate::services::sessions::snapshots::compat(raw.clone());
            let row = SessionRow::new(&stored);
            assert_eq!(row.id(), expected.session_id, "{name}");
            assert_eq!(stored["sessionId"], stored["session_id"], "{name}");
            assert_eq!(row.provider(), expected.provider, "{name}");
            assert_eq!(
                row.provider_wire(),
                Some(expected.provider.as_str()),
                "{name}"
            );
            assert_eq!(row.transport(), expected.transport, "{name}");
            assert_eq!(row.is_stream(), expected.transport.is_stream(), "{name}");
            assert_eq!(row.mode(), expected.mode, "{name}");
            assert_eq!(row.cwd(), expected.cwd.as_deref(), "{name}");
            assert_eq!(row.ended(), expected.mode == SessionMode::Stopped, "{name}");
            // Engine rows are local: the Hub adds lineage and ownership.
            assert!(!row.is_remote() && row.parent().is_none(), "{name}");
            assert!(
                expected.mode.is_known() && expected.transport.is_known(),
                "{name}"
            );
            if !expected.provider.is_known() {
                assert_eq!(
                    expected.provider,
                    Provider::Unknown("future-agent".into()),
                    "{name}"
                );
                seen_unknown = true;
            }
        }
        assert!(seen_unknown, "the unknown-provider case went missing");
    }
}
