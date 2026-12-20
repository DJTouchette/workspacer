//! A Peer hub reaches this hub's Lookout only through `lookout.tell`, which
//! labels and fences the text and holds it to the depth and hourly limits.
//!
//! Every other way a federated caller could put words in front of the
//! Lookout, or act on its conversation as the user would, is refused here:
//! `sessions.sendMessage`, the message queue (`sessions.queueAdd`, a
//! rewrite of the user's queued text with `sessions.queueUpdate`,
//! `sessions.queueSendNow`), an answer, an approval, a compaction with
//! instructions, a rewind, a revert, a restore, terminal input, a model or
//! permission change, a close, ... (any `sessions.*` method that is not a
//! read, [`PEER_READS`]), and a launch that resumes (`launch.spawn
//! {resumeSessionId}`) or forks (`launch.fork {sessionId}`) one of its
//! conversations. The broker applies [`check`] to every unqualified call a
//! federated caller makes, before the handler runs; `sessions.sendMessage`
//! and the spawn coordinator check again where they act.
//!
//! "The Lookout's conversations": the current one, any a reset replaced
//! (resumed or not), and any row marked `lookout`.
use super::{
    fleet_hooks::{FleetHooks, LookoutObserver},
    row::Rows,
};
use anyhow::{Result, anyhow};
use serde_json::Value;
use workspacer_kernel::methods;

/// Session methods a Peer may still call on a Lookout conversation: they
/// only read it (the `sessions.*` feed already reaches a Peer). Any other
/// `sessions.*` method, including one added later, is refused there.
pub(crate) const PEER_READS: [&str; 17] = [
    methods::SESSIONS_SNAPSHOTS,
    methods::SESSIONS_SNAPSHOT,
    methods::SESSIONS_TRANSCRIPT,
    methods::SESSIONS_CONVERSATION,
    methods::SESSIONS_SUBAGENT_CONVERSATION,
    methods::SESSIONS_TASK_OUTPUT,
    methods::SESSIONS_CHECKPOINTS,
    methods::SESSIONS_TURN_DIFF,
    methods::SESSIONS_MCP_STATUS,
    methods::SESSIONS_PULL_REQUEST,
    methods::SESSIONS_REFERENCES,
    methods::SESSIONS_RECENT,
    methods::SESSIONS_HISTORY,
    methods::SESSIONS_SEARCH,
    methods::SESSIONS_KEPT,
    methods::SESSIONS_ORPHANS,
    methods::SESSIONS_FOR_DIRECTORY,
];

/// Whether a federated caller's `method` is held to [`check`].
pub(crate) fn guards(method: &str) -> bool {
    matches!(method, methods::LAUNCH_SPAWN | methods::LAUNCH_FORK)
        || (method.starts_with("sessions.") && !PEER_READS.contains(&method))
}

/// The session ids a guarded `method` would act on.
fn targets<'a>(method: &str, params: &'a Value) -> Vec<&'a str> {
    let keys: &[&str] = match method {
        methods::LAUNCH_SPAWN => &["resumeSessionId"],
        methods::LAUNCH_FORK => &["sessionId"],
        _ => &["sessionId", "fromSessionId", "toSessionId", "sessionIds"],
    };
    let mut ids = Vec::new();
    for key in keys {
        match params.get(*key) {
            Some(Value::String(id)) => ids.push(id.as_str()),
            Some(Value::Array(list)) => ids.extend(list.iter().filter_map(Value::as_str)),
            _ => {}
        }
    }
    ids
}

/// Whether the session's row says it is a Lookout.
pub(crate) fn marked(rows: &Rows, id: &str) -> bool {
    rows.read()
        .unwrap()
        .get(id)
        .is_some_and(|row| row["lookout"] == true)
}

/// Refuse a Peer's (`peer`: a federated caller) `method` on `id` when `id`
/// is one of the Lookout's conversations: recorded as one (`lookout`), or
/// its row marked (`marked`, asked only when needed). Anyone else's call
/// (the user's, an agent's, the hub's own delivery of a tell) is not this
/// check's to refuse.
pub(crate) fn refuse(
    peer: bool,
    method: &str,
    id: &str,
    lookout: Option<&dyn LookoutObserver>,
    marked: impl FnOnce() -> bool,
) -> Result<()> {
    let id = id.trim();
    if peer
        && !id.is_empty()
        && (lookout.is_some_and(|lookout| lookout.is_conversation(id)) || marked())
    {
        return Err(refusal(method));
    }
    Ok(())
}

/// The refusal a Peer gets, pointing it at `lookout.tell`.
pub(crate) fn refusal(method: &str) -> anyhow::Error {
    anyhow!(
        "{method}: a Peer hub may not reach this hub's Lookout; use lookout.tell (tell_peer_lookout)"
    )
}

/// A federated caller's `method` with `params`: refused when it would act
/// on one of the Lookout's conversations (see the module doc).
pub(crate) fn check(
    fleet: &dyn FleetHooks,
    rows: &Rows,
    method: &str,
    params: &Value,
) -> Result<()> {
    if !guards(method) {
        return Ok(());
    }
    let targets = targets(method, params);
    if targets.is_empty() {
        return Ok(());
    }
    let lookout = fleet.lookout();
    for id in targets {
        refuse(true, method, id, lookout.as_deref(), || marked(rows, id))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::sessions::fleet_hooks::{
        LookoutDelivery, ManagerLineage, TaskHistory, WakeObserver, WorkflowRows,
    };
    use serde_json::json;
    use std::sync::{Arc, RwLock};

    /// The current conversation, and one a reset replaced.
    struct Conversations;
    impl LookoutObserver for Conversations {
        fn observe(&self, _: &Value, _: &str) {}
        fn learn(&self, _: &Value) {}
        fn triaged(&self, _: &str, _: &str, _: &str, _: bool, _: Option<&str>, _: Option<&str>) {}
        fn forget(&self, _: &[String]) {}
        fn user_message(&self, _: &str, _: &str) -> Option<LookoutDelivery> {
            None
        }
        fn delivered(&self, _: &str, _: i64, _: &str) {}
        fn is_conversation(&self, id: &str) -> bool {
            matches!(id, "lookout-now" | "lookout-before")
        }
    }
    struct Hooks;
    impl FleetHooks for Hooks {
        fn task_history(&self) -> Option<Arc<dyn TaskHistory>> {
            None
        }
        fn wakes(&self) -> Option<Arc<dyn WakeObserver>> {
            None
        }
        fn lineage(&self) -> Option<Arc<dyn ManagerLineage>> {
            None
        }
        fn workflow_artifacts(&self) -> Option<Arc<dyn WorkflowRows>> {
            None
        }
        fn sender_header(&self, _: &str, _: &str) -> String {
            String::new()
        }
        fn lookout(&self) -> Option<Arc<dyn LookoutObserver>> {
            Some(Arc::new(Conversations))
        }
    }
    fn rows() -> Rows {
        let mut rows = super::super::row::SessionRows::new();
        rows.insert(
            "marked".into(),
            json!({"sessionId":"marked","lookout":true}),
        );
        rows.insert("worker".into(), json!({"sessionId":"worker"}));
        Arc::new(RwLock::new(rows))
    }

    #[test]
    fn a_peer_may_not_act_on_the_lookouts_conversations() {
        let rows = rows();
        for id in ["lookout-now", "lookout-before", "marked"] {
            for method in [
                methods::SESSIONS_SEND_MESSAGE,
                methods::SESSIONS_QUEUE_ADD,
                methods::SESSIONS_QUEUE_UPDATE,
                methods::SESSIONS_QUEUE_SEND_NOW,
                methods::SESSIONS_ANSWER,
                methods::SESSIONS_APPROVE,
                methods::SESSIONS_COMPACT,
                methods::SESSIONS_REWIND_FILES,
                methods::SESSIONS_REVERT,
                methods::SESSIONS_RESTORE_CHECKPOINT,
                methods::SESSIONS_TERMINAL_INPUT,
                methods::SESSIONS_SET_PERMISSION_MODE,
                methods::SESSIONS_CLOSE,
                methods::LAUNCH_FORK,
                "sessions.someMethodAddedLater",
            ] {
                let error = check(&Hooks, &rows, method, &json!({"sessionId": id}))
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("lookout.tell"), "{method} {id}: {error}");
            }
            // A resume of one of them.
            assert!(
                check(
                    &Hooks,
                    &rows,
                    methods::LAUNCH_SPAWN,
                    &json!({"resumeSessionId": id, "message": "hi"})
                )
                .is_err()
            );
            // Named as either side of a reparent, or in a list.
            assert!(
                check(
                    &Hooks,
                    &rows,
                    methods::SESSIONS_REPARENT,
                    &json!({"fromSessionId":"worker","toSessionId": id})
                )
                .is_err()
            );
            assert!(
                check(
                    &Hooks,
                    &rows,
                    "sessions.bulk",
                    &json!({"sessionIds":["worker", id]})
                )
                .is_err()
            );
            // Reads stay open: the feed already reaches a Peer.
            for method in PEER_READS {
                assert!(check(&Hooks, &rows, method, &json!({"sessionId": id})).is_ok());
            }
        }
    }

    #[test]
    fn a_peer_still_acts_on_any_other_session() {
        let rows = rows();
        for method in [
            methods::SESSIONS_SEND_MESSAGE,
            methods::SESSIONS_QUEUE_ADD,
            methods::SESSIONS_QUEUE_UPDATE,
            methods::SESSIONS_QUEUE_SEND_NOW,
            methods::SESSIONS_ANSWER,
            methods::SESSIONS_APPROVE,
            methods::LAUNCH_FORK,
        ] {
            assert!(check(&Hooks, &rows, method, &json!({"sessionId":"worker"})).is_ok());
            assert!(check(&Hooks, &rows, method, &json!({"sessionId":"unknown"})).is_ok());
        }
        // A fresh launch, and a resume of an ordinary session.
        assert!(
            check(
                &Hooks,
                &rows,
                methods::LAUNCH_SPAWN,
                &json!({"message":"hi"})
            )
            .is_ok()
        );
        assert!(
            check(
                &Hooks,
                &rows,
                methods::LAUNCH_SPAWN,
                &json!({"resumeSessionId":"worker"})
            )
            .is_ok()
        );
        // Other namespaces are not this check's.
        assert!(
            check(
                &Hooks,
                &rows,
                "lookout.tell",
                &json!({"sessionId":"lookout-now"})
            )
            .is_ok()
        );
    }

    #[test]
    fn only_a_peer_is_refused() {
        let lookout: &dyn LookoutObserver = &Conversations;
        let (marked, plain) = (|| true, || false);
        for id in ["lookout-now", "lookout-before"] {
            let error = refuse(true, "m", id, Some(lookout), plain).unwrap_err();
            assert!(error.to_string().contains("lookout.tell"), "{error}");
            // The user's own message (and an agent's, and the hub's
            // delivery of a tell) still goes in.
            assert!(refuse(false, "m", id, Some(lookout), plain).is_ok());
            assert!(refuse(false, "m", id, Some(lookout), marked).is_ok());
        }
        // A row marked as a Lookout, whatever the record says.
        assert!(refuse(true, "m", "worker", Some(lookout), marked).is_err());
        assert!(refuse(true, "m", "worker", None, marked).is_err());
        // Any other session is the Peer's to message, as before.
        assert!(refuse(true, "m", "worker", Some(lookout), plain).is_ok());
        assert!(refuse(true, "m", "lookout-now", None, plain).is_ok());
    }
}
